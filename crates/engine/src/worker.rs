//! `elrio worker`: claims attempts from the queue and runs them
//! (ARCHITECTURE.md §14.2). Many workers can serve one queue; each runs
//! exactly the same attempt code as an in-process run.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Doing, FailureReason, MachineFault, SourceFailure};
use core_types::exec::CancellationToken;
use core_types::usage::{Reading, Usage};
use tokio::task::JoinSet;

use crate::queue::{Capacity, Claimed, Heartbeat, PgQueue, Placement, Takes};
use crate::run::{
    AttemptOutcome, Attempted, Engine, IngestSpec, Job, Result, TaskCtx, TaskSpec, machine_fault,
};

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Unique per worker process, e.g. `<hostname>-<pid>-<ulid>`.
    pub id: String,
    /// How long a claim survives without a heartbeat.
    pub lease: Duration,
    /// Workers lost before a task fails instead of being retried.
    pub max_claims: u32,
    /// At most this many jobs at once (on top of the CPU and memory limits).
    pub concurrency: usize,
    /// CPUs to fill: jobs are claimed while their requested CPUs fit.
    pub cpus: u32,
    /// Memory to fill, in MB; `None` to ignore memory requests.
    pub memory_mb: Option<u64>,
    /// Sleep between claims when the queue is empty.
    pub poll: Duration,
    /// Exit after this long with nothing to do (cost safety on cloud machines).
    pub idle_exit: Option<Duration>,
    pub placement: Placement,
    /// Whether it leaves jobs that ask for more than it has to others.
    pub takes: Takes,
    /// Where to read the cloud's notice that it is taking this machine
    /// back, before handing a killed task back (ARCHITECTURE.md §14.3).
    pub cloud: Option<crate::cloud::CloudNotices>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerStats {
    pub completed: u64,
    /// Attempts whose lease was lost before they finished.
    pub lost: u64,
    /// Attempts handed back because this machine could not do its part.
    pub faults: u64,
    /// It left because this machine kept failing ([`FAULTS_TO_LEAVE`]).
    pub left_for_faults: bool,
    /// Bytes downloaded from / uploaded to the remote store.
    pub downloaded: u64,
    pub uploaded: u64,
}

impl Engine {
    /// Runs one attempt described by `spec` here, as a worker does; `nth_try`
    /// counts the workers that have had it, from 1. Readings
    /// go to `usage` while it runs; the final usage and saved logs are
    /// returned if the command ran.
    pub async fn run_attempt(
        &self,
        spec: &TaskSpec,
        nth_try: u32,
        cancel: CancellationToken,
        usage: tokio::sync::watch::Sender<Reading>,
    ) -> Result<Attempted> {
        let refuse = |reason: FailureReason| AttemptOutcome::Failed {
            reason,
            scratch: None,
            stderr_tail: None,
        };
        if spec.identity.task_hash()? != spec.task_hash {
            return Ok(Attempted::bare(refuse(FailureReason::Engine {
                message: "task spec does not match its task hash".into(),
            })));
        }
        // A worker must be able to run the task exactly as identified.
        match self.inner().executor.env_lock(&spec.env) {
            Ok(lock) if lock == spec.identity.env_lock => {}
            Ok(lock) => {
                let message = format!(
                    "this worker would run the task as {lock:?}, but it is identified as {:?}",
                    spec.identity.env_lock
                );
                return Ok(Attempted::bare(refuse(machine_fault(
                    Doing::Running,
                    message,
                ))));
            }
            Err(e) => {
                return Ok(Attempted::bare(refuse(machine_fault(
                    Doing::Running,
                    format!("this worker cannot run the task: {e}"),
                ))));
            }
        }
        let ctx = TaskCtx {
            planner: None,
            inner: self.inner().clone(),
            blobs: self.inner().run_blobs(spec.run_id),
            reuse: None,
            run_id: spec.run_id,
            name: spec.step.clone(),
            env: spec.env.clone(),
            kind: spec.kind,
            identity: spec.identity.clone(),
            resources: spec.resources.clone(),
            input_sizes: spec.input_sizes.clone(),
            image_ref: spec.image_ref.clone(),
            cancel,
            usage,
            nth_try,
            keep_failed: 0,
            under_way: None,
        };
        Ok(ctx.attempt(spec.attempt, spec.task_hash).await)
    }
}

