//! Starting runs through the API (ARCHITECTURE.md §15): the shapes of a
//! launch preview and a launch. `elrio serve` does the work; these types
//! are what it reads and answers, and what `schema/api.schema.json`
//! publishes.

use std::collections::BTreeMap;

use core_types::ids::{RequestId, RunId};
use core_types::permissions::{Action, Rule};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::made::{HowMany, waiting_steps};
use crate::preview::Preview;

/// A launch to preview: a supported pipeline, a location for each option,
/// and the reuse options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchRequest {
    /// A supported pipeline's name, as `GET /api/v1/pipelines` lists it.
    pub pipeline: String,
    /// A local path or `s3://` URL for each option, keyed by the option's
    /// name with or without its `--`, such as `samplesheet` or `--genome`.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    /// A table's CSV text instead of its location, keyed by its option,
    /// such as one the launch form built. elrio keeps it in its store.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tables: BTreeMap<String, String>,
    /// The settings to choose, by name, such as `peaks` (ARCHITECTURE.md
    /// §4.6). The others have their defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, core_types::spec::ParamValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse: Option<ReuseRequest>,
    /// The project to file the run in, by its key; none when absent
    /// (ARCHITECTURE.md §18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis to file the run in, and so its project; not with
    /// `project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    /// A title saying what the run is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Reuse from a named run, as `elrio run`'s options.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReuseRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rerun: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reuse_only: Vec<String>,
}

/// What a launch would do. Nothing has started.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LaunchPreview {
    /// Names this preview when starting it; usable once, for an hour.
    pub preview: String,
    pub pipeline: String,
    /// The catalogue version it would run, with its snapshot and source.
    pub pipeline_version: Option<core_types::catalogue::PipelineRef>,
    pub plan_hash: core_types::Digest,
    /// Each table's keys, one per task of a step that runs per row.
    pub keys: BTreeMap<String, Vec<String>>,
    /// Every file the run would read.
    pub files: Vec<PreviewFile>,
    /// Each step, with how many times it would run (once per sample for a
    /// step that runs per sample).
    pub steps: Vec<StepCount>,
    /// Every setting, with the defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<core_types::Name, core_types::event::SettingUsed>,
    /// The steps that would not run, each with why, such as "trim is no".
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left_out: BTreeMap<core_types::Name, String>,
    /// What would be reused, when reuse options were given.
    pub reuse: Option<Preview>,
    /// When the preview is forgotten, in milliseconds since the Unix epoch.
    pub expires_ms: i64,
    /// Whether this server may start it: false without `--allow-launch`.
    pub can_start: bool,
    /// The project it would be filed in, if any (ARCHITECTURE.md §18): its
    /// analysis's, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis it would be filed in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    /// Of the caller's projects, the only ones it can go in, because it
    /// reads files in a bucket that is connected to those alone. Absent when
    /// any will do, and when it already has a project that will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_projects: Option<Vec<core_types::project::ProjectKey>>,
    /// Its title, if one was given.
    pub title: Option<String>,
    /// What to know before starting it, in words, such as a step that asks
    /// for more memory than Docker has on a server that runs steps itself
    /// (`crate::fit`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Images it needs that are not built yet: starting it waits for their
    /// builds, which have started (ARCHITECTURE.md §6.7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for: Vec<ImageWait>,
}

/// An image a launch waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImageWait {
    /// The steps that use it.
    pub steps: Vec<String>,
    /// The image's name, made from its recipe; its builds carry the same
    /// `tag`.
    pub tag: String,
}

/// Where a launch that did not start at once stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LaunchState {
    /// Its images are being built, or the server machine is being
    /// replaced; nothing runs yet.
    Waiting,
    /// Its run is being started, which takes minutes when its images are
    /// copied first. Its history begins once that is done.
    Starting,
    /// Its run started.
    Started,
    /// A build failed, its files changed, or its run ended before it
    /// began: nothing ran.
    Failed,
    /// Someone stopped it before its run started: nothing ran.
    Stopped,
}

/// A launch that did not start at once (`GET /api/v1/launches/{run}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchView {
    /// The run it starts, or would have started.
    pub run_id: RunId,
    pub pipeline: String,
    pub state: LaunchState,
    /// The images it waits for; none when it waits for an upgrade that is
    /// replacing the server machine, or is starting.
    pub waiting_for: Vec<ImageWait>,
    /// Why nothing ran, when it failed; or, while it starts, what to know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Who stopped it, when it was stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<Actor>,
    /// Milliseconds since the Unix epoch.
    pub asked_ms: i64,
}

