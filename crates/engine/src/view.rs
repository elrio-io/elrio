//! One read model of runs (ARCHITECTURE.md §15): a run's history entries,
//! liveness and live readings folded into views. `elrio status`,
//! `elrio watch`, `elrio logs` and the API all read runs through it.

use std::collections::{BTreeMap, BTreeSet};

use core_types::Digest;
use core_types::event::{
    Event, FailureReason, LoggedEvent, MachineFault, ReclaimNotice, RunFailure, RunStatus,
    SkipReason, SourceFailure,
};
use core_types::identity::ExecutorLock;
use core_types::ids::{AttemptId, RunId};
use core_types::logs::SavedLog;
use core_types::manifest::{Tree, TreeEntry};
use core_types::spec::{OutputKind, ParamValue, Resources};
use core_types::usage::{Reading, Usage};
use futures::{StreamExt, TryStreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::LastSeen;
use crate::live::LiveReading;
use crate::planned::PlannedStep;
use crate::run::EngineError;
use crate::task::{TaskState, apply, event_step};

/// A step's state, as its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Ready,
    /// Asked for, and waiting for a worker machine to take it. It is not in
    /// the history, which says that the step started ([`RunFold::apply_waiting`]).
    Queued,
    Running,
    Succeeded,
    Committed,
    /// Copied in from another run (ARCHITECTURE.md §16.5).
    Reused,
    Failed,
    Skipped,
    Cancelled,
}

impl StepState {
    pub fn of(s: &TaskState) -> Self {
        match s {
            TaskState::Pending => Self::Pending,
            TaskState::Ready { .. } => Self::Ready,
            TaskState::Running { .. } => Self::Running,
            TaskState::Succeeded { .. } => Self::Succeeded,
            TaskState::Committed { .. } => Self::Committed,
            TaskState::Reused { .. } => Self::Reused,
            TaskState::Failed => Self::Failed,
            TaskState::Skipped => Self::Skipped,
            TaskState::Cancelled => Self::Cancelled,
        }
    }

    /// The label `elrio status` prints.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Committed => "committed",
            Self::Reused => "reused",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// Its orchestrator went silent, and it waits for another to take it
    /// over (ARCHITECTURE.md §14.8).
    Interrupted,
    /// Its orchestrator stopped without finishing it.
    Lost,
}

impl RunState {
    /// As the API and the history write it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Lost => "lost",
        }
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

/// One attempt of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttemptView {
    pub id: AttemptId,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub outcome: Option<AttemptOutcome>,
    /// Why it failed.
    pub reason: Option<FailureReason>,
    /// Its final figures, once it has ended.
    pub usage: Option<Usage>,
    pub stdout: Option<SavedLog>,
    pub stderr: Option<SavedLog>,
    pub readings: Option<SavedLog>,
    /// False when its logs were rebuilt after its machine was lost.
    pub logs_complete: Option<bool>,
    /// Each time its machine went away while running it, and it went back
    /// on the queue, oldest first.
    pub handed_back: Vec<HandBackView>,
}

/// A machine that went away while running an attempt (ARCHITECTURE.md
/// §14.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HandBackView {
    /// When the hand-back was recorded, which is when the attempt ended.
    pub ts_ms: i64,
    pub worker: String,
    /// The cloud's notice that it was taking the machine back, if any:
    /// "its machine was reclaimed" rather than "its machine shut down".
    pub notice: Option<ReclaimNotice>,
    /// The attempt's last reading then.
    pub usage: Option<Usage>,
    /// What the machine could not do; absent when it was shutting down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<MachineFault>,
}

/// A running attempt's latest reading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadingView {
    pub attempt: AttemptId,
    /// Order within the attempt, from 1.
    pub seq: i32,
    pub ts_ms: i64,
    pub reading: Reading,
    /// What the step asked for.
    pub requested: Resources,
}

impl From<LiveReading> for ReadingView {
    fn from(r: LiveReading) -> Self {
        Self {
            attempt: r.attempt,
            seq: r.seq,
            ts_ms: r.ts_ms,
            reading: r.reading,
            requested: r.requested,
        }
    }
}

/// One step of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepView {
    /// The step's name, such as `count[alpha]`.
    pub name: String,
    /// The name before `[sample]`, such as `count`.
    pub group: String,
    /// The row's key, for a step run once per row of a table.
    pub key: Option<String>,
    pub state: StepState,
    pub task_hash: Option<Digest>,
    /// Its output manifest, once committed or reused.
    pub manifest: Option<Digest>,
    /// The run it was reused from, when it was reused from a named run.
    pub reused_from: Option<RunId>,
    /// Its outputs, read from the manifest by [`load_outputs`]; empty until
    /// then.
    pub outputs: Vec<OutputView>,
    /// The software that made them, read with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<Program>,
    pub attempts: Vec<AttemptView>,
    /// When its latest attempt, or a failure without one, ended.
    pub ended_ms: Option<i64>,
    /// Since when it has waited for a worker machine, while it does.
    #[serde(default)]
    pub waiting_since_ms: Option<i64>,
    /// The latest reading of its current attempt.
    pub reading: Option<ReadingView>,
    /// Why it last failed, including failures with no attempt.
    pub failure: Option<FailureReason>,
    pub skipped: Option<SkipReason>,
    pub decision: Option<String>,
}

impl StepView {
    fn new(name: &str) -> Self {
        let (group, key) = split_name(name);
        Self {
            name: name.to_owned(),
            group,
            key,
            state: StepState::Pending,
            task_hash: None,
            manifest: None,
            reused_from: None,
            program: None,
            outputs: Vec::new(),
            attempts: Vec::new(),
            ended_ms: None,
            waiting_since_ms: None,
            reading: None,
            failure: None,
            skipped: None,
            decision: None,
        }
    }

    /// The latest attempt.
    pub fn current(&self) -> Option<&AttemptView> {
        self.attempts.last()
    }

    fn attempt_mut(&mut self, id: AttemptId) -> Option<&mut AttemptView> {
        self.attempts.iter_mut().rev().find(|a| a.id == id)
    }
}

/// How long an attempt's command has run, or ran, by its machine's own
/// readings: without its wait for a machine, or the time its files took to
/// arrive. `None` when nothing was measured, as before the first reading.
/// When another machine takes a step over, a reading of 0 ms says that none
/// of the time before counts ([`crate::queue::PgQueue::claim`]).
pub fn ran_ms(
    ended: bool,
    usage: Option<&Usage>,
    reading: Option<&ReadingView>,
    now_ms: i64,
) -> Option<i64> {
    let ms = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    if ended {
        return usage.map(|u| ms(u.wall_ms));
    }
    let r = reading.filter(|r| r.reading.elapsed_ms > 0)?;
    Some(ms(r.reading.elapsed_ms).saturating_add((now_ms - r.ts_ms).max(0)))
}

/// One output of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputView {
    pub name: String,
    /// What the step called the file or folder, such as `volcano.png`.
    #[serde(default)]
    pub file_name: String,
    pub digest: Digest,
    pub size: u64,
    pub kind: OutputKind,
    /// Whether another step of the run read it, or a file in it. What no
    /// step read is an end result of the run, once the run has succeeded.
    #[serde(default)]
    pub read_by_a_step: bool,
    /// Whether it is a result of the run: no step read it, or the pipeline
    /// marks it as one (ARCHITECTURE.md §16.9). True too before the run has
    /// succeeded, for what no step has read yet.
    #[serde(default)]
    pub result: bool,
    /// Whether its files were deleted when the run was cleaned up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