impl Engine {
    /// Runs one ingest job here, as a worker does.
    pub async fn run_ingest(&self, spec: &IngestSpec) -> AttemptOutcome {
        match self.mirror_remote(spec).await {
            Ok(m) => AttemptOutcome::Ingested {
                digest: m.digest,
                size: m.size,
                fetched: m.fetched,
            },
            // The cause goes back, so the orchestrator can retry and record it.
            Err(crate::run::EngineError::SourceCopy { cause, .. }) => {
                AttemptOutcome::IngestFailed { cause }
            }
            Err(e) => AttemptOutcome::Failed {
                reason: FailureReason::Engine {
                    message: e.to_string(),
                },
                scratch: None,
                stderr_tail: None,
            },
        }
    }
}

/// Serves the queue until `shutdown` is cancelled or the idle timeout passes.
pub async fn run_worker(
    engine: Engine,
    queue: Arc<PgQueue>,
    cfg: WorkerConfig,
    shutdown: CancellationToken,
) -> Result<WorkerStats> {
    // Its own end, or that its place is needed for a larger machine. Unlike
    // `shutdown`, the second is no reason to hand back what it runs.
    let leave = shutdown.child_token();
    let size = cfg.takes.most(cfg.cpus.max(1), cfg.memory_mb);
    // Liveness, independent of how busy the claim loop is: placement defers
    // to live workers that hold a task's inputs.
    if let Err(e) = queue.touch_sized(&cfg.id, size).await {
        tracing::warn!(error = %e, "liveness update failed");
    }
    // A result, or a step waiting to be recorded, outlasts a database that is
    // away (ARCHITECTURE.md §10).
    let engine = engine.patient(shutdown.clone());
    let queue = Arc::new(queue.patient(shutdown.clone()));
    let alive = CancellationToken::new();
    tokio::spawn({
        let (queue, id, alive, every) =
            (queue.clone(), cfg.id.clone(), alive.clone(), cfg.lease / 3);
        let leave = leave.clone();
        async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(every) => {}
                    () = alive.cancelled() => return,
                }
                match queue.touch_sized(&id, size).await {
                    Ok(false) => {}
                    Ok(true) => {
                        tracing::info!(worker = %id, "a larger machine needs this one's place; taking no more steps");
                        leave.cancel();
                    }
                    Err(e) => tracing::warn!(error = %e, "liveness update failed"),
                }
            }
        }
    });
    let total = (cfg.cpus.max(1), cfg.memory_mb);
    let mut load = Load::default();
    let mut running: JoinSet<Result<Served>> = JoinSet::new();
    let mut stats = WorkerStats::default();
    let mut idle_since = Instant::now();
    // Faults of this machine since it last ran a job without one, and when
    // it may ask for work again.
    let mut faults = Faults::default();
    loop {
        while let Some(done) = running.try_join_next_with_id() {
            finished(&mut load, &mut stats, &mut faults, done);
        }
        if leave.is_cancelled() {
            break;
        }
        // One that stays asks less and less often, so the others get there
        // first.
        if let Some(wait) = faults.wait() {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                Some(done) = running.join_next_with_id() => finished(&mut load, &mut stats, &mut faults, done),
                () = leave.cancelled() => break,
            }
            continue;
        }
        // A worker that leaves when idle is replaced when there is work, so a
        // broken machine makes room for a good one (ARCHITECTURE.md §14.3).
        if faults.in_a_row >= FAULTS_TO_LEAVE && cfg.idle_exit.is_some() {
            tracing::warn!(worker = %cfg.id, faults = faults.in_a_row, "this machine keeps failing its steps; taking no more");
            stats.left_for_faults = true;
            break;
        }
        let full = running.len() >= cfg.concurrency.max(1)
            || load.used.0 >= total.0
            || total.1.is_some_and(|t| load.used.1 >= t);
        if full {
            tokio::select! {
                Some(done) = running.join_next_with_id() => finished(&mut load, &mut stats, &mut faults, done),
                () = leave.cancelled() => break,
            }
            continue;
        }
        let capacity = Capacity {
            total_cpus: total.0,
            free_cpus: total.0 - load.used.0,
            total_memory_mb: total.1,
            free_memory_mb: total.1.map(|t| t.saturating_sub(load.used.1)),
            takes: cfg.takes,
        };
        let claimed = queue
            .claim_with(
                &cfg.id,
                cfg.lease,
                cfg.max_claims,
                cfg.placement,
                Some(capacity),
            )
            .await;
        // No error ends a worker: what it runs goes on, and with nothing to
        // run it leaves once idle, database or not.
        let (claimed, pause) = match claimed {
            Ok(claimed) => (claimed, cfg.poll),
            Err(e) => {
                tracing::warn!(worker = %cfg.id, error = %e, "asking for work failed; trying again");
                (None, cfg.poll.max(CLAIM_RETRY))
            }
        };
        match claimed {
            Some(claimed) => {
                let took = capacity.take(claimed.job.needs());
                tracing::info!(worker = %cfg.id, job = %claimed.job.label(), claims = claimed.claims, cpus = took.0, memory_mb = took.1, "claimed");
                let (engine, queue, cfg) = (engine.clone(), queue.clone(), cfg.clone());
                let handle = running.spawn(serve(engine, queue, cfg, claimed, shutdown.clone()));
                load.reserve(handle.id(), took);
            }
            None => {
                if running.is_empty() {
                    if cfg
                        .idle_exit
                        .is_some_and(|limit| idle_since.elapsed() >= limit)
                    {
                        tracing::info!(worker = %cfg.id, "idle timeout; exiting");
                        break;
                    }
                } else {
                    idle_since = Instant::now();
                }
                tokio::select! {
                    () = tokio::time::sleep(pause) => {}
                    Some(done) = running.join_next_with_id() => finished(&mut load, &mut stats, &mut faults, done),
                    () = leave.cancelled() => break,
                }
                continue;
            }
        }
        idle_since = Instant::now();
    }
    // It takes nothing more, so nobody should count on it. The database may
    // be away: then its row lapses by itself.
    alive.cancel();
    if let Err(e) = queue.sign_off(&cfg.id).await {
        tracing::warn!(error = %e, "could not sign off");
    }
    // Finish what is running; its leases stay alive until then.
    while let Some(done) = running.join_next_with_id().await {
        finished(&mut load, &mut stats, &mut faults, done);
    }
    // What it holds only guides placement, so an idle worker does not stay for it.
    let leaving = CancellationToken::new();
    leaving.cancel();
    if let Err(e) = queue.patient(leaving).retire_worker(&cfg.id).await {
        tracing::warn!(error = %e, "could not forget what this worker held");
    }
    if let Some(t) = engine.transfer_stats() {
        stats.downloaded = t.downloaded;
        stats.uploaded = t.uploaded;
    }
    Ok(stats)
}

