//! Pages answer quickly, and say what is really going on (ARCHITECTURE.md
//! §15).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use core_types::Digest;
use core_types::event::{Event, RunStatus};
use core_types::ids::{AttemptId, RunId};
use core_types::usage::Reading;
use engine::queue::PgQueue;
use engine::run::{AttemptOutcome, Engine, Job, TaskSpec};
use engine::run_list::RunLists;
use engine::view::{RunFilter, RunSummary, StepCounts, list_runs, load_run};
use executor_local::ProcessExecutor;
use serde_json::json;

async fn engine(dir: &Path, db: &str) -> Engine {
    let ex = Arc::new(ProcessExecutor::new("/bin:/usr/bin"));
    common::open_local(&dir.join("store"), db, ex, 4)
        .await
        .unwrap()
}

fn run_started() -> Event {
    Event::RunStarted {
        plan_hash: Digest::of_blob(b"plan"),
        engine_version: "test".into(),
        executor: "process".into(),
        bindings: BTreeMap::new(),
        reuse: None,
        pipeline: None,
        samplesheets: Default::default(),
        started_by: None,
        approved_by: None,
        pipeline_version: None,
        results: Default::default(),
        settings: Default::default(),
        left_out: Default::default(),
    }
}

/// A job for a worker: `count` in `run`.
fn job(run: RunId) -> TaskSpec {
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
        run_id: run,
        attempt: AttemptId::new(),
        step: "count".parse().unwrap(),
        task_hash: identity.task_hash().unwrap(),
        identity,
        env: core_types::plan::ResolvedEnv::Process {},
        kind: core_types::spec::StepKind::Task,
        resources: Default::default(),
        input_sizes: Default::default(),
        image_ref: None,
    }
}

/// Starts a step of `run`: what the history says before it ends.
async fn start_step(engine: &Engine, run: RunId, t: &TaskSpec) {
    for e in [
        Event::TaskReady {
            step: t.step.clone(),
            task_hash: t.task_hash,
        },
        Event::TaskStarted {
            step: t.step.clone(),
            task_hash: t.task_hash,
            attempt: t.attempt,
        },
    ] {
        engine.log().append(run, e).await.unwrap();
    }
}

async fn state_of(engine: &Engine, run: RunId) -> String {
    let v = load_run(engine, run).await.unwrap().unwrap();
    v.steps["count"].state.label().to_owned()
}

async fn counts(engine: &Engine) -> StepCounts {
    let runs = list_runs(engine, None, 50, &RunFilter::default()).await;
    runs.unwrap()[0].steps.clone()
}

#[tokio::test]
async fn a_step_waiting_for_a_machine_is_not_shown_as_running() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let queue = PgQueue::connect(&db, "q").await.unwrap();
    let run = RunId::new();
    engine.log().run_alive(run, "orchestrator-1").await.unwrap();
    engine.log().append(run, run_started()).await.unwrap();
    let t = job(run);
    start_step(&engine, run, &t).await;
    queue.enqueue(&Job::Task(t.clone())).await.unwrap();
    assert_eq!(state_of(&engine, run).await, "queued");
    let c = counts(&engine).await;
    assert_eq!((c.queued, c.running), (1, 0));

    // A worker takes it.
    let lease = Duration::from_secs(60);
    let claimed = queue.claim("w1", lease, 3).await.unwrap().unwrap();
    assert_eq!(state_of(&engine, run).await, "running");
    let c = counts(&engine).await;
    assert_eq!((c.queued, c.running), (0, 1));

    // Its machine goes away without a word: nobody runs it now.
    testkit::expire_lease(&db, &t.attempt.to_string());
    assert_eq!(state_of(&engine, run).await, "queued");

    // Another takes it, and finishes. The run has yet to record that.
    let again = queue.claim("w2", lease, 3).await.unwrap().unwrap();
    assert_eq!(again.id, claimed.id);
    assert_eq!(state_of(&engine, run).await, "running");
    let done = AttemptOutcome::Cancelled;
    assert!(
        queue
            .complete(again.id, "w2", &done, None, None)
            .await
            .unwrap()
    );
    assert_eq!(state_of(&engine, run).await, "running");
}

