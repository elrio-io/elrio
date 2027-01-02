//! Postgres work queue and distributed runs. Each test gets its own database
//! schema (`testkit::fresh_db`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Event, FailureReason, RunStatus};
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::ids::{AttemptId, RunId};
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::queue::{Capacity, Heartbeat, PgQueue, Placement, QueueDispatcher, Takes};
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{AttemptOutcome, Engine, Job, TaskSpec};
use engine::worker::{WorkerConfig, run_worker};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

async fn queue(url: &str, name: &str) -> Arc<PgQueue> {
    Arc::new(PgQueue::connect(url, name).await.unwrap())
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy")
}

fn executor() -> Arc<ProcessExecutor> {
    Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )))
}

/// An engine rooted at `root` (local blob store, scratch and event log).
async fn engine_at(root: &Path, db: &str) -> Engine {
    common::open(root, None, db, executor(), 64).await.unwrap()
}

fn spec_value() -> Value {
    serde_json::from_slice(&std::fs::read(fixture().join("spec.json")).unwrap()).unwrap()
}

fn lock(dir: &Path, spec: &Value) -> Lockfile {
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::copy(fixture().join("data/words.txt"), dir.join("data/words.txt")).unwrap();
    let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .unwrap()
}

fn dummy_spec(step: &str) -> TaskSpec {
    let mut identity: core_types::identity::TaskIdentity = serde_json::from_value(json!({
        "scheme": 2,
        "env_lock": {"executor": {"process": {}}, "sandbox_profile": 3, "hermetic": false},
        "command": {"argv": ["true"]},
        "inputs": {}, "params": {}, "outputs": {}
    }))
    .unwrap();
    identity.scheme = core_types::identity::IDENTITY_SCHEME;
    identity.env_lock.sandbox_profile = core_types::identity::SANDBOX_PROFILE;
    TaskSpec {
        run_id: RunId::new(),
        attempt: AttemptId::new(),
        step: step.parse().unwrap(),
        task_hash: identity.task_hash().unwrap(),
        identity,
        env: core_types::plan::ResolvedEnv::Process {},
        kind: core_types::spec::StepKind::Task,
        resources: Default::default(),
        input_sizes: Default::default(),
        image_ref: None,
    }
}

fn qname() -> String {
    format!("test-{}", ulid::Ulid::generate())
}

#[tokio::test]
async fn claims_are_exclusive_and_results_flow_back() {
    let url = testkit::fresh_db();
    let name = qname();
    let (a, b) = (queue(&url, &name).await, queue(&url, &name).await);
    let spec = dummy_spec("s");
    a.enqueue(&Job::Task(spec.clone())).await.unwrap();

    let lease = Duration::from_secs(30);
    let (ca, cb) = tokio::join!(a.claim("wa", lease, 3), b.claim("wb", lease, 3));
    let (ca, cb) = (ca.unwrap(), cb.unwrap());
    assert!(
        ca.is_some() ^ cb.is_some(),
        "exactly one worker claims the task"
    );
    let (q, worker, claimed) = if let Some(c) = ca {
        (&a, "wa", c)
    } else {
        (&b, "wb", cb.unwrap())
    };
    assert_eq!(claimed.job, Job::Task(spec.clone()));
    assert_eq!(
        q.heartbeat(claimed.id, worker, lease, None).await.unwrap(),
        Heartbeat::Held {
            cancel_requested: false
        }
    );

    let outcome = AttemptOutcome::Cancelled;
    assert!(
        q.complete(claimed.id, worker, &outcome, None, None)
            .await
            .unwrap()
    );
    assert!(
        !q.complete(claimed.id, "someone-else", &outcome, None, None)
            .await
            .unwrap()
    );
    assert_eq!(
        a.results(&[spec.attempt]).await.unwrap(),
        vec![(spec.attempt, outcome, None)]
    );
}

#[tokio::test]
async fn expired_leases_are_reclaimed_and_eventually_fail() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let spec = dummy_spec("s");
    q.enqueue(&Job::Task(spec.clone())).await.unwrap();
    // Leases end only when the test says so, not when a busy machine is slow.
    let lease = Duration::from_secs(30);

    let first = q.claim("w1", lease, 2).await.unwrap().unwrap();
    assert!(
        q.claim("w2", lease, 2).await.unwrap().is_none(),
        "lease still held"
    );
    testkit::expire_lease(&url, &spec.attempt.to_string()); // w1 goes quiet
    let second = q
        .claim("w2", lease, 2)
        .await
        .unwrap()
        .expect("expired lease is reclaimable");
    assert_eq!((second.id, second.claims), (first.id, 2));
    assert_eq!(
        q.heartbeat(first.id, "w1", lease, None).await.unwrap(),
        Heartbeat::Lost
    );
    assert!(
        !q.complete(first.id, "w1", &AttemptOutcome::Cancelled, None, None)
            .await
            .unwrap(),
        "stale result discarded"
    );

    // w2 also disappears: with max_claims = 2 the task now fails.
    testkit::expire_lease(&url, &spec.attempt.to_string());
    assert!(q.claim("w3", lease, 2).await.unwrap().is_none());
    let results = q.results(&[spec.attempt]).await.unwrap();
    assert!(matches!(
        &results[..],
        [(
            _,
            AttemptOutcome::Failed {
                reason: FailureReason::WorkerLost { claims: 2 },
                ..
            },
            _
        )]
    ));
}

#[tokio::test]
async fn cancellation_reaches_queued_and_running_attempts() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let (a, b) = (dummy_spec("a"), dummy_spec("b"));
    q.enqueue(&Job::Task(a.clone())).await.unwrap();
    q.enqueue(&Job::Task(b.clone())).await.unwrap();
    let lease = Duration::from_secs(30);
    let running = q.claim("w", lease, 3).await.unwrap().unwrap();
    assert_eq!(running.job.attempt(), a.attempt);

    q.cancel_attempt(b.attempt).await.unwrap();
    assert_eq!(
        q.results(&[b.attempt]).await.unwrap(),
        vec![(b.attempt, AttemptOutcome::Cancelled, None)]
    );
    q.cancel_attempt(a.attempt).await.unwrap();
    assert_eq!(
        q.heartbeat(running.id, "w", lease, None).await.unwrap(),
        Heartbeat::Held {
            cancel_requested: true
        }
    );
}

fn worker_cfg(id: &str, lease: Duration) -> WorkerConfig {
    WorkerConfig {
        id: id.into(),
        lease,
        max_claims: 3,
        concurrency: 2,
        cpus: 64,
        memory_mb: None,
        poll: Duration::from_millis(100),
        idle_exit: None,
        placement: engine::queue::Placement::Fifo,
        takes: Takes::Any,
        cloud: None,
    }
}

async fn orchestrator(url: &str, name: &str, root: &Path) -> Engine {
    let dispatcher = QueueDispatcher::new(queue(url, name).await, Duration::from_millis(100));
    engine_at(root, url).await.with_dispatcher(dispatcher)
}

#[tokio::test]
async fn distributed_run_matches_local_results() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    let lockfile = lock(tmp.path(), &spec_value());

    // Two workers and the orchestrator share one store directory (the CLI
    // tests cover separate roots with blobs in S3).
    let stop = CancellationToken::new();
    let mut workers = Vec::new();
    for w in ["w1", "w2"] {
        let eng = common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap();
        workers.push(tokio::spawn(run_worker(
            eng,
            queue(&url, &name).await,
            worker_cfg(w, Duration::from_secs(10)),
            stop.clone(),
        )));
    }
    let orch = orchestrator(&url, &name, &store).await;
    let r = orch.run(&lockfile, CancellationToken::new()).await.unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert_eq!(r.executed(), ["count", "repeat", "transform"]);
    let count = r.steps[&"count".parse().unwrap()].outputs[&"out".parse().unwrap()];
    assert_eq!(
        orch.run_blobs(r.run_id)
            .read_verified(&count)
            .await
            .unwrap(),
        b"6 9 51\n"
    );

    stop.cancel();
    let completed: u64 = futures_total(workers).await;
    assert_eq!(
        completed, 3,
        "each task ran exactly once across the workers"
    );
}

async fn futures_total(
    workers: Vec<tokio::task::JoinHandle<engine::run::Result<engine::worker::WorkerStats>>>,
) -> u64 {
    let mut total = 0;
    for w in workers {
        total += w.await.unwrap().unwrap().completed;
    }
    total
}

#[tokio::test]
async fn a_lost_worker_is_replaced_and_the_run_succeeds() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    // `transform` runs until the test has seen worker A take it.
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(tmp.path(), &gated_transform_spec(0, &gate));
    // Long enough that a busy machine's heartbeats always keep it: the test
    // ends worker A's lease itself once A is gone.
    let lease = Duration::from_secs(30);

    // Worker A takes everything, then dies while running `transform`.
    let stop_a = CancellationToken::new();
    let a = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("wa", lease),
        stop_a.clone(),
    ));
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let orch = orch.clone();
        let lockfile = lockfile.clone();
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });

    let q = queue(&url, &name).await;
    let transform_attempt = claimed_attempt(&q, &orch, "transform", "wa").await;
    a.abort(); // no heartbeats, no completion: as if the machine vanished
    let _ = a.await;
    testkit::expire_lease(&url, &transform_attempt.to_string());
    gate.open();

    let b = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("wb", lease),
        CancellationToken::new(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let (state, claims, worker) = q.attempt_state(transform_attempt).await.unwrap().unwrap();
    assert_eq!(
        (state.as_str(), claims, worker.as_deref()),
        ("done", 2, Some("wb"))
    );
    let commits = orch
        .log()
        .run_events(r.run_id)
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event, Event::OutputsCommitted { .. }))
        .count();
    assert_eq!(commits, 3);
    b.abort();
}

