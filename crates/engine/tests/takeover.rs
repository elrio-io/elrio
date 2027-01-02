//! Another orchestrator carries on a run whose own one went silent
//! (ARCHITECTURE.md §14.8). An orchestrator here is a task of the test's own,
//! so dropping it is as if its machine had lost power.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Event, RunStatus};
use core_types::exec::{CancellationToken, NoImages};
use core_types::ids::{AttemptId, RunId};
use core_types::plan::Lockfile;
use core_types::reuse::Actor;
use core_types::spec::Spec;
use engine::eventlog::EventLogError;
use engine::queue::{PgQueue, QueueDispatcher};
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, EngineError, RunReport, Start};
use engine::view::RunState;
use engine::worker::{WorkerConfig, run_worker};
use executor_local::ProcessExecutor;
use object_store::ObjectStoreExt;
use serde_json::{Value, json};
use testkit::flaky::Flaky;

type Going = tokio::task::JoinHandle<engine::run::Result<RunReport>>;

const NAME: &str = "q";

struct Env {
    dir: tempfile::TempDir,
    db: String,
    sources: cas::S3Sources,
}

impl Env {
    async fn new() -> Self {
        testkit::long_running_pg();
        let dir = tempfile::tempdir().unwrap();
        let s3 = Flaky::new();
        let key = object_store::path::Path::from("words.txt");
        s3.put(&key, b"one two\n".to_vec().into()).await.unwrap();
        let env = Self {
            dir,
            db: testkit::fresh_db(),
            sources: cas::S3Sources::default().with_store("data", s3),
        };
        for (name, text) in [("words.txt", "one two\n"), ("found.csv", "key\nk1\nk2\n")] {
            std::fs::write(env.dir.path().join(name), text).unwrap();
        }
        env
    }

    async fn queue(&self) -> Arc<PgQueue> {
        Arc::new(PgQueue::connect(&self.db, NAME).await.unwrap())
    }

    async fn engine(&self) -> Engine {
        let path = format!("{}:/bin:/usr/bin", testkit::toytool_path_var());
        let ex = Arc::new(ProcessExecutor::new(path));
        common::open_local(&self.dir.path().join("store"), &self.db, ex, 64)
            .await
            .unwrap()
            .with_remote_sources(self.sources.clone())
            .with_watched_for(Duration::ZERO)
    }

    /// An orchestrator whose steps run on workers.
    async fn orchestrator(&self) -> Engine {
        let poll = Duration::from_millis(50);
        let dispatcher = QueueDispatcher::new(self.queue().await, poll);
        self.engine().await.with_dispatcher(dispatcher)
    }

    async fn worker(&self) -> tokio::task::JoinHandle<()> {
        let cfg = WorkerConfig {
            id: format!("w-{}", ulid::Ulid::generate()),
            lease: Duration::from_secs(60),
            max_claims: 3,
            concurrency: 8,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(50),
            idle_exit: None,
            placement: engine::queue::Placement::Fifo,
            takes: engine::queue::Takes::Any,
            cloud: None,
        };
        let (engine, queue) = (self.engine().await, self.queue().await);
        tokio::spawn(async move {
            let _ = run_worker(engine, queue, cfg, CancellationToken::new()).await;
        })
    }

    fn lock(&self, spec: &Value) -> Lockfile {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        let options = ResolveOptions {
            spec_dir: self.dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &self.sources,
        };
        common::named(resolve(&spec, options).unwrap())
    }

    /// Starts a run on workers, and returns the task that is its
    /// orchestrator.
    async fn start(&self, spec: &Value, start: Start) -> (RunId, Going) {
        let (engine, lock) = (self.orchestrator().await, self.lock(spec));
        let run = RunId::new();
        let start = Start {
            run_id: Some(run),
            ..start
        };
        let going = tokio::spawn(async move {
            let cancel = CancellationToken::new();
            engine.run_started(&lock, None, cancel, start).await
        });
        (run, going)
    }

    /// A run that lost its orchestrator while `slow` ran on a worker, which
    /// the gate holds open.
    async fn interrupted(&self) -> (RunId, testkit::Gate) {
        let gate = testkit::Gate::new(self.dir.path());
        let (run, going) = self.start(&three_steps(&gate), Start::default()).await;
        self.claimed(run, "slow").await;
        die(going).await;
        self.silence(run, 120);
        (run, gate)
    }

    async fn attempt(&self, run: RunId, step: &str) -> AttemptId {
        let q = self.queue().await;
        until(async || q.attempts_for(run, step).await.unwrap().first().copied()).await
    }

