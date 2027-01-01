//! Cleaning up a run from the terminal (ARCHITECTURE.md §16.9).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// The toy pipeline, whose steps `repeat` and `transform` make a file that
/// the next one reads, and `count` the only end result.
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
    /// Where files are kept, if not in its folder.
    cas: Option<String>,
}

impl Sandbox {
    fn new() -> Self {
        Self::with_files_in(None)
    }

    fn with_files_in(cas: Option<String>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        for f in ["spec.json", "data/words.txt"] {
            std::fs::copy(fixture.join(f), dir.path().join(f)).unwrap();
        }
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
            cas,
        };
        sb.ok(&["pipelines", "new", "toy"]);
        sb
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.arg("--store")
            .arg(self.dir.path().join("store"))
            .args(["--db", &self.db])
            .args(args)
            .current_dir(self.dir.path())
            .stdin(Stdio::null())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            );
        if let Some(cas) = &self.cas {
            c.args(["--cas", cas]);
        }
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(!out.status.success(), "{args:?} should be refused");
        text(&out.stderr)
    }

    /// The fingerprint of the file that `step` made in TOY-DRAFT-1.
    fn fingerprint(&self, step: &str) -> String {
        let folder = tempfile::tempdir().unwrap();
        let to = folder.path().join("all");
        let all = self.ok(&[
            "--json",
            "export",
            "toy-draft-1",
            to.to_str().unwrap(),
            "--all",
        ]);
        let all: Value = serde_json::from_str(&all).unwrap();
        let results = all["results"].as_array().unwrap();
        let of = |r: &&Value| r["path"].as_str().unwrap().starts_with(step);
        let found = results.iter().find(of).unwrap();
        found["digest"].as_str().unwrap().to_owned()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn a_cleanup_says_what_it_deletes_and_waits_for_a_yes() {
    let sb = Sandbox::new();
    sb.ok(&["run", "spec.json"]);
    let out = sb.elrio(&["runs", "clean-up", "toy-draft-1"]);
    let said = text(&out.stdout);
    assert!(said.contains("TOY-DRAFT-1"), "{said}");
    assert!(said.contains("repeat.out"), "{said}");
    assert!(said.contains("transform.out"), "{said}");
    assert!(!said.contains("count.out"), "{said}");
    assert!(said.contains("can't be got back"), "{said}");
    let why = text(&out.stderr);
    assert!(!out.status.success() && why.contains("--yes"), "{why}");
    // Nothing went.
    sb.fingerprint("repeat");
    assert!(!sb.ok(&["status"]).contains("cleaned up"));
}

#[test]
fn a_cleanup_says_that_a_folder_goes_as_a_whole() {
    let sb = Sandbox::new();
    let file = sb.dir.path().join("spec.json");
    let mut spec: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let repeat = &mut spec["steps"]["repeat"];
    repeat["command"] = serde_json::json!({
        "script": "mkdir {outputs.out}; cat {inputs.src} {inputs.src} > {outputs.out}/words.txt; echo {params.times} > {outputs.out}/log.txt"
    });
    repeat["outputs"]["out"] = serde_json::json!({ "path": "repeated", "kind": "dir" });
    spec["steps"]["transform"]["inputs"]["src"] =
        serde_json::json!({ "from": "steps.repeat.outputs.out/words.txt" });
    std::fs::write(&file, spec.to_string()).unwrap();
    sb.ok(&["run", "spec.json"]);
    let said = text(&sb.elrio(&["runs", "clean-up", "toy-draft-1"]).stdout);
    assert!(said.contains(", a whole folder\n"), "{said}");
    assert!(
        said.contains("with any file in it that no step read"),
        "{said}"
    );
}

#[test]
fn a_cleaned_up_run_keeps_its_results_and_says_why_the_rest_is_gone() {
    keeps_its_results(&Sandbox::new());
}

#[test]
fn a_run_with_its_files_in_s3_is_cleaned_up_too() {
    let Some(base) = testkit::s3_base() else {
        return; // run by CI, which sets ELRIO_TEST_S3
    };
    let folder = tempfile::tempdir().unwrap();
    let prefix = folder.path().file_name().unwrap().to_str().unwrap();
    let cas = format!("{base}/{}", prefix.trim_start_matches('.'));
    let sb = Sandbox::with_files_in(Some(cas));
    keeps_its_results(&sb);
    sb.ok(&["run", "spec.json"]);
    let asks = text(&sb.elrio(&["runs", "clean-up", "toy-draft-2"]).stdout);
    assert!(asks.contains("for 7 days"), "{asks}");
    assert!(!asks.contains("can't be got back"), "{asks}");
}

fn keeps_its_results(sb: &Sandbox) {
    sb.ok(&["run", "spec.json"]);
    let between = sb.fingerprint("transform");
    let result = sb.fingerprint("count");
    let said = sb.ok(&["runs", "clean-up", "toy-draft-1", "--yes"]);
    assert!(said.contains("TOY-DRAFT-1 is cleaned up"), "{said}");
    let status = sb.ok(&["status"]);
    assert!(status.contains("cleaned up by"), "{status}");
    sb.ok(&["cat", &result]);
    let why = sb.refused(&["cat", &between]);
    assert!(
        why.contains("deleted when TOY-DRAFT-1 was cleaned up"),
        "{why}"
    );
    // Its end results can be saved, and the files between its steps not.
    sb.ok(&["export", "toy-draft-1", "results"]);
    let why = sb.refused(&["export", "toy-draft-1", "all", "--all"]);
    assert!(why.contains("TOY-DRAFT-1 was cleaned up"), "{why}");
    assert!(!sb.dir.path().join("all").exists());
    // Where a file came from is still known.
    let from = sb.ok(&["provenance", &between]);
    assert!(from.contains("transform"), "{from}");
    // Once is enough.
    let again = sb.ok(&["runs", "clean-up", "toy-draft-1", "--yes"]);
    assert!(again.contains("already"), "{again}");
}

#[test]
fn a_run_that_reuses_a_cleaned_up_one_is_told_which_steps_run_again() {
    let sb = Sandbox::new();
    sb.ok(&["run", "spec.json"]);
    sb.ok(&["runs", "clean-up", "toy-draft-1", "--yes"]);
    let out = sb.elrio(&["run", "spec.json", "--reuse-from", "toy-draft-1"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let warned = text(&out.stderr);
    assert!(
        warned.contains(
            "TOY-DRAFT-1 was cleaned up, so these of its steps run again: repeat, transform"
        ),
        "{warned}"
    );
}

#[test]
fn a_failed_run_is_not_cleaned_up() {
    let sb = Sandbox::new();
    let spec = std::fs::read_to_string(sb.dir.path().join("spec.json")).unwrap();
    let broken = spec.replace(
        "\"count\", \"{inputs.src}\"",
        "\"no-such\", \"{inputs.src}\"",
    );
    assert_ne!(spec, broken);
    std::fs::write(sb.dir.path().join("spec.json"), broken).unwrap();
    assert!(!sb.elrio(&["run", "spec.json"]).status.success());
    let why = sb.refused(&["runs", "clean-up", "toy-draft-1", "--yes"]);
    assert!(why.contains("TOY-DRAFT-1 failed"), "{why}");
}

#[test]
fn a_project_is_set_to_clean_up_its_runs() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Tumor atlas", "--key", "ATLAS"]);
    let now = sb.ok(&["projects", "clean-up", "atlas"]);
    assert!(now.contains("only by hand"), "{now}");
    let set = sb.ok(&["projects", "clean-up", "atlas", "--after-days", "30"]);
    assert!(set.contains("30 days after"), "{set}");
    assert!(set.contains("elrio serve"), "{set}");
    let now = sb.ok(&["projects", "clean-up", "atlas"]);
    assert!(now.contains("30 days after"), "{now}");
    assert!(sb.ok(&["projects"]).contains("cleaned up after 30 days"));
    let off = sb.ok(&["projects", "clean-up", "atlas", "--never"]);
    assert!(off.contains("only by hand"), "{off}");
    assert!(!sb.ok(&["projects"]).contains("cleaned up"));
    let why = sb.refused(&["projects", "clean-up", "atlas", "--after-days", "0"]);
    assert!(why.contains("1 or more"), "{why}");
    sb.refused(&["projects", "clean-up", "nope", "--after-days", "3"]);
}