#[tokio::test]
/// A worker presumed lost that finishes after all changes nothing the run
/// records (ARCHITECTURE.md §16.2): the queue discards its late result.
async fn a_presumed_lost_workers_late_finish_is_recorded_once() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    // `transform` runs until the test has seen worker A take it.
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(tmp.path(), &gated_transform_spec(0, &gate));
    // Long enough that a busy machine's heartbeats always keep it: the test
    // ends worker A's lease itself once A is gone.
    let lease = Duration::from_secs(30);

    // Worker A takes everything, then dies while running `transform`.
    let stop_a = CancellationToken::new();
    let a = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("wa", lease),
        stop_a.clone(),
    ));
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let orch = orch.clone();
        let lockfile = lockfile.clone();
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });

    let q = queue(&url, &name).await;
    let transform_attempt = claimed_attempt(&q, &orch, "transform", "wa").await;
    a.abort(); // no heartbeats, no completion: as if the machine vanished
    let _ = a.await;
    testkit::expire_lease(&url, &transform_attempt.to_string());
    gate.open();

    let b = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("wb", lease),
        CancellationToken::new(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let (state, claims, worker) = q.attempt_state(transform_attempt).await.unwrap().unwrap();
    assert_eq!(
        (state.as_str(), claims, worker.as_deref()),
        ("done", 2, Some("wb"))
    );
    let commits = orch
        .log()
        .run_events(r.run_id)
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event, Event::OutputsCommitted { .. }))
        .count();
    assert_eq!(commits, 3);

    // Worker A turns out to be alive, and reports its own finish late.
    let client = engine::db::connect(&url).await.unwrap();
    let id: i64 = client
        .query_one(
            "SELECT id FROM elrio_tasks WHERE attempt = $1",
            &[&transform_attempt.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    let late = AttemptOutcome::Committed {
        manifest: core_types::Digest::of_blob(b"a's manifest"),
        blobs: vec![],
    };
    assert!(
        !q.complete(id, "wa", &late, None, None).await.unwrap(),
        "the late result is discarded"
    );
    let transform_results = orch
        .log()
        .run_results(r.run_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.step.as_str() == "transform")
        .collect::<Vec<_>>();
    assert_eq!(transform_results.len(), 1);
    assert_eq!(
        Some(transform_results[0].manifest),
        r.steps[&"transform".parse().unwrap()].manifest,
        "the steps after it read the result the run recorded"
    );
    b.abort();
}

#[tokio::test]
async fn remote_failures_carry_reason_and_stderr() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    let mut spec = spec_value();
    spec["steps"]["transform"]["command"] = json!({"script": "echo boom >&2; exit 5"});
    spec["steps"]["transform"]["params"] = json!({});
    let lockfile = lock(tmp.path(), &spec);
    let w = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("w", Duration::from_secs(10)),
        CancellationToken::new(),
    ));
    let r = orchestrator(&url, &name, &store)
        .await
        .run(&lockfile, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, RunStatus::Failed);
    let f = r.steps[&"transform".parse().unwrap()]
        .failure
        .clone()
        .unwrap();
    assert_eq!(
        f.reason,
        FailureReason::Exited {
            code: 5,
            last_error: None,
        }
    );
    assert_eq!(f.stderr_tail.as_deref(), Some("boom\n"));
    assert_eq!(r.steps[&"count".parse().unwrap()].state, "skipped");
    w.abort();
}