    async fn state(&self, attempt: AttemptId) -> String {
        let q = self.queue().await;
        q.attempt_state(attempt).await.unwrap().unwrap().0
    }

    async fn claimed(&self, run: RunId, step: &str) -> AttemptId {
        let attempt = self.attempt(run, step).await;
        until(async || (self.state(attempt).await == "claimed").then_some(attempt)).await
    }

    async fn over(&self, attempt: AttemptId) {
        until(async || (self.state(attempt).await == "done").then_some(())).await;
    }

    /// As if the run's orchestrator had last reported in this long ago.
    fn silence(&self, run: RunId, seconds: u32) {
        let sql = format!(
            "UPDATE elrio_runs SET last_seen = now() - interval '{seconds} seconds' \
             WHERE run_id = '{run}' RETURNING run_id"
        );
        assert_eq!(testkit::sql(&self.db, &sql).len(), 1);
    }

    async fn take_over(&self, run: RunId) -> engine::run::Result<RunReport> {
        let cancel = CancellationToken::new();
        let taken = self.orchestrator().await;
        let taken = taken.take_over(run, cancel);
        let most = Duration::from_secs(60);
        let taken = tokio::time::timeout(most, taken).await;
        taken.expect("the run never ended")
    }

    async fn refused(&self, run: RunId) -> String {
        match self.take_over(run).await {
            Err(EngineError::TakeOver(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    async fn events(&self, run: RunId) -> Vec<Event> {
        let events = self.engine().await.log().run_events(run).await.unwrap();
        events.into_iter().map(|e| e.event).collect()
    }

    /// Where the run's page and the list of runs say that it stands.
    async fn stands(&self, run: RunId) -> RunState {
        let engine = self.engine().await;
        let read = async || {
            let view = engine::view::load_run(&engine, run).await.unwrap();
            view.unwrap().state
        };
        let mut state = read().await;
        loop {
            // The list of runs asks the database itself.
            let filter = engine::view::RunFilter {
                runs: vec![run],
                states: vec![state],
                ..Default::default()
            };
            let counts = engine::view::count_runs(&engine, &filter).await.unwrap();
            // A takeover may have come between the two questions.
            let after = read().await;
            if after != state {
                state = after;
                continue;
            }
            let of_it = match state {
                RunState::Interrupted => counts.interrupted,
                RunState::Lost => counts.lost,
                RunState::Running => counts.running,
                _ => counts.succeeded + counts.failed + counts.cancelled,
            };
            assert_eq!((counts.total, of_it), (1, 1), "{state:?}: {counts:?}");
            return state;
        }
    }
}

/// The orchestrator's machine loses power.
async fn die(orchestrator: Going) {
    orchestrator.abort();
    assert!(orchestrator.await.unwrap_err().is_cancelled());
}

async fn until<T>(look: impl AsyncFn() -> Option<T>) -> T {
    let since = Instant::now();
    loop {
        if let Some(found) = look().await {
            return found;
        }
        assert!(since.elapsed() < Duration::from_secs(60), "waited in vain");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn step(argv: &[&str], inputs: Value) -> Value {
    json!({
        "env": { "process": {} },
        "command": { "argv": argv },
        "inputs": inputs,
        "outputs": { "out": { "path": "out.txt" } }
    })
}

/// `first`, then `slow` until the gate opens, then `last`.
fn three_steps(gate: &testkit::Gate) -> Value {
    let upper = ["toytool", "case", "upper", "{inputs.src}", "{outputs.out}"];
    let gate = gate.path();
    let slow = ["toytool", "use", "--hold-until", &gate, "{outputs.out}"];
    let count = ["toytool", "count", "{inputs.src}", "{outputs.out}"];
    json!({
        "scheme": 1,
        "inputs": { "words": { "path": "words.txt" } },
        "steps": {
            "first": step(&upper, json!({ "src": { "from": "inputs.words" } })),
            "slow": step(&slow, json!({ "src": { "from": "steps.first.outputs.out" } })),
            "last": step(&count, json!({ "src": { "from": "steps.slow.outputs.out" } })),
        }
    })
}

/// How often each kind of entry is there, by the step it is about.
fn tally(events: &[Event]) -> BTreeMap<(String, String), usize> {
    let mut out = BTreeMap::new();
    for e in events {
        let v = serde_json::to_value(e).unwrap();
        let about = v.get("step").or(v.get("source"));
        let about = about.and_then(Value::as_str).unwrap_or_default();
        *out.entry((e.kind().to_owned(), about.to_owned()))
            .or_default() += 1;
    }
    out
}

fn count(events: &[Event], kind: &str, step: &str) -> usize {
    let key = (kind.to_owned(), step.to_owned());
    tally(events).get(&key).copied().unwrap_or(0)
}

fn succeeded(r: &RunReport) {
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
}

#[tokio::test]
async fn a_run_whose_orchestrator_died_is_taken_over_and_finishes_as_the_same_run() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    assert_eq!(env.stands(run).await, RunState::Interrupted);
    gate.open();
    let r = env.take_over(run).await.unwrap();
    succeeded(&r);
    assert_eq!(r.run_id, run);
    assert_eq!(r.executed(), ["first", "last", "slow"]);
    let events = env.events(run).await;
    for step in ["first", "slow", "last"] {
        for kind in ["task_ready", "task_started", "outputs_committed"] {
            assert_eq!(count(&events, kind, step), 1, "{kind} {step}: {events:#?}");
        }
    }
    assert_eq!(count(&events, "run_started", ""), 1);
    assert_eq!(env.stands(run).await, RunState::Succeeded);
}

#[tokio::test]
async fn the_history_records_each_takeover() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    // The second orchestrator dies too.
    let second = env.orchestrator().await;
    let second: Going =
        tokio::spawn(async move { second.take_over(run, CancellationToken::new()).await });
    until(async || {
        let events = env.events(run).await;
        (count(&events, "run_taken_over", "") == 1).then_some(())
    })
    .await;
    die(second).await;
    env.silence(run, 90);
    gate.open();
    succeeded(&env.take_over(run).await.unwrap());
    let events = env.events(run).await;
    let taken: Vec<(i64, i64, bool)> = events
        .iter()
        .filter_map(|e| match e {
            Event::RunTakenOver {
                token,
                last_seen_ms,
                host,
                from_host,
            } => {
                let ago = (engine::live::now_ms() - last_seen_ms) / 1000;
                Some((*token, ago, !host.is_empty() && host == from_host))
            }
            _ => None,
        })
        .collect();
    assert_eq!(taken.len(), 2, "{events:#?}");
    assert_eq!((taken[0].0, taken[1].0), (2, 3));
    assert!(taken[0].1 >= 120 && taken[1].1 >= 90, "{taken:?}");
    assert!(taken[0].2 && taken[1].2);
    let engine = env.engine().await;
    let view = engine::view::load_run(&engine, run).await.unwrap().unwrap();
    assert_eq!(view.taken_over.len(), 2);
}

#[tokio::test]
async fn a_step_that_finished_while_nobody_watched_is_recorded_once() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    let slow = env.attempt(run, "slow").await;
    gate.open();
    env.over(slow).await;
    let before = env.events(run).await;
    assert_eq!(count(&before, "outputs_committed", "slow"), 0);
    let r = env.take_over(run).await.unwrap();
    succeeded(&r);
    let events = env.events(run).await;
    for kind in ["task_succeeded", "outputs_committed", "attempt_logged"] {
        assert_eq!(count(&events, kind, "slow"), 1, "{kind}: {events:#?}");
    }
    let q = env.queue().await;
    assert_eq!(q.attempts_for(run, "slow").await.unwrap(), [slow]);
}

#[tokio::test]
async fn a_step_still_running_at_takeover_is_waited_for_not_run_again() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    let slow = env.attempt(run, "slow").await;
    let engine = env.orchestrator().await;
    let going: Going =
        tokio::spawn(async move { engine.take_over(run, CancellationToken::new()).await });
    until(async || (env.stands(run).await == RunState::Running).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(env.state(slow).await, "claimed");
    gate.open();
    succeeded(&going.await.unwrap().unwrap());
    let q = env.queue().await;
    assert_eq!(q.attempts_for(run, "slow").await.unwrap(), [slow]);
    let (_, claims, _) = q.attempt_state(slow).await.unwrap().unwrap();
    assert_eq!(claims, 1);
}

#[tokio::test]
async fn a_step_started_but_never_queued_is_queued_at_takeover() {
    let env = Env::new().await;
    let (run, gate) = {
        let worker = env.worker().await;
        let interrupted = env.interrupted().await;
        worker.abort();
        interrupted
    };
    // The orchestrator died between the entry and the queue.
    let slow = env.attempt(run, "slow").await;
    let gone = format!("DELETE FROM elrio_tasks WHERE attempt = '{slow}'");
    testkit::sql(&env.db, &gone);
    gate.open();
    let _worker = env.worker().await;
    succeeded(&env.take_over(run).await.unwrap());
    let q = env.queue().await;
    assert_eq!(q.attempts_for(run, "slow").await.unwrap(), [slow]);
}

#[tokio::test]
async fn waiting_steps_of_an_interrupted_run_are_held_then_started_after_takeover() {
    let env = Env::new().await;
    let gate = testkit::Gate::new(env.dir.path());
    gate.open();
    // Nobody works, so `first` waits on the queue.
    let (run, going) = env.start(&three_steps(&gate), Start::default()).await;
    let first = env.attempt(run, "first").await;
    die(going).await;
    env.silence(run, 120);
    let _worker = env.worker().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        env.state(first).await,
        "queued",
        "neither run nor cancelled"
    );
    succeeded(&env.take_over(run).await.unwrap());
    let q = env.queue().await;
    assert_eq!(q.attempts_for(run, "first").await.unwrap(), [first]);
}

#[tokio::test]
async fn two_takeovers_at_once_leave_exactly_one_orchestrator_in_charge() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    gate.open();
    let all = futures::future::join_all((0..4).map(|_| env.take_over(run))).await;
    let (won, lost): (Vec<_>, Vec<_>) = all.into_iter().partition(Result::is_ok);
    assert_eq!(won.len(), 1, "{lost:?}");
    succeeded(won[0].as_ref().unwrap());
    for e in lost {
        assert!(matches!(e, Err(EngineError::TakeOver(_))), "{e:?}");
    }
    let events = env.events(run).await;
    assert_eq!(count(&events, "run_taken_over", ""), 1);
    assert_eq!(count(&events, "outputs_committed", "last"), 1);
}

#[tokio::test]
async fn a_run_that_is_reporting_in_cannot_be_taken_over() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (run, going) = env.start(&three_steps(&gate), Start::default()).await;
    env.claimed(run, "slow").await;
    let why = env.refused(run).await;
    assert!(why.contains("still has an orchestrator"), "{why}");
    gate.open();
    succeeded(&going.await.unwrap().unwrap());
    // Nor one that has ended.
    let why = env.refused(run).await;
    assert!(why.contains("has ended"), "{why}");
}

