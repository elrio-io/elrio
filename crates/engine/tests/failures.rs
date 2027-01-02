//! Every failure is an event, with its reason (ARCHITECTURE.md §1,
//! invariant 6). Each test breaks something on purpose, then checks that
//! the run's history alone explains what happened.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use core_types::event::{Event, FailureReason, RunFailure, RunStatus, SkipReason, SourceFailure};
use core_types::exec::{CancellationToken, NoImages};
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::Engine;
use executor_local::ProcessExecutor;
use object_store::ObjectStoreExt;
use object_store::path::Path as ObjPath;
use serde_json::{Value, json};
use testkit::flaky::{Fault, Flaky};

const READS: &[u8] = b"@r1\nACGT\n+\nIIII\n@r2\nTTGA\n+\nIIII\n";

/// A sandbox: a fake S3 bucket `data` holding `reads.fq`, and an engine on
/// one machine that copies inputs through it, with short retry pauses.
struct Env {
    dir: tempfile::TempDir,
    db: String,
    s3: Arc<Flaky>,
    sources: cas::S3Sources,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        let s3 = Flaky::new();
        s3.put(&ObjPath::from("reads.fq"), READS.to_vec().into())
            .await
            .unwrap();
        let sources = cas::S3Sources::default().with_store("data", s3.clone());
        let engine = engine_at(&dir.path().join("store"), &db)
            .await
            .with_remote_sources(sources.clone());
        Self {
            dir,
            db,
            s3,
            sources,
            engine,
        }
    }

    /// One step that counts an input: S3 by default, or a local file.
    fn spec(&self, input: Value) -> Value {
        json!({
            "scheme": 1,
            "inputs": { "reads": input },
            "steps": {
                "count": {
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"] },
                    "inputs": { "src": { "from": "inputs.reads" } },
                    "outputs": { "out": { "path": "counts.txt" } }
                }
            }
        })
    }

    fn s3_spec(&self) -> Value {
        self.spec(json!({ "path": "s3://data/reads.fq" }))
    }

    fn lock(&self, spec: &Value) -> Lockfile {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        common::named(
            resolve(
                &spec,
                ResolveOptions {
                    spec_dir: self.dir.path(),
                    images: &NoImages,
                    normalisers: &[],
                    remote: &self.sources,
                },
            )
            .unwrap(),
        )
    }

    /// Runs `lock` to its end, whether it succeeds or not, and returns the
    /// run's history.
    async fn run(&self, lock: &Lockfile) -> Vec<Event> {
        let _ = self.engine.run(lock, CancellationToken::new()).await;
        let run = self.engine.log().latest_run().await.unwrap().unwrap();
        history(&self.engine, run).await
    }
}

async fn engine_at(root: &Path, db: &str) -> Engine {
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    let engine = Engine::open(root, None, db, ex, 4)
        .await
        .unwrap()
        .with_retry_pauses(vec![Duration::from_millis(20); 3]);
    common::join_catalogue(&engine).await;
    engine
}

async fn history(engine: &Engine, run: core_types::ids::RunId) -> Vec<Event> {
    engine
        .log()
        .run_events(run)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect()
}

fn retries(events: &[Event]) -> Vec<(u32, &SourceFailure)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::SourceRetried { attempt, cause, .. } => Some((*attempt, cause)),
            _ => None,
        })
        .collect()
}

fn failed_copy(events: &[Event]) -> Option<(u32, &SourceFailure)> {
    events.iter().find_map(|e| match e {
        Event::SourceFailed {
            attempts, cause, ..
        } => Some((*attempts, cause)),
        _ => None,
    })
}

fn run_end(events: &[Event]) -> (&RunStatus, Option<&RunFailure>) {
    match events.last() {
        Some(Event::RunFinished { status, reason }) => (status, reason.as_ref()),
        other => panic!("the history does not end with the run's end: {other:?}"),
    }
}

/// The run's final entry names input `reads` and a cause like `expected`.
fn ended_by_reads(events: &[Event], expected: fn(&SourceFailure) -> bool) {
    let (status, reason) = run_end(events);
    assert_eq!(*status, RunStatus::Failed);
    match reason {
        Some(RunFailure::Source { source, cause }) => {
            assert_eq!(source.as_str(), "reads");
            assert!(expected(cause), "{cause:?}");
        }
        other => panic!("the run's end does not name the input: {other:?}"),
    }
}

