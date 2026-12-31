//! Phase 1 acceptance criteria, driven through the `elrio` binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use core_types::event::Event;
use serde_json::{Value, json};

struct Sandbox {
    dir: tempfile::TempDir,
    /// Its own database schema (event log).
    db: String,
    /// With `ELRIO_TEST_S3`, every sandbox uses a fresh S3 prefix for blobs,
    /// so the whole suite runs against S3.
    cas: Option<String>,
}

fn test_cas() -> Option<String> {
    std::env::var_os("ELRIO_TEST_S3")?;
    let base = std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
    Some(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        ulid::Ulid::generate()
    ))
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
            cas: test_cas(),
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

    fn spec(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.path("spec.json")).unwrap()).unwrap()
    }

    fn set_spec(&self, spec: &Value) {
        std::fs::write(
            self.path("spec.json"),
            serde_json::to_vec_pretty(spec).unwrap(),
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
        if let Some(cas) = &self.cas {
            c.args(["--cas", cas]);
        }
        c.args(args).current_dir(self.dir.path()).env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn run_json(&self) -> Value {
        self.run_json_with(&[])
    }

    /// Runs the spec with extra `elrio run` options, such as `--resume`.
    fn run_json_with(&self, extra: &[&str]) -> Value {
        let mut args = vec!["run", "spec.json", "--json"];
        args.extend_from_slice(extra);
        let out = self.elrio(&args);
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn spawn_run(&self) -> Child {
        self.cmd(&["run", "spec.json", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn blob(&self, digest: &Value) -> String {
        let out = self.elrio(&["cat", digest.as_str().unwrap()]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// Number of results committed, in every run: `OutputsCommitted` events,
    /// which are the commit point (ARCHITECTURE.md §16.2).
    async fn committed(&self) -> usize {
        self.events()
            .await
            .iter()
            .filter(|e| matches!(e, Event::OutputsCommitted { .. }))
            .count()
    }

    async fn events(&self) -> Vec<Event> {
        let log = engine::eventlog::EventLog::connect(&self.db).await.unwrap();
        log.all_events()
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect()
    }

    /// Makes `transform` write half its output and then wait for the
    /// returned gate, so a test can kill it mid-task however slow the
    /// machine is. Opening the gate lets later attempts run straight through.
    fn hold_transform(&self) -> testkit::Gate {
        let gate = testkit::Gate::new(self.dir.path());
        let mut spec = self.spec();
        spec["steps"]["transform"]["command"]["argv"] = json!([
            "toytool",
            "case",
            "--hold-until",
            gate.path(),
            "{params.mode}",
            "{inputs.src}",
            "{outputs.out}"
        ]);
        spec["steps"]["transform"]["params"]
            .as_object_mut()
            .unwrap()
            .remove("delay_ms");
        self.set_spec(&spec);
        gate
    }

    /// Waits until some attempt of `step` has written a partial output file.
    fn wait_for_partial_output(&self, file: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let scratch = self.path("store/scratch");
            let found = std::fs::read_dir(&scratch).ok().is_some_and(|rd| {
                rd.flatten().any(|e| {
                    e.path()
                        .join("work/out")
                        .join(file)
                        .metadata()
                        .is_ok_and(|m| m.len() > 0)
                })
            });
            if found {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "task never produced partial output"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// The run that `elrio status` shows: the latest.
fn latest_run(sb: &Sandbox) -> String {
    let status: Value = serde_json::from_slice(&sb.elrio(&["status", "--json"]).stdout).unwrap();
    status["run_id"].as_str().unwrap().to_owned()
}

fn executed(report: &Value) -> Vec<String> {
    report["steps"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, s)| s["executed"] == json!(true))
        .map(|(n, _)| n.clone())
        .collect()
}

fn pkill(pattern: &str) {
    let _ = Command::new("pkill")
        .args(["-KILL", "-f", pattern])
        .status();
}

/// 1. A fresh run succeeds; an immediate rerun runs every step again.
#[test]
fn criterion_1_a_second_run_runs_every_step_again() {
    let sb = Sandbox::new();
    let first = sb.run_json();
    assert_eq!(first["status"], "succeeded");
    assert_eq!(executed(&first), ["count", "repeat", "transform"]);
    assert_eq!(
        sb.blob(&first["steps"]["count"]["outputs"]["out"]),
        "6 9 51\n"
    );

    let second = sb.run_json();
    assert_eq!(second["status"], "succeeded");
    assert_ne!(second["run_id"], first["run_id"]);
    assert_eq!(executed(&second), ["count", "repeat", "transform"]);
    // The same bytes, as the toy tool reproduces.
    assert_eq!(
        second["steps"]["count"]["manifest"],
        first["steps"]["count"]["manifest"]
    );
}

/// 2. Changing one param and reusing from the earlier run reruns only
///    that step and the steps after it.
#[test]
fn criterion_2_reuse_after_a_param_change_reruns_only_that_step_and_what_follows() {
    let sb = Sandbox::new();
    let first = sb.run_json();
    let mut spec = sb.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    sb.set_spec(&spec);

    let r = sb.run_json_with(&["--reuse-from", first["run_id"].as_str().unwrap()]);
    assert_eq!(r["status"], "succeeded");
    assert_eq!(executed(&r), ["count", "transform"]);
    assert_eq!(r["steps"]["repeat"]["state"], "reused");
    assert_eq!(r["steps"]["repeat"]["reused_from"], first["run_id"]);
    assert_eq!(
        sb.blob(&r["steps"]["transform"]["outputs"]["out"]),
        "alpha beta\ngamma\n".repeat(3)
    );
}

/// 3a. Killing the engine mid-task leaves no committed outputs; resuming
///     that run reuses what finished and succeeds.
#[tokio::test]
async fn criterion_3_killing_the_engine_commits_nothing() {
    let sb = Sandbox::new();
    let gate = sb.hold_transform();

    let mut child = sb.spawn_run();
    sb.wait_for_partial_output("transformed.txt");
    child.kill().unwrap(); // SIGKILL: no cleanup code runs.
    child.wait().unwrap();
    pkill(&gate.path()); // the orphaned task process

    assert_eq!(sb.committed().await, 1, "only `repeat` may be committed");
    let events = sb.events().await;
    assert!(
        !events.iter().any(
            |e| matches!(e, Event::OutputsCommitted { step, .. } if step.as_str() != "repeat")
        )
    );
    let status: Value = serde_json::from_slice(&sb.elrio(&["status", "--json"]).stdout).unwrap();
    assert_eq!(status["status"], Value::Null, "run never finished");
    assert_eq!(status["steps"]["transform"], "running");
    assert_eq!(status["sources"]["total"], 1);
    assert_eq!(status["sources"]["mirrored"], 1);
    // Seen moments ago, so it still looks alive...
    assert_eq!(status["liveness"], "running");
    // ...until its liveness record goes stale.
    testkit::long_running_pg();
    let client = engine::db::connect(&sb.db).await.unwrap();
    client
        .execute(
            "UPDATE elrio_runs SET last_seen = now() - interval '5 minutes'",
            &[],
        )
        .await
        .unwrap();
    let status: Value = serde_json::from_slice(&sb.elrio(&["status", "--json"]).stdout).unwrap();
    assert_eq!(status["liveness"], "lost");

    let lost = latest_run(&sb);
    gate.open(); // so the resumed run's `transform` runs straight through
    let r = sb.run_json_with(&["--resume", &lost]);
    assert_eq!(r["status"], "succeeded");
    assert_eq!(executed(&r), ["count", "transform"]);
    assert_eq!(r["steps"]["repeat"]["reused_from"], lost.as_str());
    assert_eq!(sb.blob(&r["steps"]["count"]["outputs"]["out"]), "6 9 51\n");
}

/// 3b. Killing the task process leaves no committed outputs; resuming
///     that run succeeds.
#[tokio::test]
async fn criterion_3_killing_the_task_commits_nothing() {
    let sb = Sandbox::new();
    let gate = sb.hold_transform();

    let child = sb.spawn_run();
    sb.wait_for_partial_output("transformed.txt");
    pkill(&gate.path());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["status"], "failed");
    assert_eq!(r["steps"]["transform"]["state"], "failed");
    assert_eq!(r["steps"]["count"]["state"], "skipped");
    assert_eq!(sb.committed().await, 1);
    assert!(
        sb.events()
            .await
            .iter()
            .any(|e| matches!(e, Event::TaskFailed { step, .. } if step.as_str() == "transform"))
    );

    let failed = latest_run(&sb);
    gate.open();
    let r = sb.run_json_with(&["--resume", &failed]);
    assert_eq!(r["status"], "succeeded");
    assert_eq!(executed(&r), ["count", "transform"]);
}

/// 5. `provenance <hash>` returns the producing task, its inputs and params.
#[test]
fn criterion_5_provenance_from_the_event_log() {
    let sb = Sandbox::new();
    let r = sb.run_json();
    let count_out = r["steps"]["count"]["outputs"]["out"].as_str().unwrap();
    let transform_out = r["steps"]["transform"]["outputs"]["out"].as_str().unwrap();

    let out = sb.elrio(&["provenance", count_out, "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    let producers = p["producers"].as_array().unwrap();
    assert_eq!(producers.len(), 1);
    let prod = &producers[0];
    assert_eq!(prod["step"], "count");
    assert_eq!(prod["as_outputs"], json!(["out"]));
    assert_eq!(prod["task_hash"], r["steps"]["count"]["task_hash"]);
    assert_eq!(prod["run_id"], r["run_id"]);
    assert_eq!(
        prod["inputs"]["src"]["items"][0]["digest"], transform_out,
        "input is transform's output"
    );

    // Params of the upstream producer, and the full chain back to the source.
    let out = sb.elrio(&["provenance", count_out, "--recursive", "--json"]);
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    let transform = &p["producers"][0]["inputs"]["src"]["items"][0]["provenance"]["producers"][0];
    assert_eq!(transform["step"], "transform");
    assert_eq!(transform["params"], json!({"delay_ms": 0, "mode": "upper"}));
    let repeat = &transform["inputs"]["src"]["items"][0]["provenance"]["producers"][0];
    assert_eq!(repeat["step"], "repeat");
    assert_eq!(repeat["params"], json!({"times": 3}));
    let source = &repeat["inputs"]["src"]["items"][0]["provenance"];
    assert_eq!(
        source["producers"],
        json!([]),
        "words.txt is a source input"
    );

    // A second run makes the same bytes, so it is a second producer; a run
    // that reuses them is listed with the run it reused.
    let second = sb.run_json();
    let third = sb.run_json_with(&["--reuse-from", r["run_id"].as_str().unwrap()]);
    let again: Value =
        serde_json::from_slice(&sb.elrio(&["provenance", count_out, "--json"]).stdout).unwrap();
    let producers = again["producers"].as_array().unwrap();
    assert_eq!(producers.len(), 2);
    assert_eq!(producers[0]["run_id"], r["run_id"]);
    assert_eq!(producers[0]["reused_by"], json!([third["run_id"]]));
    assert_eq!(producers[1]["run_id"], second["run_id"]);

    let unknown = sb.elrio(&["provenance", &"0".repeat(64)]);
    assert_eq!(unknown.status.code(), Some(1));
}

/// Every (step, run) pair named anywhere in a recursive trace, in order.
fn traced(p: &Value, out: &mut Vec<(String, String)>) {
    for producer in p["producers"].as_array().unwrap() {
        out.push((
            producer["step"].as_str().unwrap().to_owned(),
            producer["run_id"].as_str().unwrap().to_owned(),
        ));
        for input in producer["inputs"].as_object().unwrap().values() {
            for item in input["items"].as_array().unwrap() {
                if item["provenance"].is_object() {
                    traced(&item["provenance"], out);
                }
            }
        }
    }
}

/// A step whose output is byte-identical to its input, as when RNA-seq's
/// `cat` step joins a sample's only sequencing run, leads back to itself.
#[test]
fn a_step_that_leaves_its_file_unchanged_does_not_loop_the_trace() {
    let sb = Sandbox::new();
    let mut spec = sb.spec();
    let mut again = spec["steps"]["transform"].clone();
    again["inputs"]["src"]["from"] = json!("steps.transform.outputs.out");
    spec["steps"]["again"] = again;
    spec["steps"]["count"]["inputs"]["src"]["from"] = json!("steps.again.outputs.out");
    sb.set_spec(&spec);
    let r = sb.run_json();
    let same = &r["steps"]["again"]["outputs"]["out"];
    assert_eq!(
        same, &r["steps"]["transform"]["outputs"]["out"],
        "the step changed nothing"
    );
    let count_out = r["steps"]["count"]["outputs"]["out"].as_str().unwrap();

    let out = sb.elrio(&["provenance", count_out, "--recursive", "--json"]);
    let p: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut steps = Vec::new();
    traced(&p, &mut steps);
    let mut steps: Vec<&str> = steps.iter().map(|(s, _)| s.as_str()).collect();
    steps.sort_unstable();
    assert_eq!(
        steps,
        ["again", "count", "repeat", "transform"],
        "each step once, back to the source"
    );
    let unchanged = p["producers"][0]["inputs"]["src"]["items"][0]["provenance"]["producers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["step"] == "again")
        .unwrap();
    let item = &unchanged["inputs"]["src"]["items"][0];
    assert_eq!(&item["digest"], same);
    assert_eq!(item["already_shown"], true);
    assert!(item.get("provenance").is_none(), "{item}");

    let out = sb.elrio(&["provenance", count_out, "--recursive"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        text.matches("(already shown above)").count(),
        1,
        "the text says where it stopped:\n{text}"
    );

    // A second run doubles the ways round, which used to double the work at
    // each of 64 levels.
    sb.run_json();
    let out = sb.elrio(&["provenance", count_out, "--recursive", "--json"]);
    let mut steps = Vec::new();
    traced(&serde_json::from_slice(&out.stdout).unwrap(), &mut steps);
    assert_eq!(steps.len(), 8, "four steps in each of two runs: {steps:?}");
}

/// Each run of a pipeline makes the same files again. Following every run's
/// inputs through every other run's steps multiplied the trace at each step.
#[test]
fn a_trace_lists_each_step_of_each_run_once() {
    let sb = Sandbox::new();
    let r = sb.run_json();
    sb.run_json();
    let count_out = r["steps"]["count"]["outputs"]["out"].as_str().unwrap();
    let out = sb.elrio(&["provenance", count_out, "--recursive", "--json"]);
    let mut steps = Vec::new();
    traced(&serde_json::from_slice(&out.stdout).unwrap(), &mut steps);
    assert_eq!(steps.len(), 6, "three steps in each of two runs: {steps:?}");
    steps.sort();
    steps.dedup();
    assert_eq!(steps.len(), 6, "none of them twice: {steps:?}");
}

/// 6. Two runs of the same step at the same time each keep their own result.
#[tokio::test]
async fn criterion_6_runs_at_the_same_time_each_keep_their_own_results() {
    let sb = Sandbox::new();
    let mut spec = sb.spec();
    // Long enough that both runs are running `transform` at once.
    spec["steps"]["transform"]["params"]["delay_ms"] = json!(2000);
    sb.set_spec(&spec);

    let a = sb.spawn_run();
    let b = sb.spawn_run();
    let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
    assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    let (ra, rb): (Value, Value) = (
        serde_json::from_slice(&a.stdout).unwrap(),
        serde_json::from_slice(&b.stdout).unwrap(),
    );
    assert_ne!(ra["run_id"], rb["run_id"], "distinct runs of one plan");
    assert_eq!(ra["plan_hash"], rb["plan_hash"]);
    for r in [&ra, &rb] {
        assert_eq!(executed(r), ["count", "repeat", "transform"]);
    }

    let events = sb.events().await;
    let transform_hash: core_types::Digest = ra["steps"]["transform"]["task_hash"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let count = |f: &dyn Fn(&Event) -> bool| events.iter().filter(|e| f(e)).count();
    assert_eq!(
        count(
            &|e| matches!(e, Event::OutputsCommitted { task_hash, .. } if *task_hash == transform_hash)
        ),
        2,
        "each run commits its own"
    );
    assert_eq!(count(&|e| matches!(e, Event::CommitDeduplicated { .. })), 0);
    assert_eq!(sb.committed().await, 6);
    // Each run's own copy of every result.
    for r in [&ra, &rb] {
        assert_eq!(sb.blob(&r["steps"]["count"]["outputs"]["out"]), "6 9 51\n");
    }
}

#[test]
fn an_input_that_cannot_be_copied_is_named_with_the_steps_it_stopped() {
    let sb = Sandbox::new();
    let mut spec = sb.spec();
    // A step that needs no input beside those that need the words.
    spec["steps"]["alone"] = json!({
        "env": { "process": {} },
        "command": { "script": "toytool say stdout hello > {outputs.out}" },
        "outputs": { "out": { "path": "out.txt" } }
    });
    sb.set_spec(&spec);
    let plan = sb.elrio(&["plan", "spec.json", "--out", "lock.json"]);
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    std::fs::write(sb.path("data/words.txt"), "edited since\n").unwrap();
    let out = sb.elrio(&["run", "lock.json", "--lockfile"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{said}");
    let line = |start: &str| {
        said.lines()
            .find(|l| l.trim_start().starts_with(start))
            .unwrap_or_else(|| panic!("no line about {start}: {said}"))
    };
    assert!(line("alone").contains("committed"), "{said}");
    for stopped in ["count", "repeat", "transform"] {
        assert!(line(stopped).contains("skipped"), "{said}");
    }
    assert!(
        line("could not copy input words:").contains("changed"),
        "{said}"
    );
    // Someone who follows the run reads it there too.
    let watched = sb.elrio(&["watch"]);
    let watched = String::from_utf8_lossy(&watched.stdout);
    assert!(
        watched
            .lines()
            .any(|l| l.starts_with("  could not copy input words:")),
        "{watched}"
    );
}
