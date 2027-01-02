//! `elrio serve` (ARCHITECTURE.md §15): the user interface and its API,
//! from one process. The API reads, and with `--allow-launch` it can also
//! start previewed runs of supported pipelines. It listens only on this
//! machine by default; with `--sign-in`, every request needs a login and
//! each change is checked against the person's role (§19).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use axum::Router;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Json, Redirect, Response};
use axum::routing::{MethodRouter, get, post};
use core_types::Digest;
use core_types::SourceId;
use core_types::event::{Event, LoggedEvent};
use core_types::exec::CancellationToken;
use core_types::ids::RequestId;
use core_types::ids::{AttemptId, RunId};
use core_types::logs::Stream;
use core_types::permissions::{Action, Ask, Decision, Place, RequestEvent, moving, starting};
use core_types::plan::{Lockfile, SourcePin};
use core_types::reuse::Actor;
use core_types::spec::OutputKind;
use engine::accounts::KeyCheck;
use engine::checks::{LaunchProblem, LaunchProblems};
use engine::cleanup::Cleaner;
use engine::launch::{
    AnalysisFiling, AnalysisName, AnalysisView, LaunchPreview, LaunchRequest, LaunchStart,
    LaunchStarted, LaunchState, LaunchWaiting, NewAnalysis, NewProject, Permissions, PreviewFile,
    RequestAnswer, RequestAnswered, RunAnalysis, RunChanged, RunFiling, RunTitle,
};
use engine::live::{parse_readings, read_saved};
use engine::logread::{LogEnd, LogRequest, read_log};
use engine::made::HowMany;
use engine::requests::{RequestState, RequestView};
use engine::run::{Engine, EngineError};
use engine::view::{
    ApiError, LogLine, Readings, RunFold, StreamReading, StreamWaiting, TimedReadingView,
    file_kind, list_folder, load_outputs, load_run,
};
use futures::StreamExt;
use serde::Deserialize;
use tokio_util::io::ReaderStream;

use crate::Cli;
use crate::serve_ui::Pages;
use crate::sign_in::{self as login, SignIn};

/// How many runs a page of the list holds, by default and at most.
const PAGE: i64 = 50;
const MAX_PAGE: i64 = 200;

struct App {
    engine: Engine,
    pages: Pages,
    cli: Cli,
    /// Set when `--allow-launch` was given.
    launching: Option<Launching>,
    /// `--allow-catalogue`: this server may fetch and add pipeline versions.
    allow_catalogue: bool,
    previews: std::sync::Mutex<BTreeMap<String, Kept>>,
    /// Held while a person's answer is applied, so that a request is
    /// answered once (ARCHITECTURE.md §15.1).
    answering: tokio::sync::Mutex<()>,
    /// The runs this server is starting (`start_and_tell`).
    starting: std::sync::Mutex<BTreeSet<RunId>>,
    /// Where it has got to in the runs that the pages list.
    lists: engine::run_list::RunLists,
    /// Told when a launch is recorded as waiting (`start_waiting`).
    launch_waits: tokio::sync::Notify,
    /// `--sign-in`: every request needs a login (§19).
    sign_in: Option<SignIn>,
    /// `--cognito-user-pool`: adding a person invites them there.
    cognito: Option<crate::cognito::Cognito>,
    /// `--data-buckets`: the team's own buckets, closed until an admin
    /// connects them (ARCHITECTURE.md §18).
    data_buckets: Vec<String>,
}

/// Who is asking: anyone on this machine, on a server without logins, a
/// logged-in person, or an agent with a key a person made, acting for them
/// (ARCHITECTURE.md §19).
#[derive(Debug, Clone)]
enum Caller {
    Local,
    Account(engine::accounts::Account),
    /// A person's own command line, with the key `elrio login` gave it. It
    /// reads as them, and changes only what [`COMMAND_LINE_MAY`] lists,
    /// because an agent on their computer can use the same key.
    CommandLine(engine::accounts::Account, engine::accounts::AgentKey),
    Agent {
        account: engine::accounts::Account,
        key: engine::accounts::AgentKey,
    },
}

/// Why an agent's request to a server with logins is refused.
const AGENTS_NEED_KEYS: &str = "this elrio serve has logins, and agents reach it only with their own key, made by a person on the Agents page, never by naming themselves in a request; on a laptop, agents work as before";

/// The changes a person's own command line may ask for: adding a version,
/// which then waits for their click in the browser, and recording what
/// `elrio cloud` did, which it did in AWS with their login there.
const COMMAND_LINE_MAY: [&str; 3] = [
    "/api/v1/pipelines",
    "/api/v1/install/upgrades",
    "/api/v1/install/changes",
];

/// Why an agent cannot answer a request on a server with logins.
const ONLY_A_PERSON_ANSWERS: &str = "an agent cannot answer a request, even with its person's key: a logged-in person approves or declines it on the Requests page";

impl Caller {
    /// The person whose role bounds this caller: the logged-in person, or
    /// the one whose key an agent used.
    fn person(&self) -> Option<&engine::accounts::Account> {
        match self {
            Self::Local => None,
            Self::Account(p) | Self::CommandLine(p, _) | Self::Agent { account: p, .. } => Some(p),
        }
    }

    /// Who the history names for a change: the logged-in person, the agent
    /// with the person it acts for, or, without logins, whoever the
    /// request says.
    fn by(&self, claimed: Option<Actor>) -> Result<Actor, Fail> {
        match self {
            Self::Local => Ok(claimed.unwrap_or(Actor::Operator)),
            Self::Agent { account, key } => Ok(Actor::Agent {
                name: key.agent.clone(),
                for_account: Some(account.number),
            }),
            Self::Account(p) | Self::CommandLine(p, _) => match claimed {
                Some(Actor::Agent { .. } | Actor::Prompt { .. }) => {
                    Err(Fail::Forbidden(AGENTS_NEED_KEYS.into()))
                }
                _ => Ok(Actor::Account { account: p.number }),
            },
        }
    }

    /// Refuses a change the person's role may not make, naming the role
    /// that may. Each action comes with where it would take effect; an
    /// action that touches two projects is asked about in both.
    fn may(&self, asks: &[Ask]) -> Result<(), Fail> {
        let said = || {
            let each: Vec<String> = asks.iter().map(|(a, p)| format!("{a} {p}")).collect();
            each.join(", ")
        };
        tracing::debug!(asks = said(), "checking permissions");
        if asks.is_empty() || asks.iter().any(|(a, p)| !a.fits(p)) {
            return Err(Fail::Internal(format!(
                "elrio checked a permission in the wrong place: {:?}",
                said()
            )));
        }
        // An agent's key never lifts the rules for agents: what they may
        // never do stays refused, whatever its person's role.
        if let Self::Agent { key, .. } = self
            && let Some((a, _)) = asks.iter().find(|(a, _)| {
                core_types::permissions::starting_rule(*a) == core_types::permissions::Rule::Never
            })
        {
            return Err(Fail::Forbidden(format!(
                "agent {} may never {} ({}), even with its person's key",
                key.agent,
                a,
                lower_first(a.what())
            )));
        }
        let Some(p) = self.person() else {
            return Ok(());
        };
        match asks.iter().find(|(a, at)| !p.role.allows(*a, at)) {
            None => Ok(()),
            Some((a, _)) => {
                let who = match core_types::account::Role::least_for(*a) {
                    core_types::account::Role::Admin => "an admin".to_owned(),
                    r => format!("someone with the role {r} or admin"),
                };
                Err(Fail::Forbidden(format!(
                    "{} has the role {}: only {who} may {}",
                    p.name,
                    p.role,
                    lower_first(a.what())
                )))
            }
        }
    }

    /// The actions this caller may take now, in one place or another.
    fn can(&self, launching: bool) -> Vec<Action> {
        if !launching {
            return Vec::new();
        }
        match self.person() {
            None => Action::ALL.to_vec(),
            Some(p) => Action::ALL
                .into_iter()
                .filter(|a| p.role.allows_somewhere(*a))
                .collect(),
        }
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_lowercase().chain(c).collect())
}

/// A request an agent made that waits for a person, kept in the database
/// with its Asked event (`elrio_request_holds`) until a person answers or
/// it lapses.
#[derive(serde::Serialize, serde::Deserialize)]
struct Held {
    pending: Pending,
    agent: Actor,
}

/// What a waiting request does once a person says yes.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Pending {
    /// Starts a previewed launch as this run.
    Launch {
        request: Box<LaunchRequest>,
        lock: Box<Lockfile>,
        run_id: RunId,
    },
    /// Files a run (ARCHITECTURE.md §18); `kind` names the request in the
    /// answer: `file_run` or `file_run_in_analysis`.
    File {
        run: RunId,
        filing: engine::eventlog::Filing,
        kind: String,
    },
    /// Files an analysis, and so its runs, in a project or in none.
    FileAnalysis {
        number: core_types::project::AnalysisNumber,
        project: Option<core_types::project::ProjectKey>,
    },
    /// Fetches a pipeline version from git and adds it to the catalogue.
    AddVersion { add: engine::launch::AddPipeline },
    /// Stops a run (ARCHITECTURE.md §15.2).
    Stop { run: RunId },
    /// Deletes a run's intermediate files (ARCHITECTURE.md §16.9).
    CleanUp { run: RunId },
}

impl Pending {
    fn kind(&self) -> &str {
        match self {
            Self::Launch { .. } => "start",
            Self::File { kind, .. } => kind.as_str(),
            Self::FileAnalysis { .. } => "file_analysis",
            Self::AddVersion { .. } => "add_version",
            Self::Stop { .. } => "stop_run",
            Self::CleanUp { .. } => "clean_up_run",
        }
    }
}

/// How launched runs are run.
#[derive(Debug, Clone, Copy)]
pub struct Launching {
    /// On workers, as `elrio run --workers`.
    pub workers: bool,
    /// `--allow-process-steps`: with logins, too, steps may run without a
    /// container.
    pub process_steps: bool,
}

/// A preview, kept until it is started or an hour has passed.
struct Kept {
    request: LaunchRequest,
    lock: Lockfile,
    made: Instant,
}

/// How often the server looks for runs to clean up.
const CLEAN_UP_EVERY: Duration = Duration::from_secs(3600);

/// How long a preview can be started.
const PREVIEW_LIFE: Duration = Duration::from_secs(3600);

type Shared = Arc<App>;

/// An answer that is not a success.
#[derive(Debug, Clone)]
enum Fail {
    NotFound(String),
    Bad(String),
    Forbidden(String),
    Conflict(String),
    Unsupported(String),
    Internal(String),
    /// Another service, such as Cognito, refused or could not be reached.
    Upstream(String),
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Fail::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Fail::Bad(m) => (StatusCode::BAD_REQUEST, m),
            Fail::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            Fail::Conflict(m) => (StatusCode::CONFLICT, m),
            Fail::Unsupported(m) => (StatusCode::UNSUPPORTED_MEDIA_TYPE, m),
            Fail::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
            Fail::Upstream(m) => (StatusCode::BAD_GATEWAY, m),
        };
        // Not this server's fault, and soon over.
        let status = match error.contains(engine::session::UNREACHABLE) {
            true => StatusCode::SERVICE_UNAVAILABLE,
            false => status,
        };
        (status, Json(ApiError { error })).into_response()
    }
}

impl Fail {
    /// Its message, for a record kept after the request is gone.
    fn message(self) -> String {
        match self {
            Fail::NotFound(m)
            | Fail::Bad(m)
            | Fail::Forbidden(m)
            | Fail::Conflict(m)
            | Fail::Unsupported(m)
            | Fail::Internal(m)
            | Fail::Upstream(m) => m,
        }
    }
}

impl From<EngineError> for Fail {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::RunNotFound(run) => Fail::NotFound(format!("run {run} not found")),
            EngineError::EventLog(e) => e.into(),
            other => Fail::Internal(other.to_string()),
        }
    }
}

impl From<engine::install::InstallError> for Fail {
    fn from(e: engine::install::InstallError) -> Self {
        Fail::Internal(e.to_string())
    }
}

impl From<engine::eventlog::EventLogError> for Fail {
    fn from(e: engine::eventlog::EventLogError) -> Self {
        match e {
            engine::eventlog::EventLogError::Refused(m) => Fail::Bad(m),
            e => Fail::Internal(e.to_string()),
        }
    }
}

/// The run a path or query names: its number, as `RNASEQ-14`, or its run ID
/// (ARCHITECTURE.md §18).
async fn parse_run(app: &App, s: &str) -> Result<RunId, Fail> {
    let named: core_types::project::RunRef = s
        .parse()
        .map_err(|_| Fail::Bad(format!("{s} is not a run number or run id")))?;
    app.engine
        .log()
        .resolve(&named)
        .await?
        .ok_or_else(|| Fail::NotFound(format!("no run {s}")))
}

/// Which projects' runs a caller sees (ARCHITECTURE.md §18): every one
/// without logins and for admins and their agents; otherwise those whose
/// member the person is, besides runs in no project.
enum Seeing {
    All,
    Projects(Vec<core_types::project::ProjectKey>),
}

impl Seeing {
    fn project(&self, p: Option<&core_types::project::ProjectKey>) -> bool {
        match self {
            Self::All => true,
            Self::Projects(seen) => p.is_none_or(|p| seen.contains(p)),
        }
    }

    fn place(&self, p: &Place) -> bool {
        match p {
            Place::Project(p) => self.project(Some(p)),
            Place::Server | Place::NoProject | Place::Somewhere => true,
        }
    }

    fn keys(&self) -> Option<Vec<core_types::project::ProjectKey>> {
        match self {
            Self::All => None,
            Self::Projects(seen) => Some(seen.clone()),
        }
    }
}

async fn seeing(app: &App, caller: &Caller) -> Result<Seeing, Fail> {
    seeing_as(app, caller.person()).await
}

async fn seeing_as(app: &App, person: Option<&engine::accounts::Account>) -> Result<Seeing, Fail> {
    Ok(match person {
        None => Seeing::All,
        Some(p) if p.role == core_types::account::Role::Admin => Seeing::All,
        Some(p) => Seeing::Projects(app.engine.log().projects().of(p.number).await?),
    })
}

/// The person behind a launch: whoever asked for it, or the one whose key
/// an agent asked with. None without logins. Looked up each time, since a
/// launch can wait days for an answer or an image, and what its person may
/// see can change meanwhile.
async fn person_behind(app: &App, by: &Actor) -> Result<Option<engine::accounts::Account>, Fail> {
    let (Actor::Account { account: n }
    | Actor::Agent {
        for_account: Some(n),
        ..
    }) = by
    else {
        return Ok(None);
    };
    match app.engine.log().accounts().get(*n).await? {
        Some(p) if !p.removed => Ok(Some(p)),
        _ => Err(Fail::Forbidden(format!(
            "account {n}, which this is for, was removed"
        ))),
    }
}

/// The S3 folders someone who sees only `seen` may not browse or launch on:
/// those of projects they do not see, and elrio's own storage, which holds
/// every project's results (ARCHITECTURE.md §18).
async fn closed_folders(app: &App, seen: &Seeing) -> Result<Vec<String>, Fail> {
    if matches!(seen, Seeing::All) {
        return Ok(Vec::new());
    }
    let mut closed: Vec<String> = app
        .engine
        .log()
        .projects()
        .folders()
        .await?
        .into_iter()
        .filter(|f| !seen.project(Some(&f.project)))
        .map(|f| f.folder)
        .collect();
    closed.extend(app.cli.cas.clone().filter(|c| c.starts_with("s3://")));
    Ok(closed)
}

/// S3, as far as the caller may browse it. Browsing is for starting runs,
/// so it needs the role that may.
async fn browsable(app: &App, caller: &Caller) -> Result<cas::S3Sources, Fail> {
    caller.may(&[(Action::StartRun, Place::Somewhere)])?;
    let seen = seeing(app, caller).await?;
    let closed = closed_folders(app, &seen).await?;
    let connected = connected(app, &seen, &Goes::NotSaid).await?;
    Ok(cas::S3Sources::default()
        .without(&closed)
        .only_connected(&connected))
}

/// The names in `--data-buckets`. elrio's own bucket can't be one: everyone's
/// results are in it.
fn own_buckets(given: &[String], store: Option<&str>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for name in given.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let place = cas::s3_folder(&format!("s3://{name}/"));
        if place != Some(format!("s3://{name}/")) {
            anyhow::bail!("--data-buckets takes buckets' names, such as lab-data, not {name}");
        }
        if store.is_some_and(|s| cas::s3_inside(s, &format!("s3://{name}/"))) {
            anyhow::bail!(
                "--data-buckets names {name}, where elrio keeps its own files: give only buckets with the team's data"
            );
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

/// Where a run would go.
enum Goes {
    /// Nobody has said yet: someone browses, or fills in the launch form.
    NotSaid,
    /// In this project, or in none.
    In(Option<core_types::project::ProjectKey>),
}

/// What may be used of the team's own buckets by someone who sees `seen`,
/// for a run that goes there (ARCHITECTURE.md §18). Admins are bound too:
/// everyone in the run's project can open what the run read.
async fn connected(app: &App, seen: &Seeing, goes: &Goes) -> Result<cas::Connected, Fail> {
    if app.data_buckets.is_empty() {
        return Ok(cas::Connected::default());
    }
    let all = app.engine.log().projects().buckets().await?;
    let open = all
        .into_iter()
        .filter(|c| match goes {
            Goes::NotSaid => reaches(seen, &c.to),
            Goes::In(project) => c.to.includes(project.as_ref()),
        })
        .map(|c| c.place)
        .collect();
    Ok(cas::Connected {
        buckets: app.data_buckets.clone(),
        open,
    })
}

/// Whether someone who sees `seen` is in what a connection is for.
fn reaches(seen: &Seeing, to: &core_types::project::Reach) -> bool {
    match to {
        core_types::project::Reach::Everyone => true,
        core_types::project::Reach::Project { key } => seen.project(Some(key)),
    }
}

/// Refuses a run that reads `files`, or has read them, in a project that
/// their bucket is not connected to. `seen` is who is told why.
async fn may_go_in(
    app: &App,
    seen: &Seeing,
    files: impl Iterator<Item = &String>,
    project: Option<&core_types::project::ProjectKey>,
) -> Result<(), Fail> {
    let open = connected(app, seen, &Goes::In(project.cloned())).await?;
    let Some(file) = files.into_iter().find(|f| {
        // A file on this machine is in no bucket.
        f.starts_with("s3://") && !open.allows(f)
    }) else {
        return Ok(());
    };
    let to: BTreeSet<String> = (app.engine.log().projects().buckets().await?.iter())
        .filter(|c| reaches(seen, &c.to) && cas::s3_inside(file, &c.place))
        .filter_map(|c| match &c.to {
            core_types::project::Reach::Project { key } => Some(key.to_string()),
            core_types::project::Reach::Everyone => None,
        })
        .collect();
    let place = project.map_or("in no project".into(), |p| format!("in {p}"));
    let why = match to.is_empty() {
        true => "its bucket isn't connected to a project you are in".to_owned(),
        false => format!(
            "its bucket is connected only to {}",
            to.into_iter().collect::<Vec<_>>().join(", ")
        ),
    };
    Err(Fail::Forbidden(format!(
        "a run that reads {file} can't go {place}: {why}. Choose a project that the bucket is connected to, or ask an elrio admin to connect it"
    )))
}

/// The files and samplesheets that a plan reads, where they are.
fn files_of(lock: &Lockfile) -> impl Iterator<Item = &String> + Clone {
    lock.bindings.values().chain(lock.samplesheets.values())
}

/// Refuses to move a run to a project that may not use the files it read,
/// since everyone there could open them from the run.
async fn may_move(
    app: &App,
    seen: &Seeing,
    run: RunId,
    to: Option<&core_types::project::ProjectKey>,
) -> Result<(), Fail> {
    if app.data_buckets.is_empty() {
        return Ok(());
    }
    for e in app.engine.log().run_events(run).await? {
        if let core_types::event::Event::RunStarted {
            bindings,
            samplesheets,
            ..
        } = &e.event
        {
            may_go_in(
                app,
                seen,
                bindings.values().chain(samplesheets.values()),
                to,
            )
            .await?;
        }
    }
    Ok(())
}

/// [`may_move`], for an analysis and so all of its runs.
async fn may_move_analysis(
    app: &App,
    seen: &Seeing,
    number: core_types::project::AnalysisNumber,
    to: Option<&core_types::project::ProjectKey>,
) -> Result<(), Fail> {
    for run in app.engine.log().analyses().runs(number).await? {
        may_move(app, seen, run, to).await?;
    }
    Ok(())
}

/// Of the projects someone sees, those a run may go in that reads `files`.
/// None if it may go in any, and in none.
async fn only_projects(
    app: &App,
    seen: &Seeing,
    files: impl Iterator<Item = &String> + Clone,
) -> Result<Option<Vec<core_types::project::ProjectKey>>, Fail> {
    let open = connected(app, seen, &Goes::In(None)).await?;
    if files
        .clone()
        .all(|f| !f.starts_with("s3://") || open.allows(f))
    {
        return Ok(None);
    }
    let mut out = Vec::new();
    for p in app.engine.log().projects().list().await? {
        let open = connected(app, seen, &Goes::In(Some(p.key.clone()))).await?;
        if seen.project(Some(&p.key))
            && (files.clone()).all(|f| !f.starts_with("s3://") || open.allows(f))
        {
            out.push(p.key);
        }
    }
    Ok(Some(out))
}

/// What is connected of the team's own buckets, as far as the caller's
/// projects go; and the buckets themselves, for whoever may connect them.
async fn buckets(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    let seen = seeing(&app, &caller).await?;
    let mut connected = app.engine.log().projects().buckets().await?;
    connected.retain(|c| reaches(&seen, &c.to) && cas::s3_inside_one(&c.place, &app.data_buckets));
    let may = caller.may(&[(Action::ConnectData, Place::Server)]).is_ok();
    Ok(Json(engine::launch::Buckets {
        buckets: if may {
            app.data_buckets.clone()
        } else {
            Vec::new()
        },
        connected,
    })
    .into_response())
}

/// An admin lets runs use a place in one of the team's own buckets.
async fn connect_bucket(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(c): Json<engine::projects::BucketConnection>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ConnectData, Place::Server)])?;
    if !cas::s3_inside_one(&c.place, &app.data_buckets) {
        return Err(Fail::Bad(format!(
            "{} isn't in one of this server's data buckets, which are: {}. Whoever looks after the server adds a bucket with --data-buckets",
            c.place,
            match app.data_buckets.is_empty() {
                true => "none".to_owned(),
                false => app.data_buckets.join(", "),
            }
        )));
    }
    let projects = app.engine.log().projects();
    let (kept, _) = projects
        .connect_bucket(&c.place, c.to, caller.by(None)?)
        .await?;
    Ok(Json(kept).into_response())
}

