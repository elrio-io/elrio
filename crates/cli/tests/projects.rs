//! Run numbers from the pipeline, draft runs, optional projects and
//! titles, driven through the `elrio` binary (ARCHITECTURE.md §18).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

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
        // spec.json names the pipeline `toy`.
        sb.ok(&["pipelines", "new", "toy"]);
        sb
    }

    /// Adds version 1.0 of `toy`, from the folder `toy/` (the same spec).
    fn publish_toy(&self) {
        let toy = self.dir.path().join("toy");
        std::fs::create_dir_all(toy.join("data")).unwrap();
        std::fs::copy(self.dir.path().join("spec.json"), toy.join("pipeline.json")).unwrap();
        std::fs::copy(
            self.dir.path().join("data/words.txt"),
            toy.join("data/words.txt"),
        )
        .unwrap();
        self.ok(&["pipelines", "add", "toy", "./toy", "--version", "1.0"]);
    }

    /// Runs `target` with extra options; returns its report.
    fn run_of(&self, target: &str, extra: &[&str]) -> Value {
        let mut args = vec!["--json", "run", target];
        args.extend_from_slice(extra);
        serde_json::from_str(&self.ok(&args)).unwrap()
    }

    /// Writes `spec.json` as `file`, naming `pipeline` (or none).
    fn spec_naming(&self, file: &str, pipeline: Option<&str>) {
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(self.dir.path().join("spec.json")).unwrap())
                .unwrap();
        match pipeline {
            Some(p) => spec["pipeline"] = p.into(),
            None => {
                spec.as_object_mut().unwrap().remove("pipeline");
            }
        }
        std::fs::write(self.dir.path().join(file), spec.to_string()).unwrap();
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(!out.status.success(), "{args:?} should be refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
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

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Runs the spec with extra options; returns its report.
    fn run(&self, extra: &[&str]) -> Value {
        let mut args = vec!["--json", "run", "spec.json"];
        args.extend_from_slice(extra);
        serde_json::from_str(&self.ok(&args)).unwrap()
    }

    fn runs(&self, extra: &[&str]) -> Vec<Value> {
        let mut args = vec!["--json", "runs"];
        args.extend_from_slice(extra);
        serde_json::from_str::<Value>(&self.ok(&args))
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }
}