/// The run of an orchestrator that is alive but was not heard of for two
/// minutes, such as one whose machine had lost its network, and the one that
/// took the run over.
async fn replaced(env: &Env, gate: &testkit::Gate) -> (RunId, Going, Going) {
    let (run, old) = env.start(&three_steps(gate), Start::default()).await;
    env.claimed(run, "slow").await;
    env.silence(run, 120);
    let new = env.orchestrator().await;
    let new = tokio::spawn(async move { new.take_over(run, CancellationToken::new()).await });
    until(async || {
        let events = env.events(run).await;
        (count(&events, "run_taken_over", "") == 1).then_some(())
    })
    .await;
    (run, old, new)
}

#[tokio::test]
async fn a_replaced_orchestrator_cannot_write_to_the_history_and_stops() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (run, old, new) = replaced(&env, &gate).await;
    // Both are told how `slow` ended, and both would record it.
    gate.open();
    succeeded(&new.await.unwrap().unwrap());
    let old = tokio::time::timeout(Duration::from_secs(30), old).await;
    let old = old.expect("it never stopped").unwrap();
    assert!(old.as_ref().is_err_and(|e| e.is_replaced()), "{old:?}");
    let events = env.events(run).await;
    for (what, n) in tally(&events) {
        assert_eq!(n, 1, "{what:?}: {events:#?}");
    }
}