/// An admin takes a connection away. Runs that have started go on.
async fn disconnect_bucket(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(c): Json<engine::projects::BucketConnection>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ConnectData, Place::Server)])?;
    let projects = app.engine.log().projects();
    let (kept, _) = projects
        .disconnect_bucket(&c.place, c.to, caller.by(None)?)
        .await?;
    Ok(Json(kept).into_response())
}

/// A run the caller may see, or "no run", so that one in a project they do
/// not see is not given away.
async fn visible_run(app: &App, caller: &Caller, s: &str) -> Result<RunId, Fail> {
    run_seen(app, &seeing(app, caller).await?, s).await
}

/// A run the caller may see, and where it is, to ask what they may do to it.
async fn visible_run_at(app: &App, caller: &Caller, s: &str) -> Result<(RunId, Place), Fail> {
    let run = visible_run(app, caller, s).await?;
    let at = app.engine.log().run_place(run).await?;
    Ok((run, Place::of(at.project.as_ref())))
}

async fn run_seen(app: &App, seen: &Seeing, s: &str) -> Result<RunId, Fail> {
    let run = parse_run(app, s).await?;
    if !matches!(seen, Seeing::All) {
        let place = app.engine.log().run_place(run).await?;
        if !seen.project(place.project.as_ref()) {
            return Err(Fail::NotFound(format!("no run {s}")));
        }
    }
    Ok(run)
}

/// A cleaned-up run that had the file, as its fingerprint and the run's name,
/// if the caller sees one.
async fn cleaned_up_with(
    app: &App,
    caller: &Caller,
    digest: &str,
) -> Result<Option<(Digest, String)>, Fail> {
    let Ok(d) = digest.parse() else {
        return Ok(None);
    };
    let seen = seeing(app, caller).await?;
    for run in app.engine.cleaned_up_with(d).await? {
        let place = app.engine.log().run_place(run).await?;
        if seen.project(place.project.as_ref()) {
            return Ok(Some((d, run_words(app, run).await?)));
        }
    }
    Ok(None)
}

/// A stored file the caller may see: one that a run they see made or
/// read; otherwise "not found".
async fn visible_file(
    app: &App,
    caller: &Caller,
    digest: &str,
) -> Result<(Digest, Arc<dyn cas::BlobStore>), Fail> {
    let (d, store) = match stored(app, digest).await {
        Err(Fail::NotFound(m)) => {
            return Err(Fail::NotFound(
                match cleaned_up_with(app, caller, digest).await? {
                    Some((_, name)) => format!("this file was deleted when {name} was cleaned up"),
                    None => m,
                },
            ));
        }
        found => found?,
    };
    let seen = seeing(app, caller).await?;
    if matches!(seen, Seeing::All) {
        return Ok((d, store));
    }
    let log = app.engine.log();
    for run in log.runs_with_blob(d).await? {
        if seen.project(log.run_place(run).await?.project.as_ref()) {
            return Ok((d, store));
        }
    }
    Err(Fail::NotFound(format!("no file {d} in this store")))
}

/// The handler for each endpoint in [`engine::api::ENDPOINTS`].
fn handler(id: &str) -> Option<MethodRouter<Shared>> {
    Some(match id {
        "runs" => get(runs),
        "run_counts" => get(run_counts),
        "run_choices" => get(run_choices),
        "run_places" => get(run_places),
        "run" => get(run),
        "run_history" => get(run_history),
        "run_graph" => get(run_graph),
        "run_comparison" => get(run_comparison),
        "events" => get(events),
        "log" => get(log_once),
        "sample_log" => get(log_sample),
        "readings" => get(readings_once),
        "sample_readings" => get(readings_sample),
        "file" => get(file),
        "view_file" => get(view_file),
        "download" => get(download),
        "provenance" => get(provenance),
        "openapi" => get(openapi),
        "projects" => get(projects),
        "pipelines" => get(pipelines),
        "pipeline" => get(pipeline),
        "folders" => get(folders),
        "table_from_folder" => get(table_from_folder),
        "launch_preview" => post(launch_preview),
        "launch" => post(launch),
        "permissions" => get(permissions),
        "upgrades" => get(upgrades),
        "record_upgrade" => post(record_upgrade),
        "record_install_change" => post(record_install_change),
        "waiting_launch" => get(waiting_launch),
        "version_images" => get(version_images),
        "build_images" => post(build_images),
        "builds" => get(builds),
        "build" => get(build),
        "requests" => get(requests),
        "answer" => post(answer),
        "add_pipeline" => post(add_pipeline),
        "new_project" => post(new_project),
        "title_run" => post(title_run),
        "stop_run" => post(stop_run),
        "cleanup_preview" => get(cleanup_preview),
        "clean_up_run" => post(clean_up_run),
        "set_project_cleanup" => post(set_project_cleanup),
        "sign_off" => post(sign_off),
        "file_run" => post(file_run),
        "run_analysis" => post(run_analysis),
        "analyses" => get(analyses),
        "analysis" => get(analysis),
        "new_analysis" => post(new_analysis),
        "rename_analysis" => post(rename_analysis),
        "file_analysis" => post(file_analysis),
        "accounts" => get(accounts),
        "sign_out" => post(sign_out),
        "add_account" => post(add_account),
        "account_role" => post(account_role),
        "remove_account" => post(remove_account),
        "send_invite" => post(send_invite),
        "agent_keys" => get(agent_keys),
        "project_members" => get(project_members),
        "project_folders" => get(project_folders),
        "add_project_folder" => post(add_project_folder),
        "remove_project_folder" => post(remove_project_folder),
        "buckets" => get(buckets),
        "connect_bucket" => post(connect_bucket),
        "disconnect_bucket" => post(disconnect_bucket),
        "add_project_member" => post(add_project_member),
        "remove_project_member" => post(remove_project_member),
        "directory" => get(directory),
        "open_directory" => post(open_directory),
        "close_directory" => post(close_directory),
        "new_key" => post(new_key),
        "cancel_key" => post(cancel_key),
        "hand_off_key" => post(hand_off_key),
        "collect_key" => post(collect_key),
        _ => return None,
    })
}

/// The server's routes: exactly the endpoints the OpenAPI document lists.
fn router(app: App) -> Result<Router> {
    let mut r = Router::new();
    for e in engine::api::ENDPOINTS {
        let h = handler(e.id).ok_or_else(|| anyhow::anyhow!("endpoint {} has no handler", e.id))?;
        r = r.route(e.path, h);
    }
    let r = r
        .route("/sign-in", get(sign_in_start))
        .route("/sign-in/done", get(sign_in_done));
    let state = Arc::new(app);
    if state.launching.is_some() {
        tokio::spawn(start_waiting(state.clone()));
        tokio::spawn(clean_up_by_itself(state.clone()));
    }
    if state.launching.is_some_and(|l| l.workers) {
        tokio::spawn(carry_on_interrupted(state.clone()));
    }
    // Reading long histories for the first time takes a while, so it begins
    // before someone opens the list of runs.
    let first = state.clone();
    tokio::spawn(async move {
        let all = engine::view::RunFilter::default();
        if let Err(e) = first.lists.list(&first.engine, None, PAGE, &all).await {
            tracing::warn!(error = %e, "could not read the runs yet");
        }
    });
    Ok(r.fallback(fallback)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state))
}

async fn openapi() -> Response {
    Json(engine::api::openapi()).into_response()
}

/// Whose request it is, on a server with logins.
enum Identity {
    Known(Caller),
    /// The key it came with has ended.
    KeyEnded(engine::accounts::AgentKey),
    /// The key it came with was cancelled, or never worked.
    KeyUnknown,
    NoLogin,
}

/// Reads a request's key or login cookie, and checks it as of now.
async fn identify(app: &App, headers: &HeaderMap) -> Result<Identity, Fail> {
    let accounts = app.engine.log().accounts();
    if let Some(token) = bearer(headers) {
        let now = engine::live::now_ms();
        return Ok(match accounts.check_key_at(&token, now).await? {
            // A person's own command line reads as them; an agent's key acts
            // for them, under the agents' rules.
            KeyCheck::Works(account, key) if key.as_person => {
                Identity::Known(Caller::CommandLine(account, key))
            }
            KeyCheck::Works(account, key) => Identity::Known(Caller::Agent { account, key }),
            KeyCheck::Ended(key) => Identity::KeyEnded(key),
            KeyCheck::Unknown => Identity::KeyUnknown,
        });
    }
    let person = match login::cookie(headers, login::LOGIN_COOKIE) {
        Some(token) => accounts.login(&token).await?,
        None => None,
    };
    Ok(person.map_or(Identity::NoLogin, |p| Identity::Known(Caller::Account(p))))
}

/// Refuses anything but reading, before any route is matched, except a
/// launch: allowed only with `--allow-launch`, as JSON, sent to this machine
/// and not from another site's page.
async fn guard(State(app): State<Shared>, mut req: Request, next: Next) -> Response {
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD);
    let path = req.uri().path();
    let mut key_ends = None;
    let caller = match &app.sign_in {
        None => Caller::Local,
        Some(s) => match identify(&app, req.headers()).await {
            Ok(Identity::Known(caller)) => {
                if let Caller::CommandLine(_, key) | Caller::Agent { key, .. } = &caller {
                    key_ends = Some((key.expires_ms, key.agent.clone()));
                }
                if matches!(caller, Caller::CommandLine(..))
                    && changes
                    && !COMMAND_LINE_MAY.contains(&path)
                {
                    return Fail::Forbidden(
                        "a command line's login cannot do this, since an agent on the same computer could use it: do it on the web, signed in".into(),
                    )
                    .into_response();
                }
                caller
            }
            Ok(Identity::KeyEnded(key)) => {
                let body = serde_json::json!({
                    "error": format!(
                        "{}'s key ended on {}, 30 days after it was made: {}",
                        key.agent,
                        engine::accounts::day(key.expires_ms),
                        engine::accounts::renew_with(&s.address, &key.agent),
                    ),
                });
                return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
            }
            Ok(Identity::KeyUnknown) => {
                let body = serde_json::json!({
                    "error": "this agent's key does not work: it was cancelled, or its person was removed. A person makes a new one on the Agents page",
                });
                return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
            }
            // Collecting a handed-off key: its code and verifier are the
            // proof, and the handler acts on nothing else.
            Ok(Identity::NoLogin) if path == "/api/v1/keys/collect" => Caller::Local,
            Ok(Identity::NoLogin) if path.starts_with("/api/") => {
                let body = serde_json::json!({
                    "error": "log in first: this elrio serve needs a login",
                    "sign_in": "/sign-in",
                });
                return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
            }
            Ok(Identity::NoLogin) => Caller::Local,
            Err(e) => return e.into_response(),
        },
    };
    req.extensions_mut().insert(caller);
    let mut res = if changes {
        guarded_change(&app, req, next).await
    } else {
        next.run(req).await
    };
    // In its last 5 days, every answer to a key says when it ends.
    if let Some((ends, agent)) = key_ends
        && ends - engine::live::now_ms() <= engine::accounts::KEY_WARNING_MS
        && let Ok(v) = HeaderValue::from_str(&ends.to_string())
    {
        res.headers_mut().insert(KEY_ENDS, v);
        if let Ok(v) = HeaderValue::from_str(&agent) {
            res.headers_mut().insert("elrio-key-agent", v);
        }
    }
    res
}

/// The header that tells an agent, in its key's last 5 days, when the key
/// ends (milliseconds since the Unix epoch).
const KEY_ENDS: &str = "elrio-key-ends";

/// A change: allowed only as a launch, with `--allow-launch` where needed,
/// as JSON, sent to this server's address and not from another site.
async fn guarded_change(app: &App, req: Request, next: Next) -> Response {
    let launch_path = engine::api::ENDPOINTS
        .iter()
        .any(|e| e.method == engine::api::Method::Post && same_path(e.path, req.uri().path()));
    if *req.method() == Method::POST && launch_path {
        return match check_launch(app, req.uri().path(), req.headers()) {
            Ok(()) => to_the_end(next, req).await,
            Err(f) => f.into_response(),
        };
    }
    let error = format!("elrio serve only reads: {} is not allowed", req.method());
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, HEAD")],
        Json(ApiError { error }),
    )
        .into_response()
}

/// Carries out a change in a task of its own, so that it is not left half
/// done when the browser goes away, such as a request that is approved and
/// then not acted on. A preview changes nothing, so it stops.
async fn to_the_end(next: Next, req: Request) -> Response {
    if req.uri().path() == "/api/v1/launches/preview" {
        return next.run(req).await;
    }
    match tokio::spawn(next.run(req)).await {
        Ok(answer) => answer,
        Err(e) => Fail::Internal(format!("the change failed: {e}")).into_response(),
    }
}

/// An agent's key, from `Authorization: Bearer <key>`, or from `elrio-key`
/// where the other holds an access token of the sign-in service, for the load
/// balancer in front.
fn bearer(headers: &HeaderMap) -> Option<String> {
    if let Some(key) = headers.get(crate::login::KEY_HEADER) {
        return key.to_str().ok().map(|k| k.trim().to_owned());
    }
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(|k| k.trim().to_owned())
        // No key has a dot, and every access token (a JWT) has two.
        .filter(|k| !k.is_empty() && !k.contains('.'))
}

/// Whether `path` fits `template`, where `{name}` stands for one segment.
fn same_path(template: &str, path: &str) -> bool {
    let (t, p): (Vec<&str>, Vec<&str>) = (template.split('/').collect(), path.split('/').collect());
    t.len() == p.len()
        && t.iter()
            .zip(&p)
            .all(|(t, p)| t == p || (t.starts_with('{') && !p.is_empty()))
}

/// Whether a `Host` header names this machine. A website can point its own
/// name at 127.0.0.1, and a browser then lets its pages read the answers,
/// but it still sends the website's name.
fn names_this_machine(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((n, port)) if port.chars().all(|c| c.is_ascii_digit()) => n,
        _ => host,
    };
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

/// Whether a launch request may go ahead (ARCHITECTURE.md §15).
fn check_launch(app: &App, path: &str, headers: &HeaderMap) -> Result<(), Fail> {
    if path == "/api/v1/pipelines" {
        if !app.allow_catalogue {
            return Err(Fail::Forbidden(
                "adding pipelines is off: start elrio serve with --allow-catalogue to let it fetch new versions"
                    .into(),
            ));
        }
    } else if app.launching.is_none()
        && path != "/api/v1/launches/preview"
        && path != "/api/v1/sign-out"
    {
        return Err(Fail::Forbidden(
            "launching is off: start elrio serve with --allow-launch to let programs start runs and change runs and projects"
                .into(),
        ));
    }
    let text = |name| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    if !text(header::CONTENT_TYPE).starts_with("application/json") {
        return Err(Fail::Unsupported(
            "a launch must be sent as application/json".into(),
        ));
    }
    let host = text(header::HOST);
    // With logins, the address people use; without, this machine only.
    let expected = match &app.sign_in {
        Some(s) => {
            let authority = s.address.split_once("://").map_or("", |(_, a)| a);
            if host != authority {
                return Err(Fail::Forbidden(format!(
                    "a change must be sent to {}, not {host:?}",
                    s.address
                )));
            }
            s.address.clone()
        }
        None => {
            if !names_this_machine(host) {
                return Err(Fail::Forbidden(format!(
                    "a launch must be sent to this machine (localhost), not {host:?}"
                )));
            }
            format!("http://{host}")
        }
    };
    let origin = text(header::ORIGIN);
    if !origin.is_empty() && origin != expected {
        return Err(Fail::Forbidden(format!(
            "a launch from another site ({origin}) is refused"
        )));
    }
    Ok(())
}

async fn fallback(State(app): State<Shared>, req: Request<Body>) -> Response {
    let path = req.uri().path();
    if path == "/api" || path.starts_with("/api/") {
        return Fail::NotFound(format!("no API address {path}")).into_response();
    }
    app.pages.page(path)
}

/// Which runs a page asks for. A name given several times, such as
/// `state=failed&state=lost`, asks for runs that have any of the values.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
struct RunsQuery(Vec<(String, String)>);

impl RunsQuery {
    /// Every value of `name` but an empty one.
    fn all(&self, name: &'static str) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(move |(n, v)| n == name && !v.is_empty())
            .map(|(_, v)| v.as_str())
    }

    /// The one value of `name`; several of what can only be one are refused.
    fn one(&self, name: &'static str) -> Result<Option<&str>, Fail> {
        let mut all = self.all(name);
        match (all.next(), all.next()) {
            (_, Some(_)) => Err(Fail::Bad(format!("{name} can be given only once"))),
            (one, None) => Ok(one),
        }
    }

    fn number(&self, name: &'static str) -> Result<Option<i64>, Fail> {
        self.one(name)?
            .map(|v| {
                v.parse()
                    .map_err(|_| Fail::Bad(format!("{name} must be a whole number, not {v}")))
            })
            .transpose()
    }

    /// Each value of `name` as one of a few words, such as a run's state.
    fn words<T: serde::de::DeserializeOwned>(
        &self,
        name: &'static str,
        what: &str,
    ) -> Result<Vec<T>, Fail> {
        self.all(name).map(|v| word(v, v, what)).collect()
    }

    fn texts(&self, name: &'static str) -> Vec<String> {
        self.all(name).map(str::to_owned).collect()
    }
}

/// One of a few words; `said` is how it was given.
fn word<T: serde::de::DeserializeOwned>(s: &str, said: &str, what: &str) -> Result<T, Fail> {
    serde_json::from_value(serde_json::json!(s))
        .map_err(|_| Fail::Bad(format!("{said} is not {what}")))
}

/// Which runs a query names, of those the caller sees.
async fn run_filter(
    app: &App,
    caller: &Caller,
    q: &RunsQuery,
) -> Result<engine::view::RunFilter, Fail> {
    use engine::run_filter::{NO_PROJECT, RunOrder};
    let projects = q
        .all("project")
        .filter(|p| *p != NO_PROJECT)
        .map(|p| {
            p.parse()
                .map_err(|_| Fail::Bad(format!("{p} is not a project key")))
        })
        .collect::<Result<_, Fail>>()?;
    let pipelines = q.texts("pipeline");
    let versions = q.texts("version");
    if !versions.is_empty() && pipelines.is_empty() {
        return Err(Fail::Bad(
            "a version is a version of a pipeline: give the pipeline too".into(),
        ));
    }
    let order = match q.one("order")? {
        None => RunOrder::default(),
        Some(o) => {
            let column = o.strip_prefix('-');
            RunOrder {
                by: word(
                    column.unwrap_or(o),
                    o,
                    "an order: name, title, pipeline, project, analysis, state, started_by, started, ended or took, with a - before it for the largest or newest first",
                )?,
                down: column.is_some(),
            }
        }
    };
    let runs = q
        .all("run")
        .map(|r| {
            r.parse()
                .map_err(|_| Fail::Bad(format!("{r} is not a run id")))
        })
        .collect::<Result<_, Fail>>()?;
    Ok(engine::view::RunFilter {
        runs,
        projects,
        no_project: q.all("project").any(|p| p == NO_PROJECT),
        analysis: q.one("analysis")?.map(parse_analysis).transpose()?,
        seen: seeing(app, caller).await?.keys(),
        states: q.words(
            "state",
            "a run's state: running, succeeded, failed, cancelled, interrupted or lost",
        )?,
        pipelines,
        versions,
        sign_offs: q.words(
            "sign_off",
            "a sign-off: accepted, rejected, superseded or none",
        )?,
        started_by: q.texts("started_by"),
        started_from: q.number("started_from")?,
        started_until: q.number("started_until")?,
        search: q.one("search")?.map(str::to_owned),
        order,
        skip: q.number("skip")?.unwrap_or(0),
    })
}

/// The pipelines, versions and people that a list of runs can be narrowed to.
async fn run_choices(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<RunsQuery>,
) -> Result<Response, Fail> {
    let filter = run_filter(&app, &caller, &q).await?;
    Ok(Json(app.engine.log().run_choices(&filter).await?).into_response())
}

async fn run_places(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<RunsQuery>,
) -> Result<Response, Fail> {
    let filter = run_filter(&app, &caller, &q).await?;
    Ok(Json(app.engine.log().run_filings(&filter).await?).into_response())
}

/// How many runs there are, and at each state: a page of the list cannot say.
async fn run_counts(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<RunsQuery>,
) -> Result<Response, Fail> {
    let filter = run_filter(&app, &caller, &q).await?;
    Ok(Json(engine::view::count_runs(&app.engine, &filter).await?).into_response())
}

async fn runs(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Query(q): Query<RunsQuery>,
) -> Result<Response, Fail> {
    let before = match q.one("before")? {
        Some(b) => Some(visible_run(&app, &caller, b).await?),
        None => None,
    };
    let limit = q.number("limit")?.unwrap_or(PAGE).clamp(1, MAX_PAGE);
    let filter = run_filter(&app, &caller, &q).await?;
    let runs = app.lists.list(&app.engine, before, limit, &filter).await?;
    Ok(Json(runs).into_response())
}

fn parse_analysis(s: &str) -> Result<core_types::project::AnalysisNumber, Fail> {
    s.parse()
        .map_err(|_| Fail::Bad(format!("{s} is not an analysis number, such as 12")))
}

/// The analysis numbered `s`, with its runs; 404 if there is none.
async fn analysis_view(
    app: &App,
    n: core_types::project::AnalysisNumber,
) -> Result<AnalysisView, Fail> {
    analysis_seen(app, &Caller::Local, n).await
}

/// The analysis, if the caller sees its project; 404 otherwise.
async fn analysis_seen(
    app: &App,
    caller: &Caller,
    n: core_types::project::AnalysisNumber,
) -> Result<AnalysisView, Fail> {
    let found = app
        .engine
        .log()
        .analyses()
        .get(n)
        .await?
        .ok_or_else(|| Fail::NotFound(format!("no analysis {n}")))?;
    if !seeing(app, caller).await?.project(found.project.as_ref()) {
        return Err(Fail::NotFound(format!("no analysis {n}")));
    }
    let filter = engine::view::RunFilter {
        analysis: Some(n),
        ..Default::default()
    };
    let runs = app.lists.list(&app.engine, None, MAX_PAGE, &filter).await?;
    Ok(AnalysisView {
        number: found.number,
        name: found.name,
        project: found.project,
        created_ms: found.created_ms,
        runs,
    })
}

async fn analyses(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    let seen = seeing(&app, &caller).await?;
    let mut all = app.engine.log().analyses().list().await?;
    all.retain(|a| seen.project(a.project.as_ref()));
    Ok(Json(all).into_response())
}

async fn analysis(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(n): Path<String>,
) -> Result<Response, Fail> {
    let n = parse_analysis(&n)?;
    Ok(Json(analysis_seen(&app, &caller, n).await?).into_response())
}

