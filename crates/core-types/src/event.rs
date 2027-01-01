//! Event-log records (ARCHITECTURE.md §10). Events are never hashed, so they
//! may carry wall-clock times and host paths for auditing.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{AttemptId, RunId};
use crate::logs::SavedLog;
use crate::reuse::{Actor, ReusePlan};
use crate::spec::ParamValue;
use crate::usage::Usage;
use crate::{Digest, Name, SourceId, StepId};

/// One row of the event log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LoggedEvent {
    pub seq: i64,
    pub run_id: RunId,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: i64,
    pub event: Event,
}

// `RunStarted` is the largest, and there is one per run: boxing it would
// buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    RunStarted {
        plan_hash: Digest,
        engine_version: String,
        executor: String,
        /// Host path of each source input, for auditing.
        bindings: BTreeMap<SourceId, String>,
        /// The run's reuse plan, if it reuses results from an earlier run
        /// (ARCHITECTURE.md §16.5). Absent in older histories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reuse: Option<ReusePlan>,
        /// The supported pipeline the run was launched as, if any
        /// (ARCHITECTURE.md §17). Absent in older histories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline: Option<Name>,
        /// Where each samplesheet was read from. Absent in older histories.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        samplesheets: BTreeMap<Name, String>,
        /// Who started the run: a person, or an agent by name
        /// (ARCHITECTURE.md §15). Absent in older histories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_by: Option<Actor>,
        /// Who agreed to a run that an agent asked for: the operator, or a
        /// prompt in the agent's app (ARCHITECTURE.md §15.1). Absent
        /// otherwise, and in older histories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Actor>,
        /// Exactly which pipeline it ran (ARCHITECTURE.md §17). Absent in
        /// older histories and for a spec file run directly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline_version: Option<crate::catalogue::PipelineRef>,
        /// The outputs that the pipeline marks as results, by step
        /// (ARCHITECTURE.md §16.9). Absent when it marks none, and in older
        /// histories.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        results: BTreeMap<Name, std::collections::BTreeSet<Name>>,
        /// Every setting, the defaults included (ARCHITECTURE.md §4.6).
        /// Absent for a pipeline without any, and in older histories.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        settings: BTreeMap<Name, SettingUsed>,
        /// The steps that were left out before the run started, each with
        /// why, such as "trim is no".
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        left_out: BTreeMap<Name, String>,
    },
    /// A source input is in the store (always mirrored, ARCHITECTURE.md §14.4).
    SourceMirrored {
        source: SourceId,
        digest: Digest,
        size: u64,
        /// True if it was downloaded or read in for this run; false if the
        /// store's imported data already had it.
        fetched: bool,
        /// True once the run holds its own checked copy of it (ARCHITECTURE.md
        /// §16.4). False in older histories, where runs shared one copy.
        #[serde(default)]
        copied: bool,
    },
    TaskReady {
        step: StepId,
        task_hash: Digest,
    },
    /// A step reused automatically from the shared cache. Written only by
    /// older versions; read as reused, with no source run.
    TaskCacheHit {
        step: StepId,
        task_hash: Digest,
        manifest: Digest,
    },
    /// A step's result was copied into this run from the run its reuse plan
    /// names, and checked (ARCHITECTURE.md §16.5).
    TaskReused {
        step: StepId,
        task_hash: Digest,
        manifest: Digest,
        from_run: RunId,
        /// Every blob copied in, including the manifest's and tree entries.
        blobs: Vec<Digest>,
    },
    /// A step was eligible for reuse but its result could not be copied in,
    /// so it runs instead. Not a state transition.
    ReuseRefused {
        step: StepId,
        task_hash: Digest,
        from_run: RunId,
        reason: String,
    },
    TaskStarted {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
    },
    TaskSucceeded {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
    },
    TaskFailed {
        step: StepId,
        task_hash: Digest,
        attempt: Option<AttemptId>,
        reason: FailureReason,
    },
    TaskCancelled {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
    },
    OutputsCommitted {
        step: StepId,
        task_hash: Digest,
        manifest: Digest,
        /// Every blob referenced by the manifest, including tree entries.
        blobs: Vec<Digest>,
    },
    CommitDeduplicated {
        step: StepId,
        task_hash: Digest,
        manifest: Digest,
    },
    DeterminismViolation {
        step: StepId,
        task_hash: Digest,
        ours: Digest,
        committed: Digest,
    },
    DecisionRecorded {
        step: StepId,
        task_hash: Digest,
        value: String,
    },
    /// A step finished whose output is a table, and the tasks of the steps
    /// that waited for it were planned from its rows (ARCHITECTURE.md §4.5).
    /// Appended right after that step's `OutputsCommitted` or `TaskReused`.
    /// Not a state transition.
    StepsPlanned {
        /// The step that made the tables.
        step: StepId,
        /// Its tables, by output.
        tables: BTreeMap<Name, TableMade>,
        /// Each step planned from them, with its tasks. A step has none when
        /// no row is for it.
        tasks: BTreeMap<Name, Vec<StepId>>,
        /// The tables that each of those steps runs over, by step. One that
        /// only takes something from such a step isn't here.
        over: BTreeMap<Name, Vec<TableRead>>,
    },
    TaskSkipped {
        step: StepId,
        reason: SkipReason,
        /// It waited for a table that was never made, so its tasks aren't
        /// known and `step` stands for all of them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unplanned: bool,
    },
    RunFinished {
        status: RunStatus,
        /// What ended a failed run (ARCHITECTURE.md §1, invariant 6). Absent
        /// for succeeded and cancelled runs, and in older histories.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<RunFailure>,
    },
    /// Another orchestrator carries on a run whose own one went silent
    /// (ARCHITECTURE.md §14.8). Not a state transition.
    RunTakenOver {
        /// Where the new orchestrator runs, and where the old one did.
        host: String,
        from_host: String,
        /// When the old one was last seen, in milliseconds since the Unix
        /// epoch.
        last_seen_ms: i64,
        /// Says who is in charge from here on: one more than before.
        token: i64,
    },
    /// A run whose orchestrator went silent, and that nobody took over in
    /// time. Not a state transition.
    RunLost {
        host: String,
        /// When its orchestrator was last seen, in milliseconds since the
        /// Unix epoch.
        last_seen_ms: i64,
    },
    /// The run's number from its pipeline (ARCHITECTURE.md §18), appended
    /// once, right after `RunStarted`. It never changes. Not a state
    /// transition.
    RunNumbered {
        pipeline: crate::project::PipelineCode,
        kind: crate::project::RunKind,
        number: u64,
    },
    /// The run was filed in a project, or in none when `project` is absent
    /// (ARCHITECTURE.md §18). The latest one is the run's project. Not a
    /// state transition.
    RunFiled {
        /// Its project; for a run in an analysis, the analysis's project at
        /// that moment (the analysis's own project is the one that counts).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<crate::project::ProjectKey>,
        /// The analysis it is in, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        analysis: Option<crate::project::AnalysisNumber>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    /// A person signed the run off within its analysis (ARCHITECTURE.md
    /// §18). The latest one is its verdict; `Cleared` is none. Not a state
    /// transition.
    RunSignedOff {
        analysis: crate::project::AnalysisNumber,
        verdict: Verdict,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    /// The run's title was set, or cleared when `title` is absent
    /// (ARCHITECTURE.md §18). Not a state transition.
    RunTitled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    /// Someone asked for the run to stop (ARCHITECTURE.md §15.2). Its
    /// orchestrator then cancels it, as Ctrl-C does, and records
    /// `RunFinished`; the run may still end another way first. Not a state
    /// transition.
    RunStopAsked {
        by: Actor,
        /// Who agreed, when an agent asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Actor>,
    },
    /// The run's intermediate files are being deleted (ARCHITECTURE.md
    /// §16.9): from here on they count as gone, even if the deleting is
    /// interrupted. Not a state transition.
    RunCleanupStarted {
        /// Who asked. Absent when the project's setting did it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
        /// Who agreed, when an agent asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Actor>,
        /// The project's setting, when that did it: this many days after the
        /// run succeeded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_days: Option<u32>,
        /// The outputs whose files are deleted, by task.
        outputs: BTreeMap<StepId, std::collections::BTreeSet<Name>>,
        /// How many files, the run's copies of its inputs included.
        files: u64,
        bytes: u64,
    },
    /// Every file that `RunCleanupStarted` named is gone.
    RunCleanedUp {},
    /// An input copy failed with a retryable cause; another try follows
    /// after `retry_in_ms`. `attempt` is the try that failed, from 1.
    SourceRetried {
        source: SourceId,
        attempt: u32,
        cause: SourceFailure,
        retry_in_ms: u64,
    },
    /// An input could not be copied, after `attempts` tries.
    SourceFailed {
        source: SourceId,
        attempts: u32,
        cause: SourceFailure,
    },
    /// What an attempt used, appended just before its `TaskSucceeded`,
    /// `TaskFailed` or `TaskCancelled`. Not a state transition.
    AttemptMeasured {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
        usage: Usage,
    },
    /// Where an attempt's logs and readings were saved (ARCHITECTURE.md
    /// §5.2), appended just before its `AttemptMeasured`. Not a state
    /// transition.
    AttemptLogged {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
        stdout: Option<SavedLog>,
        stderr: Option<SavedLog>,
        readings: Option<SavedLog>,
        /// False when rebuilt from the database after the machine was lost.
        complete: bool,
    },
    /// A worker handed the attempt back to the queue because its machine
    /// was shutting down, or could not do elrio's part of the work, such as
    /// saving the results (ARCHITECTURE.md §14.3). Appended just before the
    /// attempt's `AttemptLogged`, one per hand-back, oldest first. Not a
    /// state transition.
    TaskHandedBack {
        step: StepId,
        task_hash: Digest,
        attempt: AttemptId,
        worker: String,
        /// The cloud's notice that it was taking the machine back, if any.
        notice: Option<ReclaimNotice>,
        /// The attempt's last reading when it was handed back.
        usage: Option<Usage>,
        /// What went wrong on the machine; absent when it was shutting down.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fault: Option<MachineFault>,
    },
    /// A committed task was re-executed with the cache bypassed and its
    /// outputs compared with the committed manifest. Not a state transition.
    TaskVerified {
        step: StepId,
        task_hash: Digest,
        manifest: Digest,
        attempt: AttemptId,
        matched: bool,
        outputs: BTreeMap<Name, VerifiedOutput>,
        failure: Option<FailureReason>,
    },
}

/// A setting that a run had, and the pipeline's own value for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingUsed {
    pub value: ParamValue,
    /// Absent when the pipeline has none, so that a person had to choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ParamValue>,
}

