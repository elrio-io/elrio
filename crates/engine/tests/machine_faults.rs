//! A machine's fault is not the step's (ARCHITECTURE.md §14.3). Each test
//! breaks a machine or its way to the store, then checks that the step's work
//! is not lost, that another machine gets the step, and that the history says
//! what really happened.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Doing, Event, FailureReason, MachineFault, RunFailure, RunStatus};
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, NoImages, NoRemote,
};
use core_types::identity::EnvLock;
use core_types::ids::RunId;
use core_types::logs::Stream;
use core_types::plan::{Lockfile, ResolvedEnv};
use core_types::spec::Spec;
use engine::queue::{PgQueue, Placement, QueueDispatcher};
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use engine::worker::{WorkerConfig, WorkerStats, run_worker};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};
use testkit::flaky::Flaky;

fn process() -> Arc<ProcessExecutor> {
    Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )))
}

/// A machine whose container runtime is broken.
#[derive(Debug)]
struct Broken(Arc<ProcessExecutor>);

#[async_trait::async_trait]
impl Executor for Broken {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        self.0.env_lock(env)
    }

    async fn execute(
        &self,
        _: ExecRequest,
        _: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        Err(ExecError::Runtime(
            "Cannot connect to the Docker daemon (injected)".into(),
        ))
    }
}

/// A database, a fake S3 that is the store, and a queue.
struct Env {
    dir: tempfile::TempDir,
    db: String,
    s3: Arc<Flaky>,
    queue: String,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            db: testkit::fresh_db(),
            s3: Flaky::new(),
            queue: format!("q-{}", ulid::Ulid::generate()),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The engine of machine `name`, which reaches the store through `s3`.
    async fn machine(&self, name: &str, s3: &Arc<Flaky>, executor: Arc<dyn Executor>) -> Engine {
        let root = self.path(name);
        let remote = cas::RemoteStore::new(s3.clone(), "store", root.join("download")).unwrap();
        common::open_remote(&root, remote, None, &self.db, executor, 16)
            .await
            .unwrap()
            .with_retry_pauses(vec![Duration::from_millis(20); 3])
            .with_ship_interval(Duration::from_millis(50))
    }

    async fn pg_queue(&self) -> PgQueue {
        PgQueue::connect(&self.db, &self.queue).await.unwrap()
    }

    async fn orchestrator(&self) -> Engine {
        let queue = Arc::new(self.pg_queue().await);
        self.machine("orchestrator", &self.s3, process())
            .await
            .with_dispatcher(QueueDispatcher::new(queue, Duration::from_millis(50)))
    }

    fn lock(&self, steps: Value) -> Lockfile {
        let spec: Spec = serde_json::from_value(json!({ "scheme": 1, "steps": steps })).unwrap();
        common::named(
            resolve(
                &spec,
                ResolveOptions {
                    spec_dir: self.dir.path(),
                    images: &NoImages,
                    normalisers: &[],
                    remote: &NoRemote,
                },
            )
            .unwrap(),
        )
    }
}

fn config(id: &str) -> WorkerConfig {
    WorkerConfig {
        id: id.into(),
        lease: Duration::from_secs(30),
        max_claims: 3,
        concurrency: 1,
        cpus: 64,
        memory_mb: None,
        poll: Duration::from_millis(50),
        idle_exit: None,
        placement: Placement::Fifo,
        takes: engine::queue::Takes::Any,
        cloud: None,
    }
}

/// A running worker.
struct Worker {
    stop: CancellationToken,
    task: tokio::task::JoinHandle<engine::run::Result<WorkerStats>>,
}

impl Worker {
    fn start(engine: Engine, queue: PgQueue, cfg: WorkerConfig) -> Self {
        let stop = CancellationToken::new();
        let task = tokio::spawn(run_worker(engine, Arc::new(queue), cfg, stop.clone()));
        Self { stop, task }
    }

    async fn stop(self) -> WorkerStats {
        self.stop.cancel();
        self.task.await.unwrap().unwrap()
    }
}

/// A step that writes `out` after `script`.
fn step(script: &str) -> Value {
    json!({
        "env": { "process": {} },
        "command": { "script": format!("{script}\necho done > {{outputs.out}}") },
        "outputs": { "out": { "path": "out.txt" } }
    })
}

/// A script that adds a line to `file`, so that its runs can be counted.
fn counting(file: &Path) -> String {
    format!("echo ran >> '{}'", file.display())
}