/// A file or folder that went into a run from outside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceView {
    /// The name the pipeline gives it, such as `genome`; for a file that a
    /// samplesheet names, `<samplesheet>/<row>/<column>/<number>`.
    pub name: String,
    /// Where it was read from: a path or an `s3://` address.
    pub location: String,
    /// The run's own copy of it, once it has one.
    pub digest: Option<Digest>,
    pub size: Option<u64>,
}

/// The software that a task ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Program {
    Container {
        /// The image's ID, which names exactly this software.
        image_digest: String,
        /// A name for it, such as `salmon:1.10`, where a version in the
        /// catalogue names this exact image.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image: Option<String>,
        platform: String,
    },
    /// Whatever was installed on the machine.
    Process,
}

impl Program {
    /// The software in `lock`, with the names that `names` gives images.
    pub fn of(lock: &ExecutorLock, names: &BTreeMap<String, String>) -> Self {
        match lock {
            ExecutorLock::Container {
                image_digest,
                platform,
            } => Self::Container {
                image: names.get(image_digest).cloned(),
                image_digest: image_digest.clone(),
                platform: platform.clone(),
            },
            ExecutorLock::Process {} => Self::Process,
        }
    }
}

/// A folder output's entries, as the API lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FolderListing {
    pub digest: Digest,
    pub entries: Vec<TreeEntry>,
}

/// What the store's manifests say about a file: whether it is a folder,
/// and its size when recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileKind {
    pub kind: OutputKind,
    pub size: Option<u64>,
}

/// `count[alpha]` -> (`count`, `alpha`); `report` -> (`report`, none).
pub fn split_name(name: &str) -> (String, Option<String>) {
    match name.split_once('[') {
        Some((group, rest)) if rest.ends_with(']') => {
            (group.to_owned(), Some(rest[..rest.len() - 1].to_owned()))
        }
        _ => (name.to_owned(), None),
    }
}

/// An input copy being retried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputRetry {
    /// The try that failed.
    pub attempt: u32,
    pub cause: SourceFailure,
    pub retry_in_ms: u64,
}

/// How far copying a run's inputs has got.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InputProgress {
    pub total: usize,
    pub copied: usize,
    /// Bytes of the copied inputs, and of those copied in this run.
    pub copied_bytes: u64,
    pub fetched_bytes: u64,
    pub retrying: BTreeMap<String, InputRetry>,
    pub failed: BTreeMap<String, SourceFailure>,
    /// Copies queued for a worker that no worker has taken yet, as while a
    /// worker machine starts on AWS.
    #[serde(default)]
    pub waiting_for_worker: usize,
}

/// A loss the history records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LostRecord {
    pub host: String,
    pub last_seen_ms: i64,
}

/// A run that waits to be taken over (ARCHITECTURE.md §14.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InterruptedView {
    /// Where its orchestrator ran.
    pub host: String,
    pub last_seen_ms: i64,
    /// When it is lost, unless it is taken over by then.
    pub until_ms: i64,
}

/// One time that another orchestrator took the run over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TakeoverView {
    pub ts_ms: i64,
    pub host: String,
    pub from_host: String,
    /// When the one before was last seen.
    pub last_seen_ms: i64,
}

/// How many steps are in each state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepCounts {
    pub total: usize,
    pub pending: usize,
    /// Waiting for a worker machine.
    #[serde(default)]
    pub queued: usize,
    pub running: usize,
    /// Succeeded or committed.
    pub done: usize,
    pub reused: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: usize,
    /// Whether there may be more than `total`: how many tasks a step has is
    /// not always known before it starts.
    #[serde(default)]
    pub at_least: bool,
}

impl StepCounts {
    /// Counts the tasks that the history does not name yet, as pending.
    /// `started` is how many it names of each step.
    pub(crate) fn add_planned(
        &mut self,
        state: RunState,
        started: &BTreeMap<String, usize>,
        planned: &[PlannedStep],
    ) {
        // The history of a run that succeeded names them all.
        if state == RunState::Succeeded {
            return;
        }
        for p in planned {
            let named = started.get(&p.name).copied().unwrap_or(0);
            let more = p.tasks.unwrap_or(0).saturating_sub(named);
            self.total += more;
            self.pending += more;
            self.at_least |= p.tasks.is_none();
        }
    }
}

/// A run in the list of runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
    pub run_id: RunId,
    /// The project it is in now: its analysis's, if it has one
    /// (ARCHITECTURE.md §18).
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis it is in now, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    pub number: Option<core_types::project::RunNumber>,
    /// What it is for, if someone said.
    pub title: Option<String>,
    /// Its verdict within its analysis, if a person signed it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictView>,
    pub plan_hash: Option<Digest>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub state: RunState,
    pub steps: StepCounts,
    /// The run it reused steps from, if it has a reuse plan.
    pub reuse_from: Option<RunId>,
    /// The supported pipeline it was launched as, if any.
    pub pipeline: Option<String>,
    /// Who started it, where the history says.
    pub started_by: Option<core_types::reuse::Actor>,
    /// Who agreed to it, when an agent asked (ARCHITECTURE.md §15.1).
    pub approved_by: Option<core_types::reuse::Actor>,
    /// Exactly which pipeline it ran, where the history says.
    pub pipeline_version: Option<core_types::catalogue::PipelineRef>,
}

/// A run's verdict within its analysis, with who gave it and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerdictView {
    pub verdict: core_types::event::Verdict,
    pub by: Option<core_types::reuse::Actor>,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: i64,
}

/// Someone's asking for a run to stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StopView {
    pub by: core_types::reuse::Actor,
    /// Who agreed, when an agent asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<core_types::reuse::Actor>,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: i64,
}

impl StopView {
    /// "stopped by agent claude-code, approved by account 2", for a run
    /// whose end is `status`. One that has not ended, or that ended another
    /// way first, was only asked to.
    pub fn words(&self, status: Option<RunStatus>) -> String {
        let stopped = match status {
            Some(RunStatus::Cancelled) => "stopped",
            _ => "asked to stop",
        };
        let approved = match &self.approved_by {
            Some(a) => format!(", approved by {a}"),
            None => String::new(),
        };
        format!("{stopped} by {}{approved}", self.by)
    }
}

/// A cleanup of a run (ARCHITECTURE.md §16.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupView {
    /// Who asked; absent when the project's setting did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<core_types::reuse::Actor>,
    /// Who agreed, when an agent asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<core_types::reuse::Actor>,
    /// The project's setting, when that did it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_days: Option<u32>,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: i64,
    /// Whether every file is gone. Until then the cleanup goes on, or was
    /// interrupted and will be finished.
    pub done: bool,
    /// How many files it deletes, and how big they are together.
    pub files: u64,
    pub bytes: u64,
}

impl CleanupView {
    /// "cleaned up by agent claude-code, approved by account 2", or "cleaned
    /// up 30 days after it succeeded, as its project is set".
    pub fn words(&self) -> String {
        let done = if self.done {
            "cleaned up"
        } else {
            "being cleaned up"
        };
        match (&self.by, &self.approved_by, self.after_days) {
            (Some(by), Some(a), _) => format!("{done} by {by}, approved by {a}"),
            (Some(by), None, _) => format!("{done} by {by}"),
            (None, _, Some(1)) => format!("{done} 1 day after it succeeded, as its project is set"),
            (None, _, Some(n)) => {
                format!("{done} {n} days after it succeeded, as its project is set")
            }
            (None, _, None) => done.to_owned(),
        }
    }
}