#[tokio::test]
async fn a_step_run_by_the_run_itself_never_waits_for_a_machine() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let run = RunId::new();
    engine.log().run_alive(run, "laptop").await.unwrap();
    engine.log().append(run, run_started()).await.unwrap();
    start_step(&engine, run, &job(run)).await;
    assert_eq!(state_of(&engine, run).await, "running");
}

/// A history of `steps` steps, each done, with the entries a real one has.
async fn long_run(engine: &Engine, steps: usize) -> RunId {
    let run = RunId::new();
    engine.log().run_alive(run, "orchestrator-1").await.unwrap();
    engine.log().append(run, run_started()).await.unwrap();
    for i in 0..steps {
        step_done(engine, run, i).await;
    }
    run
}

async fn step_done(engine: &Engine, run: RunId, i: usize) {
    let (step, task_hash, attempt) = (
        format!("count[s{i}]").parse().unwrap(),
        Digest::of_blob(b"t"),
        AttemptId::new(),
    );
    let step: core_types::StepId = step;
    for e in [
        Event::TaskReady {
            step: step.clone(),
            task_hash,
        },
        Event::TaskStarted {
            step: step.clone(),
            task_hash,
            attempt,
        },
        Event::TaskSucceeded {
            step: step.clone(),
            task_hash,
            attempt,
        },
        Event::OutputsCommitted {
            step: step.clone(),
            task_hash,
            manifest: Digest::of_blob(b"m"),
            blobs: vec![Digest::of_blob(b"b")],
        },
    ] {
        engine.log().append(run, e).await.unwrap();
    }
}

async fn list(lists: &RunLists, engine: &Engine) -> Vec<RunSummary> {
    lists
        .list(engine, None, 50, &RunFilter::default())
        .await
        .unwrap()
}

/// A server that keeps its place in each run must say exactly what one that
/// reads everything says, whatever happens to the runs meanwhile.
#[tokio::test]
async fn the_kept_list_of_runs_says_what_the_whole_history_says() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    // Entries count as settled at once, so that it moves on each time.
    let lists = RunLists::settling_after(Duration::ZERO);
    let same = async |what: &str| {
        let kept = list(&lists, &engine).await;
        // What each run's own page reads, which keeps nothing.
        let mut whole = Vec::new();
        for r in &kept {
            let page = load_run(&engine, r.run_id).await.unwrap().unwrap();
            whole.push(page.summary());
        }
        assert_eq!(kept, whole, "{what}");
        kept
    };
    let run = long_run(&engine, 2).await;
    same("a run under way").await;
    step_done(&engine, run, 2).await;
    assert_eq!(same("one more step").await[0].steps.done, 3);
    let finished = Event::RunFinished {
        status: RunStatus::Succeeded,
        reason: None,
    };
    engine.log().append(run, finished).await.unwrap();
    same("finished").await;
    // What people do to a finished run.
    engine
        .log()
        .title_run(run, Some("Batch 3"), None)
        .await
        .unwrap();
    let kept = same("given a title").await;
    assert_eq!(kept[0].title.as_deref(), Some("Batch 3"));
    assert_eq!(kept[0].steps.done, 3);
    engine
        .log()
        .projects()
        .create("Tumour atlas", Some("ATLAS".parse().unwrap()), None)
        .await
        .unwrap();
    let filing = engine::eventlog::Filing::Project(Some("ATLAS".parse().unwrap()));
    engine.log().file_run(run, filing, None).await.unwrap();
    assert!(same("filed").await[0].project.is_some());
    // A project's page leaves the run's history alone.
    let imaging: core_types::project::ProjectKey = "IMAGING".parse().unwrap();
    let log = engine.log();
    log.projects()
        .create("Imaging", Some(imaging.clone()), None)
        .await
        .unwrap();
    let analysis = log
        .analyses()
        .create("Batch 3", Some(&"ATLAS".parse().unwrap()), None)
        .await
        .unwrap();
    let filing = engine::eventlog::Filing::Analysis(Some(analysis));
    log.file_run(run, filing, None).await.unwrap();
    same("filed in an analysis").await;
    log.analyses()
        .file(analysis, Some(&imaging), None)
        .await
        .unwrap();
    let moved = same("its analysis moved to another project").await;
    assert_eq!(moved[0].project, Some(imaging));
    let second = long_run(&engine, 1).await;
    let both = same("a second run").await;
    assert_eq!(both[0].run_id, second);
    // Its machine stops without a word.
    testkit::sql(
        &db,
        "UPDATE elrio_runs SET last_seen = now() - interval '10 minutes'",
    );
    same("lost").await;
}