#[tokio::test]
async fn evicted_blobs_leave_the_inventory() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let (a, b) = (
        core_types::Digest::of_blob(b"a"),
        core_types::Digest::of_blob(b"b"),
    );
    q.touch_worker("w").await.unwrap();
    q.report_blobs("w", &[(a, 10, None), (b, 20, None)])
        .await
        .unwrap();
    assert_eq!(q.inventory().await.unwrap(), vec![("w".to_owned(), 30)]);
    q.forget_blobs("w", &[(None, a)]).await.unwrap();
    assert_eq!(q.inventory().await.unwrap(), vec![("w".to_owned(), 20)]);
    q.retire_worker("w").await.unwrap();
    assert!(q.inventory().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_scale_hook_runs_while_work_waits() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    let lockfile = lock(tmp.path(), &spec_value());
    let calls = tmp.path().join("calls.txt");

    // No workers yet: the hook is what would start them.
    let dispatcher = QueueDispatcher::with_scaling(
        queue(&url, &name).await,
        Duration::from_millis(50),
        Some(engine::queue::ScaleHook {
            command: format!(
                "echo $ELRIO_OUTSTANDING $ELRIO_OUTSTANDING_CPUS $ELRIO_VERSION \"$ELRIO_OUTSTANDING_STEPS\" >> '{}'",
                calls.display()
            ),
            every: Duration::from_secs(3600),
            on_failure: None,
        }),
    );
    let orch = engine_at(&store, &url).await.with_dispatcher(dispatcher);
    let run = tokio::spawn({
        let lockfile = lockfile.clone();
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while std::fs::read_to_string(&calls)
        .unwrap_or_default()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "the scale hook never ran");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let line = std::fs::read_to_string(&calls).unwrap();
    let fields: Vec<&str> = line.lines().next().unwrap().split(' ').collect();
    let first: Vec<usize> = fields[..2].iter().map(|n| n.parse().unwrap()).collect();
    // The version the waiting jobs need, so the pool starts workers of it.
    assert_eq!(fields[2], core_types::VERSION);
    // Jobs, and the CPUs they request (the toy steps ask for one each).
    assert!(first[0] >= 1);
    assert_eq!(first[1], first[0]);
    // And by what they ask for, so that it starts machines of the right size.
    let asked: Vec<engine::queue::Asked> = serde_json::from_str(fields[3]).unwrap();
    let jobs: u64 = asked.iter().map(engine::queue::Asked::jobs).sum();
    assert_eq!(jobs, first[0] as u64);
    assert!(
        asked.iter().all(|a| a.cpus == 1 && a.running == 0),
        "{asked:?}"
    );

    // A worker then appears and the run completes.
    let stop = CancellationToken::new();
    let w = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        worker_cfg("w", Duration::from_secs(10)),
        stop.clone(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    stop.cancel();
    w.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unreadable_job_fails_without_taking_the_worker_down() {
    let url = testkit::fresh_db();
    let name = qname();
    let q = queue(&url, &name).await;
    let good = dummy_spec("good");
    q.enqueue(&Job::Task(good.clone())).await.unwrap();
    // A row in a format this elrio cannot read, e.g. from an older version.
    let client = engine::db::connect(&url).await.unwrap();
    let bad = AttemptId::new();
    client
        .execute(
            "INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state)
             VALUES ($1, $2, $3, 'x', 'old', '{\"not\": \"a job\"}'::jsonb, 'queued')",
            &[&name, &RunId::new().to_string(), &bad.to_string()],
        )
        .await
        .unwrap();

    let lease = Duration::from_secs(10);
    let first = q.claim("w", lease, 3).await.unwrap().unwrap();
    assert_eq!(first.job, Job::Task(good));
    assert!(q.claim("w", lease, 3).await.unwrap().is_none());
    let (state, _, _) = q.attempt_state(bad).await.unwrap().unwrap();
    assert_eq!(state, "done");
    let results = q.results(&[bad]).await.unwrap();
    assert!(
        matches!(&results[0].1, AttemptOutcome::Failed { reason: FailureReason::Engine { message }, .. } if message.starts_with("unreadable job")),
        "{results:?}"
    );
}

#[tokio::test]
async fn only_the_orchestrator_in_charge_can_queue_a_step() {
    use engine::run::Dispatcher;
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let step = dummy_spec("s");
    let (run, attempt) = (step.run_id, step.attempt);
    // The run was taken over once.
    testkit::sql(
        &url,
        &format!(
            "INSERT INTO elrio_runs (run_id, host, last_seen, token) VALUES ('{run}', 'new', now(), 2)"
        ),
    );
    let steps = QueueDispatcher::new(q.clone(), Duration::from_millis(50));
    let job = Job::Task(step);
    let old = steps.dispatch(job.clone(), Some(1), CancellationToken::new());
    let old = tokio::time::timeout(Duration::from_secs(30), old).await;
    let old = old.expect("the old one's step was queued").unwrap_err();
    assert!(old.is_replaced(), "{old:?}");
    assert!(q.attempt_state(attempt).await.unwrap().is_none());

    let new = tokio::spawn(async move {
        let _ = steps.dispatch(job, Some(2), CancellationToken::new()).await;
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while q.attempt_state(attempt).await.unwrap().is_none() {
        assert!(Instant::now() < deadline, "the new one's step is not there");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    new.abort();
}

#[tokio::test]
async fn jobs_of_a_lost_run_are_cancelled_not_run() {
    let url = testkit::fresh_db();
    let name = qname();
    let q = queue(&url, &name).await;
    let log = engine::eventlog::EventLog::connect(&url).await.unwrap();
    let (lost, live) = (dummy_spec("lost"), dummy_spec("live"));
    log.run_alive(lost.run_id, "gone").await.unwrap();
    log.run_alive(live.run_id, "here").await.unwrap();
    testkit::long_running_pg();
    let client = engine::db::connect(&url).await.unwrap();
    client
        .execute(
            "UPDATE elrio_runs SET last_seen = now() - interval '5 minutes' WHERE run_id = $1",
            &[&lost.run_id.to_string()],
        )
        .await
        .unwrap();
    q.enqueue(&Job::Task(lost.clone())).await.unwrap();
    q.enqueue(&Job::Task(live.clone())).await.unwrap();

    // Long enough that no claim lapses however busy the machine is.
    let lease = Duration::from_secs(300);
    let claimed = q.claim("w", lease, 3).await.unwrap().unwrap();
    assert_eq!(claimed.job, Job::Task(live));
    assert!(q.claim("w", lease, 3).await.unwrap().is_none());
    assert_eq!(
        q.results(&[lost.attempt]).await.unwrap(),
        vec![(lost.attempt, AttemptOutcome::Cancelled, None)]
    );
}

#[tokio::test]
async fn a_running_engine_records_liveness() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let lockfile = lock(tmp.path(), &spec_value());
    let eng = engine_at(&tmp.path().join("store"), &url).await;
    let r = eng.run(&lockfile, CancellationToken::new()).await.unwrap();
    let seen = eng.log().run_last_seen(r.run_id).await.unwrap().unwrap();
    assert!(seen.ago_s < 30.0, "{seen:?}");
}

#[tokio::test]
async fn workers_claim_only_what_fits() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let run = RunId::new(); // one run, so fair shares play no part
    let sized = |step: &str, cpus: u32, memory_mb: u64| {
        let mut s = dummy_spec(step);
        s.run_id = run;
        s.resources.cpus = cpus;
        s.resources.memory_mb = memory_mb;
        s
    };
    let big = sized("big", 4, 1000);
    let huge = sized("huge", 16, 1000); // more CPUs than any worker
    let hungry = sized("hungry", 1, 14_000);
    for s in [&big, &huge, &hungry] {
        q.enqueue(&Job::Task(s.clone())).await.unwrap();
    }
    let cap = |free_cpus, free_mem| Capacity {
        total_cpus: 8,
        free_cpus,
        total_memory_mb: Some(16_000),
        free_memory_mb: Some(free_mem),
        takes: Takes::Any,
    };
    let claim = |c: Capacity| {
        let q = q.clone();
        async move {
            q.claim_with("w", Duration::from_secs(10), 3, Placement::Fifo, Some(c))
                .await
                .unwrap()
                .map(|c| c.job.label())
        }
    };

    // 3 CPUs free: nothing fits but the 1-CPU job, and it needs 14 GB.
    assert_eq!(claim(cap(3, 10_000)).await, None);
    assert_eq!(claim(cap(3, 16_000)).await.as_deref(), Some("hungry"));
    // 4 free: the 4-CPU job. The 16-CPU one needs the whole machine...
    assert_eq!(claim(cap(7, 16_000)).await.as_deref(), Some("big"));
    // ...which it gets when the worker is idle, rather than never running.
    assert_eq!(claim(cap(8, 16_000)).await.as_deref(), Some("huge"));

    // What each takes from an 8-CPU, 16 GB worker.
    let c = cap(8, 16_000);
    assert_eq!(c.take((16, 1000)), (8, 1000));
    assert_eq!(c.take((4, 20_000)), (4, 16_000));
    let untracked = Capacity {
        total_memory_mb: None,
        free_memory_mb: None,
        ..c
    };
    assert_eq!(untracked.take((4, 20_000)), (4, 0));
}

#[tokio::test]
async fn a_worker_smaller_than_its_jobs_still_runs_them() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let q = queue(&url, &name).await;
    let mut attempts = Vec::new();
    for (step, cpus) in [("a", 4), ("b", 3)] {
        let mut s = dummy_spec(step);
        s.resources.cpus = cpus;
        attempts.push(s.attempt);
        q.enqueue(&Job::Task(s)).await.unwrap();
    }
    let stop = CancellationToken::new();
    let w = tokio::spawn(run_worker(
        engine_at(&tmp.path().join("store"), &url).await,
        queue(&url, &name).await,
        WorkerConfig {
            cpus: 2,
            ..worker_cfg("w", Duration::from_secs(10))
        },
        stop.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(20);
    while q.results(&attempts).await.unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "jobs bigger than the worker never ran"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.cancel();
    assert_eq!(w.await.unwrap().unwrap().completed, 2);
}

#[tokio::test]
async fn a_task_killed_during_shutdown_goes_back_to_the_queue() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let q = queue(&url, &name).await;
    // Runs until its machine shuts down, then dies the way a container does.
    // Shutting down a worker does not kill its tasks (the machine does), so
    // the test opens the gate to kill it.
    let gate = testkit::Gate::new(tmp.path());
    let mut spec = dummy_spec("killed");
    spec.identity.command = serde_json::from_value(json!({"script": format!(
        "toytool use --hold-until '{}' /dev/null; exit 143",
        gate.path()
    )}))
    .unwrap();
    spec.task_hash = spec.identity.task_hash().unwrap();
    q.enqueue(&Job::Task(spec.clone())).await.unwrap();

    let shutdown = CancellationToken::new();
    let w = tokio::spawn(run_worker(
        engine_at(&tmp.path().join("store"), &url).await,
        queue(&url, &name).await,
        worker_cfg("w", Duration::from_secs(10)),
        shutdown.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(20);
    while q.attempt_state(spec.attempt).await.unwrap().unwrap().0 != "claimed" {
        assert!(Instant::now() < deadline, "never claimed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel(); // SIGTERM: the machine is going away
    gate.open(); // and the task dies from it
    let stats = w.await.unwrap().unwrap();
    assert_eq!((stats.completed, stats.lost), (0, 1));
    let (state, claims, worker) = q.attempt_state(spec.attempt).await.unwrap().unwrap();
    assert_eq!((state.as_str(), claims, worker), ("queued", 1, None));

    // A job handed back max_claims times fails instead of looping forever.
    assert!(
        q.claim("other", Duration::from_secs(10), 1)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        q.attempt_state(spec.attempt).await.unwrap().unwrap().0,
        "done"
    );
}

/// `transform`, holding 8 MiB of scratch disk for at least `hold_ms` and
/// until `gate` opens.
fn gated_transform_spec(hold_ms: u64, gate: &testkit::Gate) -> Value {
    let mut spec = spec_value();
    spec["steps"]["transform"]["command"] = json!({"argv": [
        "toytool", "use", "--scratch-mb", "8", "--hold-ms", hold_ms.to_string(),
        "--hold-until", gate.path(), "{outputs.out}"
    ]});
    spec["steps"]["transform"]["params"] = json!({});
    spec
}

/// Waits until `step`'s first attempt in the latest run is claimed by
/// `worker`. Hold the step open with a [`testkit::Gate`], or it may end
/// before this sees it.
async fn claimed_attempt(q: &PgQueue, orch: &Engine, step: &str, worker: &str) -> AttemptId {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut seen = None;
    loop {
        assert!(
            Instant::now() < deadline,
            "{step} never claimed by {worker}; last seen: {seen:?}"
        );
        if let Some(run_id) = orch.log().latest_run().await.unwrap()
            && let Some(att) = q.attempts_for(run_id, step).await.unwrap().first().copied()
        {
            seen = q.attempt_state(att).await.unwrap();
            if let Some((state, _, Some(w))) = &seen
                && state == "claimed"
                && w == worker
            {
                return att;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Waits for a reading of `attempt` holding 8 MiB of scratch disk to reach
/// the queue, with the worker's heartbeat (a third of its lease).
async fn scratch_reading(q: &PgQueue, attempt: AttemptId) -> core_types::usage::Usage {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "no reading reached the queue");
        if let Some(u) = q.usage(attempt).await.unwrap()
            && u.scratch_peak_bytes.is_some_and(|f| f.value >= 8 << 20)
        {
            return u;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn the_latest_reading_goes_with_each_heartbeat() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(tmp.path(), &gated_transform_spec(1000, &gate));
    // Readings ride on heartbeats, every third of the lease (10 s here). A
    // shorter lease would beat faster, but a busy machine could then lose
    // its own task by being slow.
    let lease = Duration::from_secs(30);
    let worker = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap()
            .with_reading_interval(Duration::from_millis(100)),
        queue(&url, &name).await,
        worker_cfg("w", lease),
        CancellationToken::new(),
    ));
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let (orch, lockfile) = (orch.clone(), lockfile.clone());
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });

    // While it runs, the queue holds a reading taken during the run.
    let q = queue(&url, &name).await;
    let attempt = claimed_attempt(&q, &orch, "transform", "w").await;
    let live = scratch_reading(&q, attempt).await;
    assert!(!live.complete, "{live:?}");
    assert_eq!(
        q.attempt_state(attempt).await.unwrap().unwrap().0,
        "claimed",
        "the reading arrived while the step was still running"
    );
    gate.open();

    // Once done, the history holds its final usage.
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let events = orch.log().run_events(r.run_id).await.unwrap();
    let usage = events
        .iter()
        .find_map(|e| match &e.event {
            Event::AttemptMeasured {
                attempt: a, usage, ..
            } if *a == attempt => Some(usage),
            _ => None,
        })
        .expect("the worker's attempt has usage in the history");
    assert!(usage.complete, "{usage:?}");
    assert!(usage.wall_ms >= 1000, "{usage:?}");
    worker.abort();
}

#[tokio::test]
async fn the_last_reading_survives_a_lost_worker() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    // `transform` runs until its worker is lost.
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(tmp.path(), &gated_transform_spec(0, &gate));
    // Long enough that a busy machine's heartbeats always keep it: the test
    // ends worker A's lease itself once A is gone.
    let lease = Duration::from_secs(30);
    let a = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap()
            .with_reading_interval(Duration::from_millis(100)),
        queue(&url, &name).await,
        worker_cfg("wa", lease),
        CancellationToken::new(),
    ));
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let (orch, lockfile) = (orch.clone(), lockfile.clone());
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    let q = queue(&url, &name).await;
    let attempt = claimed_attempt(&q, &orch, "transform", "wa").await;
    scratch_reading(&q, attempt).await;
    a.abort(); // as if the machine vanished
    let _ = a.await;
    testkit::expire_lease(&url, &attempt.to_string());

    // A worker that allows one claim fails the step as lost.
    let mut cfg = worker_cfg("wb", lease);
    cfg.max_claims = 1;
    let b = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        cfg,
        CancellationToken::new(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Failed, "{r:#?}");
    let events = orch.log().run_events(r.run_id).await.unwrap();
    let at = events
        .iter()
        .position(
            |e| matches!(&e.event, Event::AttemptMeasured { attempt: a, .. } if *a == attempt),
        )
        .expect("the lost attempt has usage in the history");
    let Event::AttemptMeasured { usage, .. } = &events[at].event else {
        unreachable!()
    };
    assert!(
        !usage.complete,
        "a lost worker's usage is incomplete: {usage:?}"
    );
    assert!(
        usage.scratch_peak_bytes.is_some_and(|f| f.value >= 8 << 20),
        "{usage:?}"
    );
    assert!(matches!(
        &events[at + 1].event,
        Event::TaskFailed {
            reason: FailureReason::WorkerLost { .. },
            ..
        }
    ));
    b.abort();
    gate.open();
}

/// Runs `transform` on worker "wa", which prints a line and is then lost
/// mid-step; a second worker fails the step as lost. Returns the history
/// and the lost attempt, with the temporary directory holding the store.
async fn lose_a_worker_mid_step() -> (tempfile::TempDir, Engine, Vec<Event>, AttemptId) {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    // `transform` runs until its worker is lost.
    let gate = testkit::Gate::new(tmp.path());
    let mut spec = spec_value();
    spec["steps"]["transform"]["command"] = json!({"script": format!(
        "toytool say stderr 'loading index' && toytool use --scratch-mb 8 --hold-until '{}' {{outputs.out}}",
        gate.path()
    )});
    spec["steps"]["transform"]["params"] = json!({});
    let lockfile = lock(tmp.path(), &spec);
    // Long enough that a busy machine's heartbeats always keep it: the test
    // ends worker A's lease itself once A is gone.
    let lease = Duration::from_secs(30);
    let a = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap()
            .with_reading_interval(Duration::from_millis(100))
            .with_ship_interval(Duration::from_millis(100)),
        queue(&url, &name).await,
        worker_cfg("wa", lease),
        CancellationToken::new(),
    ));
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let (orch, lockfile) = (orch.clone(), lockfile.clone());
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    let q = queue(&url, &name).await;
    let attempt = claimed_attempt(&q, &orch, "transform", "wa").await;
    let live = engine::live::Live::connect(&url).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let pieces = live.pieces_since(attempt, 0).await.unwrap();
        let readings = live.readings_since(attempt, 0).await.unwrap();
        if pieces.iter().any(|p| p.bytes.starts_with(b"loading index")) && readings.len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "the line never left the machine");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    a.abort(); // as if the machine vanished
    let _ = a.await;
    testkit::expire_lease(&url, &attempt.to_string());

    let mut cfg = worker_cfg("wb", lease);
    cfg.max_claims = 1;
    let b = tokio::spawn(run_worker(
        common::open(&store, None, &url, executor(), 4)
            .await
            .unwrap(),
        queue(&url, &name).await,
        cfg,
        CancellationToken::new(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Failed, "{r:#?}");
    b.abort();
    gate.open();
    let events = orch
        .log()
        .run_events(r.run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    (tmp, orch, events, attempt)
}

fn lost_logs(events: &[Event], attempt: AttemptId) -> &Event {
    events
        .iter()
        .find(|e| matches!(e, Event::AttemptLogged { attempt: a, .. } if *a == attempt))
        .unwrap_or_else(|| panic!("the lost attempt has no saved logs: {events:#?}"))
}

#[tokio::test]
async fn a_lost_workers_log_survives_up_to_its_last_piece() {
    let (_tmp, orch, events, attempt) = lose_a_worker_mid_step().await;
    let Event::AttemptLogged {
        stderr: Some(saved),
        complete,
        ..
    } = lost_logs(&events, attempt)
    else {
        panic!("no saved error log")
    };
    assert!(!complete, "a lost worker's log is incomplete");
    let text = engine::live::read_saved(orch.logs(), saved).await.unwrap();
    assert_eq!(text, b"loading index\n");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TaskFailed { reason: FailureReason::WorkerLost { .. }, attempt: Some(a), .. } if *a == attempt
    )));
    assert!(
        !orch.live().has_rows(attempt).await.unwrap(),
        "rows are removed"
    );
}

#[tokio::test]
async fn a_lost_workers_readings_are_kept() {
    let (_tmp, orch, events, attempt) = lose_a_worker_mid_step().await;
    let Event::AttemptLogged {
        readings: Some(saved),
        ..
    } = lost_logs(&events, attempt)
    else {
        panic!("no saved readings")
    };
    let bytes = engine::live::read_saved(orch.logs(), saved).await.unwrap();
    let readings = engine::live::parse_readings(&bytes);
    assert!(readings.len() >= 2, "{} readings", readings.len());
    assert!(
        readings
            .iter()
            .any(|r| r.reading.scratch_bytes.is_some_and(|f| f.value >= 8 << 20)),
        "the readings from before the machine was lost"
    );
}

/// A stand-in for a machine's metadata address: IMDSv2's token, then AWS's
/// spot notice if `notice` is given, else 404 as when there is none.
async fn metadata_server(notice: Option<&'static str>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            let request = String::from_utf8_lossy(&request).to_string();
            let (status, body) = if request.starts_with("PUT /latest/api/token ")
                && request.contains("X-aws-ec2-metadata-token-ttl-seconds:")
            {
                ("200 OK", "token-1")
            } else if request.starts_with("GET /latest/meta-data/spot/instance-action ")
                && request.contains("X-aws-ec2-metadata-token: token-1")
            {
                match notice {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", ""),
                }
            } else {
                ("401 Unauthorized", "")
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    address
}

const SPOT_NOTICE: &str = r#"{"action": "terminate", "time": "2026-11-12T14:02:00Z"}"#;

/// AWS's notices, read from `address`. The limit is long, so a busy
/// machine's slow round trip is not mistaken for no notice.
fn aws_at(address: String) -> engine::cloud::CloudNotices {
    engine::cloud::CloudNotices {
        address,
        ..engine::cloud::CloudNotices::of(core_types::event::Cloud::Aws)
    }
    .with_limit(Duration::from_secs(30))
}

#[tokio::test]
async fn an_aws_spot_notice_is_read_from_the_machines_own_address() {
    use core_types::event::{Cloud, ReclaimNotice};
    use engine::cloud::reclaim_notice;
    let with = aws_at(metadata_server(Some(SPOT_NOTICE)).await);
    assert_eq!(
        reclaim_notice(&with).await,
        Some(ReclaimNotice {
            cloud: Cloud::Aws,
            action: "terminate".into(),
            time: "2026-11-12T14:02:00Z".into(),
        })
    );
    // No notice yet: AWS answers 404.
    let without = aws_at(metadata_server(None).await);
    assert_eq!(reclaim_notice(&without).await, None);
    // Nothing answering at all, as on a laptop, is no notice either.
    let nobody = aws_at("127.0.0.1:9".into());
    assert_eq!(reclaim_notice(&nobody).await, None);
}

/// Runs a worker on `name` until it claims `attempt`, then shuts it down
/// as its machine would, opening `gate` so the task dies from SIGTERM and
/// is handed back. Closes `gate` again once it is.
async fn shut_down_while_running(
    url: &str,
    name: &str,
    store: &Path,
    attempt: AttemptId,
    gate: &testkit::Gate,
    mut cfg: WorkerConfig,
    cloud: Option<engine::cloud::CloudNotices>,
) {
    cfg.cloud = cloud;
    let q = queue(url, name).await;
    let shutdown = CancellationToken::new();
    let w = tokio::spawn(run_worker(
        common::open(store, None, url, executor(), 4)
            .await
            .unwrap()
            .with_reading_interval(Duration::from_millis(100)),
        queue(url, name).await,
        cfg,
        shutdown.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(20);
    while q.attempt_state(attempt).await.unwrap().unwrap().0 != "claimed" {
        assert!(Instant::now() < deadline, "never claimed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel(); // SIGTERM: the machine is going away
    gate.open();
    let stats = w.await.unwrap().unwrap();
    gate.close();
    assert_eq!((stats.completed, stats.lost), (0, 1));
}

#[tokio::test]
async fn a_task_handed_back_during_shutdown_is_recorded_with_its_last_reading() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    // Holds 8 MiB of scratch disk, then dies the way a container does when
    // its machine shuts down.
    let mut spec = spec_value();
    let gate = testkit::Gate::new(tmp.path());
    spec["steps"]["transform"]["command"] = json!({"script": format!(
        "toytool use --scratch-mb 8 --hold-until '{}' {{outputs.out}} && exit 143",
        gate.path()
    )});
    spec["steps"]["transform"]["params"] = json!({});
    let lockfile = lock(tmp.path(), &spec);
    let orch = orchestrator(&url, &name, &store).await;
    let run = tokio::spawn({
        let (orch, lockfile) = (orch.clone(), lockfile.clone());
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    let notices = aws_at(metadata_server(Some(SPOT_NOTICE)).await);
    let mut cfg = worker_cfg("wa", Duration::from_secs(10));
    cfg.cloud = Some(notices);
    let shutdown = CancellationToken::new();
    let a = tokio::spawn(run_worker(
        engine_at(&store, &url)
            .await
            .with_reading_interval(Duration::from_millis(100)),
        queue(&url, &name).await,
        cfg,
        shutdown.clone(),
    ));
    let q = queue(&url, &name).await;
    let attempt = claimed_attempt(&q, &orch, "transform", "wa").await;
    scratch_reading(&q, attempt).await;
    shutdown.cancel(); // SIGTERM: the machine is going away
    gate.open(); // and the task dies from it
    let stats = a.await.unwrap().unwrap();
    assert_eq!(stats.lost, 1, "{stats:?}");

    // Another machine takes it; there, the same exit is the task's own failure.
    let b = tokio::spawn(run_worker(
        engine_at(&store, &url).await,
        queue(&url, &name).await,
        worker_cfg("wb", Duration::from_secs(10)),
        CancellationToken::new(),
    ));
    let r = run.await.unwrap().unwrap();
    b.abort();
    assert_eq!(r.status, RunStatus::Failed, "{r:#?}");
    let logged = orch.log().run_events(r.run_id).await.unwrap();
    // The pages and agents read it from the run's view, on the attempt.
    let mut fold = engine::view::RunFold::new(r.run_id);
    for e in &logged {
        fold.apply(e).unwrap();
    }
    let view = fold.into_view();
    let handed_back = &view.steps["transform"].attempts[0].handed_back;
    assert_eq!(handed_back.len(), 1, "{handed_back:?}");
    assert_eq!(handed_back[0].worker, "wa");
    let events: Vec<Event> = logged.into_iter().map(|e| e.event).collect();
    let at = events
        .iter()
        .position(|e| matches!(e, Event::TaskHandedBack { attempt: a, .. } if *a == attempt))
        .unwrap_or_else(|| panic!("no hand-back in the history: {events:#?}"));
    let Event::TaskHandedBack {
        worker,
        notice,
        usage,
        ..
    } = &events[at]
    else {
        unreachable!()
    };
    assert_eq!(worker, "wa");
    let notice = notice.as_ref().expect("AWS's notice is recorded");
    assert_eq!(
        (notice.cloud.to_string().as_str(), notice.action.as_str()),
        ("AWS", "terminate")
    );
    let usage = usage.as_ref().expect("its last reading is recorded");
    assert!(
        usage.scratch_peak_bytes.is_some_and(|f| f.value >= 8 << 20),
        "{usage:?}"
    );
    // It comes before the attempt's logs, usage and end.
    let logged = events
        .iter()
        .position(|e| matches!(e, Event::AttemptLogged { attempt: a, .. } if *a == attempt))
        .unwrap();
    assert!(at < logged, "{events:#?}");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::TaskHandedBack { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_task_reclaimed_three_times_says_so() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("store");
    let name = qname();
    let q = queue(&url, &name).await;
    // Each runs until its machine shuts down, which opens the gate.
    let gate = testkit::Gate::new(tmp.path());
    let killed = |step: &str| {
        let mut spec = dummy_spec(step);
        spec.identity.command = serde_json::from_value(json!({"script": format!(
            "toytool use --hold-until '{}' /dev/null; exit 143",
            gate.path()
        )}))
        .unwrap();
        spec.task_hash = spec.identity.task_hash().unwrap();
        spec
    };
    let lease = Duration::from_secs(10);

    // Taken back by AWS, with notice, 3 times.
    let reclaimed = killed("reclaimed");
    q.enqueue(&Job::Task(reclaimed.clone())).await.unwrap();
    let notices = aws_at(metadata_server(Some(SPOT_NOTICE)).await);
    for i in 0..3 {
        shut_down_while_running(
            &url,
            &name,
            &store,
            reclaimed.attempt,
            &gate,
            worker_cfg(&format!("w{i}"), lease),
            Some(notices.clone()),
        )
        .await;
    }
    assert!(q.claim("other", lease, 3).await.unwrap().is_none());
    let (_, done) = q
        .finished(&[reclaimed.attempt])
        .await
        .unwrap()
        .pop()
        .expect("the task has ended");
    let AttemptOutcome::Failed { reason, .. } = &done.outcome else {
        panic!("{done:?}")
    };
    assert_eq!(*reason, FailureReason::MachineReclaimed { times: 3 });
    assert_eq!(reason.to_string(), "its machine was reclaimed 3 times");
    let workers: Vec<&str> = done.handbacks.iter().map(|h| h.worker.as_str()).collect();
    assert_eq!(workers, ["w0", "w1", "w2"]);
    assert!(done.handbacks.iter().all(|h| h.notice.is_some()));

    // A machine that shut down without notice is a lost machine.
    let shut = killed("shut");
    q.enqueue(&Job::Task(shut.clone())).await.unwrap();
    shut_down_while_running(
        &url,
        &name,
        &store,
        shut.attempt,
        &gate,
        worker_cfg("w3", lease),
        None,
    )
    .await;
    assert!(q.claim("other", lease, 1).await.unwrap().is_none());
    let (_, done) = q.finished(&[shut.attempt]).await.unwrap().pop().unwrap();
    let AttemptOutcome::Failed { reason, .. } = &done.outcome else {
        panic!("{done:?}")
    };
    assert_eq!(*reason, FailureReason::WorkerLost { claims: 1 });
    assert_eq!(done.handbacks.len(), 1);
    assert_eq!(done.handbacks[0].notice, None);
}

#[tokio::test]
async fn a_worker_takes_only_jobs_of_its_own_version() {
    let url = testkit::fresh_db();
    let name = qname();
    // A run on 0.1.12 queues a job; a worker of 0.1.13, started after an
    // upgrade, leaves it for a worker of 0.1.12.
    let old = Arc::new(
        PgQueue::connect(&url, &name)
            .await
            .unwrap()
            .with_version("0.1.12"),
    );
    let new = Arc::new(
        PgQueue::connect(&url, &name)
            .await
            .unwrap()
            .with_version("0.1.13"),
    );
    let spec = dummy_spec("s");
    old.enqueue(&Job::Task(spec.clone())).await.unwrap();
    let lease = Duration::from_secs(30);
    assert!(new.claim("w-new", lease, 3).await.unwrap().is_none());
    let claimed = old.claim("w-old", lease, 3).await.unwrap().unwrap();
    assert_eq!(claimed.job, Job::Task(spec));
}

#[tokio::test]
async fn a_queue_names_its_own_version_by_default() {
    let url = testkit::fresh_db();
    let q = PgQueue::connect(&url, &qname()).await.unwrap();
    assert_eq!(q.version(), core_types::VERSION);
}

// Sharing the machines between runs (ARCHITECTURE.md §14.3, "Fair shares").

/// `n` steps of one run, each asking for `cpus`, queued in order.
async fn queue_run(q: &PgQueue, name: &str, n: usize, cpus: u32) -> (RunId, Vec<AttemptId>) {
    let run = RunId::new();
    let mut attempts = Vec::new();
    for i in 0..n {
        let mut s = dummy_spec(&format!("{name}{i}"));
        s.run_id = run;
        s.resources.cpus = cpus;
        attempts.push(s.attempt);
        q.enqueue(&Job::Task(s)).await.unwrap();
    }
    (run, attempts)
}

/// What an 8-CPU machine with `free` CPUs takes next: its queue id and step.
async fn take(q: &PgQueue, worker: &str, free: u32) -> Option<(i64, String)> {
    let cap = Capacity {
        total_cpus: 8,
        free_cpus: free,
        total_memory_mb: None,
        free_memory_mb: None,
        takes: Takes::Any,
    };
    let lease = Duration::from_secs(300);
    q.touch_worker(worker).await.unwrap();
    q.claim_with(worker, lease, 3, Placement::Fifo, Some(cap))
        .await
        .unwrap()
        .map(|c| (c.id, c.job.label()))
}

async fn taken(q: &PgQueue, worker: &str, free: u32) -> String {
    take(q, worker, free)
        .await
        .map_or("nothing".into(), |(_, step)| step)
}

async fn end(q: &PgQueue, id: i64, worker: &str) {
    let done = AttemptOutcome::Cancelled;
    assert!(q.complete(id, worker, &done, None, None).await.unwrap());
}

#[tokio::test]
async fn a_small_run_gets_the_next_free_room_beside_a_big_one() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "big", 20, 2).await;
    let mut ids = Vec::new();
    for free in [8, 6, 4, 2] {
        ids.push(take(&q, "w", free).await.unwrap().0);
    }
    queue_run(&q, "small", 3, 2).await;
    // The machine is full. The first step to end makes room for the small
    // run, though 16 steps of the big one have waited longer.
    end(&q, ids[0], "w").await;
    assert_eq!(taken(&q, "w", 2).await, "small0");
    // It has its share now, so the rest goes by age as before.
    end(&q, ids[1], "w").await;
    assert_eq!(taken(&q, "w", 2).await, "big4");
}

#[tokio::test]
async fn a_run_is_guaranteed_an_eighth_of_the_machines() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "big", 60, 1).await;
    let workers = ["w1", "w2", "w3"];
    for w in workers {
        for free in (1..=8).rev() {
            take(&q, w, free).await.unwrap();
        }
    }
    queue_run(&q, "small", 10, 1).await;
    // 24 CPUs are busy, so a share is 3, and a little more with each step
    // that starts on the fourth machine: 3.4 when the small run holds 3.
    let mut got = Vec::new();
    for free in (3..=8).rev() {
        got.push(taken(&q, "w4", free).await);
    }
    assert_eq!(
        got,
        ["small0", "small1", "small2", "small3", "big24", "big25"]
    );
}

#[tokio::test]
async fn memory_counts_towards_a_runs_share() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    // Two runs of 1-CPU steps; the first one's take most of a machine's memory.
    let mut ids = Vec::new();
    for (name, memory_mb) in [("hungry", 14_000), ("light", 1_000)] {
        let run = RunId::new();
        for i in 0..4 {
            let mut s = dummy_spec(&format!("{name}{i}"));
            (s.run_id, s.resources.cpus, s.resources.memory_mb) = (run, 1, memory_mb);
            ids.push(q.enqueue(&Job::Task(s)).await.unwrap());
        }
    }
    let claim = |worker: &'static str, free_cpus, free_memory| {
        let q = q.clone();
        async move {
            let cap = Capacity {
                total_cpus: 8,
                free_cpus,
                total_memory_mb: Some(16_000),
                free_memory_mb: Some(free_memory),
                takes: Takes::Any,
            };
            let lease = Duration::from_secs(300);
            q.claim_with(worker, lease, 3, Placement::Fifo, Some(cap))
                .await
                .unwrap()
                .unwrap()
                .job
                .label()
        }
    };
    assert_eq!(claim("w1", 8, 16_000).await, "hungry0");
    assert_eq!(claim("w1", 7, 2_000).await, "light0");
    // One CPU each, but the light run holds an eighth of a machine and the
    // hungry one seven eighths: 1/8 is not under 1/8 of their sum, 1.
    // With one more hungry step running, it is.
    assert_eq!(claim("w2", 8, 16_000).await, "hungry1");
    assert_eq!(claim("w3", 8, 16_000).await, "light1");
}

#[tokio::test]
async fn runs_take_turns_on_a_machine_that_holds_one_step_at_a_time() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "big", 6, 8).await;
    let (id, _) = take(&q, "w", 8).await.unwrap();
    queue_run(&q, "small", 2, 8).await;
    end(&q, id, "w").await;
    // Nothing runs whenever it asks, so nobody seems to hold more.
    let mut order = Vec::new();
    for _ in 0..5 {
        let (id, step) = take(&q, "w", 8).await.unwrap();
        end(&q, id, "w").await;
        order.push(step);
    }
    assert_eq!(order, ["small0", "big1", "small1", "big2", "big3"]);
}

#[tokio::test]
async fn one_machine_keeps_room_for_a_large_step_of_a_waiting_run() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "big", 40, 2).await;
    let mut on_a = Vec::new();
    for free in [8, 6, 4] {
        on_a.push(take(&q, "a", free).await.unwrap().0);
    }
    for free in [8, 6, 4, 2] {
        take(&q, "b", free).await.unwrap();
    }
    // A whole machine, which small steps would never leave free.
    queue_run(&q, "small", 2, 8).await;
    // `a` has least to finish, so it takes nothing more; `b` carries on.
    assert_eq!(taken(&q, "a", 2).await, "nothing");
    assert_eq!(taken(&q, "b", 2).await, "big7");
    for (i, id) in on_a.into_iter().enumerate() {
        assert_eq!(taken(&q, "a", 2 + 2 * i as u32).await, "nothing");
        end(&q, id, "a").await;
    }
    assert_eq!(taken(&q, "a", 8).await, "small0");
    // It has its share, so no machine is kept for its second step.
    assert_eq!(taken(&q, "b", 2).await, "big8");
}

