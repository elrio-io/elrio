//! Scheduling and the output commit protocol (ARCHITECTURE.md §7).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cas::tree::{materialise_dir, put_dir};
use cas::{BlobStore, LocalStore, LogStore, Scope};
use core_types::canonical::{self, HashKind, to_canonical_bytes};
use core_types::event::{
    Doing, Event, FailureReason, MachineFault, RunFailure, RunStatus, SkipReason, SourceFailure,
};
use core_types::exec::{CancellationToken, ExecOutcome, ExecRequest, Executor, READING_INTERVAL};
use core_types::identity::{IDENTITY_SCHEME, IdentityInput, IdentityItem, TaskIdentity, task_seed};
use core_types::ids::{AttemptId, RunId};
use core_types::manifest::{MANIFEST_SCHEME, OutputEntry, OutputManifest};
use core_types::plan::{Lockfile, PlanRef, ResolvedEnv, ResolvedStep, SourcePin};
use core_types::reuse::ReusePlan;
use core_types::spec::{DecisionRecord, OutputKind, Resources, StepKind};
use core_types::template::{self, RenderContext};
use core_types::usage::{Reading, Usage};
use core_types::{Digest, Name, SourceId, StepId};
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

use crate::dag;
use crate::eventlog::{EventLog, EventLogError};
use crate::fit::MemoryBudget;
use crate::live::{AttemptLogs, Live, SHIP_INTERVAL, Shipper};
use crate::takeover::{Kept, Stood, UnderWay, Watch};
use crate::task::{Running, Task, TaskState};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("run {0} is already in the history; a run id is used once")]
    RunIdUsed(RunId),
    #[error(transparent)]
    Cas(#[from] cas::CasError),
    #[error(transparent)]
    EventLog(#[from] EventLogError),
    #[error(transparent)]
    Canonical(#[from] core_types::canonical::CanonicalError),
    #[error("could not copy input {input}: {cause}")]
    SourceCopy {
        input: SourceId,
        cause: SourceFailure,
    },
    #[error("step {step}: executor `{executor}` cannot run it: {source}")]
    UnsupportedStep {
        step: StepId,
        executor: String,
        #[source]
        source: core_types::exec::ExecError,
    },
    #[error("plan is invalid: {0}")]
    InvalidPlan(String),
    #[error("{step}.{output} has no {path}")]
    MissingPath {
        step: StepId,
        output: Name,
        path: core_types::RelPath,
    },
    #[error("manifest {digest} is invalid: {message}")]
    InvalidManifest { digest: Digest, message: String },
    #[error("cannot create {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("work queue: {0}")]
    Queue(String),
    #[error("run {0} not found")]
    RunNotFound(core_types::ids::RunId),
    #[error("event log seq {seq} is inconsistent")]
    InconsistentLog {
        seq: i64,
        #[source]
        source: crate::task::IllegalTransition,
    },
    #[error("database: {0}")]
    Database(String),
    /// A database or store that belongs to another install, or from before
    /// install IDs (ARCHITECTURE.md §5.3).
    #[error(transparent)]
    Install(#[from] crate::install::InstallError),
    #[error(transparent)]
    Catalogue(#[from] crate::catalogue::CatalogueError),
    /// A reuse plan that cannot start (ARCHITECTURE.md §16.5).
    #[error("cannot reuse: {0}")]
    Reuse(String),
    /// A run that cannot be taken over (ARCHITECTURE.md §14.8).
    #[error("{0}")]
    TakeOver(String),
    #[error("task panicked: {0}")]
    Join(String),
    /// A step's results could not be saved on the machine that runs the whole
    /// run, so nothing after it could be either.
    #[error("{0}")]
    NotSaved(FailureReason),
    /// A container image could not be kept in or loaded from the store
    /// (ARCHITECTURE.md §6.6).
    #[error("container image {id}: {message}")]
    Image { id: String, message: String },
    /// A build of a step's image failed (ARCHITECTURE.md §6.7).
    #[error("building the image for {steps} failed (build {build}): {message}")]
    Build {
        build: core_types::ids::BuildId,
        steps: String,
        message: String,
    },
    #[error(
        "saved log {key} does not match its recorded fingerprint: expected {expected}, got {actual}"
    )]
    LogMismatch {
        key: String,
        expected: Digest,
        actual: Digest,
    },
}

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

impl EngineError {
    /// Whether trying again a little later may work.
    fn may_pass(&self) -> bool {
        matches!(self, Self::Cas(e) if e.may_pass())
    }

    /// Whether another orchestrator is in charge of the run, so that this
    /// one must leave it alone (ARCHITECTURE.md §14.8).
    pub fn is_replaced(&self) -> bool {
        matches!(self, Self::EventLog(EventLogError::Replaced))
    }
}

/// `doing` failed on this machine, for a reason that is not the step's.
pub(crate) fn machine_fault(doing: Doing, message: impl Into<String>) -> FailureReason {
    FailureReason::MachineFault {
        times: 1,
        fault: MachineFault {
            doing,
            message: message.into(),
        },
    }
}

/// How many failed steps' folders stay on a machine that runs its own steps,
/// for someone to look into. Workers keep none.
pub const FAILED_FOLDERS_KEPT: usize = 3;

/// Outcome of one step in a run.
#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub state: &'static str,
    /// True if the task process ran in this run (not reused).
    pub executed: bool,
    /// The run it was reused from, if it was.
    pub reused_from: Option<RunId>,
    pub task_hash: Option<Digest>,
    pub manifest: Option<Digest>,
    pub outputs: BTreeMap<Name, Digest>,
    pub decision: Option<String>,
    pub failure: Option<Failure>,
}

/// Why a step failed, with enough context to diagnose it.
#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    pub reason: FailureReason,
    /// The attempt's kept scratch dir (workdir and logs).
    pub scratch: Option<String>,
    /// The last lines of the task's stderr.
    pub stderr_tail: Option<String>,
}

/// How a run starts: its id, if chosen in advance, who started it, and who
/// agreed to it when an agent asked (ARCHITECTURE.md §15.1).
#[derive(Debug, Clone, Default)]
pub struct Start {
    pub run_id: Option<RunId>,
    pub started_by: Option<core_types::reuse::Actor>,
    pub approved_by: Option<core_types::reuse::Actor>,
    /// The project to file it in; none when absent (ARCHITECTURE.md §18).
    pub project: Option<core_types::project::ProjectKey>,
    /// The analysis to file it in, and so its project; not with `project`.
    pub analysis: Option<core_types::project::AnalysisNumber>,
    /// The project that the analysis had, if any, when the run's files were
    /// checked for it. If it is in another by now, the run does not start.
    pub checked_for: Option<Option<core_types::project::ProjectKey>>,
    /// Its title, if any.
    pub title: Option<String>,
    /// How long it waits to be taken over if its orchestrator goes silent
    /// (ARCHITECTURE.md §14.8): [`crate::takeover::HELD_FOR`] when absent,
    /// not at all when zero. Only a run with workers waits.
    pub held_for: Option<std::time::Duration>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub run_id: RunId,
    /// Its number from its pipeline (ARCHITECTURE.md §18).
    pub number: core_types::project::RunNumber,
    pub plan_hash: Digest,
    pub status: RunStatus,
    /// Inputs that could not be copied. Only the steps that needed them were
    /// skipped.
    pub failed_inputs: BTreeMap<SourceId, SourceFailure>,
    pub steps: BTreeMap<StepId, StepReport>,
}

impl RunReport {
    /// Steps whose task process ran in this run, in name order.
    pub fn executed(&self) -> Vec<&str> {
        self.steps
            .iter()
            .filter(|(_, s)| s.executed)
            .map(|(n, _)| n.as_str())
            .collect()
    }
}

/// A store root: `cas/`, `ac/`, `tmp/`, `scratch/` and `events.sqlite`.
#[derive(Debug, Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

#[derive(Debug)]
pub(crate) struct Inner {
    /// The per-machine cache, when blobs live in a remote store.
    pub(crate) local_cache: Option<Arc<cas::CachedStore>>,
    pub(crate) dispatcher: Option<Arc<dyn Dispatcher>>,
    pub(crate) remote_sources: cas::S3Sources,
    /// The whole store; runs read and write their own area of it
    /// ([`Inner::run_blobs`]), and inputs are imported into
    /// [`Scope::Imports`].
    pub(crate) blobs: Arc<dyn BlobStore>,
    /// Saved logs (ARCHITECTURE.md §5.2).
    pub(crate) logs: Arc<dyn LogStore>,
    /// Which archive in the store holds which container image (§6.6).
    pub(crate) images: Arc<dyn cas::ImageIndex>,
    pub(crate) log: EventLog,
    /// Live logs and readings, on the event log's connection (§14.3).
    pub(crate) live: Live,
    pub(crate) executor: Arc<dyn Executor>,
    pub(crate) scratch: PathBuf,
    pub(crate) parallelism: usize,
    /// How often executors take a reading (ARCHITECTURE.md §6.4).
    pub(crate) reading_interval: std::time::Duration,
    /// How often a running attempt's output is shipped (§14.3).
    pub(crate) ship_interval: std::time::Duration,
    /// Set while [`Engine::sweep_leftover_logs`] runs.
    pub(crate) sweeping: Arc<std::sync::atomic::AtomicBool>,
    /// Pauses before each retry of an input copy (ARCHITECTURE.md §14.4),
    /// and while a step's inputs or results wait for the store (§7).
    pub(crate) retry_pauses: Vec<std::time::Duration>,
    /// The pipelines of the runs that pages show.
    pub(crate) specs: Arc<crate::planned::Specs>,
    /// The silent runs seen so far, and how long one must be silent while
    /// this process looks (ARCHITECTURE.md §14.8).
    pub(crate) watch: Arc<Watch>,
    pub(crate) watched_for: std::time::Duration,
}

/// Pauses before the retries of an input copy that failed with a network
/// fault or a lost worker: 3 more tries.
pub const RETRY_PAUSES: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(30),
    std::time::Duration::from_secs(120),
];

pub(crate) struct Done {
    pub(crate) failure: Option<Failure>,
    pub(crate) task_hash: Option<Digest>,
    pub(crate) state: TaskState,
    pub(crate) manifest: Option<OutputManifest>,
    pub(crate) executed: bool,
    pub(crate) decision: Option<String>,
}

impl Done {
    fn skipped(state: TaskState) -> Self {
        Self {
            failure: None,
            task_hash: None,
            state,
            manifest: None,
            executed: false,
            decision: None,
        }
    }
}

impl Engine {
    /// Opens a local store root.
    /// Opens a local store root: blobs, action cache, scratch and event log
    /// all under `root`.
    /// Opens a store root (blobs, action cache and scratch under `root`)
    /// with the event log in the Postgres database at `db`.
    pub async fn open_local(
        root: &Path,
        db: &str,
        executor: Arc<dyn Executor>,
        parallelism: usize,
    ) -> Result<Self> {
        Self::open(root, None, db, executor, parallelism).await
    }