/// How soon a worker asks for work again after that failed.
const CLAIM_RETRY: Duration = Duration::from_secs(1);

/// How long a killed task waits for the shutdown signal that explains it.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Whether an attempt ended the way a task killed from outside does: by a
/// signal, or with the shell's 128+signal exit code for SIGTERM or SIGKILL.
fn looks_killed(outcome: &AttemptOutcome) -> bool {
    matches!(
        outcome,
        AttemptOutcome::Failed {
            reason: FailureReason::Signalled { .. }
                | FailureReason::Exited {
                    code: 143 | 137,
                    ..
                },
            ..
        }
    )
}

/// A worker that is replaced when it leaves does so after this many jobs in
/// a row met a fault of its machine.
pub const FAULTS_TO_LEAVE: u32 = 2;

/// The longest a worker with faults waits before asking for work.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How one claimed job ended here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Served {
    /// Its result was recorded.
    Recorded,
    /// Another worker has it, or will: its lease was lost, or this machine
    /// is shutting down.
    Lost,
    /// This machine could not do its part.
    Fault,
}

/// Faults in a row, and since when.
#[derive(Default)]
struct Faults {
    in_a_row: u32,
    last: Option<Instant>,
}

impl Faults {
    fn count(&mut self, served: Served) {
        match served {
            Served::Recorded => *self = Self::default(),
            Served::Lost => {}
            Served::Fault => {
                self.in_a_row += 1;
                self.last = Some(Instant::now());
            }
        }
    }

    /// How much longer to wait before asking for work: 1 s after the first
    /// fault, doubling with each.
    fn wait(&self) -> Option<Duration> {
        let doubled = Duration::from_secs(1 << self.in_a_row.saturating_sub(1).min(6));
        doubled
            .min(LONGEST_WAIT)
            .checked_sub(self.last?.elapsed())
            .filter(|w| !w.is_zero())
    }
}

/// What this machine could not do, if that is how the attempt ended.
fn fault_of(outcome: &AttemptOutcome) -> Option<MachineFault> {
    match outcome {
        AttemptOutcome::Failed {
            reason: FailureReason::MachineFault { fault, .. },
            ..
        } => Some(fault.clone()),
        // It could not be written or stored here.
        AttemptOutcome::IngestFailed {
            cause: SourceFailure::Local { message },
        } => Some(MachineFault {
            doing: Doing::FetchingInputs,
            message: message.clone(),
        }),
        _ => None,
    }
}