#[tokio::test]
async fn a_machine_keeps_no_room_for_a_step_it_could_not_run() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "small", 1, 8).await;
    let (id, _) = take(&q, "a", 8).await.unwrap();
    let fault = s3_refused();
    assert!(q.release(id, "a", None, Some(&fault), None).await.unwrap());
    queue_run(&q, "big", 40, 2).await;
    assert_eq!(taken(&q, "a", 8).await, "big0");
    assert_eq!(taken(&q, "a", 6).await, "big1");
    assert_eq!(
        taken(&q, "b", 8).await,
        "small0",
        "another machine takes it"
    );
}

fn s3_refused() -> core_types::event::MachineFault {
    core_types::event::MachineFault {
        doing: core_types::event::Doing::SavingResults,
        message: "S3 refused".into(),
    }
}

#[tokio::test]
async fn a_step_handed_back_for_a_fault_is_left_to_others_however_steps_are_placed() {
    let affinity = Placement::Affinity {
        delay: Duration::ZERO,
    };
    for placement in [Placement::Fifo, affinity] {
        let q = queue(&testkit::fresh_db(), &qname()).await;
        let id = q.enqueue(&Job::Task(dummy_spec("align"))).await.unwrap();
        let lease = Duration::from_secs(300);
        let claim = async |worker| {
            let c = q.claim_with(worker, lease, 3, placement, None).await;
            c.unwrap().map(|c| c.id)
        };
        assert_eq!(claim("a").await, Some(id));
        let fault = s3_refused();
        assert!(q.release(id, "a", None, Some(&fault), None).await.unwrap());
        assert_eq!(claim("a").await, None, "{placement:?}");
        assert_eq!(claim("b").await, Some(id), "{placement:?}");
    }
}