#[tokio::test]
async fn a_download_that_breaks_once_is_retried_and_recorded() {
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    env.s3.fail_next(Fault::BreakAfter(10), 1);
    let events = env.run(&lock).await;
    let retried = retries(&events);
    assert_eq!(retried.len(), 1, "{events:#?}");
    assert_eq!(retried[0].0, 1);
    assert!(
        matches!(retried[0].1, SourceFailure::Network { .. }),
        "{retried:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::SourceMirrored { source, digest, .. }
            if source.as_str() == "reads" && *digest == core_types::Digest::of_blob(READS))),
        "stored with the fingerprint it was pinned to: {events:#?}"
    );
    assert_eq!(run_end(&events), (&RunStatus::Succeeded, None));
}

#[tokio::test]
async fn a_download_that_keeps_breaking_fails_the_run_and_says_why() {
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    // Planning reads the object's details; count only the copy's reads.
    let planned = env.s3.reads();
    env.s3.fail_next(Fault::BreakAfter(10), 10);
    let events = env.run(&lock).await;
    assert_eq!(retries(&events).len(), 3, "{events:#?}");
    let (attempts, cause) = failed_copy(&events).expect("a failed copy");
    assert_eq!(attempts, 4);
    assert!(matches!(cause, SourceFailure::Network { .. }), "{cause:?}");
    assert!(
        cause.message().contains("connection reset"),
        "the underlying error is kept: {cause}"
    );
    assert!(!cause.to_string().contains("changed"), "{cause}");
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Network { .. }));
    assert_eq!(env.s3.reads() - planned, 4, "4 tries in all");
}

#[tokio::test]
async fn an_input_that_changed_after_planning_says_so() {
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    env.s3
        .put(&ObjPath::from("reads.fq"), b"other bytes\n".to_vec().into())
        .await
        .unwrap();
    let events = env.run(&lock).await;
    assert!(retries(&events).is_empty(), "not retried: {events:#?}");
    let (attempts, cause) = failed_copy(&events).expect("a failed copy");
    assert_eq!(attempts, 1);
    assert!(matches!(cause, SourceFailure::Changed { .. }), "{cause:?}");
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Changed { .. }));
}

#[tokio::test]
async fn an_input_that_is_gone_says_it_is_gone() {
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let events = env.run(&lock).await;
    assert!(retries(&events).is_empty(), "not retried: {events:#?}");
    let (_, cause) = failed_copy(&events).expect("a failed copy");
    assert!(matches!(cause, SourceFailure::Gone { .. }), "{cause:?}");
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Gone { .. }));
}

#[tokio::test]
async fn an_input_elrio_may_not_read_says_access_is_denied() {
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    env.s3.fail_next(Fault::Denied, 1);
    let events = env.run(&lock).await;
    assert!(retries(&events).is_empty(), "not retried: {events:#?}");
    let (_, cause) = failed_copy(&events).expect("a failed copy");
    assert!(matches!(cause, SourceFailure::Denied { .. }), "{cause:?}");
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Denied { .. }));
}

#[tokio::test]
async fn a_local_input_that_changed_says_so() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("reads.fq"), READS).unwrap();
    let lock = env.lock(&env.spec(json!({ "path": "reads.fq" })));
    std::fs::write(env.dir.path().join("reads.fq"), b"edited\n").unwrap();
    let events = env.run(&lock).await;
    assert!(retries(&events).is_empty(), "{events:#?}");
    let (attempts, cause) = failed_copy(&events).expect("a failed copy");
    assert_eq!(attempts, 1);
    assert!(matches!(cause, SourceFailure::Changed { .. }), "{cause:?}");
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Changed { .. }));
}

