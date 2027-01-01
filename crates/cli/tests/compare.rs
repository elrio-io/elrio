//! `elrio compare`, `elrio runs`, and reuse options, driven through the
//! `elrio` binary (ARCHITECTURE.md §16).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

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
        assert!(out.status.success(), "{}", text(&out.stderr));
        sb
    }

    fn spec(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.dir.path().join("spec.json")).unwrap()).unwrap()
    }

    fn set_spec(&self, spec: &Value) {
        std::fs::write(
            self.dir.path().join("spec.json"),
            serde_json::to_vec_pretty(spec).unwrap(),
        )
        .unwrap();
    }

    fn elrio(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args([
                "--store",
                self.dir.path().join("store").to_str().unwrap(),
                "--db",
                &self.db,
            ])
            .args(args)
            .current_dir(self.dir.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .output()
            .unwrap()
    }

    /// Runs the spec, with extra options; returns the run's id.
    fn run(&self, extra: &[&str]) -> String {
        let mut args = vec!["--json", "run", "spec.json"];
        args.extend_from_slice(extra);
        let out = self.elrio(&args);
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        report["run_id"].as_str().unwrap().to_owned()
    }

    /// Runs `spec` as a pipeline folder, of which a run keeps a copy.
    fn run_folder(&self, spec: &Value) -> String {
        self.folder(spec);
        let out = self.elrio(&["--json", "run", "./pipe"]);
        let report: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", text(&out.stderr)));
        report["run_id"].as_str().unwrap().to_owned()
    }

    fn folder(&self, spec: &Value) {
        let dir = self.dir.path().join("pipe");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::copy(
            self.dir.path().join("data/words.txt"),
            dir.join("data/words.txt"),
        )
        .unwrap();
        std::fs::write(dir.join("pipeline.json"), spec.to_string()).unwrap();
    }

    /// Runs `target` and presses Ctrl-C once `repeat`, which must take its
    /// time, has started.
    fn run_cancelled(&self, target: &str) -> String {
        self.run_cancelled_once(target, "repeat", "running")
    }

    /// Runs `target` and presses Ctrl-C once `step` is in `state`.
    fn run_cancelled_once(&self, target: &str, step: &str, state: &str) -> String {
        let before = self.run_count();
        let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--store", self.dir.path().join("store").to_str().unwrap()])
            .args(["--db", &self.db, "--json", "run", target])
            .current_dir(self.dir.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let late = std::time::Instant::now() >= until;
            assert!(!late, "{step} was never {state}");
            let out = self.elrio(&["--json", "status"]);
            let status: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
            if self.run_count() > before && status["steps"][step] == state {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGINT).unwrap();
        child.wait().unwrap();
        let runs: Value = serde_json::from_slice(&self.elrio(&["--json", "runs"]).stdout).unwrap();
        assert_eq!(runs[0]["state"], "cancelled");
        runs[0]["run_id"].as_str().unwrap().to_owned()
    }

    fn compare(&self, a: &str, b: &str) -> (Option<i32>, Value) {
        let out = self.elrio(&["--json", "compare", a, b]);
        let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.code(), json)
    }

    fn run_count(&self) -> usize {
        let out = self.elrio(&["--json", "runs"]);
        serde_json::from_slice::<Value>(&out.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn two_runs_that_reproduce_compare_the_same() {
    let sb = Sandbox::new();
    let (a, b) = (sb.run(&[]), sb.run(&[]));
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(code, Some(0));
    for step in ["repeat", "transform", "count"] {
        assert_eq!(c["steps"][step]["status"], "same", "{step}");
    }
    let out = sb.elrio(&["compare", &a, &b]);
    assert!(
        text(&out.stdout).contains("count                same"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn a_step_in_only_one_run() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["again"] = spec["steps"]["count"].clone();
    spec["steps"]["again"]["outputs"]["out"]["path"] = json!("again.txt");
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["again"]["status"], "only_in_b");
    assert_eq!(code, Some(1), "a step in only one run is a difference");
    let out = sb.elrio(&["compare", &a, &b]);
    assert!(
        text(&out.stdout).contains(&format!("again                only in {b}")),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn compare_changes_nothing() {
    let sb = Sandbox::new();
    let (a, b) = (sb.run(&[]), sb.run(&[]));
    let client_events = |sb: &Sandbox| {
        let out = sb.elrio(&["--json", "status", "--run", &a]);
        text(&out.stdout)
    };
    let before = client_events(&sb);
    let store_before = walk(&sb.dir.path().join("store"));
    sb.compare(&a, &b);
    assert_eq!(client_events(&sb), before);
    assert_eq!(walk(&sb.dir.path().join("store")), store_before);
    assert_eq!(sb.run_count(), 2);
}

fn walk(p: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
        let path = e.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path.display().to_string());
        }
    }
    out.sort();
    out
}

#[test]
fn a_changed_param_is_named() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    let (_, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["transform"]["status"], "differs");
    assert_eq!(
        c["steps"]["transform"]["changes"],
        json!([{"type": "param", "name": "mode", "a": "upper", "b": "lower"}])
    );
    assert_eq!(
        c["steps"]["count"]["changes"],
        json!([{"type": "input", "name": "src"}])
    );
    let out = sb.elrio(&["compare", &a, &b]);
    assert!(
        text(&out.stdout).contains("differs: its param mode changed (upper → lower)"),
        "{}",
        text(&out.stdout)
    );
}

/// The toy pipeline with a step whose output differs every time, and
/// contains the date of its run.
fn with_unreproducible_step(sb: &Sandbox) {
    let mut spec = sb.spec();
    spec["steps"]["stamp"] = json!({
        "env": {"process": {}},
        "command": {"script": "toytool nondet n.txt && date -u +%Y-%m-%d | cat - n.txt > {outputs.out}"},
        "outputs": {"out": {"path": "stamp.txt"}}
    });
    sb.set_spec(&spec);
}

#[test]
fn a_step_that_does_not_reproduce() {
    let sb = Sandbox::new();
    with_unreproducible_step(&sb);
    let (a, b) = (sb.run(&[]), sb.run(&[]));
    let (_, c) = sb.compare(&a, &b);
    assert_eq!(
        c["steps"]["stamp"]["status"],
        "differs_though_nothing_changed"
    );
    assert_eq!(c["steps"]["stamp"]["changes"], json!([]));
    assert_eq!(c["steps"]["count"]["status"], "same");
    let out = sb.elrio(&["compare", &a, &b]);
    assert!(text(&out.stdout).contains("stamp                differs though nothing changed"));
}

#[test]
fn a_report_with_a_date_is_warned_about() {
    let sb = Sandbox::new();
    with_unreproducible_step(&sb);
    let (a, b) = (sb.run(&[]), sb.run(&[]));
    let (_, c) = sb.compare(&a, &b);
    let warnings = &c["steps"]["stamp"]["outputs"]["out"]["warnings"];
    assert!(
        warnings
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("the date of its run")),
        "{warnings}"
    );
}

#[test]
fn a_reused_step_is_marked_reused() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let b = sb.run(&["--reuse-from", &a]);
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(code, Some(0));
    assert_eq!(c["steps"]["repeat"]["status"], "reused");
    assert_eq!(c["steps"]["repeat"]["b_from"], a.as_str());
}