#[tokio::test]
async fn a_replaced_orchestrator_cannot_keep_the_run_alive_or_cancel_its_steps() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (engine, lock) = (env.orchestrator().await, env.lock(&three_steps(&gate)));
    let (run, stop) = (RunId::new(), CancellationToken::new());
    let old: Going = tokio::spawn({
        let stop = stop.clone();
        let start = Start {
            run_id: Some(run),
            ..Start::default()
        };
        async move { engine.run_started(&lock, None, stop, start).await }
    });
    let slow = env.claimed(run, "slow").await;
    env.silence(run, 120);
    let new = env.orchestrator().await;
    let new: Going =
        tokio::spawn(async move { new.take_over(run, CancellationToken::new()).await });
    until(async || {
        let events = env.events(run).await;
        (count(&events, "run_taken_over", "") == 1).then_some(())
    })
    .await;
    // Someone presses Ctrl-C at the old one.
    stop.cancel();
    let old = tokio::time::timeout(Duration::from_secs(30), old).await;
    let old = old.expect("it never stopped").unwrap();
    assert!(old.as_ref().is_err_and(|e| e.is_replaced()), "{old:?}");
    let asked = format!("SELECT cancel_requested FROM elrio_tasks WHERE attempt = '{slow}'");
    assert_eq!(testkit::sql(&env.db, &asked), ["f"]);
    // Nor may the run still be carried on only by chance.
    let held = format!("SELECT held_for_s > 0 FROM elrio_runs WHERE run_id = '{run}'");
    assert_eq!(testkit::sql(&env.db, &held), ["t"]);
    gate.open();
    succeeded(&new.await.unwrap().unwrap());
}