type Joined = std::result::Result<(tokio::task::Id, Result<Served>), tokio::task::JoinError>;

/// CPUs and MB taken by running jobs, by task id, so a reservation is
/// released however its job ends (even by panicking).
#[derive(Default)]
struct Load {
    used: (u32, u64),
    taken: HashMap<tokio::task::Id, (u32, u64)>,
}

impl Load {
    fn reserve(&mut self, id: tokio::task::Id, took: (u32, u64)) {
        self.used.0 += took.0;
        self.used.1 += took.1;
        self.taken.insert(id, took);
    }
}

fn finished(load: &mut Load, stats: &mut WorkerStats, faults: &mut Faults, done: Joined) {
    let id = match &done {
        Ok((id, _)) => *id,
        Err(e) => e.id(),
    };
    if let Some(took) = load.taken.remove(&id) {
        load.used.0 -= took.0;
        load.used.1 -= took.1;
    }
    if let Ok((_, Ok(served))) = &done {
        faults.count(*served);
    }
    record(stats, done.map(|(_, r)| r));
}

fn record(
    stats: &mut WorkerStats,
    done: std::result::Result<Result<Served>, tokio::task::JoinError>,
) {
    match done {
        Ok(Ok(Served::Recorded)) => stats.completed += 1,
        Ok(Ok(Served::Lost)) => stats.lost += 1,
        Ok(Ok(Served::Fault)) => stats.faults += 1,
        Ok(Err(e)) => tracing::warn!(error = %e, "attempt failed in the worker"),
        Err(e) => tracing::warn!(error = %e, "attempt panicked"),
    }
}