    /// Runs attempts through `dispatcher` (e.g. a work queue) instead of
    /// in-process. Cache checks, events and reports stay here.
    pub fn with_dispatcher(self, dispatcher: Arc<dyn Dispatcher>) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                dispatcher: Some(dispatcher),
                ..inner
            }),
        }
    }

    /// The same engine, for work that waits for as long as the database is
    /// away, or for a moment once `stop` is cancelled (ARCHITECTURE.md §10).
    pub fn patient(&self, stop: CancellationToken) -> Self {
        let log = self.inner.log.patient(stop);
        Self {
            inner: Arc::new(Inner {
                live: log.live(),
                log,
                ..self.inner.clone_parts()
            }),
        }
    }

    /// The same engine, as the orchestrator with this number for `run`
    /// (ARCHITECTURE.md §14.8).
    pub(crate) fn in_charge(&self, run: RunId, token: i64) -> Self {
        Self {
            inner: Arc::new(Inner {
                log: self.inner.log.in_charge(run, token),
                ..self.inner.clone_parts()
            }),
        }
    }

    /// Looks at a silent run for this long before it acts on it, instead of
    /// 20 s. For tests.
    pub fn with_watched_for(self, watched_for: std::time::Duration) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                watched_for,
                ..inner
            }),
        }
    }

    /// Takes readings this often instead of every 5 s. For tests.
    pub fn with_reading_interval(self, interval: std::time::Duration) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                reading_interval: interval,
                ..inner
            }),
        }
    }

    /// Copies S3 inputs through `sources` (e.g. a fake store). For tests.
    pub fn with_remote_sources(self, sources: cas::S3Sources) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                remote_sources: sources,
                ..inner
            }),
        }
    }

    /// Waits these pauses between tries of an input copy. For tests.
    pub fn with_retry_pauses(self, pauses: Vec<std::time::Duration>) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                retry_pauses: pauses,
                ..inner
            }),
        }
    }

    /// Ships running attempts' output this often instead of every second.
    /// For tests.
    pub fn with_ship_interval(self, interval: std::time::Duration) -> Self {
        let inner = Arc::try_unwrap(self.inner).unwrap_or_else(|arc| (*arc).clone_parts());
        Self {
            inner: Arc::new(Inner {
                ship_interval: interval,
                ..inner
            }),
        }
    }

    /// Opens a store root for scratch, with blobs local (`cas: None`) or in
    /// S3 (`cas: Some("s3://bucket/prefix")`, with a per-machine cache of
    /// half the free disk), and the event log in the Postgres database at
    /// `db`. Refuses a store or cache that belongs to another install
    /// (ARCHITECTURE.md §5.3), before reading or writing it.
    pub async fn open(
        root: &Path,
        cas: Option<&str>,
        db: &str,
        executor: Arc<dyn Executor>,
        parallelism: usize,
    ) -> Result<Self> {
        let root = &absolute_root(root)?;
        match cas {
            None => {
                let log = EventLog::connect(db).await?;
                let mut places = crate::install::Places::open(root, None)?;
                places.claim(&log.install()).await?;
                let store = Arc::new(places.local);
                Self::assemble(
                    root,
                    store.clone(),
                    store.clone(),
                    store,
                    None,
                    log,
                    executor,
                    parallelism,
                )
            }
            Some(url) => {
                let remote = cas::RemoteStore::s3(url, root.join("tmp").join("download"))?;
                let limit = cas::default_cache_limit(root);
                Self::open_remote(root, remote, limit, db, executor, parallelism).await
            }
        }
    }

    /// Opens `root` as this machine's cache, holding at most `cache_limit`
    /// bytes (`None`: no limit), in front of `remote`. Both are checked to
    /// belong to this install, and claimed if new, before the cache is
    /// built, since building it adopts and evicts local files.
    pub async fn open_remote(
        root: &Path,
        remote: cas::RemoteStore,
        cache_limit: Option<u64>,
        db: &str,
        executor: Arc<dyn Executor>,
        parallelism: usize,
    ) -> Result<Self> {
        let root = &absolute_root(root)?;
        let log = EventLog::connect(db).await?;
        let remote = Arc::new(remote);
        let mut places = crate::install::Places {
            local: LocalStore::open(root)?,
            remote: Some(cas::RemoteStore::clone(&remote)),
        };
        places.claim(&log.install()).await?;
        let cached = Arc::new(cas::CachedStore::with_limit(
            places.local,
            remote.clone(),
            remote.clone(),
            cache_limit,
        ));
        Self::assemble(
            root,
            cached.clone(),
            cached.clone(),
            remote,
            Some(cached),
            log,
            executor,
            parallelism,
        )
    }

    #[allow(clippy::too_many_arguments)] // The parts of a store are each their own trait.
    fn assemble(
        root: &Path,
        blobs: Arc<dyn BlobStore>,
        logs: Arc<dyn LogStore>,
        images: Arc<dyn cas::ImageIndex>,
        local_cache: Option<Arc<cas::CachedStore>>,
        log: EventLog,
        executor: Arc<dyn Executor>,
        parallelism: usize,
    ) -> Result<Self> {
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&scratch).map_err(|source| EngineError::Io {
            path: scratch.clone(),
            source,
        })?;
        let live = log.live();
        Ok(Self {
            inner: Arc::new(Inner {
                local_cache,
                dispatcher: None,
                remote_sources: cas::S3Sources::default(),
                blobs,
                logs,
                images,
                log,
                live,
                executor,
                scratch,
                parallelism: parallelism.max(1),
                reading_interval: READING_INTERVAL,
                ship_interval: SHIP_INTERVAL,
                sweeping: Arc::default(),
                retry_pauses: RETRY_PAUSES.to_vec(),
                specs: Arc::default(),
                watch: Arc::default(),
                watched_for: crate::takeover::WATCHED_FOR,
            }),
        })
    }

    /// Bytes moved to and from the remote store, if there is one.
    pub fn transfer_stats(&self) -> Option<cas::TransferStats> {
        self.inner.local_cache.as_ref().map(|c| c.stats())
    }

    /// Blobs removed from the local cache since the last call, with the run
    /// whose area held each (`None` for imported data).
    pub fn drain_evicted(&self) -> Vec<(Option<RunId>, Digest)> {
        self.inner
            .local_cache
            .as_ref()
            .map(|c| c.drain_evicted())
            .unwrap_or_default()
    }

    /// Which of `digests` this machine holds for `run`, with sizes and
    /// whether as imported data (`None`) or in the run's own area. Empty
    /// without a remote store.
    pub fn locally_held(
        &self,
        run: Option<RunId>,
        digests: &[Digest],
    ) -> Vec<(Digest, u64, Option<RunId>)> {
        self.inner
            .local_cache
            .as_ref()
            .map(|c| c.held(run, digests))
            .unwrap_or_default()
    }

    /// Deletes from this machine the own files of runs that have ended
    /// (ARCHITECTURE.md §16.8); imported data stays. Nothing without a
    /// remote store, where the files are the store itself.
    pub async fn forget_ended_runs(&self) -> Result<()> {
        let Some(cache) = &self.inner.local_cache else {
            return Ok(());
        };
        for run in cache.local_runs() {
            if self.inner.log.run_ended(run).await? {
                cache.forget_run(run)?;
            }
        }
        Ok(())
    }

    pub fn log(&self) -> &EventLog {
        &self.inner.log
    }

    /// Warnings about steps that ask for more memory than this machine's
    /// container runtime has (`crate::fit`). Meaningful only for a run on
    /// this machine, not one on workers.
    pub fn memory_warnings(&self, lock: &Lockfile) -> Vec<String> {
        crate::fit::memory_warnings(lock, |env| self.inner.executor.memory_mb(env))
    }

    /// How many of the steps `run` finished have results that this store does
    /// not hold, so that they cannot be reused, and how many it finished.
    pub async fn results_gone(&self, run: RunId) -> Result<(usize, usize)> {
        let results = self.inner.log.run_results(run).await?;
        let blobs = self.inner.run_blobs(run);
        let mut gone = 0;
        for r in &results {
            if !blobs.has(&r.manifest).await? {
                gone += 1;
            }
        }
        Ok((gone, results.len()))
    }

    /// Whether the store's files are in S3, with only copies here.
    pub(crate) fn keeps_files_in_s3(&self) -> bool {
        self.inner.local_cache.is_some()
    }

    /// Live logs and readings of running attempts.
    pub fn live(&self) -> &Live {
        &self.inner.live
    }

    /// Recovers what crashed orchestrators left behind: lost runs, and their
    /// attempts' live rows. Run when a run starts and every minute.
    async fn after_crashes(&self) {
        if let Err(e) = self.record_lost_runs().await {
            tracing::warn!(error = %e, "recording lost runs failed");
        }
        if let Err(e) = self.sweep_leftover_logs().await {
            tracing::warn!(error = %e, "saving leftover logs failed");
        }
    }

    /// A run's own files leave this machine once it has ended (ARCHITECTURE.md
    /// §16.8): they are in the store, which is the record.
    async fn after_run_ended(&self) {
        if let Err(e) = self.forget_ended_runs().await {
            tracing::warn!(error = %e, "removing ended runs' local files failed");
        }
    }

    /// Saves and removes live rows that no `AttemptLogged` will ever
    /// record: attempts of finished or lost runs, whose orchestrator
    /// crashed before recording them (ARCHITECTURE.md §14.3). Returns how
    /// many attempts' logs it saved.
    pub async fn sweep_leftover_logs(&self) -> Result<usize> {
        use std::sync::atomic::Ordering;
        // One sweep at a time per engine; a second just skips.
        if self.inner.sweeping.swap(true, Ordering::AcqRel) {
            return Ok(0);
        }
        let result = self.sweep().await;
        self.inner.sweeping.store(false, Ordering::Release);
        result
    }

    async fn sweep(&self) -> Result<usize> {
        let (log, live) = (&self.inner.log, &self.inner.live);
        let mut by_run: BTreeMap<RunId, Vec<AttemptId>> = BTreeMap::new();
        for (run, attempt) in live.attempts_with_rows().await? {
            by_run.entry(run).or_default().push(attempt);
        }
        let mut saved = 0;
        for (run, attempts) in by_run {
            let events = log.run_events(run).await?;
            let ended = |e: &core_types::event::LoggedEvent| {
                matches!(e.event, Event::RunFinished { .. } | Event::RunLost { .. })
            };
            // A silent run may still be taken over, and is recorded as lost
            // before this otherwise. One with no row is from long ago.
            let over = events.iter().any(ended) || log.run_last_seen(run).await?.is_none();
            if !over {
                continue;
            }
            for attempt in attempts {
                let recorded = events.iter().any(
                    |e| matches!(&e.event, Event::AttemptLogged { attempt: a, .. } if *a == attempt),
                );
                let started = events.iter().find_map(|e| match &e.event {
                    Event::TaskStarted {
                        step,
                        task_hash,
                        attempt: a,
                    } if *a == attempt => Some((step.clone(), *task_hash)),
                    _ => None,
                });
                if let (false, Some((step, task_hash))) = (recorded, started)
                    && let Some(logs) = crate::live::save_from_rows(
                        live,
                        self.inner.logs.as_ref(),
                        run,
                        &step,
                        attempt,
                    )
                    .await?
                {
                    log.append(
                        run,
                        Event::AttemptLogged {
                            step,
                            task_hash,
                            attempt,
                            stdout: logs.stdout,
                            stderr: logs.stderr,
                            readings: logs.readings,
                            complete: logs.complete,
                        },
                    )
                    .await?;
                    saved += 1;
                }
                live.prune(attempt).await?;
            }
        }
        Ok(saved)
    }

    /// Where saved logs are kept.
    pub fn logs(&self) -> &dyn LogStore {
        self.inner.logs.as_ref()
    }

    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    pub fn blobs(&self) -> &dyn BlobStore {
        self.inner.blobs.as_ref()
    }

    /// Resolves every source in the plan to its BLAKE3 digest, mirroring its
    /// bytes into the store, one at a time and here. Runs do this
    /// concurrently and on workers instead (see [`Self::run`]).
    pub async fn ingest_sources(
        &self,
        lock: &Lockfile,
    ) -> Result<BTreeMap<SourceId, (Digest, u64)>> {
        let mut out = BTreeMap::new();
        for id in lock.plan.sources.keys() {
            let m = match self.source_job(lock, id)? {
                SourceJob::Local { path, digest } => self.mirror_local(id, &path, digest).await?,
                SourceJob::Remote(spec) => self.mirror_remote(&spec).await?,
            };
            out.insert(id.clone(), (m.digest, m.size));
        }
        Ok(out)
    }

    /// How to mirror one source of a plan.
    fn source_job(&self, lock: &Lockfile, id: &SourceId) -> Result<SourceJob> {
        let location = lock
            .bindings
            .get(id)
            .ok_or_else(|| EngineError::InvalidPlan(format!("source {id} has no binding")))?;
        Ok(match &lock.plan.sources[id] {
            SourcePin::Content { digest, .. } => SourceJob::Local {
                path: PathBuf::from(location),
                digest: *digest,
            },
            SourcePin::Remote { etag, size } => SourceJob::Remote(IngestSpec {
                run_id: RunId::new(),
                attempt: AttemptId::new(),
                source: id.clone(),
                url: location.clone(),
                etag: etag.clone(),
                version: lock.versions.get(id).cloned(),
                size: *size,
            }),
        })
    }

    /// Imports a local source file, verifying it against its pin. The same
    /// bytes are stored once.
    async fn mirror_local(&self, id: &SourceId, path: &Path, digest: Digest) -> Result<Mirrored> {
        let r = self
            .inner
            .blobs
            .scoped(Scope::Imports)
            .put_file(path, Some(digest))
            .await
            .map_err(|e| EngineError::SourceCopy {
                input: id.clone(),
                cause: local_cause(&e),
            })?;
        Ok(Mirrored {
            digest: r.digest,
            size: r.size,
            fetched: r.created,
        })
    }

    /// The digest of a remote source the store already imported, if any.
    async fn mirrored_already(&self, spec: &IngestSpec) -> Result<Option<Mirrored>> {
        let inner = &self.inner;
        Ok(match inner.log.imported(spec.memo_key()?).await? {
            Some((digest, size)) if inner.blobs.scoped(Scope::Imports).has(&digest).await? => {
                Some(Mirrored {
                    digest,
                    size,
                    fetched: false,
                })
            }
            _ => None,
        })
    }

    /// Imports one S3 object into the store, unless it already is. The object
    /// is fetched conditional on its pinned ETag and version and hashed while
    /// it downloads; the digest is then remembered in `elrio_imports` under a
    /// key derived from the object's location, version, ETag and size, so an
    /// entry only ever applies to the exact object it came from
    /// (ARCHITECTURE.md §16.4). Workers run exactly this for ingest jobs.
    pub async fn mirror_remote(&self, spec: &IngestSpec) -> Result<Mirrored> {
        if let Some(m) = self.mirrored_already(spec).await? {
            return Ok(m);
        }
        let inner = &self.inner;
        let failed = |cause| EngineError::SourceCopy {
            input: spec.source.clone(),
            cause,
        };
        // In scratch, on the store's filesystem, so it is renamed into place.
        let tmp = inner
            .scratch
            .join(format!("ingest-{}", ulid::Ulid::generate()));
        let _part = RemoveOnDrop(&tmp);
        let (digest, size) = match inner
            .remote_sources
            .download(&spec.url, &spec.etag, spec.version.as_deref(), &tmp)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return Err(failed(match e {
                    cas::CasError::SourceCopy { cause, .. } => cause,
                    other => SourceFailure::Local {
                        message: cas::chain(&other),
                    },
                }));
            }
        };
        if size != spec.size {
            return Err(failed(SourceFailure::Changed {
                message: format!("downloaded {size} bytes, pinned {}", spec.size),
            }));
        }
        inner
            .blobs
            .scoped(Scope::Imports)
            .adopt_hashed(&tmp, digest, size)
            .await
            .map_err(|e| {
                failed(SourceFailure::Local {
                    message: cas::chain(&e),
                })
            })?;
        inner
            .log
            .record_import(spec.memo_key()?, digest, size)
            .await?;
        Ok(Mirrored {
            digest,
            size,
            fetched: true,
        })
    }

    /// Mirrors one S3 source for a run: through the dispatcher (on a
    /// worker) when there is one, otherwise here.
    /// Retries a network fault or a lost worker after each of the retry
    /// pauses, recording every retry and a final failure (ARCHITECTURE.md
    /// §14.4).
    /// The first try is `queued`, if the orchestrator before this one left a
    /// copy of it on the queue.
    async fn mirror_for_run(
        &self,
        spec: IngestSpec,
        mut queued: Option<AttemptId>,
    ) -> Result<Mirrored> {
        if let Some(m) = self.mirrored_already(&spec).await? {
            return Ok(m);
        }
        let log = &self.inner.log;
        let mut attempt = 1u32;
        loop {
            // Each try is a fresh ingest job.
            let try_spec = IngestSpec {
                attempt: queued.take().unwrap_or_else(AttemptId::new),
                ..spec.clone()
            };
            let cause = match self.mirror_once(try_spec).await {
                Ok(m) => return Ok(m),
                Err(EngineError::SourceCopy { cause, .. }) => cause,
                Err(e) => return Err(e),
            };
            let pause = usize::try_from(attempt - 1)
                .ok()
                .and_then(|i| self.inner.retry_pauses.get(i))
                .filter(|_| cause.retryable());
            let Some(pause) = pause.copied() else {
                log.append(
                    spec.run_id,
                    Event::SourceFailed {
                        source: spec.source.clone(),
                        attempts: attempt,
                        cause: cause.clone(),
                    },
                )
                .await?;
                return Err(EngineError::SourceCopy {
                    input: spec.source.clone(),
                    cause,
                });
            };
            tracing::warn!(source = %spec.source, attempt, %cause, "retrying input copy");
            log.append(
                spec.run_id,
                Event::SourceRetried {
                    source: spec.source.clone(),
                    attempt,
                    cause,
                    retry_in_ms: u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
                },
            )
            .await?;
            tokio::time::sleep(pause).await;
            attempt += 1;
        }
    }

    /// One try at mirroring an S3 source: on a worker when there is a
    /// dispatcher, otherwise here.
    async fn mirror_once(&self, spec: IngestSpec) -> Result<Mirrored> {
        let Some(dispatcher) = &self.inner.dispatcher else {
            return self.mirror_remote(&spec).await;
        };
        let source = spec.source.clone();
        let token = self.inner.log.token(spec.run_id);
        let failed = |cause| {
            Err(EngineError::SourceCopy {
                input: source.clone(),
                cause,
            })
        };
        // A cancelled run stops waiting for it (`Dispatcher::give_up`). A
        // worker already copying finishes, which the next run can use.
        match dispatcher
            .dispatch(Job::Ingest(spec), token, CancellationToken::new())
            .await?
            .outcome
        {
            AttemptOutcome::Ingested {
                digest,
                size,
                fetched,
            } => Ok(Mirrored {
                digest,
                size,
                fetched,
            }),
            AttemptOutcome::IngestFailed { cause } => failed(cause),
            AttemptOutcome::Failed {
                reason: FailureReason::WorkerLost { claims },
                ..
            } => failed(SourceFailure::Lost {
                message: format!("the worker copying it was lost {claims} times"),
            }),
            AttemptOutcome::Failed {
                reason: FailureReason::MachineFault { fault, .. },
                ..
            } => failed(SourceFailure::Local {
                message: fault.message,
            }),
            AttemptOutcome::Failed { reason, .. } => failed(SourceFailure::Local {
                message: match reason {
                    FailureReason::Engine { message } => message,
                    other => format!("{other:?}"),
                },
            }),
            other => Err(EngineError::Queue(format!(
                "unexpected outcome for ingest job of {source}: {other:?}"
            ))),
        }
    }

    /// Takes back the copies of inputs that a run which is over still has
    /// queued. If that fails, a worker makes a copy nobody needs.
    async fn give_up_dispatched(&self, run: RunId) {
        if let Some(d) = &self.inner.dispatcher
            && let Err(e) = d.give_up(run, self.inner.log.token(run)).await
        {
            tracing::warn!(error = %e, "taking back a stopped run's queued copies failed");
        }
    }

    /// Mirrors a local source for a run, recording a failure.
    async fn mirror_local_for_run(
        &self,
        run_id: RunId,
        id: &SourceId,
        path: &Path,
        digest: Digest,
    ) -> Result<Mirrored> {
        let result = self.mirror_local(id, path, digest).await;
        if let Err(EngineError::SourceCopy { cause, .. }) = &result {
            self.inner
                .log
                .append(
                    run_id,
                    Event::SourceFailed {
                        source: id.clone(),
                        attempts: 1,
                        cause: cause.clone(),
                    },
                )
                .await?;
        }
        result
    }

    /// Copies an imported source into the run's own area and checks it
    /// (ARCHITECTURE.md §16.4), recording a copy that does not match. Not
    /// retried: the imported data itself is wrong.
    async fn copy_source_into_run(&self, run_id: RunId, id: &SourceId, m: Mirrored) -> Result<()> {
        let copied = self
            .inner
            .run_blobs(run_id)
            .copy_in(Scope::Imports, &m.digest)
            .await;
        let cause = match copied {
            Ok(_) => return Ok(()),
            Err(e @ cas::CasError::CopyMismatch { .. }) => SourceFailure::CopyMismatch {
                message: cas::chain(&e),
            },
            Err(e) => SourceFailure::Local {
                message: cas::chain(&e),
            },
        };
        self.inner
            .log
            .append(
                run_id,
                Event::SourceFailed {
                    source: id.clone(),
                    attempts: 1,
                    cause: cause.clone(),
                },
            )
            .await?;
        Err(EngineError::SourceCopy {
            input: id.clone(),
            cause,
        })
    }

    /// Loads and validates a manifest blob, from the old shared area or any
    /// area that falls back to it.
    pub async fn manifest(&self, digest: &Digest) -> Result<OutputManifest> {
        load_manifest(self.inner.blobs.as_ref(), digest).await
    }

    /// Loads and validates a manifest blob that `run` holds.
    pub async fn manifest_in(&self, run: RunId, digest: &Digest) -> Result<OutputManifest> {
        load_manifest(self.inner.run_blobs(run).as_ref(), digest).await
    }

    /// The store, bound to `run`'s own area.
    pub fn run_blobs(&self, run: RunId) -> Arc<dyn BlobStore> {
        self.inner.run_blobs(run)
    }

    /// The store, bound to the imported data.
    pub(crate) fn imports(&self) -> Arc<dyn BlobStore> {
        self.inner.blobs.scoped(Scope::Imports)
    }

    /// An area of the store that holds `digest`, for reading a file known
    /// only by its fingerprint: a run whose history names it as a result or
    /// an input, then the imported data, then the old shared area.
    pub async fn store_for(&self, digest: Digest) -> Result<Arc<dyn BlobStore>> {
        let log = &self.inner.log;
        let mut runs: Vec<RunId> = log
            .producers(digest)
            .await?
            .iter()
            .map(|e| e.run_id)
            .collect();
        runs.extend(log.runs_with_source(digest).await?);
        for run in runs {
            let store = self.inner.run_blobs(run);
            if store.has(&digest).await? {
                return Ok(store);
            }
        }
        let imports = self.inner.blobs.scoped(Scope::Imports);
        if imports.has(&digest).await? {
            return Ok(imports);
        }
        Ok(self.inner.blobs.clone())
    }

    /// Executes a plan: every step runs (ARCHITECTURE.md §16).
    pub async fn run(&self, lock: &Lockfile, cancel: CancellationToken) -> Result<RunReport> {
        self.run_reusing(lock, None, cancel).await
    }

    /// Checks a reuse plan before its run starts (ARCHITECTURE.md §16.5).
    pub(crate) async fn prepare_reuse(&self, lock: &Lockfile, plan: ReusePlan) -> Result<ReuseCtx> {
        let log = &self.inner.log;
        if plan.proposed_by.is_agent() && plan.approved_by.is_none() {
            return Err(EngineError::Reuse(format!(
                "this reuse plan was proposed by {} and needs a person's approval",
                plan.proposed_by
            )));
        }
        let from = plan.from_run;
        let events = log.run_events(from).await?;
        if !events
            .iter()
            .any(|e| matches!(e.event, Event::RunStarted { .. }))
        {
            return Err(EngineError::Reuse(format!("run {from} not found")));
        }
        let succeeded = events.iter().any(|e| {
            matches!(
                e.event,
                Event::RunFinished {
                    status: RunStatus::Succeeded,
                    ..
                }
            )
        });
        if plan.resume && succeeded {
            return Err(EngineError::Reuse(format!(
                "run {from} succeeded; --resume carries on from a run that failed, was \
                 cancelled or was lost, so use --reuse-from to reuse from it"
            )));
        }
        let flag = flag(&plan.select);
        for selector in plan.select.selectors() {
            // Which tasks a step planned while the run goes on will have is
            // not known yet, so any of its tasks may be named.
            let step = selector.0.split('[').next().unwrap_or_default();
            let mut later = lock.plan.later.iter().flat_map(|l| l.env.keys());
            if !later.any(|n| n.as_str() == step)
                && !lock.plan.steps.keys().any(|s| selector.matches(s))
            {
                return Err(EngineError::Reuse(format!(
                    "{flag} names {selector}, which is not a step in the plan"
                )));
            }
        }
        // A process-mode task's tools are not in its fingerprint (flag F6), so
        // it is reused only between runs on this machine without workers.
        let source_host = log.run_last_seen(from).await?.map(|s| s.host);
        let process_ok = source_host.as_deref() == Some(host_name().as_str())
            && !log.run_used_workers(from).await?
            && self.inner.dispatcher.is_none();
        Ok(ReuseCtx { plan, process_ok })
    }

    /// Executes a plan, reusing from the run `reuse` names each step that its
    /// selection allows and that is eligible (ARCHITECTURE.md §16.5). Every
    /// other step runs.
    pub async fn run_reusing(
        &self,
        lock: &Lockfile,
        reuse: Option<ReusePlan>,
        cancel: CancellationToken,
    ) -> Result<RunReport> {
        self.run_started(lock, reuse, cancel, Start::default())
            .await
    }

    /// Runs a plan with a run id chosen in advance and who started it
    /// (ARCHITECTURE.md §15). A run id already in the history is refused.
    pub async fn run_started(
        &self,
        lock: &Lockfile,
        reuse: Option<ReusePlan>,
        cancel: CancellationToken,
        start: Start,
    ) -> Result<RunReport> {
        let (this, _stopping) = self.outlasting(&cancel);
        this.run_patiently(lock, reuse, cancel, start).await
    }

    /// This engine for a run, which outlasts a database that is away unless
    /// `cancel` tells it to stop (ARCHITECTURE.md §10).
    pub(crate) fn outlasting(&self, cancel: &CancellationToken) -> (Self, AbortOnDrop) {
        let this = self.patient(cancel.clone());
        // Its steps may first wait for the queue's own connection; the time
        // it has left counts from now, not from when they have.
        let stopping = AbortOnDrop(tokio::spawn({
            let (log, cancel) = (this.inner.log.clone(), cancel.clone());
            async move {
                cancel.cancelled().await;
                log.told_to_stop();
            }
        }));
        (this, stopping)
    }

    /// The code of a plan's pipeline, and what a run of it counts as. Every
    /// run is of a pipeline in the catalogue (ARCHITECTURE.md §18).
    async fn numbering(
        &self,
        lock: &Lockfile,
    ) -> Result<(
        core_types::project::PipelineCode,
        core_types::project::RunKind,
    )> {
        let Some(pipeline) = &lock.pipeline else {
            return Err(EngineError::EventLog(EventLogError::Refused(
                "this plan names no pipeline; every run is of a pipeline in the catalogue".into(),
            )));
        };
        let Some(code) = self.inner.log.catalogue().code_of(pipeline).await? else {
            return Err(EngineError::EventLog(EventLogError::Refused(format!(
                "the pipeline {pipeline} is not in the catalogue; add it with \
                 `elrio pipelines new {pipeline}`"
            ))));
        };
        // A catalogue version is a run; anything else a draft.
        let version = lock.pipeline_version.as_ref();
        let kind = match version.and_then(|v| v.version.as_ref()) {
            Some(_) => core_types::project::RunKind::Run,
            None => core_types::project::RunKind::Draft,
        };
        Ok((code, kind))
    }

    /// Files a run that has just started, and gives it its title.
    async fn file_and_title(
        &self,
        run_id: RunId,
        kept: &Kept,
        file: bool,
        title: bool,
    ) -> Result<()> {
        use crate::eventlog::Filing;
        let log = &self.inner.log;
        let filing = match (kept.analysis, &kept.project) {
            (Some(a), _) => Some(Filing::Analysis(Some(a))),
            (None, Some(p)) => Some(Filing::Project(Some(p.clone()))),
            (None, None) => None,
        };
        if let Some(filing) = filing.filter(|_| file) {
            log.file_run(run_id, filing, kept.started_by.clone())
                .await?;
        }
        if let Some(title) = kept.title.as_ref().filter(|_| title) {
            log.title_run(run_id, Some(title), None).await?;
        }
        Ok(())
    }

    async fn run_patiently(
        &self,
        lock: &Lockfile,
        reuse: Option<ReusePlan>,
        cancel: CancellationToken,
        start: Start,
    ) -> Result<RunReport> {
        let inner = &self.inner;
        if let Some(id) = start.run_id
            && !inner.log.run_events(id).await?.is_empty()
        {
            return Err(EngineError::RunIdUsed(id));
        }
        // A run in a project that does not exist never starts.
        let (code, kind) = self.numbering(lock).await?;
        if let Some(project) = &start.project
            && !inner.log.projects().exists(project).await?
        {
            return Err(EngineError::EventLog(EventLogError::Refused(format!(
                "there is no project {project}; `elrio projects` lists them"
            ))));
        }
        if let Some(a) = start.analysis {
            if start.project.is_some() {
                return Err(EngineError::EventLog(EventLogError::Refused(
                    "a run in an analysis is in the analysis's project, so give an analysis or a project, not both".into(),
                )));
            }
            if inner.log.analyses().get(a).await?.is_none() {
                return Err(EngineError::EventLog(crate::analyses::missing(a)));
            }
        }
        if crate::builds::waits_for_images(lock) {
            return Err(EngineError::InvalidPlan(
                "it previews a launch whose images are not built yet; it cannot run".into(),
            ));
        }
        dag::topo_order(&lock.plan.steps).map_err(cycle)?;
        crate::made::Planner::new(&lock.plan)
            .map_err(|e| EngineError::InvalidPlan(e.to_string()))?;
        for (name, env) in lock.envs() {
            inner
                .executor
                .env_lock(env)
                .map_err(|source| EngineError::UnsupportedStep {
                    step: name.clone(),
                    executor: inner.executor.name().to_owned(),
                    source,
                })?;
        }
        let reuse = match reuse {
            Some(plan) => Some(Arc::new(self.prepare_reuse(lock, plan).await?)),
            None => None,
        };
        // The run that this one carries on from must not go on by itself.
        let resumed = reuse.as_ref().filter(|r| r.plan.resume);
        let resumed = resumed.map(|r| r.plan.from_run);
        if let Some(from) = resumed {
            self.may_resume(from).await?;
        }
        // Copying images takes minutes; a run cancelled meanwhile starts
        // only to be recorded as cancelled.
        tokio::select! {
            kept = self.keep_images(lock) => kept?,
            () = cancel.cancelled() => {}
        }
        // Recorded before any data moves, so the run shows in `elrio status`
        // while its sources are still being mirrored.
        let run_id = start.run_id.unwrap_or_else(RunId::new);
        // Alive before it is started, so that no reader sees a started run
        // that has never been seen alive, which would look lost.
        let kept = Kept::new(lock, &start);
        let held_for = start.held_for.unwrap_or(crate::takeover::HELD_FOR);
        let held = inner
            .dispatcher
            .as_ref()
            .and_then(|d| d.queue())
            .filter(|_| !held_for.is_zero())
            .map(|queue| (queue.name(), held_for, &kept));
        inner.log.begin_run(run_id, &host_name(), held).await?;
        if let Some((by, _)) = inner.log.waiting_launches().stopped(run_id).await? {
            return Err(EngineError::EventLog(EventLogError::Refused(format!(
                "the run was stopped by {by} before it started"
            ))));
        }
        if let Some(from) = resumed {
            self.end_wait(from).await?;
        }
        let this = self.in_charge(run_id, 1);
        let inner = &this.inner;
        // Until the run is in its analysis, where a move finds it.
        let still = match (start.analysis, &start.checked_for) {
            (Some(a), Some(project)) => {
                let analyses = inner.log.analyses();
                let still = analyses.hold_still().await?;
                let now = analyses.get(a).await?;
                if now.is_none_or(|now| now.project != *project) {
                    return Err(EngineError::EventLog(EventLogError::Refused(format!(
                        "analysis {a} was moved to another project while this run was starting: start it again"
                    ))));
                }
                Some(still)
            }
            _ => None,
        };
        inner
            .log
            .append(
                run_id,
                Event::RunStarted {
                    plan_hash: lock.plan_hash,
                    engine_version: core_types::VERSION.to_owned(),
                    executor: inner.executor.name().to_owned(),
                    bindings: lock.bindings.clone(),
                    reuse: reuse.as_ref().map(|r| r.plan.clone()),
                    pipeline: lock.pipeline.clone(),
                    samplesheets: lock.samplesheets.clone(),
                    started_by: start.started_by.clone(),
                    approved_by: start.approved_by,
                    pipeline_version: lock.pipeline_version.clone(),
                    results: lock.results.clone(),
                    settings: lock.settings_used(),
                    left_out: lock.left_out.clone(),
                },
            )
            .await?;
        let number = inner.log.number_run(run_id, &code, kind).await?;
        this.file_and_title(run_id, &kept, true, true).await?;
        drop(still);
        // Before anything else, so the next run records the last one's loss
        // even if it is short (ARCHITECTURE.md §1, invariant 6).
        if let Err(e) = this.record_lost_runs().await {
            tracing::warn!(error = %e, "recording lost runs failed");
        }
        let going = this.report_in(run_id, &cancel);
        this.orchestrate(lock, (run_id, number), reuse, Stood::default(), going)
            .await
    }

    /// Carries on `run`, which this orchestrator has just taken over, from
    /// where it stood (ARCHITECTURE.md §14.8).
    pub(crate) async fn carry_on(
        &self,
        run: RunId,
        kept: Kept,
        reuse: Option<ReusePlan>,
        stood: Stood,
        events: &[core_types::event::LoggedEvent],
        cancel: CancellationToken,
    ) -> Result<RunReport> {
        let going = self.report_in(run, &cancel);
        let log = &self.inner.log;
        // Before anything is started for a run that is to stop.
        if log.stop_asked(run).await? {
            going.cancel.cancel();
        }
        // The one before may have gone before it had said all of this.
        let number = events.iter().find_map(|e| match &e.event {
            Event::RunNumbered {
                pipeline,
                kind,
                number,
            } => Some(core_types::project::RunNumber {
                pipeline: pipeline.clone(),
                kind: *kind,
                number: *number,
            }),
            _ => None,
        });
        let number = match number {
            Some(number) => number,
            None => {
                let (code, kind) = self.numbering(&kept.lock).await?;
                log.number_run(run, &code, kind).await?
            }
        };
        let none = |is: fn(&Event) -> bool| !events.iter().any(|e| is(&e.event));
        let file = none(|e| matches!(e, Event::RunFiled { .. }));
        let title = none(|e| matches!(e, Event::RunTitled { .. }));
        self.file_and_title(run, &kept, file, title).await?;
        let process_ok = false; // Only runs with workers are taken over.
        let reuse = reuse.map(|plan| Arc::new(ReuseCtx { plan, process_ok }));
        self.orchestrate(&kept.lock, (run, number), reuse, stood, going)
            .await
    }

    /// What goes on beside a run's steps, until it is dropped: this
    /// orchestrator says that it is there, and looks whether the run is to
    /// stop.
    fn report_in(&self, run_id: RunId, told: &CancellationToken) -> Going {
        let inner = &self.inner;
        // The run's own failure also cancels its steps, and still waits to
        // be recorded, so it cancels a token of its own.
        let cancel = told.child_token();
        let replaced = CancellationToken::new();
        // Liveness for `elrio status` and the queue. Every minute it also
        // saves logs that a crashed orchestrator left in the live tables
        // (ARCHITECTURE.md §14.3).
        let alive = AbortOnDrop(tokio::spawn({
            let (this, replaced) = (self.clone(), replaced.clone());
            async move {
                let host = host_name();
                if let Err(e) = this.sweep_leftover_logs().await {
                    tracing::warn!(error = %e, "saving leftover logs failed");
                }
                let mut last_sweep = std::time::Instant::now();
                loop {
                    tokio::time::sleep(RUN_HEARTBEAT).await;
                    match this.inner.log.run_alive(run_id, &host).await {
                        Ok(()) => {}
                        Err(EventLogError::Replaced) => return replaced.cancel(),
                        Err(e) => tracing::warn!(error = %e, "run liveness update failed"),
                    }
                    if last_sweep.elapsed() >= SWEEP_INTERVAL {
                        last_sweep = std::time::Instant::now();
                        this.after_crashes().await;
                    }
                }
            }
        }));

        // Someone may ask for it to stop, on its page or through an agent
        // (ARCHITECTURE.md §15.2): then it ends as Ctrl-C ends it.
        let stop_asked = AbortOnDrop(tokio::spawn({
            let (log, cancel) = (inner.log.clone(), cancel.clone());
            async move {
                loop {
                    match log.stop_asked(run_id).await {
                        Ok(true) => return cancel.cancel(),
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(error = %e, "could not see whether to stop");
                        }
                    }
                    tokio::time::sleep(LOOK_FOR_STOP).await;
                }
            }
        }));

        // Whoever runs it pressed Ctrl-C, so if this does not get to end it,
        // nobody is to carry it on.
        let let_go = AbortOnDrop(tokio::spawn({
            let (log, told) = (inner.log.clone(), told.clone());
            async move {
                told.cancelled().await;
                if let Err(e) = log.let_go(run_id).await {
                    tracing::warn!(error = %e, "could not say that the run is to stop");
                }
            }
        }));
        Going {
            cancel,
            replaced,
            _beside: [alive, stop_asked, let_go],
        }
    }

    /// Runs the steps of a run that has started, from where it stood, to its
    /// end.
    async fn orchestrate(
        &self,
        lock: &Lockfile,
        (run_id, number): (RunId, core_types::project::RunNumber),
        reuse: Option<Arc<ReuseCtx>>,
        stood: Stood,
        going: Going,
    ) -> Result<RunReport> {
        let inner = &self.inner;
        let cancel = &going.cancel;
        let plan = &lock.plan;
        // Both grow as tables are made (ARCHITECTURE.md §4.5).
        let mut order = dag::topo_order(&plan.steps).map_err(cycle)?;
        let mut steps = plan.steps.clone();
        let planner = crate::made::Planner::new(plan)
            .map_err(|e| EngineError::InvalidPlan(e.to_string()))?
            .map(Arc::new);
        let mut waiting = planner.as_ref().map(|p| p.waiting()).unwrap_or_default();
        // The run's own area of the store (ARCHITECTURE.md §16.3).
        let blobs = inner.run_blobs(run_id);

        // Sources are mirrored alongside the steps, not before them: a step
        // starts as soon as its own sources are in the store.
        let mut sources: BTreeMap<SourceId, (Digest, u64)> = stood.sources;
        // The failed ones stay in `mirroring`, so that they are not tried again.
        let mut failed_inputs: BTreeMap<SourceId, SourceFailure> = stood.failed_inputs;
        let mut mirroring: BTreeSet<SourceId> = failed_inputs.keys().cloned().collect();
        let mut done: BTreeMap<StepId, Done> = BTreeMap::new();
        let mut running: BTreeSet<StepId> = BTreeSet::new();
        let mut tasks: JoinSet<Finished> = JoinSet::new();
        // Whether the run stopped waiting for the copy of an input.
        let mut given_up = !stood.copies.is_empty();
        // Workers count their own machines' memory (ARCHITECTURE.md §14.3).
        let mut memory = match inner.dispatcher {
            None => {
                let machine = tokio::task::spawn_blocking(crate::fit::machine_memory_mb)
                    .await
                    .map_err(|e| EngineError::Join(e.to_string()))?;
                Some(MemoryBudget::new(machine))
            }
            Some(_) => None,
        };
        let mirror = |id: &SourceId, tasks: &mut JoinSet<Finished>| -> Result<()> {
            let job = self.source_job(lock, id)?;
            let queued = stood.copies.get(id).copied();
            let (this, id, cancel) = (self.clone(), id.clone(), cancel.clone());
            tasks.spawn(async move {
                let copy = async {
                    let imported = match job {
                        SourceJob::Local { path, digest } => {
                            this.mirror_local_for_run(run_id, &id, &path, digest).await
                        }
                        SourceJob::Remote(spec) => {
                            let spec = IngestSpec { run_id, ..spec };
                            this.mirror_for_run(spec, queued).await
                        }
                    };
                    // Then the run's own checked copy of it.
                    let m = imported?;
                    this.copy_source_into_run(run_id, &id, m).await.map(|()| m)
                };
                // An input can take hours to copy, and is no use to a run
                // that is over.
                let result = tokio::select! {
                    result = copy => Some(result),
                    () = cancel.cancelled() => None,
                };
                result.map_or(Finished::GivenUp, |r| Finished::Source(id, r))
            });
            Ok(())
        };
        // One step, ready to run or to be waited for.
        let prepare = async |name: &StepId,
                             step: &ResolvedStep,
                             resources: Resources,
                             sources: &BTreeMap<SourceId, (Digest, u64)>,
                             done: &BTreeMap<StepId, Done>,
                             under_way: Option<UnderWay>| {
            let (identity, input_sizes) = identity_for(
                inner.executor.as_ref(),
                blobs.as_ref(),
                sources,
                name,
                step,
                done,
            )
            .await?;
            Ok::<_, EngineError>(TaskCtx {
                inner: self.inner.clone(),
                blobs: blobs.clone(),
                reuse: reuse.clone(),
                run_id,
                name: name.clone(),
                env: step.env.clone(),
                kind: step.kind,
                identity,
                resources,
                input_sizes,
                image_ref: Lockfile::for_task(&lock.image_refs, name).cloned(),
                planner: planner.clone().filter(|p| p.has_tables(name)),
                cancel: cancel.clone(),
                usage: tokio::sync::watch::Sender::new(Reading::default()),
                nth_try: 1,
                keep_failed: FAILED_FOLDERS_KEPT,
                under_way,
            })
        };
        let attend = |ctx: TaskCtx, tasks: &mut JoinSet<Finished>| {
            tasks.spawn(async move {
                let name = ctx.name.clone();
                let result = async {
                    let task_hash = ctx.identity.task_hash()?;
                    let d = ctx.run().await?;
                    Ok(Done {
                        task_hash: Some(task_hash),
                        ..d
                    })
                };
                Finished::Step(name, result.await)
            });
        };
        let resources_of = |name: &StepId| -> Resources {
            Lockfile::for_task(&lock.resources, name)
                .cloned()
                .unwrap_or_default()
        };

        // Where the run stood, if another orchestrator had it before: the
        // steps that had ended, with what was planned from their tables, and
        // then those that were under way, which are waited for even if the
        // run is to stop (ARCHITECTURE.md §14.8).
        let made = stood.ended.iter().filter_map(|(_, e)| e.state.manifest());
        let made: BTreeSet<Digest> = made.collect();
        let manifests: BTreeMap<Digest, OutputManifest> = futures::stream::iter(made)
            .map(async |m| Ok::<_, EngineError>((m, load_manifest(blobs.as_ref(), &m).await?)))
            .buffer_unordered(MANIFESTS_AT_ONCE)
            .try_collect()
            .await?;
        for (name, ended) in stood.ended {
            let manifest = ended.state.manifest().and_then(|m| manifests.get(&m));
            if let (Some(planner), Some(m)) = (&planner, manifest)
                && planner.has_tables(&name)
            {
                let planned = planner.plan(blobs.as_ref(), &name, m).await?;
                let planned = planned.map_err(EngineError::NotSaved)?;
                if !stood.planned.contains(&name) {
                    inner.log.append(run_id, planned).await?;
                }
                if let Some(stretch) = planner.take(&name).await {
                    add_planned(stretch, &mut order, &mut steps, &mut waiting)?;
                }
            }
            let unplanned = |n: &Name| !steps.contains_key(&name) && n.as_str() == name.as_str();
            waiting.retain(|n, _| !unplanned(n));
            let mut decision = ended.decision;
            if let (None, Some(m), Some(step)) = (&decision, manifest, steps.get(&name))
                && step.kind == StepKind::Decision
            {
                let hash = m.task_hash;
                decision = Some(
                    record_decision(&inner.log, blobs.as_ref(), run_id, &name, hash, m).await?,
                );
            }
            let was = Done {
                failure: ended.failure.map(|reason| Failure {
                    reason,
                    scratch: None,
                    stderr_tail: None,
                }),
                task_hash: ended.task_hash,
                executed: !matches!(ended.state, TaskState::Reused { .. } | TaskState::Skipped),
                state: ended.state,
                manifest: manifest.cloned(),
                decision,
            };
            done.insert(name, was);
        }
        for (name, under_way) in stood.under_way {
            let step = steps.get(&name).ok_or_else(|| {
                EngineError::InvalidPlan(format!("the history starts {name}, which is not in it"))
            })?;
            let resources = resources_of(&name);
            let ctx = prepare(&name, step, resources, &sources, &done, Some(under_way)).await?;
            running.insert(name);
            attend(ctx, &mut tasks);
        }

        loop {
            if !cancel.is_cancelled() {
                for name in &order {
                    if done.contains_key(name) || running.contains(name) {
                        continue;
                    }
                    let step = &steps[name];
                    // Steps in plan order ask for their sources, so the first
                    // steps' inputs are mirrored first.
                    let needed = step_sources(step);
                    for id in &needed {
                        if tasks.len() < inner.parallelism
                            && !sources.contains_key(*id)
                            && mirroring.insert((*id).clone())
                        {
                            mirror(id, &mut tasks)?;
                        }
                    }
                    if tasks.len() >= inner.parallelism {
                        continue;
                    }
                    let deps = dag::dependencies(step);
                    if !deps.iter().all(|d| done.contains_key(d)) {
                        continue;
                    }
                    if let Some(reason) = skip_reason(step, &done, &failed_inputs) {
                        let (t, e) = Task::new(name.clone()).skip(reason);
                        inner.log.append(run_id, e).await?;
                        done.insert(name.clone(), Done::skipped((&t).into()));
                        continue;
                    }
                    if !needed.iter().all(|id| sources.contains_key(*id)) {
                        continue;
                    }
                    let resources = resources_of(name);
                    if let Some(memory) = &mut memory
                        && !memory.take(
                            name,
                            resources.memory_mb,
                            inner.executor.memory_mb(&step.env),
                        )
                    {
                        // A later step may ask for less.
                        continue;
                    }
                    let ctx = prepare(name, step, resources, &sources, &done, None).await?;
                    running.insert(name.clone());
                    attend(ctx, &mut tasks);
                }
                // A step that waits for a table that will never be made has
                // no tasks to name, so the history skips it by its name. It
                // may be the one that would have made another table.
                while let Some((name, reason)) = waiting.iter().find_map(|(name, makers)| {
                    let why = makers.iter().find_map(|m| not_made(m, &done))?;
                    Some((name.clone(), why))
                }) {
                    waiting.remove(&name);
                    let name = StepId::from(name);
                    let (t, e) = Task::new(name.clone()).skip_unplanned(reason);
                    inner.log.append(run_id, e).await?;
                    done.insert(name, Done::skipped((&t).into()));
                }
                // Every source is mirrored, even one no step ends up using.
                for id in plan.sources.keys() {
                    if tasks.len() < inner.parallelism
                        && !sources.contains_key(id)
                        && mirroring.insert(id.clone())
                    {
                        mirror(id, &mut tasks)?;
                    }
                }
            }
            // Dropping the steps leaves them to whoever is in charge now.
            let joined = tokio::select! {
                joined = tasks.join_next() => joined,
                () = going.replaced.cancelled() => {
                    return Err(EventLogError::Replaced.into());
                }
            };
            let Some(joined) = joined else {
                break;
            };
            let finished = joined.map_err(|e| EngineError::Join(e.to_string()))?;
            let failed = match finished {
                Finished::Source(id, Ok(m)) => {
                    inner
                        .log
                        .append(
                            run_id,
                            Event::SourceMirrored {
                                source: id.clone(),
                                digest: m.digest,
                                size: m.size,
                                fetched: m.fetched,
                                copied: true,
                            },
                        )
                        .await?;
                    mirroring.remove(&id);
                    sources.insert(id, (m.digest, m.size));
                    None
                }
                Finished::GivenUp => {
                    given_up = true;
                    None
                }
                Finished::Step(name, Ok(d)) => {
                    running.remove(&name);
                    if let Some(memory) = &mut memory {
                        memory.give_back(&name);
                    }
                    if let Some(planner) = &planner
                        && let Some(stretch) = planner.take(&name).await
                    {
                        // Too late to refuse it, as for a samplesheet's row.
                        if let Some(reuse) = &reuse {
                            for selector in stretch.unmatched(&reuse.plan.select) {
                                tracing::warn!(
                                    "{} names {selector}, but the table that {name} made has no such row",
                                    flag(&reuse.plan.select)
                                );
                            }
                        }
                        add_planned(stretch, &mut order, &mut steps, &mut waiting)?;
                    }
                    done.insert(name, d);
                    None
                }
                // Its cause is in the history already. Like a failed step, it
                // stops only what needs it.
                Finished::Source(id, Err(EngineError::SourceCopy { cause, .. })) => {
                    failed_inputs.insert(id, cause);
                    None
                }
                Finished::Source(_, Err(e)) => Some((e, None)),
                Finished::Step(name, Err(e)) => Some((e, Some(name))),
            };
            if let Some((e, step)) = failed {
                if e.is_replaced() {
                    return Err(e);
                }
                cancel.cancel();
                while let Some(ended) = tasks.join_next().await {
                    given_up |= matches!(ended, Ok(Finished::GivenUp));
                }
                if given_up {
                    self.give_up_dispatched(run_id).await;
                }
                inner
                    .log
                    .append(
                        run_id,
                        Event::RunFinished {
                            status: RunStatus::Failed,
                            reason: Some(run_failure(&e, step.as_ref())),
                        },
                    )
                    .await?;
                self.after_run_ended().await;
                return Err(e);
            }
        }

        if given_up {
            self.give_up_dispatched(run_id).await;
        }
        let status = if cancel.is_cancelled() {
            RunStatus::Cancelled
        } else if failed_inputs.is_empty()
            && waiting.is_empty()
            && steps.keys().all(|s| done.contains_key(s))
            && done
                .values()
                .all(|d| !matches!(d.state, TaskState::Failed | TaskState::Cancelled))
        {
            RunStatus::Succeeded
        } else {
            RunStatus::Failed
        };
        let reason = (status == RunStatus::Failed).then(|| {
            let steps = done
                .iter()
                .filter(|(_, d)| matches!(d.state, TaskState::Failed))
                .map(|(name, _)| name.clone())
                .collect();
            why_failed(steps, &failed_inputs)
        });
        inner
            .log
            .append(run_id, Event::RunFinished { status, reason })
            .await?;
        self.after_run_ended().await;

        let named: BTreeSet<StepId> = steps
            .into_keys()
            .chain(done.keys().cloned())
            .chain(waiting.into_keys().map(StepId::from))
            .collect();
        let steps = named
            .into_iter()
            .map(|name| {
                let report = match done.get(&name) {
                    Some(d) => StepReport {
                        state: state_label(&d.state),
                        executed: d.executed,
                        reused_from: match d.state {
                            TaskState::Reused { from_run, .. } => from_run,
                            _ => None,
                        },
                        task_hash: d.task_hash,
                        manifest: d.state.manifest(),
                        outputs: d
                            .manifest
                            .as_ref()
                            .map(|m| {
                                m.outputs
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.digest))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        decision: d.decision.clone(),
                        // Later failures may have replaced its folder.
                        failure: d.failure.clone().map(|f| Failure {
                            scratch: f.scratch.filter(|dir| Path::new(dir).exists()),
                            ..f
                        }),
                    },
                    None => StepReport {
                        state: "not_run",
                        executed: false,
                        reused_from: None,
                        task_hash: None,
                        manifest: None,
                        outputs: BTreeMap::new(),
                        decision: None,
                        failure: None,
                    },
                };
                (name, report)
            })
            .collect();
        Ok(RunReport {
            run_id,
            number,
            plan_hash: lock.plan_hash,
            status,
            failed_inputs,
            steps,
        })
    }
}