#[tokio::test]
async fn a_replaced_orchestrator_stops_at_its_next_report() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (_, old, new) = replaced(&env, &gate).await;
    // It only waits for `slow`, so its report every 10 seconds is refused
    // first.
    let old = tokio::time::timeout(Duration::from_secs(30), old).await;
    let old = old.expect("it never stopped").unwrap();
    assert!(old.as_ref().is_err_and(|e| e.is_replaced()), "{old:?}");
    gate.open();
    succeeded(&new.await.unwrap().unwrap());
}

#[tokio::test]
async fn the_database_refuses_a_history_entry_with_an_old_number() {
    let env = Env::new().await;
    let worker = env.worker().await;
    let (run, _gate) = env.interrupted().await;
    worker.abort();
    let new = env.orchestrator().await;
    let _new = tokio::spawn(async move { new.take_over(run, CancellationToken::new()).await });
    until(async || (env.stands(run).await == RunState::Running).then_some(())).await;
    let (client, conn) = tokio_postgres::connect(&env.db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let write = async |kind: &str, token: Option<i64>| {
        let sql = "INSERT INTO elrio_events (run_id, ts_ms, kind, payload, token) VALUES ($1, 0, $2, '{}', $3)";
        let run = run.to_string();
        let done = client.execute(sql, &[&run, &kind, &token]).await;
        done.map_err(|e| e.code().unwrap().code().to_owned())
    };
    for token in [Some(1), Some(3), None] {
        let refused = write("task_ready", token).await;
        assert_eq!(refused, Err("TBREP".to_owned()), "{token:?}");
    }
    assert_eq!(write("task_ready", Some(2)).await, Ok(1));
    // What people do to a run, they do whoever is in charge.
    assert_eq!(write("run_titled", None).await, Ok(1));
}

#[tokio::test]
async fn a_run_not_taken_over_within_the_limit_is_recorded_as_lost() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, _gate) = env.interrupted().await;
    let other = env.orchestrator().await;
    assert_eq!(other.record_lost_runs().await.unwrap(), 0);
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap().len(), 1);
    assert_eq!(other.runs_to_take_over("other").await.unwrap(), []);
    env.silence(run, 3700);
    assert_eq!(env.stands(run).await, RunState::Lost);
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap(), []);
    let why = env.refused(run).await;
    assert!(why.contains("silent for too long"), "{why}");
    assert_eq!(other.record_runs_not_taken_over().await.unwrap(), 1);
    assert_eq!(other.record_lost_runs().await.unwrap(), 0, "once");
    let events = env.events(run).await;
    assert!(matches!(events.last(), Some(Event::RunLost { .. })));
    let why = env.refused(run).await;
    assert!(why.contains("--resume"), "{why}");
}

#[tokio::test]
async fn a_run_can_wait_for_another_time_or_not_at_all() {
    let env = Env::new().await;
    for (minutes, state) in [(5, RunState::Interrupted), (0, RunState::Lost)] {
        let start = Start {
            held_for: Some(Duration::from_secs(minutes * 60)),
            ..Start::default()
        };
        let gate = testkit::Gate::new(env.dir.path());
        let (run, going) = env.start(&three_steps(&gate), start).await;
        env.attempt(run, "first").await;
        die(going).await;
        env.silence(run, 4 * 60);
        assert_eq!(env.stands(run).await, state);
        env.silence(run, 6 * 60);
        assert_eq!(env.stands(run).await, RunState::Lost);
    }
}

#[tokio::test]
async fn a_silent_run_is_watched_for_a_while_first() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, _gate) = env.interrupted().await;
    // As on a computer that was asleep: whoever wakes first must not act on
    // a silence that it did not see.
    let other = env.orchestrator().await;
    let other = other.with_watched_for(Duration::from_secs(2));
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap(), []);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap().len(), 1);
    env.silence(run, 3700);
    assert_eq!(other.record_lost_runs().await.unwrap(), 0);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(other.record_lost_runs().await.unwrap(), 1);
}