/// Refuses an analysis that does not exist, or one given with a project,
/// before anything starts.
async fn check_analysis(
    app: &App,
    caller: &Caller,
    analysis: Option<core_types::project::AnalysisNumber>,
    project: Option<&core_types::project::ProjectKey>,
) -> Result<Option<core_types::project::ProjectKey>, Fail> {
    let Some(n) = analysis else {
        return Ok(project.cloned());
    };
    if project.is_some() {
        return Err(Fail::Bad(
            "a run in an analysis is in the analysis's project, so give an analysis or a project, not both".into(),
        ));
    }
    let none = || {
        Fail::Bad(format!(
            "there is no analysis {n}; GET /api/v1/analyses lists them"
        ))
    };
    let found = app.engine.log().analyses().get(n).await?.ok_or_else(none)?;
    if !seeing(app, caller).await?.project(found.project.as_ref()) {
        return Err(none());
    }
    Ok(found.project)
}

async fn projects(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    let seen = seeing(&app, &caller).await?;
    let mut all = app.engine.log().projects().list().await?;
    all.retain(|p| seen.project(Some(&p.key)));
    Ok(Json(all).into_response())
}

/// A project the caller sees, by the key in a path; 404 otherwise.
async fn project_seen(
    app: &App,
    caller: &Caller,
    key: &str,
) -> Result<core_types::project::ProjectKey, Fail> {
    let gone = || Fail::NotFound(format!("no project {key}"));
    let key: core_types::project::ProjectKey = key.parse().map_err(|_| gone())?;
    if !app.engine.log().projects().exists(&key).await?
        || !seeing(app, caller).await?.project(Some(&key))
    {
        return Err(gone());
    }
    Ok(key)
}

/// A project that the caller may look after (`manage-project`).
async fn managed_project(
    app: &App,
    caller: &Caller,
    key: &str,
) -> Result<core_types::project::ProjectKey, Fail> {
    let named: core_types::project::ProjectKey = key
        .parse()
        .map_err(|_| Fail::NotFound(format!("no project {key}")))?;
    caller.may(&[(Action::ManageProject, Place::Project(named))])?;
    project_seen(app, caller, key).await
}

/// A project's members (§18).
async fn project_members(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
) -> Result<Response, Fail> {
    let key = project_seen(&app, &caller, &key).await?;
    let log = app.engine.log();
    let mut out = Vec::new();
    for n in log.projects().members(&key).await? {
        if let Some(a) = log.accounts().get(n).await? {
            out.push(a);
        }
    }
    Ok(Json(out).into_response())
}

/// An admin lets an account see a project's runs.
async fn add_project_member(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
    Json(m): Json<engine::launch::ProjectMember>,
) -> Result<Response, Fail> {
    let key = managed_project(&app, &caller, &key).await?;
    let by = caller.by(None)?;
    let who = find_account(&app, &m.account).await?;
    if who.removed {
        return Err(Fail::Bad(format!("{} was removed", who.name)));
    }
    app.engine
        .log()
        .projects()
        .add_member(&key, who.number, by)
        .await?;
    Ok(Json(who).into_response())
}

/// An admin stops an account seeing a project's runs.
async fn remove_project_member(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((key, account)): Path<(String, String)>,
) -> Result<Response, Fail> {
    let key = managed_project(&app, &caller, &key).await?;
    let by = caller.by(None)?;
    let who = find_account(&app, &account).await?;
    app.engine
        .log()
        .projects()
        .remove_member(&key, who.number, by)
        .await?;
    Ok(Json(who).into_response())
}

/// A project's S3 folders (§18).
async fn project_folders(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
) -> Result<Response, Fail> {
    let key = project_seen(&app, &caller, &key).await?;
    let mut all = app.engine.log().projects().folders().await?;
    all.retain(|f| f.project == key);
    Ok(Json(all).into_response())
}

/// An admin closes an S3 folder to everyone but a project's members.
async fn add_project_folder(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
    Json(f): Json<engine::launch::FolderOfProject>,
) -> Result<Response, Fail> {
    let project = managed_project(&app, &caller, &key).await?;
    let projects = app.engine.log().projects();
    let (folder, _) = projects
        .add_folder(&project, &f.folder, caller.by(None)?)
        .await?;
    Ok(Json(engine::projects::ProjectFolder { project, folder }).into_response())
}

/// An admin opens a project's S3 folder again.
async fn remove_project_folder(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
    Json(f): Json<engine::launch::FolderOfProject>,
) -> Result<Response, Fail> {
    let project = managed_project(&app, &caller, &key).await?;
    let projects = app.engine.log().projects();
    let (folder, _) = projects
        .remove_folder(&project, &f.folder, caller.by(None)?)
        .await?;
    Ok(Json(engine::projects::ProjectFolder { project, folder }).into_response())
}

/// Refuses a launch into a project that does not exist, before anything
/// is previewed or started.
async fn check_project(
    app: &App,
    caller: &Caller,
    project: Option<&core_types::project::ProjectKey>,
) -> Result<(), Fail> {
    // A project the caller does not see is, to them, one that does not exist.
    if let Some(p) = project
        && (!app.engine.log().projects().exists(p).await?
            || !seeing(app, caller).await?.project(Some(p)))
    {
        return Err(Fail::Bad(format!(
            "there is no project {p}; GET /api/v1/projects lists them"
        )));
    }
    Ok(())
}

async fn run(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?;
    let Some(mut v) = load_run(&app.engine, run).await? else {
        return Err(Fail::NotFound(format!("run {run} not found")));
    };
    load_outputs(&app.engine, &mut v).await?;
    v.numbers = numbers_seen(&app, &caller, &v.other_runs()).await?;
    if v.state == engine::view::RunState::Running && app.launching.is_some_and(|l| l.workers) {
        v.no_workers =
            crate::machine::no_workers(app.engine.log().run_version(run).await?.as_deref());
    }
    Ok(Json(v).into_response())
}

async fn run_history(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
) -> Result<Response, Fail> {
    use engine::deeds::{RunHistory, What};
    let run = visible_run(&app, &caller, &run).await?;
    let events = app
        .engine
        .log()
        .run_events_of(run, engine::deeds::KINDS)
        .await?;
    let seen = seeing(&app, &caller).await?;
    let deeds = engine::deeds::deeds(events, |p| seen.project(Some(p)));
    let others: Vec<RunId> = deeds
        .iter()
        .filter_map(|d| match &d.what {
            What::SignedOff {
                verdict: core_types::event::Verdict::Superseded { by_run },
            } => Some(*by_run),
            _ => None,
        })
        .collect();
    let numbers = numbers_seen(&app, &caller, &others).await?;
    Ok(Json(RunHistory { deeds, numbers }).into_response())
}

async fn run_graph(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?;
    let Some(v) = load_run(&app.engine, run).await? else {
        return Err(Fail::NotFound(format!("run {run} not found")));
    };
    Ok(Json(app.engine.run_graph(&v)).into_response())
}

/// How many bytes of the files that differ a comparison may search for a page.
/// They come from S3, and someone waits for the answer.
const COMPARISON_SEARCH: u64 = 32 * 1024 * 1024;

async fn run_comparison(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((run, other)): Path<(String, String)>,
) -> Result<Response, Fail> {
    let a = visible_run(&app, &caller, &run).await?;
    let b = visible_run(&app, &caller, &other).await?;
    let report = app.engine.compare(a, b, COMPARISON_SEARCH).await?;
    let from = report.steps.values().flat_map(|s| [s.a_from, s.b_from]);
    let named: std::collections::BTreeSet<RunId> = from.flatten().chain([a, b]).collect();
    let named: Vec<RunId> = named.into_iter().collect();
    let numbers = numbers_seen(&app, &caller, &named).await?;
    Ok(Json(engine::compare::RunComparison { report, numbers }).into_response())
}

/// The numbers of `runs`, without those of runs the caller does not see.
async fn numbers_seen(
    app: &App,
    caller: &Caller,
    runs: &[RunId],
) -> Result<std::collections::BTreeMap<RunId, core_types::project::RunNumber>, Fail> {
    if runs.is_empty() {
        return Ok(Default::default());
    }
    let log = app.engine.log();
    let seen = seeing(app, caller).await?;
    let places = log.run_places(runs).await?;
    let mut numbers = log.run_numbers(runs).await?;
    numbers.retain(|r, _| seen.project(places.get(r).and_then(|p| p.project.as_ref())));
    Ok(numbers)
}

/// A stored file that exists, with the area of the store that holds it, or
/// "not found".
async fn stored(app: &App, digest: &str) -> Result<(Digest, Arc<dyn cas::BlobStore>), Fail> {
    let d: Digest = digest
        .parse()
        .map_err(|_| Fail::Bad(format!("{digest} is not a fingerprint")))?;
    let store = app.engine.store_for(d).await?;
    if !store.has(&d).await.map_err(EngineError::from)? {
        return Err(Fail::NotFound(format!("no file {d} in this store")));
    }
    Ok((d, store))
}

/// A stored file: its bytes, streamed, or a folder output's entries.
async fn file(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(digest): Path<String>,
) -> Result<Response, Fail> {
    let (d, store) = visible_file(&app, &caller, &digest).await?;
    let kind = file_kind(&app.engine, d).await?;
    if kind.kind == OutputKind::Dir {
        return Ok(Json(list_folder(&app.engine, d).await?).into_response());
    }
    // Someone who looks at a large result reads only its start.
    let mut pieces = ReaderStream::new(store.stream(&d).await.map_err(EngineError::from)?);
    // A small file that does not match its fingerprint fails here. A larger
    // one breaks off before its end, short of the size it is sent with.
    let start = start_of(&mut pieces, d).await?;
    let kind_shown = shown_as(&start);
    let first = futures::stream::iter([Ok(axum::body::Bytes::from(start))]);
    let body = Body::from_stream(first.chain(pieces));
    let mut res = (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CACHE_CONTROL,
                "public, max-age=31536000, immutable".to_owned(),
            ),
        ],
        body,
    )
        .into_response();
    if let Some(size) = kind.size {
        res.headers_mut()
            .insert(header::CONTENT_LENGTH, size.into());
    }
    if let Some(shown) = kind_shown {
        res.headers_mut()
            .insert(SHOWN_AS, HeaderValue::from_static(shown));
    }
    Ok(res)
}

/// What a browser may do with a file that a pipeline made (ARCHITECTURE.md
/// §15.3). A report's own code runs, and draws its charts, in a page of no
/// site: it has no login, can read nothing of elrio, and loads and sends
/// nothing, but for what [`NO_CONNECTIONS`] says.
const SEALED: &str = "sandbox allow-scripts; default-src 'none'; \
    script-src 'unsafe-inline' 'unsafe-eval' data: blob:; \
    style-src 'unsafe-inline' data: blob:; img-src data: blob:; \
    font-src data: blob:; media-src data: blob:; worker-src blob:; \
    connect-src data: blob:; form-action 'none'; base-uri 'none'; \
    frame-ancestors 'self'";

/// Shuts the ways out that `SEALED` has no word for: calls between browsers
/// (WebRTC), and leaving for a website with something in the address. Only
/// Chromium's browsers know this header, since 2026.
const NO_CONNECTIONS: (HeaderName, HeaderValue) = (
    HeaderName::from_static("connection-allowlist"),
    HeaderValue::from_static("()"),
);

/// Put before a report's own code. In a page of no site, reading
/// `localStorage` or a cookie is an error, and MultiQC reads both as it
/// starts and would draw nothing. This stands in for them, and keeps nothing.
const STAND_IN_STORAGE: &str = "<script>for(const n of['localStorage','sessionStorage']){\
    const m=new Map();Object.defineProperty(window,n,{value:{\
    getItem:k=>m.get(String(k))??null,setItem:(k,v)=>{m.set(String(k),String(v))},\
    removeItem:k=>{m.delete(String(k))},clear:()=>m.clear(),\
    key:i=>[...m.keys()][i]??null,get length(){return m.size}}})}\
    Object.defineProperty(document,'cookie',{get:()=>'',set(){}})</script>";

/// Where an HTML file's own content starts: after its doctype, which has to
/// stay first, or the browser lays the page out as it did in the 1990s.
fn after_doctype(start: &[u8]) -> usize {
    let at = |b: &[u8]| {
        start
            .windows(b.len())
            .position(|w| w.eq_ignore_ascii_case(b))
    };
    // One in a comment or after the page's first tag is no doctype.
    let (Some(doctype), html) = (at(b"<!doctype html"), at(b"<html")) else {
        return 0;
    };
    if html.is_some_and(|h| h < doctype) {
        return 0;
    }
    let end = start.iter().skip(doctype).position(|c| *c == b'>');
    end.map_or(0, |e| doctype + e + 1)
}

/// On a file's bytes: what `view_file` would send it as, if it would.
const SHOWN_AS: &str = "elrio-shown-as";

/// The type of a file that a page may show, from how it starts. Its name
/// says nothing here: it could be wrong, and a link could give any.
fn shown_as(start: &[u8]) -> Option<&'static str> {
    if start.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if start.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if start.starts_with(b"GIF87a") || start.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if start.starts_with(b"RIFF") && start.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    let text = String::from_utf8_lossy(&start[..start.len().min(4096)]).to_ascii_lowercase();
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    // Comments and an XML declaration may come first.
    loop {
        let after = if rest.starts_with("<!--") {
            rest.split_once("-->")
        } else if rest.starts_with("<?xml") {
            rest.split_once("?>")
        } else if rest.starts_with("<!doctype svg") {
            rest.split_once('>')
        } else {
            break;
        };
        rest = after?.1.trim_start();
    }
    if rest.starts_with("<svg") {
        Some("image/svg+xml")
    } else if rest.starts_with("<!doctype html") || rest.starts_with("<html") {
        Some("text/html; charset=utf-8")
    } else {
        None
    }
}

/// The start of a file, enough to tell what it is: a piece of a stream can
/// be of any size. The rest stays in `pieces`.
async fn start_of(
    pieces: &mut (impl futures::Stream<Item = std::io::Result<axum::body::Bytes>> + Unpin),
    file: Digest,
) -> Result<Vec<u8>, Fail> {
    let mut start = Vec::new();
    while start.len() < 4096 {
        let piece = pieces.next().await.transpose().map_err(|e| {
            tracing::error!(error = %e, %file, "a stored file could not be read");
            Fail::Internal(format!("could not read the file: {e}"))
        })?;
        match piece {
            Some(piece) => start.extend_from_slice(&piece),
            None => break,
        }
    }
    Ok(start)
}

