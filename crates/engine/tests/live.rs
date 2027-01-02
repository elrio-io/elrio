//! Every step's log and readings leave the machine while it runs, and are
//! saved in the store when it ends (ARCHITECTURE.md §5.2, §14.3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Event, RunStatus};
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::ids::AttemptId;
use core_types::logs::Stream;
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::live::Live;
use engine::queue::{PgQueue, QueueDispatcher};
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use engine::worker::{WorkerConfig, run_worker};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

const FAST: Duration = Duration::from_millis(100);

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy")
}

fn executor() -> Arc<ProcessExecutor> {
    Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )))
}

/// An engine that ships and reads every 100 ms.
async fn engine_at(root: &Path, db: &str) -> Engine {
    let engine = Engine::open(root, None, db, executor(), 4)
        .await
        .unwrap()
        .with_reading_interval(FAST)
        .with_ship_interval(FAST);
    common::join_catalogue(&engine).await;
    engine
}

fn spec_value() -> Value {
    serde_json::from_slice(&std::fs::read(fixture().join("spec.json")).unwrap()).unwrap()
}

/// The toy pipeline with `repeat` replaced by `script` (which must write
/// `{outputs.out}`).
fn spec_with_repeat(script: &str) -> Value {
    let mut spec = spec_value();
    spec["steps"]["repeat"]["command"] = json!({ "script": script });
    spec["steps"]["repeat"]["params"] = json!({});
    spec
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

/// Waits for `step`'s first attempt in the latest run to start.
async fn started(engine: &Engine, step: &str) -> AttemptId {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "{step} never started");
        if let Some(run) = engine.log().latest_run().await.unwrap() {
            for e in engine.log().run_events(run).await.unwrap() {
                if let Event::TaskStarted {
                    step: s, attempt, ..
                } = e.event
                    && s.as_str() == step
                {
                    return attempt;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The text of `stream` that has reached the database so far.
async fn live_text(live: &Live, attempt: AttemptId, stream: Stream) -> String {
    let pieces = live.pieces_since(attempt, 0).await.unwrap();
    let bytes: Vec<u8> = pieces
        .into_iter()
        .filter(|p| p.stream == stream)
        .flat_map(|p| p.bytes)
        .collect();
    String::from_utf8(bytes).unwrap()
}

/// Polls until `cond` holds, within `within`.
async fn eventually<F, Fut>(within: Duration, what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + within;
    while !cond().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_running_steps_log_can_be_read_elsewhere() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let name = format!("test-{}", ulid::Ulid::generate());
    let store = tmp.path().join("store");
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool say stderr hello && toytool use --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let worker = tokio::spawn(run_worker(
        engine_at(&store, &url).await,
        Arc::new(PgQueue::connect(&url, &name).await.unwrap()),
        WorkerConfig {
            id: "w".into(),
            lease: Duration::from_secs(10),
            max_claims: 3,
            concurrency: 2,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(50),
            idle_exit: None,
            placement: engine::queue::Placement::Fifo,
            takes: engine::queue::Takes::Any,
            cloud: None,
        },
        CancellationToken::new(),
    ));
    let dispatcher =
        QueueDispatcher::new(Arc::new(PgQueue::connect(&url, &name).await.unwrap()), FAST);
    // The worker and the orchestrator share one store directory, as in the
    // queue tests (the CLI tests cover separate roots with blobs in S3).
    let orch = Engine::open(&store, None, &url, executor(), 4)
        .await
        .unwrap()
        .with_dispatcher(dispatcher);
    let run = tokio::spawn({
        let (orch, lockfile) = (orch.clone(), lockfile.clone());
        async move { orch.run(&lockfile, CancellationToken::new()).await }
    });
    let attempt = started(&orch, "repeat").await;

    // Another machine, with only the database, reads the line while the
    // step is still running: it holds until the test opens its gate.
    let elsewhere = Live::connect(&url).await.unwrap();
    eventually(Duration::from_secs(30), "the line", || async {
        live_text(&elsewhere, attempt, Stream::Stderr).await == "hello\n"
    })
    .await;
    assert!(!run.is_finished(), "the step was still running");
    gate.open();

    let r: RunReport = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    worker.abort();
}

#[tokio::test]
async fn readings_can_be_read_while_the_step_runs() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool use --scratch-mb 4 --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let run = tokio::spawn({
        let (engine, lockfile) = (engine.clone(), lockfile.clone());
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    let attempt = started(&engine, "repeat").await;
    let live = Live::connect(&url).await.unwrap();
    eventually(Duration::from_secs(20), "readings", || async {
        let readings = live.readings_since(attempt, 0).await.unwrap();
        readings.len() >= 3
            && readings
                .iter()
                .any(|r| r.reading.scratch_bytes.is_some_and(|f| f.value >= 4 << 20))
    })
    .await;
    assert!(!run.is_finished(), "the step was still running");
    let readings = live.readings_since(attempt, 0).await.unwrap();
    assert!(
        readings
            .windows(2)
            .all(|w| w[0].seq < w[1].seq && w[0].ts_ms <= w[1].ts_ms),
        "readings are in order"
    );
    gate.open();
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
}

#[tokio::test]
async fn a_run_on_one_machine_can_be_watched_from_another_terminal() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    // The step prints "two" only once the test has seen "one", so how busy
    // the machine is cannot decide whether the two lines arrive apart.
    let gate = tmp.path().join("gate");
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool say stdout one && while [ ! -e '{}' ]; do sleep 1; done && toytool say stdout two && toytool repeat in/words.txt 1 {{outputs.out}}",
            gate.display()
        )),
    );
    let run = tokio::spawn({
        let (engine, lockfile) = (engine.clone(), lockfile.clone());
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    // A second handle on the same database, as another terminal would open.
    let other = Engine::open(&tmp.path().join("other"), None, &url, executor(), 1)
        .await
        .unwrap();
    let attempt = started(&other, "repeat").await;
    let live = Live::connect(&url).await.unwrap();
    // "one" arrives while the step is still running.
    eventually(Duration::from_secs(30), "the first line", || async {
        live_text(&live, attempt, Stream::Stdout).await == "one\n"
    })
    .await;
    assert!(!run.is_finished(), "the step was still running");
    std::fs::write(&gate, "").unwrap();
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
}

/// The run's `AttemptLogged` entry for `step`.
fn logged<'a>(events: &'a [Event], step: &str) -> Option<&'a Event> {
    events
        .iter()
        .find(|e| matches!(e, Event::AttemptLogged { step: s, .. } if s.as_str() == step))
}

/// The database goes away just as output is sent to it.
#[tokio::test]
async fn output_that_could_not_be_sent_is_sent_again() {
    let relay = testkit::outage::Relay::new(&testkit::fresh_db());
    let tmp = tempfile::tempdir().unwrap();
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool say stderr before && toytool use --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let engine = engine_at(&tmp.path().join("store"), relay.url()).await;
    relay.cut_before("elrio_log_pieces (");
    let run = tokio::spawn({
        let engine = engine.clone();
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    let attempt = started(&engine, "repeat").await;
    eventually(Duration::from_secs(20), "the output", || async {
        live_text(engine.live(), attempt, Stream::Stderr).await == "before\n"
    })
    .await;
    assert!(relay.has_cut());
    gate.open();
    run.await.unwrap().unwrap();
}

async fn events_of(engine: &Engine, r: &RunReport) -> Vec<Event> {
    engine
        .log()
        .run_events(r.run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect()
}

#[tokio::test]
async fn a_log_over_the_limit_keeps_its_start_and_its_end() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let total: u64 = 100 << 20;
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool spew stderr {total} && toytool use --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let run = tokio::spawn({
        let (engine, lockfile) = (engine.clone(), lockfile.clone());
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    let attempt = started(&engine, "repeat").await;
    let live = Live::connect(&url).await.unwrap();

    // While it runs, the database holds the head and a bounded window of
    // the newest output, never the whole 100 MiB.
    eventually(
        Duration::from_secs(120),
        "the end of the output",
        || async {
            let pieces = live.pieces_since(attempt, 0).await.unwrap();
            pieces
                .iter()
                .any(|p| p.offset + p.bytes.len() as u64 == total)
        },
    )
    .await;
    let pieces = live.pieces_since(attempt, 0).await.unwrap();
    let held: u64 = pieces.iter().map(|p| p.bytes.len() as u64).sum();
    assert!(
        held <= engine::live::LOG_LIMIT + engine::live::PIECE_MAX,
        "the database holds {held} bytes"
    );
    assert!(
        pieces
            .iter()
            .any(|p| p.offset == 0 && p.bytes.starts_with(b"first\n"))
    );
    assert!(!run.is_finished(), "the step was still running");
    gate.open();

    // Once saved: the first and last lines, about 64 MiB, and a line saying
    // how much was left out.
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let events = events_of(&engine, &r).await;
    let Some(Event::AttemptLogged {
        stderr: Some(saved),
        ..
    }) = logged(&events, "repeat")
    else {
        panic!("no saved error log: {events:#?}")
    };
    assert_eq!(saved.left_out_bytes, total - engine::live::LOG_LIMIT);
    let text = engine::live::read_saved(engine.logs(), saved)
        .await
        .unwrap();
    assert!(text.starts_with(b"first\n"));
    assert!(text.ends_with(b"last\n"));
    let marker = b"[elrio: 36.0 MiB left out]\n";
    assert!(
        text.windows(marker.len()).any(|w| w == marker),
        "the marker says how much was left out"
    );
    // The head ends mid-line here, so the marker starts on a line of its own.
    let joined = engine::live::LOG_LIMIT + marker.len() as u64;
    assert!(
        text.len() as u64 == joined || text.len() as u64 == joined + 1,
        "{} bytes",
        text.len()
    );
    assert_eq!(saved.bytes, text.len() as u64);
}

/// Runs `spec` to the end on a fresh engine; returns it, the report and the
/// run's events.
async fn run_once(spec: &Value) -> (tempfile::TempDir, String, Engine, RunReport, Vec<Event>) {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let lockfile = lock(tmp.path(), spec);
    let r = engine
        .run(&lockfile, CancellationToken::new())
        .await
        .unwrap();
    let events = events_of(&engine, &r).await;
    (tmp, url, engine, r, events)
}

fn saved_stream(events: &[Event], step: &str, stream: Stream) -> core_types::logs::SavedLog {
    let Some(Event::AttemptLogged { stdout, stderr, .. }) = logged(events, step) else {
        panic!("no saved logs for {step}: {events:#?}")
    };
    match stream {
        Stream::Stdout => stdout.clone(),
        Stream::Stderr => stderr.clone(),
    }
    .unwrap_or_else(|| panic!("no saved {stream} for {step}"))
}

#[tokio::test]
async fn a_successful_steps_log_is_kept() {
    let (_tmp, _url, engine, r, events) = run_once(&spec_with_repeat(
        "toytool say stderr 'warning: only 12% of reads mapped' && toytool repeat in/words.txt 1 {outputs.out}",
    ))
    .await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    let text = engine::live::read_saved(engine.logs(), &saved)
        .await
        .unwrap();
    assert_eq!(text, b"warning: only 12% of reads mapped\n");
    let Some(Event::AttemptLogged {
        complete, stdout, ..
    }) = logged(&events, "repeat")
    else {
        unreachable!()
    };
    assert!(complete);
    assert!(stdout.is_none(), "a stream that wrote nothing gets no file");
}

#[tokio::test]
async fn a_failed_steps_full_log_is_kept() {
    let (_tmp, _url, engine, r, events) = run_once(&spec_with_repeat(
        "toytool spew stderr 102400 && toytool fail 3",
    ))
    .await;
    assert_eq!(r.status, RunStatus::Failed, "{r:#?}");
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    let text = engine::live::read_saved(engine.logs(), &saved)
        .await
        .unwrap();
    assert_eq!(text.len(), 102_400, "all of it, not only the last lines");
    assert!(text.starts_with(b"first\n") && text.ends_with(b"last\n"));
    // The logs come before the failure, with the usage between.
    let at = events
        .iter()
        .position(|e| matches!(e, Event::AttemptLogged { .. }))
        .unwrap();
    assert!(matches!(events[at + 1], Event::AttemptMeasured { .. }));
    assert!(matches!(events[at + 2], Event::TaskFailed { .. }));
}

#[tokio::test]
async fn a_cancelled_steps_log_is_kept() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    // Held until it is cancelled: the gate is never opened.
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool say stderr started && toytool use --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let cancel = CancellationToken::new();
    let run_id = core_types::ids::RunId::new();
    let start = engine::run::Start {
        run_id: Some(run_id),
        ..Default::default()
    };
    // Cancelled once the step has written its first line, however long a
    // busy machine takes to get there.
    let trigger = async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "the step never wrote its line");
            let attempt = engine
                .log()
                .run_events(run_id)
                .await
                .unwrap()
                .into_iter()
                .find_map(|e| match e.event {
                    Event::TaskStarted { step, attempt, .. } if step.as_str() == "repeat" => {
                        Some(attempt)
                    }
                    _ => None,
                });
            if let Some(attempt) = attempt
                && engine
                    .live()
                    .text_of(attempt)
                    .await
                    .unwrap()
                    .contains("started")
            {
                cancel.cancel();
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (r, ()) = tokio::join!(
        engine.run_started(&lockfile, None, cancel.clone(), start),
        trigger
    );
    let r = r.unwrap();
    assert_eq!(r.status, RunStatus::Cancelled, "{r:#?}");
    let events = events_of(&engine, &r).await;
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    let text = engine::live::read_saved(engine.logs(), &saved)
        .await
        .unwrap();
    assert_eq!(text, b"started\n");
}

#[tokio::test]
async fn a_cache_hit_keeps_no_log() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat("toytool say stderr hi && toytool repeat in/words.txt 1 {outputs.out}"),
    );
    let first = engine
        .run(&lockfile, CancellationToken::new())
        .await
        .unwrap();
    assert!(logged(&events_of(&engine, &first).await, "repeat").is_some());
    // Reused from the first run: nothing runs, so there is no log.
    let second = engine
        .run_reusing(
            &lockfile,
            Some(testkit::reuse_from(first.run_id)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(second.executed().is_empty());
    let events = events_of(&engine, &second).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::TaskReused { from_run, .. } if *from_run == first.run_id))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::AttemptLogged { .. })),
        "{events:#?}"
    );
}