#[tokio::test]
async fn a_run_that_keeps_ending_its_orchestrator_is_left_to_a_person() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    let other = env.orchestrator().await;
    for nth in 1..=5 {
        assert_eq!(
            other.runs_to_take_over(NAME).await.unwrap().len(),
            1,
            "{nth}"
        );
        let engine = env.orchestrator().await;
        let going: Going =
            tokio::spawn(async move { engine.take_over(run, CancellationToken::new()).await });
        until(async || {
            let events = env.events(run).await;
            (count(&events, "run_taken_over", "") == nth).then_some(())
        })
        .await;
        die(going).await;
        env.silence(run, 90);
    }
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap(), []);
    gate.open();
    succeeded(&env.take_over(run).await.unwrap());
}

#[tokio::test]
async fn an_orchestrator_that_comes_back_after_its_run_was_lost_stops() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (run, old) = env.start(&three_steps(&gate), Start::default()).await;
    env.claimed(run, "slow").await;
    env.silence(run, 3700);
    let other = env.orchestrator().await;
    assert_eq!(other.record_runs_not_taken_over().await.unwrap(), 1);
    gate.open();
    let old = tokio::time::timeout(Duration::from_secs(30), old).await;
    let old = old.expect("it never stopped").unwrap();
    assert!(old.as_ref().is_err_and(|e| e.is_replaced()), "{old:?}");
    let events = env.events(run).await;
    assert_eq!(count(&events, "run_lost", ""), 1);
    assert_eq!(count(&events, "outputs_committed", "slow"), 0);
    assert_eq!(count(&events, "run_finished", ""), 0);
}

#[tokio::test]
async fn resuming_an_interrupted_run_ends_the_wait_for_good() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, gate) = env.interrupted().await;
    gate.open();
    let (engine, lock) = (env.orchestrator().await, env.lock(&three_steps(&gate)));
    let plan = core_types::reuse::ReusePlan {
        resume: true,
        ..testkit::reuse_from(run)
    };
    let resumed = engine.run_reusing(&lock, Some(plan.clone()), CancellationToken::new());
    let r = resumed.await.unwrap();
    succeeded(&r);
    assert_ne!(r.run_id, run);
    let events = env.events(run).await;
    // Logs of its last attempt may be saved after that.
    let lost = events.iter().any(|e| matches!(e, Event::RunLost { .. }));
    assert!(lost, "{events:#?}");
    let why = env.refused(run).await;
    assert!(why.contains("recorded as lost"), "{why}");

    // One that is still going is not resumed beside itself.
    gate.close();
    let (going, orchestrator) = env.start(&three_steps(&gate), Start::default()).await;
    env.claimed(going, "slow").await;
    let plan = core_types::reuse::ReusePlan {
        from_run: going,
        ..plan
    };
    let resumed = engine.run_reusing(&lock, Some(plan), CancellationToken::new());
    let e = resumed.await.unwrap_err().to_string();
    assert!(e.contains("has not ended"), "{e}");
    gate.open();
    succeeded(&orchestrator.await.unwrap().unwrap());
}

#[tokio::test]
async fn a_run_started_by_another_version_is_not_taken_over() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, _gate) = env.interrupted().await;
    testkit::sql(
        &env.db,
        &format!("UPDATE elrio_runs SET engine_version = '0.0.1' WHERE run_id = '{run}'"),
    );
    let why = env.refused(run).await;
    assert!(why.contains("runs on elrio 0.0.1"), "{why}");
    let other = env.orchestrator().await;
    assert_eq!(other.runs_to_take_over(NAME).await.unwrap(), []);
    assert_eq!(env.stands(run).await, RunState::Interrupted);
}

#[tokio::test]
async fn a_run_without_workers_is_lost_as_before() {
    let env = Env::new().await;
    let gate = testkit::Gate::new(env.dir.path());
    let (engine, lock) = (env.engine().await, env.lock(&three_steps(&gate)));
    let run = RunId::new();
    let going: Going = tokio::spawn(async move {
        let start = Start {
            run_id: Some(run),
            ..Start::default()
        };
        let cancel = CancellationToken::new();
        engine.run_started(&lock, None, cancel, start).await
    });
    until(async || {
        let events = env.events(run).await;
        (count(&events, "task_started", "slow") == 1).then_some(())
    })
    .await;
    die(going).await;
    env.silence(run, 61);
    assert_eq!(env.stands(run).await, RunState::Lost);
    let why = env.refused(run).await;
    assert!(why.contains("run on workers"), "{why}");
    let other = env.orchestrator().await;
    // `elrio serve` leaves it to the next run, as before.
    assert_eq!(other.record_runs_not_taken_over().await.unwrap(), 0);
    assert_eq!(other.record_lost_runs().await.unwrap(), 1);
}