/// A whole run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunView {
    pub run_id: RunId,
    /// The project it is in now: its analysis's, if it has one
    /// (ARCHITECTURE.md §18).
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis it is in now, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<core_types::project::AnalysisNumber>,
    pub number: Option<core_types::project::RunNumber>,
    /// What it is for, if someone said.
    pub title: Option<String>,
    /// Its verdict within its analysis, if a person signed it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictView>,
    pub plan_hash: Option<Digest>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    /// Where it stands, once settled with its liveness.
    pub state: RunState,
    /// How it finished, if it did.
    pub status: Option<RunStatus>,
    /// What ended a failed run.
    pub reason: Option<RunFailure>,
    /// Who asked for it to stop, if anyone did (ARCHITECTURE.md §15.2). It
    /// is stopping until it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopView>,
    /// Its cleanup, if its intermediate files were deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupView>,
    /// The outputs whose files that deleted, by task.
    #[serde(skip)]
    pub(crate) deleted: BTreeMap<String, BTreeSet<String>>,
    /// The outputs that its pipeline marks as results, by step.
    #[serde(skip)]
    pub(crate) marked: BTreeMap<String, BTreeSet<String>>,
    pub lost: Option<LostRecord>,
    /// Only while it waits to be taken over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<InterruptedView>,
    /// Each time it was taken over, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taken_over: Vec<TakeoverView>,
    /// Where its orchestrator runs, and how long ago it was seen, while
    /// unfinished.
    pub host: Option<String>,
    pub last_seen_s: Option<f64>,
    /// Why no worker machine can start for its waiting work, as when an AWS
    /// account is not allowed one. `elrio serve` on the machine that asks
    /// for them fills it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_workers: Option<String>,
    pub inputs: InputProgress,
    pub steps: BTreeMap<String, StepView>,
    /// The steps in the order that the history first names them, which is
    /// one they can run in. A step run once per row is here once.
    #[serde(default)]
    pub order: Vec<String>,
    /// Every step that the run has or will have, in an order they can run in.
    /// Empty when that is not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planned: Vec<PlannedStep>,
    /// How many tasks each step has that waited for a table made while the
    /// run went on, once that is known.
    #[serde(skip)]
    pub(crate) made: BTreeMap<String, usize>,
    /// The steps that waited for a table that was never made.
    #[serde(skip)]
    pub(crate) unplanned: BTreeSet<String>,
    /// The numbers of the other runs that this view names: the ones its
    /// steps were reused from, and the one that supersedes it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub numbers: BTreeMap<RunId, core_types::project::RunNumber>,
    /// The run it may reuse steps from, if it has a reuse plan.
    pub reuse_from: Option<RunId>,
    /// The supported pipeline it was launched as, if any.
    pub pipeline: Option<String>,
    /// Who started it, where the history says.
    pub started_by: Option<core_types::reuse::Actor>,
    /// Who agreed to it, when an agent asked (ARCHITECTURE.md §15.1).
    pub approved_by: Option<core_types::reuse::Actor>,
    /// Exactly which pipeline it ran, where the history says.
    pub pipeline_version: Option<core_types::catalogue::PipelineRef>,
    /// Where each samplesheet was read from, by samplesheet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub samplesheets: BTreeMap<String, String>,
    /// Every file it read from outside, by name.
    #[serde(default)]
    pub sources: Vec<SourceView>,
    /// Each step's settings, read from the manifests by [`load_outputs`]; a
    /// step with no result yet is not here. One that is not the same in
    /// every task of the step is null.
    #[serde(default)]
    pub settings: BTreeMap<String, BTreeMap<String, Option<ParamValue>>>,
    /// The pipeline's settings, as chosen when the run started, with the
    /// defaults (ARCHITECTURE.md §4.6). Empty for a pipeline without any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chosen: BTreeMap<core_types::Name, core_types::event::SettingUsed>,
    /// The steps that were left out before it started, each with why, such
    /// as "trim is no".
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left_out: BTreeMap<core_types::Name, String>,
}

impl RunView {
    /// How many steps are in each state.
    pub fn counts(&self) -> StepCounts {
        let mut steps = StepCounts {
            total: self.steps.len(),
            ..StepCounts::default()
        };
        for s in self.steps.values() {
            match s.state {
                StepState::Pending | StepState::Ready => steps.pending += 1,
                StepState::Queued => steps.queued += 1,
                StepState::Running => steps.running += 1,
                StepState::Succeeded | StepState::Committed => steps.done += 1,
                StepState::Reused => steps.reused += 1,
                StepState::Failed => steps.failed += 1,
                StepState::Skipped => steps.skipped += 1,
                StepState::Cancelled => steps.cancelled += 1,
            }
        }
        steps
    }

    /// The other runs it names: those its steps may be or were reused from,
    /// and the one that supersedes it.
    pub fn other_runs(&self) -> Vec<RunId> {
        let superseded_by = match self.verdict.as_ref().map(|v| &v.verdict) {
            Some(core_types::event::Verdict::Superseded { by_run }) => Some(*by_run),
            _ => None,
        };
        let runs: std::collections::BTreeSet<RunId> = self
            .steps
            .values()
            .filter_map(|s| s.reused_from)
            .chain(self.reuse_from)
            .chain(superseded_by)
            .collect();
        runs.into_iter().collect()
    }

    /// How many tasks of each step the history names.
    pub(crate) fn started(&self) -> BTreeMap<String, usize> {
        let mut out = BTreeMap::new();
        for s in self.steps.values() {
            *out.entry(s.group.clone()).or_default() += 1;
        }
        out
    }

    pub fn summary(&self) -> RunSummary {
        let mut steps = self.counts();
        steps.add_planned(self.state, &self.started(), &self.planned);
        RunSummary {
            run_id: self.run_id,
            project: self.project.clone(),
            analysis: self.analysis,
            number: self.number.clone(),
            title: self.title.clone(),
            verdict: self.verdict.clone(),
            plan_hash: self.plan_hash,
            started_ms: self.started_ms,
            ended_ms: self.ended_ms,
            state: self.state,
            steps,
            reuse_from: self.reuse_from,
            pipeline: self.pipeline.clone(),
            started_by: self.started_by.clone(),
            approved_by: self.approved_by.clone(),
            pipeline_version: self.pipeline_version.clone(),
        }
    }
}

/// An error answer from the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApiError {
    pub error: String,
}

/// One line of a step's log, as the API sends it: the same lines as
/// `elrio logs --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogLine {
    Output {
        stream: core_types::logs::Stream,
        /// When it left the machine, for output read while the step ran.
        ts_ms: Option<i64>,
        text: String,
    },
    End {
        complete: bool,
        left_out_bytes: u64,
    },
    /// The step has no log to show in this run, and why.
    None {
        why: String,
    },
}

/// A reading with when it was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimedReadingView {
    pub ts_ms: i64,
    pub reading: Reading,
}

/// An attempt's readings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Readings {
    pub step: String,
    pub attempt: AttemptId,
    /// What the step asked for, when known.
    pub requested: Option<Resources>,
    pub readings: Vec<TimedReadingView>,
}

/// A reading of a running step, as a run's stream sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamReading {
    pub step: String,
    pub reading: ReadingView,
}

/// The steps of a run that wait for a worker machine, as its stream sends
/// them each time that changes: the history has no entry for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamWaiting {
    pub steps: Vec<String>,
}