/// A picture or a report, for a page to show.
async fn view_file(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(digest): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Fail> {
    // On elrio's own address, a file could pose as elrio and ask for a
    // password. A browser says when it opens a whole page.
    if headers
        .get("sec-fetch-dest")
        .is_some_and(|to| to == "document")
    {
        return Err(Fail::Bad(format!(
            "elrio shows this file only inside its own page: open /files/{digest}"
        )));
    }
    let (d, store) = visible_file(&app, &caller, &digest).await?;
    let mut pieces = ReaderStream::new(store.stream(&d).await.map_err(EngineError::from)?);
    let mut start = start_of(&mut pieces, d).await?;
    let Some(kind) = shown_as(&start) else {
        return Err(Fail::Unsupported(format!(
            "{d} is neither a picture nor an HTML report"
        )));
    };
    if kind.starts_with("text/html") {
        let at = after_doctype(&start);
        start.splice(at..at, STAND_IN_STORAGE.bytes());
    }
    let first = futures::stream::iter([Ok(axum::body::Bytes::from(start))]);
    Ok((
        [NO_CONNECTIONS],
        [
            // An answer kept for the frame is not for a whole page.
            (header::VARY, "sec-fetch-dest"),
            (header::CONTENT_TYPE, kind),
            (header::CONTENT_SECURITY_POLICY, SEALED),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable",
            ),
        ],
        Body::from_stream(first.chain(pieces)),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct DownloadQuery {
    name: Option<String>,
}

/// A name to save a file under: anyone can write a link with any name, so
/// only what is plain in every file system and in a header stays.
fn safe_name(name: &str) -> String {
    let plain: String = name
        .chars()
        .take(200)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' | '+' | ' ' => c,
            _ => '_',
        })
        .collect();
    // No hidden file, and no way up a folder.
    let plain = plain.trim_start_matches('.').trim();
    if plain.is_empty() {
        "file".into()
    } else {
        plain.into()
    }
}

/// How long a signed download link works.
const LINK_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// A stored file to save: from S3, a redirect to a link signed for that one
/// file, made now and valid for 15 minutes; from a local store, the file.
/// It is saved under `name`, or else under its fingerprint.
async fn download(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(digest): Path<String>,
    Query(q): Query<DownloadQuery>,
) -> Result<Response, Fail> {
    let (d, blobs) = visible_file(&app, &caller, &digest).await?;
    let save_as = format!(
        "attachment; filename=\"{}\"",
        q.name.map_or_else(|| d.to_hex(), |n| safe_name(&n))
    );
    if let Some(url) = blobs
        .signed_url(&d, LINK_LIFETIME, Some(&save_as))
        .await
        .map_err(EngineError::from)?
    {
        return Ok((
            StatusCode::TEMPORARY_REDIRECT,
            [
                (header::LOCATION, url),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
        )
            .into_response());
    }
    let reader = blobs.open(&d).await.map_err(EngineError::from)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_DISPOSITION, save_as),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct ProvenanceQuery {
    #[serde(default)]
    recursive: bool,
}

/// Which step made a file, from which inputs, as `elrio provenance --json`.
async fn provenance(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(digest): Path<String>,
    Query(q): Query<ProvenanceQuery>,
) -> Result<Response, Fail> {
    // Where a file came from outlives a cleanup of its run.
    let d = match visible_file(&app, &caller, &digest).await {
        Ok((d, _)) => d,
        Err(f @ Fail::NotFound(_)) => match cleaned_up_with(&app, &caller, &digest).await? {
            Some((d, _)) => d,
            None => return Err(f),
        },
        Err(f) => return Err(f),
    };
    let trace = app.engine.trace(d, q.recursive).await?;
    let seen = seeing(&app, &caller).await?;
    let mut visible = trace.runs();
    if !matches!(seen, Seeing::All) {
        let log = app.engine.log();
        for r in trace.runs() {
            if !seen.project(log.run_place(r).await?.project.as_ref()) {
                visible.remove(&r);
            }
        }
    }
    Ok(Json(trace.tree(|r| visible.contains(&r))).into_response())
}

/// How often an open stream checks that its reader may still have it.
const ACCESS_CHECK: Duration = Duration::from_secs(2);

/// Resolves once the reader whose request had these headers may no longer see
/// the run: their login or key ended, their account was removed, or they left
/// its project. A stream can stay open for days, so checking as it opens is
/// not enough.
async fn access_ends(app: Shared, headers: HeaderMap, run: RunId) {
    if app.sign_in.is_none() {
        return std::future::pending().await;
    }
    let run_id = run.to_string();
    loop {
        tokio::time::sleep(ACCESS_CHECK).await;
        let seen = async {
            match identify(&app, &headers).await? {
                Identity::Known(caller) => visible_run(&app, &caller, &run_id).await.map(|_| true),
                Identity::KeyEnded(_) | Identity::KeyUnknown | Identity::NoLogin => Ok(false),
            }
        };
        match seen.await {
            Ok(true) => {}
            Ok(false) | Err(Fail::NotFound(_)) => return,
            // The database is away: nothing new can be read from it either.
            Err(e) => {
                tracing::debug!(%run, error = %e.message(), "could not check a stream's reader");
            }
        }
    }
}

/// A run's stream: every history entry after the one named in
/// `Last-Event-ID` (all of them without it), then each new entry and each
/// new reading of a running step as it is recorded, until the run ends. What
/// names a project that the caller does not see is left out
/// ([`is_elsewhere`]).
async fn events(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?;
    let after: i64 = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let first = app.engine.log().run_events(run).await?;
    if first.is_empty() {
        return Err(Fail::NotFound(format!("run {run} not found")));
    }
    let seen = seeing(&app, &caller).await?;
    let ended = access_ends(app.clone(), headers, run);
    let (tx, rx) = futures::channel::mpsc::unbounded::<SseEvent>();
    tokio::spawn(async move {
        if let Err(e) = stream_run(&app.engine, run, first, after, &seen, &tx).await {
            tracing::warn!(%run, error = %e, "a run's stream stopped");
        }
    });
    let stream = rx.map(Ok::<_, std::convert::Infallible>).take_until(ended);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// Whether an entry of a run names a project that its reader does not see, or
/// an analysis of one. A run can have been in one before it came to where they
/// see it. An analysis counts by where it is now: moving it moves its runs, and
/// adds no entry to them.
async fn is_elsewhere(engine: &Engine, seen: &Seeing, e: &Event) -> Result<bool, EngineError> {
    Ok(match e {
        Event::RunFiled { project, .. } => !seen.project(project.as_ref()),
        Event::RunSignedOff { analysis, .. } if !matches!(seen, Seeing::All) => {
            let now = engine.log().analyses().get(*analysis).await?;
            now.is_none_or(|a| !seen.project(a.project.as_ref()))
        }
        _ => false,
    })
}

/// Fills a run's stream until the run ends or the client goes away.
async fn stream_run(
    engine: &Engine,
    run: RunId,
    mut batch: Vec<LoggedEvent>,
    after: i64,
    seen: &Seeing,
    tx: &futures::channel::mpsc::UnboundedSender<SseEvent>,
) -> Result<(), EngineError> {
    let mut fold = RunFold::new(run);
    // The last reading sent of each attempt under way, and who waited then.
    let mut sent: BTreeMap<AttemptId, i32> = BTreeMap::new();
    let mut waited: Vec<String> = Vec::new();
    loop {
        for e in &batch {
            fold.apply(e)?;
            if e.seq <= after || is_elsewhere(engine, seen, &e.event).await? {
                continue;
            }
            let msg = SseEvent::default()
                .event("entry")
                .id(e.seq.to_string())
                .json_data(e)
                .map_err(|err| EngineError::Database(err.to_string()))?;
            if tx.unbounded_send(msg).is_err() {
                return Ok(());
            }
        }
        let under_way = fold.under_way();
        sent.retain(|a, _| under_way.contains(a));
        let after: Vec<(AttemptId, i32)> = under_way
            .iter()
            .map(|a| (*a, sent.get(a).copied().unwrap_or(0)))
            .collect();
        let (mut readings, mut waiting) = (Vec::new(), BTreeMap::new());
        if !after.is_empty() {
            readings = engine.live().new_readings(&after).await?;
            waiting = engine.log().waiting_attempts(&[run]).await?;
        }
        fold.apply_waiting(&waiting);
        let steps: Vec<String> = fold
            .view()
            .steps
            .values()
            .filter(|s| s.state == engine::view::StepState::Queued)
            .map(|s| s.name.clone())
            .collect();
        if steps != waited {
            waited.clone_from(&steps);
            let msg = SseEvent::default()
                .event("waiting")
                .json_data(StreamWaiting { steps })
                .map_err(|err| EngineError::Database(err.to_string()))?;
            if tx.unbounded_send(msg).is_err() {
                return Ok(());
            }
        }
        for r in readings {
            let Some(step) = fold.step_of(r.attempt).map(str::to_owned) else {
                continue;
            };
            sent.insert(r.attempt, r.seq);
            let msg = SseEvent::default()
                .event("reading")
                .json_data(StreamReading {
                    step,
                    reading: r.into(),
                })
                .map_err(|err| EngineError::Database(err.to_string()))?;
            if tx.unbounded_send(msg).is_err() {
                return Ok(());
            }
        }
        let view = fold.view();
        let ended = view.status.is_some()
            || view.lost.is_some()
            || match engine.log().run_last_seen(run).await? {
                Some(seen) => seen.lost(),
                None => true,
            };
        if ended {
            return Ok(());
        }
        tokio::time::sleep(engine::logread::POLL).await;
        batch = engine.log().run_events_since(run, fold.last_seq()).await?;
    }
}

/// A step's full name from its address: `count`, or `count[alpha]`.
fn step_name(step: &str, sample: Option<&str>) -> String {
    match sample {
        Some(sample) => format!("{step}[{sample}]"),
        None => step.to_owned(),
    }
}

/// Fails unless the run exists and, once it has finished, has the step.
async fn find_step(app: &App, run: RunId, step: &str) -> Result<engine::view::RunView, Fail> {
    let Some(view) = load_run(&app.engine, run).await? else {
        return Err(Fail::NotFound(format!("run {run} not found")));
    };
    if view.status.is_some() && !view.steps.contains_key(step) {
        return Err(Fail::NotFound(format!("no step {step} in run {run}")));
    }
    Ok(view)
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    attempt: Option<String>,
    /// `stdout`, `stderr`, or both when absent.
    stream: Option<String>,
    #[serde(default)]
    follow: bool,
}

async fn log_once(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((run, step)): Path<(String, String)>,
    headers: HeaderMap,
    Query(q): Query<LogQuery>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?.to_string();
    step_log(app, headers, &run, step_name(&step, None), q).await
}

async fn log_sample(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((run, step, sample)): Path<(String, String, String)>,
    headers: HeaderMap,
    Query(q): Query<LogQuery>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?.to_string();
    step_log(app, headers, &run, step_name(&step, Some(&sample)), q).await
}

/// A step's log as JSON lines, the same as `elrio logs --json`, kept open
/// while the step writes when following.
async fn step_log(
    app: Shared,
    headers: HeaderMap,
    run: &str,
    step: String,
    q: LogQuery,
) -> Result<Response, Fail> {
    let run = parse_run(&app, run).await?;
    find_step(&app, run, &step).await?;
    let attempt = q
        .attempt
        .as_deref()
        .map(|a| {
            a.parse()
                .map_err(|_| Fail::Bad(format!("{a} is not an attempt id")))
        })
        .transpose()?;
    let streams = match q.stream.as_deref() {
        None => Stream::ALL.to_vec(),
        Some("stdout") => vec![Stream::Stdout],
        Some("stderr") => vec![Stream::Stderr],
        Some(other) => return Err(Fail::Bad(format!("{other} is not a stream"))),
    };
    let req = LogRequest {
        run,
        step,
        attempt,
        streams,
        follow: q.follow,
    };
    let ended = access_ends(app.clone(), headers, run);
    let (tx, rx) = futures::channel::mpsc::unbounded::<String>();
    tokio::spawn(async move {
        let send = |line: LogLine| {
            let mut text = serde_json::to_string(&line).unwrap_or_default();
            text.push('\n');
            tx.unbounded_send(text).is_ok()
        };
        let end = read_log(&app.engine, &req, |p| {
            let text = String::from_utf8_lossy(&p.bytes);
            // A saved log goes out a line at a time, so no line is huge.
            let parts: Vec<&str> = if p.saved {
                text.split_inclusive('\n').collect()
            } else {
                vec![&text]
            };
            parts.into_iter().all(|t| {
                send(LogLine::Output {
                    stream: p.stream,
                    ts_ms: p.ts_ms,
                    text: t.to_owned(),
                })
            })
        })
        .await;
        let last = match end {
            Ok(LogEnd::Read {
                saved,
                complete,
                left_out_bytes,
                attempt,
                no_log_kept,
                ..
            }) => {
                if no_log_kept {
                    LogLine::None {
                        why: format!("no log was kept for attempt {attempt} of {}", req.step),
                    }
                } else {
                    LogLine::End {
                        complete: saved && complete,
                        left_out_bytes,
                    }
                }
            }
            Ok(LogEnd::NoAttempt(why)) => LogLine::None { why },
            Ok(LogEnd::NotStarted) => LogLine::None {
                why: format!("{} has not started in run {run}", req.step),
            },
            Ok(LogEnd::Stopped) => return,
            Err(e) => LogLine::None { why: e.to_string() },
        };
        send(last);
    });
    let lines = rx.map(Ok::<_, std::convert::Infallible>).take_until(ended);
    let body = Body::from_stream(lines);
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct ReadingsQuery {
    attempt: Option<String>,
}

async fn readings_once(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((run, step)): Path<(String, String)>,
    Query(q): Query<ReadingsQuery>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?.to_string();
    step_readings(app, &run, step_name(&step, None), q).await
}

async fn readings_sample(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((run, step, sample)): Path<(String, String, String)>,
    Query(q): Query<ReadingsQuery>,
) -> Result<Response, Fail> {
    let run = visible_run(&app, &caller, &run).await?.to_string();
    step_readings(app, &run, step_name(&step, Some(&sample)), q).await
}

/// Every reading of an attempt (the step's latest by default): saved once
/// it has ended, live while it runs.
async fn step_readings(
    app: Shared,
    run: &str,
    step: String,
    q: ReadingsQuery,
) -> Result<Response, Fail> {
    let run = parse_run(&app, run).await?;
    let view = find_step(&app, run, &step).await?;
    let Some(s) = view.steps.get(&step) else {
        return Err(Fail::NotFound(format!(
            "{step} has not started in run {run}"
        )));
    };
    let a = match q.attempt.as_deref() {
        Some(id) => s.attempts.iter().find(|a| a.id.to_string() == id),
        None => s.current(),
    };
    let Some(a) = a else {
        return Err(Fail::NotFound(format!(
            "{step} has no such attempt in run {run}"
        )));
    };
    let mut requested = a.usage.as_ref().map(|u| u.requested.clone());
    let readings: Vec<TimedReadingView> = match &a.readings {
        Some(saved) => parse_readings(&read_saved(app.engine.logs(), saved).await?)
            .into_iter()
            .map(|r| TimedReadingView {
                ts_ms: r.ts_ms,
                reading: r.reading,
            })
            .collect(),
        None => {
            let live = app.engine.live().readings_since(a.id, 0).await?;
            if let Some(r) = live.last() {
                requested.get_or_insert_with(|| r.requested.clone());
            }
            live.into_iter()
                .map(|r| TimedReadingView {
                    ts_ms: r.ts_ms,
                    reading: r.reading,
                })
                .collect()
        }
    };
    Ok(Json(Readings {
        step,
        attempt: a.id,
        requested,
        readings,
    })
    .into_response())
}

#[allow(clippy::too_many_arguments)]
pub async fn serve(
    cli: &Cli,
    listen: &str,
    ui: Option<PathBuf>,
    launching: Option<Launching>,
    allow_catalogue: bool,
    sign_in: Option<login::Options>,
    cognito: Option<crate::cognito::Cognito>,
    data_buckets: &[String],
) -> Result<ExitCode> {
    let data_buckets = own_buckets(data_buckets, cli.cas.as_deref())?;
    let engine = crate::commands::open_engine(cli, 1).await?;
    let pages = ui.map_or(Pages::Built, Pages::Dir);
    let listener = match tokio::net::TcpListener::bind(listen).await {
        Ok(l) => l,
        Err(e) => match crate::local::already_running(listen) {
            Some(why) => anyhow::bail!(why),
            None => return Err(anyhow::Error::from(e).context(format!("listen on {listen}"))),
        },
    };
    let local = listener.local_addr()?;
    let sign_in = match sign_in {
        None if !local.ip().is_loopback() => anyhow::bail!(
            "other computers could reach {local}, so elrio serve needs a sign-in service: give --sign-in, --sign-in-client and --address (docs/sign-in.md), or listen on 127.0.0.1"
        ),
        None => None,
        Some(options) => {
            if !engine.log().accounts().has_admin().await? {
                anyhow::bail!(
                    "with --sign-in, someone must be an admin first: add them with elrio accounts add <email> --name <name> --role admin"
                );
            }
            Some(SignIn::connect(options).await?)
        }
    };
    eprintln!(
        "elrio serve: listening on http://{}",
        listener.local_addr()?
    );
    let app = router(App {
        engine,
        pages,
        cli: cli.clone(),
        launching,
        allow_catalogue,
        launch_waits: tokio::sync::Notify::new(),
        starting: std::sync::Mutex::default(),
        lists: engine::run_list::RunLists::default(),
        previews: std::sync::Mutex::new(BTreeMap::new()),
        answering: tokio::sync::Mutex::new(()),
        sign_in,
        cognito,
        data_buckets,
    })?;
    tokio::spawn(crate::pool::tend(cli.db.clone()));
    axum::serve(listener, app).await?;
    Ok(ExitCode::SUCCESS)
}

async fn pipelines(State(app): State<Shared>) -> Result<Response, Fail> {
    let entries = app
        .engine
        .log()
        .catalogue()
        .list()
        .await
        .map_err(|e| Fail::Internal(e.to_string()))?;
    let pipelines = app
        .engine
        .log()
        .catalogue()
        .pipelines()
        .await
        .map_err(|e| Fail::Internal(e.to_string()))?;
    Ok(Json(crate::launch::listing(&pipelines, &entries)).into_response())
}

/// One catalogue version with its graph of steps; `default` picks the
/// default version.
async fn pipeline(
    State(app): State<Shared>,
    Path((name, version)): Path<(String, String)>,
) -> Result<Response, Fail> {
    let entries = app
        .engine
        .log()
        .catalogue()
        .list()
        .await
        .map_err(|e| Fail::Internal(e.to_string()))?;
    let entry = entries
        .iter()
        .find(|e| {
            e.name.as_str() == name
                && if version == "default" {
                    e.is_default
                } else {
                    e.version == version
                }
        })
        .ok_or_else(|| Fail::NotFound(format!("{name} {version} is not in the catalogue")))?;
    let listing = crate::launch::listing(&[], std::slice::from_ref(entry))
        .into_iter()
        .flat_map(|p| p.versions)
        .next()
        .ok_or_else(|| Fail::Internal(format!("{name} {version} could not be listed")))?;
    Ok(Json(engine::pipelines::PipelineVersionView {
        name,
        listing,
        graph: engine::pipelines::graph(&entry.spec),
    })
    .into_response())
}

/// Adds a version from git, which this server fetches itself (with
/// `--allow-catalogue`). A local folder is refused: the API never reads this
/// machine's disk.
async fn add_pipeline(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(req): Json<engine::launch::AddPipeline>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::PublishVersion, Place::Server)])?;
    if !app.allow_catalogue {
        return Err(Fail::Forbidden(
            "adding pipelines is off: start elrio serve with --allow-catalogue to let it fetch new versions"
                .into(),
        ));
    }
    if !engine::catalogue::is_git(&req.source) {
        return Err(Fail::Bad(format!(
            "only a git source can be added through elrio serve, not {:?}; write <repository>//<folder>@<revision>",
            req.source
        )));
    }
    let by = caller.by(None)?;
    // From a person's command line, it waits for their click in the browser:
    // an agent on their computer could have asked with the same key.
    if let Caller::CommandLine(p, _) = &caller {
        let actions = [Action::PublishVersion];
        let about = format!("add {} {}", req.name, req.version);
        let summary = format!(
            "{}'s command line asks to add {} {} from {}, which people can then launch. Add it?",
            p.name, req.name, req.version, req.source
        );
        let pending = Pending::AddVersion { add: req };
        let request = ask_for(&app, &by, &actions, None, about, summary.clone(), pending).await?;
        return Ok(waiting(&app, request, None, actions.to_vec(), summary));
    }
    // An agent's waits for a person (publish-version), who adds it.
    if by.is_agent() {
        let actions = [Action::PublishVersion];
        let about = format!("add {} {}", req.name, req.version);
        if core_types::permissions::decide(&actions) != Decision::Ask {
            rules_for(&app, &by, &actions, None, about.clone()).await?;
        } else {
            let summary = format!(
                "{} asks to add {} {} from {}, which people can then launch. Add it?",
                who(&by),
                req.name,
                req.version,
                req.source
            );
            let pending = Pending::AddVersion { add: req };
            let request =
                ask_for(&app, &by, &actions, None, about, summary.clone(), pending).await?;
            return Ok(waiting(&app, request, None, actions.to_vec(), summary));
        }
    }
    let added = add_and_build(&app, &req, by).await?;
    Ok((StatusCode::CREATED, Json(added)).into_response())
}

/// Fetches a version from git, adds it to the catalogue as `by`, and
/// starts building its images, so that its launches need not wait.
async fn add_and_build(
    app: &App,
    req: &engine::launch::AddPipeline,
    by: Actor,
) -> Result<engine::launch::PipelineAdded, Fail> {
    let message = crate::commands::add_version(
        &app.cli,
        &app.engine,
        &req.name,
        &req.source,
        &req.version,
        None,
        by.clone(),
        &|spec| welcome(app, spec),
    )
    .await
    .map_err(|e| Fail::Bad(format!("{e:#}")))?;
    let entry = app
        .engine
        .log()
        .catalogue()
        .find(&req.name, Some(&req.version))
        .await
        .map_err(|e| Fail::Internal(e.to_string()))?;
    crate::commands::record_images_soon(&app.cli, &app.engine, &entry, by.clone());
    let (building, _) = start_version_builds(app, &req.name, &req.version, by).await?;
    Ok(engine::launch::PipelineAdded {
        message,
        name: entry.name.to_string(),
        version: entry.version,
        tree: entry.tree,
        source: entry.source,
        default: entry.is_default,
        building,
    })
}

#[derive(Debug, Deserialize)]
struct FolderQuery {
    location: String,
}

/// Whether folders on this machine may be listed, and its files chosen, in
/// the launch form. With logins, its disk is not the disk of whoever asks.
/// Without `--allow-launch` the pages only show what elrio has.
fn local_files(app: &App) -> bool {
    app.sign_in.is_none() && app.launching.is_some()
}

/// Lists a folder for the launch form, in S3 or on this machine
/// ([`local_files`]), at most `max` files and folders. With the names in it
/// that can't be used.
async fn list_for_launch(
    app: &App,
    caller: &Caller,
    headers: &HeaderMap,
    location: &str,
    max: usize,
) -> Result<crate::this_machine::Listed, Fail> {
    let s3 = browsable(app, caller).await?;
    if location.starts_with("s3://") {
        return s3
            .list_async(location, max)
            .await
            .map(|folder| crate::this_machine::Listed {
                folder,
                unusable: Vec::new(),
            })
            .map_err(|e| Fail::Bad(format!("cannot list {location}: {e}")));
    }
    if app.sign_in.is_some() {
        return Err(Fail::Bad(format!(
            "only s3:// folders can be listed on this server, not {location}"
        )));
    }
    if !local_files(app) {
        return Err(Fail::Bad(format!(
            "only s3:// folders can be listed, not {location}: to choose files on this computer, start elrio serve with --allow-launch"
        )));
    }
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap_or("?"));
    let host = text(header::HOST).unwrap_or_default();
    let origin = text(header::ORIGIN);
    // A page of another site can't read the answer to a link or an embedded
    // object, but learns whether it worked, and so whether a folder exists.
    // Those carry no `Origin`; browsers mark them with this header.
    let site = text(HeaderName::from_static("sec-fetch-site"));
    if !names_this_machine(host)
        || origin.is_some_and(|o| o != format!("http://{host}"))
        || site.is_some_and(|s| !matches!(s, "same-origin" | "none"))
    {
        return Err(Fail::Forbidden(
            "this computer's folders are listed only for elrio's own pages on it (localhost)"
                .into(),
        ));
    }
    let location = location.to_owned();
    tokio::task::spawn_blocking(move || crate::this_machine::list(&location, max))
        .await
        .map_err(|e| Fail::Internal(e.to_string()))?
        .map_err(Fail::Bad)
}

/// A folder's names and sizes.
async fn folders(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Query(q): Query<FolderQuery>,
) -> Result<Response, Fail> {
    let listing = list_for_launch(&app, &caller, &headers, &q.location, 1000).await?;
    Ok(Json(listing.folder).into_response())
}

/// A pipeline in the catalogue, by `name` or `name@version`. Anything else
/// would open a folder on this machine or fetch a repository.
async fn catalogue_target(app: &App, pipeline: &str) -> Result<crate::launch::Target, Fail> {
    if crate::launch::catalogue_name(pipeline).is_none() {
        return Err(Fail::Bad(format!(
            "only a pipeline in the catalogue can be launched, by its name or name@version, not {pipeline:?}; see GET /api/v1/pipelines"
        )));
    }
    crate::launch::load_target(&app.cli, pipeline)
        .await
        .map_err(|e| Fail::Bad(format!("{e:#}")))
}

/// Refuses a pipeline that this server does not run for anyone.
fn welcome(app: &App, spec: &core_types::spec::Spec) -> Result<(), String> {
    // On a laptop, a pipeline runs as whoever starts it.
    if app.sign_in.is_none() {
        return Ok(());
    }
    let process_steps = app.launching.is_some_and(|l| l.process_steps);
    engine::checks::not_for_a_shared_server(spec, process_steps).map_or(Ok(()), Err)
}

/// The pipeline a launch names, and its options as `elrio run` takes them.
/// A samplesheet given as text is kept in the store first.
/// It reaches only what the person behind it may (ARCHITECTURE.md §19):
/// every way to preview, approve or start one comes through here, so each
/// checks again. In a preview, a launch may not say yet where it goes.
async fn launch_args(
    app: &App,
    req: &LaunchRequest,
    by: &Actor,
    preview: bool,
) -> Result<(crate::launch::Target, crate::launch::LaunchArgs), Fail> {
    let target = catalogue_target(app, &req.pipeline).await?;
    let name = &req.pipeline;
    welcome(app, &target.spec).map_err(|e| Fail::Bad(format!("{name}: {e}")))?;
    let options =
        crate::launch::options_for(&target.spec).map_err(|e| Fail::Bad(format!("{name}: {e}")))?;
    let person = person_behind(app, by).await?;
    let seen = seeing_as(app, person.as_ref()).await?;
    let into = launched_into(app, req).await?;
    if !seen.project(into.as_ref()) {
        return Err(Fail::Bad(match (&req.project, req.analysis) {
            (Some(p), _) => format!("there is no project {p}; GET /api/v1/projects lists them"),
            (None, Some(n)) => format!("there is no analysis {n}; GET /api/v1/analyses lists them"),
            (None, None) => "there is no such project".into(),
        }));
    }
    let mut from = Vec::new();
    for run in reused(req) {
        let run = run_seen(app, &seen, run).await?;
        let at = app.engine.log().run_place(run).await?;
        from.push(Place::of(at.project.as_ref()));
    }
    let goes = match preview && req.project.is_none() && req.analysis.is_none() {
        true => Goes::NotSaid,
        false => Goes::In(into),
    };
    let place = match &goes {
        Goes::NotSaid => Place::Somewhere,
        Goes::In(into) => Place::of(into.as_ref()),
    };
    let asks = starting(&place, req.reuse.is_some().then_some(from));
    if let Some(p) = &person
        && let Some((a, _)) = asks.iter().find(|(a, at)| !p.role.allows(*a, at))
    {
        return Err(Fail::Forbidden(format!(
            "account {}, which this is for, has the role {} and may no longer {}",
            p.number,
            p.role,
            match a {
                Action::ReuseEarlierWork => "reuse earlier runs",
                _ => "start runs",
            }
        )));
    }
    if let Goes::In(into) = &goes {
        may_go_in(app, &seen, req.options.values(), into.as_ref()).await?;
    }
    let mut launch = crate::launch::LaunchArgs {
        // This server's disk is not the disk of whoever launches.
        s3_only: app.sign_in.is_some(),
        closed: closed_folders(app, &seen).await?,
        connected: connected(app, &seen, &goes).await?,
        ..Default::default()
    };
    for (key, location) in &req.options {
        let key = key.trim_start_matches('-');
        let Some(o) = options.files.iter().find(|o| o.long() == key) else {
            return Err(Fail::Bad(format!(
                "{name} has no option --{key}. It takes:\n{}",
                crate::launch::describe(&options.files, &options.settings)
            )));
        };
        if launch.s3_only && !location.starts_with("s3://") {
            return Err(Fail::Bad(format!(
                "--{key} {location}: only s3:// files can be used on this server, not files on its own disk"
            )));
        }
        let location = crate::this_machine::from_home(location);
        match (&o.samplesheet, &o.input) {
            (Some(t), _) => launch.tables.insert(t.clone(), location),
            (None, Some(i)) => launch.inputs.insert(i.clone(), location),
            (None, None) => None,
        };
    }
    for (key, text) in &req.tables {
        let key = key.trim_start_matches('-');
        let Some(table) = options
            .files
            .iter()
            .find(|o| o.long() == key)
            .and_then(|o| o.samplesheet.clone())
        else {
            return Err(Fail::Bad(format!(
                "{name} has no samplesheet option --{key}. It takes:\n{}",
                crate::launch::describe(&options.files, &options.settings)
            )));
        };
        if req.options.keys().any(|k| k.trim_start_matches('-') == key) {
            return Err(Fail::Bad(format!(
                "--{key} is given both as a location and as text; give one"
            )));
        }
        if text.len() as u64 > engine::resolve::MAX_SAMPLESHEET_BYTES {
            return Err(Fail::Bad(format!(
                "the samplesheet for --{key} is over 64 MB"
            )));
        }
        let path = keep_samplesheet(app, text).await?;
        launch.tables.insert(table, path.display().to_string());
    }
    for (key, value) in &req.settings {
        // As the pipeline names it, or as typed in a terminal.
        let option = key.trim_start_matches('-').replace('_', "-");
        let known = options
            .settings
            .iter()
            .find(|s| s.name.as_str() == key || s.option.trim_start_matches('-') == option);
        let Some(s) = known else {
            return Err(Fail::Bad(format!(
                "{name} has no setting {key}. It takes:\n{}",
                crate::launch::describe(&options.files, &options.settings)
            )));
        };
        if launch
            .settings
            .insert(s.name.clone(), value.clone())
            .is_some()
        {
            return Err(Fail::Bad(format!("the setting {} is given twice", s.name)));
        }
    }
    Ok((target, launch))
}