/// How often a running orchestrator records that it is alive.
pub const RUN_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(10);
/// A run whose orchestrator has not been seen for this long is lost.
pub const RUN_LOST_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How often a running orchestrator looks whether someone asked for its run
/// to stop.
pub const LOOK_FOR_STOP: std::time::Duration = std::time::Duration::from_secs(1);

/// How often a running orchestrator saves logs left behind by crashes.
const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// How many manifests a takeover reads at once.
const MANIFESTS_AT_ONCE: usize = 16;

fn cycle(c: Vec<StepId>) -> EngineError {
    EngineError::InvalidPlan(format!("cycle: {c:?}"))
}

/// Adds steps planned from a table to a run.
fn add_planned(
    stretch: crate::made::Stretch,
    order: &mut Vec<StepId>,
    steps: &mut BTreeMap<StepId, ResolvedStep>,
    waiting: &mut BTreeMap<Name, BTreeSet<StepId>>,
) -> Result<()> {
    let more = dag::order_after(&stretch.steps, |s| steps.contains_key(s)).map_err(cycle)?;
    order.extend(more);
    steps.extend(stretch.steps);
    waiting.retain(|n, _| !stretch.tasks.contains_key(n));
    Ok(())
}

/// What goes on beside a run's steps ([`Engine::report_in`]).
struct Going {
    /// Stops the run's steps.
    cancel: CancellationToken,
    /// Another orchestrator is in charge (ARCHITECTURE.md §14.8).
    replaced: CancellationToken,
    _beside: [AbortOnDrop; 3],
}