#[test]
fn runs_are_numbered_in_order_within_their_pipeline() {
    let sb = Sandbox::new();
    sb.publish_toy();
    assert_eq!(sb.run_of("toy", &[])["number"], "TOY-1");
    // A draft in between does not take a run's number.
    assert_eq!(sb.run(&[])["number"], "TOY-DRAFT-1");
    assert_eq!(sb.run_of("toy", &[])["number"], "TOY-2");
    let numbers: Vec<String> = sb
        .runs(&[])
        .iter()
        .map(|r| r["number"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(numbers, ["TOY-2", "TOY-DRAFT-1", "TOY-1"]);
    let text = sb.ok(&["runs"]);
    assert!(text.starts_with("TOY-2 "), "{text}");
}

#[test]
fn draft_runs_are_counted_on_their_own() {
    let sb = Sandbox::new();
    sb.publish_toy();
    // A spec file, and a folder, that name `toy` are drafts of it.
    assert_eq!(sb.run(&[])["number"], "TOY-DRAFT-1");
    let folder = sb.run_of("./toy", &[]);
    assert_eq!(folder["number"], "TOY-DRAFT-2");
    assert_eq!(sb.run_of("toy", &[])["number"], "TOY-1");
    let text = sb.ok(&["run", "spec.json"]);
    assert!(text.starts_with("run TOY-DRAFT-3 "), "{text}");
    // Its history says it ran no catalogue version.
    let runs = sb.runs(&[]);
    let draft = runs.iter().find(|r| r["number"] == "TOY-DRAFT-2").unwrap();
    assert_eq!(draft["pipeline"], "toy", "{draft}");
}

#[test]
fn a_file_that_names_no_pipeline_cannot_run() {
    let sb = Sandbox::new();
    sb.spec_naming("nameless.json", None);
    let err = sb.refused(&["run", "nameless.json"]);
    assert!(err.contains("names no pipeline"), "{err}");
    assert!(err.contains("\"pipeline\": \"<name>\""), "{err}");
    assert!(sb.runs(&[]).is_empty());
}

#[test]
fn a_pipeline_that_is_not_in_the_catalogue_cannot_run() {
    let sb = Sandbox::new();
    sb.spec_naming("rnaseq.json", Some("rnaseq"));
    let err = sb.refused(&["run", "rnaseq.json"]);
    assert!(
        err.contains("the pipeline rnaseq is not in the catalogue"),
        "{err}"
    );
    assert!(err.contains("elrio pipelines new rnaseq"), "{err}");
    assert!(sb.runs(&[]).is_empty());
    // By name too.
    let err = sb.refused(&["run", "rnaseq"]);
    assert!(err.contains("rnaseq"), "{err}");
}

#[test]
fn a_run_needs_no_project() {
    let sb = Sandbox::new();
    let report = sb.run(&[]);
    assert_eq!(report["number"], "TOY-DRAFT-1");
    let runs = sb.runs(&[]);
    assert_eq!(runs[0]["project"], Value::Null, "{}", runs[0]);
    assert_eq!(sb.ok(&["projects"]), "");
    let text = sb.ok(&["runs"]);
    assert!(text.starts_with("TOY-DRAFT-1 "), "{text}");
}

#[test]
fn a_run_can_be_filed_in_a_project_when_it_starts() {
    let sb = Sandbox::new();
    assert_eq!(
        sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]),
        "Added project ATLAS, Tumour atlas.\n"
    );
    sb.run(&[]);
    let a = sb.run(&["--project", "ATLAS"]);
    // The number comes from the pipeline, whatever the project.
    assert_eq!(a["number"], "TOY-DRAFT-2");
    let atlas = sb.runs(&["--project", "ATLAS"]);
    assert_eq!(atlas.len(), 1);
    assert_eq!(atlas[0]["number"], "TOY-DRAFT-2");
    assert_eq!(atlas[0]["project"], "ATLAS");
    let projects = sb.ok(&["projects"]);
    assert_eq!(projects, "ATLAS  Tumour atlas  1 run\n");
}

#[test]
fn an_unknown_project_starts_nothing() {
    let sb = Sandbox::new();
    let err = sb.refused(&["run", "spec.json", "--project", "NOPE"]);
    assert!(err.contains("no project NOPE"), "{err}");
    assert!(sb.runs(&[]).is_empty());
}

#[test]
fn a_title_change_is_kept_in_the_runs_history() {
    let sb = Sandbox::new();
    sb.run(&["--title", "First try"]);
    assert_eq!(sb.runs(&[])[0]["title"], "First try");
    assert_eq!(
        sb.ok(&["runs", "title", "TOY-DRAFT-1", "Batch 3, GENCODE 46"]),
        "TOY-DRAFT-1 is now titled \"Batch 3, GENCODE 46\".\n"
    );
    assert_eq!(sb.runs(&[])[0]["title"], "Batch 3, GENCODE 46");
    let text = sb.ok(&["runs"]);
    assert!(
        text.trim_end().ends_with("\"Batch 3, GENCODE 46\""),
        "{text}"
    );
    sb.ok(&["runs", "title", "TOY-DRAFT-1", ""]);
    assert_eq!(sb.runs(&[])[0]["title"], Value::Null);
}

#[test]
fn every_command_accepts_a_run_number_or_its_long_code() {
    let sb = Sandbox::new();
    let a = sb.run(&[]);
    let id = a["run_id"].as_str().unwrap();
    for run in ["TOY-DRAFT-1", id] {
        sb.ok(&["status", "--run", run]);
        sb.ok(&["logs", "count", "--run", run]);
        sb.ok(&["watch", run]);
        sb.ok(&["plan", "spec.json", "--reuse-from", run]);
    }
    let b = sb.run(&["--reuse-from", "TOY-DRAFT-1"]);
    assert_eq!(b["number"], "TOY-DRAFT-2");
    let out = sb.ok(&["run", "spec.json", "--reuse-from", "TOY-DRAFT-2"]);
    assert!(out.contains("reusing from TOY-DRAFT-2"), "{out}");
    assert!(out.contains("reused from TOY-DRAFT-2"), "{out}");
    assert_eq!(
        sb.elrio(&["compare", "TOY-DRAFT-1", id]).status.code(),
        Some(0)
    );
    let err = sb.refused(&["status", "--run", "TOY-9"]);
    assert!(err.contains("no run TOY-9"), "{err}");
}