#[tokio::test]
async fn a_step_whose_every_machine_failed_says_what_the_last_one_met() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let spec = dummy_spec("align");
    let attempt = spec.attempt;
    let id = q.enqueue(&Job::Task(spec)).await.unwrap();
    let lease = Duration::from_secs(300);
    for worker in ["a", "b"] {
        assert!(q.claim(worker, lease, 2).await.unwrap().is_some());
        let fault = s3_refused();
        assert!(
            q.release(id, worker, None, Some(&fault), None)
                .await
                .unwrap()
        );
    }
    assert!(q.claim("c", lease, 2).await.unwrap().is_none());
    let results = q.results(&[attempt]).await.unwrap();
    let AttemptOutcome::Failed { reason, .. } = &results[0].1 else {
        panic!("{results:?}")
    };
    assert_eq!(
        *reason,
        FailureReason::MachineFault {
            times: 2,
            fault: s3_refused()
        }
    );
}

#[tokio::test]
async fn a_cancelled_step_that_is_handed_back_ends_as_cancelled() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let spec = dummy_spec("align");
    let attempt = spec.attempt;
    let id = q.enqueue(&Job::Task(spec)).await.unwrap();
    let lease = Duration::from_secs(300);
    assert!(q.claim("a", lease, 3).await.unwrap().is_some());
    q.cancel_attempt(attempt).await.unwrap();
    // Its machine is shutting down, or met a fault: either way.
    assert!(q.release(id, "a", None, None, None).await.unwrap());
    let results = q.results(&[attempt]).await.unwrap();
    assert!(matches!(results[0].1, AttemptOutcome::Cancelled));
    assert!(q.claim("b", lease, 3).await.unwrap().is_none());
}