#[tokio::test]
async fn a_log_under_the_limit_is_kept_whole() {
    let size: u64 = 10 << 20;
    let (_tmp, _url, engine, r, events) = run_once(&spec_with_repeat(&format!(
        "toytool spew stderr {size} && toytool repeat in/words.txt 1 {{outputs.out}}"
    )))
    .await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    assert_eq!((saved.bytes, saved.left_out_bytes), (size, 0));
    assert!(saved.stored_bytes < size / 10, "{saved:?}");
    let text = engine::live::read_saved(engine.logs(), &saved)
        .await
        .unwrap();
    let expected = std::process::Command::new(testkit::toytool())
        .args(["spew", "stderr", &size.to_string()])
        .output()
        .unwrap()
        .stderr;
    assert!(text == expected, "exactly what the step wrote");
}

#[tokio::test]
async fn a_saved_log_is_filed_by_run_step_and_attempt() {
    let (tmp, _url, _engine, r, events) = run_once(&spec_with_repeat(
        "toytool say stderr hi && toytool repeat in/words.txt 1 {outputs.out}",
    ))
    .await;
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    let Some(Event::AttemptLogged { attempt, .. }) = logged(&events, "repeat") else {
        unreachable!()
    };
    assert_eq!(
        saved.key,
        format!("logs/{}/repeat/{attempt}/stderr.log.gz", r.run_id)
    );
    assert!(tmp.path().join("store").join(&saved.key).is_file());
}