impl SettingUsed {
    /// Whether someone chose another value than the pipeline's own.
    pub fn changed(&self) -> bool {
        self.default.as_ref() != Some(&self.value)
    }
}

/// A table that a step made while its run went on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableMade {
    pub digest: Digest,
    pub rows: u64,
}

/// A table that a step made and another runs over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableRead {
    /// The step that made it, and its output.
    pub step: Name,
    pub output: Name,
    pub digest: Digest,
}

/// A cloud's notice that it is taking a machine back, such as AWS's spot
/// interruption notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReclaimNotice {
    pub cloud: Cloud,
    /// What the cloud said it would do, such as `terminate` or `stop`.
    pub action: String,
    /// When, in the cloud's own words (RFC 3339 for AWS).
    pub time: String,
}

/// A cloud elrio can read a reclaim notice from (ARCHITECTURE.md §14.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cloud {
    Aws,
}

impl std::fmt::Display for Cloud {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Aws => write!(f, "AWS"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifiedOutput {
    pub committed: Digest,
    pub rerun: Digest,
}

impl Event {
    /// The `kind` column value.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RunStarted { .. } => "run_started",
            Self::SourceMirrored { .. } => "source_mirrored",
            Self::TaskReady { .. } => "task_ready",
            Self::TaskCacheHit { .. } => "task_cache_hit",
            Self::TaskReused { .. } => "task_reused",
            Self::ReuseRefused { .. } => "reuse_refused",
            Self::TaskStarted { .. } => "task_started",
            Self::TaskSucceeded { .. } => "task_succeeded",
            Self::TaskFailed { .. } => "task_failed",
            Self::TaskCancelled { .. } => "task_cancelled",
            Self::OutputsCommitted { .. } => "outputs_committed",
            Self::CommitDeduplicated { .. } => "commit_deduplicated",
            Self::DeterminismViolation { .. } => "determinism_violation",
            Self::DecisionRecorded { .. } => "decision_recorded",
            Self::StepsPlanned { .. } => "steps_planned",
            Self::TaskSkipped { .. } => "task_skipped",
            Self::RunFinished { .. } => "run_finished",
            Self::RunTakenOver { .. } => "run_taken_over",
            Self::RunLost { .. } => "run_lost",
            Self::RunNumbered { .. } => "run_numbered",
            Self::RunFiled { .. } => "run_filed",
            Self::RunTitled { .. } => "run_titled",
            Self::RunSignedOff { .. } => "run_signed_off",
            Self::RunStopAsked { .. } => "run_stop_asked",
            Self::RunCleanupStarted { .. } => "run_cleanup_started",
            Self::RunCleanedUp {} => "run_cleaned_up",
            Self::SourceRetried { .. } => "source_retried",
            Self::SourceFailed { .. } => "source_failed",
            Self::TaskVerified { .. } => "task_verified",
            Self::AttemptMeasured { .. } => "attempt_measured",
            Self::AttemptLogged { .. } => "attempt_logged",
            Self::TaskHandedBack { .. } => "task_handed_back",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FailureReason {
    Exited {
        code: i32,
        /// The last line of the tool's log that reads like an error
        /// (ARCHITECTURE.md §6.4).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
    },
    Signalled {
        signal: i32,
    },
    TimedOut,
    /// A container went over its memory allowance and was killed for it.
    OutOfMemory {
        limit_mb: u64,
    },
    /// The disk holding its folders filled up: its log says so, or less
    /// than 1% of it was free.
    OutOfDisk {
        scratch_peak_mb: Option<u64>,
        free_mb: Option<u64>,
    },
    MissingOutput {
        output: Name,
    },
    /// The workers running it stopped heartbeating this many times.
    WorkerLost {
        claims: u32,
    },
    /// Every claim ended with its machine being taken back by its cloud,
    /// with notice (ARCHITECTURE.md §14.3).
    MachineReclaimed {
        times: u32,
    },
    /// The machine could not do elrio's part of the work: the step itself
    /// did nothing wrong. `times` machines or tries ended this way, and
    /// this is what the last one met (ARCHITECTURE.md §14.3).
    MachineFault {
        times: u32,
        fault: MachineFault,
    },
    WrongOutputKind {
        output: Name,
    },
    /// Its output is a table for other steps to run over, and they can't be
    /// planned from it (ARCHITECTURE.md §4.5).
    BadTable {
        output: Name,
        message: String,
    },
    Engine {
        message: String,
    },
}

/// What a machine could not do for a step, and the error it met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineFault {
    pub doing: Doing,
    pub message: String,
}

/// The part of elrio's own work on a step that a machine failed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Doing {
    /// Putting its inputs in its folder.
    FetchingInputs,
    /// Starting its command, or watching it.
    Running,
    /// Saving its results, after its command had succeeded.
    SavingResults,
}

impl std::fmt::Display for MachineFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let doing = match self.doing {
            Doing::FetchingInputs => "fetching its inputs",
            Doing::Running => "running it",
            Doing::SavingResults => "saving its results",
        };
        write!(f, "{doing}: {}", self.message)
    }
}