/// Every shape the API answers with. Only its schema is used, to publish
/// `schema/api.schema.json`; it is never built.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ApiTypes {
    pub runs: Vec<RunSummary>,
    pub run_counts: RunCounts,
    pub run_choices: crate::run_filter::RunChoices,
    pub run_places: crate::run_filter::RunPlaces,
    pub run: RunView,
    pub projects: Vec<crate::projects::ProjectView>,
    /// An `entry` message of a run's stream.
    pub entry: LoggedEvent,
    /// A `reading` message of a run's stream.
    pub reading: StreamReading,
    /// A `waiting` message of a run's stream.
    pub waiting: StreamWaiting,
    /// One line of a step's log.
    pub log_line: LogLine,
    pub readings: Readings,
    pub folder: FolderListing,
    pub provenance: crate::provenance::Provenance,
    pub error: ApiError,
    pub pipelines: Vec<crate::pipelines::PipelineListing>,
    pub pipeline: crate::pipelines::PipelineVersionView,
    pub browsed_folder: cas::Folder,
    pub launch_request: crate::launch::LaunchRequest,
    pub launch_preview: crate::launch::LaunchPreview,
    pub launch_problems: crate::checks::LaunchProblems,
    pub built_table: crate::sheets::BuiltTable,
    pub launch_start: crate::launch::LaunchStart,
    pub launch_started: crate::launch::LaunchStarted,
    pub launch_waiting: crate::launch::LaunchWaiting,
    pub permissions: crate::launch::Permissions,
    pub request: crate::requests::RequestView,
    pub builds: Vec<crate::builds::BuildView>,
    pub launch_view: crate::launch::LaunchView,
    pub images_building: crate::launch::ImagesBuilding,
    pub run_history: crate::deeds::RunHistory,
    pub run_graph: crate::pipelines::PipelineGraph,
    pub run_comparison: crate::compare::RunComparison,
    pub version_images: crate::launch::VersionImages,
    pub build: crate::builds::BuildDetail,
    pub request_answer: crate::launch::RequestAnswer,
    pub request_answered: crate::launch::RequestAnswered,
    pub add_pipeline: crate::launch::AddPipeline,
    pub new_project: crate::launch::NewProject,
    pub run_title: crate::launch::RunTitle,
    pub run_filing: crate::launch::RunFiling,
    pub run_analysis: crate::launch::RunAnalysis,
    pub new_analysis: crate::launch::NewAnalysis,
    pub analysis_name: crate::launch::AnalysisName,
    pub analysis_filing: crate::launch::AnalysisFiling,
    pub analysis: crate::launch::AnalysisView,
    pub analyses: Vec<crate::analyses::AnalysisSummary>,
    pub run_changed: crate::launch::RunChanged,
    pub pipeline_added: crate::launch::PipelineAdded,
    pub accounts: Vec<crate::accounts::Account>,
    pub signed_out: crate::launch::SignedOut,
    pub new_account: crate::launch::NewAccount,
    pub new_upgrade: crate::launch::NewUpgrade,
    pub upgrade: crate::install::Upgrade,
    pub new_install_change: crate::launch::NewInstallChange,
    pub install_change: crate::install::InstallChange,
    pub account_role: crate::launch::AccountRole,
    pub new_key: crate::launch::NewKey,
    pub made_key: crate::launch::MadeKey,
    pub key_hand_off: crate::launch::KeyHandOff,
    pub handed_off: crate::launch::HandedOff,
    pub collect_key: crate::launch::CollectKey,
    pub agent_keys: Vec<crate::accounts::AgentKey>,
    pub directory: crate::launch::Directory,
    pub sign_off: crate::launch::SignOff,
    pub stop_run: crate::launch::StopRun,
    pub run_stopping: crate::launch::RunStopping,
    pub cleanup_preview: crate::cleanup::CleanupPreview,
    pub clean_up_run: crate::launch::CleanUpRun,
    pub run_cleaning: crate::launch::RunCleaning,
    pub project_cleanup: crate::launch::ProjectCleanup,
    pub project_member: crate::launch::ProjectMember,
    pub project_folders: Vec<crate::projects::ProjectFolder>,
    pub folder_of_project: crate::launch::FolderOfProject,
    pub buckets: crate::launch::Buckets,
    pub bucket_connection: crate::projects::BucketConnection,
    pub open_directory: crate::launch::OpenDirectory,
}

/// `(file name, pretty JSON)` of the API's schema, for `schema/`.
pub fn api_schema() -> (&'static str, String) {
    let mut out =
        serde_json::to_string_pretty(&schemars::schema_for!(ApiTypes)).unwrap_or_default();
    out.push('\n');
    ("api.schema.json", out)
}

/// Builds a [`RunView`] from history entries and readings, in order.
#[derive(Debug, Clone)]
pub struct RunFold {
    view: RunView,
    states: BTreeMap<String, TaskState>,
    step_of: BTreeMap<AttemptId, String>,
    last_seq: i64,
}

impl RunFold {
    pub fn new(run_id: RunId) -> Self {
        Self {
            view: RunView {
                run_id,
                project: None,
                analysis: None,
                number: None,
                title: None,
                verdict: None,
                plan_hash: None,
                started_ms: None,
                ended_ms: None,
                state: RunState::Running,
                status: None,
                reason: None,
                stop: None,
                cleanup: None,
                deleted: BTreeMap::new(),
                marked: BTreeMap::new(),
                lost: None,
                interrupted: None,
                taken_over: Vec::new(),
                no_workers: None,
                host: None,
                last_seen_s: None,
                inputs: InputProgress::default(),
                steps: BTreeMap::new(),
                order: Vec::new(),
                planned: Vec::new(),
                made: BTreeMap::new(),
                unplanned: BTreeSet::new(),
                numbers: BTreeMap::new(),
                reuse_from: None,
                pipeline: None,
                started_by: None,
                approved_by: None,
                pipeline_version: None,
                samplesheets: BTreeMap::new(),
                sources: Vec::new(),
                settings: BTreeMap::new(),
                chosen: BTreeMap::new(),
                left_out: BTreeMap::new(),
            },
            states: BTreeMap::new(),
            step_of: BTreeMap::new(),
            last_seq: 0,
        }
    }

    pub fn view(&self) -> &RunView {
        &self.view
    }

    /// The last history entry applied.
    pub fn last_seq(&self) -> i64 {
        self.last_seq
    }

    /// The step an attempt belongs to.
    pub fn step_of(&self, attempt: AttemptId) -> Option<&str> {
        self.step_of.get(&attempt).map(String::as_str)
    }

    /// The engine's own state of a step.
    pub fn task_state(&self, step: &str) -> Option<&TaskState> {
        self.states.get(step)
    }