/// Two entries written at the same moment can become visible in the other
/// order. Neither may be missed.
#[tokio::test]
async fn an_entry_that_arrives_late_is_not_missed() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::default();
    let run = long_run(&engine, 1).await;
    list(&lists, &engine).await;
    // A step's first entry gets its place in the history, but is not
    // visible until its transaction ends.
    let (mut writer, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let held = writer.transaction().await.unwrap();
    let e = Event::TaskReady {
        step: "late".parse().unwrap(),
        task_hash: Digest::of_blob(b"t"),
    };
    held.execute(
        "INSERT INTO elrio_events (run_id, ts_ms, kind, payload) VALUES ($1, 1, 'task_ready', $2)",
        &[&run.to_string(), &serde_json::to_value(&e).unwrap()],
    )
    .await
    .unwrap();
    engine
        .log()
        .title_run(run, Some("Batch 3"), None)
        .await
        .unwrap();
    let before = list(&lists, &engine).await;
    assert_eq!(before[0].title.as_deref(), Some("Batch 3"));
    assert_eq!(before[0].steps.total, 1);
    held.commit().await.unwrap();
    assert_eq!(list(&lists, &engine).await[0].steps.total, 2);
}

/// A run's stream asks every second, for as long as someone watches.
#[tokio::test]
async fn only_new_readings_are_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let (run, a, b) = (RunId::new(), AttemptId::new(), AttemptId::new());
    let reading = serde_json::to_string(&Reading::default()).unwrap();
    for (attempt, n) in [(a, 3), (b, 2)] {
        testkit::sql(
            &db,
            &format!(
                "INSERT INTO elrio_readings (attempt, run_id, seq, ts_ms, reading, cpus, memory_mb)
                 SELECT '{attempt}', '{run}', n, n, '{reading}', 1, 1 FROM generate_series(1, {n}) n"
            ),
        );
    }
    let live = engine.live();
    let seqs = |r: Vec<engine::live::LiveReading>| -> Vec<(AttemptId, i32)> {
        r.into_iter().map(|r| (r.attempt, r.seq)).collect()
    };
    let new = live.new_readings(&[(a, 2), (b, 2)]).await.unwrap();
    assert_eq!(seqs(new), [(a, 3)]);
    let mut latest = seqs(live.latest_readings(&[a, b]).await.unwrap());
    latest.sort();
    let mut each = [(a, 3), (b, 2)];
    each.sort();
    assert_eq!(latest, each);
}

/// Records reading `seq` of `t`, as a worker does.
fn reading(db: &str, t: &TaskSpec, seq: i64, ts_ms: i64, elapsed_ms: u64) {
    let r = Reading {
        elapsed_ms,
        ..Default::default()
    };
    let r = serde_json::to_string(&r).unwrap();
    testkit::sql(
        db,
        &format!(
            "INSERT INTO elrio_readings (attempt, run_id, seq, ts_ms, reading, cpus, memory_mb)
             VALUES ('{}', '{}', {seq}, {ts_ms}, '{r}', 1, 1)",
            t.attempt, t.run_id
        ),
    );
}