/// One file a launch would read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PreviewFile {
    /// The input, or a samplesheet's file as `table/sample/column/index`.
    pub input: String,
    pub location: String,
    pub size: u64,
}

/// A step and how many times it would run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepCount {
    pub step: String,
    /// Absent when a table that a step makes during the run decides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// The most times it would run, when `count` is absent and the table has
    /// a `max_rows`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to: Option<usize>,
    /// The step that makes the table that it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
}

/// How many times each step of a plan runs, those that wait for a table
/// that a step makes last.
pub fn step_counts(plan: &core_types::plan::Plan) -> Vec<StepCount> {
    let mut steps: Vec<StepCount> = Vec::new();
    for id in plan.steps.keys() {
        let name = id.as_str().split('[').next().unwrap_or_default();
        match steps.iter_mut().find(|s| s.step == name) {
            Some(s) => s.count = s.count.map(|n| n + 1),
            None => steps.push(StepCount {
                step: name.to_owned(),
                count: Some(1),
                up_to: None,
                made_by: None,
            }),
        }
    }
    steps.extend(waiting_steps(plan).into_iter().map(|w| {
        let (count, up_to) = match w.tasks {
            HowMany::Exactly(n) => (Some(n), None),
            HowMany::UpTo(n) => (None, Some(n)),
            HowMany::Unknown => (None, None),
        };
        StepCount {
            step: w.name.to_string(),
            count,
            up_to,
            made_by: Some(w.waits_for.to_string()),
        }
    }));
    steps
}

/// Starts a previewed launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchStart {
    pub preview: String,
    /// Who is starting it; a person when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<Actor>,
    /// A project and title chosen when starting, such as on the launch
    /// form's last step, in place of the preview's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A run that has started, is `starting`, or will start by itself once the
/// images in `waiting_for` are built, or the upgrade of elrio under way is
/// done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchStarted {
    pub run_id: RunId,
    /// It is taking more than a few seconds to start, as when its images
    /// are copied first. `GET /api/v1/launches/{run_id}` says how it goes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
    /// It waits for an upgrade that is replacing the server machine
    /// (ARCHITECTURE.md §14.7), and starts once that is done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting_for_upgrade: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for: Vec<ImageWait>,
}

/// A launch an agent asked for that waits for a person (ARCHITECTURE.md
/// §15.1). Nothing has started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchWaiting {
    /// Names the request when answering it.
    pub request: RequestId,
    /// Always "a person".
    pub waiting_for: String,
    /// The run it starts or changes once approved; absent for filing an
    /// analysis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// The actions it asks for, each of whose rules is "ask a person".
    pub actions: Vec<Action>,
    /// What the person is asked to agree to, in words.
    pub summary: String,
    /// How a person approves it: the command, on a server without logins,
    /// or where on the web, on one with logins.
    pub approve_with: String,
    /// On a server with logins, the page where a logged-in person approves
    /// it: `/requests`. Neither a key nor an app prompt can (§19).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve_at: Option<String>,
}

/// An answer to a waiting request. Only a person answers: the operator, or
/// whoever answered a prompt in the agent's app. An agent cannot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestAnswer {
    pub approved: bool,
    /// Who answers, without logins; with logins, always the logged-in
    /// person, whatever this says.
    #[serde(default = "operator")]
    pub by: Actor,
}

fn operator() -> Actor {
    Actor::Operator
}

/// A request, answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestAnswered {
    pub request: RequestId,
    pub approved: bool,
    /// The run that started, or was filed, on yes.
    pub run_id: Option<RunId>,
    /// Where a filed run or analysis is now, on yes to a filing
    /// (ARCHITECTURE.md §18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    /// What was answered: `start`, `stop_run`, `clean_up_run`, `file_run`,
    /// `file_run_in_analysis`, `file_analysis` or `add_version`.
    pub kind: String,
    /// The run has not started yet: it waits for its images or an upgrade,
    /// or is taking more than a few seconds to start.
    /// `GET /api/v1/launches/{run_id}` says how it goes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
}

/// A project to add (ARCHITECTURE.md §18). Its key is suggested from its
/// name when absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProject {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<core_types::project::ProjectKey>,
    /// Who adds it; a person when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// A run's new title; none, or an empty one, clears it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunTitle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// Asking for a run to stop (ARCHITECTURE.md §15.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// A run that was asked to stop. It ends within moments, or within about
/// 20 seconds on worker machines, and its page and
/// `GET /api/v1/runs/{run}` say when it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunStopping {
    pub run_id: RunId,
    /// Absent for a run that had not started, which now never does.
    pub number: Option<core_types::project::RunNumber>,
}