#[tokio::test]
async fn a_run_that_has_its_share_or_is_alone_keeps_no_machine_waiting() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let run = RunId::new();
    for (step, cpus) in [("first", 2), ("large", 8), ("next", 2)] {
        let mut s = dummy_spec(step);
        (s.run_id, s.resources.cpus) = (run, cpus);
        q.enqueue(&Job::Task(s)).await.unwrap();
    }
    assert_eq!(taken(&q, "a", 8).await, "first");
    assert_eq!(taken(&q, "a", 6).await, "next");
}

#[tokio::test]
async fn more_machines_keep_room_if_the_first_is_busy_for_long() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    queue_run(&q, "big", 40, 2).await;
    take(&q, "a", 8).await.unwrap(); // a step that goes on for a day
    for free in [8, 6] {
        take(&q, "b", free).await.unwrap();
    }
    let (small, _) = queue_run(&q, "small", 1, 8).await;
    assert_eq!(taken(&q, "a", 6).await, "nothing");
    assert_eq!(taken(&q, "b", 4).await, "big3");
    testkit::sql(
        &url,
        &format!(
            "UPDATE elrio_tasks SET created_at = now() - interval '11 minutes' WHERE run_id = '{small}'"
        ),
    );
    assert_eq!(taken(&q, "a", 6).await, "nothing");
    assert_eq!(taken(&q, "b", 2).await, "nothing");
}