/// 20 minutes on a machine that is reclaimed, 10 of waiting, then 30 seconds
/// on the next.
#[tokio::test]
async fn a_step_on_its_second_machine_shows_its_time_there() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let queue = PgQueue::connect(&db, "q").await.unwrap();
    let run = RunId::new();
    engine.log().run_alive(run, "o").await.unwrap();
    engine.log().append(run, run_started()).await.unwrap();
    let t = job(run);
    start_step(&engine, run, &t).await;
    queue.enqueue(&Job::Task(t.clone())).await.unwrap();
    let lease = Duration::from_secs(60);
    let c = queue.claim("w1", lease, 3).await.unwrap().unwrap();
    let live = engine.live();
    let before = live.readings_since(t.attempt, 0).await.unwrap();
    assert!(before.is_empty(), "nothing is said about a first machine");
    let (now, minute) = (engine::live::now_ms(), 60_000);
    for i in 1..=20 {
        reading(&db, &t, i, now - (31 - i) * minute, (i * minute) as u64);
    }
    assert!(queue.release(c.id, "w1", None, None, None).await.unwrap());
    let step = async || {
        let v = load_run(&engine, run).await.unwrap().unwrap();
        v.steps["count"].clone()
    };
    // It has waited since then, not since it was first asked for.
    let s = step().await;
    assert_eq!(s.state.label(), "queued");
    let since = s.waiting_since_ms.unwrap();
    assert!(
        (now - 5_000..now + minute).contains(&since),
        "{since} at {now}"
    );

    queue.claim("w2", lease, 3).await.unwrap().unwrap();
    let ran = |s: &engine::view::StepView, now| {
        engine::view::ran_ms(false, None, s.reading.as_ref(), now)
    };
    let s = step().await;
    assert_eq!((s.state.label(), s.waiting_since_ms), ("running", None));
    assert_eq!(ran(&s, now), None, "not measured there yet");
    let seen = s.reading.unwrap().seq;
    let now = engine::live::now_ms();
    // Its rows are numbered from 10 million (ARCHITECTURE.md §14.3).
    reading(&db, &t, 10_000_001, now, 30_000);
    assert_eq!(ran(&step().await, now), Some(30_000));
    // A page that is open hears of it too.
    let new = live.new_readings(&[(t.attempt, seen)]).await.unwrap();
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].reading.elapsed_ms, 30_000);
}

/// What it had under way is no longer waiting for anything, whether or not
/// its steps are still in the queue.
#[tokio::test]
async fn a_lost_runs_counts_are_the_same_in_the_list_and_on_its_page() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let queue = PgQueue::connect(&db, "q").await.unwrap();
    let run = RunId::new();
    engine.log().run_alive(run, "o").await.unwrap();
    engine.log().append(run, run_started()).await.unwrap();
    let t = job(run);
    start_step(&engine, run, &t).await;
    queue.enqueue(&Job::Task(t.clone())).await.unwrap();
    let kept = RunLists::settling_after(Duration::ZERO);
    let c = list(&kept, &engine).await[0].steps.clone();
    assert_eq!((c.queued, c.running), (1, 0));
    let lost = Event::RunLost {
        host: "o".into(),
        last_seen_ms: 1,
    };
    engine.log().append(run, lost).await.unwrap();
    for what in ["still in the queue", "tidied away"] {
        let page = load_run(&engine, run).await.unwrap().unwrap().summary();
        assert_eq!((page.steps.queued, page.steps.running), (0, 1), "{what}");
        assert_eq!(list(&kept, &engine).await[0], page, "{what}");
        assert_eq!(list(&RunLists::default(), &engine).await[0], page, "{what}");
        testkit::sql(&db, "UPDATE elrio_tasks SET state = 'done'");
    }
    // A step's last word can come after the run was recorded as lost.
    let done = Event::TaskSucceeded {
        step: t.step.clone(),
        task_hash: t.task_hash,
        attempt: t.attempt,
    };
    engine.log().append(run, done).await.unwrap();
    let page = load_run(&engine, run).await.unwrap().unwrap().summary();
    assert_eq!(page.steps.running, 0);
    assert_eq!(list(&kept, &engine).await[0], page);
    // So can the first word of one.
    let ready = Event::TaskReady {
        step: "merge".parse().unwrap(),
        task_hash: t.task_hash,
    };
    engine.log().append(run, ready).await.unwrap();
    let page = load_run(&engine, run).await.unwrap().unwrap().summary();
    assert_eq!(page.steps.total, 2);
    assert_eq!(list(&kept, &engine).await[0], page);
}

