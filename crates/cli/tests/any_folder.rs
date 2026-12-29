//! elrio on a laptop, told of no store: it works the same from every folder
//! (ARCHITECTURE.md §5.4), and Ctrl-C stops a run.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// A person's home folder and database, with two folders to work in: `a`,
/// which holds the toy pipelines, and the empty `b`.
struct Laptop {
    home: tempfile::TempDir,
    db: String,
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

impl Laptop {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        copy_dir(&toy, &home.path().join("a"));
        std::fs::create_dir(home.path().join("b")).unwrap();
        let laptop = Self {
            home,
            db: testkit::fresh_db(),
        };
        laptop.ok("a", &["pipelines", "new", "toy"]);
        laptop
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.home.path().join(rel)
    }

    fn cmd(&self, folder: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(args)
            .current_dir(self.path(folder))
            .env("HOME", self.home.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .env("ELRIO_DB", &self.db)
            .env("ELRIO_RUNTIME", "none")
            .env_remove("ELRIO_STORE")
            .env_remove("ELRIO_CAS");
        c
    }

    fn elrio(&self, folder: &str, args: &[&str]) -> Output {
        self.cmd(folder, args).output().unwrap()
    }

    fn ok(&self, folder: &str, args: &[&str]) -> String {
        let out = self.elrio(folder, args);
        assert!(
            out.status.success(),
            "elrio {args:?} in {folder}: {}",
            stderr(&out)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, folder: &str, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(folder, &[&["--json"], args].concat())).unwrap()
    }

    /// Runs `a`'s toy pipeline up to a step that fails, and mends it.
    fn failed_run(&self, options: &[&str]) {
        let spec = self.path("a/spec.json");
        let good = std::fs::read_to_string(&spec).unwrap();
        let mut bad: Value = serde_json::from_str(&good).unwrap();
        bad["steps"]["count"]["command"] = json!({ "argv": ["toytool", "fail", "3"] });
        std::fs::write(&spec, bad.to_string()).unwrap();
        let out = self.elrio("a", &[options, &["run", "spec.json"]].concat());
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        std::fs::write(&spec, good).unwrap();
    }

    /// How each of the toy pipeline's steps went when resuming its first run
    /// from `b`.
    fn resume_from_b(&self) -> [bool; 3] {
        let args = ["run", "../a/spec.json", "--resume", "TOY-DRAFT-1"];
        let report = self.json("b", &args);
        ["repeat", "transform", "count"].map(|s| report["steps"][s]["executed"].as_bool().unwrap())
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(60), "no {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_pipeline_added_in_one_folder_runs_from_any_other() {
    let laptop = Laptop::new();
    laptop.ok(
        "a",
        &[
            "pipelines",
            "add",
            "count",
            "./pipelines/count",
            "--version",
            "1.0",
        ],
    );
    let report = laptop.json(
        "b",
        &[
            "run",
            "count",
            "--samplesheet",
            "../a/data/samples.csv",
            "--header",
            "../a/data/words.txt",
        ],
    );
    let result = report["steps"]["report"]["outputs"]["out"]
        .as_str()
        .unwrap();
    let here = laptop.ok("b", &["cat", result]);
    assert_eq!(laptop.ok("a", &["cat", result]), here);
    assert_eq!(laptop.ok(".", &["cat", result]), here);
    // One store, in the home folder, and nothing left in the others.
    assert!(laptop.path(".elrio/runs").is_dir());
    assert!(!laptop.path("a/.elrio").exists() && !laptop.path("b/.elrio").exists());
}

#[test]
fn a_run_resumes_from_any_folder() {
    let laptop = Laptop::new();
    laptop.failed_run(&[]);
    assert_eq!(laptop.resume_from_b(), [false, false, true]);
}

/// Until 2026-12-27 elrio kept a store in each folder it was used in.
#[test]
fn results_kept_in_a_folder_before_are_still_used() {
    let laptop = Laptop::new();
    laptop.failed_run(&["--store", ".elrio"]);
    assert_eq!(laptop.resume_from_b(), [false, false, true]);
    let log = laptop.elrio("b", &["logs", "count", "--run", "TOY-DRAFT-1"]);
    assert!(log.status.success(), "{}", stderr(&log));
    let shown = laptop.ok("b", &["store"]);
    let earlier = laptop.path("a/.elrio").canonicalize().unwrap();
    let line = shown.lines().find(|l| l.starts_with("earlier")).unwrap();
    assert!(line.contains(earlier.to_str().unwrap()), "{shown}");

    // Not once another install has taken it over.
    let marker = json!({ "install": ulid::Ulid::generate().to_string() });
    std::fs::write(earlier.join("install.json"), marker.to_string()).unwrap();
    assert!(!laptop.ok("b", &["store"]).contains("earlier"));
}

/// What a folder's own store holds is not in S3 only because S3 is on.
#[test]
fn turning_on_s3_copies_the_results_in_earlier_folders_too() {
    if std::env::var_os("ELRIO_TEST_S3").is_none() {
        return; // run by CI's proof job, which sets ELRIO_TEST_S3
    }
    let base = std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
    let cas = format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate());
    let laptop = Laptop::new();
    let report = laptop.json("a", &["--store", ".elrio", "run", "spec.json"]);
    let result = report["steps"]["count"]["outputs"]["out"].as_str().unwrap();
    let earlier = laptop.path("a/.elrio").canonicalize().unwrap();
    let earlier = earlier.to_str().unwrap();

    // Said by any command with S3 on, with what copies them.
    let command = format!("--cas {cas} store copy-to-s3");
    let said = stderr(&laptop.elrio("b", &["--cas", &cas, "cat", result]));
    assert!(said.contains(earlier) && said.contains(&command), "{said}");

    let copied = laptop.ok("b", &["--cas", &cas, "store", "copy-to-s3"]);
    assert!(copied.contains(earlier), "{copied}");
    let with_s3 = laptop.elrio("b", &["--cas", &cas, "cat", result]);
    assert!(with_s3.status.success(), "{}", stderr(&with_s3));
    assert_eq!(stderr(&with_s3), "");
    // Without S3 they are still read where they are.
    let here = laptop.ok("b", &["cat", result]);
    assert_eq!(String::from_utf8_lossy(&with_s3.stdout), here);
}

#[test]
fn a_pipeline_whose_files_are_gone_says_how_to_add_it_again() {
    let laptop = Laptop::new();
    let add = [
        "pipelines",
        "add",
        "count",
        "./pipelines/count",
        "--version",
        "1.0",
    ];
    laptop.ok("a", &[&["--store", ".elrio"], &add[..]].concat());
    std::fs::remove_dir_all(laptop.path("a/.elrio")).unwrap();
    let run = [
        "run",
        "count",
        "--samplesheet",
        "../a/data/samples.csv",
        "--header",
        "../a/data/words.txt",
    ];
    let out = laptop.elrio("b", &run);
    assert!(!out.status.success());
    let said = stderr(&out);
    assert!(
        said.contains("the files of count 1.0 are gone from the store"),
        "{said}"
    );
    assert!(said.contains("elrio pipelines add count"), "{said}");
    laptop.ok("a", &add);
    laptop.ok("b", &run);
}

#[test]
fn resuming_a_run_whose_files_are_gone_says_so() {
    let laptop = Laptop::new();
    laptop.failed_run(&["--store", ".elrio"]);
    std::fs::remove_dir_all(laptop.path("a/.elrio")).unwrap();
    let args = ["run", "../a/spec.json", "--resume", "TOY-DRAFT-1"];
    let out = laptop.elrio("b", &args);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stderr(&out);
    assert!(said.contains("warning: "), "{said}");
    assert!(
        said.contains("2 of the 2 steps TOY-DRAFT-1 finished"),
        "{said}"
    );
    assert!(said.contains("run again"), "{said}");
}

#[test]
fn a_pipeline_runs_from_inside_its_own_folder() {
    let laptop = Laptop::new();
    let launch = [
        "--samplesheet",
        "../../data/samples.csv",
        "--header",
        "../../data/words.txt",
    ];
    let tree = |options: &[&str]| {
        laptop.ok(
            "a/pipelines/count",
            &[options, &["run", "."], &launch].concat(),
        );
        testkit::sql(
            &laptop.db,
            "SELECT payload->'pipeline_version'->>'tree' FROM elrio_events
             WHERE kind = 'run_started' ORDER BY seq DESC LIMIT 1",
        )
    };
    laptop.ok(".", &["pipelines", "new", "count"]);
    let clean = tree(&[]);
    // Also with a store in the pipeline's folder, whose files are elrio's
    // and not the pipeline's, now and in later runs.
    assert_eq!(tree(&["--store", "results"]), clean);
    assert_eq!(tree(&["--store", "results"]), clean);
    assert_eq!(tree(&[]), clean);
}

/// Starts a run of one step that ignores being told to stop, and returns it
/// with the step's process.
fn stubborn(laptop: &Laptop) -> (std::process::Child, PathBuf, i32) {
    let pid = laptop.path("pid");
    let script = format!(
        "trap '' TERM; echo $$ > '{0}.tmp'; mv '{0}.tmp' '{0}'; while :; do sleep 0.1; done",
        pid.display()
    );
    let spec = json!({ "scheme": 1, "pipeline": "toy", "steps": { "stubborn": {
        "env": { "process": {} },
        "command": { "script": script },
        "outputs": { "out": { "path": "out.txt" } }
    } } });
    std::fs::write(laptop.path("b/spec.json"), spec.to_string()).unwrap();
    let said = laptop.path("said");
    let child = laptop
        .cmd("b", &["run", "spec.json"])
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .unwrap();
    wait_for("step", || pid.exists());
    let step = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    (child, said, step)
}

fn ctrl_c(child: &std::process::Child) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGINT).unwrap();
}