/// Aborts a background task when dropped.
pub(crate) struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// This machine's name, for liveness records (never hashed).
pub(crate) fn host_name() -> String {
    nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "unknown".into())
}

/// The sources a step reads directly.
fn step_sources(step: &ResolvedStep) -> Vec<&SourceId> {
    let mut out: Vec<&SourceId> = step
        .inputs
        .values()
        .flat_map(|i| &i.items)
        .filter_map(|item| match &item.from {
            PlanRef::Source(s) => Some(s),
            PlanRef::StepOutput { .. } => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What finished in a run's join set. Short-lived and few, so the size
/// difference between variants does not matter.
#[allow(clippy::large_enum_variant)]
enum Finished {
    Source(SourceId, Result<Mirrored>),
    /// A source whose copy stopped because the run was cancelled.
    GivenUp,
    Step(StepId, Result<Done>),
}

/// How to mirror one source.
enum SourceJob {
    /// A file on this machine, pinned by content.
    Local { path: PathBuf, digest: Digest },
    /// An S3 object, pinned by ETag and size.
    Remote(IngestSpec),
}

/// A source in the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mirrored {
    pub digest: Digest,
    pub size: u64,
    /// True if it was copied now; false if the store already had it.
    pub fetched: bool,
}

pub fn state_label(s: &TaskState) -> &'static str {
    match s {
        TaskState::Pending => "pending",
        TaskState::Ready { .. } => "ready",
        TaskState::Running { .. } => "running",
        TaskState::Succeeded { .. } => "succeeded",
        TaskState::Committed { .. } => "committed",
        TaskState::Reused { .. } => "reused",
        TaskState::Failed => "failed",
        TaskState::Skipped => "skipped",
        TaskState::Cancelled => "cancelled",
    }
}

fn skip_reason(
    step: &ResolvedStep,
    done: &BTreeMap<StepId, Done>,
    failed_inputs: &BTreeMap<SourceId, SourceFailure>,
) -> Option<SkipReason> {
    for dep in dag::dependencies(step) {
        match done.get(&dep).map(|d| &d.state) {
            Some(TaskState::Failed | TaskState::Cancelled) => {
                return Some(SkipReason::UpstreamFailed { upstream: dep });
            }
            Some(TaskState::Skipped) => return Some(SkipReason::UpstreamSkipped { upstream: dep }),
            _ => {}
        }
    }
    if let Some(gate) = &step.when {
        let recorded = done
            .get(&gate.decision)
            .and_then(|d| d.decision.clone())
            .unwrap_or_default();
        if recorded != gate.equals {
            return Some(SkipReason::DecisionGate {
                decision: gate.decision.clone(),
                recorded,
            });
        }
    }
    step_sources(step)
        .into_iter()
        .find(|id| failed_inputs.contains_key(*id))
        .map(|id| SkipReason::InputFailed { source: id.clone() })
}

/// The flag that names the steps of a selection.
pub(crate) fn flag(select: &core_types::reuse::Selection) -> &'static str {
    match select {
        core_types::reuse::Selection::Only(_) => "--reuse-only",
        _ => "--rerun",
    }
}

