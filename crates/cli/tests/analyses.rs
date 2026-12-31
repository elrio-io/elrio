//! Analyses, driven through the `elrio` binary (ARCHITECTURE.md §18).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    /// The toy spec, its pipeline `toy`, and the project ATLAS.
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
        sb.ok(&["pipelines", "new", "toy"]);
        sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
        sb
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

    fn refused(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(!out.status.success(), "{args:?} should be refused");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Runs `spec` with extra options; returns its report.
    fn run_spec(&self, spec: &str, extra: &[&str]) -> Value {
        let mut args = vec!["--json", "run", spec];
        args.extend_from_slice(extra);
        serde_json::from_str(&self.ok(&args)).unwrap()
    }

    fn run(&self, extra: &[&str]) -> Value {
        self.run_spec("spec.json", extra)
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

    fn analyses(&self) -> Vec<Value> {
        serde_json::from_str::<Value>(&self.ok(&["--json", "analyses"]))
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }
}

#[test]
fn an_analysis_is_added_renamed_and_listed() {
    let sb = Sandbox::new();
    assert_eq!(sb.ok(&["analyses"]), "No analyses yet.\n");
    assert_eq!(
        sb.ok(&[
            "analyses",
            "add",
            "Batch 3 quantification",
            "--project",
            "atlas"
        ]),
        "Added analysis 1, Batch 3 quantification, in project ATLAS.\n"
    );
    assert_eq!(
        sb.ok(&["analyses", "add", "Batch 3 quantification"]),
        "Added analysis 2, Batch 3 quantification.\n"
    );
    assert_eq!(
        sb.ok(&["analyses", "rename", "2", "Batch 3, second look"]),
        "Analysis 2 is now named Batch 3, second look.\n"
    );
    assert_eq!(
        sb.ok(&["analyses"]),
        "1  Batch 3 quantification  ATLAS  0 runs\n2  Batch 3, second look    –      0 runs\n"
    );
    let all = sb.analyses();
    assert_eq!(all[1]["number"], 2);
    assert_eq!(all[1]["project"], Value::Null);
    let err = sb.refused(&["analyses", "add", "Elsewhere", "--project", "NOPE"]);
    assert!(err.contains("no project NOPE"), "{err}");
    let err = sb.refused(&["analyses", "rename", "9", "Nothing"]);
    assert!(err.contains("no analysis 9"), "{err}");
}

#[test]
fn a_run_joins_and_leaves_an_analysis_after_it_has_run() {
    let sb = Sandbox::new();
    sb.ok(&["analyses", "add", "Batch 3 quantification"]);
    sb.ok(&["analyses", "add", "Batch 4 quantification"]);
    let a = sb.run(&[]);
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--analysis", "1"]),
        "TOY-DRAFT-1 is now in analysis 1, Batch 3 quantification, and so in no project.\n"
    );
    assert_eq!(sb.runs(&["--analysis", "1"]).len(), 1);
    assert_eq!(sb.runs(&[])[0]["analysis"], 1);
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--analysis", "1"]),
        "TOY-DRAFT-1 is already in analysis 1, Batch 3 quantification.\n"
    );
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--analysis", "2"]),
        "TOY-DRAFT-1 is now in analysis 2, Batch 4 quantification, and so in no project.\n"
    );
    assert!(sb.runs(&["--analysis", "1"]).is_empty());
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--no-analysis"]),
        "TOY-DRAFT-1 is now in no analysis.\n"
    );
    let runs = sb.runs(&[]);
    assert_eq!(runs[0]["analysis"], Value::Null);
    // The number never changes.
    assert_eq!(runs[0]["number"], "TOY-DRAFT-1");
    assert_eq!(runs[0]["run_id"], a["run_id"]);
    let err = sb.refused(&["runs", "file", "TOY-DRAFT-1", "--analysis", "9"]);
    assert!(err.contains("no analysis 9"), "{err}");
    sb.refused(&[
        "runs",
        "file",
        "TOY-DRAFT-1",
        "--analysis",
        "1",
        "--project",
        "ATLAS",
    ]);
}