/// Asking for a run's intermediate files to be deleted (ARCHITECTURE.md
/// §16.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanUpRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// A run that is being cleaned up. Its page and `GET /api/v1/runs/{run}` say
/// when every file is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunCleaning {
    pub run_id: RunId,
    pub number: Option<core_types::project::RunNumber>,
    /// How many files it deletes, and how big they are together.
    pub files: u64,
    pub bytes: u64,
}

/// When a project's runs are cleaned up by themselves (ARCHITECTURE.md
/// §16.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCleanup {
    /// This many days after each succeeds; absent for only by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_days: Option<u32>,
}

/// A run's verdict within its analysis (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignOff {
    pub verdict: core_types::event::Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// The project to file a run in, or none when `project` is absent
/// (ARCHITECTURE.md §18). The run keeps its number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunFiling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// The analysis to file a run in, or none when `analysis` is absent
/// (ARCHITECTURE.md §18). It takes the analysis's project; leaving keeps
/// the project it had through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunAnalysis {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// A run after a change to its title, project or analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunChanged {
    pub run_id: RunId,
    pub number: Option<core_types::project::RunNumber>,
    pub title: Option<String>,
    /// The project it is filed in now, if any.
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis it is in now, if any.
    pub analysis: Option<core_types::project::AnalysisNumber>,
}

/// An analysis to add, optionally in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewAnalysis {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// An analysis's new name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnalysisName {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// The project to file an analysis in, and so its runs; none when
/// `project` is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnalysisFiling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<core_types::project::ProjectKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
}

/// An analysis with its runs, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnalysisView {
    pub number: core_types::project::AnalysisNumber,
    pub name: String,
    /// The project it is in, if any; its runs are in it too.
    pub project: Option<core_types::project::ProjectKey>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    pub runs: Vec<crate::view::RunSummary>,
}

/// What agents may do: every action with its rule; and what the caller may
/// do, and who they are on a server with logins (ARCHITECTURE.md §19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Permissions {
    #[serde(deserialize_with = "known")]
    pub actions: Vec<PermissionRule>,
    /// Whether this server lets programs and pages start runs, add projects,
    /// and title and file runs: true with `--allow-launch`.
    #[serde(default)]
    pub can_change: bool,
    /// The actions this caller may take: every one with `--allow-launch`
    /// and no logins, their role's with logins, none without
    /// `--allow-launch`.
    #[serde(default, deserialize_with = "known")]
    pub can: Vec<Action>,
    /// Whether adding an account emails an invite, and an admin can send
    /// it again: true with Cognito (`--cognito-user-pool`).
    #[serde(default)]
    pub invites: bool,
    /// Whether this server fetches new pipeline versions from git when
    /// asked: true with `--allow-catalogue`.
    #[serde(default)]
    pub adds_versions: bool,
    /// Whether the launch form may list and use files on the machine this
    /// server runs on: true with `--allow-launch` and no logins.
    #[serde(default)]
    pub local_files: bool,
    /// Who is logged in, on a server with logins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<crate::accounts::Account>,
    /// The elrio version this server runs.
    #[serde(default)]
    pub version: String,
}

/// Adds an account that may log in (ARCHITECTURE.md §19).
/// Which of `elrio cloud up` or `down` to keep in the install's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// Its machines came back.
    Up,
    /// Its machines went; its data stays.
    Down,
}

/// An up or a down to record: `elrio cloud down` sends it before the
/// server goes, `elrio cloud up` once it answers again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewInstallChange {
    pub change: Change,
    /// The version the server runs.
    pub version: String,
}

/// An upgrade to record: `elrio cloud upgrade` sends it once the server
/// runs the new version (ARCHITECTURE.md §14.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewUpgrade {
    /// The version before, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The version the server runs now.
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewAccount {
    pub email: String,
    pub name: String,
    pub role: core_types::account::Role,
}

/// Whom the directory switch lets in: anyone the sign-in service vouches
/// for at this domain, or, when `None`, only people an admin added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Directory {
    pub domain: Option<String>,
}

/// Opens the directory switch for the company's domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenDirectory {
    /// Such as `example.com`.
    pub domain: String,
}

/// An S3 folder to add to a project, or take from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FolderOfProject {
    /// Such as `s3://lab-data/client-a/`.
    pub folder: String,
}

/// The team's own buckets on this server, and what of them the caller's
/// projects may use (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Buckets {
    /// Their names (`elrio serve --data-buckets`), for whoever may connect
    /// them; otherwise empty.
    pub buckets: Vec<String>,
    pub connected: Vec<crate::projects::BucketConnection>,
}

/// An account to add to a project's members: its number or email.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectMember {
    /// Such as `3` or `lee@example.com`.
    #[serde(deserialize_with = "number_or_text")]
    #[schemars(with = "String")]
    pub account: String,
}