/// Why the tables of `maker` will never be there, if they will not.
fn not_made(maker: &StepId, done: &BTreeMap<StepId, Done>) -> Option<SkipReason> {
    let upstream = maker.clone();
    match done.get(maker)?.state {
        TaskState::Failed | TaskState::Cancelled => Some(SkipReason::UpstreamFailed { upstream }),
        TaskState::Skipped => Some(SkipReason::UpstreamSkipped { upstream }),
        _ => None,
    }
}

pub(crate) async fn identity_for(
    executor: &dyn Executor,
    blobs: &dyn BlobStore,
    sources: &BTreeMap<SourceId, (Digest, u64)>,
    name: &StepId,
    step: &ResolvedStep,
    done: &BTreeMap<StepId, Done>,
) -> Result<(TaskIdentity, BTreeMap<Digest, u64>)> {
    let env_lock = executor
        .env_lock(&step.env)
        .map_err(|source| EngineError::UnsupportedStep {
            step: name.clone(),
            executor: executor.name().to_owned(),
            source,
        })?;
    let mut inputs = BTreeMap::new();
    let mut sizes = BTreeMap::new();
    for (input, ri) in &step.inputs {
        let mut items = Vec::with_capacity(ri.items.len());
        for item in &ri.items {
            let (digest, kind, size) = match &item.from {
                PlanRef::Source(s) => {
                    let (digest, size) = sources
                        .get(s)
                        .ok_or_else(|| EngineError::InvalidPlan(format!("unknown source {s}")))?;
                    (*digest, OutputKind::File, *size)
                }
                PlanRef::StepOutput {
                    step: up,
                    output,
                    path,
                } => {
                    let entry = done
                        .get(up)
                        .and_then(|d| d.manifest.as_ref())
                        .and_then(|m| m.outputs.get(output))
                        .ok_or_else(|| {
                            EngineError::InvalidPlan(format!("{up}.{output} is not available"))
                        })?;
                    match path {
                        None => (entry.digest, entry.kind, entry.size),
                        Some(p) => {
                            lookup_in_tree(blobs, entry.digest, p)
                                .await?
                                .ok_or_else(|| EngineError::MissingPath {
                                    step: up.clone(),
                                    output: output.clone(),
                                    path: p.clone(),
                                })?
                        }
                    }
                }
            };
            sizes.insert(digest, size);
            items.push(IdentityItem {
                digest,
                kind,
                stage_as: item.stage_as.clone(),
            });
        }
        inputs.insert(
            input.clone(),
            IdentityInput {
                list: ri.list,
                items,
            },
        );
    }
    let identity = TaskIdentity {
        scheme: IDENTITY_SCHEME,
        env_lock,
        command: step.command.clone(),
        inputs,
        params: step.params.clone(),
        outputs: step.outputs.clone(),
    };
    Ok((identity, sizes))
}

/// Finds `path` inside a directory output by walking its Tree blobs.
async fn lookup_in_tree(
    blobs: &dyn BlobStore,
    root: Digest,
    path: &core_types::RelPath,
) -> Result<Option<(Digest, OutputKind, u64)>> {
    let mut current = (root, OutputKind::Dir, 0);
    for component in path.as_str().split('/') {
        if current.1 != OutputKind::Dir {
            return Ok(None);
        }
        let tree = cas::tree::read_tree(blobs, &current.0).await?;
        match tree.entries.into_iter().find(|e| e.name == component) {
            Some(e) => current = (e.digest, e.kind, e.size),
            None => return Ok(None),
        }
    }
    Ok(Some(current))
}

/// A run's reuse plan, checked (ARCHITECTURE.md §16.5).
#[derive(Debug)]
pub(crate) struct ReuseCtx {
    pub(crate) plan: ReusePlan,
    /// Whether a process-mode task may be reused: both runs ran on this
    /// machine without workers.
    pub(crate) process_ok: bool,
}

/// Loads and validates a manifest blob from `blobs`.
pub(crate) async fn load_manifest(
    blobs: &dyn BlobStore,
    digest: &Digest,
) -> Result<OutputManifest> {
    let bytes = blobs.read_verified(digest).await?;
    serde_json::from_slice(&bytes).map_err(|e| EngineError::InvalidManifest {
        digest: *digest,
        message: e.to_string(),
    })
}

impl Inner {
    /// The store, bound to `run`'s own area.
    pub(crate) fn run_blobs(&self, run: RunId) -> Arc<dyn BlobStore> {
        self.blobs.scoped(Scope::Run(run))
    }

