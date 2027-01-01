//! Append-only event log in Postgres (ARCHITECTURE.md §10).
//!
//! Every state transition and decision is a row in `elrio_events`. Triggers
//! reject updates, deletes and truncation, so the log is append-only at the
//! database level. `elrio_blob_producers` and `elrio_run_results` are
//! projections written in the same statement as their `OutputsCommitted` or
//! `TaskReused` event, so appending that event is what commits a step's
//! result (ARCHITECTURE.md §16.2). Several orchestrators can share one
//! database; run ids are globally unique.

use crate::session::{Db, DbError};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use core_types::Digest;
use core_types::event::{Event, LoggedEvent};
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::project::{AnalysisNumber, PipelineCode, ProjectKey, RunKind, RunNumber, RunRef};
use core_types::reuse::Actor;
use tokio_postgres::Row;

use crate::run_filter::{
    NamedRun, RunChoices, RunFilter, RunPipeline, RunPlace, RunPlaces, RunStarter, RunTally,
    RunVersion,
};

/// Where to file a run (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "to", rename_all = "snake_case")]
pub enum Filing {
    /// In this project, or in none; refused while the run is in an analysis.
    Project(Option<ProjectKey>),
    /// In this analysis, and so in its project; or out of its analysis,
    /// keeping the project it had through it.
    Analysis(Option<AnalysisNumber>),
}

/// The analysis and project a run is in now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub analysis: Option<AnalysisNumber>,
    pub project: Option<ProjectKey>,
}

#[derive(Debug, thiserror::Error)]
pub enum EventLogError {
    #[error("event log: {0}")]
    Database(String),
    #[error("event log: corrupt row {seq}: {message}")]
    Corrupt { seq: i64, message: String },
    #[error("event log: {0}")]
    Json(#[from] serde_json::Error),
    /// A request that cannot be done as asked, such as numbering a run in a
    /// project that does not exist. The message is for people.
    #[error("{0}")]
    Refused(String),
    /// Another orchestrator is in charge of the run (ARCHITECTURE.md §14.8).
    #[error("{REPLACED}")]
    Replaced,
}

/// What an orchestrator says that lost its run to another.
pub const REPLACED: &str = "this elrio is no longer in charge of the run: it was silent for \
     over a minute, and another elrio took the run over or recorded it as lost";

/// The database's code for a write by an orchestrator that was replaced
/// (crates/engine/migrations/0003_takeovers.sql).
const REPLACED_CODE: &str = "TBREP";

/// Whether the database refused a write because another orchestrator is in
/// charge of the run.
pub(crate) fn is_replaced(e: &DbError) -> bool {
    e.code().is_some_and(|c| c.code() == REPLACED_CODE)
}

pub type Result<T, E = EventLogError> = std::result::Result<T, E>;

fn db(e: DbError) -> EventLogError {
    match is_replaced(&e) {
        true => EventLogError::Replaced,
        false => EventLogError::Database(e.to_string()),
    }
}

/// Handle to the event log. Cheap to clone.
#[derive(Debug, Clone)]
pub struct EventLog {
    client: Db,
    /// The run this orchestrator is in charge of, and its number for it
    /// (ARCHITECTURE.md §14.8), which each write for that run quotes.
    charge: Option<(RunId, i64)>,
}

impl EventLog {
    /// Connects, creating the schema if needed.
    pub async fn connect(url: &str) -> crate::run::Result<Self> {
        Ok(Self {
            client: Db::connect(url).await?,
            charge: None,
        })
    }

    /// The same history, written as the orchestrator with this number for
    /// `run`.
    pub(crate) fn in_charge(&self, run: RunId, token: i64) -> Self {
        Self {
            client: self.client.clone(),
            charge: Some((run, token)),
        }
    }

    /// The number to quote in a write for `run`, if it is ours.
    pub(crate) fn token(&self, run: RunId) -> Option<i64> {
        self.charge.filter(|(r, _)| *r == run).map(|(_, t)| t)
    }

    pub(crate) fn client(&self) -> &Db {
        &self.client
    }

    /// The same history, for work that waits for as long as the database is
    /// away, or for a moment once `stop` is cancelled (ARCHITECTURE.md §10).
    pub fn patient(&self, stop: CancellationToken) -> Self {
        Self {
            client: self.client.patient(stop),
            charge: self.charge,
        }
    }

    /// Says that the work with this handle was told to stop, so that it
    /// waits only a moment from now on for a database that is away.
    pub(crate) fn told_to_stop(&self) {
        self.client.told_to_stop();
    }

    /// The pipeline catalogue, on the same connection.
    pub fn catalogue(&self) -> crate::catalogue::Catalogue {
        crate::catalogue::Catalogue::new(self.client.clone())
    }

    /// Launches that wait for their images (ARCHITECTURE.md §6.7).
    pub fn waiting_launches(&self) -> crate::waiting::WaitingLaunches {
        crate::waiting::WaitingLaunches::new(self.client.clone())
    }

    /// The build history (ARCHITECTURE.md §6.7), on the same connection.
    pub fn builds(&self) -> crate::builds::Builds {
        crate::builds::Builds::new(self.client.clone())
    }

    /// The request history (ARCHITECTURE.md §15.1), on the same connection.
    pub fn requests(&self) -> crate::requests::Requests {
        crate::requests::Requests::new(self.client.clone())
    }

    /// The install's ID and its own history (ARCHITECTURE.md §5.3), on the
    /// same connection.
    pub fn install(&self) -> crate::install::Install {
        crate::install::Install::new(self.client.clone())
    }

    /// This database's install ID.
    pub async fn install_id(
        &self,
    ) -> std::result::Result<core_types::ids::InstallId, crate::install::InstallError> {
        self.install().id().await
    }

    /// The projects (ARCHITECTURE.md §18), on the same connection.
    pub fn projects(&self) -> crate::projects::Projects {
        crate::projects::Projects::new(self.client.clone())
    }

    /// The analyses (ARCHITECTURE.md §18), on the same connection.
    pub fn analyses(&self) -> crate::analyses::Analyses {
        crate::analyses::Analyses::new(self.client.clone())
    }

    /// The accounts and logins (ARCHITECTURE.md §19), on the same connection.
    pub fn accounts(&self) -> crate::accounts::Accounts {
        crate::accounts::Accounts::new(self.client.clone())
    }