/// In the words of the user interface's `failure()` (`ui/src/lib/format.ts`).
impl std::fmt::Display for FailureReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exited {
                code,
                last_error: None,
            } => write!(f, "exited with code {code}"),
            Self::Exited {
                code,
                last_error: Some(line),
            } => write!(f, "exited with code {code}: {line}"),
            Self::Signalled { signal } => write!(f, "was stopped by signal {signal}"),
            Self::TimedOut => write!(f, "ran out of time"),
            Self::OutOfMemory { limit_mb } => {
                write!(f, "ran out of memory (limit {} MB)", grouped(*limit_mb))
            }
            Self::OutOfDisk {
                scratch_peak_mb,
                free_mb,
            } => match (scratch_peak_mb, free_mb) {
                (Some(used), Some(free)) => write!(
                    f,
                    "ran out of disk ({} MB used, {} MB free)",
                    grouped(*used),
                    grouped(*free)
                ),
                (Some(used), None) => write!(f, "ran out of disk ({} MB used)", grouped(*used)),
                (None, Some(free)) => write!(f, "ran out of disk ({} MB free)", grouped(*free)),
                (None, None) => write!(f, "ran out of disk"),
            },
            Self::MissingOutput { output } => write!(f, "did not write its output {output}"),
            Self::WorkerLost { claims } => write!(
                f,
                "lost its machine {claims} {}",
                if *claims == 1 { "time" } else { "times" }
            ),
            Self::MachineReclaimed { times } => write!(
                f,
                "its machine was reclaimed {times} {}",
                if *times == 1 { "time" } else { "times" }
            ),
            Self::MachineFault { times: 1, fault } => {
                write!(f, "its machine failed while {fault}")
            }
            Self::MachineFault { times, fault } => {
                write!(
                    f,
                    "its machine failed {times} times, the last while {fault}"
                )
            }
            Self::WrongOutputKind { output } => {
                write!(f, "wrote the wrong kind of output for {output}")
            }
            Self::BadTable { output, message } => {
                write!(f, "made a table that can't be used, {output}: {message}")
            }
            Self::Engine { message } => write!(f, "elrio failed: {message}"),
        }
    }
}