    fn clone_parts(&self) -> Self {
        Self {
            local_cache: self.local_cache.clone(),
            dispatcher: self.dispatcher.clone(),
            remote_sources: self.remote_sources.clone(),
            blobs: self.blobs.clone(),
            logs: self.logs.clone(),
            images: self.images.clone(),
            log: self.log.clone(),
            live: self.live.clone(),
            executor: self.executor.clone(),
            scratch: self.scratch.clone(),
            parallelism: self.parallelism,
            reading_interval: self.reading_interval,
            ship_interval: self.ship_interval,
            sweeping: self.sweeping.clone(),
            retry_pauses: self.retry_pauses.clone(),
            specs: self.specs.clone(),
            watch: self.watch.clone(),
            watched_for: self.watched_for,
        }
    }
}

pub(crate) enum Executed {
    Ok,
    Failed(FailureReason),
    Cancelled,
}

pub(crate) struct TaskCtx {
    pub(crate) inner: Arc<Inner>,
    /// The run's own area of the store.
    pub(crate) blobs: Arc<dyn BlobStore>,
    /// The run's reuse plan, if it has one. Workers never reuse.
    pub(crate) reuse: Option<Arc<ReuseCtx>>,
    pub(crate) run_id: RunId,
    pub(crate) name: StepId,
    pub(crate) env: ResolvedEnv,
    pub(crate) kind: StepKind,
    pub(crate) identity: TaskIdentity,
    pub(crate) resources: Resources,
    pub(crate) input_sizes: BTreeMap<Digest, u64>,
    /// Where workers can pull a container image they lack (not hashed).
    pub(crate) image_ref: Option<String>,
    pub(crate) cancel: CancellationToken,
    /// Plans the steps that wait for a table, if this step makes one.
    /// Workers don't: the orchestrator reads the table.
    pub(crate) planner: Option<Arc<crate::made::Planner>>,
    /// Where the executor sends its readings (ARCHITECTURE.md §6.4). A
    /// worker watches it to put the latest one on its heartbeats.
    pub(crate) usage: tokio::sync::watch::Sender<Reading>,
    /// Which try of the attempt this is, from 1: more than 1 only after
    /// another worker was lost or handed it back.
    pub(crate) nth_try: u32,
    /// How many failed steps' folders to leave on this machine.
    pub(crate) keep_failed: usize,
    /// How far the orchestrator before this one got with it, if it did.
    pub(crate) under_way: Option<UnderWay>,
}

/// Why a step's folder is not ready.
pub(crate) enum NotStaged {
    Failed(FailureReason),
    Cancelled,
}

impl TaskCtx {
    async fn emit(&self, e: Event) -> Result<()> {
        self.inner.log.append(self.run_id, e).await?;
        Ok(())
    }

    async fn run(mut self) -> Result<Done> {
        let task_hash = self.identity.task_hash()?;
        let before = self.under_way.take();
        if before.as_ref().is_some_and(|b| b.task_hash != task_hash) {
            return Err(EngineError::InvalidPlan(
                "its fingerprint is not the one in the run's history".into(),
            ));
        }
        // Already started: wait for that attempt. It goes on the queue if it
        // never got there.
        if let Some((attempt, before)) = before.as_ref().and_then(|b| Some((b.attempt?, b))) {
            let t = Task::running_already(self.name.clone(), task_hash, attempt);
            return self.attend(t, task_hash, attempt, before).await;
        }
        let t = match before {
            Some(_) => Task::ready_already(self.name.clone(), task_hash),
            None => {
                let (t, e) = Task::new(self.name.clone()).ready(task_hash);
                self.emit(e).await?;
                t
            }
        };

        // Reused only when the run's plan allows it and the named run has a
        // result for exactly this fingerprint (ARCHITECTURE.md §16.5).
        if let Some(reuse) = self.reuse.clone()
            && reuse.plan.select.allows(&self.name)
            && let Some(source) = self
                .inner
                .log
                .run_result(reuse.plan.from_run, task_hash)
                .await?
        {
            let from_run = reuse.plan.from_run;
            let copied = match self.copy_result_in(&reuse, source).await {
                Ok((manifest, blobs)) => match self.plan_from(&manifest).await {
                    Ok(Ok(planned)) => Ok((manifest, blobs, planned)),
                    Ok(Err(reason)) => Err(reason.to_string()),
                    Err(e) => Err(cas::chain(&e)),
                },
                Err(reason) => Err(reason),
            };
            match copied {
                Ok((manifest, blobs, planned)) => {
                    let (t, e) = t.reuse(source, from_run, blobs);
                    self.emit(e).await?;
                    if let Some(planned) = planned {
                        self.emit(planned).await?;
                    }
                    let decision = self.record_decision(&task_hash, &manifest).await?;
                    return Ok(Done {
                        failure: None,
                        task_hash: None,
                        state: (&t).into(),
                        manifest: Some(manifest),
                        executed: false,
                        decision,
                    });
                }
                Err(reason) => {
                    self.emit(Event::ReuseRefused {
                        step: self.name.clone(),
                        task_hash,
                        from_run,
                        reason,
                    })
                    .await?;
                }
            }
        }

        let attempt = AttemptId::new();
        let (t, e) = t.start(attempt);
        self.emit(e).await?;
        self.attend(t, task_hash, attempt, &UnderWay::new(task_hash))
            .await
    }

    /// Has a started attempt run, here or on a worker, and records how it
    /// ended, besides what the history holds of it already.
    async fn attend(
        &self,
        t: Task<Running>,
        task_hash: Digest,
        attempt: AttemptId,
        before: &UnderWay,
    ) -> Result<Done> {
        let attempted = match &self.inner.dispatcher {
            None => Ok(self.attempt(attempt, task_hash).await),
            Some(d) => {
                d.dispatch(
                    Job::Task(self.task_spec(attempt, task_hash)),
                    self.inner.log.token(self.run_id),
                    self.cancel.clone(),
                )
                .await
            }
        };
        let attempted = match attempted {
            Ok(a) => a,
            Err(e) if e.is_replaced() => return Err(e),
            Err(e) => {
                // elrio's own error still ends the attempt, with its reason
                // (ARCHITECTURE.md §1, invariant 6); then the run stops.
                let (_, ended) = t.fail(FailureReason::Engine {
                    message: cas::chain(&e),
                });
                if let Err(saving) = self.record_logs(task_hash, attempt, None, before).await {
                    tracing::warn!(error = %saving, "saving logs of a failed attempt failed");
                }
                self.emit(ended).await?;
                return Err(e);
            }
        };
        let done = self
            .finish(t, task_hash, attempt, attempted, before)
            .await?;
        // Steps that run here would all end the same way, after hours of
        // work, so the run stops. With workers, each may have its own fault.
        match &done.failure {
            Some(Failure {
                reason: reason @ FailureReason::MachineFault { fault, .. },
                ..
            }) if self.inner.dispatcher.is_none() && fault.doing == Doing::SavingResults => {
                Err(EngineError::NotSaved(reason.clone()))
            }
            _ => Ok(done),
        }
    }

    /// Copies a result from the reuse plan's run into this run and checks
    /// it: the manifest, and every file and folder it names. Returns the
    /// manifest and the blobs copied besides it, or why it cannot be reused.
    async fn copy_result_in(
        &self,
        reuse: &ReuseCtx,
        manifest: Digest,
    ) -> Result<(OutputManifest, Vec<Digest>), String> {
        if !self.identity.env_lock.hermetic && !reuse.process_ok {
            return Err(
                "process mode: its tools are not part of its fingerprint, so it is \
                        reused only from a run on this machine without workers"
                    .into(),
            );
        }
        let from = Scope::Run(reuse.plan.from_run);
        let why = |e: cas::CasError| match e {
            cas::CasError::NotFound(d) => format!("its file {d} can no longer be read"),
            cas::CasError::CopyMismatch { .. } => {
                format!("its reused copy did not match: {}", cas::chain(&e))
            }
            other => cas::chain(&other),
        };
        self.blobs.copy_in(from, &manifest).await.map_err(why)?;
        let m = load_manifest(self.blobs.as_ref(), &manifest)
            .await
            .map_err(|e| cas::chain(&e))?;
        let mut blobs = Vec::new();
        for entry in m.outputs.values() {
            let mut pending = vec![(entry.digest, entry.kind)];
            while let Some((digest, kind)) = pending.pop() {
                self.blobs.copy_in(from, &digest).await.map_err(why)?;
                blobs.push(digest);
                if kind == OutputKind::Dir {
                    let tree = cas::tree::read_tree(self.blobs.as_ref(), &digest)
                        .await
                        .map_err(why)?;
                    pending.extend(tree.entries.iter().map(|e| (e.digest, e.kind)));
                }
            }
        }
        Ok((m, blobs))
    }

    /// Plans the steps that wait for this step's tables, before its result
    /// is recorded (ARCHITECTURE.md §4.5). Returns the event to record after
    /// it, if it makes tables. The inner error is the step's fault: a table
    /// that no step can run over.
    async fn plan_from(
        &self,
        manifest: &OutputManifest,
    ) -> Result<Result<Option<Event>, FailureReason>, cas::CasError> {
        let Some(planner) = &self.planner else {
            return Ok(Ok(None));
        };
        let planned = planner.plan(self.blobs.as_ref(), &self.name, manifest);
        Ok(planned.await?.map(Some))
    }

    /// [`Self::plan_from`] for an attempt that has just ended. Waits for a
    /// store that is away, because the step's work is done and may have
    /// taken hours.
    async fn plan_tables(&self, outcome: AttemptOutcome) -> (AttemptOutcome, Option<Event>) {
        let AttemptOutcome::Committed { manifest, .. } = &outcome else {
            return (outcome, None);
        };
        if self.planner.is_none() {
            return (outcome, None);
        }
        let mut pauses = self.inner.retry_pauses.iter();
        let reason = loop {
            let read = async {
                let m = load_manifest(self.blobs.as_ref(), manifest).await?;
                Ok::<_, EngineError>(self.plan_from(&m).await?)
            };
            let error = match read.await {
                Ok(Ok(planned)) => return (outcome, planned),
                Ok(Err(reason)) => break reason,
                Err(e) => e,
            };
            let message = cas::chain(&error);
            let Some(pause) = pauses.next().filter(|_| error.may_pass()) else {
                break FailureReason::Engine {
                    message: format!("cannot read the table it made: {message}"),
                };
            };
            tracing::warn!(step = %self.name, error = %message, ?pause, "reading a step's table failed; trying again");
            if !self.pause(*pause).await {
                return (AttemptOutcome::Cancelled, None);
            }
        };
        let failed = AttemptOutcome::Failed {
            reason,
            scratch: None,
            stderr_tail: None,
        };
        (failed, None)
    }

    /// Everything a worker needs to run this attempt.
    fn task_spec(&self, attempt: AttemptId, task_hash: Digest) -> TaskSpec {
        TaskSpec {
            run_id: self.run_id,
            attempt,
            step: self.name.clone(),
            task_hash,
            identity: self.identity.clone(),
            env: self.env.clone(),
            kind: self.kind,
            resources: self.resources.clone(),
            input_sizes: self.input_sizes.clone(),
            image_ref: self.image_ref.clone(),
        }
    }

    /// Runs one attempt here: stage, execute, collect outputs and commit
    /// (ARCHITECTURE.md §7). Workers run exactly this. Also returns the
    /// attempt's usage and saved logs, if the command ran. What this machine
    /// could not do is the outcome's [`FailureReason::MachineFault`].
    pub(crate) async fn attempt(&self, attempt: AttemptId, task_hash: Digest) -> Attempted {
        let (mut reading, mut logs) = (None, None);
        let outcome = self
            .attempt_inner(attempt, task_hash, &mut reading, &mut logs)
            .await;
        let machine = self.inner.executor.machine(&self.env);
        let usage = reading.map(|r| Usage {
            machine,
            ..Usage::from_reading(&r, self.resources.clone(), true)
        });
        Attempted {
            outcome,
            usage,
            logs,
            handbacks: Vec::new(),
        }
    }

    /// Waits before trying a store that is away again; false if cancelled
    /// meanwhile.
    async fn pause(&self, pause: std::time::Duration) -> bool {
        tokio::select! {
            () = tokio::time::sleep(pause) => true,
            () = self.cancel.cancelled() => false,
        }
    }

    /// A failed attempt. Its folder is set aside on a machine that keeps
    /// some, replacing the oldest, and is deleted elsewhere: its log is
    /// saved by now, and the folders would fill the disk.
    fn failed(&self, reason: FailureReason, dir: &Path, last: Option<&Reading>) -> AttemptOutcome {
        let mut outcome = AttemptOutcome::failed(reason, Some(dir), last);
        let kept = match self.keep_failed {
            0 => None,
            keep => set_aside(dir, &self.inner.scratch.join("failed"), keep),
        };
        if kept.is_none() {
            remove_dir(dir);
        }
        if let AttemptOutcome::Failed { scratch, .. } = &mut outcome {
            *scratch = kept.map(|d| d.display().to_string());
        }
        outcome
    }

    async fn attempt_inner(
        &self,
        attempt: AttemptId,
        task_hash: Digest,
        reading: &mut Option<Reading>,
        logs: &mut Option<AttemptLogs>,
    ) -> AttemptOutcome {
        // Unique per execution: an attempt can be reclaimed (even by the same
        // machine) after a lost lease, and must not reuse leftover files.
        let dir = self
            .inner
            .scratch
            .join(format!("{attempt}-{}", ulid::Ulid::generate()));
        let work = dir.join("work");
        match self.stage(&dir, &work).await {
            Ok(()) => {}
            Err(NotStaged::Failed(reason)) => return self.failed(reason, &dir, None),
            Err(NotStaged::Cancelled) => {
                remove_dir(&dir);
                return AttemptOutcome::Cancelled;
            }
        }
        // Output and readings leave the machine while the command runs, and
        // are saved before the scratch dir goes (ARCHITECTURE.md §14.3).
        let shipper = Shipper::start(
            self.inner.live.clone(),
            self.run_id,
            attempt,
            self.nth_try,
            &dir,
            self.usage.subscribe(),
            self.resources.clone(),
            self.inner.ship_interval,
        );
        let (executed, last) = self.execute(&dir, &work, attempt, task_hash).await;
        *reading = last;
        let readings = shipper.finish().await;
        *logs = match crate::live::save_from_files(
            self.inner.logs.as_ref(),
            self.run_id,
            &self.name,
            attempt.of_try(self.nth_try),
            &dir,
            &readings,
        )
        .await
        {
            Ok(saved) => saved,
            Err(e) => {
                // The orchestrator saves what reached the database instead.
                tracing::warn!(step = %self.name, %attempt, error = %e, "saving logs failed");
                None
            }
        };
        match executed {
            Executed::Ok => {}
            Executed::Failed(reason) => return self.failed(reason, &dir, reading.as_ref()),
            Executed::Cancelled => {
                remove_dir(&dir);
                return AttemptOutcome::Cancelled;
            }
        }

        // The step's work is done and may have taken hours, so a store that
        // is away is waited for rather than doing it all again.
        let mut pauses = self.inner.retry_pauses.iter();
        loop {
            // A cancelled run does not wait for a store that is away.
            let saved = tokio::select! {
                saved = self.save_results(&work, task_hash) => saved,
                () = self.cancel.cancelled() => {
                    remove_dir(&dir);
                    return AttemptOutcome::Cancelled;
                }
            };
            let error = match saved {
                Ok(Ok(committed)) => {
                    remove_dir(&dir);
                    return committed;
                }
                Ok(Err(reason)) => return self.failed(reason, &dir, reading.as_ref()),
                Err(e) => e,
            };
            let message = cas::chain(&error);
            let Some(pause) = pauses.next().filter(|_| error.may_pass()) else {
                let reason = machine_fault(Doing::SavingResults, message);
                return self.failed(reason, &dir, reading.as_ref());
            };
            tracing::warn!(step = %self.name, %attempt, error = %message, ?pause, "saving results failed; trying again");
            if !self.pause(*pause).await {
                remove_dir(&dir);
                return AttemptOutcome::Cancelled;
            }
        }
    }