    /// The live tables, on the same connection.
    pub(crate) fn live(&self) -> crate::live::Live {
        crate::live::Live::new(self.client.clone())
    }

    /// Appends an event; returns its sequence number once committed.
    pub async fn append(&self, run_id: RunId, event: Event) -> Result<i64> {
        let payload = serde_json::to_value(&event)?;
        // A result: its step, task hash, manifest, every blob, and the run it
        // was reused from.
        let (step, task, manifest, blobs, from_run) = match &event {
            Event::OutputsCommitted {
                step,
                task_hash,
                manifest,
                blobs,
            } => (Some(step), *task_hash, *manifest, blobs, None),
            Event::TaskReused {
                step,
                task_hash,
                manifest,
                blobs,
                from_run,
            } => (Some(step), *task_hash, *manifest, blobs, Some(from_run)),
            _ => (
                None,
                Digest::of_blob(b""),
                Digest::of_blob(b""),
                &Vec::new(),
                None,
            ),
        };
        // A number: its row in `elrio_run_numbers`; a filing: its row in
        // `elrio_run_filings` (ARCHITECTURE.md §18).
        let (code, kind, number) = match &event {
            Event::RunNumbered {
                pipeline,
                kind,
                number,
            } => (
                Some(pipeline.as_str()),
                kind.as_str(),
                i64::try_from(*number).unwrap_or(i64::MAX),
            ),
            _ => (None, "run", 0),
        };
        let (filed, project, analysis) = match &event {
            Event::RunFiled {
                project, analysis, ..
            } => (
                true,
                project.as_ref().map(ProjectKey::as_str),
                analysis.map(crate::analyses::number_i64),
            ),
            _ => (false, None, None),
        };
        let mut all: Vec<String> = Vec::new();
        if step.is_some() {
            all = blobs.iter().map(Digest::to_hex).collect();
            all.push(manifest.to_hex());
        }
        let (run, ts_ms) = (run_id.to_string(), now_ms());
        let token = self.token(run_id);
        // Exactly once, even if the database restarts as it is written.
        let rows = self
            .client
            .once(
                (
                    "WITH e AS (
                   INSERT INTO elrio_events (run_id, ts_ms, kind, payload, token) VALUES ($1, $2, $3, $4, $16) RETURNING seq),
                 p AS (
                   INSERT INTO elrio_blob_producers (blob, task_hash, manifest, seq)
                   SELECT u.d, $5, $6, e.seq FROM e, unnest($7::text[]) AS u(d)),
                 r AS (
                   INSERT INTO elrio_run_results (run_id, step, task_hash, manifest, from_run, seq)
                   SELECT $1, $8::text, $5, $6, $9::text, e.seq FROM e WHERE $8::text IS NOT NULL),
                 n AS (
                   INSERT INTO elrio_run_numbers (pipeline, kind, number, run_id, seq)
                   SELECT $10::text, $11::text, $12::bigint, $1, e.seq FROM e WHERE $10::text IS NOT NULL),
                 f AS (
                   INSERT INTO elrio_run_filings (run_id, project, analysis, seq)
                   SELECT $1, $14::text, $15::bigint, e.seq FROM e WHERE $13::bool)
                 SELECT seq FROM e",
                    &[
                        &run,
                        &ts_ms,
                        &event.kind(),
                        &payload,
                        &task.to_hex(),
                        &manifest.to_hex(),
                        &all,
                        &step.map(|s| s.as_str()),
                        &from_run.map(|r| r.to_string()),
                        &code,
                        &kind,
                        &number,
                        &filed,
                        &project,
                        &analysis,
                        &token,
                    ],
                ),
                (
                    "SELECT seq FROM elrio_events
                     WHERE run_id = $1 AND ts_ms = $2 AND payload = $3",
                    &[&run, &ts_ms, &payload],
                ),
            )
            .await
            .map_err(db)?;
        match rows.first() {
            Some(row) => Ok(row.get(0)),
            None => Err(EventLogError::Database("the event was not recorded".into())),
        }
    }

    /// The manifest `run` recorded for a step with `task_hash`, committed or
    /// reused, if any (ARCHITECTURE.md §16.5).
    pub async fn run_result(&self, run: RunId, task_hash: Digest) -> Result<Option<Digest>> {
        let row = self
            .client
            .query_opt(
                "SELECT manifest FROM elrio_run_results WHERE run_id = $1 AND task_hash = $2
                 ORDER BY seq LIMIT 1",
                &[&run.to_string(), &task_hash.to_hex()],
            )
            .await
            .map_err(db)?;
        row.map(|r| parse_digest(r.get(0))).transpose()
    }