    /// Applies one history entry. Fails if the history is inconsistent.
    pub fn apply(&mut self, e: &LoggedEvent) -> Result<(), EngineError> {
        self.last_seq = self.last_seq.max(e.seq);
        let v = &mut self.view;
        match &e.event {
            Event::RunStarted {
                plan_hash,
                bindings,
                reuse,
                pipeline,
                started_by,
                approved_by,
                pipeline_version,
                samplesheets,
                results,
                settings,
                left_out,
                ..
            } => {
                v.marked = names(results);
                v.chosen = settings.clone();
                v.left_out = left_out.clone();
                v.samplesheets = samplesheets
                    .iter()
                    .map(|(k, l)| (k.to_string(), l.clone()))
                    .collect();
                v.approved_by = approved_by.clone();
                v.pipeline_version = pipeline_version.clone();
                v.reuse_from = reuse.as_ref().map(|r| r.from_run);
                v.pipeline = pipeline.as_ref().map(|p| p.to_string());
                v.started_by = started_by.clone();
                v.plan_hash = Some(*plan_hash);
                v.started_ms = Some(e.ts_ms);
                v.inputs.total = bindings.len();
                v.sources = bindings
                    .iter()
                    .map(|(name, location)| SourceView {
                        name: name.to_string(),
                        location: location.clone(),
                        digest: None,
                        size: None,
                    })
                    .collect();
            }
            Event::SourceMirrored {
                source,
                digest,
                size,
                fetched,
                ..
            } => {
                if let Some(s) = v.sources.iter_mut().find(|s| s.name == source.as_str()) {
                    s.digest = Some(*digest);
                    s.size = Some(*size);
                }
                v.inputs.copied += 1;
                v.inputs.copied_bytes += size;
                if *fetched {
                    v.inputs.fetched_bytes += size;
                }
                v.inputs.retrying.remove(source.as_str());
            }
            Event::SourceRetried {
                source,
                attempt,
                cause,
                retry_in_ms,
            } => {
                v.inputs.retrying.insert(
                    source.to_string(),
                    InputRetry {
                        attempt: *attempt,
                        cause: cause.clone(),
                        retry_in_ms: *retry_in_ms,
                    },
                );
            }
            Event::SourceFailed { source, cause, .. } => {
                v.inputs.retrying.remove(source.as_str());
                v.inputs.failed.insert(source.to_string(), cause.clone());
            }
            Event::RunFinished { status, reason } => {
                v.status = Some(*status);
                v.reason = reason.clone();
                v.ended_ms = Some(e.ts_ms);
                v.state = match status {
                    RunStatus::Succeeded => RunState::Succeeded,
                    RunStatus::Failed => RunState::Failed,
                    RunStatus::Cancelled => RunState::Cancelled,
                };
            }
            Event::RunNumbered {
                pipeline,
                kind,
                number,
            } => {
                v.number = Some(core_types::project::RunNumber {
                    pipeline: pipeline.clone(),
                    kind: *kind,
                    number: *number,
                });
            }
            Event::RunFiled {
                project, analysis, ..
            } => {
                v.project = project.clone();
                v.analysis = *analysis;
            }
            Event::RunTitled { title, .. } => v.title = title.clone(),
            Event::RunSignedOff { verdict, by, .. } => {
                v.verdict =
                    (*verdict != core_types::event::Verdict::Cleared).then(|| VerdictView {
                        verdict: verdict.clone(),
                        by: by.clone(),
                        ts_ms: e.ts_ms,
                    });
            }
            // The first counts: the run is stopping from then on.
            Event::RunStopAsked { by, approved_by } if v.stop.is_none() => {
                v.stop = Some(StopView {
                    by: by.clone(),
                    approved_by: approved_by.clone(),
                    ts_ms: e.ts_ms,
                });
            }
            // Someone else's, at the same moment, deletes the same files.
            Event::RunCleanupStarted {
                by,
                approved_by,
                after_days,
                outputs,
                files,
                bytes,
            } if v.cleanup.is_none() => {
                v.deleted = names(outputs);
                v.cleanup = Some(CleanupView {
                    by: by.clone(),
                    approved_by: approved_by.clone(),
                    after_days: *after_days,
                    ts_ms: e.ts_ms,
                    done: false,
                    files: *files,
                    bytes: *bytes,
                });
            }
            Event::RunCleanedUp {} => {
                if let Some(c) = &mut v.cleanup {
                    c.done = true;
                }
            }
            Event::StepsPlanned { tasks, .. } => {
                for (step, tasks) in tasks {
                    v.made.insert(step.to_string(), tasks.len());
                    // Known from here on, also to a list that has already
                    // worked out what the run will do.
                    if let Some(p) = v.planned.iter_mut().find(|p| p.name == step.as_str()) {
                        p.settle(tasks.len());
                    }
                }
            }
            // It stands for all of the step's tasks, so it is the only one.
            Event::TaskSkipped {
                step,
                unplanned: true,
                ..
            } => {
                v.unplanned.insert(step.to_string());
                if let Some(p) = v.planned.iter_mut().find(|p| p.name == step.as_str()) {
                    p.settle(1);
                }
            }
            Event::RunTakenOver {
                host,
                from_host,
                last_seen_ms,
                ..
            } => v.taken_over.push(TakeoverView {
                ts_ms: e.ts_ms,
                host: host.clone(),
                from_host: from_host.clone(),
                last_seen_ms: *last_seen_ms,
            }),
            Event::RunLost { host, last_seen_ms } => {
                v.lost = Some(LostRecord {
                    host: host.clone(),
                    last_seen_ms: *last_seen_ms,
                });
            }
            _ => {}
        }
        // Usage, logs and hand-backs belong to an attempt, and change no state.
        match &e.event {
            Event::TaskHandedBack {
                step,
                attempt,
                worker,
                notice,
                usage,
                fault,
                ..
            } => {
                if let Some(a) = v
                    .steps
                    .get_mut(step.as_str())
                    .and_then(|s| s.attempt_mut(*attempt))
                {
                    a.handed_back.push(HandBackView {
                        ts_ms: e.ts_ms,
                        worker: worker.clone(),
                        notice: notice.clone(),
                        usage: usage.clone(),
                        fault: fault.clone(),
                    });
                }
                return Ok(());
            }
            Event::AttemptMeasured {
                step,
                attempt,
                usage,
                ..
            } => {
                if let Some(a) = v
                    .steps
                    .get_mut(step.as_str())
                    .and_then(|s| s.attempt_mut(*attempt))
                {
                    a.usage = Some(usage.clone());
                }
                return Ok(());
            }
            Event::AttemptLogged {
                step,
                attempt,
                stdout,
                stderr,
                readings,
                complete,
                ..
            } => {
                if let Some(a) = v
                    .steps
                    .get_mut(step.as_str())
                    .and_then(|s| s.attempt_mut(*attempt))
                {
                    a.stdout = stdout.clone();
                    a.stderr = stderr.clone();
                    a.readings = readings.clone();
                    a.logs_complete = Some(*complete);
                }
                return Ok(());
            }
            _ => {}
        }
        let Some(step) = event_step(&e.event) else {
            return Ok(());
        };
        let name = step.to_string();
        let cur = self
            .states
            .get(&name)
            .cloned()
            .unwrap_or(TaskState::Pending);
        let next = apply(&cur, &e.event)
            .map_err(|source| EngineError::InconsistentLog { seq: e.seq, source })?;
        let s = self
            .view
            .steps
            .entry(name.clone())
            .or_insert_with(|| StepView::new(&name));
        if !self.view.order.contains(&s.group) {
            self.view.order.push(s.group.clone());
        }
        s.state = StepState::of(&next);
        if let Some(h) = next.task_hash() {
            s.task_hash = Some(h);
        }
        if let Some(m) = next.manifest() {
            s.manifest = Some(m);
        }
        if let TaskState::Reused { from_run, .. } = &next {
            s.reused_from = *from_run;
        }
        self.states.insert(name.clone(), next);
        match &e.event {
            Event::TaskStarted { attempt, .. } => {
                self.step_of.insert(*attempt, name);
                s.reading = None;
                s.ended_ms = None;
                s.attempts.push(AttemptView {
                    id: *attempt,
                    started_ms: e.ts_ms,
                    ended_ms: None,
                    outcome: None,
                    reason: None,
                    usage: None,
                    stdout: None,
                    stderr: None,
                    readings: None,
                    logs_complete: None,
                    handed_back: Vec::new(),
                });
            }
            Event::TaskSucceeded { attempt, .. } => {
                end(s, *attempt, e.ts_ms, AttemptOutcome::Succeeded)
            }
            Event::TaskCancelled { attempt, .. } => {
                end(s, *attempt, e.ts_ms, AttemptOutcome::Cancelled)
            }
            Event::TaskFailed {
                attempt, reason, ..
            } => {
                s.failure = Some(reason.clone());
                s.ended_ms = Some(e.ts_ms);
                if let Some(a) = attempt {
                    end(s, *a, e.ts_ms, AttemptOutcome::Failed);
                    if let Some(a) = s.attempt_mut(*a) {
                        a.reason = Some(reason.clone());
                    }
                }
            }
            Event::TaskSkipped { reason, .. } => s.skipped = Some(reason.clone()),
            Event::DecisionRecorded { value, .. } => s.decision = Some(value.clone()),
            _ => {}
        }
        Ok(())
    }