#[test]
fn different_memory_is_shown_outside_the_fingerprint() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["count"]["resources"] = json!({"cpus": 1, "memory_mb": 2048});
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["count"]["status"], "same");
    assert_eq!(c["steps"]["count"]["outside"]["memory_mb"][1], 2048);
    assert_eq!(code, Some(0));
    let out = sb.elrio(&["compare", &a, &b]);
    assert!(
        text(&out.stdout).contains("not part of the fingerprint: memory"),
        "{}",
        text(&out.stdout)
    );
}

#[test]
fn differences_give_a_non_zero_exit() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    assert_eq!(sb.compare(&a, &b).0, Some(1));
}

#[test]
fn a_missing_run_exits_with_code_2() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let missing = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let out = sb.elrio(&["compare", &a, missing]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains(&format!("run {missing} not found")));
}

#[test]
fn reuse_only_and_rerun_together_are_refused() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let out = sb.elrio(&[
        "run",
        "spec.json",
        "--reuse-from",
        &a,
        "--rerun",
        "transform",
        "--reuse-only",
        "repeat",
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("use one or the other"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(sb.run_count(), 1, "no run starts");
}

/// Runs elrio with its output closed before it writes, as `| head` does
/// once it has read enough.
fn cut_short(sb: &Sandbox, args: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args([
            "--store",
            sb.dir.path().join("store").to_str().unwrap(),
            "--db",
            &sb.db,
        ])
        .args(args)
        .current_dir(sb.dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child.wait_with_output().unwrap()
}

#[test]
fn output_cut_short_ends_quietly() {
    let sb = Sandbox::new();
    // A step with a log to print.
    let mut spec = sb.spec();
    spec["steps"]["repeat"]["command"] = json!({
        "script": "toytool say stdout one two three && toytool repeat {inputs.src} {params.times} {outputs.out}"
    });
    sb.set_spec(&spec);
    let out = sb.elrio(&["--json", "run", "spec.json"]);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let run = report["run_id"].as_str().unwrap();
    let blob = report["steps"]["count"]["outputs"]["out"].as_str().unwrap();
    let commands: &[&[&str]] = &[
        &["status"],
        &["--json", "status"],
        &["runs"],
        &["compare", run, run],
        &["provenance", "--recursive", blob],
        &["plan", "spec.json"],
        &["logs", "repeat"],
        &["pipelines"],
    ];
    for args in commands {
        let out = cut_short(&sb, args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stderr), "", "{args:?} says nothing");
    }
}

#[test]
fn status_names_a_reused_steps_source_run() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    sb.run(&["--reuse-from", &a]);
    let out = sb.elrio(&["status"]);
    assert!(
        text(&out.stdout).contains(&format!("repeat               reused from {a}")),
        "{}",
        text(&out.stdout)
    );
    let json: Value = serde_json::from_slice(&sb.elrio(&["--json", "status"]).stdout).unwrap();
    assert_eq!(json["steps"]["repeat"], "reused");
    assert_eq!(json["reused_from"]["repeat"], a.as_str());
}

#[test]
fn runs_lists_runs_newest_first() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["count"]["command"] = json!({"argv": ["toytool", "fail", "3"]});
    sb.set_spec(&spec);
    let out = sb.elrio(&["--json", "run", "spec.json"]);
    assert_eq!(out.status.code(), Some(1));
    let b: Value = serde_json::from_slice(&out.stdout).unwrap();
    let list: Value = serde_json::from_slice(&sb.elrio(&["--json", "runs"]).stdout).unwrap();
    assert_eq!(list[0]["run_id"], b["run_id"]);
    assert_eq!(list[0]["state"], "failed");
    assert_eq!(list[1]["run_id"], a.as_str());
    assert_eq!(list[1]["state"], "succeeded");
    let text_out = text(&sb.elrio(&["runs"]).stdout);
    let lines: Vec<&str> = text_out.lines().collect();
    assert!(lines[0].starts_with("TOY-DRAFT-2 ") && lines[0].contains("failed"));
    assert!(lines[1].starts_with("TOY-DRAFT-1 ") && lines[1].contains("succeeded"));
    let limited: Value =
        serde_json::from_slice(&sb.elrio(&["--json", "runs", "--limit", "1"]).stdout).unwrap();
    assert_eq!(limited.as_array().unwrap().len(), 1);
}