#[test]
fn a_run_can_join_an_analysis_when_it_starts() {
    let sb = Sandbox::new();
    sb.ok(&[
        "analyses",
        "add",
        "Batch 3 quantification",
        "--project",
        "ATLAS",
    ]);
    let a = sb.run(&["--analysis", "1"]);
    assert_eq!(a["number"], "TOY-DRAFT-1");
    let runs = sb.runs(&[]);
    assert_eq!(runs[0]["analysis"], 1);
    assert_eq!(runs[0]["project"], "ATLAS");
    // A run's project comes from its analysis, so not both.
    sb.refused(&["run", "spec.json", "--analysis", "1", "--project", "ATLAS"]);
    let err = sb.refused(&["run", "spec.json", "--analysis", "9"]);
    assert!(err.contains("no analysis 9"), "{err}");
    assert_eq!(sb.runs(&[]).len(), 1);
}

#[test]
fn an_analysis_can_hold_runs_of_different_pipelines() {
    let sb = Sandbox::new();
    sb.ok(&["pipelines", "new", "salmon"]);
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(sb.dir.path().join("spec.json")).unwrap()).unwrap();
    spec["pipeline"] = "salmon".into();
    std::fs::write(sb.dir.path().join("salmon.json"), spec.to_string()).unwrap();
    sb.ok(&["analyses", "add", "Which quantifier"]);
    sb.run(&["--analysis", "1"]);
    sb.run_spec("salmon.json", &["--analysis", "1"]);
    let mut numbers: Vec<String> = sb
        .runs(&["--analysis", "1"])
        .iter()
        .map(|r| r["number"].as_str().unwrap().to_owned())
        .collect();
    numbers.sort();
    assert_eq!(numbers, ["SALMON-DRAFT-1", "TOY-DRAFT-1"]);
    assert_eq!(sb.analyses()[0]["runs"], 2);
}

#[test]
fn a_run_in_an_analysis_is_in_the_analysis_project() {
    let sb = Sandbox::new();
    sb.ok(&["projects", "add", "Heart study", "--key", "HEART"]);
    sb.ok(&[
        "analyses",
        "add",
        "Batch 3 quantification",
        "--project",
        "ATLAS",
    ]);
    sb.run(&["--project", "HEART"]);
    // Joining takes it to the analysis's project.
    assert_eq!(
        sb.ok(&["runs", "file", "TOY-DRAFT-1", "--analysis", "1"]),
        "TOY-DRAFT-1 is now in analysis 1, Batch 3 quantification, and so in project ATLAS.\n"
    );
    assert_eq!(sb.runs(&["--project", "ATLAS"]).len(), 1);
    // Its project cannot be changed on its own.
    let err = sb.refused(&["runs", "file", "TOY-DRAFT-1", "--project", "HEART"]);
    assert!(
        err.contains("TOY-DRAFT-1 is in analysis 1, which is in project ATLAS"),
        "{err}"
    );
    // Moving the analysis moves its runs.
    assert_eq!(
        sb.ok(&["analyses", "file", "1", "--project", "HEART"]),
        "Analysis 1 is now in project HEART, Heart study, with its 1 run.\n"
    );
    assert_eq!(sb.runs(&["--project", "HEART"]).len(), 1);
    assert!(sb.runs(&["--project", "ATLAS"]).is_empty());
    assert_eq!(
        sb.ok(&["projects"]),
        "ATLAS  Tumour atlas  0 runs\nHEART  Heart study   1 run\n"
    );
    // Out of the analysis and into another project at once.
    assert_eq!(
        sb.ok(&[
            "runs",
            "file",
            "TOY-DRAFT-1",
            "--no-analysis",
            "--project",
            "ATLAS"
        ]),
        "TOY-DRAFT-1 is now in no analysis.\nTOY-DRAFT-1 is now in project ATLAS, Tumour atlas.\n"
    );
    assert_eq!(sb.runs(&[])[0]["project"], "ATLAS");
}

#[test]
fn a_run_is_rejected_with_a_reason_or_without() {
    let sb = Sandbox::new();
    sb.ok(&["analyses", "add", "Batch 3 quantification"]);
    sb.run(&["--analysis", "1"]);
    for (extra, verdict) in [
        (&[][..], serde_json::json!({ "type": "rejected" })),
        (
            &["swapped samples"][..],
            serde_json::json!({ "type": "rejected", "reason": "swapped samples" }),
        ),
    ] {
        let args = [&["runs", "sign-off", "TOY-DRAFT-1", "--reject"][..], extra].concat();
        assert!(
            sb.ok(&args)
                .starts_with("TOY-DRAFT-1 is rejected in analysis 1")
        );
        assert_eq!(sb.runs(&[])[0]["verdict"]["verdict"], verdict);
    }
}