#[tokio::test]
async fn a_run_that_was_told_to_stop_is_stopped_not_carried_on() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    let (run, _gate) = env.interrupted().await;
    let slow = env.attempt(run, "slow").await;
    let log = env.engine().await.log().clone();
    log.stop_run(run, Actor::Operator, None).await.unwrap();
    let r = env.take_over(run).await.unwrap();
    assert_eq!(r.status, RunStatus::Cancelled, "{r:#?}");
    env.over(slow).await;
    let events = env.events(run).await;
    assert_eq!(count(&events, "task_cancelled", "slow"), 1);
    assert_eq!(count(&events, "task_ready", "last"), 0);
}

#[tokio::test]
async fn a_run_whose_orchestrator_got_ctrl_c_is_not_taken_over() {
    let env = Env::new().await;
    // The step ignores nothing, but no worker is there to end it.
    let gate = testkit::Gate::new(env.dir.path());
    let (engine, lock) = (env.orchestrator().await, env.lock(&three_steps(&gate)));
    let (run, stop) = (RunId::new(), CancellationToken::new());
    let worker = env.worker().await;
    let going: Going = tokio::spawn({
        let stop = stop.clone();
        let start = Start {
            run_id: Some(run),
            ..Start::default()
        };
        async move { engine.run_started(&lock, None, stop, start).await }
    });
    env.claimed(run, "slow").await;
    worker.abort();
    stop.cancel();
    let held = format!("SELECT held_for_s FROM elrio_runs WHERE run_id = '{run}'");
    until(async || (testkit::sql(&env.db, &held) == ["0"]).then_some(())).await;
    // And a second Ctrl-C.
    die(going).await;
    env.silence(run, 120);
    assert_eq!(env.stands(run).await, RunState::Lost);
}

#[tokio::test]
async fn an_input_that_was_being_copied_is_not_copied_twice() {
    let env = Env::new().await;
    let gate = testkit::Gate::new(env.dir.path());
    gate.open();
    let mut spec = three_steps(&gate);
    spec["inputs"]["words"]["path"] = json!("s3://data/words.txt");
    let (run, going) = env.start(&spec, Start::default()).await;
    let copy = env.attempt(run, "source:words").await;
    die(going).await;
    env.silence(run, 120);
    let _worker = env.worker().await;
    succeeded(&env.take_over(run).await.unwrap());
    let q = env.queue().await;
    assert_eq!(q.attempts_for(run, "source:words").await.unwrap(), [copy]);
    assert_eq!(count(&env.events(run).await, "source_mirrored", "words"), 1);
}

/// Every kind of step: a decision and what it chooses and leaves out, a
/// table made by a step, one step for each of its rows, and one that
/// gathers them; and a step that fails, with one that needed it.
fn every_kind() -> Value {
    let upper = ["toytool", "case", "upper", "{inputs.src}", "{outputs.out}"];
    let words = || json!({ "src": { "from": "inputs.words" } });
    let mut choose = step(
        &["toytool", "decide", "{inputs.src}", "1000", "{outputs.out}"],
        words(),
    );
    choose["kind"] = json!("decision");
    let mut big = step(&upper, words());
    big["when"] = json!({ "decision": "choose", "equals": "big" });
    let mut small = step(
        &["toytool", "case", "lower", "{inputs.src}", "{outputs.out}"],
        words(),
    );
    small["when"] = json!({ "decision": "choose", "equals": "small" });
    let mut find = step(
        &["toytool", "concat", "{outputs.out}", "{inputs.src}"],
        json!({ "src": { "from": "inputs.found" } }),
    );
    find["outputs"]["out"]["table"] = json!({ "key": "key" });
    let mut each = step(
        &["toytool", "count", "{inputs.src}", "{outputs.out}"],
        words(),
    );
    each["for_each"] = json!("steps.find.outputs.out");
    each["params"] = json!({ "key": "{row.key}" });
    let all = json!({ "src": { "from": "steps.each[*].outputs.out" } });
    json!({
        "scheme": 1,
        "inputs": { "words": { "path": "s3://data/words.txt" }, "found": { "path": "found.csv" } },
        "steps": {
            "choose": choose, "big": big, "small": small, "find": find, "each": each,
            "all": step(&["toytool", "concat", "{outputs.out}", "{inputs.src}"], all),
            "bad": step(&["toytool", "no-such-thing"], words()),
            "after_bad": step(&upper, json!({ "src": { "from": "steps.bad.outputs.out" } })),
        }
    })
}