#[test]
fn runs_says_what_a_run_reused() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    sb.set_spec(&spec);
    sb.run(&["--reuse-from", &a]);
    let out = text(&sb.elrio(&["runs"]).stdout);
    assert!(
        out.lines()
            .next()
            .unwrap()
            .ends_with("1 reused from TOY-DRAFT-1"),
        "{out}"
    );
}

/// Makes the last step of the toy pipeline fail.
fn break_count(sb: &Sandbox) {
    let mut spec = sb.spec();
    spec["steps"]["count"]["command"] = json!({ "script": "exit 3" });
    sb.set_spec(&spec);
}

#[test]
fn a_step_that_failed_in_one_run_is_said_to_have_failed_there() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    break_count(&sb);
    let b = sb.run(&[]);
    let (code, c) = sb.compare(&a, &b);
    let count = &c["steps"]["count"];
    assert_eq!(count["status"], "unfinished", "{count}");
    assert_eq!(count["a_state"], "committed", "{count}");
    assert_eq!(count["b_state"], "failed", "{count}");
    assert_eq!(code, Some(1));
    let said = text(&sb.elrio(&["compare", &a, &b]).stdout);
    let words = format!("count                finished in {a}, failed in {b}");
    assert!(said.contains(&words), "{said}");
}

#[test]
fn steps_that_failed_in_both_runs_are_not_left_out() {
    let sb = Sandbox::new();
    // The step after the one that fails did not run in either.
    let mut spec = sb.spec();
    spec["steps"]["again"] = spec["steps"]["count"].clone();
    spec["steps"]["again"]["inputs"]["src"]["from"] = json!("steps.count.outputs.out");
    sb.set_spec(&spec);
    break_count(&sb);
    let (a, b) = (sb.run(&[]), sb.run(&[]));
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["count"]["status"], "unfinished", "{c}");
    assert_eq!(c["steps"]["again"]["b_state"], "skipped", "{c}");
    assert_eq!(c["steps"]["repeat"]["status"], "same", "{c}");
    assert_eq!(code, Some(1), "nobody knows that they are the same");
    let said = text(&sb.elrio(&["compare", &a, &b]).stdout);
    assert!(
        said.contains("count                failed in both"),
        "{said}"
    );
    assert!(
        said.contains("again                did not run in either"),
        "{said}"
    );
}