fn number_or_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        other => Err(serde::de::Error::custom(format!(
            "an account number or email, not {other}"
        ))),
    }
}

/// Makes a key for an agent, which acts for the logged-in person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewKey {
    /// The agent's name, such as `claude-code`.
    pub agent: String,
}

/// Asks for a key for an agent on the laptop that sent `challenge`, from
/// the page `elrio login --agent` opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeyHandOff {
    /// The agent's name, such as `claude-code`; ignored for the command
    /// line.
    pub agent: String,
    /// From `elrio login`: 64 hex characters.
    pub challenge: String,
    /// A key for the person's own command line, acting as them, from
    /// `elrio login` without `--agent`.
    #[serde(default)]
    pub as_person: bool,
}

/// A code for the browser to take to the laptop, which collects the key
/// with it within 5 minutes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HandedOff {
    pub code: String,
    /// Set where something in front of elrio checks who is signed in before
    /// elrio sees a request (ARCHITECTURE.md §19): the laptop signs in there
    /// too, in the same browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front: Option<Front>,
}

/// The sign-in service as a laptop's own client of it: what stands in front
/// of elrio lets in requests that carry its access token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Front {
    /// Its issuer URL.
    pub issuer: String,
    /// The client identifier for command lines. It has no secret.
    pub client: String,
}

/// `elrio login` collecting its key: the code the browser brought, and the
/// verifier only the laptop knows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CollectKey {
    pub code: String,
    pub verifier: String,
}

/// A key just made: the key itself is shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MadeKey {
    pub key: crate::accounts::AgentKey,
    /// The key, starting `elrio_key_`; never shown again.
    pub token: String,
}

/// Gives an account another role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AccountRole {
    pub role: core_types::account::Role,
}

/// The answer to signing out: where to sign in again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignedOut {
    pub sign_in: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PermissionRule {
    pub action: Action,
    pub rule: Rule,
    /// What the action does, in words.
    pub what: String,
}

/// A list from a server that may be newer, without the actions this elrio
/// doesn't know: `elrio login` and `elrio cloud upgrade` read the answer for
/// the account and the version, and a new action must not stop them.
fn known<'de, D, T>(from: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let all = Vec::<serde_json::Value>::deserialize(from)?;
    Ok(all
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

impl Permissions {
    /// The rules every team has until teams can change them.
    pub fn starting() -> Self {
        Self {
            actions: Action::ALL
                .into_iter()
                .map(|action| PermissionRule {
                    action,
                    rule: core_types::permissions::starting_rule(action),
                    what: action.what().to_owned(),
                })
                .collect(),
            can_change: false,
            can: Vec::new(),
            invites: false,
            adds_versions: false,
            local_files: false,
            account: None,
            version: core_types::VERSION.to_owned(),
        }
    }
}

/// Asks `elrio serve` to fetch a pipeline version from git and add it to
/// the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddPipeline {
    pub name: String,
    pub version: String,
    /// `<repository>//<folder>@<tag, branch or commit>`.
    pub source: String,
}

/// A version in the catalogue, once added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineAdded {
    /// What happened, in words.
    pub message: String,
    pub name: String,
    pub version: String,
    pub tree: core_types::Digest,
    pub source: core_types::catalogue::PipelineSource,
    pub default: bool,
    /// Images its steps need whose builds started when it was added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub building: Vec<ImageWait>,
}

/// Which of the images that a pipeline version builds are there
/// (`GET /api/v1/pipelines/{name}/{version}/builds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionImages {
    pub built: Vec<ImageWait>,
    /// Not built, or being built.
    pub missing: Vec<ImageWait>,
}

/// Builds asked for a pipeline version's images
/// (`POST /api/v1/pipelines/{name}/{version}/builds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImagesBuilding {
    /// Images whose builds started, or were running already.
    pub building: Vec<ImageWait>,
    /// Images built already.
    pub built: Vec<ImageWait>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_servers_actions_are_skipped_and_the_rest_is_read() {
        let mut p = serde_json::to_value(Permissions::starting()).unwrap();
        let new = serde_json::json!({ "action": "fly", "rule": "ask", "what": "Fly" });
        p["actions"].as_array_mut().unwrap().push(new);
        p["can"] = serde_json::json!(["fly", "start-run"]);
        let read: Permissions = serde_json::from_value(p).unwrap();
        assert_eq!(read.actions.len(), Action::ALL.len());
        assert_eq!(read.can, [Action::StartRun]);
        assert_eq!(read.version, core_types::VERSION);
    }
}