    /// The commit protocol's part on the machine that ran the step: hashes
    /// and stores its outputs in the run's area, then the manifest. The
    /// orchestrator commits them by appending `OutputsCommitted`
    /// (ARCHITECTURE.md §16.2). The outer error is this machine's or the
    /// store's; the inner one is the step's fault. Safe to repeat.
    async fn save_results(
        &self,
        work: &Path,
        task_hash: Digest,
    ) -> Result<Result<AttemptOutcome, FailureReason>> {
        let (outputs, blobs) = match self.collect_outputs(work).await? {
            Ok(v) => v,
            Err(reason) => return Ok(Err(reason)),
        };
        let manifest = OutputManifest {
            scheme: MANIFEST_SCHEME,
            task_hash,
            identity: self.identity.clone(),
            outputs,
        };
        if self.kind == StepKind::Decision
            && let Err(message) = parse_decision(self.blobs.as_ref(), &manifest).await?
        {
            return Ok(Err(FailureReason::Engine { message }));
        }
        let ours = self
            .blobs
            .put_bytes(to_canonical_bytes(&manifest)?)
            .await?
            .digest;
        Ok(Ok(AttemptOutcome::Committed {
            manifest: ours,
            blobs,
        }))
    }

    /// Turns an attempt's outcome into events and the step's final state.
    async fn finish(
        &self,
        t: Task<Running>,
        task_hash: Digest,
        attempt: AttemptId,
        attempted: Attempted,
        before: &UnderWay,
    ) -> Result<Done> {
        let Attempted {
            outcome,
            usage,
            logs,
            handbacks,
        } = attempted;
        // Each machine that went away while running it, then where its logs
        // went, then its usage just before the event that ends the attempt,
        // whichever it is.
        for h in handbacks.into_iter().skip(before.handbacks) {
            self.emit(Event::TaskHandedBack {
                step: self.name.clone(),
                task_hash,
                attempt,
                worker: h.worker,
                notice: h.notice,
                usage: h.usage,
                fault: h.fault,
            })
            .await?;
        }
        self.record_logs(task_hash, attempt, logs, before).await?;
        if let Some(usage) = usage.filter(|_| !before.measured) {
            self.emit(Event::AttemptMeasured {
                step: self.name.clone(),
                task_hash,
                attempt,
                usage,
            })
            .await?;
        }
        let (outcome, planned) = self.plan_tables(outcome).await;
        let (t, e, manifest_digest) = match outcome {
            AttemptOutcome::Cancelled => {
                let (t, e) = t.cancel();
                self.emit(e).await?;
                return Ok(Done {
                    failure: None,
                    task_hash: None,
                    state: (&t).into(),
                    manifest: None,
                    executed: true,
                    decision: None,
                });
            }
            AttemptOutcome::Ingested { .. }
            | AttemptOutcome::IngestFailed { .. }
            | AttemptOutcome::Built { .. }
            | AttemptOutcome::BuildFailed { .. } => {
                let reason = FailureReason::Engine {
                    message: "the worker returned an ingest result for a task".into(),
                };
                let (t, e) = t.fail(reason.clone());
                self.emit(e).await?;
                return Ok(Done {
                    failure: Some(Failure {
                        reason,
                        scratch: None,
                        stderr_tail: None,
                    }),
                    task_hash: None,
                    state: (&t).into(),
                    manifest: None,
                    executed: true,
                    decision: None,
                });
            }
            AttemptOutcome::Failed {
                reason,
                scratch,
                stderr_tail,
            } => {
                let (t, e) = t.fail(reason.clone());
                self.emit(e).await?;
                return Ok(Done {
                    failure: Some(Failure {
                        reason,
                        scratch,
                        stderr_tail,
                    }),
                    task_hash: None,
                    state: (&t).into(),
                    manifest: None,
                    executed: true,
                    decision: None,
                });
            }
            AttemptOutcome::Committed { manifest, blobs } => {
                let (t, e) = t.succeed();
                if !before.succeeded {
                    self.emit(e).await?;
                }
                let (t, e) = t.commit(manifest, blobs);
                (t, e, manifest)
            }
        };
        // The commit point: the result exists once this is appended.
        self.emit(e).await?;
        if let Some(planned) = planned {
            self.emit(planned).await?;
        }
        let manifest = load_manifest(self.blobs.as_ref(), &manifest_digest).await?;
        let decision = self.record_decision(&task_hash, &manifest).await?;
        Ok(Done {
            failure: None,
            task_hash: None,
            state: (&t).into(),
            manifest: Some(manifest),
            executed: true,
            decision,
        })
    }

    /// Records where the attempt's logs were saved, saving what reached the
    /// database if its machine did not (it was lost), then deletes the
    /// attempt's live rows (ARCHITECTURE.md §14.3). With the store away, the
    /// rows stay for [`Engine::sweep_leftover_logs`], so that how the attempt
    /// ended is still recorded.
    async fn record_logs(
        &self,
        task_hash: Digest,
        attempt: AttemptId,
        logs: Option<AttemptLogs>,
        before: &UnderWay,
    ) -> Result<()> {
        if before.logged {
            return self.inner.live.prune(attempt).await;
        }
        let logs = match logs {
            Some(logs) => Some(logs),
            None => {
                let saved = crate::live::save_from_rows(
                    &self.inner.live,
                    self.inner.logs.as_ref(),
                    self.run_id,
                    &self.name,
                    attempt,
                )
                .await;
                match saved {
                    Err(EngineError::Cas(e)) => {
                        tracing::warn!(step = %self.name, %attempt, error = %cas::chain(&e), "saving the log failed; it stays in the database for now");
                        return Ok(());
                    }
                    saved => saved?,
                }
            }
        };
        if let Some(logs) = logs {
            self.emit(Event::AttemptLogged {
                step: self.name.clone(),
                task_hash,
                attempt,
                stdout: logs.stdout,
                stderr: logs.stderr,
                readings: logs.readings,
                complete: logs.complete,
            })
            .await?;
        }
        self.inner.live.prune(attempt).await
    }

    /// Renders the command and runs one attempt in an already-staged workdir.
    pub(crate) async fn execute(
        &self,
        dir: &Path,
        work: &Path,
        attempt: AttemptId,
        task_hash: Digest,
    ) -> (Executed, Option<Reading>) {
        let inputs = self
            .identity
            .inputs
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.items.iter().map(|i| i.stage_as.clone()).collect(),
                )
            })
            .collect();
        let outputs = self
            .identity
            .outputs
            .iter()
            .map(|(k, v)| (k.clone(), v.path.clone()))
            .collect();
        let ctx = RenderContext {
            params: &self.identity.params,
            inputs: &inputs,
            outputs: &outputs,
        };
        let rendered = match template::render(&self.identity.command, ctx) {
            Ok(r) => r,
            Err(err) => {
                let failed = Executed::Failed(FailureReason::Engine {
                    message: err.to_string(),
                });
                return (failed, None);
            }
        };
        self.usage.send_replace(Reading::default());
        // A machine without the image loads it from the store (§6.6).
        if let ResolvedEnv::Container {
            image_digest,
            platform,
        } = &self.env
        {
            let engine = Engine {
                inner: self.inner.clone(),
            };
            if let Err(e) = engine.ensure_image_here(image_digest, platform).await {
                let failed = Executed::Failed(match &e {
                    EngineError::Cas(c) if c.is_the_stores() => FailureReason::Engine {
                        message: cas::chain(&e),
                    },
                    _ => machine_fault(Doing::Running, cas::chain(&e)),
                });
                return (failed, None);
            }
        }
        let req = ExecRequest {
            workdir: work.to_owned(),
            command: rendered,
            env: self.env.clone(),
            extra_env: BTreeMap::from([("TASK_SEED".to_owned(), task_seed(&task_hash))]),
            resources: self.resources.clone(),
            stdout: dir.join("stdout.log"),
            stderr: dir.join("stderr.log"),
            timeout: None,
            attempt,
            image_ref: self.image_ref.clone(),
            usage: self.usage.clone(),
            reading_interval: self.inner.reading_interval,
        };
        let executed = match self.inner.executor.execute(req, self.cancel.clone()).await {
            Ok(ExecOutcome::Exited { code: 0 }) => Executed::Ok,
            Ok(ExecOutcome::Exited { code }) => Executed::Failed(FailureReason::Exited {
                code,
                last_error: None,
            }),
            Ok(ExecOutcome::Signalled { signal }) => {
                Executed::Failed(FailureReason::Signalled { signal })
            }
            Ok(ExecOutcome::TimedOut) => Executed::Failed(FailureReason::TimedOut),
            Ok(ExecOutcome::OutOfMemory { limit_mb }) => {
                Executed::Failed(FailureReason::OutOfMemory { limit_mb })
            }
            Ok(ExecOutcome::Cancelled) => Executed::Cancelled,
            Err(err) if err.is_machines() => {
                Executed::Failed(machine_fault(Doing::Running, cas::chain(&err)))
            }
            Err(err) => Executed::Failed(FailureReason::Engine {
                message: err.to_string(),
            }),
        };
        // Still the empty reading if the executor failed before the command
        // started (e.g. an image it could not pull): nothing ran.
        let last = self.usage.borrow().clone();
        (executed, (last != Reading::default()).then_some(last))
    }

    /// Creates the workdir and stages inputs read-only under `in/`, waiting a
    /// while for a store that is away.
    pub(crate) async fn stage(&self, dir: &Path, work: &Path) -> Result<(), NotStaged> {
        let here = |path: &Path, e: std::io::Error| {
            let message = format!("create {}: {e}", path.display());
            NotStaged::Failed(machine_fault(Doing::FetchingInputs, message))
        };
        for sub in ["in", "out", "tmp"] {
            std::fs::create_dir_all(work.join(sub)).map_err(|e| here(dir, e))?;
        }
        let mut pauses = self.inner.retry_pauses.iter();
        for input in self.identity.inputs.values().flat_map(|i| &i.items) {
            let dest = work.join("in").join(input.stage_as.as_str());
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| here(parent, e))?;
            }
            loop {
                let fetch = async {
                    match input.kind {
                        OutputKind::File => {
                            self.blobs.materialise(&input.digest, &dest, false).await
                        }
                        OutputKind::Dir => {
                            materialise_dir(self.blobs.as_ref(), &input.digest, &dest).await
                        }
                    }
                };
                let staged = tokio::select! {
                    staged = fetch => staged,
                    () = self.cancel.cancelled() => return Err(NotStaged::Cancelled),
                };
                let Err(e) = staged else { break };
                let message = stage_failure(&input.stage_as, &e);
                let Some(pause) = pauses.next().filter(|_| e.may_pass()) else {
                    // What the store holds is as wrong on every machine.
                    return Err(NotStaged::Failed(match e.is_the_stores() {
                        true => FailureReason::Engine { message },
                        false => machine_fault(Doing::FetchingInputs, message),
                    }));
                };
                tracing::warn!(step = %self.name, error = %message, ?pause, "fetching an input failed; trying again");
                if !self.pause(*pause).await {
                    return Err(NotStaged::Cancelled);
                }
                // A folder may be there in part.
                if dest.is_dir() {
                    remove_dir(&dest);
                }
            }
        }
        Ok(())
    }

    /// Hashes and stores every declared output. The outer error is an
    /// infrastructure failure; the inner one is the task's fault.
    #[allow(clippy::type_complexity)]
    pub(crate) async fn collect_outputs(
        &self,
        work: &Path,
    ) -> Result<Result<(BTreeMap<Name, OutputEntry>, Vec<Digest>), FailureReason>> {
        let mut outputs = BTreeMap::new();
        let mut blobs = Vec::new();
        for (name, decl) in &self.identity.outputs {
            let path = work.join("out").join(decl.path.as_str());
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                return Ok(Err(FailureReason::MissingOutput {
                    output: name.clone(),
                }));
            };
            if !stays_in(work, &path) {
                return Ok(Err(FailureReason::Engine {
                    message: format!(
                        "output {name} (out/{}) is reached through a link that leads out of the step's folder; write the file itself there",
                        decl.path
                    ),
                }));
            }
            // What the tool left behind may be closed to elrio, or be changed
            // by a program it left running. No machine can help that.
            let unreadable = |e: &cas::CasError| match e {
                cas::CasError::Io { target, source, .. }
                    if Path::new(target).starts_with(&path)
                        && matches!(
                            source.kind(),
                            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
                        ) =>
                {
                    let within = Path::new(target).strip_prefix(work).unwrap_or(&path);
                    Some(FailureReason::Engine {
                        message: format!(
                            "cannot read output {name} ({}): {source}",
                            within.display()
                        ),
                    })
                }
                _ => None,
            };
            let (digest, size) = match decl.kind {
                OutputKind::File if meta.file_type().is_file() => {
                    let r = match self.blobs.put_file(&path, None).await {
                        Ok(r) => r,
                        Err(e) => match unreadable(&e) {
                            Some(reason) => return Ok(Err(reason)),
                            None => return Err(e.into()),
                        },
                    };
                    blobs.push(r.digest);
                    (r.digest, r.size)
                }
                OutputKind::Dir if meta.file_type().is_dir() => {
                    match put_dir(self.blobs.as_ref(), &path).await {
                        Ok(stored) => {
                            blobs.extend(stored.blobs);
                            (stored.digest, stored.size)
                        }
                        Err(cas::CasError::Unsupported { .. }) => {
                            return Ok(Err(FailureReason::WrongOutputKind {
                                output: name.clone(),
                            }));
                        }
                        Err(e) => match unreadable(&e) {
                            Some(reason) => return Ok(Err(reason)),
                            None => return Err(e.into()),
                        },
                    }
                }
                _ => {
                    return Ok(Err(FailureReason::WrongOutputKind {
                        output: name.clone(),
                    }));
                }
            };
            let normalised_digest = match crate::determinism::normalise(&decl.determinism, &path) {
                Ok(d) => d,
                Err(message) => return Ok(Err(FailureReason::Engine { message })),
            };
            outputs.insert(
                name.clone(),
                OutputEntry {
                    digest,
                    size,
                    kind: decl.kind,
                    determinism: decl.determinism.clone(),
                    normalised_digest,
                },
            );
        }
        Ok(Ok((outputs, blobs)))
    }

    /// For decision steps, reads the recorded value and logs it. A reused
    /// decision step reads the reused record; nothing is decided again.
    async fn record_decision(
        &self,
        task_hash: &Digest,
        manifest: &OutputManifest,
    ) -> Result<Option<String>> {
        if self.kind != StepKind::Decision {
            return Ok(None);
        }
        let (log, blobs) = (&self.inner.log, self.blobs.as_ref());
        record_decision(log, blobs, self.run_id, &self.name, *task_hash, manifest)
            .await
            .map(Some)
    }
}