#[tokio::test]
async fn a_machine_that_takes_no_more_steps_is_not_the_one_that_keeps_room() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let q = queue(&url, &name).await;
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(tmp.path(), &gated_transform_spec(0, &gate));
    let orch = orchestrator(&url, &name, &tmp.path().join("store")).await;
    let run = tokio::spawn({
        let orch = orch.clone();
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    // `leaving` is told to stop in the middle of a 1-CPU step.
    let stop = CancellationToken::new();
    let leaving = tokio::spawn(run_worker(
        engine_at(&tmp.path().join("store"), &url).await,
        queue(&url, &name).await,
        worker_cfg("leaving", Duration::from_secs(30)),
        stop.clone(),
    ));
    claimed_attempt(&q, &orch, "transform", "leaving").await;
    stop.cancel();
    queue_run(&q, "big", 40, 2).await;
    for free in [8, 6] {
        take(&q, "b", free).await.unwrap();
    }
    queue_run(&q, "small", 1, 8).await;
    // It has less to finish than `b`, but will never take the large step.
    let mut more = 0;
    while take(&q, "b", 2).await.is_some() {
        more += 1;
        assert!(more < 30, "`b` never kept room");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!leaving.is_finished());
    gate.open();
    leaving.await.unwrap().unwrap();
    run.abort();
}

/// Two real runs on one real worker: the small one, started second, ends
/// while the big one still has most of its steps to do.
#[tokio::test]
async fn a_small_run_ends_long_before_the_big_one_it_started_beside() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let store = tmp.path().join("store");
    let batch = |dir: &str, samples: usize| {
        let dir = tmp.path().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut csv = String::from("sample,reads\n");
        for i in 0..samples {
            std::fs::write(dir.join(format!("{i}.txt")), format!("sample {i}\n")).unwrap();
            csv.push_str(&format!("s{i},{i}.txt\n"));
        }
        std::fs::write(dir.join("samples.csv"), csv).unwrap();
        let spec = json!({
            "scheme": 1,
            "tables": {"samples": {"path": "samples.csv", "key": "sample", "files": ["reads"]}},
            "steps": {"align": {
                "for_each": "samples",
                "env": {"process": {}},
                "command": {"script": "toytool count {inputs.src} {outputs.out}"},
                "inputs": {"src": {"from": "row.reads", "stage_as": "src/{i}.txt"}},
                "outputs": {"out": {"path": "out.txt"}}
            }}
        });
        let spec: Spec = serde_json::from_value(spec).unwrap();
        resolve(
            &spec,
            ResolveOptions {
                spec_dir: &dir,
                images: &NoImages,
                normalisers: &[],
                remote: &NoRemote,
            },
        )
        .map(common::named)
        .unwrap()
    };
    let (big, small) = (batch("big", 40), batch("small", 2));
    let start = |lockfile: Lockfile, engine: Engine| {
        tokio::spawn(async move { engine.run(&lockfile, CancellationToken::new()).await })
    };
    let queued = |at_least: usize| {
        let url = url.clone();
        async move {
            let client = engine::db::connect(&url).await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                let row = client
                    .query_one(
                        "SELECT count(*) FROM elrio_tasks WHERE state = 'queued'",
                        &[],
                    )
                    .await
                    .unwrap();
                if usize::try_from(row.get::<_, i64>(0)).unwrap() >= at_least {
                    return;
                }
                assert!(Instant::now() < deadline, "the steps were never queued");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    // Both wait in the queue before the worker starts, the big one's first.
    let big = start(big, orchestrator(&url, &name, &store).await);
    queued(40).await;
    let small = start(small, orchestrator(&url, &name, &store).await);
    queued(42).await;
    let stop = CancellationToken::new();
    let worker = tokio::spawn(run_worker(
        engine_at(&store, &url).await,
        queue(&url, &name).await,
        WorkerConfig {
            concurrency: 1,
            ..worker_cfg("w", Duration::from_secs(30))
        },
        stop.clone(),
    ));
    let small = small.await.unwrap().unwrap();
    let big = big.await.unwrap().unwrap();
    assert_eq!(small.status, RunStatus::Succeeded);
    assert_eq!(big.status, RunStatus::Succeeded);
    stop.cancel();
    worker.await.unwrap().unwrap();
    // How many of the big run's steps ended before the small run's last.
    let client = engine::db::connect(&url).await.unwrap();
    let before: i64 = client
        .query_one(
            "SELECT count(*) FROM elrio_tasks WHERE run_id = $1 AND updated_at <
               (SELECT max(updated_at) FROM elrio_tasks WHERE run_id = $2)",
            &[&big.run_id.to_string(), &small.run_id.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    assert!(before <= 3, "{before} of the big run's 40 steps went first");
}

#[tokio::test]
async fn the_scale_hook_is_told_what_all_runs_need() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let q = queue(&url, &name).await;
    // A colleague's run has 20 CPUs' worth of steps waiting, one of another
    // version has some, and a third run lost its orchestrator.
    queue_run(&q, "theirs", 5, 4).await;
    let other = PgQueue::connect(&url, &name).await.unwrap();
    queue_run(&other.with_version("0.0.1"), "older", 1, 4).await;
    let (lost, _) = queue_run(&q, "lost", 1, 4).await;
    let log = engine::eventlog::EventLog::connect(&url).await.unwrap();
    log.run_alive(lost, "gone").await.unwrap();
    testkit::long_running_pg();
    testkit::sql(
        &url,
        &format!(
            "UPDATE elrio_runs SET last_seen = now() - interval '5 minutes' WHERE run_id = '{lost}'"
        ),
    );
    let calls = tmp.path().join("calls.txt");
    let dispatcher = QueueDispatcher::with_scaling(
        q.clone(),
        Duration::from_millis(50),
        Some(engine::queue::ScaleHook {
            command: format!(
                "echo $ELRIO_OUTSTANDING $ELRIO_OUTSTANDING_CPUS >> '{}'",
                calls.display()
            ),
            every: Duration::from_millis(100),
            on_failure: None,
        }),
    );
    let mut mine = dummy_spec("mine");
    mine.resources.cpus = 8;
    let stop = CancellationToken::new();
    let waiting = tokio::spawn({
        let stop = stop.clone();
        async move {
            use engine::run::Dispatcher;
            dispatcher.dispatch(Job::Task(mine), None, stop).await
        }
    });
    // Six steps and 28 CPUs: four machines of 8, not the one it needs alone.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let said = std::fs::read_to_string(&calls).unwrap_or_default();
        if said.lines().any(|l| l == "6 28") {
            break;
        }
        assert!(Instant::now() < deadline, "the hook heard only: {said}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.cancel();
    waiting.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_small_run_is_not_passed_over_for_steps_whose_files_are_here() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let lease = Duration::from_secs(300);
    q.touch_worker("w").await.unwrap();
    // The machine holds what every step of the big run reads.
    let read = core_types::Digest::of_blob(b"a large intermediate");
    q.report_blobs("w", &[(read, 1_000_000, None)])
        .await
        .unwrap();
    let big = RunId::new();
    for i in 0..5 {
        let mut s = dummy_spec(&format!("big{i}"));
        s.run_id = big;
        s.input_sizes.insert(read, 1_000_000);
        q.enqueue(&Job::Task(s)).await.unwrap();
    }
    let placement = Placement::Affinity {
        delay: Duration::from_secs(5),
    };
    let first = q.claim_with("w", lease, 3, placement, None).await.unwrap();
    assert_eq!(first.unwrap().job.label(), "big0");
    queue_run(&q, "small", 2, 1).await;
    let next = q.claim_with("w", lease, 3, placement, None).await.unwrap();
    assert_eq!(next.unwrap().job.label(), "small0");
}

/// Steps of one run, each with its own CPUs and memory.
async fn queue_sized(q: &PgQueue, name: &str, sizes: &[(u32, u64)]) -> Vec<TaskSpec> {
    let run = RunId::new();
    let mut specs = Vec::new();
    for (i, (cpus, memory_mb)) in sizes.iter().enumerate() {
        let mut s = dummy_spec(&format!("{name}{i}"));
        (s.run_id, s.resources.cpus, s.resources.memory_mb) = (run, *cpus, *memory_mb);
        q.enqueue(&Job::Task(s.clone())).await.unwrap();
        specs.push(s);
    }
    specs
}

/// Workers ignore memory unless started with `--memory-gb`, so what a step
/// declares must not count against its run either.
#[tokio::test]
async fn memory_that_workers_do_not_track_changes_no_share() {
    for (older_mb, newer_mb) in [(0, 0), (4000, 4000), (4000, 0), (0, 4000)] {
        let q = queue(&testkit::fresh_db(), &qname()).await;
        queue_sized(&q, "older", &[(1, older_mb); 60]).await;
        let mut running = std::collections::VecDeque::new();
        for w in ["w1", "w2"] {
            for free in (1..=8).rev() {
                let (id, step) = take(&q, w, free).await.unwrap();
                running.push_back((id, step, w));
            }
        }
        queue_sized(&q, "newer", &[(1, newer_mb); 60]).await;
        for _ in 0..32 {
            let (id, _, w) = running.pop_front().unwrap();
            end(&q, id, w).await;
            let (id, step) = take(&q, w, 1).await.unwrap();
            running.push_back((id, step, w));
        }
        let newer = running.iter().filter(|r| r.1.starts_with("newer"));
        // An eighth of 16 CPUs, whoever declares memory.
        assert_eq!(newer.count(), 2, "older {older_mb} MB, newer {newer_mb} MB");
    }
}

#[tokio::test]
async fn a_machine_keeping_room_still_serves_the_same_run_and_those_before_it() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    queue_run(&q, "big", 40, 2).await;
    for free in [8, 6] {
        take(&q, "a", free).await.unwrap();
    }
    for w in ["b", "c"] {
        for free in [8, 6, 4, 2] {
            take(&q, w, free).await.unwrap();
        }
    }
    // `a` keeps room for mid1, which needs a whole machine. The run may use
    // that room for its smaller steps meanwhile.
    queue_sized(&q, "mid", &[(1, 0), (8, 0), (1, 0)]).await;
    assert_eq!(taken(&q, "a", 4).await, "mid0");
    assert_eq!(taken(&q, "a", 3).await, "mid2");
    assert_eq!(taken(&q, "a", 2).await, "nothing");
    // A run that holds nothing comes before one that holds a little.
    queue_run(&q, "new", 1, 2).await;
    assert_eq!(taken(&q, "a", 2).await, "new0");
}

#[tokio::test]
async fn a_run_whose_step_just_ended_has_not_waited_long() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    queue_run(&q, "big", 40, 2).await;
    take(&q, "a", 8).await.unwrap();
    for free in [8, 6] {
        take(&q, "b", free).await.unwrap();
    }
    let small = queue_sized(&q, "small", &[(1, 0), (8, 0)]).await;
    let (id, step) = take(&q, "a", 6).await.unwrap();
    assert_eq!(step, "small0");
    testkit::sql(
        &url,
        &format!(
            "UPDATE elrio_tasks SET created_at = now() - interval '11 minutes' WHERE run_id = '{}'",
            small[0].run_id
        ),
    );
    end(&q, id, "a").await;
    // Its large step was queued 11 minutes ago, but one machine is enough.
    assert_eq!(taken(&q, "a", 6).await, "nothing");
    assert_eq!(taken(&q, "b", 4).await, "big3");
}

#[tokio::test]
async fn a_step_whose_worker_is_lost_does_not_count_towards_its_runs_share() {
    let url = testkit::fresh_db();
    let q = queue(&url, &qname()).await;
    let lease = Duration::from_secs(30);
    let claim = |worker: &'static str| {
        let q = q.clone();
        async move { q.claim(worker, lease, 3).await.unwrap().unwrap() }
    };
    queue_run(&q, "big", 10, 1).await;
    for _ in 0..4 {
        claim("w").await;
    }
    let small = queue_sized(&q, "small", &[(1, 0)]).await;
    assert_eq!(claim("gone").await.job.label(), "small0");
    testkit::expire_lease(&url, &small[0].attempt.to_string());
    // It holds nothing now, so its step comes before the big run's.
    assert_eq!(claim("w").await.job.label(), "small0");
}

// Machines of several sizes (ARCHITECTURE.md §14.3).

/// Queues one step of `run`.
async fn queue_asking(q: &PgQueue, run: RunId, name: &str, cpus: u32, memory_mb: u64) {
    let mut s = dummy_spec(name);
    (s.run_id, s.resources.cpus, s.resources.memory_mb) = (run, cpus, memory_mb);
    q.enqueue(&Job::Task(s)).await.unwrap();
}

/// What a machine of this size takes next with this much free: 32 GB and 64
/// GB ones, of which steps get 29 and 58 GB.
async fn sized_takes(q: &PgQueue, worker: &str, free: (u32, u64)) -> String {
    let (total, smaller) = match worker.starts_with("small") {
        true => ((8, 29_000), None),
        false => ((8, 58_000), Some((8, 29_000))),
    };
    let cap = Capacity {
        total_cpus: total.0,
        free_cpus: free.0,
        total_memory_mb: Some(total.1),
        free_memory_mb: Some(free.1),
        takes: Takes::WhatFits { smaller },
    };
    let lease = Duration::from_secs(300);
    q.touch_sized(worker, Some(total)).await.unwrap();
    q.claim_with(worker, lease, 3, Placement::Fifo, Some(cap))
        .await
        .unwrap()
        .map_or("nothing".into(), |c| c.job.label())
}

#[tokio::test]
async fn a_machine_leaves_a_step_that_does_not_fit_to_a_larger_one() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let run = RunId::new();
    queue_asking(&q, run, "align", 4, 40_000).await;
    queue_asking(&q, run, "wide", 16, 1_000).await;
    assert_eq!(sized_takes(&q, "small", (8, 29_000)).await, "nothing");
    assert_eq!(sized_takes(&q, "large", (8, 58_000)).await, "align");
    assert_eq!(sized_takes(&q, "large2", (8, 58_000)).await, "nothing");
}