#[test]
fn an_input_that_changed_names_the_step_that_made_it() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let mut spec = sb.spec();
    spec["steps"]["repeat"]["params"]["times"] = json!(4);
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    let (_, c) = sb.compare(&a, &b);
    let transform = &c["steps"]["transform"];
    assert_eq!(transform["made_by"], json!({ "src": ["repeat"] }), "{c}");
    // A file from outside was made by no step.
    std::fs::write(sb.dir.path().join("data/words.txt"), "other words\n").unwrap();
    let d = sb.run(&[]);
    let (_, c) = sb.compare(&b, &d);
    let repeat = &c["steps"]["repeat"];
    assert_eq!(repeat["changes"][0]["type"], "input", "{c}");
    assert_eq!(repeat.get("made_by"), None, "{c}");
}

/// The toy pipeline with `repeat` failing: `transform` and `count` follow it.
fn with_repeat_failing(sb: &Sandbox) -> Value {
    let mut spec = sb.spec();
    spec["steps"]["repeat"]["command"] = json!({ "script": "exit 3" });
    spec
}

#[test]
fn a_step_two_places_after_a_failed_one_is_not_left_out() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    sb.set_spec(&with_repeat_failing(&sb));
    let (b, d) = (sb.run(&[]), sb.run(&[]));
    let (_, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["count"]["status"], "unfinished", "{c}");
    assert_eq!(c["steps"]["count"]["b_state"], "skipped", "{c}");
    let (_, c) = sb.compare(&b, &d);
    assert_eq!(c["steps"]["count"]["status"], "unfinished", "{c}");
}

#[test]
fn a_step_that_a_decision_left_out_is_in_only_one_run() {
    let sb = Sandbox::new();
    let with = |value: &str| {
        let mut spec = sb.spec();
        spec["steps"]["choose"] = json!({
            "kind": "decision",
            "env": { "process": {} },
            "command": { "script": format!("printf '{{{{\"value\":\"{value}\"}}}}' > {{outputs.out}}") },
            "outputs": { "out": { "path": "decision.json" } }
        });
        spec["steps"]["transform"]["when"] = json!({ "decision": "choose", "equals": "yes" });
        spec
    };
    sb.set_spec(&with("yes"));
    let a = sb.run(&[]);
    sb.set_spec(&with("no"));
    let b = sb.run(&[]);
    let (_, c) = sb.compare(&a, &b);
    // The decision left out `transform`, and with it `count` after it.
    assert_eq!(c["steps"]["transform"]["status"], "only_in_a", "{c}");
    assert_eq!(c["steps"]["count"]["status"], "only_in_a", "{c}");
}