#[tokio::test]
async fn a_download_that_takes_longer_than_the_old_limits_succeeds() {
    // The fake store has no HTTP, so this checks elrio's own path sets no
    // time limit; the client settings are checked in `cas`, and the
    // measurement on AWS checks the whole.
    let env = Env::new().await;
    let lock = env.lock(&env.s3_spec());
    env.s3.fail_next(
        Fault::Slow {
            piece: 4,
            every: Duration::from_millis(100),
        },
        1,
    );
    let events = env.run(&lock).await;
    assert!(retries(&events).is_empty(), "{events:#?}");
    assert_eq!(run_end(&events), (&RunStatus::Succeeded, None));
}

fn worker_cfg(id: &str, lease: Duration, max_claims: u32) -> engine::worker::WorkerConfig {
    engine::worker::WorkerConfig {
        id: id.into(),
        lease,
        max_claims,
        concurrency: 2,
        cpus: 64,
        memory_mb: None,
        poll: Duration::from_millis(50),
        idle_exit: None,
        placement: engine::queue::Placement::Fifo,
        takes: engine::queue::Takes::Any,
        cloud: None,
    }
}

/// An orchestrator for `env`'s database that sends work to queue `name`.
async fn orchestrator(env: &Env, name: &str) -> Engine {
    let queue = Arc::new(
        engine::queue::PgQueue::connect(&env.db, name)
            .await
            .unwrap(),
    );
    let dispatcher = engine::queue::QueueDispatcher::new(queue, Duration::from_millis(50));
    engine_at(&env.dir.path().join("store"), &env.db)
        .await
        .with_remote_sources(env.sources.clone())
        .with_dispatcher(dispatcher)
}

/// A worker on the same store and fake S3.
async fn worker(
    env: &Env,
    name: &str,
    cfg: engine::worker::WorkerConfig,
) -> tokio::task::JoinHandle<()> {
    let engine = engine_at(&env.dir.path().join("store"), &env.db)
        .await
        .with_remote_sources(env.sources.clone());
    let queue = Arc::new(
        engine::queue::PgQueue::connect(&env.db, name)
            .await
            .unwrap(),
    );
    tokio::spawn(async move {
        let _ = engine::worker::run_worker(engine, queue, cfg, CancellationToken::new()).await;
    })
}

#[tokio::test]
async fn retries_are_recorded_on_workers_too() {
    let env = Env::new().await;
    let name = format!("q-{}", ulid::Ulid::generate());
    let lock = env.lock(&env.s3_spec());
    env.s3.fail_next(Fault::BreakAfter(10), 1);
    let w = worker(&env, &name, worker_cfg("w", Duration::from_secs(10), 3)).await;
    let orch = orchestrator(&env, &name).await;
    let _ = orch.run(&lock, CancellationToken::new()).await;
    let run = orch.log().latest_run().await.unwrap().unwrap();
    let events = history(&orch, run).await;
    let retried = retries(&events);
    assert_eq!(retried.len(), 1, "{events:#?}");
    assert!(
        matches!(retried[0].1, SourceFailure::Network { .. }),
        "{retried:?}"
    );
    assert!(
        retried[0].1.message().contains("connection reset"),
        "the worker's cause reaches the history: {retried:?}"
    );
    assert_eq!(run_end(&events), (&RunStatus::Succeeded, None));
    w.abort();
}