    /// The attempts under way, by the history: the current one of each step
    /// that has started and not ended.
    pub fn under_way(&self) -> Vec<AttemptId> {
        self.view
            .steps
            .values()
            .filter(|s| matches!(s.state, StepState::Queued | StepState::Running))
            .filter_map(|s| s.current().map(|a| a.id))
            .collect()
    }

    /// Tells the steps that wait for a worker machine from those that run,
    /// which the history does not: `waiting` holds every attempt that waits
    /// and since when (`EventLog::waiting_attempts`). A lost run's steps wait
    /// for nothing: what is left of them in the queue is soon tidied away.
    pub fn apply_waiting(&mut self, waiting: &BTreeMap<AttemptId, i64>) {
        let lost = self.view.lost.is_some();
        for s in self.view.steps.values_mut() {
            if matches!(s.state, StepState::Queued | StepState::Running) {
                let since = s.attempts.last().and_then(|a| waiting.get(&a.id));
                s.waiting_since_ms = since.copied().filter(|_| !lost);
                s.state = match s.waiting_since_ms {
                    Some(_) => StepState::Queued,
                    None => StepState::Running,
                };
            }
        }
    }

    /// Says which steps the run has or will have.
    pub(crate) fn plan(&mut self, planned: Vec<PlannedStep>) {
        self.view.planned = planned;
    }

    /// Forgets the steps of a run that has ended, for a list that needs only
    /// their counts.
    pub(crate) fn forget_steps(&mut self) {
        self.view.steps.clear();
        self.view.order.clear();
        self.states.clear();
        self.step_of.clear();
    }

    /// Applies a reading of a running attempt. Readings of an attempt
    /// other than the step's current one, or older ones, are ignored.
    pub fn apply_reading(&mut self, r: impl Into<ReadingView>) {
        let r = r.into();
        let Some(step) = self.step_of.get(&r.attempt) else {
            return;
        };
        let Some(s) = self.view.steps.get_mut(step) else {
            return;
        };
        if s.current().map(|a| a.id) == Some(r.attempt)
            && s.reading.as_ref().is_none_or(|old| old.seq < r.seq)
        {
            s.reading = Some(r);
        }
    }

    /// Settles an unfinished run's state from its liveness: where its
    /// orchestrator runs and how many seconds ago it was last seen. A run
    /// that is unfinished and has no liveness record is lost.
    pub fn settle(&mut self, last_seen: Option<LastSeen>) {
        let v = &mut self.view;
        if v.status.is_some() {
            return;
        }
        v.interrupted = None;
        v.state = match &last_seen {
            Some(seen) if v.lost.is_none() && seen.interrupted() => {
                let held = i64::try_from(seen.held_for.as_millis()).unwrap_or(i64::MAX);
                v.interrupted = Some(InterruptedView {
                    host: seen.host.clone(),
                    last_seen_ms: seen.last_seen_ms,
                    until_ms: seen.last_seen_ms.saturating_add(held),
                });
                RunState::Interrupted
            }
            Some(seen) if v.lost.is_none() && !seen.lost() => RunState::Running,
            _ => RunState::Lost,
        };
        if let Some(seen) = last_seen {
            v.host = Some(seen.host);
            v.last_seen_s = Some(seen.ago_s);
        } else if let Some(l) = &v.lost {
            v.host = Some(l.host.clone());
        }
    }

    pub fn into_view(self) -> RunView {
        self.view
    }
}

/// Outputs by step, as a view names them.
fn names<S: ToString>(
    outputs: &BTreeMap<S, BTreeSet<core_types::Name>>,
) -> BTreeMap<String, BTreeSet<String>> {
    let named = |(step, outputs): (&S, &BTreeSet<core_types::Name>)| {
        let outputs = outputs.iter().map(ToString::to_string).collect();
        (step.to_string(), outputs)
    };
    outputs.iter().map(named).collect()
}

/// How many manifests are read at once.
pub(crate) const MANIFESTS_AT_ONCE: usize = 32;

/// An output of a step in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Made<'a> {
    step: &'a str,
    group: &'a str,
    output: &'a str,
}

/// Which outputs of a run another step of it read. The history has only the
/// fingerprints of what a step read, and two files may have the same one: an
/// empty list of warnings, say. Where that leaves a doubt, an output counts
/// as not read, because a result that is missing from a run's end results is
/// worse than one too many.
#[derive(Default)]
struct Uses<'a> {
    readers: BTreeMap<Digest, BTreeSet<&'a str>>,
    makers: BTreeMap<Digest, BTreeSet<Made<'a>>>,
    /// What came from outside the run.
    outside: BTreeSet<Digest>,
}

impl<'a> Uses<'a> {
    /// Whether a step read something that the run made, which may have been
    /// in a folder.
    fn any(&self) -> bool {
        self.readers.keys().any(|d| !self.outside.contains(d))
    }

    /// Counts a folder as a maker of every file in it that a step read, also
    /// where a whole output has the same bytes: nothing says which was read.
    fn add_folders<'f>(&mut self, folders: impl Iterator<Item = (Made<'a>, &'f [TreeEntry])>) {
        for (made, files) in folders {
            for f in files
                .iter()
                .filter(|f| self.readers.contains_key(&f.digest))
            {
                self.makers.entry(f.digest).or_default().insert(made);
            }
        }
    }

    fn read(&self) -> BTreeSet<Made<'a>> {
        let mut read = BTreeSet::new();
        let mut doubtful = BTreeSet::new();
        for (digest, readers) in &self.readers {
            let Some(makers) = self.makers.get(digest) else {
                continue;
            };
            for reader in readers {
                // Not what the reader made itself: a step that gives back the
                // file it read does not make its own result one that a step
                // reads.
                let could_be = || makers.iter().filter(|m| m.step != *reader).copied();
                let kinds: BTreeSet<_> = could_be().map(|m| (m.group, m.output)).collect();
                if kinds.len() == 1 && !self.outside.contains(digest) {
                    read.extend(could_be());
                } else {
                    doubtful.extend(could_be());
                }
            }
        }
        // The same output of another sample settles it.
        let settled: BTreeSet<_> = read.iter().map(|m| (m.group, m.output)).collect();
        read.extend(
            doubtful
                .into_iter()
                .filter(|m| settled.contains(&(m.group, m.output))),
        );
        read
    }
}