/// After an outage a run writes entries with the time it first tried. Such
/// an old time does not mean that nothing can still appear before them.
#[tokio::test]
async fn an_entry_with_an_old_time_does_not_hide_a_late_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::default();
    let run = long_run(&engine, 1).await;
    // It started long ago.
    testkit::sql(
        &db,
        "ALTER TABLE elrio_events DISABLE TRIGGER USER;
         UPDATE elrio_events SET ts_ms = 1;
         ALTER TABLE elrio_events ENABLE TRIGGER USER",
    );
    list(&lists, &engine).await;
    let write = "INSERT INTO elrio_events (run_id, ts_ms, kind, payload) VALUES ($1, 1, $2, $3)";
    let connect = async || {
        let (c, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        c
    };
    let (mut slow, mut slower, quick) = (connect().await, connect().await, connect().await);
    let id = run.to_string();
    let title_event = |t: &str| json!({ "type": "run_titled", "title": t });
    let first = slow.transaction().await.unwrap();
    first
        .execute(write, &[&id, &"run_titled", &title_event("Batch 3")])
        .await
        .unwrap();
    let second = slower.transaction().await.unwrap();
    second
        .execute(write, &[&id, &"run_titled", &title_event("Batch 4")])
        .await
        .unwrap();
    let e = Event::TaskReady {
        step: "late".parse().unwrap(),
        task_hash: Digest::of_blob(b"t"),
    };
    let e = serde_json::to_value(&e).unwrap();
    quick
        .execute(write, &[&id, &"task_ready", &e])
        .await
        .unwrap();
    assert_eq!(list(&lists, &engine).await[0].steps.total, 2);
    first.commit().await.unwrap();
    let title = async || list(&lists, &engine).await[0].title.clone();
    assert_eq!(title().await.as_deref(), Some("Batch 3"));
    // Reading it again from its beginning settles no more than before.
    second.commit().await.unwrap();
    assert_eq!(title().await.as_deref(), Some("Batch 4"));
    // The newest title stands, also when an older one shows only after it.
    let held = slow.transaction().await.unwrap();
    held.execute(write, &[&id, &"run_titled", &title_event("Batch 5")])
        .await
        .unwrap();
    quick
        .execute(write, &[&id, &"run_titled", &title_event("Batch 6")])
        .await
        .unwrap();
    assert_eq!(title().await.as_deref(), Some("Batch 6"));
    held.commit().await.unwrap();
    assert_eq!(title().await.as_deref(), Some("Batch 6"));
}

/// The history of a run of `spec` that has started and named no step yet.
async fn start_run_of(engine: &Engine, dir: &Path, spec: serde_json::Value) -> RunId {
    use core_types::catalogue::{PipelineRef, PipelineSource};
    let folder = dir.join(RunId::new().to_string());
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("pipeline.json"), spec.to_string()).unwrap();
    let (tree, _) = engine::catalogue::snapshot(engine.blobs(), &folder, dir)
        .await
        .unwrap();
    let mut started = run_started();
    if let Event::RunStarted {
        pipeline_version,
        bindings,
        ..
    } = &mut started
    {
        *pipeline_version = Some(PipelineRef {
            name: None,
            version: None,
            tree,
            source: PipelineSource::Local {
                path: folder.display().to_string(),
            },
        });
        for row in ["a", "b", "c"] {
            let id = format!("samples/{row}/reads/0").parse().unwrap();
            bindings.insert(id, format!("/{row}.fq"));
        }
    }
    let run = RunId::new();
    engine.log().run_alive(run, "o").await.unwrap();
    engine.log().append(run, started).await.unwrap();
    run
}

