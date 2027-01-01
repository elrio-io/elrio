//! `elrio logs` and `elrio watch`, driven through the binary
//! (ARCHITECTURE.md §14.3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        for f in ["spec.json", "data/words.txt"] {
            std::fs::copy(fixture.join(f), dir.path().join(f)).unwrap();
        }
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.elrio(&["pipelines", "new", "toy"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        sb
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// The toy pipeline with `repeat` running `script`, which must write
    /// `{outputs.out}`.
    fn set_repeat(&self, script: &str) {
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(self.path("spec.json")).unwrap()).unwrap();
        spec["steps"]["repeat"]["command"] = json!({ "script": script });
        spec["steps"]["repeat"]["params"] = json!({});
        std::fs::write(
            self.path("spec.json"),
            serde_json::to_vec_pretty(&spec).unwrap(),
        )
        .unwrap();
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.path("store").to_str().unwrap(),
            "--db",
            &self.db,
        ]);
        c.args(args).current_dir(self.dir.path()).env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn run(&self) -> Output {
        let out = self.elrio(&["run", "spec.json"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        out
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.cmd(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Starts `elrio run` and waits until its run is in the history.
    fn spawn_run(&self) -> Child {
        let child = self
            .cmd(&["run", "spec.json"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.elrio(&["status"]).status.success() {
            assert!(Instant::now() < deadline, "the run never started");
            std::thread::sleep(Duration::from_millis(50));
        }
        child
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Each line of `child`'s stdout with when it arrived, until it exits.
fn timed_lines(child: &mut Child) -> mpsc::Receiver<(Instant, String)> {
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if tx.send((Instant::now(), line)).is_err() {
                return;
            }
        }
    });
    rx
}

/// Lines from `rx` until one satisfies `want`, which it returns, failing
/// after `limit`. `seen` collects every line taken.
fn wait_for_line(
    rx: &mpsc::Receiver<(Instant, String)>,
    seen: &mut Vec<String>,
    limit: Duration,
    want: impl Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = match rx.recv_timeout(left) {
            Ok((_, line)) => line,
            Err(e) => panic!("no such line ({e}) in {seen:#?}"),
        };
        seen.push(line.clone());
        if want(&line) {
            return line;
        }
    }
}

/// Every line left in `rx` once the program that wrote them has exited. It
/// waits for the thread that reads them, which can be behind on a busy machine.
fn rest_of(rx: &mpsc::Receiver<(Instant, String)>) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut rest = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((_, line)) => rest.push(line),
            Err(mpsc::RecvTimeoutError::Disconnected) => return rest,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the output never ended: {rest:#?}"),
        }
    }
}

fn wait_with_timeout(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const HELLO_AND_WARN: &str = "toytool say stdout hello && toytool say stderr warn && toytool repeat in/words.txt 1 {outputs.out}";

#[test]
fn logs_prints_a_finished_steps_log() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let out = sb.elrio(&["logs", "repeat"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "hello\nwarn\n");
}

#[test]
fn logs_prints_one_stream_when_asked() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let out = sb.elrio(&["logs", "repeat", "--stderr"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "warn\n");
    let out = sb.elrio(&["logs", "repeat", "--stdout"]);
    assert_eq!(text(&out.stdout), "hello\n");
}

#[test]
fn logs_for_a_step_that_never_ran() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let first = String::from_utf8(sb.elrio(&["runs", "--json"]).stdout).unwrap();
    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    let first = first[0]["run_id"].as_str().unwrap().to_owned();
    // Every step is reused from the first run.
    let out = sb.elrio(&["run", "spec.json", "--reuse-from", &first]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = sb.elrio(&["logs", "repeat"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains(&format!(
            "reused from run {first}, so its log is in that run"
        )),
        "{}",
        text(&out.stderr)
    );
    // The run that ran it has its log.
    let out = sb.elrio(&["logs", "repeat", "--run", &first]);
    assert_eq!(text(&out.stdout), "hello\nwarn\n");
    // The run that ran it still has its log.
    let out = sb.elrio(&["logs", "nosuchstep"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn following_a_steps_log_shows_output_while_the_step_runs() {
    let sb = Sandbox::new();
    // The step prints its first line, then waits until the follower has
    // shown it, so a busy machine starting the run and the follower slowly
    // still sees the first line while the step runs.
    let gate = testkit::Gate::new(sb.dir.path());
    sb.set_repeat(&format!(
        "toytool say stderr first && toytool use --hold-until {} {{outputs.out}} && \
         toytool say stderr second && toytool repeat in/words.txt 1 {{outputs.out}}",
        gate.path()
    ));
    let mut run = sb.spawn_run();
    let mut follow = sb.spawn(&["logs", "repeat", "--follow"]);
    let lines = timed_lines(&mut follow);
    let mut seen = Vec::new();
    wait_for_line(&lines, &mut seen, Duration::from_secs(60), |l| l == "first");
    assert_eq!(seen, ["first"], "the first line, while the step runs");
    gate.open();
    let status = wait_with_timeout(&mut follow, Duration::from_secs(60));
    assert!(status.success(), "{status:?}");
    seen.extend(rest_of(&lines));
    assert_eq!(seen, ["first", "second"]);
    assert!(run.wait().unwrap().success());
}

#[test]
fn following_a_finished_steps_log_prints_it_and_exits() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let mut follow = sb.spawn(&["logs", "repeat", "--follow", "--stderr"]);
    let status = wait_with_timeout(&mut follow, Duration::from_secs(30));
    assert!(status.success());
    let mut out = String::new();
    std::io::Read::read_to_string(follow.stdout.as_mut().unwrap(), &mut out).unwrap();
    assert_eq!(out, "warn\n");
}

#[test]
fn logs_in_json_name_the_stream() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let out = sb.elrio(&["--json", "logs", "repeat"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let lines: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l["type"] == "output" && l["stream"] == "stdout" && l["text"] == "hello\n"),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l["type"] == "output" && l["stream"] == "stderr" && l["text"] == "warn\n")
    );
    let end = lines.last().unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["complete"], true);
    assert_eq!(end["left_out_bytes"], 0);
}

/// Every saved log file under the sandbox's store.
fn saved_files(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                out.push(path);
            }
        }
    }
    out
}