fn running(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

fn finished(laptop: &Laptop) -> usize {
    let sql = "SELECT 1::text FROM elrio_events WHERE kind = 'run_finished'";
    testkit::sql(&laptop.db, sql).len()
}

#[test]
fn ctrl_c_stops_a_run_and_a_second_one_stops_it_at_once() {
    let laptop = Laptop::new();
    let (mut run, said, step) = stubborn(&laptop);
    ctrl_c(&run);
    wait_for("answer to Ctrl-C", || {
        std::fs::read_to_string(&said)
            .unwrap()
            .contains("Ctrl-C again")
    });
    assert_eq!(run.wait().unwrap().code(), Some(130));
    assert_eq!(finished(&laptop), 1, "the first records how the run ended");
    assert!(!running(step));

    std::fs::remove_file(laptop.path("pid")).unwrap();
    let (mut run, said, step) = stubborn(&laptop);
    ctrl_c(&run);
    wait_for("answer to Ctrl-C", || {
        std::fs::read_to_string(&said)
            .unwrap()
            .contains("Ctrl-C again")
    });
    ctrl_c(&run);
    assert_eq!(run.wait().unwrap().code(), Some(130));
    assert_eq!(finished(&laptop), 1, "the second does not wait for that");
    wait_for("end of the step", || !running(step));
}