#[tokio::test]
async fn a_copy_whose_worker_was_lost_is_retried() {
    let env = Env::new().await;
    let name = format!("q-{}", ulid::Ulid::generate());
    let lock = env.lock(&env.s3_spec());
    // The first copy crawls, so that its worker can be lost mid-way.
    env.s3.fail_next(
        Fault::Slow {
            piece: 1,
            every: Duration::from_secs(1),
        },
        1,
    );
    // Long enough that a busy machine's heartbeats always keep it: the test
    // ends worker A's lease itself once A is gone.
    let lease = Duration::from_secs(30);
    let a = worker(&env, &name, worker_cfg("wa", lease, 1)).await;
    let orch = orchestrator(&env, &name).await;
    let run = tokio::spawn({
        let (orch, lock) = (orch.clone(), lock.clone());
        async move { orch.run(&lock, CancellationToken::new()).await }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while env.s3.reads() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "the copy never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    a.abort(); // as if the machine vanished mid-copy
    let _ = a.await;
    let copying = testkit::sql(
        &env.db,
        &format!(
            "SELECT attempt FROM elrio_tasks \
             WHERE queue = '{name}' AND worker = 'wa' AND state = 'claimed'"
        ),
    );
    assert_eq!(copying.len(), 1, "worker A holds the copy: {copying:?}");
    testkit::expire_lease(&env.db, &copying[0]);
    let b = worker(&env, &name, worker_cfg("wb", lease, 1)).await;
    let _ = run.await.unwrap();
    let run = orch.log().latest_run().await.unwrap().unwrap();
    let events = history(&orch, run).await;
    let retried = retries(&events);
    assert_eq!(retried.len(), 1, "{events:#?}");
    assert!(
        matches!(retried[0].1, SourceFailure::Lost { .. }),
        "{retried:?}"
    );
    assert_eq!(run_end(&events), (&RunStatus::Succeeded, None));
    b.abort();
}

#[tokio::test]
async fn every_failed_run_names_what_ended_it() {
    // A failing step.
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("reads.fq"), READS).unwrap();
    let mut spec = env.spec(json!({ "path": "reads.fq" }));
    spec["steps"]["count"]["command"] = json!({ "argv": ["toytool", "fail", "3"] });
    let events = env.run(&env.lock(&spec)).await;
    match run_end(&events) {
        (RunStatus::Failed, Some(RunFailure::Steps { failed })) => {
            let names: Vec<&str> = failed.iter().map(|s| s.as_str()).collect();
            assert_eq!(names, ["count"]);
        }
        other => panic!("{other:?}"),
    }

    // A failing input.
    let lock = env.lock(&env.s3_spec());
    env.s3.fail_next(Fault::Denied, 1);
    let events = env.run(&lock).await;
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Denied { .. }));
}

#[tokio::test]
async fn a_successful_run_has_no_failure_reason() {
    let env = Env::new().await;
    let events = env.run(&env.lock(&env.s3_spec())).await;
    assert_eq!(run_end(&events), (&RunStatus::Succeeded, None));
}

#[tokio::test]
async fn elrios_own_error_in_the_middle_of_a_step_ends_the_attempt_with_its_reason() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new().await;
    // Runs keep their results in their own areas (ARCHITECTURE.md §16.3).
    let cas = env.dir.path().join("store/runs");
    let mut spec = env.s3_spec();
    // The command succeeds, then makes the store refuse writes, so saving
    // its results fails: an error in elrio's own work, not the step's.
    spec["steps"]["count"]["command"] = json!({ "script": format!(
        "toytool count {{inputs.src}} {{outputs.out}} && chmod -R a-w {}", cas.display()
    ) });
    let events = env.run(&env.lock(&spec)).await;
    // Let the temporary directory be removed afterwards.
    let _ = std::process::Command::new("chmod")
        .arg("-R")
        .arg("u+w")
        .arg(&cas)
        .status();
    let _ = std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755));

    let failed = events.iter().find_map(|e| match e {
        Event::TaskFailed {
            step,
            reason: FailureReason::MachineFault { times: 1, fault },
            ..
        } => Some((step.as_str(), &fault.message)),
        _ => None,
    });
    let Some((step, message)) = failed else {
        panic!("the attempt has no end: {events:#?}")
    };
    assert_eq!(step, "count");
    assert!(message.contains("ermission denied"), "{message}");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::TaskSucceeded { .. })),
        "{events:#?}"
    );
    match run_end(&events) {
        (RunStatus::Failed, Some(RunFailure::Engine { message })) => {
            assert!(
                message.contains("count"),
                "the run's end names the step: {message}"
            );
        }
        other => panic!("{other:?}"),
    }
}