fn three_steps(for_each: serde_json::Value) -> serde_json::Value {
    let step = |inputs: serde_json::Value| {
        json!({
            "env": { "process": {} }, "command": { "argv": ["true"] },
            "inputs": inputs, "outputs": { "out": { "path": "out" } }
        })
    };
    let mut count = step(json!({ "reads": { "from": "row.reads" } }));
    count["for_each"] = for_each;
    json!({
        "scheme": 1,
        "tables": { "samples": { "key": "sample", "files": ["reads"] } },
        "steps": {
            "all": step(json!({ "n": { "from": "steps.count[*].outputs.out", "stage_as": "n/{key}" } })),
            "count": count,
            "report": step(json!({ "n": { "from": "steps.all.outputs.out" } }))
        }
    })
}

#[tokio::test]
async fn a_run_says_which_steps_are_still_to_come() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::settling_after(Duration::ZERO);
    let run = start_run_of(&engine, dir.path(), three_steps(json!("samples"))).await;
    // Nothing has started, and it is known to have 5 tasks.
    let view = load_run(&engine, run).await.unwrap().unwrap();
    assert!(view.steps.is_empty());
    let planned: Vec<_> = view
        .planned
        .iter()
        .map(|p| (p.name.as_str(), p.per_row, p.tasks))
        .collect();
    assert_eq!(
        planned,
        [
            ("count", true, Some(3)),
            ("all", false, Some(1)),
            ("report", false, Some(1))
        ]
    );
    let c = view.summary().steps;
    assert_eq!((c.total, c.pending, c.at_least), (5, 5, false));

    // One that starts is one fewer to come, and not one more.
    let mut t = job(run);
    t.step = "count[a]".parse().unwrap();
    start_step(&engine, run, &t).await;
    // Once it is lost, the list no longer keeps its steps, and says the same.
    for lost in [false, true] {
        if lost {
            let lost = Event::RunLost {
                host: "o".into(),
                last_seen_ms: 1,
            };
            engine.log().append(run, lost).await.unwrap();
        }
        let page = load_run(&engine, run).await.unwrap().unwrap().summary();
        let c = &page.steps;
        assert_eq!((c.total, c.pending, c.running), (5, 4, 1), "lost: {lost}");
        assert_eq!(list(&lists, &engine).await[0], page, "lost: {lost}");
    }
}

#[tokio::test]
async fn a_run_whose_number_of_tasks_is_not_known_says_at_least() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let some = json!({ "table": "samples", "where": { "status": "1" } });
    let run = start_run_of(&engine, dir.path(), three_steps(some)).await;
    let c = load_run(&engine, run)
        .await
        .unwrap()
        .unwrap()
        .summary()
        .steps;
    // The two steps that run once, and none of the other: it may have none.
    assert_eq!((c.total, c.at_least), (2, true));
}

#[tokio::test]
async fn a_run_whose_pipeline_is_gone_still_has_a_page() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let run = start_run_of(&engine, dir.path(), three_steps(json!("samples"))).await;
    let blobs = dir.path().join("store/cas");
    std::fs::rename(&blobs, dir.path().join("gone")).unwrap();
    std::fs::create_dir(&blobs).unwrap();
    let view = load_run(&engine, run).await.unwrap().unwrap();
    assert!(view.planned.is_empty());
    assert_eq!(list(&RunLists::default(), &engine).await[0].steps.total, 0);
}