/// The orchestrator dies after the first entry of its history, in another
/// run after the second, and so on to the last. Whatever it had got to, the
/// run ends the same, with every entry once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wherever_the_orchestrator_dies_the_run_ends_the_same_with_each_entry_once() {
    let env = Env::new().await;
    let _worker = env.worker().await;
    // Two machines went away while `all` was theirs.
    testkit::sql(
        &env.db,
        "CREATE FUNCTION handed_back() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           NEW.handbacks := '[{\"worker\": \"gone-1\", \"notice\": null, \"usage\": null},
                              {\"worker\": \"gone-2\", \"notice\": null, \"usage\": null}]';
           RETURN NEW; END $$;
         CREATE TRIGGER handed_back BEFORE INSERT ON elrio_tasks FOR EACH ROW
           WHEN (NEW.step = 'all') EXECUTE FUNCTION handed_back()",
    );
    let start = || Start {
        title: Some("Batch 3".into()),
        ..Start::default()
    };
    let (run, whole) = env.start(&every_kind(), start()).await;
    let whole = whole.await.unwrap().unwrap();
    assert_eq!(
        whole.status,
        RunStatus::Failed,
        "only `bad` fails: {whole:#?}"
    );
    let states = |r: &RunReport| -> BTreeMap<String, String> {
        let steps = r.steps.iter();
        steps
            .map(|(n, s)| {
                let what = (
                    s.state,
                    s.manifest,
                    &s.decision,
                    s.failure.as_ref().map(|f| &f.reason),
                );
                (n.to_string(), format!("{what:?}"))
            })
            .collect()
    };
    let expected = tally(&env.events(run).await);
    let entries: usize = expected.values().sum();
    assert!(entries > 35, "{expected:#?}");
    let handed_back = ("task_handed_back".to_owned(), "all".to_owned());
    assert_eq!(expected.get(&handed_back), Some(&2));

    // The database stops answering the orchestrator after its nth entry, as
    // if it had been replaced, and it writes nothing more.
    testkit::sql(
        &env.db,
        "CREATE TABLE cut (run_id TEXT PRIMARY KEY, entries INT NOT NULL);
         CREATE FUNCTION a_cut() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           PERFORM 1 FROM cut WHERE run_id = NEW.run_id FOR UPDATE;
           IF (SELECT count(*) FROM elrio_events WHERE run_id = NEW.run_id)
              >= (SELECT entries FROM cut WHERE run_id = NEW.run_id) THEN
             RAISE EXCEPTION 'cut' USING ERRCODE = 'TBREP';
           END IF;
           RETURN NEW; END $$;
         CREATE TRIGGER a_cut BEFORE INSERT ON elrio_events FOR EACH ROW EXECUTE FUNCTION a_cut()",
    );
    let one = async |nth: usize| {
        let (engine, lock) = (env.orchestrator().await, env.lock(&every_kind()));
        let run = RunId::new();
        testkit::sql(&env.db, &format!("INSERT INTO cut VALUES ('{run}', {nth})"));
        let start = Start {
            run_id: Some(run),
            ..start()
        };
        let cut = engine.run_started(&lock, None, CancellationToken::new(), start);
        let e = cut.await.unwrap_err();
        let replaced = matches!(e, EngineError::EventLog(EventLogError::Replaced));
        assert!(replaced, "{nth}: {e:?}");
        assert_eq!(env.events(run).await.len(), nth);
        testkit::sql(&env.db, &format!("DELETE FROM cut WHERE run_id = '{run}'"));
        env.silence(run, 120);
        let r = env.take_over(run).await.unwrap();
        assert_eq!(r.status, whole.status, "{nth}");
        assert_eq!(states(&r), states(&whole), "{nth}");
        assert_eq!(r.failed_inputs, whole.failed_inputs);
        let mut events = tally(&env.events(run).await);
        let taken = ("run_taken_over".to_owned(), String::new());
        assert_eq!(events.remove(&taken), Some(1));
        assert_eq!(events, expected, "{nth}");
    };
    use futures::StreamExt;
    futures::stream::iter(1..entries)
        .for_each_concurrent(6, one)
        .await;
}