/// The outer error is a failure to read it; the inner one the step's.
async fn parse_decision(
    blobs: &dyn BlobStore,
    manifest: &OutputManifest,
) -> Result<Result<String, String>> {
    let Some(entry) = manifest.outputs.values().next() else {
        return Ok(Err("decision step has no output".into()));
    };
    let bytes = blobs.read_verified(&entry.digest).await?;
    Ok(serde_json::from_slice(&bytes)
        .map(|record: DecisionRecord| record.value)
        .map_err(|e| format!("output is not a decision record: {e}")))
}

/// Reads what a decision step decided, and logs it.
async fn record_decision(
    log: &EventLog,
    blobs: &dyn BlobStore,
    run_id: RunId,
    step: &StepId,
    task_hash: Digest,
    manifest: &OutputManifest,
) -> Result<String> {
    let value = parse_decision(blobs, manifest).await?;
    let value = value.map_err(|message| EngineError::InvalidManifest {
        digest: manifest.task_hash,
        message,
    })?;
    let event = Event::DecisionRecorded {
        step: step.clone(),
        task_hash,
        value: value.clone(),
    };
    log.append(run_id, event).await?;
    Ok(value)
}

/// Whether the folder that holds `path` is in `work`, once every link on the
/// way is followed. elrio reads outputs with its own rights, outside the
/// step's container, where a link the step made can lead anywhere.
fn stays_in(work: &Path, path: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    match (real(work), path.parent().and_then(real)) {
        (Some(work), Some(folder)) => folder.starts_with(work),
        _ => false,
    }
}

/// Bytes of stderr included in a failure report.
const STDERR_TAIL: usize = 4096;

/// What one attempt produced. Serialisable, so remote workers can report it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AttemptOutcome {
    /// Its outputs and manifest are stored in the run's area, for the
    /// orchestrator to commit.
    Committed {
        manifest: Digest,
        blobs: Vec<Digest>,
    },
    Failed {
        reason: FailureReason,
        /// The attempt's kept scratch dir, on the machine that ran it.
        scratch: Option<String>,
        stderr_tail: Option<String>,
    },
    Cancelled,
    /// An ingest job could not copy its source, for this cause.
    IngestFailed {
        cause: SourceFailure,
    },
    /// An ingest job's source is in the store.
    Ingested {
        digest: Digest,
        size: u64,
        /// False if the store already had it.
        fetched: bool,
    },
    /// A build job's image is built and kept in the store (§6.7).
    Built {
        image: String,
        image_platform: String,
        size: u64,
        /// The build's whole log, gzip, among imported data.
        log: Digest,
    },
    /// A build job failed, for this reason.
    BuildFailed {
        message: String,
        log: Option<Digest>,
    },
}

impl AttemptOutcome {
    /// A failed attempt, its cause named from what it left in `dir` and its
    /// last reading (ARCHITECTURE.md §6.4).
    fn failed(reason: FailureReason, dir: Option<&Path>, last: Option<&Reading>) -> Self {
        let tail = |name: &str| {
            dir.and_then(|d| std::fs::read(d.join(name)).ok())
                .map(|bytes| {
                    let start = bytes.len().saturating_sub(STDERR_TAIL);
                    String::from_utf8_lossy(&bytes[start..]).into_owned()
                })
        };
        let stderr_tail = tail("stderr.log");
        let stdout_tail = tail("stdout.log");
        let logs: Vec<&str> = [&stderr_tail, &stdout_tail]
            .into_iter()
            .filter_map(|t| t.as_deref())
            .collect();
        let evidence = crate::failure::Evidence {
            logs: &logs,
            disk: dir.and_then(crate::failure::disk_of),
            scratch_peak_bytes: last.and_then(|r| r.scratch_peak_bytes).map(|f| f.value),
        };
        let reason = crate::failure::name_cause(reason, &evidence);
        Self::Failed {
            reason,
            scratch: dir.map(|d| d.display().to_string()),
            stderr_tail,
        }
    }
}

/// One attempt of one task, as handed to a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub run_id: RunId,
    pub attempt: AttemptId,
    pub step: StepId,
    pub task_hash: Digest,
    pub identity: TaskIdentity,
    pub env: ResolvedEnv,
    pub kind: StepKind,
    pub resources: Resources,
    /// Size of each input blob (for a directory, its total content size),
    /// used to weigh cache-aware placement.
    #[serde(default)]
    pub input_sizes: BTreeMap<Digest, u64>,
    /// Where to pull the container image from, if the worker lacks it.
    #[serde(default)]
    pub image_ref: Option<String>,
}

/// One S3 source to mirror into the store, as handed to a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSpec {
    pub run_id: RunId,
    pub attempt: AttemptId,
    pub source: SourceId,
    pub url: String,
    pub etag: String,
    pub version: Option<String>,
    pub size: u64,
}

impl IngestSpec {
    /// The action-cache key remembering this exact object's digest.
    pub fn memo_key(&self) -> Result<Digest> {
        Ok(canonical::hash(
            HashKind::RemoteSource,
            &serde_json::json!({ "url": self.url, "version": self.version, "etag": self.etag, "size": self.size }),
        )?)
    }
}

/// One image build, as handed to a worker (ARCHITECTURE.md §6.7). Builds
/// belong to no run: `run_id` only keys the queue's row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildSpec {
    pub run_id: RunId,
    pub attempt: AttemptId,
    pub build: core_types::ids::BuildId,
    /// The image's name, made from its recipe.
    pub tag: String,
    /// The recipe's files (a `Dockerfile` and the pixi folder's two
    /// files), each a blob among imported data.
    pub files: BTreeMap<String, Digest>,
    /// The platform to build for; a worker for another refuses it.
    pub platform: String,
    pub steps: Vec<StepId>,
}

/// A unit of work for a worker. One per queued row, so the size difference
/// between variants does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "snake_case")]
pub enum Job {
    /// One attempt of a task.
    Task(TaskSpec),
    /// Mirror one source into the store.
    Ingest(IngestSpec),
    /// Build one image.
    Build(BuildSpec),
}

impl Job {
    pub fn run_id(&self) -> RunId {
        match self {
            Self::Task(t) => t.run_id,
            Self::Ingest(i) => i.run_id,
            Self::Build(b) => b.run_id,
        }
    }

    pub fn attempt(&self) -> AttemptId {
        match self {
            Self::Task(t) => t.attempt,
            Self::Ingest(i) => i.attempt,
            Self::Build(b) => b.attempt,
        }
    }

    /// The step it runs, or `source:<id>` for an ingest job.
    pub fn label(&self) -> String {
        match self {
            Self::Task(t) => t.step.to_string(),
            Self::Ingest(i) => format!("source:{}", i.source),
            Self::Build(b) => format!("build:{}", b.build),
        }
    }

    /// CPUs and memory (MB) it needs on a worker. Ingest jobs mostly wait
    /// on the network: one CPU, no reserved memory.
    pub fn needs(&self) -> (u32, u64) {
        match self {
            Self::Task(t) => (t.resources.cpus.max(1), t.resources.memory_mb),
            Self::Ingest(_) => (1, 0),
            // ARCHITECTURE.md §6.7.
            Self::Build(_) => (2, 4096),
        }
    }

    /// Blobs it reads, with sizes, for cache-aware placement.
    pub fn input_sizes(&self) -> BTreeMap<Digest, u64> {
        match self {
            Self::Task(t) => t.input_sizes.clone(),
            Self::Ingest(_) | Self::Build(_) => BTreeMap::new(),
        }
    }
}

/// What one attempt produced, with what it used and where its logs were
/// saved (both `None` if its command never ran).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempted {
    pub outcome: AttemptOutcome,
    pub usage: Option<Usage>,
    pub logs: Option<AttemptLogs>,
    /// Each time a worker handed it back because its machine was shutting
    /// down or met a fault, oldest first.
    pub handbacks: Vec<HandBack>,
}

impl Attempted {
    /// An outcome with nothing recorded about it.
    pub fn bare(outcome: AttemptOutcome) -> Self {
        Self {
            outcome,
            usage: None,
            logs: None,
            handbacks: Vec::new(),
        }
    }
}

/// A worker handed an attempt back to the queue because its machine was
/// shutting down, or met a fault (ARCHITECTURE.md §14.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandBack {
    pub worker: String,
    /// The cloud's notice that it was taking the machine back, if any.
    pub notice: Option<core_types::event::ReclaimNotice>,
    /// The attempt's last reading then.
    pub usage: Option<Usage>,
    /// What the machine could not do; absent when it was shutting down.
    #[serde(default)]
    pub fault: Option<MachineFault>,
}

/// Sends work somewhere else to run (e.g. a work queue) and waits for its
/// outcome. Without one, attempts and ingestion run in-process.
#[async_trait::async_trait]
pub trait Dispatcher: Send + Sync + std::fmt::Debug {
    /// As the orchestrator with the number `token` for the job's run
    /// (ARCHITECTURE.md §14.8), if it has one.
    async fn dispatch(
        &self,
        job: Job,
        token: Option<i64>,
        cancel: CancellationToken,
    ) -> Result<Attempted>;

    /// Cancels what `run` still has waiting, once nobody waits for it.
    async fn give_up(&self, run: RunId, token: Option<i64>) -> Result<()> {
        let _ = (run, token);
        Ok(())
    }

    /// The queue it sends work to, which another orchestrator can take a run
    /// over from.
    fn queue(&self) -> Option<&crate::queue::PgQueue> {
        None
    }
}

/// Creates `root` and makes it absolute, so paths handed to executors (e.g.
/// container bind mounts) do not depend on the working directory.
pub(crate) fn absolute_root(root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(root).map_err(|source| EngineError::Io {
        path: root.to_owned(),
        source,
    })?;
    std::fs::canonicalize(root).map_err(|source| EngineError::Io {
        path: root.to_owned(),
        source,
    })
}

/// What a run-ending error says in the run's final entry: the input, or
/// elrio's error and the step it happened in.
fn run_failure(e: &EngineError, step: Option<&StepId>) -> RunFailure {
    RunFailure::Engine {
        message: match step {
            Some(step) => format!("step {step}: {}", cas::chain(e)),
            None => cas::chain(e),
        },
    }
}

/// What a run that went on to its end failed for. An input that alone failed
/// keeps its cause.
fn why_failed(steps: Vec<StepId>, failed_inputs: &BTreeMap<SourceId, SourceFailure>) -> RunFailure {
    let mut inputs = failed_inputs.iter();
    match (inputs.next(), inputs.next()) {
        (None, _) => RunFailure::Steps { failed: steps },
        (Some((source, cause)), None) if steps.is_empty() => RunFailure::Source {
            source: source.clone(),
            cause: cause.clone(),
        },
        _ => RunFailure::Inputs {
            failed: failed_inputs.keys().cloned().collect(),
            steps,
        },
    }
}

/// The cause of a failure to store a local input.
fn local_cause(e: &cas::CasError) -> SourceFailure {
    let message = cas::chain(e);
    match e {
        cas::CasError::DigestMismatch { .. } => SourceFailure::Changed { message },
        cas::CasError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            SourceFailure::Gone { message }
        }
        _ => SourceFailure::Local { message },
    }
}

/// Moves a failed attempt's folder into `failed` and deletes all but the
/// newest `keep` there. `None` if it could not be moved.
fn set_aside(dir: &Path, failed: &Path, keep: usize) -> Option<PathBuf> {
    // The end of a name is a ULID made as the step failed, so the latest
    // failures sort last by it.
    let made = |p: &PathBuf| {
        let name = p.file_name()?.to_str()?;
        Some(name.rsplit('-').next()?.to_owned())
    };
    let (attempt, _) = dir.file_name()?.to_str()?.rsplit_once('-')?;
    let kept = failed.join(format!("{attempt}-{}", ulid::Ulid::generate()));
    let moved = std::fs::create_dir_all(failed).and_then(|()| std::fs::rename(dir, &kept));
    if let Err(e) = moved {
        tracing::warn!(dir = %dir.display(), error = %e, "failed to keep a failed step's folder");
        return None;
    }
    let mut all: Vec<PathBuf> = std::fs::read_dir(failed)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .collect();
    all.sort_by_key(made);
    let extra = all.len().saturating_sub(keep);
    for old in all.iter().take(extra).filter(|p| **p != kept) {
        remove_dir(old);
    }
    Some(kept)
}

/// Deletes a file when dropped, if it is still there.
struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

pub(crate) fn remove_dir(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir) {
        tracing::warn!(dir = %dir.display(), error = %e, "failed to remove scratch dir");
    }
}

/// Why an input could not be staged, in words a person can act on. A file
/// that no longer matches its fingerprint was changed in the store after it
/// was made: on S3, a copy cannot catch that, so the read does
/// (ARCHITECTURE.md §5.1).
fn stage_failure(input: &core_types::RelPath, e: &cas::CasError) -> String {
    match e {
        cas::CasError::Corrupt { digest, .. } => format!(
            "stage {input}: file {digest} no longer matches its fingerprint: it was \
             changed in the store after it was made. If this run reused it, run the \
             step that made it again with --rerun <step>"
        ),
        other => format!("stage {input}: {other}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_changed_file_says_it_was_changed_in_the_store() {
        let d = core_types::Digest::of_blob(b"made");
        let e = cas::CasError::Corrupt {
            digest: d,
            actual: core_types::Digest::of_blob(b"changed"),
        };
        let m = super::stage_failure(&"src.txt".parse().unwrap(), &e);
        assert!(m.contains(&d.to_hex()), "{m}");
        assert!(
            m.contains("changed in the store") && m.contains("--rerun"),
            "{m}"
        );
    }
}