/// Stores a samplesheet's text as a blob, and returns the local file
/// `<store>/samplesheets/<digest>.csv` that holds it.
async fn keep_samplesheet(app: &App, text: &str) -> Result<PathBuf, Fail> {
    let receipt = app
        .engine
        .blobs()
        .put_bytes(text.as_bytes().to_vec())
        .await
        .map_err(|e| Fail::Internal(format!("cannot keep the samplesheet: {e}")))?;
    let dir = app.cli.store.join("samplesheets");
    let path = dir.join(format!("{}.csv", receipt.digest.to_hex()));
    if !path.exists() {
        std::fs::create_dir_all(&dir).map_err(|e| Fail::Internal(e.to_string()))?;
        let tmp = dir.join(format!(".{}.tmp", ulid::Ulid::generate()));
        std::fs::write(&tmp, text).map_err(|e| Fail::Internal(e.to_string()))?;
        std::fs::rename(&tmp, &path).map_err(|e| Fail::Internal(e.to_string()))?;
    }
    Ok(path)
}

#[derive(Debug, Deserialize)]
struct FromFolderQuery {
    pipeline: String,
    option: Option<String>,
    location: String,
}

/// A samplesheet's columns, with rows paired from a folder's FASTQ files by
/// their names.
async fn table_from_folder(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Query(q): Query<FromFolderQuery>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::StartRun, Place::Somewhere)])?;
    let target = catalogue_target(&app, &q.pipeline).await?;
    let options = crate::launch::options_for(&target.spec)
        .map_err(|e| Fail::Bad(format!("{}: {e}", q.pipeline)))?;
    let sheets: Vec<_> = options
        .files
        .iter()
        .filter(|o| o.samplesheet.is_some())
        .collect();
    let option = match &q.option {
        Some(k) => sheets
            .iter()
            .find(|o| o.long() == k.trim_start_matches('-'))
            .copied(),
        None if sheets.len() == 1 => Some(sheets[0]),
        None => None,
    }
    .ok_or_else(|| {
        Fail::Bad(format!(
            "name one of {}'s samplesheet options: {}",
            q.pipeline,
            sheets
                .iter()
                .map(|o| o.option.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    // Only samplesheet options were kept above.
    let Some(table) = option.samplesheet.clone() else {
        return Err(Fail::Internal(format!(
            "{} is not a samplesheet",
            option.option
        )));
    };
    let spec_table = target.spec.tables.get(&table);
    if spec_table.and_then(|t| t.from_folder).is_none() {
        return Err(Fail::Bad(format!(
            "{}'s table {table} cannot be built from a folder: its pipeline does not allow it (from_folder); give a CSV file instead",
            q.pipeline
        )));
    }
    let file_columns = spec_table.map_or(0, |t| t.files.len());
    // Every file: a table built from some of them would leave samples out.
    let listing = list_for_launch(&app, &caller, &headers, &q.location, usize::MAX).await?;
    let lost: Vec<&str> = (listing.unusable.iter().map(String::as_str))
        .filter(|n| engine::sheets::is_fastq(n))
        .collect();
    if !lost.is_empty() {
        let more = lost.len().saturating_sub(5);
        return Err(Fail::Bad(format!(
            "these files in {} can't be read, so the table would leave samples out: {}{}. Each is a link to a file that isn't there, such as one on a disk that isn't connected, or has a name or size that elrio can't read. Fix or remove them, then build the rows again",
            q.location,
            lost.iter().take(5).copied().collect::<Vec<_>>().join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            },
        )));
    }
    let listing = listing.folder;
    let files: Vec<String> = listing.files.iter().map(|f| f.location.clone()).collect();
    let (rows, unpaired) = engine::sheets::pair(&files, file_columns);
    Ok(Json(engine::sheets::BuiltTable {
        option: option.long().to_owned(),
        columns: engine::sheets::columns(&target.spec, &table),
        table,
        location: listing.location,
        rows,
        unpaired,
    })
    .into_response())
}

/// Every problem with a launch's inputs, before it is resolved.
async fn problems(app: &App, req: &LaunchRequest, by: &Actor) -> Result<Vec<LaunchProblem>, Fail> {
    let (target, launch) = launch_args(app, req, by, true).await?;
    crate::commands::check_launch(&app.cli, &target, &launch, &app.engine)
        .await
        .map_err(|e| Fail::Bad(format!("{e:#}")))
}

/// A launch resolved, with its reuse plan and the images it waits for:
/// those not built yet have their builds started, and are pinned to
/// [`engine::builds::NOT_BUILT_YET`], so the plan can be previewed but not
/// run (ARCHITECTURE.md §6.7).
async fn prepare(
    app: &App,
    req: &LaunchRequest,
    asked_by: &Actor,
    preview: bool,
) -> Result<
    (
        Lockfile,
        Option<core_types::reuse::ReusePlan>,
        Vec<engine::launch::ImageWait>,
    ),
    Fail,
> {
    let (target, launch) = launch_args(app, req, asked_by, preview).await?;
    let reuse = match &req.reuse {
        Some(r) => crate::commands::reuse_plan(
            &crate::ReuseArgs {
                resume: r.resume.clone(),
                reuse_from: r.reuse_from.clone(),
                rerun: r.rerun.clone(),
                reuse_only: r.reuse_only.clone(),
            },
            app.engine.log(),
        )
        .await
        .map_err(|e| Fail::Bad(format!("{e:#}")))?,
        None => None,
    };
    let (lock, missing) = crate::commands::resolve_with_builds(
        &app.cli,
        &target,
        &launch,
        &app.engine,
        asked_by,
        crate::commands::Builds::Start,
    )
    .await
    .map_err(|e| Fail::Bad(format!("{e:#}")))?;
    let waiting_for = missing
        .iter()
        .map(|w| engine::launch::ImageWait {
            steps: w.steps.iter().map(|s| s.to_string()).collect(),
            tag: w.recipe.tag.clone(),
        })
        .collect();
    Ok((lock, reuse, waiting_for))
}

/// Starts a checked launch's run now, or, if images it needs are still
/// being built or an upgrade is replacing this machine, records it as
/// waiting and starts it after that. Says what it waits for.
async fn start_or_wait(
    app: &Shared,
    req: &LaunchRequest,
    before: &Lockfile,
    run_id: RunId,
    started_by: Option<Actor>,
    approved_by: Option<Actor>,
) -> Result<LaunchStarted, Fail> {
    let asked_by = started_by.clone().unwrap_or(Actor::Operator);
    let (lock, _, waiting_for) = prepare(app, req, &asked_by, false).await?;
    same_files(before, &lock)?;
    let held = crate::machine::launches_held();
    let answer = LaunchStarted {
        run_id,
        starting: false,
        waiting_for_upgrade: held,
        waiting_for: waiting_for.clone(),
    };
    if answer.waiting_for.is_empty() && !held {
        let (tell, told) = tokio::sync::oneshot::channel();
        let (app, request) = (app.clone(), req.clone());
        // On its own, so that it is followed to its end even if whoever
        // asked goes away.
        tokio::spawn(async move {
            let start = start_checked(
                &app,
                app.engine.log(),
                &request,
                &lock,
                run_id,
                started_by,
                approved_by,
            );
            start_and_tell(&app, run_id, &request, start, tell).await;
        });
        let starting = told
            .await
            .map_err(|_| Fail::Internal("the server stopped following the launch".into()))??;
        return Ok(LaunchStarted { starting, ..answer });
    }
    app.engine
        .log()
        .waiting_launches()
        .append(&engine::waiting::LaunchEvent::Waiting {
            run_id,
            request: req.clone(),
            before: Box::new(before.clone()),
            started_by,
            approved_by,
            waiting_for,
        })
        .await?;
    app.launch_waits.notify_one();
    Ok(answer)
}

/// How long someone who starts a run waits for it to start. Copying its
/// images first can take minutes, and until they are told otherwise, people
/// and agents take a launch without an answer for one that failed.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// Follows a run being started to its end, and tells whoever asked for it as
/// soon as it has started or failed to, or after [`ANSWER_WITHIN`] that it is
/// `starting`. From then on its page says how it goes
/// ([`engine::waiting::LaunchEvent::Starting`]).
async fn start_and_tell(
    app: &App,
    run_id: RunId,
    request: &LaunchRequest,
    start: impl Future<Output = Result<(), Fail>>,
    tell: tokio::sync::oneshot::Sender<Result<bool, Fail>>,
) {
    let starting = || app.starting.lock().unwrap_or_else(|p| p.into_inner());
    let mut start = std::pin::pin!(start);
    if let Ok(done) = tokio::time::timeout(ANSWER_WITHIN, &mut start).await {
        let _ = tell.send(done.map(|()| false));
        return;
    }
    starting().insert(run_id);
    let slow = engine::waiting::LaunchEvent::Starting {
        run_id,
        request: request.clone(),
    };
    let recorded = app.engine.log().waiting_launches().append(&slow).await;
    let done = match recorded {
        Ok(()) => {
            let _ = tell.send(Ok(true));
            start.await
        }
        // Its page could not say how it goes, so whoever asked waits.
        Err(e) => {
            tracing::warn!(error = %e, run = %run_id, "could not record that a run is starting");
            let done = start.await;
            let _ = tell.send(match &done {
                Ok(()) => Ok(false),
                Err(f) => Err(f.clone()),
            });
            done
        }
    };
    let event = match done {
        Ok(()) => engine::waiting::LaunchEvent::Started { run_id },
        Err(f) => engine::waiting::LaunchEvent::Failed {
            run_id,
            message: f.message(),
        },
    };
    // For as long as the database is away.
    let engine = app.engine.patient(CancellationToken::new());
    if let Err(e) = engine.log().waiting_launches().append(&event).await {
        tracing::warn!(error = %e, run = %run_id, "could not record how a launch went");
    }
    starting().remove(&run_id);
}

/// Waits for a launch's images to be built, joining their builds or
/// building them again if their process ended, then starts its run, as
/// whoever launched it, and records how it went. If an upgrade is replacing
/// this machine by then, it goes on waiting.
async fn wait_then_start(app: &Shared, w: &engine::waiting::Waiting) {
    let by = w.started_by.clone().unwrap_or(Actor::Operator);
    // Nobody waits for an answer here, so it outlasts a database that is away.
    let engine = app.engine.patient(CancellationToken::new());
    let started = async {
        let (target, launch) = launch_args(app, &w.request, &by, false).await?;
        let progress = |line: &str| tracing::info!(target: "elrio::build", "{line}");
        crate::commands::build_images(&app.cli, &target, &launch, &engine, &by, &progress)
            .await
            .map_err(|e| Fail::Bad(format!("{e:#}")))?;
        engine.log().install_id().await?;
        // Again: what its person may use can change during a long build.
        let (target, launch) = launch_args(app, &w.request, &by, false).await?;
        let lock = crate::commands::load_spec_and_resolve(
            &app.cli, &target, &launch, &engine, &by, &progress,
        )
        .await
        .map_err(|e| Fail::Bad(format!("{e:#}")))?;
        same_files(&w.before, &lock)?;
        // The run needs the database at once, so start it when it is there.
        engine.log().install_id().await?;
        // Replacing this machine would end the run.
        if crate::machine::launches_held() {
            return Ok(false);
        }
        // Someone may have stopped it during a long build.
        let launches = engine.log().waiting_launches();
        if launches.stopped(w.run_id).await?.is_some() {
            return Ok(false);
        }
        // While the database was away, another server may have taken it.
        if !engine.log().run_events(w.run_id).await?.is_empty() {
            return Ok(true);
        }
        start_checked(
            app,
            engine.log(),
            &w.request,
            &lock,
            w.run_id,
            w.started_by.clone(),
            w.approved_by.clone(),
        )
        .await
        .map(|()| true)
    }
    .await;
    let event = match started {
        Ok(false) => return,
        Ok(true) => engine::waiting::LaunchEvent::Started { run_id: w.run_id },
        Err(f) => engine::waiting::LaunchEvent::Failed {
            run_id: w.run_id,
            message: f.message(),
        },
    };
    if let Err(e) = engine.log().waiting_launches().append(&event).await {
        tracing::warn!(error = %e, run = %w.run_id, "could not record how a waiting launch went");
    }
}

/// How often the launches that wait are looked at.
const LOOK_FOR_WAITING: Duration = Duration::from_secs(5);

/// Starts the launches that wait, for as long as `elrio serve` runs: those
/// recorded here, by one that ended, or by one on a machine that an upgrade
/// is replacing, which may record them after this one is up. Of several
/// servers, one takes each launch (`WaitingLaunches::claim`).
async fn start_waiting(app: Shared) {
    let in_hand = Arc::new(std::sync::Mutex::new(BTreeSet::new()));
    let taken = |in_hand: &std::sync::Mutex<BTreeSet<RunId>>, run| {
        !in_hand
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(run)
    };
    loop {
        // While an upgrade holds them, they wait: a machine that is being
        // replaced leaves them to the new one.
        if !crate::machine::launches_held() {
            match app.engine.log().waiting_launches().open().await {
                Ok(open) => {
                    for w in open {
                        if taken(&in_hand, w.run_id) {
                            continue;
                        }
                        let (app, in_hand) = (app.clone(), in_hand.clone());
                        tokio::spawn(async move {
                            if let Err(e) = start_if_ours(&app, &w).await {
                                tracing::warn!(error = %e, run = %w.run_id, "could not take a waiting launch");
                            }
                            in_hand
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(&w.run_id);
                        });
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not read the waiting launches"),
            }
        }
        tokio::select! {
            () = tokio::time::sleep(LOOK_FOR_WAITING) => {}
            () = app.launch_waits.notified() => {}
        }
    }
}

/// Starts a waiting launch, unless another server has it in hand or is done
/// with it.
async fn start_if_ours(
    app: &Shared,
    w: &engine::waiting::Waiting,
) -> Result<(), engine::eventlog::EventLogError> {
    let log = app.engine.log();
    let launches = log.waiting_launches();
    if !launches.claim(w.run_id).await? {
        return Ok(());
    }
    let done = async {
        // Another may have started it since it was read, or ended after
        // starting it and before recording that.
        let state = launches.get(w.run_id).await?.map(|l| l.state);
        if state != Some(engine::launch::LaunchState::Waiting) {
            return Ok(());
        }
        if !log.run_events(w.run_id).await?.is_empty() {
            return launches
                .append(&engine::waiting::LaunchEvent::Started { run_id: w.run_id })
                .await;
        }
        wait_then_start(app, w).await;
        Ok(())
    }
    .await;
    launches.release(w.run_id).await?;
    done
}

async fn launch_preview(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(req): Json<LaunchRequest>,
) -> Result<Response, Fail> {
    check_project(&app, &caller, req.project.as_ref()).await?;
    let filed_in = check_analysis(&app, &caller, req.analysis, req.project.as_ref()).await?;
    // A preview reads files' names and sizes, and starts building images.
    caller.may(&[(Action::StartRun, Place::of(filed_in.as_ref()))])?;
    let by = caller.by(None)?;
    let problems = problems(&app, &req, &by).await?;
    if !problems.is_empty() {
        let n = problems.len();
        let error = format!(
            "{} has {n} problem{} with its inputs; fix them and preview again",
            req.pipeline,
            if n == 1 { "" } else { "s" }
        );
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(LaunchProblems { error, problems }),
        )
            .into_response());
    }
    let (lock, reuse, waiting_for) = prepare(&app, &req, &by, true).await?;
    // Workers have their own machines; only a run here is checked.
    let mut warnings = match app.launching {
        Some(Launching { workers: true, .. }) => Vec::new(),
        _ => app.engine.memory_warnings(&lock),
    };
    let reuse = match reuse {
        Some(plan) => {
            let other = crate::commands::other_settings(&app.engine, plan.from_run, &lock);
            let other = other.await.map_err(|e| Fail::Internal(format!("{e:#}")))?;
            warnings.extend(other);
            Some(app.engine.preview(&lock, plan).await?)
        }
        None => None,
    };
    let keys = lock
        .plan
        .tables
        .iter()
        .map(|(name, table)| {
            (
                name.to_string(),
                table.groups.keys().map(|k| k.to_string()).collect(),
            )
        })
        .collect();
    let files = lock
        .bindings
        .iter()
        .map(|(id, location)| PreviewFile {
            input: id.to_string(),
            location: location.clone(),
            size: match lock.plan.sources.get(id) {
                Some(SourcePin::Content { size, .. } | SourcePin::Remote { size, .. }) => *size,
                None => 0,
            },
        })
        .collect();
    let steps = engine::launch::step_counts(&lock.plan);
    let only_projects = match filed_in {
        Some(_) => None,
        None => only_projects(&app, &seeing(&app, &caller).await?, files_of(&lock)).await?,
    };
    let id = ulid::Ulid::generate().to_string();
    let preview = LaunchPreview {
        preview: id.clone(),
        pipeline: req.pipeline.clone(),
        pipeline_version: lock.pipeline_version.clone(),
        plan_hash: lock.plan_hash,
        keys,
        files,
        steps,
        settings: lock.settings_used(),
        left_out: lock.left_out.clone(),
        reuse,
        expires_ms: engine::live::now_ms() + PREVIEW_LIFE.as_millis() as i64,
        can_start: app.launching.is_some(),
        project: filed_in,
        analysis: req.analysis,
        only_projects,
        title: req.title.clone(),
        warnings,
        waiting_for,
    };
    let mut kept = app
        .previews
        .lock()
        .map_err(|_| Fail::Internal("previews lock poisoned".into()))?;
    kept.retain(|_, k| k.made.elapsed() < PREVIEW_LIFE);
    kept.insert(
        id,
        Kept {
            request: req,
            lock,
            made: Instant::now(),
        },
    );
    Ok(Json(preview).into_response())
}

/// The sources whose pins differ between two plans.
fn changed_sources(before: &Lockfile, now: &Lockfile) -> Vec<String> {
    let ids: BTreeSet<&SourceId> = before
        .plan
        .sources
        .keys()
        .chain(now.plan.sources.keys())
        .collect();
    ids.into_iter()
        .filter(|id| before.plan.sources.get(*id) != now.plan.sources.get(*id))
        .map(|id| id.to_string())
        .collect()
}

/// Starts a previewed launch as its own `elrio run`, and answers once its
/// run is in the history. One an agent asks for goes through the rules
/// first (ARCHITECTURE.md §15.1).
async fn launch(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(start): Json<LaunchStart>,
) -> Result<Response, Fail> {
    check_project(&app, &caller, start.project.as_ref()).await?;
    let mut kept = app
        .previews
        .lock()
        .map_err(|_| Fail::Internal("previews lock poisoned".into()))?
        .remove(&start.preview)
        .filter(|k| k.made.elapsed() < PREVIEW_LIFE)
        .ok_or_else(|| {
            Fail::NotFound(format!(
                "no preview {}: it was started already, is over an hour old, or elrio serve restarted; preview again",
                start.preview
            ))
        })?;
    if start.project.is_some() || start.analysis.is_some() {
        kept.request.project = start.project;
        kept.request.analysis = start.analysis;
    }
    let into = check_analysis(
        &app,
        &caller,
        kept.request.analysis,
        kept.request.project.as_ref(),
    )
    .await?;
    if start.title.is_some() {
        kept.request.title = start.title;
    }
    let mut actions = vec![Action::StartRun];
    if kept.request.reuse.is_some() {
        actions.push(Action::ReuseEarlierWork);
    }
    let reusing = if kept.request.reuse.is_some() {
        let mut from = Vec::new();
        for run in reused(&kept.request) {
            from.push(visible_run_at(&app, &caller, run).await?.1);
        }
        Some(from)
    } else {
        None
    };
    caller.may(&starting(&Place::of(into.as_ref()), reusing))?;
    let seen = seeing(&app, &caller).await?;
    may_go_in(&app, &seen, files_of(&kept.lock), into.as_ref()).await?;
    let by = caller.by(start.started_by)?;
    let lock = unchanged(&app, &kept.request, &kept.lock, &by).await?;
    let run_id = RunId::new();
    let agent = match by {
        agent @ Actor::Agent { .. } => agent,
        person => {
            let started =
                start_or_wait(&app, &kept.request, &lock, run_id, Some(person), None).await?;
            return Ok((StatusCode::CREATED, Json(started)).into_response());
        }
    };
    let request = RequestId::new();
    let pipeline = kept.request.pipeline.clone();
    let history = app.engine.log().requests();
    match core_types::permissions::decide(&actions) {
        Decision::Refused(refused) => {
            history
                .append(&RequestEvent::Refused {
                    request,
                    by: agent.clone(),
                    actions,
                    refused,
                    pipeline,
                    about: None,
                })
                .await?;
            Err(Fail::Forbidden(format!(
                "{agent} may never {refused} ({}): this team's rules do not allow it",
                refused.what().to_lowercase()
            )))
        }
        Decision::Allowed => {
            history
                .append(&RequestEvent::Allowed {
                    request,
                    by: agent.clone(),
                    actions,
                    run_id: Some(run_id),
                    pipeline,
                    about: None,
                })
                .await?;
            let started =
                start_or_wait(&app, &kept.request, &lock, run_id, Some(agent), None).await?;
            Ok((StatusCode::CREATED, Json(started)).into_response())
        }
        Decision::Ask => {
            let summary = summary(&app, &agent, &kept.request, &lock).await?;
            let asked = RequestEvent::Asked {
                request,
                by: agent.clone(),
                actions: actions.clone(),
                run_id: Some(run_id),
                pipeline,
                about: None,
            };
            let held = Held {
                pending: Pending::Launch {
                    request: Box::new(kept.request),
                    lock: Box::new(kept.lock),
                    run_id,
                },
                agent,
            };
            hold(&app, &asked, &summary, &held).await?;
            Ok(self::waiting(&app, request, Some(run_id), actions, summary))
        }
    }
}

/// Records a request that waits for a person, with what it would do.
async fn hold(app: &App, asked: &RequestEvent, summary: &str, held: &Held) -> Result<(), Fail> {
    let hold = serde_json::to_value(held)
        .map_err(|e| Fail::Internal(format!("cannot keep the request: {e}")))?;
    app.engine
        .log()
        .requests()
        .ask(asked, summary, &hold)
        .await?;
    Ok(())
}

/// Refuses a launch whose files changed since its preview. A plan that
/// waited for images is compared by its files and steps, since its images
/// were not pinned yet.
fn same_files(before: &Lockfile, now: &Lockfile) -> Result<(), Fail> {
    let waited = engine::builds::waits_for_images(before) || engine::builds::waits_for_images(now);
    let same = if waited {
        changed_sources(before, now).is_empty()
            && before.plan.steps.keys().eq(now.plan.steps.keys())
            && before.plan.later == now.plan.later
            && before.plan.settings == now.plan.settings
    } else {
        now.plan_hash == before.plan_hash
    };
    if same {
        return Ok(());
    }
    let changed = changed_sources(before, now);
    Err(Fail::Conflict(format!(
        "the launch's files changed since its preview: {}. Preview it again",
        if changed.is_empty() {
            "the pipeline itself".to_owned()
        } else {
            changed.join(", ")
        }
    )))
}

/// The plan of a previewed launch, resolved again: refused if any of its
/// files changed since.
async fn unchanged(
    app: &App,
    request: &LaunchRequest,
    before: &Lockfile,
    asked_by: &Actor,
) -> Result<Lockfile, Fail> {
    let (lock, _, _) = prepare(app, request, asked_by, false).await?;
    same_files(before, &lock)?;
    Ok(lock)
}

/// What a person is asked to agree to, such as "claude-code asks to start
/// rnaseq on 8 samples (24 files, 31.2 GB), reusing 3 steps from
/// RNASEQ-1".
async fn summary(
    app: &App,
    agent: &Actor,
    req: &LaunchRequest,
    lock: &Lockfile,
) -> Result<String, Fail> {
    let who = match agent {
        Actor::Agent { name, .. } => name.as_str(),
        _ => "an agent",
    };
    let samples: usize = lock.plan.tables.values().map(|t| t.groups.len()).sum();
    let bytes: u64 = lock
        .plan
        .sources
        .values()
        .map(|p| match p {
            SourcePin::Content { size, .. } | SourcePin::Remote { size, .. } => *size,
        })
        .sum();
    let mut text = format!(
        "{who} asks to start {} on {samples} sample{} ({} file{}, {})",
        req.pipeline,
        if samples == 1 { "" } else { "s" },
        lock.bindings.len(),
        if lock.bindings.len() == 1 { "" } else { "s" },
        human_bytes(bytes),
    );
    let chosen = lock.settings_used();
    let chosen = chosen.iter().filter(|(_, s)| s.changed());
    let chosen: Vec<String> = chosen
        .map(|(n, s)| format!("{n} {}", engine::settings::words(&s.value)))
        .collect();
    if !chosen.is_empty() {
        text.push_str(&format!(", with {}", chosen.join(", ")));
    }
    for w in engine::made::waiting_steps(&lock.plan) {
        if !matches!(w.tasks, HowMany::Exactly(_)) {
            text.push_str(&format!(", {} running {w}", w.name));
        }
    }
    let (_, plan, _) = prepare(app, req, agent, false).await?;
    if let Some(plan) = plan {
        let reused = app.engine.preview(lock, plan.clone()).await?.reused;
        text.push_str(&format!(
            ", reusing {reused} step{} from {}",
            if reused == 1 { "" } else { "s" },
            run_words(app, plan.from_run).await?
        ));
    }
    if let Some(a) = req.analysis {
        text.push_str(&format!(", in analysis {a}"));
    }
    if let Some(p) = &req.project {
        text.push_str(&format!(", in project {p}"));
    }
    if let Some(t) = req.title.as_deref().filter(|t| !t.trim().is_empty()) {
        text.push_str(&format!(", titled \"{}\"", t.trim()));
    }
    text.push_str(". Start it?");
    Ok(text)
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} bytes")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// Starts a run, or says why it did not start. `log` decides how long this
/// waits for a database that is away.
async fn start_checked(
    app: &App,
    log: &engine::eventlog::EventLog,
    req: &LaunchRequest,
    lock: &Lockfile,
    run_id: RunId,
    started_by: Option<Actor>,
    approved_by: Option<Actor>,
) -> Result<(), Fail> {
    // The last check, and the only one of every file, whoever asked.
    let into = launched_into(app, req).await?;
    may_go_in(app, &Seeing::All, files_of(lock), into.as_ref()).await?;
    // The run starts only after its images are copied, which can take
    // minutes, and its analysis may move meanwhile.
    let checked_for = (!app.data_buckets.is_empty()).then_some(into);
    let workers = app.launching.is_some_and(|l| l.workers);
    let started = start_run(
        app,
        log,
        req,
        lock,
        run_id,
        started_by,
        approved_by,
        checked_for,
        workers,
    )
    .await
    .map_err(|e| Fail::Internal(format!("{e:#}")))?;
    if !started {
        let log = app.cli.store.join("launches").join(format!("{run_id}.log"));
        let tail = std::fs::read_to_string(&log).unwrap_or_default();
        let tail: Vec<&str> = tail.lines().rev().take(10).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(Fail::Internal(format!(
            "the run did not start: {}",
            tail.join("\n")
        )));
    }
    Ok(())
}

/// What agents may do.
async fn permissions(State(app): State<Shared>, Extension(caller): Extension<Caller>) -> Response {
    let mut p = Permissions::starting();
    p.can_change = app.launching.is_some();
    p.can = caller.can(app.launching.is_some());
    p.account = caller.person().cloned();
    p.invites = app.cognito.is_some();
    p.local_files = local_files(&app);
    p.adds_versions = app.allow_catalogue && app.launching.is_some();
    Json(p).into_response()
}

/// Every upgrade of the install, newest first.
async fn upgrades(State(app): State<Shared>) -> Result<Response, Fail> {
    Ok(Json(app.engine.log().install().upgrades().await?).into_response())
}

/// Records an upgrade by `elrio cloud upgrade`: only by an admin, a person,
/// and only to the version this server runs (ARCHITECTURE.md §14.7).
async fn record_upgrade(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(u): Json<engine::launch::NewUpgrade>,
) -> Result<Response, Fail> {
    match &caller {
        Caller::Account(p) | Caller::CommandLine(p, _)
            if p.role == core_types::account::Role::Admin => {}
        Caller::Account(p) | Caller::CommandLine(p, _) => {
            return Err(Fail::Forbidden(format!(
                "only an admin can upgrade this install, and {}'s role is {}",
                p.name,
                p.role.name()
            )));
        }
        Caller::Agent { .. } => {
            return Err(Fail::Forbidden(
                "an agent cannot upgrade an install: an admin does, with elrio cloud upgrade"
                    .into(),
            ));
        }
        Caller::Local => {}
    }
    if u.to != core_types::VERSION {
        return Err(Fail::Conflict(format!(
            "this server runs elrio {}, not {}",
            core_types::VERSION,
            u.to
        )));
    }
    let by = caller.by(None)?;
    let install = app.engine.log().install();
    install.record_upgrade(u.from.as_deref(), &u.to, by).await?;
    let latest = install.upgrades().await?.into_iter().next();
    Ok((StatusCode::CREATED, Json(latest)).into_response())
}

/// Records `elrio cloud down` before the server goes, or `elrio cloud up`
/// once it is back: only by an admin, a person, on the version this server
/// runs (ARCHITECTURE.md §14.7).
async fn record_install_change(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(c): Json<engine::launch::NewInstallChange>,
) -> Result<Response, Fail> {
    match &caller {
        Caller::Account(p) | Caller::CommandLine(p, _)
            if p.role == core_types::account::Role::Admin => {}
        Caller::Account(p) | Caller::CommandLine(p, _) => {
            return Err(Fail::Forbidden(format!(
                "only an admin can take this install down or bring it back, and {}'s role is {}",
                p.name,
                p.role.name()
            )));
        }
        Caller::Agent { .. } => {
            return Err(Fail::Forbidden(
                "an agent cannot take an install down or bring it back: an admin does, with elrio cloud"
                    .into(),
            ));
        }
        Caller::Local => {}
    }
    if c.version != core_types::VERSION {
        return Err(Fail::Conflict(format!(
            "this server runs elrio {}, not {}",
            core_types::VERSION,
            c.version
        )));
    }
    let by = caller.by(None)?;
    let done = app
        .engine
        .log()
        .install()
        .record_change(c.change, &c.version, by)
        .await?;
    Ok((StatusCode::CREATED, Json(done)).into_response())
}

/// The logged-in person, for managing their own agents' keys: never an
/// agent, and only on a server with logins.
fn key_owner(caller: &Caller) -> Result<&engine::accounts::Account, Fail> {
    match caller {
        // The guard refuses every change from a command line.
        Caller::Account(p) | Caller::CommandLine(p, _) => Ok(p),
        Caller::Agent { .. } => Err(Fail::Forbidden(
            "an agent cannot make or cancel keys, even with its person's: a logged-in person does, on the Agents page".into(),
        )),
        Caller::Local => Err(Fail::Bad(
            "keys are for a server with logins: on a laptop, agents need none".into(),
        )),
    }
}

/// Whom the directory switch lets in (§19).
async fn directory(State(app): State<Shared>) -> Result<Response, Fail> {
    let domain = app.engine.log().accounts().directory().await?;
    Ok(Json(engine::launch::Directory { domain }).into_response())
}

/// Lets in anyone the sign-in service vouches for at the company's domain.
async fn open_directory(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(d): Json<engine::launch::OpenDirectory>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let by = caller.by(None)?;
    let domain = app
        .engine
        .log()
        .accounts()
        .open_directory(&d.domain, by)
        .await?;
    Ok(Json(engine::launch::Directory {
        domain: Some(domain),
    })
    .into_response())
}

/// Lets nobody new in through the directory.
async fn close_directory(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let by = caller.by(None)?;
    app.engine.log().accounts().close_directory(by).await?;
    Ok(Json(engine::launch::Directory { domain: None }).into_response())
}

/// The logged-in person's agents' keys (§19).
async fn agent_keys(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    // Without logins there are no keys.
    if matches!(caller, Caller::Local) {
        return Ok(Json(Vec::<engine::accounts::AgentKey>::new()).into_response());
    }
    let p = key_owner(&caller)?;
    Ok(Json(app.engine.log().accounts().keys(p.number).await?).into_response())
}

/// Makes a key for an agent acting for the logged-in person, shown once.
async fn new_key(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(k): Json<engine::launch::NewKey>,
) -> Result<Response, Fail> {
    let p = key_owner(&caller)?;
    let (key, token) = app
        .engine
        .log()
        .accounts()
        .make_key(p.number, &k.agent, Actor::Account { account: p.number })
        .await?;
    let made = engine::launch::MadeKey { key, token };
    Ok((StatusCode::CREATED, Json(made)).into_response())
}

/// Hands a key to the laptop that ran `elrio login --agent`, through the
/// logged-in person's browser: a code, which the browser takes to the laptop.
async fn hand_off_key(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(k): Json<engine::launch::KeyHandOff>,
) -> Result<Response, Fail> {
    let p = key_owner(&caller)?;
    let code = app
        .engine
        .log()
        .accounts()
        .hand_off_key_at(
            p.number,
            &k.agent,
            k.as_person,
            &k.challenge,
            engine::live::now_ms(),
        )
        .await?;
    let front = app.sign_in.as_ref().and_then(|s| s.front.clone());
    let handed = engine::launch::HandedOff { code, front };
    Ok((StatusCode::CREATED, Json(handed)).into_response())
}

/// `elrio login` collecting the key the browser handed off. The code and
/// its verifier are the proof, so this needs no login.
async fn collect_key(
    State(app): State<Shared>,
    Json(c): Json<engine::launch::CollectKey>,
) -> Result<Response, Fail> {
    let made = app
        .engine
        .log()
        .accounts()
        .collect_key_at(&c.code, &c.verifier, engine::live::now_ms())
        .await?
        .ok_or_else(|| {
            Fail::Forbidden(
                "this code does not work: it was used, it lapsed after 5 minutes, or it is for another computer. Run elrio login again".into(),
            )
        })?;
    let made = engine::launch::MadeKey {
        key: made.0,
        token: made.1,
    };
    Ok((StatusCode::CREATED, Json(made)).into_response())
}

/// Cancels one of the logged-in person's keys.
async fn cancel_key(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Response, Fail> {
    let p = key_owner(&caller)?;
    let accounts = app.engine.log().accounts();
    let key = accounts
        .keys(p.number)
        .await?
        .into_iter()
        .find(|k| k.id == id)
        .ok_or_else(|| Fail::NotFound(format!("{} has no key {id}", p.name)))?;
    accounts
        .cancel_key(p.number, &id, Actor::Account { account: p.number })
        .await?;
    Ok(Json(key).into_response())
}

/// Every account that may log in, and that could once (§19).
async fn accounts(State(app): State<Shared>) -> Result<Response, Fail> {
    Ok(Json(app.engine.log().accounts().list().await?).into_response())
}

/// A person by the account number in a path.
/// An account by the number or email in a path or body.
async fn find_account(app: &App, account: &str) -> Result<engine::accounts::Account, Fail> {
    app.engine
        .log()
        .accounts()
        .find(account)
        .await?
        .ok_or_else(|| Fail::NotFound(format!("there is no account {account}")))
}

/// Adds a person; with Cognito, makes their account there first, which
/// emails them an invite, so that nobody is added whose invite failed.
async fn add_account(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(p): Json<engine::launch::NewAccount>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let by = caller.by(None)?;
    let accounts = app.engine.log().accounts();
    let email = p.email.trim().to_lowercase();
    if accounts.find(&email).await?.is_some_and(|x| !x.removed) {
        return Err(Fail::Bad(format!("{email} is already on the list")));
    }
    if let Some(c) = &app.cognito {
        c.invite(&email)
            .await
            .map_err(|e| Fail::Upstream(format!("{email} was not added: {e:#}")))?;
    }
    let person = accounts.add(&email, &p.name, p.role, by).await?;
    Ok((StatusCode::CREATED, Json(person)).into_response())
}

/// Gives a person another role.
async fn account_role(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(account): Path<String>,
    Json(r): Json<engine::launch::AccountRole>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let by = caller.by(None)?;
    let person = find_account(&app, &account).await?;
    let accounts = app.engine.log().accounts();
    accounts.set_role(person.number, r.role, by).await?;
    Ok(Json(find_account(&app, &account).await?).into_response())
}

/// Removes a person, ending their logins; with Cognito, also switches off
/// their account there.
async fn remove_account(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(account): Path<String>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let by = caller.by(None)?;
    let person = find_account(&app, &account).await?;
    app.engine
        .log()
        .accounts()
        .remove(person.number, by)
        .await?;
    if let Some(c) = &app.cognito {
        c.disable(&person.email).await.map_err(|e| {
            Fail::Upstream(format!(
                "{} was removed from elrio, but their Cognito account is still on: {e:#}",
                person.name
            ))
        })?;
    }
    Ok(Json(find_account(&app, &account).await?).into_response())
}

/// Emails an account's Cognito invite again, with a new first password:
/// a first password lasts 7 days.
async fn send_invite(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(account): Path<String>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::ManageAccounts, Place::Server)])?;
    let person = find_account(&app, &account).await?;
    let Some(c) = &app.cognito else {
        return Err(Fail::Conflict(format!(
            "this server's sign-in service sends no invites: ask {} to sign in with their usual account",
            person.name
        )));
    };
    if person.removed {
        return Err(Fail::Conflict(format!(
            "{} was removed: add them again to let them in",
            person.name
        )));
    }
    match c.resend(&person.email).await {
        Ok(()) => Ok(Json(person).into_response()),
        Err(crate::cognito::Resend::Chosen) => Err(Fail::Conflict(format!(
            "{} has already chosen a password, so there is no invite to send: they can choose a new one with Forgot your password? on the sign-in page",
            person.name
        ))),
        Err(crate::cognito::Resend::Failed(e)) => Err(Fail::Upstream(format!(
            "Cognito did not send {}'s invite: {e:#}",
            person.name
        ))),
    }
}

/// A cookie that ends now.
fn gone(name: &str) -> String {
    format!("{name}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// Ends this browser's login.
async fn sign_out(State(app): State<Shared>, headers: HeaderMap) -> Result<Response, Fail> {
    if let Some(token) = login::cookie(&headers, login::LOGIN_COOKIE) {
        app.engine.log().accounts().end_login(&token).await?;
    }
    let mut res = (
        [(header::SET_COOKIE, gone(login::LOGIN_COOKIE))],
        Json(engine::launch::SignedOut {
            sign_in: "/sign-in".into(),
        }),
    )
        .into_response();
    if app.sign_in.as_ref().is_some_and(|s| s.front.is_some()) {
        for name in login::FRONT_COOKIES {
            if let Ok(v) = HeaderValue::from_str(&format!("{}; Secure", gone(name))) {
                res.headers_mut().append(header::SET_COOKIE, v);
            }
        }
    }
    Ok(res)
}

#[derive(Debug, Deserialize)]
struct SignInQuery {
    #[serde(rename = "return")]
    back_to: Option<String>,
}

/// Sends the browser to the sign-in service.
async fn sign_in_start(State(app): State<Shared>, Query(q): Query<SignInQuery>) -> Response {
    let Some(s) = &app.sign_in else {
        return Redirect::to("/").into_response();
    };
    match s.start(login::safe_path(q.back_to.as_deref())) {
        Ok((url, state)) => {
            let secure = if s.secure() { "; Secure" } else { "" };
            let flow = format!(
                "{}={state}; Path=/sign-in; HttpOnly; SameSite=Lax; Max-Age=600{secure}",
                login::FLOW_COOKIE
            );
            ([(header::SET_COOKIE, flow)], Redirect::to(&url)).into_response()
        }
        Err(e) => Fail::Internal(e.to_string()).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct SignInDone {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// A plain page that says why signing in did not work.
fn refused_page(message: &str) -> Response {
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    (
        StatusCode::FORBIDDEN,
        axum::response::Html(format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Not signed in</title></head><body><main><h1>Not signed in</h1><p data-field="sign-in-problem">{escaped}</p><p><a href="/sign-in">Try again</a></p></main></body></html>"#
        )),
    )
        .into_response()
}

/// The sign-in service sends the browser back here: elrio checks who it
/// says signed in, and whether they are on the list.
async fn sign_in_done(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<SignInDone>,
) -> Response {
    let Some(s) = &app.sign_in else {
        return Redirect::to("/").into_response();
    };
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return refused_page(&format!(
            "The sign-in service did not sign you in{}.",
            q.error.map_or_else(String::new, |e| format!(": {e}"))
        ));
    };
    let browser = login::cookie(&headers, login::FLOW_COOKIE);
    let signed = match s.finish(&code, &state, browser.as_deref()).await {
        Ok(signed) => signed,
        Err(message) => return refused_page(&format!("Signing in did not work: {message}.")),
    };
    let accounts = app.engine.log().accounts();
    let found = match accounts
        .signed_in(
            &signed.issuer,
            &signed.subject,
            signed.email.as_deref(),
            signed.email_verified,
        )
        .await
    {
        Ok(found) => found,
        Err(e) => return Fail::Internal(e.to_string()).into_response(),
    };
    // Not on the list: the open directory may let them join, as a member.
    let found = match (found, accounts.directory().await) {
        (Some(p), _) => Ok(Some(p)),
        (None, Ok(Some(domain))) if crate::sign_in::may_join(&signed, &domain) => accounts
            .join(
                &signed.issuer,
                &signed.subject,
                signed.email.as_deref().unwrap_or_default(),
                signed.name.as_deref(),
            )
            .await
            .map(Some)
            .or_else(|e| match e {
                engine::eventlog::EventLogError::Refused(m) => {
                    tracing::info!("not joined through the directory: {m}");
                    Ok(None)
                }
                other => Err(other),
            }),
        (None, Ok(_)) => Ok(None),
        (None, Err(e)) => Err(e),
    };
    let person = match found {
        Ok(Some(p)) => p,
        Ok(None) => {
            let who = signed.email.unwrap_or_else(|| "this account".into());
            return refused_page(&format!(
                "{who} is not on this elrio's list of accounts, or the sign-in service has not checked that email address. Ask an admin to add you."
            ));
        }
        Err(e) => return Fail::Internal(e.to_string()).into_response(),
    };
    let token = match accounts.start_login(person.number).await {
        Ok(t) => t,
        Err(e) => return Fail::Internal(e.to_string()).into_response(),
    };
    let secure = if s.secure() { "; Secure" } else { "" };
    let max_age = engine::accounts::LOGIN_LIFE_MS / 1000;
    let login_cookie = format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}",
        login::LOGIN_COOKIE
    );
    let flow = format!(
        "{}=; Path=/sign-in; HttpOnly; SameSite=Lax; Max-Age=0",
        login::FLOW_COOKIE
    );
    let mut res = Redirect::to(&signed.back_to).into_response();
    for c in [login_cookie, flow] {
        if let Ok(v) = header::HeaderValue::from_str(&c) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    res
}

/// Which of a version's images are built, and which are not yet
/// (ARCHITECTURE.md §6.7).
async fn version_images(
    State(app): State<Shared>,
    Path((name, version)): Path<(String, String)>,
) -> Result<Response, Fail> {
    let (built, missing) = images_of(&app, &name, &version).await?;
    Ok(Json(engine::launch::VersionImages {
        built: built.iter().map(image_wait).collect(),
        missing: missing.iter().map(image_wait).collect(),
    })
    .into_response())
}

fn image_wait(w: &engine::builds::Wanted) -> engine::launch::ImageWait {
    engine::launch::ImageWait {
        steps: w.steps.iter().map(|s| s.to_string()).collect(),
        tag: w.recipe.tag.clone(),
    }
}

/// The images a version builds: those built already, and those not.
async fn images_of(
    app: &App,
    name: &str,
    version: &str,
) -> Result<(Vec<engine::builds::Wanted>, Vec<engine::builds::Wanted>), Fail> {
    let named = format!("{name}@{version}");
    if crate::launch::catalogue_name(&named).is_none() {
        return Err(Fail::Bad(format!(
            "{named:?} is not a pipeline in the catalogue"
        )));
    }
    let wanted = crate::commands::version_images(&app.cli, &app.engine, name, version)
        .await
        .map_err(|e| Fail::NotFound(format!("{e:#}")))?;
    let (built, missing) = app.engine.built_already(&wanted).await?;
    let there = |w: &engine::builds::Wanted| built.contains_key(&w.recipe.tag);
    Ok((wanted.into_iter().filter(there).collect(), missing))
}

/// Starts builds of a version's images that are not built yet
/// (ARCHITECTURE.md §6.7). Building uses machines, as running does, so it
/// needs the role that starts runs.
async fn build_images(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path((name, version)): Path<(String, String)>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::StartRun, Place::Somewhere)])?;
    let by = caller.by(None)?;
    let (building, built) = start_version_builds(&app, &name, &version, by).await?;
    Ok(Json(engine::launch::ImagesBuilding { building, built }).into_response())
}

