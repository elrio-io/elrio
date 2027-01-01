//! `elrio export`, driven through the `elrio` binary (ARCHITECTURE.md §15.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("words.txt"), "one two\n").unwrap();
        std::fs::write(dir.path().join("samples.csv"), "sample\nctrl_1\ncase_1\n").unwrap();
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.elrio(&["pipelines", "new", "toy"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        sb
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.arg("--store")
            .arg(self.path("store"))
            .args(["--db", &self.db])
            .args(args)
            .current_dir(self.dir.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Runs `steps` on the words and the samples; returns the run's report.
    fn run(&self, steps: Value) -> Value {
        let spec = json!({
            "scheme": 1,
            "pipeline": "toy",
            "inputs": { "words": { "path": "words.txt" } },
            "tables": { "samples": { "path": "samples.csv", "key": "sample" } },
            "steps": steps,
        });
        std::fs::write(self.path("spec.json"), spec.to_string()).unwrap();
        let out = self.elrio(&["--json", "run", "spec.json"]);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", text(&out.stderr)))
    }

    fn run_id(&self, steps: Value) -> String {
        let report = self.run(steps);
        assert_eq!(report["status"], "succeeded");
        report["run_id"].as_str().unwrap().to_owned()
    }

    /// The store's file with these bytes, in the run's own area.
    fn stored(&self, bytes: &[u8]) -> PathBuf {
        files(&self.path("store/runs"))
            .into_iter()
            .find(|(_, b)| b == bytes)
            .map(|(p, _)| self.path("store/runs").join(p))
            .unwrap()
    }

    /// What is beside the store, without what every test has.
    fn beside(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !["store", "words.txt", "samples.csv", "spec.json"].contains(&n.as_str()))
            .collect();
        names.sort();
        names
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Every file in `dir`, at any depth, with its bytes.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        if e.file_type().unwrap().is_dir() {
            for (inside, bytes) in files(&e.path()) {
                out.insert(format!("{name}/{inside}"), bytes);
            }
        } else {
            out.insert(name, std::fs::read(e.path()).unwrap());
        }
    }
    out
}

fn names(dir: &Path) -> Vec<String> {
    files(dir).into_keys().collect()
}

/// `trim` for each sample, which `count` reads, and a folder with a program.
fn steps() -> Value {
    json!({
        "trim": {
            "for_each": "samples",
            "env": { "process": {} },
            "command": { "argv": ["toytool", "case", "upper", "{inputs.src}", "{outputs.out}"] },
            "inputs": { "src": { "from": "inputs.words" } },
            "outputs": { "out": { "path": "trimmed.txt" } }
        },
        "count": {
            "for_each": "samples",
            "env": { "process": {} },
            "command": { "script": "echo {key} > {outputs.out} && mkdir out/logs && toytool count {inputs.src} {outputs.log}" },
            "inputs": { "src": { "from": "steps.trim.outputs.out" } },
            "outputs": { "out": { "path": "counts.txt" }, "log": { "path": "logs/count.log" } }
        },
        "site": {
            "env": { "process": {} },
            "command": { "script": "mkdir -p {outputs.out}/a/b {outputs.out}/none && echo page > {outputs.out}/index.html && echo run > {outputs.out}/a/b/go && chmod +x {outputs.out}/a/b/go" },
            "outputs": { "out": { "path": "site", "kind": "dir" } }
        }
    })
}

#[test]
fn a_runs_end_results_are_saved_by_step_and_sample() {
    let sb = Sandbox::new();
    let run = sb.run_id(steps());
    let out = sb.elrio(&["export", &run, "results"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let dir = sb.path("results");
    let said = text(&out.stdout);
    assert!(said.starts_with("Saved 6 files ("), "{said}");
    assert!(said.trim_end().ends_with("results"), "{said}");
    let got = files(&dir);
    assert_eq!(
        got.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "count/case_1/count.log",
            "count/case_1/counts.txt",
            "count/ctrl_1/count.log",
            "count/ctrl_1/counts.txt",
            "site/site/a/b/go",
            "site/site/index.html",
        ]
    );
    assert_eq!(got["count/ctrl_1/counts.txt"], b"ctrl_1\n");
    assert_eq!(got["count/case_1/counts.txt"], b"case_1\n");
    assert!(
        dir.join("site/site/none").is_dir(),
        "an empty folder is kept"
    );
    let mode = |p: &str| std::fs::metadata(dir.join(p)).unwrap().permissions().mode();
    assert_eq!(mode("site/site/a/b/go") & 0o100, 0o100);
    assert_eq!(mode("site/site/index.html") & 0o300, 0o200);
    assert_eq!(sb.beside(), ["results"], "nothing else is left");
}

#[test]
fn all_saves_the_files_between_steps_too() {
    let sb = Sandbox::new();
    let run = sb.run_id(steps());
    // Without a folder, it is named after the run.
    let out = sb.elrio(&["--json", "export", &run, "--all"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(said["files"], 8);
    let all = files(&sb.path("TOY-DRAFT-1"));
    assert_eq!(all["trim/ctrl_1/trimmed.txt"], b"ONE TWO\n");
    for r in said["results"].as_array().unwrap() {
        if r["kind"] == "file" {
            let bytes = &all[r["path"].as_str().unwrap()];
            assert_eq!(
                r["digest"],
                core_types::Digest::of_blob(bytes).to_hex().as_str()
            );
        }
    }
}

#[test]
fn two_results_of_a_step_with_one_file_name_are_both_saved() {
    let sb = Sandbox::new();
    let run = sb.run_id(json!({
        "two": {
            "env": { "process": {} },
            "command": { "script": "mkdir -p out/a out/b && echo 1 > {outputs.before} && echo 2 > {outputs.after}" },
            "outputs": { "before": { "path": "a/stats.txt" }, "after": { "path": "b/stats.txt" } }
        },
        // The same file on a Mac's usual disk.
        "case": {
            "env": { "process": {} },
            "command": { "script": "mkdir -p out/a out/b && echo 3 > {outputs.before} && echo 4 > {outputs.after}" },
            "outputs": { "before": { "path": "a/S.txt" }, "after": { "path": "b/s.txt" } }
        }
    }));
    assert!(sb.elrio(&["export", &run, "out"]).status.success());
    let got = files(&sb.path("out"));
    assert_eq!(got["two/before/stats.txt"], b"1\n");
    assert_eq!(got["two/after/stats.txt"], b"2\n");
    assert_eq!(got["case/before/S.txt"], b"3\n");
    assert_eq!(got["case/after/s.txt"], b"4\n");
    assert_eq!(got.len(), 4);
}

#[test]
fn changing_a_saved_file_leaves_the_stored_one_as_it_was() {
    let sb = Sandbox::new();
    let run = sb.run_id(steps());
    assert!(sb.elrio(&["export", &run, "one"]).status.success());
    std::fs::write(sb.path("one/count/ctrl_1/counts.txt"), "changed").unwrap();
    assert!(sb.elrio(&["export", &run, "two"]).status.success());
    assert_eq!(
        files(&sb.path("two"))["count/ctrl_1/counts.txt"],
        b"ctrl_1\n"
    );
}

#[test]
fn no_folder_appears_when_a_result_is_gone_or_damaged() {
    let sb = Sandbox::new();
    let run = sb.run_id(steps());
    let blob = sb.stored(b"case_1\n");

    std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&blob, "case_2\n").unwrap();
    let out = sb.elrio(&["export", &run, "results"]);
    assert!(!out.status.success());
    let why = text(&out.stderr);
    assert!(why.contains("count/case_1/counts.txt"), "{why}");
    assert_eq!(sb.beside(), Vec::<String>::new());

    // Nor do the folders that were made on the way to it.
    std::fs::remove_file(&blob).unwrap();
    let out = sb.elrio(&["export", &run, "new/sub/results"]);
    assert!(!out.status.success());
    let why = text(&out.stderr);
    assert!(why.contains("count/case_1/counts.txt"), "{why}");
    assert_eq!(sb.beside(), Vec::<String>::new());
}

#[test]
fn what_is_already_there_is_never_changed() {
    let sb = Sandbox::new();
    let run = sb.run_id(steps());
    std::fs::create_dir(sb.path("mine")).unwrap();
    std::fs::write(sb.path("mine/notes.txt"), "mine").unwrap();
    std::fs::write(sb.path("file"), "mine").unwrap();
    std::os::unix::fs::symlink("nowhere", sb.path("link")).unwrap();
    std::fs::create_dir(sb.path("empty")).unwrap();
    for taken in ["empty", "mine", "mine/", "file", "link", "."] {
        let out = sb.elrio(&["export", &run, taken]);
        assert!(!out.status.success(), "{taken}");
        let why = text(&out.stderr);
        assert!(why.contains("already there"), "{taken}: {why}");
    }
    assert_eq!(names(&sb.path("mine")), ["notes.txt"]);
    assert_eq!(sb.beside(), ["empty", "file", "link", "mine"]);
    // Beside what is there is fine, and so are folders that aren't there yet.
    let out = sb.elrio(&["export", &run, "mine/new/results"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(names(&sb.path("mine/new/results")).len(), 6);
}

#[test]
fn a_run_that_failed_has_no_folder_of_results() {
    let sb = Sandbox::new();
    let mut steps = steps();
    steps["bad"] = json!({
        "env": { "process": {} },
        "command": { "argv": ["toytool", "fail", "1"] },
        "outputs": { "out": { "path": "never.txt" } }
    });
    let report = sb.run(steps);
    let run = report["run_id"].as_str().unwrap();
    for args in [
        vec!["export", run, "out"],
        vec!["export", run, "out", "--all"],
    ] {
        let out = sb.elrio(&args);
        assert!(!out.status.success());
        let why = text(&out.stderr);
        assert!(
            why.contains(" failed, and only a run that succeeded"),
            "{why}"
        );
    }
    assert_eq!(sb.beside(), Vec::<String>::new());
}

#[test]
fn ctrl_c_or_kill_in_the_middle_leaves_nothing() {
    let sb = Sandbox::new();
    let run = sb.run_id(json!({
        "big": {
            "env": { "process": {} },
            "command": { "script": "toytool spew stdout 400000000 > {outputs.out}" },
            "outputs": { "out": { "path": "big.txt" } }
        }
    }));
    for (signal, code) in [
        (nix::sys::signal::Signal::SIGINT, 130),
        (nix::sys::signal::Signal::SIGTERM, 143),
    ] {
        let mut child = sb
            .command(&["export", &run, "results"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while sb.beside().is_empty() {
            assert!(std::time::Instant::now() < until, "it never started");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(sb.beside()[0].starts_with("results.unfinished-"));
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
        nix::sys::signal::kill(pid, signal).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(code));
        assert_eq!(sb.beside(), Vec::<String>::new());
    }
}