/// Where the snapshot of the only pipeline in the store is kept.
fn snapshot_of(view: &engine::view::RunView, dir: &Path) -> std::path::PathBuf {
    let hex = view.pipeline_version.as_ref().unwrap().tree.to_hex();
    let mut look = vec![dir.join("store/cas")];
    while let Some(d) = look.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                look.push(p);
            } else if p.to_string_lossy().replace('/', "").ends_with(&hex) {
                return p;
            }
        }
    }
    panic!("no snapshot in the store")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_does_not_answer_holds_up_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let other = engine(dir.path(), &db).await;
    let run = start_run_of(&other, dir.path(), three_steps(json!("samples"))).await;
    let snapshot = snapshot_of(&load_run(&other, run).await.unwrap().unwrap(), dir.path());
    let bytes = std::fs::read(&snapshot).unwrap();
    // Whoever opens a named pipe waits until something is written to it.
    std::fs::remove_file(&snapshot).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&snapshot)
        .status()
        .unwrap();
    assert!(made.success());

    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::settling_after(Duration::ZERO);
    let first = async {
        let runs = list(&lists, &engine).await;
        (std::time::Instant::now(), runs)
    };
    let second = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let failed = RunFilter {
            states: vec![engine::view::RunState::Failed],
            ..RunFilter::default()
        };
        lists.list(&engine, None, 50, &failed).await.unwrap();
        std::time::Instant::now()
    };
    let both = async { tokio::join!(first, second) };
    let answered = tokio::time::timeout(Duration::from_secs(20), both).await;
    // It is let go however this ends: a test cannot end with a file half open.
    let write = std::thread::spawn(move || std::fs::write(&snapshot, bytes));
    let ((first_at, runs), second_at) = answered.expect("the list waits for the store");
    assert_eq!(runs[0].steps.total, 0, "it is not known yet");
    assert!(second_at < first_at, "one reader held up another");
    write.join().unwrap().unwrap();
    // The answer that came late is used.
    for _ in 0..100 {
        if list(&lists, &engine).await[0].steps.total == 5 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the list never counted the steps to come");
}

#[tokio::test]
async fn a_store_that_was_away_once_is_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let other = engine(dir.path(), &db).await;
    let run = start_run_of(&other, dir.path(), three_steps(json!("samples"))).await;
    let snapshot = snapshot_of(&load_run(&other, run).await.unwrap().unwrap(), dir.path());
    // A folder where the file was: it opens, and reading it fails.
    let aside = dir.path().join("aside");
    std::fs::rename(&snapshot, &aside).unwrap();
    std::fs::create_dir(&snapshot).unwrap();
    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::settling_after(Duration::ZERO);
    assert_eq!(list(&lists, &engine).await[0].steps.total, 0);
    std::fs::remove_dir(&snapshot).unwrap();
    std::fs::rename(&aside, &snapshot).unwrap();
    assert_eq!(list(&lists, &engine).await[0].steps.total, 5);
}

#[tokio::test]
async fn a_run_says_up_to_how_many_tasks_a_table_can_lead_to_until_it_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let lists = RunLists::settling_after(Duration::ZERO);
    let mut spec = three_steps(json!("steps.find.outputs.found"));
    spec["steps"]["find"] = json!({
        "env": { "process": {} }, "command": { "argv": ["true"] },
        "outputs": { "found": {
            "path": "found.csv",
            "table": { "key": "cluster", "files": ["reads"], "max_rows": 50 }
        } }
    });
    let run = start_run_of(&engine, dir.path(), spec).await;
    let step = async |name: &str| {
        let view = load_run(&engine, run).await.unwrap().unwrap();
        let planned = view.planned.iter().find(|p| p.name == name);
        serde_json::to_value(planned.unwrap()).unwrap()
    };
    let count = json!({ "name": "count", "per_row": true, "up_to": 50, "made_by": "find" });
    assert_eq!(step("count").await, count);
    let said = async |engine: &Engine| {
        let page = load_run(engine, run).await.unwrap().unwrap().summary();
        assert_eq!(list(&lists, engine).await[0], page);
        (page.steps.total, page.steps.at_least)
    };
    assert_eq!(said(&engine).await, (3, true));

    let planned: Event = serde_json::from_value(json!({
        "type": "steps_planned",
        "step": "find",
        "tables": { "found": { "digest": Digest::of_blob(b"t"), "rows": 2 } },
        "tasks": { "count": ["count[c1]", "count[c2]"], "all": ["all"], "report": ["report"] },
        "over": { "count": [{ "step": "find", "output": "found", "digest": Digest::of_blob(b"t") }] }
    }))
    .unwrap();
    engine.log().append(run, planned).await.unwrap();
    let count = json!({ "name": "count", "per_row": true, "tasks": 2 });
    assert_eq!(step("count").await, count);
    assert_eq!(said(&engine).await, (5, false));
}