#[test]
fn a_saved_log_that_does_not_match_its_fingerprint_is_refused() {
    let sb = Sandbox::new();
    sb.set_repeat(HELLO_AND_WARN);
    sb.run();
    let files = saved_files(&sb.path("store").join("logs"), "stderr.log.gz");
    assert_eq!(files.len(), 1, "{files:?}");
    // Replace the saved file by hand with other (valid gzip) text.
    let forged = Command::new("sh")
        .arg("-c")
        .arg("printf 'all fine\\n' | gzip -c")
        .output()
        .unwrap()
        .stdout;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&files[0], std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&files[0], forged).unwrap();
    let out = sb.elrio(&["logs", "repeat", "--stderr"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(!text(&out.stdout).contains("all fine"));
    assert!(
        text(&out.stderr).contains("does not match"),
        "{}",
        text(&out.stderr)
    );
}

/// Sets `repeat`'s resources.
fn set_repeat_resources(sb: &Sandbox, resources: Value) {
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(sb.path("spec.json")).unwrap()).unwrap();
    spec["steps"]["repeat"]["resources"] = resources;
    std::fs::write(
        sb.path("spec.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
}

fn run_id_of(run_output: &Output) -> String {
    let first = text(&run_output.stdout);
    let line = first.lines().next().unwrap().to_owned();
    line.split_whitespace().nth(1).unwrap().to_owned()
}

#[test]
fn watch_and_status_say_that_a_step_waits_for_a_machine() {
    let sb = Sandbox::new();
    let mut run = sb.spawn(&["run", "spec.json", "--workers"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    // No worker is running.
    loop {
        let out = text(&sb.elrio(&["status"]).stdout);
        if out.contains("queued") {
            break;
        }
        assert!(Instant::now() < deadline, "{out}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut watch = sb.spawn(&["watch"]);
    let lines = timed_lines(&mut watch);
    let mut seen = Vec::new();
    wait_for_line(&lines, &mut seen, Duration::from_secs(60), |l| {
        l.contains("repeat") && l.contains("queued")
    });
    for child in [&mut watch, &mut run] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn watch_shows_running_steps_with_their_latest_reading() {
    let sb = Sandbox::new();
    // Readings come every 5 s, so the step holds until watch has shown one.
    let gate = testkit::Gate::new(sb.dir.path());
    sb.set_repeat(&format!(
        "toytool use --scratch-mb 4 --hold-until {} {{outputs.out}}",
        gate.path()
    ));
    set_repeat_resources(&sb, json!({"cpus": 1, "memory_mb": 512}));
    let mut run = sb.spawn_run();
    let mut watch = sb.spawn(&["watch"]);
    let lines = timed_lines(&mut watch);
    let mut seen = Vec::new();
    let live = wait_for_line(&lines, &mut seen, Duration::from_secs(60), |l| {
        l.contains("repeat") && l.contains("running") && l.contains("memory ")
    });
    gate.open();
    let status = wait_with_timeout(&mut watch, Duration::from_secs(60));
    assert!(status.success(), "{status:?}");
    assert!(live.contains("of 512.0 MiB"), "{live}");
    // Process mode's live readings carry disk and time; its CPU and memory
    // come with the final reading (ARCHITECTURE.md §6.4).
    assert!(live.contains("disk 4.0 MiB"), "{live}");
    assert!(run.wait().unwrap().success());
}

#[test]
fn watch_picks_the_latest_run() {
    let sb = Sandbox::new();
    sb.run();
    let second = sb.run();
    let out = sb.elrio(&["watch"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let first_line = text(&out.stdout).lines().next().unwrap().to_owned();
    assert!(
        first_line.starts_with(&format!("run {}", run_id_of(&second))),
        "{first_line}"
    );
}

#[test]
fn watch_ends_when_the_run_ends() {
    let sb = Sandbox::new();
    sb.set_repeat("toytool use --hold-ms 3000 {outputs.out}");
    let mut run = sb.spawn_run();
    let mut watch = sb.spawn(&["watch"]);
    let lines = timed_lines(&mut watch);
    let status = wait_with_timeout(&mut watch, Duration::from_secs(30));
    assert_eq!(status.code(), Some(0));
    assert!(run.wait().unwrap().success());
    let got = rest_of(&lines);
    assert_eq!(
        got.last().map(String::as_str),
        Some("Succeeded"),
        "{got:#?}"
    );
    for step in ["repeat", "transform", "count"] {
        assert!(
            got.iter()
                .any(|l| l.contains(step) && l.contains("committed")),
            "{step} ends committed: {got:#?}"
        );
    }
}

#[test]
fn watch_ends_with_a_failure_code() {
    let sb = Sandbox::new();
    sb.set_repeat("toytool use --hold-ms 2000 {outputs.out} && toytool fail 3");
    let mut run = sb.spawn_run();
    let mut watch = sb.spawn(&["watch"]);
    let status = wait_with_timeout(&mut watch, Duration::from_secs(30));
    assert_eq!(status.code(), Some(1));
    assert_eq!(run.wait().unwrap().code(), Some(1));
    // Watching it afterwards ends at once, with the same code.
    let out = sb.elrio(&["watch"]);
    assert_eq!(out.status.code(), Some(1));
}

fn json_lines(out: &[u8]) -> Vec<Value> {
    text(out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

#[test]
fn watch_in_json_replays_the_whole_run_for_a_late_watcher() {
    let sb = Sandbox::new();
    sb.set_repeat("toytool use --scratch-mb 2 --hold-ms 6000 {outputs.out}");
    sb.run();
    let out = sb.elrio(&["--json", "watch"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let lines = json_lines(&out.stdout);
    let events: Vec<&Value> = lines.iter().filter(|l| l["type"] == "event").collect();
    assert_eq!(events[0]["event"]["type"], "run_started");
    assert!(
        events
            .windows(2)
            .all(|w| w[0]["seq"].as_i64() < w[1]["seq"].as_i64()),
        "every event, in order"
    );
    let readings: Vec<&Value> = lines
        .iter()
        .filter(|l| l["type"] == "reading" && l["step"] == "repeat")
        .collect();
    // One at 5 s and the final one, from the saved readings.
    assert!(readings.len() >= 2, "{lines:#?}");
    assert!(readings.iter().all(|r| r["reading"]["elapsed_ms"].is_u64()));
    assert!(
        lines
            .windows(2)
            .all(|w| w[0]["ts_ms"].as_i64() <= w[1]["ts_ms"].as_i64()),
        "lines are in time order"
    );
    let last = lines.last().unwrap();
    assert_eq!(last["event"]["type"], "run_finished", "{last}");
}

#[test]
fn watch_in_json_continues_live() {
    let sb = Sandbox::new();
    let gate = testkit::Gate::new(sb.dir.path());
    sb.set_repeat(&format!(
        "toytool use --scratch-mb 2 --hold-until {} {{outputs.out}}",
        gate.path()
    ));
    let mut run = sb.spawn_run();
    // Start once the step has taken a reading, however long that takes.
    let latest = || -> Option<i64> {
        testkit::sql(&sb.db, "SELECT max(seq) FROM elrio_readings")
            .first()
            .and_then(|s| s.parse().ok())
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while latest().is_none() {
        assert!(Instant::now() < deadline, "the step never took a reading");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut watch = sb.spawn(&["--json", "watch"]);
    let lines = timed_lines(&mut watch);
    let reading_seq = |l: &str| -> Option<i64> {
        let v: Value = serde_json::from_str(l).unwrap();
        (v["type"] == "reading" && v["step"] == "repeat").then(|| v["seq"].as_i64().unwrap())
    };
    let mut seen = Vec::new();
    let earlier = wait_for_line(&lines, &mut seen, Duration::from_secs(60), |l| {
        reading_seq(l).is_some()
    });
    // Watch has read what was there; any reading after these is new, and
    // the step holds until watch shows one.
    let shown = latest().unwrap();
    assert!(
        reading_seq(&earlier).unwrap() <= shown,
        "an earlier reading comes at once"
    );
    wait_for_line(&lines, &mut seen, Duration::from_secs(60), |l| {
        reading_seq(l).is_some_and(|seq| seq > shown)
    });
    gate.open();
    let status = wait_with_timeout(&mut watch, Duration::from_secs(60));
    assert!(status.success(), "{status:?}");
    assert!(run.wait().unwrap().success());
    seen.extend(rest_of(&lines));
    let seqs: Vec<i64> = seen.iter().filter_map(|l| reading_seq(l)).collect();
    let unique: BTreeSet<i64> = seqs.iter().copied().collect();
    assert_eq!(seqs.len(), unique.len(), "no reading twice: {seqs:?}");
    let last: Value = serde_json::from_str(seen.last().unwrap()).unwrap();
    assert_eq!(last["event"]["type"], "run_finished");
}

#[test]
fn status_and_watch_show_why_a_run_failed() {
    let sb = Sandbox::new();
    // The input changes between planning and running.
    let out = sb.elrio(&["plan", "spec.json", "--out", "lock.json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    std::fs::write(sb.path("data/words.txt"), "tampered\n").unwrap();
    let out = sb.elrio(&["run", "--lockfile", "lock.json"]);
    assert!(!out.status.success());

    let status = sb.elrio(&["status"]);
    let shown = text(&status.stdout);
    assert!(shown.contains("Failed"), "{shown}");
    assert!(
        shown.contains("could not copy input words: it changed since the plan was made"),
        "{shown}"
    );
    let watch = sb.elrio(&["watch"]);
    assert_eq!(watch.status.code(), Some(1));
    let shown = text(&watch.stdout);
    assert!(
        shown.contains("could not copy input words: it changed since the plan was made"),
        "{shown}"
    );
}

#[test]
fn status_gives_each_failed_steps_reason() {
    let sb = Sandbox::new();
    sb.set_repeat("exit 3");
    let out = sb.elrio(&["run", "spec.json"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));

    let status = sb.elrio(&["status"]);
    assert!(status.status.success(), "{}", text(&status.stderr));
    let shown = text(&status.stdout);
    assert!(
        shown.contains("repeat               failed: exited with code 3"),
        "{shown}"
    );

    let json: Value = serde_json::from_slice(&sb.elrio(&["--json", "status"]).stdout).unwrap();
    assert_eq!(
        json["failures"],
        json!({ "repeat": { "type": "exited", "code": 3 } })
    );
}

#[tokio::test]
async fn status_says_how_much_of_the_inputs_was_new_to_the_store() {
    use core_types::event::Event;
    let sb = Sandbox::new();
    // Two inputs, each with its own copy: one already in the store, and one
    // brought in by this run.
    let log = engine::eventlog::EventLog::connect(&sb.db).await.unwrap();
    let run = core_types::ids::RunId::new();
    log.append(
        run,
        Event::RunStarted {
            plan_hash: core_types::Digest::of_blob(b"plan"),
            engine_version: "test".into(),
            executor: "process".into(),
            bindings: [("genome", "s3://data/g.fa"), ("reads", "s3://data/r.fq")]
                .into_iter()
                .map(|(k, v)| (k.parse().unwrap(), v.to_owned()))
                .collect(),
            reuse: None,
            pipeline: None,
            samplesheets: Default::default(),
            started_by: None,
            approved_by: None,
            pipeline_version: None,
            results: Default::default(),
            settings: Default::default(),
            left_out: Default::default(),
        },
    )
    .await
    .unwrap();
    for (source, size, fetched) in [
        ("genome", 3_000_000_000, false),
        ("reads", 2_000_000_000, true),
    ] {
        log.append(
            run,
            Event::SourceMirrored {
                source: source.parse().unwrap(),
                digest: core_types::Digest::of_blob(source.as_bytes()),
                size,
                fetched,
                copied: true,
            },
        )
        .await
        .unwrap();
    }
    let out = sb.elrio(&["status", "--run", &run.to_string()]);
    let got = text(&out.stdout);
    assert!(
        got.contains("sources: 2/2 mirrored, 5.0 GB (2.0 GB new to the store this run)"),
        "{got}"
    );
}

#[tokio::test]
async fn watch_shows_input_copying_and_retries() {
    use core_types::event::{Event, RunStatus, SourceFailure};
    let sb = Sandbox::new();
    // A run's history as an orchestrator writes it: one of two inputs
    // copied, the other being retried.
    let log = engine::eventlog::EventLog::connect(&sb.db).await.unwrap();
    let run = core_types::ids::RunId::new();
    log.append(
        run,
        Event::RunStarted {
            plan_hash: core_types::Digest::of_blob(b"plan"),
            engine_version: "test".into(),
            executor: "process".into(),
            bindings: [("genome", "g.fa"), ("reads", "s3://data/r.fq")]
                .into_iter()
                .map(|(k, v)| (k.parse().unwrap(), v.to_owned()))
                .collect(),
            reuse: None,
            pipeline: None,
            samplesheets: Default::default(),
            started_by: None,
            approved_by: None,
            pipeline_version: None,
            results: Default::default(),
            settings: Default::default(),
            left_out: Default::default(),
        },
    )
    .await
    .unwrap();
    log.run_alive(run, "orch").await.unwrap();
    log.append(
        run,
        Event::SourceMirrored {
            source: "genome".parse().unwrap(),
            digest: core_types::Digest::of_blob(b"g"),
            size: 3 << 30,
            fetched: true,
            copied: true,
        },
    )
    .await
    .unwrap();
    log.append(
        run,
        Event::SourceRetried {
            source: "reads".parse().unwrap(),
            attempt: 1,
            cause: SourceFailure::Network {
                message: "request or response body error: connection reset".into(),
            },
            retry_in_ms: 30_000,
        },
    )
    .await
    .unwrap();
    let mut watch = sb.spawn(&["watch", &run.to_string()]);
    let lines = timed_lines(&mut watch);
    // The run finishes once watch has shown the retry, not after a fixed
    // wait that a busy machine could outlast.
    let mut got = Vec::new();
    wait_for_line(&lines, &mut got, Duration::from_secs(30), |l| {
        l.contains("next try in 30s")
    });
    log.append(
        run,
        Event::RunFinished {
            status: RunStatus::Succeeded,
            reason: None,
        },
    )
    .await
    .unwrap();
    let status = wait_with_timeout(&mut watch, Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    got.extend(rest_of(&lines));
    let all = got.join("\n");
    assert!(all.contains("inputs: 1 of 2 copied, 3.0 GiB"), "{all}");
    assert!(
        all.contains("retrying input reads: try 1 failed: the download broke"),
        "{all}"
    );
    assert!(all.contains("next try in 30s"), "{all}");
}

#[test]
fn watch_shows_a_finished_steps_peak_memory() {
    let sb = Sandbox::new();
    sb.run();
    let out = sb.elrio(&["watch"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    for step in ["repeat", "transform", "count"] {
        let line = shown
            .lines()
            .find(|l| l.trim_start().starts_with(step))
            .unwrap_or_else(|| panic!("no line for {step}: {shown}"));
        assert!(line.contains("peak memory"), "{line}");
    }
}