fn with_repeat_slow(sb: &Sandbox) -> Value {
    let mut spec = sb.spec();
    spec["steps"]["repeat"]["command"] = json!({ "script": "sleep 60" });
    spec
}

#[test]
fn steps_that_a_cancelled_run_never_came_to_are_listed() {
    let sb = Sandbox::new();
    let ok = sb.run_folder(&sb.spec());
    sb.folder(&with_repeat_slow(&sb));
    let a = sb.run_cancelled("./pipe");
    let b = sb.run_cancelled("./pipe");
    for (x, y) in [(&ok, &a), (&a, &b)] {
        let (code, c) = sb.compare(x, y);
        for step in ["transform", "count"] {
            assert_eq!(c["steps"][step]["status"], "unfinished", "{step}: {c}");
            assert_eq!(c["steps"][step]["b_state"], "pending", "{step}: {c}");
        }
        assert_eq!(c.get("may_have_more"), None, "{c}");
        assert_eq!(code, Some(1));
    }
}

#[test]
fn a_cancelled_run_of_a_spec_file_may_have_steps_that_nobody_knows() {
    let sb = Sandbox::new();
    let ok = sb.run(&[]);
    sb.set_spec(&with_repeat_slow(&sb));
    let (a, b) = (sb.run_cancelled("spec.json"), sb.run_cancelled("spec.json"));
    // The other run names the steps, and says nothing of this one's.
    let (_, c) = sb.compare(&ok, &a);
    assert_eq!(c["steps"]["count"]["status"], "unfinished", "{c}");
    assert_eq!(c["may_have_more"], json!([a]), "{c}");
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(c["may_have_more"].as_array().unwrap().len(), 2, "{c}");
    assert_eq!(code, Some(1));
    let said = text(&sb.elrio(&["compare", &a, &b]).stdout);
    let words = format!("{a} did not get to every step, so some may be missing here");
    assert!(said.contains(&words), "{said}");
}

#[test]
fn a_setting_that_made_a_step_fail_is_named() {
    let sb = Sandbox::new();
    let a = sb.run_folder(&sb.spec());
    let mut spec = sb.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("sideways");
    let b = sb.run_folder(&spec);
    let (_, c) = sb.compare(&a, &b);
    let transform = &c["steps"]["transform"];
    assert_eq!(transform["b_state"], "failed", "{c}");
    assert_eq!(
        transform["changes"],
        json!([{"type": "param", "name": "mode", "a": "upper", "b": "sideways"}])
    );
    assert_eq!(c["steps"]["count"]["changes"], json!([]), "{c}");
    let said = text(&sb.elrio(&["compare", &a, &b]).stdout);
    let words = format!("failed in {b}; its param mode changed (upper → sideways)");
    assert!(said.contains(&words), "{said}");
}

#[test]
fn a_step_that_only_made_the_same_file_is_not_blamed_for_a_change() {
    let sb = Sandbox::new();
    let twin = |times: i64| {
        let mut spec = sb.spec();
        spec["steps"]["repeat"]["params"]["times"] = json!(times);
        spec["steps"]["twin"] = spec["steps"]["repeat"].clone();
        spec["steps"]["twin"]["outputs"]["out"]["path"] = json!("twin.txt");
        spec
    };
    let (a, b) = (sb.run_folder(&twin(3)), sb.run_folder(&twin(4)));
    let (_, c) = sb.compare(&a, &b);
    let made_by = &c["steps"]["transform"]["made_by"];
    assert_eq!(*made_by, json!({ "src": ["repeat"] }), "{c}");
    // A run of a spec file keeps no copy of it, so either may have.
    sb.set_spec(&twin(3));
    let a = sb.run(&[]);
    sb.set_spec(&twin(4));
    let b = sb.run(&[]);
    let (_, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["transform"].get("made_by"), None, "{c}");
}