fn lines(file: &Path) -> usize {
    std::fs::read_to_string(file).map_or(0, |t| t.lines().count())
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done().await {
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn start(
    engine: &Engine,
    lock: Lockfile,
) -> tokio::task::JoinHandle<engine::run::Result<RunReport>> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.run(&lock, CancellationToken::new()).await })
}

async fn latest(engine: &Engine) -> (RunId, Vec<Event>) {
    let run = engine.log().latest_run().await.unwrap().unwrap();
    let events = engine.log().run_events(run).await.unwrap();
    (run, events.into_iter().map(|e| e.event).collect())
}

fn hand_backs(events: &[Event]) -> Vec<(&str, &MachineFault)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::TaskHandedBack { worker, fault, .. } => Some((
                worker.as_str(),
                fault.as_ref().expect("the hand-back has a fault"),
            )),
            _ => None,
        })
        .collect()
}

fn failure(events: &[Event]) -> &FailureReason {
    events
        .iter()
        .find_map(|e| match e {
            Event::TaskFailed { reason, .. } => Some(reason),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no task failed: {events:#?}"))
}

/// The text of the log kept for `step`, as `elrio logs` reads it.
async fn log_of(engine: &Engine, run: RunId, step: &str) -> String {
    let mut out = Vec::new();
    let req = engine::logread::LogRequest {
        run,
        step: step.into(),
        attempt: None,
        streams: vec![Stream::Stdout],
        follow: false,
    };
    engine::logread::read_log(engine, &req, |p| {
        out.extend(p.bytes);
        true
    })
    .await
    .unwrap();
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn results_wait_for_a_store_that_is_away_and_the_step_is_not_run_again() {
    let env = Env::new();
    let ran = env.path("ran");
    let gate = testkit::Gate::new(env.dir.path());
    let script = format!(
        "{}\ntoytool use --hold-until '{}' /dev/null",
        counting(&ran),
        gate.path()
    );
    let lock = env.lock(json!({ "align": step(&script) }));
    let orch = env.orchestrator().await;
    let s3 = env.s3.beside();
    let engine = env
        .machine("a", &s3, process())
        .await
        .with_retry_pauses(vec![Duration::from_millis(200); 100]);
    let worker = Worker::start(engine, env.pg_queue().await, config("a"));
    let run = start(&orch, lock);
    until("the step runs", async || lines(&ran) == 1).await;
    s3.set_away(true);
    gate.open();
    until("saving is refused", async || s3.refused() > 4).await;
    s3.set_away(false);
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    assert_eq!(lines(&ran), 1, "the step ran once");
    assert_eq!(worker.stop().await.completed, 1);
}

#[tokio::test]
async fn an_input_waits_for_a_store_that_is_away() {
    let env = Env::new();
    let gate = testkit::Gate::new(env.dir.path());
    let made = env.path("made");
    let make = format!(
        "{}\ntoytool use --hold-until '{}' /dev/null",
        counting(&made),
        gate.path()
    );
    let mut count = step("cat {inputs.src}");
    count["inputs"] = json!({ "src": { "from": "steps.make.outputs.out" } });
    let lock = env.lock(json!({ "make": step(&make), "count": count }));
    let orch = env.orchestrator().await;
    // One worker makes the file and leaves. Another has to fetch it.
    let maker = Worker::start(
        env.machine("maker", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("maker"),
    );
    let run = start(&orch, lock);
    until("the file is being made", async || lines(&made) == 1).await;
    maker.stop.cancel();
    gate.open();
    assert_eq!(maker.stop().await.completed, 1);
    let s3 = env.s3.beside();
    let engine = env
        .machine("a", &s3, process())
        .await
        .with_retry_pauses(vec![Duration::from_millis(200); 100]);
    s3.set_away(true);
    let worker = Worker::start(engine, env.pg_queue().await, config("a"));
    until("fetching is refused", async || s3.refused() > 4).await;
    s3.set_away(false);
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    let (_, events) = latest(&orch).await;
    assert_eq!(hand_backs(&events), [], "it waited rather than gave up");
    assert_eq!(worker.stop().await.completed, 1);
}

#[tokio::test]
async fn a_machine_that_cannot_save_results_hands_the_step_to_another_and_says_why() {
    let env = Env::new();
    let ran = env.path("ran");
    let lock = env.lock(json!({ "align": step(&counting(&ran)) }));
    let orch = env.orchestrator().await;
    let s3 = env.s3.beside();
    let engine = env.machine("bad", &s3, process()).await;
    s3.set_away(true);
    let bad = Worker::start(engine, env.pg_queue().await, config("bad"));
    let run = start(&orch, lock);
    let q = env.pg_queue().await;
    until("the bad machine gives it back", async || {
        lines(&ran) == 1
            && match orch.log().latest_run().await.unwrap() {
                Some(id) => q.placements(id).await.unwrap() == [("align".into(), None)],
                None => false,
            }
    })
    .await;
    let good = Worker::start(
        env.machine("good", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("good"),
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    let (_, events) = latest(&orch).await;
    let given = hand_backs(&events);
    assert_eq!(given.len(), 1, "{events:#?}");
    let (worker, fault) = given[0];
    assert_eq!((worker, fault.doing), ("bad", Doing::SavingResults));
    assert!(fault.message.contains("connection refused"), "{fault:?}");
    assert_eq!(bad.stop().await.faults, 1);
    assert_eq!(good.stop().await.completed, 1);
}

#[tokio::test]
async fn a_step_whose_results_no_machine_can_save_fails_with_the_real_reason() {
    let env = Env::new();
    let lock = env.lock(json!({ "align": step("true") }));
    let orch = env.orchestrator().await;
    let s3 = env.s3.beside();
    let mut workers = Vec::new();
    for id in ["a", "b", "c"] {
        let engine = env.machine(id, &s3, process()).await;
        workers.push(Worker::start(engine, env.pg_queue().await, config(id)));
    }
    s3.set_away(true);
    let report = start(&orch, lock).await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    let (_, events) = latest(&orch).await;
    let FailureReason::MachineFault { times: 3, fault } = failure(&events) else {
        panic!("{events:#?}")
    };
    assert_eq!(fault.doing, Doing::SavingResults);
    assert!(fault.message.contains("connection refused"), "{fault:?}");
    let mut machines: Vec<&str> = hand_backs(&events).iter().map(|(w, _)| *w).collect();
    machines.sort_unstable();
    machines.dedup();
    assert_eq!(machines.len(), 2, "each try was on another machine");
    for w in workers {
        w.stop().await;
    }
}

#[tokio::test]
async fn a_broken_worker_leaves_and_fails_none_of_the_steps() {
    let env = Env::new();
    let steps: serde_json::Map<String, Value> =
        (0..12).map(|i| (format!("s{i}"), step("true"))).collect();
    let lock = env.lock(Value::Object(steps));
    let orch = env.orchestrator().await;
    // As a worker on AWS, which is replaced when it leaves.
    let broken = Worker::start(
        env.machine("broken", &env.s3.beside(), Arc::new(Broken(process())))
            .await,
        env.pg_queue().await,
        WorkerConfig {
            idle_exit: Some(Duration::from_secs(600)),
            ..config("broken")
        },
    );
    let run = start(&orch, lock);
    let stats = tokio::time::timeout(Duration::from_secs(60), broken.task)
        .await
        .expect("the broken worker leaves by itself")
        .unwrap()
        .unwrap();
    assert!(stats.left_for_faults, "{stats:?}");
    assert_eq!((stats.completed, stats.faults), (0, 2));
    let good = Worker::start(
        env.machine("good", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("good"),
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    let (_, events) = latest(&orch).await;
    let given = hand_backs(&events);
    assert_eq!(given.len(), 2, "{given:?}");
    assert!(
        given.iter().all(|(w, f)| *w == "broken"
            && f.doing == Doing::Running
            && f.message.contains("Docker daemon")),
        "{given:?}"
    );
    good.stop().await;
}

#[tokio::test]
async fn a_broken_worker_that_stays_leaves_a_step_it_could_not_run_to_others() {
    let env = Env::new();
    let lock = env.lock(json!({ "align": step("true") }));
    let orch = env.orchestrator().await;
    let broken = |queue| async {
        Worker::start(
            env.machine("broken", &env.s3.beside(), Arc::new(Broken(process())))
                .await,
            queue,
            config("broken"),
        )
    };
    let worker = broken(env.pg_queue().await).await;
    let run = start(&orch, lock);
    until("it tries the step once", async || {
        let faults = "SELECT jsonb_array_length(handbacks)::text FROM elrio_tasks";
        testkit::sql(&env.db, faults) == ["1"]
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let claims = || testkit::sql(&env.db, "SELECT claims::text FROM elrio_tasks");
    assert_eq!(claims(), ["1"], "it does not take the step back");
    assert_eq!(worker.stop().await.faults, 1);
    // Where nobody else comes, it tries again after a while, so the run ends
    // with the reason rather than wait for ever.
    let q = env.pg_queue().await.with_left_to_others(Duration::ZERO);
    let worker = broken(q).await;
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    let (_, events) = latest(&orch).await;
    let reason = failure(&events).to_string();
    assert!(
        reason.starts_with("its machine failed 3 times, the last while running it: "),
        "{reason}"
    );
    worker.stop().await;
}

#[tokio::test]
async fn the_log_kept_is_of_the_try_that_finished() {
    let env = Env::new();
    let gate = testkit::Gate::new(env.dir.path());
    let seen = env.path("seen");
    // The first try writes more than the second, and dies as its machine
    // shuts down.
    let script = format!(
        "if [ -e '{seen}' ]; then echo second try; else\n\
         echo first try, which was interrupted; touch '{seen}'\n\
         toytool use --hold-until '{gate}' /dev/null; exit 143; fi",
        seen = seen.display(),
        gate = gate.path(),
    );
    let lock = env.lock(json!({ "align": step(&script) }));
    let orch = env.orchestrator().await;
    let first = Worker::start(
        env.machine("a", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("a"),
    );
    let run = start(&orch, lock);
    until("the first try has written its log", async || {
        !testkit::sql(&env.db, "SELECT seq::text FROM elrio_log_pieces").is_empty()
    })
    .await;
    // Someone follows the log all along.
    let (id, _) = latest(&orch).await;
    let followed = tokio::spawn({
        let orch = orch.clone();
        async move {
            let mut out = Vec::new();
            let req = engine::logread::LogRequest {
                run: id,
                step: "align".into(),
                attempt: None,
                streams: vec![Stream::Stdout],
                follow: true,
            };
            engine::logread::read_log(&orch, &req, |p| {
                out.extend(p.bytes);
                true
            })
            .await
            .unwrap();
            String::from_utf8(out).unwrap()
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    first.stop.cancel();
    gate.open();
    assert_eq!(first.stop().await.lost, 1);
    let second = Worker::start(
        env.machine("b", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("b"),
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    assert_eq!(log_of(&orch, id, "align").await, "second try\n");
    assert_eq!(
        followed.await.unwrap(),
        "first try, which was interrupted\n\
         \n[elrio: the step started again on another machine]\n\
         second try\n"
    );
    second.stop().await;
}

#[tokio::test]
async fn a_lost_machines_log_is_of_its_own_try() {
    let env = Env::new();
    let gate = testkit::Gate::new(env.dir.path());
    let seen = env.path("seen");
    let script = format!(
        "if [ -e '{seen}' ]; then echo second try; else echo first try; touch '{seen}'; fi\n\
         toytool use --hold-until '{gate}' /dev/null; exit 143",
        seen = seen.display(),
        gate = gate.path(),
    );
    let lock = env.lock(json!({ "align": step(&script) }));
    let orch = env.orchestrator().await;
    let shipped = async |n: &str| {
        let sql = "SELECT convert_from(bytes, 'UTF8') FROM elrio_log_pieces ORDER BY seq DESC";
        until("the try's log is shipped", async || {
            testkit::sql(&env.db, sql)
                .first()
                .is_some_and(|t| t.contains(n))
        })
        .await;
    };
    let first = Worker::start(
        env.machine("a", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("a"),
    );
    let run = start(&orch, lock);
    shipped("first").await;
    first.stop.cancel();
    gate.open();
    first.stop().await;
    gate.close();
    // The second machine vanishes without a word.
    let second = Worker::start(
        env.machine("b", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("b"),
    );
    shipped("second").await;
    let first_try =
        "SELECT 1::text FROM elrio_log_pieces WHERE convert_from(bytes, 'UTF8') LIKE '%first%'";
    assert_eq!(testkit::sql(&env.db, first_try), Vec::<String>::new());
    // Nor would one that could not be deleted then be taken for its own.
    let leftover = "INSERT INTO elrio_log_pieces (attempt, run_id, stream, seq, offset_bytes, ts_ms, bytes)
                    SELECT attempt, run_id, stream, 1, 0, ts_ms, 'first try' FROM elrio_log_pieces LIMIT 1
                    RETURNING seq::text";
    assert_eq!(testkit::sql(&env.db, leftover), ["1"]);
    second.task.abort();
    let _ = second.task.await;
    for attempt in testkit::sql(&env.db, "SELECT attempt FROM elrio_tasks") {
        testkit::expire_lease(&env.db, &attempt);
    }
    let q = env.pg_queue().await;
    assert!(
        q.claim("c", Duration::from_secs(30), 2)
            .await
            .unwrap()
            .is_none()
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    let (id, _) = latest(&orch).await;
    assert_eq!(log_of(&orch, id, "align").await, "second try\n");
}

#[tokio::test]
async fn a_worker_deletes_a_failed_steps_folder_once_its_log_is_saved() {
    let env = Env::new();
    let lock =
        env.lock(json!({ "align": step("echo a big file > out/big; echo why it failed; exit 3") }));
    let orch = env.orchestrator().await;
    let worker = Worker::start(
        env.machine("a", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("a"),
    );
    let report = start(&orch, lock).await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    worker.stop().await;
    let left: Vec<_> = std::fs::read_dir(env.path("a/scratch")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
    let (id, _) = latest(&orch).await;
    assert_eq!(log_of(&orch, id, "align").await, "why it failed\n");
    assert_eq!(
        report.steps[&"align".parse().unwrap()]
            .failure
            .as_ref()
            .unwrap()
            .scratch,
        None
    );
}

#[tokio::test]
async fn a_laptop_keeps_the_folders_of_the_last_3_failed_steps() {
    let env = Env::new();
    let engine = common::open_local(&env.path("store"), &env.db, process(), 1)
        .await
        .unwrap();
    let mut folders = Vec::new();
    for i in 0..5 {
        let script = format!("echo {i} > out/half-made; exit 3");
        let lock = env.lock(json!({ "align": step(&script) }));
        let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
        let failure = report.steps[&"align".parse().unwrap()]
            .failure
            .clone()
            .unwrap();
        folders.push(PathBuf::from(failure.scratch.unwrap()));
    }
    let there: Vec<bool> = folders.iter().map(|f| f.exists()).collect();
    assert_eq!(there, [false, false, true, true, true]);
    let half_made = folders[4].join("work/out/half-made");
    assert_eq!(std::fs::read_to_string(half_made).unwrap(), "4\n");
}

#[tokio::test]
async fn without_workers_a_run_stops_when_results_cannot_be_saved() {
    let env = Env::new();
    let gate = testkit::Gate::new(env.dir.path());
    let started = env.path("started");
    let script = format!(
        "{}\ntoytool use --hold-until '{}' /dev/null",
        counting(&started),
        gate.path()
    );
    let after = env.path("after");
    let mut next = step(&counting(&after));
    next["inputs"] = json!({ "src": { "from": "steps.align.outputs.out" } });
    let lock = env.lock(json!({ "align": step(&script), "next": next }));
    let engine = env.machine("laptop", &env.s3, process()).await;
    let run = start(&engine, lock);
    until("the step runs", async || lines(&started) == 1).await;
    env.s3.set_away(true);
    gate.open();
    let error = run.await.unwrap().unwrap_err().to_string();
    assert!(
        error.starts_with("its machine failed while saving its results: "),
        "{error}"
    );
    let (_, events) = latest(&engine).await;
    assert!(matches!(
        failure(&events),
        FailureReason::MachineFault { times: 1, .. }
    ));
    let Some(Event::RunFinished {
        reason: Some(RunFailure::Engine { message }),
        ..
    }) = events.last()
    else {
        panic!("{events:#?}")
    };
    assert!(message.starts_with("step align: "), "{message}");
    assert_eq!(lines(&after), 0);

    // The log could not be saved either. It is once the store is back.
    env.s3.set_away(false);
    engine.sweep_leftover_logs().await.unwrap();
    let (_, events) = latest(&engine).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::AttemptLogged { .. }))
    );
}

/// A machine that runs steps as another kind of machine would.
#[derive(Debug)]
struct OtherKind(Arc<ProcessExecutor>);

#[async_trait::async_trait]
impl Executor for OtherKind {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn env_lock(&self, _: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        Ok(EnvLock {
            hermetic: true,
            ..self.0.env_lock(&ResolvedEnv::Process {})?
        })
    }

    async fn execute(
        &self,
        req: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        self.0.execute(req, cancel).await
    }
}

#[tokio::test]
async fn a_run_cancelled_while_a_step_is_handed_back_ends() {
    let env = Env::new();
    let ran = env.path("ran");
    let lock = env.lock(json!({ "align": step(&counting(&ran)) }));
    let orch = env.orchestrator().await;
    let broken = Worker::start(
        env.machine("broken", &env.s3.beside(), Arc::new(Broken(process())))
            .await,
        env.pg_queue().await,
        config("broken"),
    );
    let stop = CancellationToken::new();
    let run = tokio::spawn({
        let (orch, stop) = (orch.clone(), stop.clone());
        async move { orch.run(&lock, stop).await }
    });
    until("the broken machine has the step", async || {
        testkit::sql(&env.db, "SELECT state FROM elrio_tasks") == ["claimed"]
    })
    .await;
    // It has failed by now, and waits to see whether it is shutting down.
    tokio::time::sleep(Duration::from_secs(1)).await;
    stop.cancel();
    let report = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("the run ends")
        .unwrap()
        .unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
    broken.stop().await;
    let good = Worker::start(
        env.machine("good", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("good"),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    good.stop().await;
    assert_eq!(lines(&ran), 0, "nobody runs a cancelled step");
}

#[tokio::test]
async fn a_run_cancelled_while_its_results_wait_for_the_store_ends_at_once() {
    let env = Env::new();
    let lock = env.lock(json!({ "align": step("true") }));
    let s3 = env.s3.beside();
    let engine = env
        .machine("laptop", &s3, process())
        .await
        .with_retry_pauses(vec![Duration::from_secs(600)]);
    let stop = CancellationToken::new();
    s3.set_away(true);
    let run = tokio::spawn({
        let (engine, stop) = (engine.clone(), stop.clone());
        async move { engine.run(&lock, stop).await }
    });
    until("saving is refused", async || s3.refused() > 1).await;
    stop.cancel();
    let report = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the run ends")
        .unwrap()
        .unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
}

/// Root can read any file, so this needs an ordinary user, as in CI.
#[tokio::test]
async fn an_output_that_elrio_may_not_read_is_the_steps_failure() {
    let env = Env::new();
    let mut folder =
        step("mkdir -p {outputs.out}; echo x > {outputs.out}/f; chmod 000 {outputs.out}/f; exit 0");
    folder["outputs"]["out"] = json!({ "path": "out", "kind": "dir" });
    let mut file = step("echo x > {outputs.out}; chmod 000 {outputs.out}; exit 0");
    file["outputs"]["out"] = json!({ "path": "out.txt" });
    let lock = env.lock(json!({ "file": file, "folder": folder }));
    let orch = env.orchestrator().await;
    let worker = Worker::start(
        env.machine("a", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("a"),
    );
    let report = start(&orch, lock).await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    let (_, events) = latest(&orch).await;
    assert_eq!(hand_backs(&events), []);
    let said: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::TaskFailed { reason, .. } => Some(reason.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 2, "{events:#?}");
    assert!(
        said.iter()
            .all(|r| r.contains("cannot read output out (out/out")),
        "{said:?}"
    );
    assert_eq!(worker.stop().await.faults, 0);
}

/// One `align` step for each of 12 samples.
fn twelve_samples(env: &Env) -> Lockfile {
    let names: String = (1..=12).map(|i| format!("s{i}\n")).collect();
    std::fs::write(env.path("samples.csv"), format!("sample\n{names}")).unwrap();
    let spec = json!({
        "scheme": 1,
        "tables": { "samples": { "path": "samples.csv", "key": "sample" } },
        "steps": { "align": {
            "for_each": "samples",
            "env": { "process": {} },
            "command": { "script": "echo done > {outputs.out}" },
            "outputs": { "out": { "path": "out.txt" } }
        } }
    });
    resolve(
        &serde_json::from_value::<Spec>(spec).unwrap(),
        ResolveOptions {
            spec_dir: env.dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .map(common::named)
    .unwrap()
}

/// A machine with broken Docker whose worker is replaced when it leaves, as
/// on AWS.
async fn broken_on_aws(env: &Env, id: &str) -> Worker {
    Worker::start(
        env.machine(id, &env.s3.beside(), Arc::new(Broken(process())))
            .await,
        env.pg_queue().await,
        WorkerConfig {
            idle_exit: Some(Duration::from_secs(600)),
            ..config(id)
        },
    )
}

async fn leaves(worker: Worker) {
    let stats = tokio::time::timeout(Duration::from_secs(60), worker.task)
        .await
        .expect("the broken worker leaves by itself")
        .unwrap()
        .unwrap();
    assert!(stats.left_for_faults, "{stats:?}");
    assert_eq!(stats.faults, 2);
}

#[tokio::test]
async fn machines_broken_in_the_same_way_all_leave_and_the_run_succeeds() {
    let env = Env::new();
    let lock = twelve_samples(&env);
    let orch = env.orchestrator().await;
    let mut broken = Vec::new();
    for id in ["x", "y", "z"] {
        broken.push(broken_on_aws(&env, id).await);
    }
    let run = start(&orch, lock);
    for worker in broken {
        leaves(worker).await;
    }
    let good = Worker::start(
        env.machine("good", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("good"),
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    assert_eq!(good.stop().await.completed, 12);
}

#[tokio::test]
async fn a_second_broken_machine_in_a_run_leaves_too() {
    let env = Env::new();
    let lock = twelve_samples(&env);
    let orch = env.orchestrator().await;
    let run = start(&orch, lock);
    leaves(broken_on_aws(&env, "one").await).await;
    leaves(broken_on_aws(&env, "two").await).await;
    run.abort();
}

#[tokio::test]
async fn a_machine_of_another_kind_hands_the_step_on() {
    let env = Env::new();
    let lock = env.lock(json!({ "align": step("true") }));
    let orch = env.orchestrator().await;
    let other = Worker::start(
        env.machine("other", &env.s3.beside(), Arc::new(OtherKind(process())))
            .await,
        env.pg_queue().await,
        config("other"),
    );
    let run = start(&orch, lock);
    until("it hands the step on", async || {
        testkit::sql(
            &env.db,
            "SELECT jsonb_array_length(handbacks)::text FROM elrio_tasks",
        ) == ["1"]
    })
    .await;
    let good = Worker::start(
        env.machine("good", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("good"),
    );
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    let (_, events) = latest(&orch).await;
    let given = hand_backs(&events);
    assert_eq!(given.len(), 1);
    assert_eq!((given[0].0, given[0].1.doing), ("other", Doing::Running));
    other.stop().await;
    good.stop().await;
}

/// A step that makes a folder of two files, and one that reads it. The
/// folder is made by the time this returns, and the reader is queued.
async fn made_a_folder(
    env: &Env,
    orch: &Engine,
) -> tokio::task::JoinHandle<engine::run::Result<RunReport>> {
    let mut make = step(
        "mkdir -p {outputs.out}; echo one > {outputs.out}/a; echo two > {outputs.out}/b; exit 0",
    );
    make["outputs"]["out"] = json!({ "path": "out", "kind": "dir" });
    let mut read = step("cat {inputs.src}/a {inputs.src}/b");
    read["inputs"] = json!({ "src": { "from": "steps.make.outputs.out" } });
    let lock = env.lock(json!({ "make": make, "read": read }));
    let maker = Worker::start(
        env.machine("maker", &env.s3.beside(), process()).await,
        env.pg_queue().await,
        config("maker"),
    );
    // It leaves once it has made the folder: reading takes all it has.
    let run = start(orch, lock);
    until("the maker has the first step", async || {
        testkit::sql(&env.db, "SELECT state FROM elrio_tasks") != Vec::<String>::new()
            && testkit::sql(&env.db, "SELECT claims::text FROM elrio_tasks ORDER BY id")[0] == "1"
    })
    .await;
    maker.stop().await;
    until("the reader is queued", async || {
        testkit::sql(&env.db, "SELECT state FROM elrio_tasks WHERE step = 'read'") == ["queued"]
    })
    .await;
    run
}

#[tokio::test]
async fn a_folder_that_arrived_in_part_is_fetched_again() {
    use testkit::flaky::Fault;
    let env = Env::new();
    let orch = env.orchestrator().await;
    let run = made_a_folder(&env, &orch).await;
    let s3 = env.s3.beside();
    let engine = env
        .machine("a", &s3, process())
        .await
        .with_retry_pauses(vec![Duration::from_millis(20); 20]);
    // Asking whether a file is there uses one up too, so several.
    s3.fail_next(Fault::BreakAfter(0), 8);
    let worker = Worker::start(engine, env.pg_queue().await, config("a"));
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    let (_, events) = latest(&orch).await;
    assert_eq!(hand_backs(&events), []);
    worker.stop().await;
}

#[tokio::test]
async fn a_file_missing_from_the_store_is_not_a_machines_fault() {
    use testkit::flaky::Fault;
    let env = Env::new();
    let orch = env.orchestrator().await;
    let run = made_a_folder(&env, &orch).await;
    let s3 = env.s3.beside();
    let engine = env.machine("a", &s3, process()).await;
    s3.fail_next(Fault::NotFound, 100);
    let worker = Worker::start(engine, env.pg_queue().await, config("a"));
    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Failed);
    let (_, events) = latest(&orch).await;
    assert_eq!(hand_backs(&events), []);
    let reason = failure(&events);
    assert!(
        matches!(reason, FailureReason::Engine { message } if message.contains("not found")),
        "{reason}"
    );
    assert_eq!(worker.stop().await.faults, 0);
}

#[tokio::test]
async fn the_folders_kept_are_of_the_latest_failures_and_the_report_names_no_other() {
    let env = Env::new();
    let engine = common::open_local(&env.path("store"), &env.db, process(), 8)
        .await
        .unwrap();
    // `long` starts with the others and fails last.
    let gate = testkit::Gate::new(env.dir.path());
    let mut steps: serde_json::Map<String, Value> =
        (0..4).map(|i| (format!("s{i}"), step("exit 3"))).collect();
    let long = format!(
        "toytool use --hold-until '{}' /dev/null; exit 3",
        gate.path()
    );
    steps.insert("long".into(), step(&long));
    let run = start(&engine, env.lock(Value::Object(steps)));
    let failed = "SELECT 1::text FROM elrio_events WHERE kind = 'task_failed'";
    until("the others failed", async || {
        testkit::sql(&env.db, failed).len() == 4
    })
    .await;
    gate.open();
    let report = run.await.unwrap().unwrap();
    let kept = || {
        std::fs::read_dir(env.path("store/scratch/failed"))
            .unwrap()
            .count()
    };
    assert_eq!(kept(), 3);
    let named: Vec<String> = report
        .steps
        .values()
        .filter_map(|s| s.failure.as_ref()?.scratch.clone())
        .collect();
    assert_eq!(named.len(), 3);
    assert!(named.iter().all(|d| Path::new(d).exists()), "{named:?}");
    let long = report.steps[&"long".parse().unwrap()]
        .failure
        .clone()
        .unwrap();
    let long = PathBuf::from(long.scratch.expect("the latest failure's folder is kept"));
    // Two more failures leave it.
    for _ in 0..2 {
        assert!(long.exists());
        let lock = env.lock(json!({ "next": step("exit 4") }));
        engine.run(&lock, CancellationToken::new()).await.unwrap();
    }
    assert!(long.exists());
    assert_eq!(kept(), 3);
}

#[tokio::test]
async fn a_broken_worker_that_stays_slows_down() {
    let env = Env::new();
    let steps: serde_json::Map<String, Value> =
        (0..6).map(|i| (format!("s{i}"), step("true"))).collect();
    let lock = env.lock(Value::Object(steps));
    let orch = env.orchestrator().await;
    let broken = Worker::start(
        env.machine("broken", &env.s3.beside(), Arc::new(Broken(process())))
            .await,
        env.pg_queue().await,
        config("broken"),
    );
    let run = start(&orch, lock);
    let claims = async |n: &str| {
        testkit::sql(
            &env.db,
            "SELECT COALESCE(sum(claims), 0)::text FROM elrio_tasks",
        ) == [n]
    };
    until("it takes a step", async || claims("1").await).await;
    let first = Instant::now();
    until("it takes a third step", async || claims("3").await).await;
    // Each fault takes 5 s, the grace for a shutdown. The waits add 1 s
    // after the first and 2 s after the second.
    assert!(
        first.elapsed() > Duration::from_millis(12_500),
        "{:?}",
        first.elapsed()
    );
    broken.stop().await;
    run.abort();
}

#[tokio::test]
async fn a_table_made_on_a_worker_waits_for_a_store_that_is_away() {
    let env = Env::new();
    let go = env.path("go");
    let find = env.path("find");
    let mut maker = step(&format!(
        "{}\nwhile [ ! -e '{}' ]; do sleep 0.02; done\nprintf 'part\\np1\\np2\\n' > {{outputs.parts}}",
        counting(&find),
        go.display()
    ));
    maker["outputs"]["parts"] = json!({ "path": "parts.csv", "table": { "key": "part" } });
    let mut each = step("");
    each["for_each"] = json!("steps.find.outputs.parts");
    let lock = env.lock(json!({ "find": maker, "each": each }));
    let theirs = env.s3.beside();
    let worker = env.machine("worker", &theirs, process()).await;
    let worker = Worker::start(worker, env.pg_queue().await, config("w1"));
    let orchestrator = env.orchestrator().await;
    let run = start(&orchestrator, lock);
    until("the first step runs", async || lines(&find) == 1).await;

    // The worker saves the table, and the run cannot read it yet.
    env.s3.set_away(true);
    let refused = env.s3.refused();
    std::fs::write(&go, "").unwrap();
    until("the run asks for the table", async || {
        env.s3.refused() > refused
    })
    .await;
    env.s3.set_away(false);

    let report = run.await.unwrap().unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    assert_eq!(report.executed(), ["each[p1]", "each[p2]", "find"]);
    assert_eq!(lines(&find), 1, "it ran once");
    worker.stop().await;
}