#[tokio::test]
async fn a_saved_log_can_be_read_with_standard_gzip_tools() {
    let (tmp, _url, _engine, _r, events) = run_once(&spec_with_repeat(
        "toytool say stdout 'hello' 'world' && toytool repeat in/words.txt 1 {outputs.out}",
    ))
    .await;
    let saved = saved_stream(&events, "repeat", Stream::Stdout);
    // The system's gzip, not the library that wrote the file.
    let out = std::process::Command::new("gzip")
        .arg("-dc")
        .arg(tmp.path().join("store").join(&saved.key))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"hello\nworld\n");
}

#[tokio::test]
async fn every_reading_of_an_attempt_is_kept() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool use --scratch-mb 2 --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    let run = tokio::spawn({
        let (engine, lockfile) = (engine.clone(), lockfile.clone());
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    // The step holds until its readings cover at least 2 s, however few a
    // busy machine takes.
    let attempt = started(&engine, "repeat").await;
    let live = Live::connect(&url).await.unwrap();
    eventually(Duration::from_secs(60), "2 s of readings", || async {
        let readings = live.readings_since(attempt, 0).await.unwrap();
        readings.len() >= 3
            && readings.last().unwrap().reading.elapsed_ms - readings[0].reading.elapsed_ms >= 2000
    })
    .await;
    gate.open();
    let r = run.await.unwrap().unwrap();
    let events = events_of(&engine, &r).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let Some(Event::AttemptLogged {
        readings: Some(saved),
        ..
    }) = logged(&events, "repeat")
    else {
        panic!("no saved readings: {events:#?}")
    };
    let bytes = engine::live::read_saved(engine.logs(), saved)
        .await
        .unwrap();
    let readings = engine::live::parse_readings(&bytes);
    // Readings through the time it ran. A busy machine takes fewer than one
    // every 100 ms, so this counts the span they cover, not how many.
    assert!(readings.len() >= 3, "{} readings", readings.len());
    let span = readings.last().unwrap().reading.elapsed_ms - readings[0].reading.elapsed_ms;
    assert!(span >= 2000, "the readings cover {span} ms");
    assert!(
        readings.windows(2).all(|w| w[0].ts_ms <= w[1].ts_ms
            && w[0].reading.elapsed_ms <= w[1].reading.elapsed_ms),
        "in the order they were taken"
    );
    // The last one is the attempt's final reading, which its usage records.
    let Some(Event::AttemptMeasured { usage, .. }) = events
        .iter()
        .find(|e| matches!(e, Event::AttemptMeasured { step, .. } if step.as_str() == "repeat"))
    else {
        unreachable!()
    };
    assert_eq!(readings.last().unwrap().reading.elapsed_ms, usage.wall_ms);
}

#[tokio::test]
async fn removing_working_rows_keeps_the_saved_log() {
    let (_tmp, url, engine, _r, events) = run_once(&spec_with_repeat(
        "toytool say stderr kept && toytool repeat in/words.txt 1 {outputs.out}",
    ))
    .await;
    let Some(Event::AttemptLogged { attempt, .. }) = logged(&events, "repeat") else {
        panic!("{events:#?}")
    };
    let live = Live::connect(&url).await.unwrap();
    assert!(!live.has_rows(*attempt).await.unwrap(), "rows are removed");
    let saved = saved_stream(&events, "repeat", Stream::Stderr);
    let text = engine::live::read_saved(engine.logs(), &saved)
        .await
        .unwrap();
    assert_eq!(text, b"kept\n");
}

#[tokio::test]
async fn log_entries_appear_in_the_historys_json() {
    let (_tmp, _url, _engine, _r, events) = run_once(&spec_with_repeat(
        "toytool say stderr hi && toytool repeat in/words.txt 1 {outputs.out}",
    ))
    .await;
    let entries: Vec<Value> = events
        .iter()
        .filter(|e| matches!(e, Event::AttemptLogged { .. }))
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
    assert_eq!(entries.len(), 3, "one per attempt that ran");
    let repeat = entries.iter().find(|e| e["step"] == "repeat").unwrap();
    assert_eq!(repeat["type"], "attempt_logged");
    let stderr = &repeat["stderr"];
    assert!(stderr["key"].as_str().unwrap().ends_with("/stderr.log.gz"));
    assert_eq!(stderr["digest"].as_str().unwrap().len(), 64);
    assert_eq!(stderr["bytes"], 3);
    assert!(stderr["stored_bytes"].is_u64());
    assert_eq!(stderr["left_out_bytes"], 0);
    assert_eq!(repeat["complete"], true);
}

#[tokio::test]
async fn logs_never_change_a_steps_identity_or_its_cache_hit() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(
            "toytool say --stamp stderr now && toytool repeat in/words.txt 1 {outputs.out}",
        ),
    );
    let first = engine
        .run(&lockfile, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(first.executed().len(), 3);
    assert!(logged(&events_of(&engine, &first).await, "repeat").is_some());
    let second = engine
        .run_reusing(
            &lockfile,
            Some(testkit::reuse_from(first.run_id)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(second.executed().is_empty(), "every step is reused");
    assert_eq!(first.plan_hash, second.plan_hash);
    for (name, step) in &first.steps {
        assert_eq!(step.task_hash, second.steps[name].task_hash, "{name}");
    }
}

#[tokio::test]
async fn rows_left_behind_by_a_crash_are_saved_and_removed() {
    let url = testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine_at(&tmp.path().join("store"), &url).await;
    // Held until the end of the test, so it is still running at the crash.
    let gate = testkit::Gate::new(tmp.path());
    let lockfile = lock(
        tmp.path(),
        &spec_with_repeat(&format!(
            "toytool say stderr 'before the crash' && toytool use --hold-until '{}' {{outputs.out}}",
            gate.path()
        )),
    );
    // The orchestrator "crashes" mid-step: its run is dropped, so nothing
    // records the attempt's logs.
    let run = tokio::spawn({
        let (engine, lockfile) = (engine.clone(), lockfile.clone());
        async move { engine.run(&lockfile, CancellationToken::new()).await }
    });
    let attempt = started(&engine, "repeat").await;
    let live = Live::connect(&url).await.unwrap();
    eventually(Duration::from_secs(30), "the line", || async {
        live_text(&live, attempt, Stream::Stderr).await == "before the crash\n"
    })
    .await;
    run.abort();
    let _ = run.await;
    let run_id = engine.log().latest_run().await.unwrap().unwrap();

    // While the run still looks alive, its rows are left alone.
    assert_eq!(engine.sweep_leftover_logs().await.unwrap(), 0);
    assert!(live.has_rows(attempt).await.unwrap());

    // Once it is recorded as lost, the clean-up saves what reached the database.
    let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    testkit::long_running_pg();
    db.execute(
        "UPDATE elrio_runs SET last_seen = now() - interval '10 minutes' WHERE run_id = $1",
        &[&run_id.to_string()],
    )
    .await
    .unwrap();
    assert_eq!(engine.record_lost_runs().await.unwrap(), 1);
    assert_eq!(engine.sweep_leftover_logs().await.unwrap(), 1);
    assert!(!live.has_rows(attempt).await.unwrap(), "rows are removed");
    let events: Vec<Event> = engine
        .log()
        .run_events(run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let Some(Event::AttemptLogged {
        stderr: Some(saved),
        complete,
        attempt: a,
        ..
    }) = logged(&events, "repeat")
    else {
        panic!("no saved logs: {events:#?}")
    };
    assert_eq!(*a, attempt);
    assert!(!complete);
    let text = engine::live::read_saved(engine.logs(), saved)
        .await
        .unwrap();
    assert_eq!(text, b"before the crash\n");

    // A second clean-up of the same attempt keeps the first saved file.
    db.execute(
        "INSERT INTO elrio_log_pieces (attempt, run_id, stream, seq, offset_bytes, ts_ms, bytes)
         VALUES ($1, $2, 'stderr', 999, 0, 0, 'different')",
        &[&attempt.to_string(), &run_id.to_string()],
    )
    .await
    .unwrap();
    assert_eq!(engine.sweep_leftover_logs().await.unwrap(), 0);
    assert!(!live.has_rows(attempt).await.unwrap());
    let again = engine::live::read_saved(engine.logs(), saved)
        .await
        .unwrap();
    assert_eq!(again, b"before the crash\n");
    let logged_entries = engine
        .log()
        .run_events(run_id)
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e.event, Event::AttemptLogged { .. }))
        .count();
    assert_eq!(logged_entries, 1, "recorded once");
    // Lets the step end, should the crash have left it running.
    gate.open();
}