    /// Every result `run` recorded, by step: task hash, manifest, and the run
    /// it was reused from.
    pub async fn run_results(&self, run: RunId) -> Result<Vec<RunResult>> {
        let rows = self
            .client
            .query(
                "SELECT step, task_hash, manifest, from_run FROM elrio_run_results
                 WHERE run_id = $1 ORDER BY step",
                &[&run.to_string()],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let step: String = r.get(0);
                let from_run: Option<String> = r.get(3);
                Ok(RunResult {
                    step: step.parse().map_err(|_| EventLogError::Corrupt {
                        seq: -1,
                        message: format!("bad step {step}"),
                    })?,
                    task_hash: parse_digest(r.get(1))?,
                    manifest: parse_digest(r.get(2))?,
                    from_run: from_run
                        .map(|f| {
                            f.parse().map_err(|_| EventLogError::Corrupt {
                                seq: -1,
                                message: format!("bad run id {f}"),
                            })
                        })
                        .transpose()?,
                })
            })
            .collect()
    }

    /// Gives `run` the next number of `kind` for the pipeline `code`
    /// (ARCHITECTURE.md §18), once, when it starts. A number is never given
    /// twice, even to runs numbered at the same moment.
    pub async fn number_run(
        &self,
        run: RunId,
        code: &PipelineCode,
        kind: RunKind,
    ) -> Result<RunNumber> {
        // Another run can take the same number between the read and the
        // append; its primary key then refuses ours, and we take the next.
        for _ in 0..100 {
            let row = self
                .client
                .query_one(
                    "SELECT COALESCE(max(number), 0) + 1 FROM elrio_run_numbers
                     WHERE pipeline = $1 AND kind = $2",
                    &[&code.as_str(), &kind.as_str()],
                )
                .await
                .map_err(db)?;
            let next: i64 = row.get(0);
            let number = u64::try_from(next).unwrap_or(1);
            let event = Event::RunNumbered {
                pipeline: code.clone(),
                kind,
                number,
            };
            match self.append(run, event).await {
                Ok(_) => {
                    return Ok(RunNumber {
                        pipeline: code.clone(),
                        kind,
                        number,
                    });
                }
                Err(EventLogError::Database(m)) if m.starts_with("23505:") => continue,
                Err(EventLogError::Database(m)) if m.starts_with("23503:") => {
                    return Err(EventLogError::Refused(format!(
                        "no pipeline in the catalogue has the code {code}; `elrio pipelines` lists them"
                    )));
                }
                Err(e) => return Err(e),
            }
        }
        Err(EventLogError::Database(format!(
            "could not number run {run} of {code}: too many runs at once"
        )))
    }

    /// The runs that made the blob (a step's output or a manifest) or read
    /// it (an input copied into the store), each once.
    pub async fn runs_with_blob(&self, digest: Digest) -> Result<Vec<RunId>> {
        let rows = self
            .client
            .query(
                "SELECT e.run_id FROM elrio_blob_producers b JOIN elrio_events e ON e.seq = b.seq
                 WHERE b.blob = $1
                 UNION
                 SELECT run_id FROM elrio_events
                 WHERE kind = 'source_mirrored' AND payload->>'digest' = $1",
                &[&digest.to_hex()],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let s: String = r.get(0);
                s.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad run id {s}"),
                })
            })
            .collect()
    }

    /// The run's verdict within its analysis, with who gave it, or none.
    pub async fn verdict(
        &self,
        run: RunId,
    ) -> Result<Option<(core_types::event::Verdict, Option<Actor>)>> {
        Ok(self.verdicts(&[run]).await?.remove(&run))
    }

    /// The verdict of each of `runs` that has one, with who gave it.
    pub async fn verdicts(
        &self,
        runs: &[RunId],
    ) -> Result<BTreeMap<RunId, (core_types::event::Verdict, Option<Actor>)>> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT DISTINCT ON (run_id) run_id, payload FROM elrio_events
                 WHERE run_id = ANY($1) AND kind = 'run_signed_off'
                 ORDER BY run_id, seq DESC",
                &[&ids],
            )
            .await
            .map_err(db)?;
        let mut out = BTreeMap::new();
        for r in &rows {
            if let Event::RunSignedOff { verdict, by, .. } = serde_json::from_value(r.get(1))?
                && verdict != core_types::event::Verdict::Cleared
            {
                out.insert(parse_run_id(r.get(0))?, (verdict, by));
            }
        }
        Ok(out)
    }

    /// Signs `run` off within its analysis (ARCHITECTURE.md §18). False,
    /// with nothing appended, when it has that verdict already.
    pub async fn sign_off(
        &self,
        run: RunId,
        verdict: core_types::event::Verdict,
        by: Option<Actor>,
    ) -> Result<bool> {
        use core_types::event::Verdict;
        let refused = |m: String| Err(EventLogError::Refused(m));
        let name = self.run_name(run).await?;
        let Some(analysis) = self.run_place(run).await?.analysis else {
            return refused(format!(
                "{name} is not in an analysis, and a run is signed off only within one: add it with elrio runs file {name} --analysis <n>"
            ));
        };
        let now = self.verdict(run).await?.map(|(v, _)| v);
        let verdict = match verdict {
            Verdict::Rejected { reason } => {
                let reason = reason
                    .map(|r| r.trim().to_owned())
                    .filter(|r| !r.is_empty());
                if reason.as_ref().is_some_and(|r| r.chars().count() > 500) {
                    return refused(
                        "a reason for a rejection can have at most 500 characters".into(),
                    );
                }
                Verdict::Rejected { reason }
            }
            Verdict::Accepted => {
                let succeeded =
                    self.run_events(run)
                        .await?
                        .iter()
                        .rev()
                        .find_map(|e| match &e.event {
                            Event::RunFinished { status, .. } => Some(*status),
                            _ => None,
                        })
                        == Some(core_types::event::RunStatus::Succeeded);
                if !succeeded {
                    return refused(format!(
                        "{name} has not succeeded, and only a run that succeeded can be accepted"
                    ));
                }
                Verdict::Accepted
            }
            Verdict::Superseded { by_run } => {
                if by_run == run {
                    return refused(format!("{name} cannot be superseded by itself"));
                }
                let other = self.run_place(by_run).await?;
                if other.analysis != Some(analysis) {
                    let other_name = self.run_name(by_run).await?;
                    return refused(format!(
                        "{other_name} is not in analysis {analysis}, and a run is superseded only by another run in its analysis"
                    ));
                }
                Verdict::Superseded { by_run }
            }
            Verdict::Cleared => {
                if now.is_none() {
                    return refused(format!("{name} has no verdict to clear"));
                }
                Verdict::Cleared
            }
        };
        if now.as_ref() == Some(&verdict) {
            return Ok(false);
        }
        self.append(
            run,
            Event::RunSignedOff {
                analysis,
                verdict,
                by,
            },
        )
        .await?;
        Ok(true)
    }

    /// Whether `run` can be stopped now (ARCHITECTURE.md §15.2), or why not.
    /// `None` if there is no such run.
    pub async fn stoppable(&self, run: RunId) -> Result<Option<Stoppable>> {
        use crate::launch::LaunchState;
        let refused = |m: String| Err(EventLogError::Refused(m));
        let events = self.run_events(run).await?;
        if events.is_empty() {
            return match self.waiting_launches().get(run).await?.map(|l| l.state) {
                None => Ok(None),
                Some(LaunchState::Stopped) => Ok(Some(Stoppable::Asked)),
                Some(LaunchState::Failed) => {
                    refused(format!("{run} did not start, so there is nothing to stop"))
                }
                Some(LaunchState::Waiting | LaunchState::Starting | LaunchState::Started) => {
                    Ok(Some(Stoppable::NotStarted))
                }
            };
        }
        let name = self.run_name(run).await?;
        let any = |f: fn(&Event) -> bool| events.iter().any(|e| f(&e.event));
        if any(|e| matches!(e, Event::RunFinished { .. })) {
            return refused(format!(
                "{name} has already ended, so there is nothing to stop"
            ));
        }
        // An interrupted one stops as soon as another elrio takes it over.
        let gone = self.run_last_seen(run).await?.is_some_and(|s| s.lost());
        if gone || any(|e| matches!(e, Event::RunLost { .. })) {
            return refused(format!(
                "{name} was lost: the elrio that ran it is gone, so it starts no more steps"
            ));
        }
        if any(|e| matches!(e, Event::RunStopAsked { .. })) {
            return Ok(Some(Stoppable::Asked));
        }
        Ok(Some(Stoppable::Going))
    }

    /// Asks for `run` to stop (ARCHITECTURE.md §15.2). Its orchestrator sees
    /// that within [`crate::run::LOOK_FOR_STOP`]; one that has not started
    /// yet never does. False, with nothing recorded, when it was asked
    /// already.
    pub async fn stop_run(
        &self,
        run: RunId,
        by: Actor,
        approved_by: Option<Actor>,
    ) -> Result<bool> {
        match self.stoppable(run).await? {
            None => return Err(EventLogError::Refused(format!("there is no run {run}"))),
            Some(Stoppable::Asked) => return Ok(false),
            Some(Stoppable::NotStarted) => {
                let stopped = crate::waiting::LaunchEvent::Stopped {
                    run_id: run,
                    by,
                    approved_by,
                };
                self.waiting_launches().append(&stopped).await?;
            }
            Some(Stoppable::Going) => {
                self.append(run, Event::RunStopAsked { by, approved_by })
                    .await?;
            }
        }
        Ok(true)
    }

    /// Whether someone asked for `run`, which is going, to stop. If they did
    /// just before it started, its history says so from now on.
    pub(crate) async fn stop_asked(&self, run: RunId) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_events
                                WHERE kind = 'run_stop_asked' AND run_id = $1),
                        EXISTS (SELECT 1 FROM elrio_launch_events
                                WHERE run_id = $1 AND payload->>'type' = 'stopped')",
                &[&run.to_string()],
            )
            .await
            .map_err(db)?;
        let (asked, before): (bool, bool) = (row.get(0), row.get(1));
        if !asked
            && before
            && let Some((by, approved_by)) = self.waiting_launches().stopped(run).await?
        {
            self.append(run, Event::RunStopAsked { by, approved_by })
                .await?;
        }
        Ok(asked || before)
    }

    /// Files `run` (ARCHITECTURE.md §18). False, with nothing appended,
    /// when it is filed there already. A run in an analysis is in the
    /// analysis's project, so it cannot be filed in another project until
    /// it leaves the analysis; leaving keeps the project it had through it.
    pub async fn file_run(&self, run: RunId, filing: Filing, by: Option<Actor>) -> Result<bool> {
        let now = self.run_place(run).await?;
        let (analysis, project) = match filing {
            Filing::Project(project) => {
                if let Some(p) = &project
                    && !self.projects().exists(p).await?
                {
                    return Err(EventLogError::Refused(format!(
                        "there is no project {p}; `elrio projects` lists them"
                    )));
                }
                if let Some(a) = now.analysis {
                    if now.project == project {
                        return Ok(false);
                    }
                    let name = self.run_name(run).await?;
                    let in_project = now
                        .project
                        .as_ref()
                        .map_or_else(|| "in no project".to_owned(), |p| format!("in project {p}"));
                    return Err(EventLogError::Refused(format!(
                        "{name} is in analysis {a}, which is {in_project}, and a run is in its analysis's project. Take it out of the analysis first, or move the analysis"
                    )));
                }
                (None, project)
            }
            Filing::Analysis(Some(a)) => {
                let found = self
                    .analyses()
                    .get(a)
                    .await?
                    .ok_or_else(|| crate::analyses::missing(a))?;
                (Some(a), found.project)
            }
            Filing::Analysis(None) => (None, now.project.clone()),
        };
        if now.analysis == analysis && (analysis.is_some() || now.project == project) {
            return Ok(false);
        }
        // An accepted run never drifts away from the question it answered.
        if now.analysis.is_some()
            && now.analysis != analysis
            && let Some((verdict, _)) = self.verdict(run).await?
        {
            let name = self.run_name(run).await?;
            return Err(EventLogError::Refused(format!(
                "{name} is {} in analysis {}: clear its verdict before it leaves",
                verdict_words(&verdict),
                now.analysis.map_or_else(String::new, |a| a.to_string())
            )));
        }
        self.append(
            run,
            Event::RunFiled {
                project,
                analysis,
                by,
            },
        )
        .await?;
        Ok(true)
    }

    /// The project `run` is in now, if any: its analysis's, if it has one.
    pub async fn run_project(&self, run: RunId) -> Result<Option<ProjectKey>> {
        Ok(self.run_place(run).await?.project)
    }

    /// The analysis and project `run` is in now (ARCHITECTURE.md §18).
    pub async fn run_place(&self, run: RunId) -> Result<Place> {
        Ok(self
            .run_places(&[run])
            .await?
            .remove(&run)
            .unwrap_or_default())
    }

    /// Where each of these runs is now; a run that is nowhere is left out.
    pub async fn run_places(&self, runs: &[RunId]) -> Result<BTreeMap<RunId, Place>> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT run_id, analysis, project FROM elrio_run_places WHERE run_id = ANY($1)",
                &[&ids],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|row| {
                let corrupt = |message: String| EventLogError::Corrupt { seq: -1, message };
                let analysis: Option<i64> = row.get(1);
                let project: Option<String> = row.get(2);
                let place = Place {
                    analysis: analysis
                        .map(|n| {
                            u64::try_from(n)
                                .ok()
                                .and_then(AnalysisNumber::new)
                                .ok_or_else(|| corrupt(format!("bad analysis number {n}")))
                        })
                        .transpose()?,
                    project: project
                        .map(|k| {
                            k.parse()
                                .map_err(|_| corrupt(format!("bad project key {k}")))
                        })
                        .transpose()?,
                };
                Ok((parse_run_id(row.get(0))?, place))
            })
            .collect()
    }

    /// `run`'s number as text, or its run ID if it has none.
    pub(crate) async fn run_name(&self, run: RunId) -> Result<String> {
        Ok(self
            .run_number(run)
            .await?
            .map_or_else(|| run.to_string(), |n| n.to_string()))
    }

    /// Sets `run`'s title, or clears it with `None` or an empty title.
    pub async fn title_run(
        &self,
        run: RunId,
        title: Option<&str>,
        by: Option<Actor>,
    ) -> Result<()> {
        let title = title.map(str::trim).filter(|t| !t.is_empty());
        if title.is_some_and(|t| t.chars().count() > 200) {
            return Err(EventLogError::Refused(
                "a title must be at most 200 characters".into(),
            ));
        }
        self.append(
            run,
            Event::RunTitled {
                title: title.map(str::to_owned),
                by,
            },
        )
        .await?;
        Ok(())
    }

    /// The run a reference names: a run ID as it is, or the run with that
    /// number. `None` if no run has it.
    pub async fn resolve(&self, run: &RunRef) -> Result<Option<RunId>> {
        let n = match run {
            RunRef::Id(id) => return Ok(Some(*id)),
            RunRef::Number(n) => n,
        };
        let row = self
            .client
            .query_opt(
                "SELECT run_id FROM elrio_run_numbers WHERE pipeline = $1 AND kind = $2 AND number = $3",
                &[
                    &n.pipeline.as_str(),
                    &n.kind.as_str(),
                    &i64::try_from(n.number).unwrap_or(i64::MAX),
                ],
            )
            .await
            .map_err(db)?;
        row.map(|r| parse_run_id(r.get(0))).transpose()
    }

    /// `run`'s number.
    pub async fn run_number(&self, run: RunId) -> Result<Option<RunNumber>> {
        Ok(self.run_numbers(&[run]).await?.remove(&run))
    }

    /// The number of each of `runs` that has one.
    pub async fn run_numbers(
        &self,
        runs: &[RunId],
    ) -> Result<std::collections::BTreeMap<RunId, RunNumber>> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT DISTINCT ON (run_id) run_id, pipeline, kind, number FROM elrio_run_numbers
                 WHERE run_id = ANY($1) ORDER BY run_id, seq DESC",
                &[&ids],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let code: String = r.get(1);
                let kind: String = r.get(2);
                let number: i64 = r.get(3);
                let corrupt = |what: &str| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad {what} in elrio_run_numbers"),
                };
                Ok((
                    parse_run_id(r.get(0))?,
                    RunNumber {
                        pipeline: code.parse().map_err(|_| corrupt("code"))?,
                        kind: kind.parse().map_err(|_| corrupt("kind"))?,
                        number: u64::try_from(number).unwrap_or(0),
                    },
                ))
            })
            .collect()
    }

    /// Runs that copied an input with this digest into their own area.
    pub async fn runs_with_source(&self, digest: Digest) -> Result<Vec<RunId>> {
        let rows = self
            .client
            .query(
                "SELECT DISTINCT run_id FROM elrio_events
                 WHERE kind = 'source_mirrored' AND payload->>'digest' = $1",
                &[&digest.to_hex()],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let s: String = r.get(0);
                s.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad run id {s}"),
                })
            })
            .collect()
    }

    /// Whether `run` has ended: finished, or recorded as lost.
    pub async fn run_ended(&self, run: RunId) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_events WHERE run_id = $1
                                AND kind IN ('run_finished', 'run_lost'))",
                &[&run.to_string()],
            )
            .await
            .map_err(db)?;
        Ok(row.get(0))
    }

    /// The runs that may still reuse files from `run`: those in progress, and
    /// those that are interrupted and may be taken over.
    pub async fn reusing_from(&self, run: RunId) -> Result<Vec<RunId>> {
        self.runs_of(
            "SELECT s.run_id FROM elrio_events s JOIN elrio_runs r ON r.run_id = s.run_id
             WHERE s.kind = 'run_started' AND s.payload->'reuse'->>'from_run' = $1
               AND r.last_seen > now() - make_interval(secs => GREATEST($2::float8, r.held_for_s))
               AND NOT EXISTS (SELECT 1 FROM elrio_events e WHERE e.run_id = s.run_id
                               AND e.kind IN ('run_finished', 'run_lost'))
             ORDER BY s.seq",
            &[&run.to_string(), &crate::run::RUN_LOST_AFTER.as_secs_f64()],
        )
        .await
    }

    /// The runs whose cleanup has not finished.
    pub async fn unfinished_cleanups(&self) -> Result<Vec<RunId>> {
        self.runs_of(
            "SELECT DISTINCT s.run_id FROM elrio_events s
             WHERE s.kind = 'run_cleanup_started'
               AND NOT EXISTS (SELECT 1 FROM elrio_events e WHERE e.run_id = s.run_id
                               AND e.kind = 'run_cleaned_up')
             ORDER BY s.run_id",
            &[],
        )
        .await
    }

    /// The runs now in `project` that succeeded before `before_ms`, and were
    /// not put there since, by themselves or with their analysis, whose
    /// pipeline marks its results, and that were not cleaned up yet.
    pub(crate) async fn due_for_cleanup(
        &self,
        project: &ProjectKey,
        before_ms: i64,
    ) -> Result<Vec<RunId>> {
        self.runs_of(
            "SELECT p.run_id FROM elrio_run_places p
             JOIN elrio_events s ON s.run_id = p.run_id AND s.kind = 'run_started'
             JOIN elrio_events f ON f.run_id = p.run_id AND f.kind = 'run_finished'
             WHERE p.project = $1 AND f.payload->>'status' = 'succeeded' AND f.ts_ms <= $2
               AND s.payload ? 'results'
               AND NOT EXISTS (SELECT 1 FROM elrio_events e WHERE e.run_id = p.run_id
                               AND (e.kind = 'run_cleanup_started'
                                    OR e.kind = 'run_filed' AND e.ts_ms > $2))
               AND NOT EXISTS (SELECT 1 FROM elrio_analysis_events a WHERE a.ts_ms > $2
                               AND a.payload->>'type' = 'filed'
                               AND (a.payload->>'number')::bigint = p.analysis)
             ORDER BY p.run_id",
            &[&project.as_str(), &before_ms],
        )
        .await
    }

    async fn runs_of(
        &self,
        sql: &'static str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> Result<Vec<RunId>> {
        let rows = self.client.query(sql, params).await.map_err(db)?;
        rows.iter()
            .map(|r| {
                let s: String = r.get(0);
                s.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad run id {s}"),
                })
            })
            .collect()
    }

    /// Whether `run` put work on the queue, that is, ran with workers.
    pub async fn run_used_workers(&self, run: RunId) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_tasks WHERE run_id = $1)",
                &[&run.to_string()],
            )
            .await
            .map_err(db)?;
        Ok(row.get(0))
    }

    /// The digest and size an exact S3 object was imported as, if it was
    /// (ARCHITECTURE.md §16.4).
    pub async fn imported(&self, memo_key: Digest) -> Result<Option<(Digest, u64)>> {
        let row = self
            .client
            .query_opt(
                "SELECT digest, size FROM elrio_imports WHERE memo_key = $1",
                &[&memo_key.to_hex()],
            )
            .await
            .map_err(db)?;
        row.map(|r| {
            let size: i64 = r.get(1);
            Ok((parse_digest(r.get(0))?, u64::try_from(size).unwrap_or(0)))
        })
        .transpose()
    }

    /// Remembers that an S3 object was imported as `digest`. The first
    /// record for an object is kept.
    pub async fn record_import(&self, memo_key: Digest, digest: Digest, size: u64) -> Result<()> {
        self.client
            .execute(
                "INSERT INTO elrio_imports (memo_key, digest, size) VALUES ($1, $2, $3)
                 ON CONFLICT (memo_key) DO NOTHING",
                &[
                    &memo_key.to_hex(),
                    &digest.to_hex(),
                    &i64::try_from(size).unwrap_or(i64::MAX),
                ],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// All events of one run, in order.
    pub async fn run_events(&self, run_id: RunId) -> Result<Vec<LoggedEvent>> {
        let rows = self
            .client
            .query(
                "SELECT seq, run_id, ts_ms, payload FROM elrio_events WHERE run_id = $1 ORDER BY seq",
                &[&run_id.to_string()],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }

    /// A run's events of these kinds, in order.
    pub async fn run_events_of(&self, run_id: RunId, kinds: &[&str]) -> Result<Vec<LoggedEvent>> {
        let rows = self
            .client
            .query(
                "SELECT seq, run_id, ts_ms, payload FROM elrio_events \
                 WHERE run_id = $1 AND kind = ANY($2) ORDER BY seq",
                &[&run_id.to_string(), &kinds],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }

    /// Events of one run after `after_seq`, in order.
    pub async fn run_events_since(
        &self,
        run_id: RunId,
        after_seq: i64,
    ) -> Result<Vec<LoggedEvent>> {
        let rows = self
            .client
            .query(
                "SELECT seq, run_id, ts_ms, payload FROM elrio_events WHERE run_id = $1 AND seq > $2 ORDER BY seq",
                &[&run_id.to_string(), &after_seq],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }

    /// What the list of runs needs of a run's history after `after_seq`, in
    /// order: every entry but those about an attempt's figures, logs and
    /// machines, and about inputs, which change nothing it shows.
    pub(crate) async fn listed_events_since(
        &self,
        after: &[(RunId, i64)],
    ) -> Result<Vec<LoggedEvent>> {
        let runs: Vec<String> = after.iter().map(|(r, _)| r.to_string()).collect();
        let seqs: Vec<i64> = after.iter().map(|(_, seq)| *seq).collect();
        let rows = self
            .client
            .query(
                "SELECT e.seq, e.run_id, e.ts_ms, e.payload
                 FROM unnest($1::text[], $2::bigint[]) AS a(run_id, seq)
                 JOIN elrio_events e ON e.run_id = a.run_id AND e.seq > a.seq
                 WHERE e.kind NOT IN ('attempt_measured', 'attempt_logged', 'task_handed_back',
                                      'source_mirrored', 'source_retried', 'source_failed')
                 ORDER BY e.seq",
                &[&runs, &seqs],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }

    /// Every event, in order.
    pub async fn all_events(&self) -> Result<Vec<LoggedEvent>> {
        let rows = self
            .client
            .query(
                "SELECT seq, run_id, ts_ms, payload FROM elrio_events ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }

    /// The most recently started run in this database.
    pub async fn latest_run(&self) -> Result<Option<RunId>> {
        let row = self
            .client
            .query_opt("SELECT run_id FROM elrio_events WHERE kind = 'run_started' ORDER BY seq DESC LIMIT 1", &[])
            .await
            .map_err(db)?;
        row.map(|r| {
            let s: String = r.get(0);
            s.parse().map_err(|_| EventLogError::Corrupt {
                seq: -1,
                message: format!("bad run id {s}"),
            })
        })
        .transpose()
    }

    /// The elrio version that `run_id` runs on, once it has started.
    pub async fn run_version(&self, run_id: RunId) -> Result<Option<String>> {
        let row = self
            .client
            .query_opt(
                "SELECT payload->>'engine_version' FROM elrio_events WHERE run_id = $1 AND kind = 'run_started' LIMIT 1",
                &[&run_id.to_string()],
            )
            .await
            .map_err(db)?;
        Ok(row.and_then(|r| r.get(0)))
    }

    /// Runs newest first, by when they started: at most `limit`, only
    /// those that started before `before` when it is given, and only those
    /// now in `project` when it is given.
    pub async fn run_ids(
        &self,
        before: Option<RunId>,
        limit: i64,
        project: Option<&ProjectKey>,
    ) -> Result<Vec<RunId>> {
        let filter = RunFilter {
            projects: project.cloned().into_iter().collect(),
            ..RunFilter::default()
        };
        self.run_ids_where(before, limit, &filter).await
    }

    /// The runs that `filter` names, in its order: at most `limit`, only
    /// those that come after `before` when it is given.
    pub async fn run_ids_where(
        &self,
        before: Option<RunId>,
        limit: i64,
        filter: &RunFilter,
    ) -> Result<Vec<RunId>> {
        let q = filter.list(before, limit, self.lost_after_s());
        let rows = self.client.query(&q.sql, &q.values()).await.map_err(db)?;
        rows.iter().map(|r| parse_run_id(r.get(0))).collect()
    }

    /// How long an orchestrator may be silent before its run is lost, or
    /// none straight after the database was away, when silence may only mean
    /// that it could not write yet.
    fn lost_after_s(&self) -> Option<f64> {
        let after = crate::run::RUN_LOST_AFTER;
        (self.client.reachable_for() > after).then_some(after.as_secs_f64())
    }

    /// How many runs `filter` names, by each thing that it narrows by.
    pub async fn count_runs(&self, filter: &RunFilter) -> Result<RunTally> {
        let q = filter.count(self.lost_after_s());
        let rows = self.client.query(&q.sql, &q.values()).await.map_err(db)?;
        let mut tally = RunTally::default();
        for r in &rows {
            tally.add(r.get(0), r.get(1), r.get(2));
        }
        Ok(tally)
    }

    /// Where the runs that `filter` names are filed.
    pub async fn run_filings(&self, filter: &RunFilter) -> Result<RunPlaces> {
        let q = filter.places(self.lost_after_s());
        let rows = self.client.query(&q.sql, &q.values()).await.map_err(db)?;
        let corrupt = |message: String| EventLogError::Corrupt { seq: -1, message };
        let mut places = Vec::with_capacity(rows.len());
        for r in &rows {
            let project: Option<String> = r.get(0);
            let analysis: Option<i64> = r.get(1);
            let accepted: Vec<String> = r.get(5);
            let accepted: Vec<RunId> = accepted
                .into_iter()
                .map(parse_run_id)
                .collect::<Result<_>>()?;
            let bad = || corrupt(format!("bad analysis number {analysis:?}"));
            places.push(RunPlace {
                project: project
                    .map(|k| {
                        k.parse()
                            .map_err(|_| corrupt(format!("bad project key {k}")))
                    })
                    .transpose()?,
                analysis: analysis
                    .map(|n| {
                        let n = u64::try_from(n).ok();
                        n.and_then(AnalysisNumber::new).ok_or_else(bad)
                    })
                    .transpose()?,
                runs: r.get(2),
                running: r.get(3),
                last_ms: r.get(4),
                accepted: accepted
                    .into_iter()
                    .map(|run_id| NamedRun {
                        run_id,
                        number: None,
                    })
                    .collect(),
            });
        }
        let mut named: Vec<&mut NamedRun> =
            places.iter_mut().flat_map(|p| &mut p.accepted).collect();
        let ids: Vec<RunId> = named.iter().map(|r| r.run_id).collect();
        let mut numbers = self.run_numbers(&ids).await?;
        for run in &mut named {
            run.number = numbers.remove(&run.run_id);
        }
        Ok(RunPlaces { places })
    }

    /// The pipelines, versions and starters of the runs that `filter` names.
    pub async fn run_choices(&self, filter: &RunFilter) -> Result<RunChoices> {
        let mut out = RunChoices::default();
        let q = filter.pipelines(self.lost_after_s());
        for r in self.client.query(&q.sql, &q.values()).await.map_err(db)? {
            let name: String = r.get(0);
            let version = RunVersion {
                version: r.get(1),
                runs: r.get(2),
                last_ms: r.get(3),
            };
            match out.pipelines.last_mut() {
                Some(p) if p.name == name => p.versions.push(version),
                _ => out.pipelines.push(RunPipeline {
                    name,
                    versions: vec![version],
                }),
            }
        }
        let q = filter.starters(self.lost_after_s());
        for r in self.client.query(&q.sql, &q.values()).await.map_err(db)? {
            out.started_by.push(RunStarter {
                key: r.get(0),
                actor: serde_json::from_value(r.get(1))?,
            });
        }
        Ok(out)
    }

    /// Records that the orchestrator of `run_id` is alive. Not an event:
    /// liveness is operational state, not provenance. Refused once another
    /// one is in charge.
    pub async fn run_alive(&self, run_id: RunId, host: &str) -> Result<()> {
        if let Some(token) = self.token(run_id) {
            let ours = self
                .client
                .execute(
                    "UPDATE elrio_runs SET last_seen = now() WHERE run_id = $1 AND token = $2",
                    &[&run_id.to_string(), &token],
                )
                .await
                .map_err(db)?;
            return match ours {
                0 => Err(EventLogError::Replaced),
                _ => Ok(()),
            };
        }
        self.client
            .execute(
                "INSERT INTO elrio_runs (run_id, host, last_seen) VALUES ($1, $2, now())
                 ON CONFLICT (run_id) DO UPDATE SET last_seen = now()",
                &[&run_id.to_string(), &host],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// How many of a run's input copies are queued and not yet taken by a
    /// worker (the queue's `source:` jobs, crates/engine/src/queue.rs).
    pub async fn copies_waiting_for_worker(&self, run_id: RunId) -> Result<usize> {
        let row = self
            .client
            .query_one(
                "SELECT count(*) FROM elrio_tasks
                 WHERE run_id = $1 AND step LIKE 'source:%' AND state = 'queued'",
                &[&run_id.to_string()],
            )
            .await
            .map_err(db)?;
        let n: i64 = row.get(0);
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// The attempts of these runs that no machine is running: still queued,
    /// or taken by a worker that has gone quiet. Runs that need no workers
    /// have none. With each, since when it waits: since it was queued or
    /// handed back, or since its worker's lease ran out.
    pub async fn waiting_attempts(&self, runs: &[RunId]) -> Result<BTreeMap<AttemptId, i64>> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT attempt, (EXTRACT(EPOCH FROM
                   CASE state WHEN 'queued' THEN updated_at ELSE lease_expires END) * 1000)::bigint
                 FROM elrio_tasks
                 WHERE run_id = ANY($1)
                   AND (state = 'queued' OR (state = 'claimed' AND lease_expires < now()))",
                &[&ids],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let s: String = r.get(0);
                let attempt = s.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad attempt id {s}"),
                })?;
                Ok((attempt, r.get(1)))
            })
            .collect()
    }

    /// When the orchestrator of `run_id` was last seen. `None` if it never
    /// recorded liveness (older versions).
    pub async fn run_last_seen(&self, run_id: RunId) -> Result<Option<LastSeen>> {
        Ok(self.runs_last_seen(&[run_id]).await?.remove(&run_id))
    }

    /// [`Self::run_last_seen`] of each of these runs that has one.
    pub async fn runs_last_seen(&self, runs: &[RunId]) -> Result<BTreeMap<RunId, LastSeen>> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT run_id, host, extract(epoch FROM now() - last_seen)::float8, held_for_s,
                        (extract(epoch FROM last_seen) * 1000)::bigint
                 FROM elrio_runs WHERE run_id = ANY($1)",
                &[&ids],
            )
            .await
            .map_err(db)?;
        // Straight after the database was away, an old record may only mean
        // that the orchestrator could not write a new one yet.
        let reachable = self.client.reachable_for();
        let settled = reachable > crate::run::RUN_LOST_AFTER;
        rows.iter()
            .map(|r| {
                let age: f64 = r.get(2);
                let ago_s = match settled {
                    true => age,
                    false => age.min(reachable.as_secs_f64()),
                };
                let held: i64 = r.get(3);
                let seen = LastSeen {
                    host: r.get(1),
                    ago_s,
                    last_seen_ms: r.get(4),
                    held_for: std::time::Duration::from_secs(u64::try_from(held).unwrap_or(0)),
                };
                Ok((parse_run_id(r.get(0))?, seen))
            })
            .collect()
    }

    /// Runs that started, have not ended, and whose orchestrator was last
    /// seen more than `after` ago; for one that waits to be taken over, also
    /// longer ago than it waits (ARCHITECTURE.md §14.8). None until the
    /// database has been within reach for `after`: before that, silence may
    /// only mean that they could not say anything.
    pub async fn lost_runs(&self, after: std::time::Duration) -> Result<Vec<Silent>> {
        self.silent(
            "r.last_seen < now() - make_interval(secs => GREATEST($1::float8, r.held_for_s))",
            after,
        )
        .await
    }

    /// Runs whose orchestrator went silent and that wait to be taken over.
    pub async fn interrupted_runs(&self) -> Result<Vec<Silent>> {
        self.silent(
            "r.last_seen < now() - make_interval(secs => $1::float8)
             AND r.last_seen >= now() - make_interval(secs => r.held_for_s)",
            crate::run::RUN_LOST_AFTER,
        )
        .await
    }

    async fn silent(&self, which: &str, after: std::time::Duration) -> Result<Vec<Silent>> {
        let rows = self
            .client
            .query(
                &format!(
                    "SELECT r.run_id, r.host, (extract(epoch FROM r.last_seen) * 1000)::bigint,
                            r.held_for_s, r.queue, r.engine_version
                     FROM elrio_runs r
                     WHERE {which} AND r.ended_at IS NULL
                       AND EXISTS (SELECT 1 FROM elrio_events e WHERE e.run_id = r.run_id
                                   AND e.kind = 'run_started')
                       AND NOT EXISTS (SELECT 1 FROM elrio_events e WHERE e.run_id = r.run_id
                                       AND e.kind IN ('run_finished', 'run_lost'))
                     ORDER BY r.run_id"
                ),
                &[&after.as_secs_f64()],
            )
            .await
            .map_err(db)?;
        // Asked last, since the question may itself have waited for the
        // database to come back.
        if self.client.reachable_for() <= after {
            return Ok(Vec::new());
        }
        rows.iter()
            .map(|r| {
                let held: i64 = r.get(3);
                Ok(Silent {
                    run: parse_run_id(r.get(0))?,
                    host: r.get(1),
                    last_seen_ms: r.get(2),
                    held: held > 0,
                    queue: r.get(4),
                    engine_version: r.get(5),
                })
            })
            .collect()
    }

    /// The commit events (`OutputsCommitted`) that produced `blob`, oldest first.
    pub async fn producers(&self, blob: Digest) -> Result<Vec<LoggedEvent>> {
        let rows = self
            .client
            .query(
                "SELECT e.seq, e.run_id, e.ts_ms, e.payload FROM elrio_blob_producers p
                 JOIN elrio_events e ON e.seq = p.seq WHERE p.blob = $1 ORDER BY e.seq",
                &[&blob.to_hex()],
            )
            .await
            .map_err(db)?;
        rows.iter().map(decode).collect()
    }
}

/// When a run's orchestrator last said that it was there.
#[derive(Debug, Clone, PartialEq)]
pub struct LastSeen {
    pub host: String,
    pub ago_s: f64,
    /// In milliseconds since the Unix epoch.
    pub last_seen_ms: i64,
    /// How long the run waits to be taken over once it is silent
    /// (ARCHITECTURE.md §14.8), counted from when it was last seen; nothing
    /// if nobody may.
    pub held_for: std::time::Duration,
}

impl LastSeen {
    fn silent(&self) -> bool {
        self.ago_s > crate::run::RUN_LOST_AFTER.as_secs_f64()
    }

    /// Its orchestrator is gone, and another may take it over.
    pub fn interrupted(&self) -> bool {
        self.silent() && self.ago_s <= self.held_for.as_secs_f64()
    }

    /// Its orchestrator is gone, and nobody takes it over any more.
    pub fn lost(&self) -> bool {
        self.silent() && !self.interrupted()
    }
}

/// A run that has not ended and whose orchestrator is silent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Silent {
    pub run: RunId,
    pub host: String,
    /// In milliseconds since the Unix epoch.
    pub last_seen_ms: i64,
    /// Whether it waits, or waited, to be taken over.
    pub held: bool,
    pub queue: Option<String>,
    pub engine_version: Option<String>,
}

/// One step's result in a run (`elrio_run_results`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub step: core_types::StepId,
    pub task_hash: Digest,
    pub manifest: Digest,
    /// The run it was reused from, when it was reused from a named run.
    pub from_run: Option<RunId>,
}

pub(crate) fn parse_run_id(s: String) -> Result<RunId> {
    s.parse().map_err(|_| EventLogError::Corrupt {
        seq: -1,
        message: format!("bad run id {s}"),
    })
}

fn parse_digest(s: String) -> Result<Digest> {
    s.parse().map_err(|_| EventLogError::Corrupt {
        seq: -1,
        message: format!("bad digest {s}"),
    })
}

fn decode(r: &Row) -> Result<LoggedEvent> {
    let seq: i64 = r.get(0);
    let run_id: String = r.get(1);
    let corrupt = |message: String| EventLogError::Corrupt { seq, message };
    Ok(LoggedEvent {
        seq,
        run_id: run_id
            .parse()
            .map_err(|_| corrupt(format!("bad run id {run_id}")))?,
        ts_ms: r.get(2),
        event: serde_json::from_value(r.get(3)).map_err(|e| corrupt(e.to_string()))?,
    })
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A run that can be stopped ([`EventLog::stoppable`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stoppable {
    Going,
    /// Its launch waits, or is being started.
    NotStarted,
    /// Someone asked for it to stop already.
    Asked,
}

/// A verdict in words: "accepted", "rejected", "superseded" or "cleared".
pub fn verdict_words(v: &core_types::event::Verdict) -> &'static str {
    use core_types::event::Verdict;
    match v {
        Verdict::Accepted => "accepted",
        Verdict::Rejected { .. } => "rejected",
        Verdict::Superseded { .. } => "superseded",
        Verdict::Cleared => "cleared",
    }
}