/// Runs one claimed attempt while heartbeating; returns how it ended here.
async fn serve(
    engine: Engine,
    queue: Arc<PgQueue>,
    cfg: WorkerConfig,
    claimed: Claimed,
    shutdown: CancellationToken,
) -> Result<Served> {
    let cancel = CancellationToken::new();
    let readings = tokio::sync::watch::Sender::new(Reading::default());
    let attempt = async {
        match &claimed.job {
            Job::Task(spec) => {
                engine
                    .run_attempt(spec, claimed.claims, cancel.clone(), readings.clone())
                    .await
            }
            Job::Ingest(spec) => Ok(Attempted::bare(engine.run_ingest(spec).await)),
            Job::Build(spec) => Ok(Attempted::bare(
                engine
                    .run_build(spec, claimed.claims, &cfg.id, &|_| {})
                    .await,
            )),
        }
    };
    // Beside the attempt, never in its way: a heartbeat can wait for a
    // database that is away while the step goes on.
    let beats = async {
        loop {
            tokio::time::sleep(cfg.lease / 3).await;
            // The latest reading, as incomplete usage: if this machine is
            // lost, it is what the history keeps (ARCHITECTURE.md §6.4).
            let reading = readings.borrow().clone();
            let live = match &claimed.job {
                Job::Task(spec) if reading != Reading::default() => {
                    Some(Usage::from_reading(&reading, spec.resources.clone(), false))
                }
                _ => None,
            };
            match queue
                .heartbeat(claimed.id, &cfg.id, cfg.lease, live.as_ref())
                .await
            {
                Ok(Heartbeat::Held {
                    cancel_requested: true,
                }) => cancel.cancel(),
                Ok(Heartbeat::Held {
                    cancel_requested: false,
                }) => {}
                Ok(Heartbeat::Lost) => {
                    tracing::warn!(worker = %cfg.id, job = %claimed.job.label(), "lease lost; abandoning attempt");
                    cancel.cancel();
                }
                Err(e) => tracing::warn!(error = %e, "heartbeat failed"),
            }
        }
    };
    let Attempted {
        outcome,
        usage,
        logs,
        ..
    } = tokio::select! {
        // Recorded, rather than left until the lease runs out and then
        // taken for a lost machine.
        ended = attempt => ended.unwrap_or_else(|e| {
            Attempted::bare(AttemptOutcome::Failed {
                reason: FailureReason::Engine { message: cas::chain(&e) },
                scratch: None,
                stderr_tail: None,
            })
        }),
        // Never: heartbeats go on until the attempt ends.
        () = beats => return Ok(Served::Lost),
    };
    // Tell placement what this machine now holds: the task's inputs and
    // whatever it produced (when it won the commit, its blob list is known).
    let mut digests: Vec<core_types::Digest> = claimed.job.input_sizes().into_keys().collect();
    match &outcome {
        AttemptOutcome::Committed { manifest, blobs } => {
            digests.extend(blobs.iter().copied());
            digests.push(*manifest);
        }
        // A mirrored source stays here, so its first reader is placed here.
        AttemptOutcome::Ingested { digest, .. } => digests.push(*digest),
        _ => {}
    }
    let run = match &claimed.job {
        Job::Task(spec) => Some(spec.run_id),
        Job::Ingest(_) | Job::Build(_) => None,
    };
    if let Err(e) = queue
        .report_blobs(&cfg.id, &engine.locally_held(run, &digests))
        .await
    {
        tracing::warn!(error = %e, "inventory report failed");
    }
    // Ended runs' own files leave this machine (ARCHITECTURE.md §16.8).
    if let Err(e) = engine.forget_ended_runs().await {
        tracing::warn!(error = %e, "forgetting ended runs failed");
    }
    // And what it no longer holds, so placement does not chase evicted blobs.
    if let Err(e) = queue.forget_blobs(&cfg.id, &engine.drain_evicted()).await {
        tracing::warn!(error = %e, "inventory eviction report failed");
    }
    // A task killed because this machine is going away (spot interruption,
    // rebalancing) is not the task's failure: hand it back to the queue for
    // another worker. The shutdown signal and the kill race, so allow a moment.
    let fault = fault_of(&outcome);
    if looks_killed(&outcome) || fault.is_some() {
        tokio::select! {
            () = shutdown.cancelled() => {}
            () = tokio::time::sleep(SHUTDOWN_GRACE) => {}
        }
        if shutdown.is_cancelled() {
            tracing::warn!(worker = %cfg.id, job = %claimed.job.label(), "killed during shutdown; returning it to the queue");
            let notice = match &cfg.cloud {
                Some(from) => crate::cloud::reclaim_notice(from).await,
                None => None,
            };
            queue
                .release(claimed.id, &cfg.id, notice.as_ref(), None, usage.as_ref())
                .await?;
            return Ok(Served::Lost);
        }
    }
    // Nor is what this machine could not do: another may.
    if let Some(fault) = &fault
        && claimed.claims < cfg.max_claims
    {
        tracing::warn!(worker = %cfg.id, job = %claimed.job.label(), %fault, "this machine failed; returning the job to the queue");
        let held = queue
            .release(claimed.id, &cfg.id, None, Some(fault), usage.as_ref())
            .await?;
        return Ok(if held { Served::Fault } else { Served::Lost });
    }
    let outcome = match outcome {
        AttemptOutcome::Failed {
            reason: FailureReason::MachineFault { fault, .. },
            scratch,
            stderr_tail,
        } => AttemptOutcome::Failed {
            reason: FailureReason::MachineFault {
                times: claimed.faults + 1,
                fault,
            },
            scratch,
            stderr_tail,
        },
        other => other,
    };
    let recorded = queue
        .complete(claimed.id, &cfg.id, &outcome, usage.as_ref(), logs.as_ref())
        .await?;
    Ok(match (recorded, fault) {
        (false, _) => Served::Lost,
        (true, Some(_)) => Served::Fault,
        (true, None) => Served::Recorded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_goes_well_forgets_the_faults_before_it() {
        let mut faults = Faults::default();
        faults.count(Served::Fault);
        faults.count(Served::Lost);
        assert_eq!(faults.in_a_row, 1, "a lost job says nothing either way");
        faults.count(Served::Recorded);
        assert_eq!(faults.in_a_row, 0);
        assert_eq!(faults.wait(), None);
    }

    #[test]
    fn each_fault_doubles_the_wait_up_to_a_minute() {
        let mut faults = Faults::default();
        let secs: Vec<u64> = (0..8)
            .map(|_| {
                faults.count(Served::Fault);
                faults.wait().unwrap().as_secs_f64().ceil() as u64
            })
            .collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    #[test]
    fn an_input_that_could_not_be_stored_here_is_the_machines_fault() {
        let local = SourceFailure::Local {
            message: "disk full".into(),
        };
        let ended = AttemptOutcome::IngestFailed { cause: local };
        assert_eq!(fault_of(&ended).unwrap().doing, Doing::FetchingInputs);
        let gone = SourceFailure::Gone {
            message: "no such file".into(),
        };
        let ended = AttemptOutcome::IngestFailed { cause: gone };
        assert_eq!(fault_of(&ended), None);
    }
}