/// Reads each committed or reused step's outputs, and what it ran with, from
/// its manifest.
pub async fn load_outputs(
    engine: &crate::run::Engine,
    view: &mut RunView,
) -> Result<(), EngineError> {
    let run = view.run_id;
    let made: Vec<Digest> = view.steps.values().filter_map(|s| s.manifest).collect();
    // Several at a time: on a server that has not read them before, each
    // comes from S3, and a large run has a thousand.
    let manifests: BTreeMap<Digest, _> = futures::stream::iter(made)
        .map(async |m| Ok::<_, EngineError>((m, engine.manifest_in(run, &m).await?)))
        .buffer_unordered(MANIFESTS_AT_ONCE)
        .try_collect()
        .await?;
    let locks = manifests.values().map(|m| &m.identity.env_lock.executor);
    let names = engine.image_names(locks).await?;
    let mut uses = Uses::default();
    let mut folders = Vec::new();
    for v in &view.sources {
        uses.outside.extend(v.digest);
    }
    for (name, s) in &view.steps {
        let Some(m) = s.manifest.and_then(|m| manifests.get(&m)) else {
            continue;
        };
        for item in m.identity.inputs.values().flat_map(|i| &i.items) {
            uses.readers.entry(item.digest).or_default().insert(name);
        }
        for (output, o) in &m.outputs {
            let made = Made {
                step: name,
                group: &s.group,
                output: output.as_str(),
            };
            uses.makers.entry(o.digest).or_default().insert(made);
            if o.kind == OutputKind::Dir {
                folders.push((o.digest, made));
            }
        }
        let settings = view.settings.entry(s.group.clone());
        let first = matches!(settings, std::collections::btree_map::Entry::Vacant(_));
        let settings = settings.or_default();
        for (p, value) in &m.identity.params {
            let new = first.then(|| value.clone());
            let known = settings.entry(p.to_string()).or_insert(new);
            if known.as_ref() != Some(value) {
                *known = None;
            }
        }
        // One that this task has not, but others have, varies too.
        for (p, known) in &mut *settings {
            if !m.identity.params.keys().any(|k| k.as_str() == p) {
                *known = None;
            }
        }
    }
    // A step may read one file of a folder, which only the folder's listing
    // tells. Each comes from S3, so they are read only once the run has
    // succeeded, when its page lists its end results. A whole output with the
    // same bytes as the file that was read is no reason to skip them: it may
    // be an end result, and a cleanup would delete it.
    if view.state == RunState::Succeeded && uses.any() {
        let ids: Vec<(usize, Digest)> = folders.iter().map(|(d, _)| *d).enumerate().collect();
        let listed: Vec<(usize, Vec<TreeEntry>)> = futures::stream::iter(ids)
            .map(async |(i, folder)| {
                Ok::<_, EngineError>((i, files_in(engine, run, folder).await?))
            })
            .buffer_unordered(MANIFESTS_AT_ONCE)
            .try_collect()
            .await?;
        uses.add_folders(
            listed
                .iter()
                .filter_map(|(i, files)| Some((folders.get(*i)?.1, files.as_slice()))),
        );
    }
    let read: BTreeSet<(String, String)> = uses
        .read()
        .into_iter()
        .map(|m| (m.step.to_owned(), m.output.to_owned()))
        .collect();
    for (step, s) in &mut view.steps {
        let Some(m) = s.manifest.and_then(|m| manifests.get(&m)) else {
            continue;
        };
        let has = |of: Option<&BTreeSet<String>>, name: &str| of.is_some_and(|o| o.contains(name));
        let marked = view.marked.get(&s.group);
        let deleted = view.deleted.get(step);
        s.program = Some(Program::of(&m.identity.env_lock.executor, &names));
        s.outputs = m
            .outputs
            .iter()
            .map(|(name, o)| (name, o, read.contains(&(step.clone(), name.to_string()))))
            .map(|(name, o, read_by_a_step)| OutputView {
                read_by_a_step,
                result: !read_by_a_step || has(marked, name.as_str()),
                deleted: has(deleted, name.as_str()),
                file_name: m
                    .identity
                    .outputs
                    .get(name)
                    .map_or_else(|| name.to_string(), |d| last_part(d.path.as_str())),
                name: name.to_string(),
                digest: o.digest,
                size: o.size,
                kind: o.kind,
            })
            .collect();
    }
    Ok(())
}

/// The file or folder that a path ends in.
pub(crate) fn last_part(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

async fn read_tree(store: &dyn cas::BlobStore, digest: Digest) -> Result<Tree, EngineError> {
    let bytes = store.read_verified(&digest).await?;
    serde_json::from_slice(&bytes).map_err(|e| EngineError::InvalidManifest {
        digest,
        message: format!("not a folder listing: {e}"),
    })
}

/// Every file and folder in a folder output, at any depth.
pub(crate) async fn files_in(
    engine: &crate::run::Engine,
    run: RunId,
    folder: Digest,
) -> Result<Vec<TreeEntry>, EngineError> {
    let mut found = Vec::new();
    let mut to_read = vec![folder];
    // A level at a time, several folders at once: each comes from S3.
    while !to_read.is_empty() {
        let blobs = engine.run_blobs(run);
        let level: Vec<Tree> = futures::stream::iter(std::mem::take(&mut to_read))
            .map(|next| read_tree(blobs.as_ref(), next))
            .buffered(MANIFESTS_AT_ONCE)
            .try_collect()
            .await?;
        for e in level.into_iter().flat_map(|t| t.entries) {
            if e.kind == OutputKind::Dir {
                to_read.push(e.digest);
            }
            found.push(e);
        }
    }
    Ok(found)
}

/// Whether a stored file is a folder and how big it is, from what the steps
/// that made it say of their outputs, and of what is in their folders. A file no step made, such as a
/// source input, is a plain file of unrecorded size.
pub async fn file_kind(
    engine: &crate::run::Engine,
    digest: Digest,
) -> Result<FileKind, EngineError> {
    let mut folders = Vec::new();
    for p in engine.provenance(digest, false).await?.producers {
        let manifest = engine.manifest_in(p.run_id, &p.manifest).await?;
        if let Some(o) = manifest.outputs.values().find(|o| o.digest == digest) {
            return Ok(FileKind {
                kind: o.kind,
                size: Some(o.size),
            });
        }
        let dirs = manifest.outputs.values();
        folders.extend(
            dirs.filter(|o| o.kind == OutputKind::Dir)
                .map(|o| (p.run_id, o.digest)),
        );
    }
    for (run, folder) in folders {
        let inside = files_in(engine, run, folder).await?;
        if let Some(e) = inside.into_iter().find(|e| e.digest == digest) {
            return Ok(FileKind {
                kind: e.kind,
                size: Some(e.size),
            });
        }
    }
    Ok(FileKind {
        kind: OutputKind::File,
        size: None,
    })
}

/// A folder output's entries.
pub async fn list_folder(
    engine: &crate::run::Engine,
    digest: Digest,
) -> Result<FolderListing, EngineError> {
    let tree = read_tree(engine.store_for(digest).await?.as_ref(), digest).await?;
    Ok(FolderListing {
        digest,
        entries: tree.entries,
    })
}

pub use crate::run_filter::RunFilter;

/// How many runs there are, by each thing that a list of them can be narrowed
/// by. Each is counted as if nothing were asked of that thing itself, so that
/// it says how many runs another choice would give.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunCounts {
    /// Those at any state.
    pub total: i64,
    pub running: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    /// Those that wait to be taken over.
    #[serde(default)]
    pub interrupted: i64,
    pub lost: i64,
    /// By sign-off: `accepted`, `rejected`, `superseded`, or `none`.
    pub sign_offs: BTreeMap<String, i64>,
    /// By project key, with `-` for runs in no project.
    pub projects: BTreeMap<String, i64>,
    /// By the pipeline's name, whatever version is asked for.
    pub pipelines: BTreeMap<String, i64>,
    /// By version, when a pipeline is asked for.
    pub versions: BTreeMap<String, i64>,
    /// By who started them, by the keys of [`crate::run_filter::RunStarter`].
    pub started_by: BTreeMap<String, i64>,
}