/// `6000` as `6,000`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Why an input could not be copied into the store. Each message includes
/// the underlying error's whole source chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceFailure {
    /// It changed since the plan was made (ETag, version or digest).
    Changed { message: String },
    /// It no longer exists.
    Gone { message: String },
    /// Reading it was not allowed.
    Denied { message: String },
    /// The network broke, timed out or stalled.
    Network { message: String },
    /// The worker copying it was lost.
    Lost { message: String },
    /// It could not be written or stored here.
    Local { message: String },
    /// The run's copy of it did not match its fingerprint.
    CopyMismatch { message: String },
}

impl SourceFailure {
    /// Whether another try might succeed.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Network { .. } | Self::Lost { .. })
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Changed { message }
            | Self::Gone { message }
            | Self::Denied { message }
            | Self::Network { message }
            | Self::Lost { message }
            | Self::Local { message }
            | Self::CopyMismatch { message } => message,
        }
    }
}

impl std::fmt::Display for SourceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self {
            Self::Changed { .. } => "it changed since the plan was made",
            Self::Gone { .. } => "it no longer exists",
            Self::Denied { .. } => "access denied",
            Self::Network { .. } => "the download broke",
            Self::Lost { .. } => "the machine copying it was lost",
            Self::Local { .. } => "it could not be stored",
            Self::CopyMismatch { .. } => "copy did not match",
        };
        write!(f, "{what} ({})", self.message())
    }
}