/// Starts the builds a version's images need; the images building and
/// those built already.
async fn start_version_builds(
    app: &App,
    name: &str,
    version: &str,
    by: Actor,
) -> Result<
    (
        Vec<engine::launch::ImageWait>,
        Vec<engine::launch::ImageWait>,
    ),
    Fail,
> {
    let named = format!("{name}@{version}");
    if crate::launch::catalogue_name(&named).is_none() {
        return Err(Fail::Bad(format!(
            "{named:?} is not a pipeline in the catalogue"
        )));
    }
    let target = catalogue_target(app, &named).await?;
    welcome(app, &target.spec).map_err(|e| Fail::Bad(format!("{named}: {e}")))?;
    let (built, missing) = images_of(app, name, version).await?;
    let building = missing.iter().map(image_wait).collect();
    let done = built.iter().map(image_wait).collect();
    if !missing.is_empty() {
        crate::commands::start_builds(&app.engine, missing, by);
    }
    Ok((building, done))
}

/// What to know of a run being started by a server that has ended since. The
/// run may go on without it.
const NOBODY_FOLLOWS: &str = "elrio serve restarted while this run was starting, so it cannot tell whether it still will. If it does, it shows here. Look again in a few minutes before you start it again";

/// A launch that did not start at once, for whoever may see its run.
async fn waiting_launch(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Response, Fail> {
    let missing = || Fail::NotFound(format!("no launch waited for images as run {id}"));
    let run: RunId = id.parse().map_err(|_| missing())?;
    // Before its history is read, which says how it went once it is over.
    let followed = {
        let starting = app.starting.lock().unwrap_or_else(|p| p.into_inner());
        starting.contains(&run)
    };
    let mut view = app
        .engine
        .log()
        .waiting_launches()
        .get(run)
        .await?
        .ok_or_else(missing)?;
    let seen = seeing(&app, &caller).await?;
    if !seen.project(project_of_run(&app, run).await?.as_ref()) {
        return Err(missing());
    }
    // Without its server nobody records how a start went, and a server that
    // lost the database may have missed it. A run with a history started.
    let unsure = view.state == LaunchState::Starting && !followed;
    if unsure || view.state == LaunchState::Failed {
        if !app.engine.log().run_events(run).await?.is_empty() {
            view.state = LaunchState::Started;
            view.message = None;
        } else if unsure {
            view.message = Some(NOBODY_FOLLOWS.into());
        }
    }
    Ok(Json(view).into_response())
}

/// The project a run is in, or would be in once its launch starts it.
async fn project_of_run(
    app: &App,
    run: RunId,
) -> Result<Option<core_types::project::ProjectKey>, Fail> {
    let log = app.engine.log();
    match log.waiting_launches().request(run).await? {
        Some(asked) if log.run_events(run).await?.is_empty() => launched_into(app, &asked).await,
        _ => Ok(log.run_place(run).await?.project),
    }
}

/// The runs whose work a launch reuses, as it names them.
fn reused(asked: &LaunchRequest) -> impl Iterator<Item = &String> {
    let r = asked.reuse.iter();
    r.flat_map(|r| r.resume.iter().chain(&r.reuse_from))
}

/// The project a launch's run would be in, given or through its analysis.
async fn launched_into(
    app: &App,
    asked: &LaunchRequest,
) -> Result<Option<core_types::project::ProjectKey>, Fail> {
    match asked.analysis {
        Some(n) => project_of_analysis(app, n).await,
        None => Ok(asked.project.clone()),
    }
}

async fn project_of_analysis(
    app: &App,
    n: core_types::project::AnalysisNumber,
) -> Result<Option<core_types::project::ProjectKey>, Fail> {
    let found = app.engine.log().analyses().get(n).await?;
    Ok(found.and_then(|a| a.project))
}

/// Whether a request is the caller's to see (ARCHITECTURE.md §19): their
/// own agent's, or one that names only projects they see. One that
/// [`request_asks`] cannot read is for its own person and admins.
async fn request_seen(
    app: &App,
    caller: &Caller,
    seen: &Seeing,
    r: &RequestView,
    held: Option<&serde_json::Value>,
) -> Result<bool, Fail> {
    if matches!(seen, Seeing::All) {
        return Ok(true);
    }
    let theirs = match &r.by {
        Actor::Agent { for_account, .. } => *for_account,
        Actor::Account { account } => Some(*account),
        _ => None,
    };
    if theirs.is_some() && theirs == caller.person().map(|p| p.number) {
        return Ok(true);
    }
    Ok(request_asks(app, r, held)
        .await?
        .is_some_and(|asks| !asks.is_empty() && asks.iter().all(|(_, at)| seen.place(at))))
}

/// What a request would do and where, read from what it holds. None for one
/// that cannot be read that way, such as a filing already answered, whose
/// words may name a project the run has left since.
async fn request_asks(
    app: &App,
    r: &RequestView,
    held: Option<&serde_json::Value>,
) -> Result<Option<Vec<Ask>>, Fail> {
    let log = app.engine.log();
    let held = held.and_then(|h| serde_json::from_value::<Held>(h.clone()).ok());
    let each = |at: Place| r.actions.iter().map(|a| (*a, at.clone())).collect();
    let asks: Vec<Ask> = match (held.map(|h| h.pending), r.run_id) {
        (Some(Pending::AddVersion { .. }), _) => each(Place::Server),
        (
            Some(Pending::Launch {
                request, run_id, ..
            }),
            _,
        ) => {
            let into = if log.run_events(run_id).await?.is_empty() {
                launched_into(app, &request).await?
            } else {
                log.run_place(run_id).await?.project
            };
            // Its results would hold those of the runs it reuses.
            let mut from = Vec::new();
            for run in reused(&request) {
                let run = match parse_run(app, run).await {
                    Ok(run) => run,
                    Err(Fail::Bad(_) | Fail::NotFound(_)) => return Ok(None),
                    Err(f) => return Err(f),
                };
                from.push(Place::of(log.run_place(run).await?.project.as_ref()));
            }
            let reusing = request.reuse.is_some().then_some(from);
            starting(&Place::of(into.as_ref()), reusing)
        }
        (Some(Pending::File { run, filing, .. }), _) if r.state == RequestState::Waiting => {
            let to = match filing {
                engine::eventlog::Filing::Project(p) => p,
                engine::eventlog::Filing::Analysis(Some(n)) => project_of_analysis(app, n).await?,
                engine::eventlog::Filing::Analysis(None) => None,
            };
            let from = Place::of(log.run_place(run).await?.project.as_ref());
            let to = Place::of(to.as_ref());
            r.actions
                .iter()
                .flat_map(|a| moving(*a, &from, &to))
                .collect()
        }
        (Some(Pending::FileAnalysis { number, project }), _)
            if r.state == RequestState::Waiting =>
        {
            let from = Place::of(project_of_analysis(app, number).await?.as_ref());
            moving(Action::FileAnalysis, &from, &Place::of(project.as_ref())).to_vec()
        }
        (Some(Pending::Stop { run } | Pending::CleanUp { run }), _) => {
            each(Place::of(project_of_run(app, run).await?.as_ref()))
        }
        // One the rules allowed at once, about a run: a start, or a title.
        (None, Some(run))
            if r.state == RequestState::Allowed && !log.run_events(run).await?.is_empty() =>
        {
            each(Place::of(log.run_place(run).await?.project.as_ref()))
        }
        _ => return Ok(None),
    };
    Ok(Some(asks))
}

/// Image builds (ARCHITECTURE.md §6.7).
/// Builds belong to no project: anyone who may read sees them all.
async fn builds(State(app): State<Shared>) -> Result<Response, Fail> {
    let all = app.engine.log().builds().list().await?;
    Ok(Json::<Vec<engine::builds::BuildView>>(all).into_response())
}

async fn build(State(app): State<Shared>, Path(id): Path<String>) -> Result<Response, Fail> {
    let missing = || Fail::NotFound(format!("no build {id}"));
    let build: core_types::ids::BuildId = id.parse().map_err(|_| missing())?;
    let detail = app.engine.build_detail(build).await?.ok_or_else(missing)?;
    Ok(Json(detail).into_response())
}

/// Agents' requests, newest first. One no longer held here has lapsed.
async fn requests(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, Fail> {
    let mut all = app
        .engine
        .log()
        .requests()
        .all(engine::live::now_ms())
        .await?;
    let seen = seeing(&app, &caller).await?;
    if !matches!(seen, Seeing::All) {
        let holds = app.engine.log().requests().holds().await?;
        let mut kept = Vec::new();
        for r in all {
            let held = holds.get(&r.request.to_string());
            if request_seen(&app, &caller, &seen, &r, held).await? {
                kept.push(r);
            }
        }
        all = kept;
    }
    Ok(Json::<Vec<RequestView>>(all).into_response())
}

/// A person's answer to a waiting request; yes starts its run.
async fn answer(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(request): Path<String>,
    Json(mut a): Json<RequestAnswer>,
) -> Result<Response, Fail> {
    let request: RequestId = request
        .parse()
        .map_err(|_| Fail::Bad(format!("{request} is not a request id")))?;
    if matches!(caller, Caller::Agent { .. }) {
        return Err(Fail::Forbidden(ONLY_A_PERSON_ANSWERS.into()));
    }
    if a.by.is_agent() {
        return Err(Fail::Forbidden(
            "an agent cannot answer a request, its own or another's: a person answers in a prompt from the agent's app, or with elrio approve".into(),
        ));
    }
    // One answer at a time, so that each request is answered once.
    let _answering = app.answering.lock().await;
    let history = app.engine.log().requests();
    let gone = || {
        Fail::NotFound(format!(
            "no request {request} is waiting: it was answered already, or has lapsed (a request waits 7 days)"
        ))
    };
    let view = history
        .get(request, engine::live::now_ms())
        .await?
        .filter(|v| v.state == RequestState::Waiting)
        .ok_or_else(gone)?;
    // One about a project they do not see is, to them, not there.
    let held = history.hold(request).await?;
    let seen = seeing(&app, &caller).await?;
    if !request_seen(&app, &caller, &seen, &view, held.as_ref()).await? {
        return Err(gone());
    }
    // With logins, only a person whose role allows it answers, and the
    // history names them; a prompt in an agent's app does not count.
    if let Caller::Account(p) = &caller {
        let asks = request_asks(&app, &view, held.as_ref()).await?;
        caller.may(&asks.ok_or_else(|| {
            Fail::Internal(format!(
                "request {request} cannot be read: what it would do is unclear"
            ))
        })?)?;
        a.by = Actor::Account { account: p.number };
    }
    let w: Held = serde_json::from_value(held.ok_or_else(gone)?)
        .map_err(|e| Fail::Internal(format!("request {request} cannot be read: {e}")))?;
    // Only the person whose command line asked knows whether they typed it.
    if let (Actor::Account { account }, Caller::Account(p)) = (&w.agent, &caller)
        && a.approved
        && *account != p.number
    {
        return Err(Fail::Forbidden(format!(
            "this came from account {account}'s own command line, so only they can approve it, on the web"
        )));
    }
    let kind = w.pending.kind().to_owned();
    let answered = |run_id, project, analysis| RequestAnswered {
        request,
        approved: true,
        run_id,
        project,
        analysis,
        kind: kind.clone(),
        starting: false,
    };
    if !a.approved {
        history
            .append(&RequestEvent::Answered {
                request,
                approved: false,
                by: a.by,
            })
            .await?;
        let declined = RequestAnswered {
            approved: false,
            ..answered(None, None, None)
        };
        return Ok(Json(declined).into_response());
    }
    let yes = RequestEvent::Answered {
        request,
        approved: true,
        by: a.by.clone(),
    };
    let log = app.engine.log();
    match w.pending {
        Pending::Launch {
            request: launch,
            lock: before,
            run_id,
        } => {
            unchanged(&app, &launch, &before, &w.agent).await?;
            history.append(&yes).await?;
            let by = Some(w.agent);
            let s = start_or_wait(&app, &launch, &before, run_id, by, Some(a.by)).await?;
            let not_yet = s.starting || s.waiting_for_upgrade || !s.waiting_for.is_empty();
            let answer = RequestAnswered {
                starting: not_yet,
                ..answered(Some(run_id), None, None)
            };
            Ok(Json(answer).into_response())
        }
        Pending::File { run, filing, .. } => {
            let _still = log.analyses().hold_still().await?;
            let to = match &filing {
                engine::eventlog::Filing::Project(p) => p.clone(),
                engine::eventlog::Filing::Analysis(Some(n)) => {
                    project_of_analysis(&app, *n).await?
                }
                engine::eventlog::Filing::Analysis(None) => log.run_place(run).await?.project,
            };
            if log.run_place(run).await?.project != to {
                may_move(&app, &seen, run, to.as_ref()).await?;
            }
            history.append(&yes).await?;
            log.file_run(run, filing, Some(w.agent)).await?;
            let place = log.run_place(run).await?;
            Ok(Json(answered(Some(run), place.project, place.analysis)).into_response())
        }
        Pending::FileAnalysis { number, project } => {
            let _still = log.analyses().hold_still().await?;
            may_move_analysis(&app, &seen, number, project.as_ref()).await?;
            history.append(&yes).await?;
            log.analyses()
                .file(number, project.as_ref(), Some(w.agent))
                .await?;
            Ok(Json(answered(None, project, Some(number))).into_response())
        }
        Pending::Stop { run } => {
            still_may(&app, &w.agent, Action::StopRun, run).await?;
            history.append(&yes).await?;
            log.stop_run(run, w.agent, Some(a.by)).await?;
            Ok(Json(answered(Some(run), None, None)).into_response())
        }
        Pending::CleanUp { run } => {
            still_may(&app, &w.agent, Action::CleanUpRun, run).await?;
            // Checked first: if it can't be done now, such as while a run
            // reuses it, the request still waits.
            app.engine.cleanup_preview(run).await?;
            history.append(&yes).await?;
            let by = Cleaner::Asked {
                by: w.agent,
                approved_by: Some(a.by),
            };
            clean_up_now(&app, run, by).await?;
            Ok(Json(answered(Some(run), None, None)).into_response())
        }
        Pending::AddVersion { add } => {
            if !app.allow_catalogue {
                return Err(Fail::Forbidden(
                    "adding pipelines is off: start elrio serve with --allow-catalogue to let it fetch new versions".into(),
                ));
            }
            // Fetched first: if it fails, the request still waits, and the
            // person sees why and can decline it.
            add_and_build(&app, &add, w.agent).await?;
            history.append(&yes).await?;
            Ok(Json(answered(None, None, None)).into_response())
        }
    }
}

/// Refuses what the person behind `by` may no longer ask for: since
/// they did, they may have been taken off the run's project, or given
/// another role. Nobody else's yes changes that.
async fn still_may(app: &App, by: &Actor, action: Action, run: RunId) -> Result<(), Fail> {
    let Some(p) = person_behind(app, by).await? else {
        return Ok(());
    };
    let seen = seeing_as(app, Some(&p)).await?;
    let at = Place::of(project_of_run(app, run).await?.as_ref());
    if p.role.allows(action, &at) && seen.place(&at) {
        return Ok(());
    }
    Err(Fail::Forbidden(format!(
        "account {}, which this is for, may no longer {} this run",
        p.number,
        match action {
            Action::CleanUpRun => "clean up",
            _ => "stop",
        }
    )))
}

/// Applies the rules to a change an agent asks for that starts no run
/// (ARCHITECTURE.md §18): allowed ones are recorded and go ahead. A change
/// that can wait for a person asks with [`ask_for`] instead.
async fn rules_for(
    app: &App,
    agent: &Actor,
    actions: &[Action],
    run: Option<RunId>,
    about: String,
) -> Result<(), Fail> {
    let request = RequestId::new();
    let history = app.engine.log().requests();
    match core_types::permissions::decide(actions) {
        Decision::Allowed => {
            history
                .append(&RequestEvent::Allowed {
                    request,
                    by: agent.clone(),
                    actions: actions.to_vec(),
                    run_id: run,
                    pipeline: String::new(),
                    about: Some(about),
                })
                .await?;
            Ok(())
        }
        Decision::Refused(refused) => {
            history
                .append(&RequestEvent::Refused {
                    request,
                    by: agent.clone(),
                    actions: actions.to_vec(),
                    refused,
                    pipeline: String::new(),
                    about: Some(about),
                })
                .await?;
            Err(Fail::Forbidden(format!(
                "{agent} may never {refused} ({}): this team's rules do not allow it",
                refused.what().to_lowercase()
            )))
        }
        Decision::Ask => Err(Fail::Forbidden(format!(
            "{agent} asked to {about}, which needs a person, and this request cannot wait for one"
        ))),
    }
}

/// Adds a project; an agent's goes through the rules (add-project).
async fn new_project(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(p): Json<NewProject>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::AddProject, Place::Server)])?;
    let by = caller.by(p.by)?;
    let projects = app.engine.log().projects();
    if by.is_agent() {
        let about = format!("add project {}", p.name.trim());
        rules_for(&app, &by, &[Action::AddProject], None, about).await?;
    }
    let key = projects.create(&p.name, p.key, Some(by.clone())).await?;
    // Whoever adds a project is its first member.
    if let Some(person) = caller.person() {
        projects.add_member(&key, person.number, by).await?;
    }
    let view = projects
        .list()
        .await?
        .into_iter()
        .find(|v| v.key == key)
        .ok_or_else(|| Fail::Internal(format!("project {key} was added but is not listed")))?;
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