/// How many runs `filter` names, by each thing that it narrows by.
pub async fn count_runs(
    engine: &crate::run::Engine,
    filter: &RunFilter,
) -> Result<RunCounts, EngineError> {
    let tally = engine.log().count_runs(filter).await?;
    let by_state = &tally.states;
    let at = |s: RunState| by_state.get(s.name()).copied().unwrap_or(0);
    Ok(RunCounts {
        total: by_state.values().sum(),
        running: at(RunState::Running),
        succeeded: at(RunState::Succeeded),
        failed: at(RunState::Failed),
        cancelled: at(RunState::Cancelled),
        interrupted: at(RunState::Interrupted),
        lost: at(RunState::Lost),
        sign_offs: tally.sign_offs,
        projects: tally.projects,
        pipelines: tally.pipelines,
        versions: tally.versions,
        started_by: tally.started_by,
    })
}

/// The runs that `filter` names, in its order, a page at a time: at most
/// `limit`, only those after `before` when it is given.
pub async fn list_runs(
    engine: &crate::run::Engine,
    before: Option<RunId>,
    limit: i64,
    filter: &RunFilter,
) -> Result<Vec<RunSummary>, EngineError> {
    crate::run_list::RunLists::default()
        .list(engine, before, limit, filter)
        .await
}

/// Loads a run's view: its history, the readings of its running steps and
/// its liveness. `None` if the run has no history.
pub async fn load_run(
    engine: &crate::run::Engine,
    run: RunId,
) -> Result<Option<RunView>, EngineError> {
    let events = engine.log().run_events(run).await?;
    if events.is_empty() {
        return Ok(None);
    }
    let mut fold = RunFold::new(run);
    for e in &events {
        fold.apply(e)?;
    }
    let under_way = fold.under_way();
    if !under_way.is_empty() {
        for r in engine.live().latest_readings(&under_way).await? {
            fold.apply_reading(r);
        }
        fold.apply_waiting(&engine.log().waiting_attempts(&[run]).await?);
    }
    let last_seen = if fold.view().status.is_none() {
        engine.log().run_last_seen(run).await?
    } else {
        None
    };
    fold.settle(last_seen);
    let mut view = fold.into_view();
    let inputs = &view.inputs;
    if view.status.is_none() && inputs.copied + inputs.failed.len() < inputs.total {
        view.inputs.waiting_for_worker = engine.log().copies_waiting_for_worker(run).await?;
    }
    place(engine.log(), &mut view).await?;
    engine.read_pipelines(engine.unread_pipeline(&view)).await;
    view.planned = engine.planned_steps(&view).unwrap_or_default();
    Ok(Some(view))
}

/// Replaces a folded view's analysis and project with where the run is
/// now: a run in an analysis is in the analysis's project, which can move
/// without an event in the run's own history (ARCHITECTURE.md §18).
pub async fn place(log: &crate::eventlog::EventLog, view: &mut RunView) -> Result<(), EngineError> {
    let now = log.run_place(view.run_id).await?;
    view.analysis = now.analysis;
    view.project = now.project;
    Ok(())
}

fn end(s: &mut StepView, attempt: AttemptId, ts_ms: i64, outcome: AttemptOutcome) {
    s.ended_ms = Some(ts_ms);
    if let Some(a) = s.attempt_mut(attempt) {
        a.ended_ms = Some(ts_ms);
        a.outcome = Some(outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_into_group_and_sample() {
        assert_eq!(
            split_name("count[alpha]"),
            ("count".into(), Some("alpha".into()))
        );
        assert_eq!(split_name("report"), ("report".into(), None));
        assert_eq!(split_name("odd[name"), ("odd[name".into(), None));
    }

    fn d(name: &str) -> Digest {
        Digest::of_blob(name.as_bytes())
    }

    fn made<'a>(step: &'a str, output: &'a str) -> Made<'a> {
        Made {
            step,
            group: step.split('[').next().unwrap(),
            output,
        }
    }

    fn uses<'a>(makers: &[(Made<'a>, &str)], readers: &[(&'a str, &str)]) -> Uses<'a> {
        let mut u = Uses::default();
        for (m, file) in makers {
            u.makers.entry(d(file)).or_default().insert(*m);
        }
        for (step, file) in readers {
            u.readers.entry(d(file)).or_default().insert(step);
        }
        u
    }

    #[test]
    fn a_result_with_the_bytes_of_a_file_that_was_read_is_still_an_end_result() {
        // `c` read the empty file of `a`, or that of `b`: nobody can tell.
        let u = uses(
            &[(made("a", "warnings"), ""), (made("b", "rejected"), "")],
            &[("c", "")],
        );
        assert!(u.read().is_empty());
        // Nor can it be told from an empty input of the run.
        let mut u = uses(&[(made("b", "rejected"), "")], &[("a", "")]);
        u.outside.insert(d(""));
        assert!(u.read().is_empty());
    }

    #[test]
    fn samples_with_the_same_bytes_are_read_alike() {
        let (one, two) = (made("trim[1]", "reads"), made("trim[2]", "reads"));
        // Both gave the same bytes, and only one name could be meant.
        let u = uses(&[(one, "x"), (two, "x")], &[("align[1]", "x")]);
        assert_eq!(u.read(), BTreeSet::from([one, two]));
        // The other sample shows that this output is read.
        let u = uses(
            &[(one, "x"), (two, ""), (made("qc", "notes"), "")],
            &[("align[1]", "x"), ("align[2]", "")],
        );
        assert_eq!(u.read(), BTreeSet::from([one, two]));
    }

    fn entry(file: &str) -> TreeEntry {
        TreeEntry {
            name: "file".into(),
            kind: OutputKind::File,
            executable: false,
            digest: d(file),
            size: 1,
        }
    }

    #[test]
    fn a_file_read_out_of_a_folder_makes_the_folder_one_that_a_step_reads() {
        let folder = made("split", "parts");
        let mut u = uses(&[(folder, "tree")], &[("count", "part 1")]);
        assert!(u.any());
        assert!(u.read().is_empty());
        u.add_folders([(folder, &[entry("part 1")][..])].into_iter());
        assert_eq!(u.read(), BTreeSet::from([folder]));
    }

    #[test]
    fn a_step_that_passes_on_what_it_read_leaves_no_doubt_about_it() {
        // `collect` puts a copy of the counts in its folder, and `report`
        // reads the counts too. `collect` can only have read the output.
        let (counts, folder) = (made("count", "counts"), made("collect", "all"));
        let mut u = uses(
            &[(counts, "7"), (folder, "tree")],
            &[("collect", "7"), ("report", "7")],
        );
        u.add_folders([(folder, &[entry("7")][..])].into_iter());
        assert_eq!(u.read(), BTreeSet::from([counts]));
    }
}