/// Starts a run of a slow step on `env`, waits until it is recorded, and
/// returns it and its task.
async fn start_slow_run(
    env: &Env,
) -> (
    core_types::ids::RunId,
    tokio::task::JoinHandle<engine::run::Result<engine::run::RunReport>>,
) {
    std::fs::write(env.dir.path().join("reads.fq"), READS).unwrap();
    let mut spec = env.spec(json!({ "path": "reads.fq" }));
    // Never opened: the step runs until the test ends it.
    let gate = testkit::Gate::new(env.dir.path());
    spec["steps"]["count"]["command"] =
        json!({ "argv": ["toytool", "use", "--hold-until", gate.path(), "{outputs.out}"] });
    let lock = env.lock(&spec);
    let run = tokio::spawn({
        let engine = env.engine.clone();
        async move { engine.run(&lock, CancellationToken::new()).await }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        // Started, and its orchestrator's liveness recorded.
        if let Some(id) = env.engine.log().latest_run().await.unwrap()
            && env.engine.log().run_last_seen(id).await.unwrap().is_some()
        {
            return (id, run);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the run never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Another orchestrator, on the same database, runs a pipeline.
async fn another_run(env: &Env) {
    let other = engine_at(&env.dir.path().join("other"), &env.db).await;
    std::fs::write(env.dir.path().join("other.fq"), READS).unwrap();
    let lock = env.lock(&env.spec(json!({ "path": "other.fq" })));
    other.run(&lock, CancellationToken::new()).await.unwrap();
}

#[tokio::test]
async fn a_run_whose_orchestrator_died_is_recorded_as_lost() {
    let env = Env::new().await;
    let (first, run) = start_slow_run(&env).await;
    run.abort(); // the orchestrator dies
    let _ = run.await;
    // ... and more than a minute passes.
    let (db, conn) = tokio_postgres::connect(&env.db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    testkit::long_running_pg();
    db.execute(
        "UPDATE elrio_runs SET last_seen = now() - interval '10 minutes' WHERE run_id = $1",
        &[&first.to_string()],
    )
    .await
    .unwrap();
    another_run(&env).await;
    let events = history(&env.engine, first).await;
    match events.last() {
        Some(Event::RunLost { host, last_seen_ms }) => {
            assert!(!host.is_empty());
            let ten_minutes_ago = chrono_ms() - 10 * 60 * 1000;
            assert!(
                (last_seen_ms - ten_minutes_ago).abs() < 60_000,
                "last seen about 10 minutes ago: {last_seen_ms}"
            );
        }
        other => panic!("the lost run is not recorded as lost: {other:?}"),
    }
}

#[tokio::test]
async fn a_running_run_is_not_recorded_as_lost() {
    let env = Env::new().await;
    let (first, run) = start_slow_run(&env).await;
    another_run(&env).await;
    let events = history(&env.engine, first).await;
    assert!(
        !events.iter().any(|e| matches!(e, Event::RunLost { .. })),
        "{events:#?}"
    );
    run.abort();
}

fn chrono_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap())
        .unwrap()
}

/// The reason the history gives for the first failed task.
fn task_failure(events: &[Event]) -> &FailureReason {
    events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { reason, .. } => Some(reason),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no task failed: {events:#?}"))
}

/// Runs `count` on a local input with `command` in place of its own.
async fn run_count(command: Value) -> Vec<Event> {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("reads.fq"), READS).unwrap();
    let mut spec = env.spec(json!({ "path": "reads.fq" }));
    spec["steps"]["count"]["command"] = command;
    env.run(&env.lock(&spec)).await
}

/// `/dev/full` refuses every write as a full disk does, with the kernel's
/// own ENOSPC. Only Linux has it.
fn has_dev_full() -> bool {
    if cfg!(target_os = "linux") {
        return true;
    }
    eprintln!("skipped: /dev/full, which fails writes as a full disk does, is Linux only");
    false
}

#[tokio::test]
async fn a_step_that_fills_the_disk_fails_as_out_of_disk() {
    if !has_dev_full() {
        return;
    }
    let events =
        run_count(json!({ "argv": ["toytool", "repeat", "{inputs.src}", "1", "/dev/full"] })).await;
    let reason = task_failure(&events);
    assert!(
        matches!(
            reason,
            FailureReason::OutOfDisk {
                free_mb: Some(_),
                ..
            }
        ),
        "{reason:?}"
    );
    assert!(
        reason.to_string().starts_with("ran out of disk ("),
        "{reason}"
    );
}

#[tokio::test]
async fn out_of_disk_is_named_instead_of_a_missing_output() {
    if !has_dev_full() {
        return;
    }
    // The tool hits the full disk, but the step still exits 0, so its
    // output is simply missing.
    let events =
        run_count(json!({ "script": "toytool repeat {inputs.src} 1 /dev/full || true" })).await;
    let reason = task_failure(&events);
    assert!(
        matches!(reason, FailureReason::OutOfDisk { .. }),
        "{reason:?}"
    );
}

#[tokio::test]
async fn a_tool_error_quotes_the_last_error_line_of_its_log() {
    let events = run_count(json!({ "script":
        "toytool say stderr 'loading index' 'ERROR: the index was built for a different salmon version' 'exiting' && toytool fail 1"
    }))
    .await;
    let reason = task_failure(&events);
    assert_eq!(
        *reason,
        FailureReason::Exited {
            code: 1,
            last_error: Some("ERROR: the index was built for a different salmon version".into()),
        }
    );
    assert_eq!(
        reason.to_string(),
        "exited with code 1: ERROR: the index was built for a different salmon version"
    );
}

#[test]
fn a_nearly_full_disk_counts_as_out_of_disk() {
    use engine::failure::{Disk, Evidence, name_cause};
    let exited = FailureReason::Exited {
        code: 1,
        last_error: None,
    };
    // 500 MiB free on a 100 GiB disk is under 1%, even with nothing in the log.
    let nearly_full = Evidence {
        logs: &["sort: write failed"],
        disk: Some(Disk {
            free_bytes: 500 << 20,
            total_bytes: 100 << 30,
        }),
        scratch_peak_bytes: Some(61_200 << 20),
    };
    let reason = name_cause(exited.clone(), &nearly_full);
    assert_eq!(
        reason.to_string(),
        "ran out of disk (61,200 MB used, 500 MB free)"
    );
    // 2 GiB free is not.
    let roomy = Evidence {
        logs: &[],
        disk: Some(Disk {
            free_bytes: 2 << 30,
            total_bytes: 100 << 30,
        }),
        scratch_peak_bytes: None,
    };
    assert_eq!(name_cause(exited.clone(), &roomy), exited);
}

/// A step of `toytool` that turns `input` to upper case, once the file
/// `hold` is there if one is given.
fn upper(input: &str, hold: Option<&Path>) -> Value {
    let mut argv = vec!["toytool".to_owned(), "case".into()];
    if let Some(gate) = hold {
        argv.extend(["--hold-until".into(), gate.display().to_string()]);
    }
    argv.extend(["upper", "{inputs.src}", "{outputs.out}"].map(String::from));
    json!({
        "env": { "process": {} },
        "command": { "argv": argv },
        "inputs": { "src": { "from": input } },
        "outputs": { "out": { "path": "out.txt" } }
    })
}

/// A run whose reads cannot be copied, beside a genome that can. Its first
/// index step is still running when the copy fails, and another follows it.
fn index_beside_reads(gate: &Path) -> Value {
    json!({
        "scheme": 1,
        "inputs": {
            "genome": { "path": "genome.fa" },
            "reads": { "path": "s3://data/reads.fq" }
        },
        "steps": {
            "align": upper("inputs.reads", None),
            "index": upper("inputs.genome", Some(gate)),
            "pack": upper("steps.index.outputs.out", None),
            "report": upper("steps.align.outputs.out", None)
        }
    })
}

/// Runs `lock` on `engine`, and lets its held step go once its history says
/// that an input could not be copied.
async fn run_past_a_failed_copy(
    engine: &Engine,
    lock: &Lockfile,
    gate: &Path,
) -> engine::run::RunReport {
    let run = tokio::spawn({
        let (engine, lock) = (engine.clone(), lock.clone());
        async move { engine.run(&lock, CancellationToken::new()).await }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !run.is_finished() {
        if let Some(id) = engine.log().latest_run().await.unwrap() {
            let events = history(engine, id).await;
            let holding = events
                .iter()
                .any(|e| matches!(e, Event::TaskStarted { step, .. } if step.as_str() == "index"));
            if holding && failed_copy(&events).is_some() {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the copy never failed while the other step ran"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(gate, "").unwrap();
    run.await
        .unwrap()
        .expect("a failed input is part of the run's report")
}

fn states(report: &engine::run::RunReport) -> Vec<(&str, &str)> {
    report
        .steps
        .iter()
        .map(|(name, s)| (name.as_str(), s.state))
        .collect()
}

fn skipped(events: &[Event]) -> Vec<(&str, &SkipReason)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::TaskSkipped { step, reason, .. } => Some((step.as_str(), reason)),
            _ => None,
        })
        .collect()
}

/// What a run of [`index_beside_reads`] must leave, wherever it ran.
async fn only_align_and_report_were_skipped(engine: &Engine, report: &engine::run::RunReport) {
    assert_eq!(report.status, RunStatus::Failed);
    assert_eq!(
        states(report),
        [
            ("align", "skipped"),
            ("index", "committed"),
            ("pack", "committed"),
            ("report", "skipped"),
        ]
    );
    let failed: Vec<_> = report.failed_inputs.iter().collect();
    assert!(
        matches!(failed[..], [(s, SourceFailure::Gone { .. })] if s.as_str() == "reads"),
        "{failed:?}"
    );
    let events = history(engine, report.run_id).await;
    assert_eq!(
        skipped(&events),
        [
            (
                "align",
                &SkipReason::InputFailed {
                    source: "reads".parse().unwrap()
                }
            ),
            (
                "report",
                &SkipReason::UpstreamSkipped {
                    upstream: "align".parse().unwrap()
                }
            ),
        ]
    );
    ended_by_reads(&events, |c| matches!(c, SourceFailure::Gone { .. }));
}

#[tokio::test]
async fn a_failed_input_stops_only_the_steps_that_need_it() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("genome.fa"), "acgt\n").unwrap();
    let gate = env.dir.path().join("go");
    let lock = env.lock(&index_beside_reads(&gate));
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let report = run_past_a_failed_copy(&env.engine, &lock, &gate).await;
    only_align_and_report_were_skipped(&env.engine, &report).await;
}

#[tokio::test]
async fn a_failed_input_stops_only_the_steps_that_need_it_on_workers_too() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("genome.fa"), "acgt\n").unwrap();
    let gate = env.dir.path().join("go");
    let lock = env.lock(&index_beside_reads(&gate));
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let name = format!("q-{}", ulid::Ulid::generate());
    let w = worker(&env, &name, worker_cfg("w", Duration::from_secs(10), 3)).await;
    let orch = orchestrator(&env, &name).await;
    let report = run_past_a_failed_copy(&orch, &lock, &gate).await;
    only_align_and_report_were_skipped(&orch, &report).await;
    w.abort();
}

/// Resuming after the input is back runs what was skipped and nothing else.
#[tokio::test]
async fn a_run_resumed_once_its_input_is_back_keeps_what_finished() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("genome.fa"), "acgt\n").unwrap();
    let gate = env.dir.path().join("go");
    let spec = index_beside_reads(&gate);
    let lock = env.lock(&spec);
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let first = run_past_a_failed_copy(&env.engine, &lock, &gate).await;
    env.s3
        .put(&ObjPath::from("reads.fq"), READS.to_vec().into())
        .await
        .unwrap();
    let resume = core_types::reuse::ReusePlan {
        from_run: first.run_id,
        resume: true,
        select: core_types::reuse::Selection::All,
        proposed_by: core_types::reuse::Actor::Operator,
        approved_by: None,
    };
    let second = env
        .engine
        .run_reusing(&env.lock(&spec), Some(resume), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(second.status, RunStatus::Succeeded);
    assert_eq!(second.executed(), ["align", "report"]);
}