/// A run's number and title, after a change.
async fn changed(app: &App, run: RunId) -> Result<RunChanged, Fail> {
    let Some(v) = load_run(&app.engine, run).await? else {
        return Err(Fail::NotFound(format!("run {run} not found")));
    };
    Ok(RunChanged {
        run_id: run,
        number: v.number,
        title: v.title,
        project: v.project,
        analysis: v.analysis,
    })
}

/// Sets or clears a run's title; an agent's goes through the rules
/// (title-run).
async fn title_run(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(t): Json<RunTitle>,
) -> Result<Response, Fail> {
    let (id, at) = visible_run_at(&app, &caller, &run).await?;
    caller.may(&[(Action::TitleRun, at)])?;
    let by = caller.by(t.by)?;
    if by.is_agent() {
        let about = format!("title {run}");
        rules_for(&app, &by, &[Action::TitleRun], Some(id), about).await?;
    }
    app.engine
        .log()
        .title_run(id, t.title.as_deref(), Some(by))
        .await?;
    Ok(Json(changed(&app, id).await?).into_response())
}

/// Stops a run that is going, or that has yet to start (ARCHITECTURE.md
/// §15.2). An agent's waits for a person (stop-run).
async fn stop_run(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(s): Json<engine::launch::StopRun>,
) -> Result<Response, Fail> {
    use engine::eventlog::Stoppable;
    let id = parse_run(&app, &run).await?;
    let missing = || Fail::NotFound(format!("no run {run}"));
    let at = Place::of(project_of_run(&app, id).await?.as_ref());
    if !seeing(&app, &caller).await?.place(&at) {
        return Err(missing());
    }
    caller.may(&[(Action::StopRun, at)])?;
    let by = caller.by(s.by)?;
    let log = app.engine.log();
    // Checked before anyone is asked.
    let now = log.stoppable(id).await?.ok_or_else(missing)?;
    let actions = [Action::StopRun];
    if by.is_agent() && now != Stoppable::Asked {
        let name = run_words(&app, id).await?;
        let about = format!("stop {name}");
        if core_types::permissions::decide(&actions) == Decision::Ask {
            let then = if now == Stoppable::NotStarted {
                "It then never starts"
            } else {
                "What it has finished is kept, and the steps it is running are cut short"
            };
            let summary = format!(
                "{} asks to stop {name}{}. {then}. Stop it?",
                who(&by),
                what_it_runs(&app, id).await?
            );
            let pending = Pending::Stop { run: id };
            let said = summary.clone();
            let request = ask_for(&app, &by, &actions, Some(id), about, said, pending).await?;
            return Ok(waiting(&app, request, Some(id), actions.to_vec(), summary));
        }
        rules_for(&app, &by, &actions, Some(id), about).await?;
    }
    log.stop_run(id, by, None).await?;
    let stopping = engine::launch::RunStopping {
        run_id: id,
        number: log.run_number(id).await?,
    };
    Ok(Json(stopping).into_response())
}

/// What cleaning up a run would delete, for whoever is asked about it.
async fn cleanup_preview(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
) -> Result<Response, Fail> {
    let id = visible_run(&app, &caller, &run).await?;
    Ok(Json(app.engine.cleanup_preview(id).await?).into_response())
}

/// Deletes a run's intermediate files (ARCHITECTURE.md §16.9). An agent's
/// waits for a person (clean-up-run).
async fn clean_up_run(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(c): Json<engine::launch::CleanUpRun>,
) -> Result<Response, Fail> {
    let (id, at) = visible_run_at(&app, &caller, &run).await?;
    caller.may(&[(Action::CleanUpRun, at)])?;
    let by = caller.by(c.by)?;
    if by.is_agent() {
        // Checked before anyone is asked.
        let p = app.engine.cleanup_preview(id).await?;
        let actions = [Action::CleanUpRun];
        let name = run_words(&app, id).await?;
        let about = format!("clean up {name}");
        if core_types::permissions::decide(&actions) == Decision::Ask {
            let summary = format!(
                "{} asks to clean up {name}{}. That deletes {} that its steps made for each other ({}).{} Its results, history and logs stay. Clean it up?",
                who(&by),
                what_it_runs(&app, id).await?,
                if p.files == 1 {
                    "1 file".to_owned()
                } else {
                    format!("{} files", p.files)
                },
                engine::images::human_bytes(p.bytes),
                if p.parts.iter().any(|part| part.folder) {
                    format!(" {}", engine::cleanup::WHOLE_FOLDERS)
                } else {
                    String::new()
                },
            );
            let pending = Pending::CleanUp { run: id };
            let said = summary.clone();
            let request = ask_for(&app, &by, &actions, Some(id), about, said, pending).await?;
            return Ok(waiting(&app, request, Some(id), actions.to_vec(), summary));
        }
        rules_for(&app, &by, &actions, Some(id), about).await?;
    }
    let by = Cleaner::Asked {
        by,
        approved_by: None,
    };
    Ok(Json(clean_up_now(&app, id, by).await?).into_response())
}

/// Records a run's cleanup, and deletes its files after the answer: thousands
/// in S3 take longer than a browser waits. If this server ends before the
/// last, [`clean_up_by_itself`] goes on with it.
async fn clean_up_now(
    app: &App,
    run: RunId,
    by: Cleaner,
) -> Result<engine::launch::RunCleaning, Fail> {
    let number = app.engine.log().run_number(run).await?;
    let Some(begun) = app.engine.begin_cleanup(run, by).await? else {
        let name = number.map_or_else(|| run.to_string(), |n| n.to_string());
        return Err(Fail::Bad(format!("{name} is cleaned up already")));
    };
    let cleaning = engine::launch::RunCleaning {
        run_id: run,
        number,
        files: begun.preview().files,
        bytes: begun.preview().bytes,
    };
    let engine = app.engine.clone();
    tokio::spawn(async move {
        if let Err(e) = engine.finish_cleanup(begun).await {
            tracing::warn!(%run, error = %cas::chain(&e), "cleaning up a run failed; it goes on within the hour");
        }
    });
    Ok(cleaning)
}

/// Cleans up runs as their projects are set to, and goes on with cleanups
/// that were interrupted (ARCHITECTURE.md §16.9).
async fn clean_up_by_itself(app: Shared) {
    loop {
        if let Err(e) = app.engine.clean_up_due(engine::live::now_ms()).await {
            tracing::warn!(error = %cas::chain(&e), "could not look for runs to clean up");
        }
        tokio::time::sleep(CLEAN_UP_EVERY).await;
    }
}

/// An admin says when a project's runs are cleaned up by themselves.
async fn set_project_cleanup(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(key): Path<String>,
    Json(c): Json<engine::launch::ProjectCleanup>,
) -> Result<Response, Fail> {
    let key = managed_project(&app, &caller, &key).await?;
    let projects = app.engine.log().projects();
    projects
        .set_cleanup(&key, c.after_days, caller.by(None)?)
        .await?;
    let all = projects.list().await?;
    let set = all.into_iter().find(|p| p.key == key);
    let set = set.ok_or_else(|| Fail::NotFound(format!("no project {key}")))?;
    Ok(Json(set).into_response())
}