#[tokio::test]
async fn a_larger_machine_first_takes_the_steps_that_need_it() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let run = RunId::new();
    for i in 0..3 {
        queue_asking(&q, run, &format!("trim{i}"), 2, 4_000).await;
    }
    queue_asking(&q, run, "align", 4, 40_000).await;
    queue_asking(&q, run, "align2", 4, 40_000).await;
    assert_eq!(sized_takes(&q, "large", (8, 58_000)).await, "align");
    // It keeps the rest of itself for the other, which small steps would fill.
    assert_eq!(sized_takes(&q, "large", (4, 18_000)).await, "nothing");
    assert_eq!(sized_takes(&q, "small", (8, 29_000)).await, "trim0");
    assert_eq!(sized_takes(&q, "large", (8, 58_000)).await, "align2");
    // Nothing waits for it any more, so it helps with the small ones.
    assert_eq!(sized_takes(&q, "large", (4, 18_000)).await, "trim1");
}

#[tokio::test]
async fn another_runs_small_step_gets_its_share_of_a_machine_kept_for_large_ones() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let (large, small) = (RunId::new(), RunId::new());
    queue_asking(&q, large, "align", 4, 40_000).await;
    queue_asking(&q, large, "align2", 4, 40_000).await;
    assert_eq!(sized_takes(&q, "large", (8, 58_000)).await, "align");
    queue_asking(&q, small, "trim", 2, 4_000).await;
    queue_asking(&q, small, "trim2", 2, 4_000).await;
    assert_eq!(sized_takes(&q, "large", (4, 18_000)).await, "trim");
    // That is its share.
    assert_eq!(sized_takes(&q, "large", (2, 14_000)).await, "nothing");
}

#[tokio::test]
async fn a_machine_keeps_no_room_for_a_step_that_never_fits_it() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let (large, small) = (RunId::new(), RunId::new());
    queue_asking(&q, small, "trim", 2, 4_000).await;
    queue_asking(&q, small, "trim2", 2, 4_000).await;
    assert_eq!(sized_takes(&q, "small", (8, 29_000)).await, "trim");
    queue_asking(&q, large, "align", 4, 40_000).await;
    assert_eq!(sized_takes(&q, "small", (6, 25_000)).await, "trim2");
}

#[tokio::test]
async fn a_larger_machine_keeps_room_though_a_smaller_one_has_less_to_finish() {
    let q = queue(&testkit::fresh_db(), &qname()).await;
    let (busy, waits) = (RunId::new(), RunId::new());
    for i in 0..3 {
        queue_asking(&q, busy, &format!("align{i}"), 4, 30_000).await;
    }
    queue_asking(&q, busy, "trim", 1, 1_000).await;
    assert_eq!(sized_takes(&q, "small", (8, 29_000)).await, "trim");
    assert_eq!(sized_takes(&q, "large", (8, 58_000)).await, "align0");
    queue_asking(&q, waits, "index", 8, 50_000).await;
    // Only the larger machine can ever take it, so that one waits.
    assert_eq!(sized_takes(&q, "large", (4, 30_000)).await, "nothing");
}

#[tokio::test]
async fn a_worker_whose_place_a_larger_machine_needs_finishes_its_step_and_leaves() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = qname();
    let q = queue(&url, &name).await;
    let gate = testkit::Gate::new(tmp.path());
    let held = |step: &str| {
        let mut s = dummy_spec(step);
        // Ends as one that is killed does, which is no reason to hand it
        // back: this machine is not going away under it.
        let hold = format!(
            "toytool use --hold-until '{}' /dev/null; exit 143",
            gate.path()
        );
        s.identity.command = serde_json::from_value(json!({ "script": hold })).unwrap();
        s.task_hash = s.identity.task_hash().unwrap();
        s
    };
    let (now, later) = (held("now"), held("later"));
    q.enqueue(&Job::Task(now.clone())).await.unwrap();
    let cfg = WorkerConfig {
        takes: Takes::WhatFits { smaller: None },
        cpus: 8,
        memory_mb: Some(29_000),
        ..worker_cfg("i-1", Duration::from_secs(3))
    };
    let w = tokio::spawn(run_worker(
        engine_at(&tmp.path().join("store"), &url).await,
        queue(&url, &name).await,
        cfg,
        CancellationToken::new(),
    ));
    let state = async |s: &TaskSpec| q.attempt_state(s.attempt).await.unwrap().unwrap().0;
    let deadline = Instant::now() + Duration::from_secs(20);
    while state(&now).await != "claimed" {
        assert!(Instant::now() < deadline, "never claimed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let machines = engine::machines::Machines::connect(&url).await.unwrap();
    assert_eq!(machines.make_room(&["i-1".to_owned()]).await.unwrap(), 1);
    // Once it has signed off, it takes nothing more.
    let gone = "SELECT count(*)::text FROM elrio_workers";
    while testkit::sql(&url, gone) != ["0"] {
        assert!(Instant::now() < deadline, "it never signed off");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    q.enqueue(&Job::Task(later.clone())).await.unwrap();
    gate.open();
    let stats = tokio::time::timeout(Duration::from_secs(30), w).await;
    let stats = stats.expect("it leaves").unwrap().unwrap();
    assert_eq!((stats.completed, stats.lost), (1, 0));
    assert_eq!(state(&now).await, "done");
    assert_eq!(state(&later).await, "queued");
}