#[test]
fn a_runs_number_never_changes() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    let a = sb.run(&[]);
    // There is no command to renumber a run.
    sb.refused(&["runs", "renumber", "TOY-DRAFT-1", "TOY-DRAFT-9"]);
    let runs = sb.runs(&[]);
    assert_eq!(runs[0]["number"], "TOY-DRAFT-1");
    assert_eq!(runs[0]["run_id"], a["run_id"]);
    assert_eq!(sb.run(&[])["number"], "TOY-DRAFT-2");
}

#[test]
fn run_numbers_and_project_keys_can_be_typed_in_any_case() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Tumour atlas", "--key", "atlas"]);
    assert!(sb.ok(&["projects"]).contains("ATLAS  Tumour atlas"));
    let a = sb.run(&["--project", "Atlas"]);
    assert_eq!(a["number"], "TOY-DRAFT-1");
    let status: Value =
        serde_json::from_str(&sb.ok(&["--json", "status", "--run", "toy-draft-1"])).unwrap();
    assert_eq!(status["run_id"], a["run_id"]);
    assert_eq!(sb.runs(&["--project", "atlas"]).len(), 1);
    assert_eq!(
        sb.ok(&["runs", "title", "Toy-Draft-1", "Batch 3"]),
        "TOY-DRAFT-1 is now titled \"Batch 3\".\n"
    );
}

#[test]
fn a_run_can_be_filed_in_a_project_after_it_has_run() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    sb.ok(&["projects", "add", "Heart study", "--key", "HEART"]);
    sb.run(&[]);
    assert_eq!(sb.runs(&[])[0]["project"], Value::Null);
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--project", "atlas"]),
        "TOY-DRAFT-1 is now in project ATLAS, Tumour atlas.\n"
    );
    assert_eq!(sb.runs(&["--project", "ATLAS"]).len(), 1);
    assert_eq!(
        sb.ok(&["projects"]),
        "ATLAS  Tumour atlas  1 run\nHEART  Heart study   0 runs\n"
    );
    // Filed where it already is: nothing changes.
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--project", "ATLAS"]),
        "TOY-DRAFT-1 is already in project ATLAS, Tumour atlas.\n"
    );
    // Moved to another project.
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--project", "HEART"]),
        "TOY-DRAFT-1 is now in project HEART, Heart study.\n"
    );
    assert!(sb.runs(&["--project", "ATLAS"]).is_empty());
    assert_eq!(sb.runs(&[])[0]["project"], "HEART");
    // Taken out of it.
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--no-project"]),
        "TOY-DRAFT-1 is now in no project.\n"
    );
    assert_eq!(sb.runs(&[])[0]["project"], Value::Null);
    // An unknown project files nothing; one of the two choices is needed.
    let err = sb.refused(&["runs", "file", "TOY-DRAFT-1", "--project", "NOPE"]);
    assert!(err.contains("no project NOPE"), "{err}");
    sb.refused(&["runs", "file", "TOY-DRAFT-1"]);
    sb.refused(&[
        "runs",
        "file",
        "TOY-DRAFT-1",
        "--project",
        "ATLAS",
        "--no-project",
    ]);
    assert_eq!(sb.runs(&[])[0]["project"], Value::Null);
}

#[test]
fn a_runs_number_never_changes_when_it_is_filed() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    let a = sb.run(&[]);
    sb.ok(&["runs", "file", "TOY-DRAFT-1", "--project", "ATLAS"]);
    sb.ok(&["runs", "file", "TOY-DRAFT-1", "--no-project"]);
    let runs = sb.runs(&[]);
    assert_eq!(runs[0]["number"], "TOY-DRAFT-1");
    assert_eq!(runs[0]["run_id"], a["run_id"]);
    // Filed in a project, the next run still takes its pipeline's next number.
    assert_eq!(sb.run(&["--project", "ATLAS"])["number"], "TOY-DRAFT-2");
}