/// One sample's reads are gone: the other samples finish, and only what
/// gathers all of them is left out. A step that fails by itself is named too.
#[tokio::test]
async fn a_run_names_every_input_and_step_that_failed() {
    let env = Env::new().await;
    for name in ["a.fq", "b.fq", "c.fq"] {
        env.s3
            .put(&ObjPath::from(name), name.as_bytes().to_vec().into())
            .await
            .unwrap();
    }
    std::fs::write(
        env.dir.path().join("samples.csv"),
        "sample,reads\na,s3://data/a.fq\nb,s3://data/b.fq\nc,s3://data/c.fq\n",
    )
    .unwrap();
    let mut trim = upper("row.reads", None);
    trim["for_each"] = json!("samples");
    let mut broken = upper("inputs.reads", None);
    broken["command"] = json!({ "argv": ["toytool", "fail", "3"] });
    let lock = env.lock(&json!({
        "scheme": 1,
        "inputs": { "reads": { "path": "s3://data/reads.fq" } },
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } },
        "steps": {
            "trim": trim,
            "broken": broken,
            "all": {
                "env": { "process": {} },
                "command": { "script": "toytool concat {outputs.out} t/*" },
                "inputs": { "t": { "from": "steps.trim[*].outputs.out", "stage_as": "t/{key}" } },
                "outputs": { "out": { "path": "all.txt" } }
            }
        }
    }));
    for gone in ["a.fq", "c.fq"] {
        env.s3.delete(&ObjPath::from(gone)).await.unwrap();
    }
    let report = env
        .engine
        .run(&lock, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        states(&report),
        [
            ("all", "skipped"),
            ("broken", "failed"),
            ("trim[a]", "skipped"),
            ("trim[b]", "committed"),
            ("trim[c]", "skipped"),
        ]
    );
    let events = history(&env.engine, report.run_id).await;
    let (status, reason) = run_end(&events);
    assert_eq!(*status, RunStatus::Failed);
    let reason = reason.unwrap();
    let Some(RunFailure::Inputs { failed, steps }) = Some(reason) else {
        panic!("{reason:?}")
    };
    let failed: Vec<&str> = failed.iter().map(|s| s.as_str()).collect();
    assert_eq!(failed, ["samples/a/reads/0", "samples/c/reads/0"]);
    let steps: Vec<&str> = steps.iter().map(|s| s.as_str()).collect();
    assert_eq!(steps, ["broken"]);
    assert_eq!(
        reason.to_string(),
        "could not copy inputs: samples/a/reads/0, samples/c/reads/0; failed steps: broken"
    );
}