/// What ended a failed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunFailure {
    /// These steps failed (skipped steps are not listed).
    Steps { failed: Vec<StepId> },
    /// This input could not be copied.
    Source {
        source: SourceId,
        cause: SourceFailure,
    },
    /// These inputs could not be copied, and these steps failed as well, if
    /// any did. The cause of each is in its `SourceFailed` or `TaskFailed`.
    Inputs {
        failed: Vec<SourceId>,
        steps: Vec<StepId>,
    },
    /// elrio itself failed.
    Engine { message: String },
}

impl std::fmt::Display for RunFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let failed_steps = |f: &mut std::fmt::Formatter<'_>, steps: &[StepId]| {
            let names: Vec<&str> = steps.iter().map(StepId::as_str).collect();
            write!(f, "failed steps: {}", names.join(", "))
        };
        match self {
            Self::Steps { failed } => failed_steps(f, failed),
            Self::Inputs { failed, steps } => {
                let names: Vec<&str> = failed.iter().map(SourceId::as_str).collect();
                let s = if names.len() == 1 { "" } else { "s" };
                write!(f, "could not copy input{s}: {}", names.join(", "))?;
                if steps.is_empty() {
                    return Ok(());
                }
                write!(f, "; ")?;
                failed_steps(f, steps)
            }
            Self::Source { source, cause } => write!(f, "could not copy input {source}: {cause}"),
            Self::Engine { message } => write!(f, "elrio failed: {message}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SkipReason {
    DecisionGate {
        decision: StepId,
        recorded: String,
    },
    UpstreamFailed {
        upstream: StepId,
    },
    UpstreamSkipped {
        upstream: StepId,
    },
    /// An input that it reads could not be copied.
    InputFailed {
        source: SourceId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Succeeded,
    Failed,
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_reads_as_the_user_interface_words_it() {
        let oom = |limit_mb| FailureReason::OutOfMemory { limit_mb }.to_string();
        assert_eq!(oom(400), "ran out of memory (limit 400 MB)");
        assert_eq!(oom(6000), "ran out of memory (limit 6,000 MB)");
        assert_eq!(oom(1_234_567), "ran out of memory (limit 1,234,567 MB)");
        assert_eq!(
            FailureReason::WorkerLost { claims: 1 }.to_string(),
            "lost its machine 1 time"
        );
        let saving = |times| {
            FailureReason::MachineFault {
                times,
                fault: MachineFault {
                    doing: Doing::SavingResults,
                    message: "put runs/x: connection refused".into(),
                },
            }
            .to_string()
        };
        assert_eq!(
            saving(1),
            "its machine failed while saving its results: put runs/x: connection refused"
        );
        assert_eq!(
            saving(3),
            "its machine failed 3 times, the last while saving its results: put runs/x: connection refused"
        );
    }

    #[test]
    fn kind_matches_serde_tag() {
        let e = Event::RunFinished {
            status: RunStatus::Succeeded,
            reason: None,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], e.kind());
    }

    #[test]
    fn attempt_measured_kind_matches_serde_tag() {
        let e = Event::AttemptMeasured {
            step: "count".parse().unwrap(),
            task_hash: Digest::of_blob(b"task"),
            attempt: AttemptId::new(),
            usage: crate::usage::Usage::from_reading(&Default::default(), Default::default(), true),
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], e.kind());
    }

    #[test]
    fn attempt_logged_kind_matches_serde_tag() {
        let e = Event::AttemptLogged {
            step: "count".parse().unwrap(),
            task_hash: Digest::of_blob(b"task"),
            attempt: AttemptId::new(),
            stdout: None,
            stderr: None,
            readings: None,
            complete: true,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], e.kind());
    }

    #[test]
    fn new_failure_events_match_their_serde_tags() {
        let cause = SourceFailure::Network {
            message: "request or response body error".into(),
        };
        let source: SourceId = "words".parse().unwrap();
        for e in [
            Event::RunTakenOver {
                host: "new".into(),
                from_host: "old".into(),
                last_seen_ms: 1,
                token: 2,
            },
            Event::RunLost {
                host: "orch".into(),
                last_seen_ms: 1,
            },
            Event::SourceRetried {
                source: source.clone(),
                attempt: 1,
                cause: cause.clone(),
                retry_in_ms: 5000,
            },
            Event::SourceFailed {
                source: source.clone(),
                attempts: 4,
                cause: cause.clone(),
            },
            Event::RunFinished {
                status: RunStatus::Failed,
                reason: Some(RunFailure::Source { source, cause }),
            },
        ] {
            let v = serde_json::to_value(&e).unwrap();
            assert_eq!(v["type"], e.kind());
        }
    }

    #[test]
    fn a_run_finished_written_without_a_reason_still_reads() {
        let e: Event = serde_json::from_value(serde_json::json!({
            "type": "run_finished", "status": "failed"
        }))
        .unwrap();
        assert_eq!(
            e,
            Event::RunFinished {
                status: RunStatus::Failed,
                reason: None
            }
        );
        // And a run without a reason is written without the field.
        let v = serde_json::to_value(&e).unwrap();
        assert!(v.get("reason").is_none(), "{v}");
    }

    #[test]
    fn only_network_faults_and_lost_machines_are_retried() {
        let m = || "x".to_owned();
        assert!(SourceFailure::Network { message: m() }.retryable());
        assert!(SourceFailure::Lost { message: m() }.retryable());
        for c in [
            SourceFailure::Changed { message: m() },
            SourceFailure::Gone { message: m() },
            SourceFailure::Denied { message: m() },
            SourceFailure::Local { message: m() },
        ] {
            assert!(!c.retryable(), "{c}");
        }
    }
}

/// Whether a run's results count, within its analysis (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Verdict {
    /// These are the results to use. Only a run that succeeded.
    Accepted,
    /// Not to be used, for this reason if one was given.
    Rejected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Replaced by another run in the same analysis.
    Superseded { by_run: RunId },
    /// Back to no verdict.
    Cleared,
}