#[test]
fn different_memory_is_shown_for_a_step_that_failed() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    break_count(&sb);
    let mut spec = sb.spec();
    spec["steps"]["count"]["resources"] = json!({"cpus": 1, "memory_mb": 2048});
    sb.set_spec(&spec);
    let b = sb.run(&[]);
    let (_, c) = sb.compare(&a, &b);
    assert_eq!(c["steps"]["count"]["b_state"], "failed", "{c}");
    assert_eq!(c["steps"]["count"]["outside"]["memory_mb"][1], 2048, "{c}");
}

/// The toy pipeline, which also lists two parts, and runs `part` for each.
/// `repeat`, which comes before them, never ends unless the file `go` is there.
fn with_parts(sb: &Sandbox) -> Value {
    let go = sb.dir.path().join("go");
    let mut spec = sb.spec();
    spec["steps"]["repeat"]["command"] = json!({ "script": format!(
        "while [ ! -e '{}' ]; do sleep 0.05; done\ntoytool repeat in/words.txt 2 {{outputs.out}}",
        go.display()
    ) });
    spec["steps"]["repeat"]["params"] = json!({});
    spec["steps"]["list"] = json!({
        "env": { "process": {} },
        "command": { "script": "printf 'part\\np1\\np2\\n' > {outputs.parts}" },
        "inputs": { "text": { "from": "steps.repeat.outputs.out" } },
        "outputs": { "parts": { "path": "parts.csv", "table": { "key": "part" } } }
    });
    spec["steps"]["part"] = json!({
        "for_each": "steps.list.outputs.parts",
        "env": { "process": {} },
        "command": { "script": "echo done > {outputs.out}" },
        "outputs": { "out": { "path": "out.txt" } }
    });
    spec
}

#[test]
fn a_step_skipped_after_a_failure_says_nothing_about_missing_steps() {
    let sb = Sandbox::new();
    let mut spec = with_parts(&sb);
    let steps = spec["steps"].as_object_mut().unwrap();
    steps.retain(|name, _| name == "repeat");
    steps.insert(
        "bad".into(),
        json!({
            "env": { "process": {} },
            "command": { "argv": ["toytool", "fail", "3"] },
            "outputs": { "out": { "path": "out.txt" } }
        }),
    );
    steps.insert(
        "after".into(),
        json!({
            "env": { "process": {} },
            "command": { "script": "cat {inputs.x} > {outputs.out}" },
            "inputs": { "x": { "from": "steps.bad.outputs.out" } },
            "outputs": { "out": { "path": "out.txt" } }
        }),
    );
    sb.set_spec(&spec);
    let cut_short = sb.run_cancelled_once("spec.json", "after", "skipped");
    std::fs::write(sb.dir.path().join("go"), "").unwrap();
    let whole = sb.run(&[]);
    let (_, c) = sb.compare(&cut_short, &whole);
    // Both have the same plan, and the second names each of its steps.
    assert_eq!(c["steps"].as_object().unwrap().len(), 3, "{c}");
    assert_eq!(c["may_have_more"], Value::Null, "{c}");
}

#[test]
fn steps_planned_from_a_table_are_compared_like_any_others() {
    let sb = Sandbox::new();
    let spec = with_parts(&sb);
    sb.folder(&spec);
    let cut_short = sb.run_cancelled("./pipe");
    std::fs::write(sb.dir.path().join("go"), "").unwrap();
    let [a, b] = [(); 2].map(|()| sb.run_folder(&spec));
    let (code, c) = sb.compare(&a, &b);
    assert_eq!(code, Some(0), "{c}");
    assert_eq!(c["steps"]["part[p2]"]["status"], "same", "{c}");

    // The same plan, but the table that the first run never made could have
    // had other rows.
    let (_, c) = sb.compare(&cut_short, &a);
    assert_eq!(c["steps"]["part[p2]"]["a_state"], "pending", "{c}");
    assert_eq!(c["may_have_more"], json!([cut_short]), "{c}");
}