/// Every input is part of the run's record, so one that no step reads still
/// counts.
#[tokio::test]
async fn a_failed_input_that_no_step_reads_still_fails_the_run() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("genome.fa"), "acgt\n").unwrap();
    let lock = env.lock(&json!({
        "scheme": 1,
        "inputs": {
            "genome": { "path": "genome.fa" },
            "reads": { "path": "s3://data/reads.fq" }
        },
        "steps": { "index": upper("inputs.genome", None) }
    }));
    assert_eq!(lock.plan.sources.len(), 2, "the plan has both inputs");
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let report = env
        .engine
        .run(&lock, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(states(&report), [("index", "committed")]);
    assert_eq!(report.status, RunStatus::Failed);
    ended_by_reads(&history(&env.engine, report.run_id).await, |c| {
        matches!(c, SourceFailure::Gone { .. })
    });
}

/// A step that a decision left out would not have read the input, so the
/// decision is why it did not run.
#[tokio::test]
async fn a_decision_that_left_a_step_out_is_the_reason_even_if_its_input_failed() {
    let env = Env::new().await;
    std::fs::write(env.dir.path().join("genome.fa"), "seventeen bytes!\n").unwrap();
    let gated = |value: &str| {
        let mut step = upper("inputs.reads", None);
        step["when"] = json!({ "decision": "choose", "equals": value });
        step
    };
    let lock = env.lock(&json!({
        "scheme": 1,
        "inputs": {
            "genome": { "path": "genome.fa" },
            "reads": { "path": "s3://data/reads.fq" }
        },
        "steps": {
            "choose": {
                "kind": "decision",
                "env": { "process": {} },
                "command": { "argv": ["toytool", "decide", "{inputs.src}", "5", "{outputs.decision}"] },
                "inputs": { "src": { "from": "inputs.genome" } },
                "outputs": { "decision": { "path": "decision.json" } }
            },
            "big": gated("big"),
            "small": gated("small")
        }
    }));
    env.s3.delete(&ObjPath::from("reads.fq")).await.unwrap();
    let events = env.run(&lock).await;
    let left: std::collections::BTreeMap<_, _> = skipped(&events).into_iter().collect();
    assert_eq!(
        left["big"],
        &SkipReason::InputFailed {
            source: "reads".parse().unwrap()
        }
    );
    assert_eq!(
        left["small"],
        &SkipReason::DecisionGate {
            decision: "choose".parse().unwrap(),
            recorded: "big".into()
        }
    );
}