/// `, which runs rnaseq ("Batch 3")`, for whoever is asked about a run.
async fn what_it_runs(app: &App, run: RunId) -> Result<String, Fail> {
    let view = load_run(&app.engine, run).await?;
    let (pipeline, title, runs) = match view {
        Some(v) => (v.pipeline, v.title, "runs"),
        None => {
            let asked = app.engine.log().waiting_launches().request(run).await?;
            let title = asked.as_ref().and_then(|r| r.title.clone());
            (asked.map(|r| r.pipeline), title, "has yet to start")
        }
    };
    let title = title.map(|t| format!(" (\"{t}\")")).unwrap_or_default();
    Ok(pipeline.map_or_else(String::new, |p| format!(", which {runs} {p}{title}")))
}

/// Signs a run off within its analysis. Agents never do: the rules refuse
/// them, and the refusal is kept.
async fn sign_off(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(so): Json<engine::launch::SignOff>,
) -> Result<Response, Fail> {
    let (id, at) = visible_run_at(&app, &caller, &run).await?;
    caller.may(&[(Action::SignOff, at)])?;
    let by = caller.by(so.by)?;
    if by.is_agent() {
        let about = format!("sign off {run}");
        rules_for(&app, &by, &[Action::SignOff], Some(id), about).await?;
    }
    app.engine.log().sign_off(id, so.verdict, Some(by)).await?;
    Ok(Json(changed(&app, id).await?).into_response())
}

/// Who an agent is, in words: its app's name.
fn who(by: &Actor) -> String {
    match by {
        Actor::Agent { name, .. } => name.clone(),
        other => other.to_string(),
    }
}

/// "ATLAS, Tumour atlas", or "no project".
async fn project_words(
    app: &App,
    key: Option<&core_types::project::ProjectKey>,
) -> Result<String, Fail> {
    let Some(key) = key else {
        return Ok("no project".to_owned());
    };
    let projects = app.engine.log().projects().list().await?;
    Ok(match projects.iter().find(|p| &p.key == key) {
        Some(p) => format!("{key}, {}", p.name),
        None => key.to_string(),
    })
}

/// A run's number as text, or its run ID.
async fn run_words(app: &App, run: RunId) -> Result<String, Fail> {
    Ok(app
        .engine
        .log()
        .run_number(run)
        .await?
        .map_or_else(|| run.to_string(), |n| n.to_string()))
}

/// `202 LaunchWaiting` for a request held for a person: approved with
/// `elrio approve`, or, with logins, on the Requests page.
fn waiting(
    app: &App,
    request: RequestId,
    run_id: Option<RunId>,
    actions: Vec<Action>,
    summary: String,
) -> Response {
    let (approve_with, approve_at) = match &app.sign_in {
        None => (format!("elrio approve {request}"), None),
        Some(_) => (
            "a logged-in person approves it on the Requests page".to_owned(),
            Some(format!("/requests?request={request}")),
        ),
    };
    let answer = LaunchWaiting {
        request,
        waiting_for: "a person".into(),
        run_id,
        actions,
        summary,
        approve_with,
        approve_at,
    };
    (StatusCode::ACCEPTED, Json(answer)).into_response()
}

/// Files a run in a project, moves it, or takes it out; its number stays.
/// An agent's waits for a person (file-run), unless it would change
/// nothing. A run in an analysis is refused, as `elrio runs file` is.
async fn file_run(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(f): Json<RunFiling>,
) -> Result<Response, Fail> {
    use engine::eventlog::Filing;
    let id = visible_run(&app, &caller, &run).await?;
    let log = app.engine.log();
    let by = caller.by(f.by)?;
    // Checked before anyone is asked: the role first, then the project.
    let now = log.run_place(id).await?;
    if now.project != f.project {
        let (from, to) = (
            Place::of(now.project.as_ref()),
            Place::of(f.project.as_ref()),
        );
        caller.may(&moving(Action::FileRun, &from, &to))?;
    }
    check_project(&app, &caller, f.project.as_ref()).await?;
    if now.project != f.project {
        let seen = seeing(&app, &caller).await?;
        may_move(&app, &seen, id, f.project.as_ref()).await?;
    }
    if !by.is_agent() || now.project == f.project || now.analysis.is_some() {
        log.file_run(id, Filing::Project(f.project.clone()), Some(by))
            .await?;
        return Ok(Json(changed(&app, id).await?).into_response());
    }
    let name = run_words(&app, id).await?;
    let about = match (&f.project, &now.project) {
        (Some(to), _) => format!("file {name} in {to}"),
        (None, Some(from)) => format!("take {name} out of {from}"),
        (None, None) => format!("file {name} in no project"),
    };
    let actions = [Action::FileRun];
    if core_types::permissions::decide(&actions) != Decision::Ask {
        rules_for(&app, &by, &actions, Some(id), about).await?;
        log.file_run(id, Filing::Project(f.project.clone()), Some(by))
            .await?;
        return Ok(Json(changed(&app, id).await?).into_response());
    }
    let to = project_words(&app, f.project.as_ref()).await?;
    let from = project_words(&app, now.project.as_ref()).await?;
    let who = who(&by);
    let summary = match (&f.project, &now.project) {
        (Some(_), Some(_)) => format!("{who} asks to move {name} from {from} to {to}. Move it?"),
        (Some(_), None) => format!("{who} asks to file {name} in {to}. File it?"),
        (None, Some(_)) => format!("{who} asks to take {name} out of {from}. Take it out?"),
        (None, None) => format!("{who} asks to file {name} in no project. File it?"),
    };
    let pending = Pending::File {
        run: id,
        filing: Filing::Project(f.project.clone()),
        kind: "file_run".into(),
    };
    let request = ask_for(
        &app,
        &by,
        &actions,
        Some(id),
        about,
        summary.clone(),
        pending,
    )
    .await?;
    Ok(waiting(&app, request, Some(id), actions.to_vec(), summary))
}

/// Puts a run in an analysis, and so in its project, moves it, or takes it
/// out. An agent's is allowed (file-run-in-analysis) unless the run's
/// project changes too, when it also names file-run and waits for a person.
async fn run_analysis(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
    Json(f): Json<RunAnalysis>,
) -> Result<Response, Fail> {
    use engine::eventlog::Filing;
    let id = visible_run(&app, &caller, &run).await?;
    let log = app.engine.log();
    let by = caller.by(f.by)?;
    // So that the project it is checked for is the one it gets.
    let _still = log.analyses().hold_still().await?;
    let now = log.run_place(id).await?;
    // Checked before anyone is asked.
    let target = match f.analysis {
        Some(n) => {
            check_analysis(&app, &caller, Some(n), None).await?;
            Some(log.analyses().get(n).await?.ok_or_else(|| {
                Fail::Bad(format!(
                    "there is no analysis {n}; GET /api/v1/analyses lists them"
                ))
            })?)
        }
        None => None,
    };
    let to_project = match &target {
        Some(a) => a.project.clone(),
        None => now.project.clone(),
    };
    let filing = Filing::Analysis(f.analysis);
    if now.analysis != f.analysis {
        let (from, to) = (
            Place::of(now.project.as_ref()),
            Place::of(to_project.as_ref()),
        );
        let mut need = moving(Action::FileRunInAnalysis, &from, &to).to_vec();
        if from != to {
            need.extend(moving(Action::FileRun, &from, &to));
        }
        caller.may(&need)?;
        if from != to {
            let seen = seeing(&app, &caller).await?;
            may_move(&app, &seen, id, to_project.as_ref()).await?;
        }
    }
    if !by.is_agent() || now.analysis == f.analysis {
        log.file_run(id, filing, Some(by)).await?;
        return Ok(Json(changed(&app, id).await?).into_response());
    }
    let name = run_words(&app, id).await?;
    let about = match (f.analysis, now.analysis) {
        (Some(n), _) => format!("put {name} in analysis {n}"),
        (None, Some(n)) => format!("take {name} out of analysis {n}"),
        (None, None) => format!("put {name} in no analysis"),
    };
    let mut actions = vec![Action::FileRunInAnalysis];
    if to_project != now.project {
        actions.push(Action::FileRun);
    }
    if core_types::permissions::decide(&actions) != Decision::Ask {
        rules_for(&app, &by, &actions, Some(id), about).await?;
        log.file_run(id, filing, Some(by)).await?;
        return Ok(Json(changed(&app, id).await?).into_response());
    }
    let from = project_words(&app, now.project.as_ref()).await?;
    let to = project_words(&app, to_project.as_ref()).await?;
    let analysis = target.map_or_else(String::new, |a| {
        format!("analysis {}, {}", a.number, a.name)
    });
    let summary = format!(
        "{} asks to put {name} in {analysis}, which moves it from {from} to {to}. Put it there?",
        who(&by)
    );
    let pending = Pending::File {
        run: id,
        filing,
        kind: "file_run_in_analysis".into(),
    };
    let request = ask_for(
        &app,
        &by,
        &actions,
        Some(id),
        about,
        summary.clone(),
        pending,
    )
    .await?;
    Ok(waiting(&app, request, Some(id), actions, summary))
}

/// Adds an analysis; an agent's goes through the rules (add-analysis).
async fn new_analysis(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Json(a): Json<NewAnalysis>,
) -> Result<Response, Fail> {
    caller.may(&[(Action::AddAnalysis, Place::of(a.project.as_ref()))])?;
    let by = caller.by(a.by)?;
    check_project(&app, &caller, a.project.as_ref()).await?;
    if by.is_agent() {
        let about = format!("add analysis {}", a.name.trim());
        rules_for(&app, &by, &[Action::AddAnalysis], None, about).await?;
    }
    let n = app
        .engine
        .log()
        .analyses()
        .create(&a.name, a.project.as_ref(), Some(by))
        .await?;
    Ok((StatusCode::CREATED, Json(analysis_view(&app, n).await?)).into_response())
}

/// Renames an analysis; an agent's goes through the rules
/// (rename-analysis).
async fn rename_analysis(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(n): Path<String>,
    Json(a): Json<AnalysisName>,
) -> Result<Response, Fail> {
    let n = parse_analysis(&n)?;
    let now = analysis_seen(&app, &caller, n).await?;
    caller.may(&[(Action::RenameAnalysis, Place::of(now.project.as_ref()))])?;
    let by = caller.by(a.by)?;
    if by.is_agent() {
        let about = format!("rename analysis {n}");
        rules_for(&app, &by, &[Action::RenameAnalysis], None, about).await?;
    }
    app.engine
        .log()
        .analyses()
        .rename(n, &a.name, Some(by))
        .await?;
    Ok(Json(analysis_view(&app, n).await?).into_response())
}

/// Files an analysis, and so its runs, in a project, moves it, or takes it
/// out. An agent's waits for a person (file-analysis), unless it would
/// change nothing.
async fn file_analysis(
    State(app): State<Shared>,
    Extension(caller): Extension<Caller>,
    Path(n): Path<String>,
    Json(f): Json<AnalysisFiling>,
) -> Result<Response, Fail> {
    let n = parse_analysis(&n)?;
    // So that no run starts in it between the check of its files and the move.
    let _still = app.engine.log().analyses().hold_still().await?;
    let now = analysis_seen(&app, &caller, n).await?;
    if now.project != f.project {
        let (from, to) = (
            Place::of(now.project.as_ref()),
            Place::of(f.project.as_ref()),
        );
        caller.may(&moving(Action::FileAnalysis, &from, &to))?;
    }
    check_project(&app, &caller, f.project.as_ref()).await?;
    if now.project != f.project {
        may_move_analysis(&app, &seeing(&app, &caller).await?, n, f.project.as_ref()).await?;
    }
    let by = caller.by(f.by)?;
    let analyses = app.engine.log().analyses();
    if !by.is_agent() || now.project == f.project {
        analyses.file(n, f.project.as_ref(), Some(by)).await?;
        return Ok(Json(analysis_view(&app, n).await?).into_response());
    }
    let about = match (&f.project, &now.project) {
        (Some(to), _) => format!("file analysis {n} in {to}"),
        (None, Some(from)) => format!("take analysis {n} out of {from}"),
        (None, None) => format!("file analysis {n} in no project"),
    };
    let actions = [Action::FileAnalysis];
    if core_types::permissions::decide(&actions) != Decision::Ask {
        rules_for(&app, &by, &actions, None, about).await?;
        analyses.file(n, f.project.as_ref(), Some(by)).await?;
        return Ok(Json(analysis_view(&app, n).await?).into_response());
    }
    let from = project_words(&app, now.project.as_ref()).await?;
    let to = project_words(&app, f.project.as_ref()).await?;
    let runs = match now.runs.len() {
        1 => "its 1 run".to_owned(),
        k => format!("its {k} runs"),
    };
    let summary = format!(
        "{} asks to move analysis {n}, {}, with {runs}, from {from} to {to}. Move it?",
        who(&by),
        now.name
    );
    let pending = Pending::FileAnalysis {
        number: n,
        project: f.project.clone(),
    };
    let request = ask_for(&app, &by, &actions, None, about, summary.clone(), pending).await?;
    Ok(waiting(&app, request, None, actions.to_vec(), summary))
}

/// Records a change an agent asks for whose rule is ask, and keeps it until
/// a person answers or it lapses.
async fn ask_for(
    app: &App,
    agent: &Actor,
    actions: &[Action],
    run: Option<RunId>,
    about: String,
    summary: String,
    pending: Pending,
) -> Result<RequestId, Fail> {
    let request = RequestId::new();
    let asked = RequestEvent::Asked {
        request,
        by: agent.clone(),
        actions: actions.to_vec(),
        run_id: run,
        pipeline: String::new(),
        about: Some(about),
    };
    let held = Held {
        pending,
        agent: agent.clone(),
    };
    hold(app, &asked, &summary, &held).await?;
    Ok(request)
}

/// How long a run that someone waits for may go without the database before
/// it has recorded that it started.
const AWAY_FOR: Duration = Duration::from_secs(30);

/// Stops an `elrio run` as Ctrl-C does, so that it records its end if it had
/// started after all, and waits until it is over.
async fn end_process(child: &mut tokio::process::Child) -> Result<()> {
    use nix::sys::signal::{Signal, kill, killpg};
    // No id means that it is over already.
    let Some(id) = child.id() else { return Ok(()) };
    let pid = nix::unistd::Pid::from_raw(i32::try_from(id).context("process id")?);
    let _ = kill(pid, Signal::SIGINT);
    let limit = engine::session::STOPPING + Duration::from_secs(5);
    if tokio::time::timeout(limit, child.wait()).await.is_err() {
        // It leads a process group of its own.
        let _ = killpg(pid, Signal::SIGKILL);
        child.wait().await?;
    }
    Ok(())
}

/// Where `elrio serve` keeps what the runs it started say.
fn launches(app: &App) -> Result<PathBuf> {
    let dir = app.cli.store.join("launches");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// This elrio, as a command on this machine, with the same store, database
/// and queue.
fn elrio_here(app: &App) -> Result<tokio::process::Command> {
    let cli = &app.cli;
    // The store `elrio run` would use here: on AWS, `elrio serve` keeps its
    // own, so that it never evicts a run's files.
    let store = std::env::var_os("ELRIO_STORE").map_or_else(|| cli.store.clone(), PathBuf::from);
    let mut c = tokio::process::Command::new(std::env::current_exe()?);
    c.arg("--store")
        .arg(&store)
        // Not an argument: it holds the password, and anyone on the machine
        // can list what each process was started with.
        .env("ELRIO_DB", &cli.db)
        // It runs here, whatever the commands typed here look at.
        .env_remove(crate::through::ADDRESS)
        .args(["--queue-name", &cli.queue_name])
        .args(["--runtime", &cli.runtime]);
    if let Some(cas) = &cli.cas {
        c.args(["--cas", cas]);
    }
    if let Some(gb) = cli.cache_max_gb {
        c.args(["--cache-max-gb", &gb.to_string()]);
    }
    Ok(c)
}

/// How often `elrio serve` looks for interrupted runs.
const LOOK_FOR_INTERRUPTED: Duration = Duration::from_secs(10);

/// Has interrupted runs of this server's queue carried on by a new process
/// (ARCHITECTURE.md §14.8), and records those that nobody took over in time
/// as lost. An upgrade that holds launches doesn't hold these: it waits for
/// them to end.
async fn carry_on_interrupted(app: Shared) {
    // What was last tried for each run: for which silence, when, how often,
    // and the process.
    type Try = (i64, Instant, u32, tokio::process::Child);
    let mut tries: BTreeMap<RunId, Try> = BTreeMap::new();
    loop {
        tokio::time::sleep(LOOK_FOR_INTERRUPTED).await;
        if let Err(e) = app.engine.record_runs_not_taken_over().await {
            tracing::warn!(error = %e, "recording lost runs failed");
        }
        // This also reaps each process that has ended.
        tries.retain(|_, (_, at, _, child)| {
            at.elapsed() < engine::takeover::HELD_FOR || matches!(child.try_wait(), Ok(None))
        });
        let runs = match app.engine.runs_to_take_over(&app.cli.queue_name).await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!(error = %e, "could not look for interrupted runs");
                continue;
            }
        };
        for run in runs {
            let mut nth = 1;
            if let Some((silence, at, times, child)) = tries.get_mut(&run.run) {
                let same = *silence == run.last_seen_ms;
                if matches!(child.try_wait(), Ok(None))
                    || same && (*times >= 5 || at.elapsed() < Duration::from_secs(60))
                {
                    continue;
                }
                nth = if same { *times + 1 } else { 1 };
            }
            tracing::warn!(run = %run.run, host = %run.host, "a run's orchestrator went silent; taking the run over");
            match start_take_over(&app, run.run) {
                Ok(child) => {
                    let tried = (run.last_seen_ms, Instant::now(), nth, child);
                    tries.insert(run.run, tried);
                }
                Err(e) => tracing::warn!(error = %e, run = %run.run, "could not take a run over"),
            }
        }
    }
}

/// `elrio runs take-over`, in its own process group as [`start_run`]'s
/// process is. What it says goes after what the run's first process said.
fn start_take_over(app: &App, run: RunId) -> Result<tokio::process::Child> {
    let dir = launches(app)?;
    let mut said = std::fs::OpenOptions::new();
    let said = said.create(true).append(true);
    let said = said.open(dir.join(format!("{run}.log")))?;
    let report = std::fs::File::create(dir.join(format!("{run}.json")))?;
    Ok(elrio_here(app)?
        .args(["--json", "runs", "take-over", &run.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(report)
        .stderr(said)
        .process_group(0)
        .kill_on_drop(false)
        .spawn()?)
}

/// `elrio run --lockfile` for the previewed plan, in its own process group
/// so that stopping `elrio serve` does not stop it. True once the run is in
/// the history; false if the process ended first or 30 seconds passed.
#[allow(clippy::too_many_arguments)]
async fn start_run(
    app: &App,
    log: &engine::eventlog::EventLog,
    req: &LaunchRequest,
    lock: &Lockfile,
    run_id: RunId,
    started_by: Option<Actor>,
    approved_by: Option<Actor>,
    checked_for: Option<Option<core_types::project::ProjectKey>>,
    workers: bool,
) -> Result<bool> {
    let dir = launches(app)?;
    let lock_path = dir.join(format!("{run_id}.lock.json"));
    std::fs::write(&lock_path, serde_json::to_vec_pretty(lock)?)?;
    let report = std::fs::File::create(dir.join(format!("{run_id}.json")))?;
    let said = std::fs::File::create(dir.join(format!("{run_id}.log")))?;
    let mut c = elrio_here(app)?;
    c.arg("run")
        .arg(&lock_path)
        .args(["--lockfile", "--json", "--run-id", &run_id.to_string()]);
    if workers {
        c.arg("--workers");
    }
    if let Some(p) = &req.project {
        c.args(["--project", p.as_str()]);
    }
    if let Some(a) = req.analysis {
        c.args(["--analysis", &a.to_string()]);
        if let Some(project) = &checked_for {
            let project = project.as_ref().map_or("-", |p| p.as_str());
            c.args(["--checked-for", project]);
        }
    }
    if let Some(t) = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        c.args(["--title", t]);
    }
    if started_by == Some(Actor::WebPage) {
        c.arg("--started-from-web");
    }
    if let Some(Actor::Account { account }) = &started_by {
        c.args(["--started-by-account", &account.to_string()]);
    }
    if let Some(Actor::Agent { name, for_account }) = &started_by {
        c.args(["--started-by-agent", name]);
        if let Some(account) = for_account {
            c.args(["--started-by-account", &account.to_string()]);
        }
        match &approved_by {
            Some(Actor::Operator) => {
                c.args(["--approved-by", "operator"]);
            }
            Some(Actor::Prompt { app }) => {
                c.args(["--approved-by", &format!("prompt:{app}")]);
            }
            Some(Actor::Account { account }) => {
                c.args(["--approved-by", &format!("account:{account}")]);
            }
            _ => {}
        }
    }
    if let Some(r) = &req.reuse {
        if let Some(run) = &r.resume {
            c.args(["--resume", run]);
        }
        if let Some(run) = &r.reuse_from {
            c.args(["--reuse-from", run]);
        }
        for s in &r.rerun {
            c.args(["--rerun", s]);
        }
        for s in &r.reuse_only {
            c.args(["--reuse-only", s]);
        }
    }
    let mut child = c
        .stdin(std::process::Stdio::null())
        .stdout(report)
        .stderr(said)
        .process_group(0)
        .kill_on_drop(false)
        .spawn()?;
    // While the database answers, a run that is still going may take as long
    // as it needs: it first copies its images, which can take minutes.
    let mut away_since = None;
    let started = loop {
        let asked = Instant::now();
        let away = match log.run_events(run_id).await {
            Ok(events) if !events.is_empty() => break true,
            Ok(_) => {
                away_since = None;
                false
            }
            Err(e) => {
                tracing::warn!(error = %e, run = %run_id, "could not see whether a run started");
                away_since.get_or_insert(asked).elapsed() >= AWAY_FOR
            }
        };
        if away || child.try_wait()?.is_some() {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if started {
        // Reaps the process when it ends.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        return Ok(true);
    }
    // Whoever hears that it did not start may start it again, so it must be
    // over first. It may have started just now, and its history knows.
    end_process(&mut child).await?;
    let events = log.run_events(run_id).await.context(
        "could not see whether the run started, so it was stopped; look before trying again",
    )?;
    Ok(!events.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_that_elrio_keeps_its_own_files_in_cannot_be_one_of_the_teams() {
        let given = ["lab-data".to_owned(), "payroll".to_owned()];
        assert_eq!(
            own_buckets(&given, Some("s3://elrio/store")).unwrap(),
            given
        );
        for store in ["s3://payroll", "s3://payroll/elrio"] {
            let refused = own_buckets(&given, Some(store)).unwrap_err().to_string();
            assert!(
                refused.contains("where elrio keeps its own files"),
                "{refused}"
            );
        }
    }
}
