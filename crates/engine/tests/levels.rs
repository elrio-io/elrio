//! Stage 1 of flexible workflows: steps that run once per several columns,
//! pairs and combinations (ARCHITECTURE.md §4.2).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_types::exec::{CancellationToken, NoImages};
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::resolve::{ResolveError, ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/levels")
}

fn copy_dir(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), dest.join(e.file_name())).unwrap();
        }
    }
}

struct Env {
    dir: tempfile::TempDir,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        copy_dir(&fixture(), dir.path());
        let ex = Arc::new(ProcessExecutor::new(format!(
            "{}:/bin:/usr/bin",
            testkit::toytool_path_var()
        )));
        let engine = Engine::open_local(&dir.path().join("store"), &db, ex, 4)
            .await
            .unwrap();
        common::join_catalogue(&engine).await;
        Self { dir, engine }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn spec(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.path("spec.json")).unwrap()).unwrap()
    }

    fn lock(&self, spec: &Value) -> Result<Lockfile, ResolveError> {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        resolve(
            &spec,
            ResolveOptions {
                spec_dir: self.dir.path(),
                images: &NoImages,
                normalisers: &[],
                remote: &core_types::exec::NoRemote,
            },
        )
        .map(common::named)
    }

    fn refused(&self, spec: &Value) -> String {
        self.lock(spec).unwrap_err().to_string()
    }

    async fn run(&self, spec: &Value) -> RunReport {
        let r = self
            .engine
            .run(&self.lock(spec).unwrap(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r.status, core_types::event::RunStatus::Succeeded, "{r:#?}");
        r
    }

    async fn reuse(&self, spec: &Value, from: RunReport) -> RunReport {
        let plan = core_types::reuse::ReusePlan {
            from_run: from.run_id,
            resume: false,
            select: core_types::reuse::Selection::All,
            proposed_by: core_types::reuse::Actor::Operator,
            approved_by: Some(core_types::reuse::Actor::Operator),
        };
        let r = self
            .engine
            .run_reusing(
                &self.lock(spec).unwrap(),
                Some(plan),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(r.status, core_types::event::RunStatus::Succeeded, "{r:#?}");
        r
    }

    fn write(&self, rel: &str, content: &str) {
        std::fs::write(self.path(rel), content).unwrap();
    }

    fn add_row(&self, row: &str) {
        let csv = std::fs::read_to_string(self.path("samples.csv")).unwrap() + row + "\n";
        self.write("samples.csv", &csv);
    }

    fn output(&self, r: &RunReport, step: &str) -> String {
        let d = r.steps[&step.parse().unwrap()].outputs[&"out".parse().unwrap()];
        let store = cas::LocalStore::open(self.path("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(r.run_id));
        std::fs::read_to_string(store.blob_path(&d)).unwrap()
    }
}

#[tokio::test]
async fn each_lane_is_aligned_on_its_own_then_each_samples_lanes_are_merged() {
    let env = Env::new().await;
    let r = env.run(&env.spec()).await;
    let executed = r.executed();
    let named = |base: &str| -> Vec<&str> {
        executed
            .iter()
            .copied()
            .filter(|s| s.starts_with(&format!("{base}[")))
            .collect()
    };
    assert_eq!(
        named("align"),
        [
            "align[N1,L1]",
            "align[N2,L1]",
            "align[T1,L1]",
            "align[T1,L2]",
            "align[T2,L1]"
        ]
    );
    assert_eq!(
        named("merge"),
        ["merge[N1]", "merge[N2]", "merge[T1]", "merge[T2]"]
    );
    assert_eq!(env.output(&r, "align[T1,L2]"), "T1 LANE 2\n");
    // Its lanes in order, though the samplesheet lists lane 2 first.
    assert_eq!(env.output(&r, "merge[T1]"), "T1 LANE 1\nT1 LANE 2\n");
    assert_eq!(env.output(&r, "merge[N1]"), "N1 LANE 1\n");
}

#[tokio::test]
async fn each_tumour_is_compared_with_the_same_patients_normal() {
    let env = Env::new().await;
    let r = env.run(&env.spec()).await;
    assert!(
        !r.executed().iter().any(|s| s.starts_with("call[N")),
        "normals are not called on their own"
    );
    assert_eq!(
        env.output(&r, "call[T1]"),
        "T1 LANE 1\nT1 LANE 2\nN1 LANE 1\n"
    );
    assert_eq!(env.output(&r, "call[T2]"), "T2 LANE 1\nN2 LANE 1\n");
}

#[tokio::test]
async fn a_tumour_whose_patient_has_no_normal_or_two_is_refused_naming_the_patient() {
    let env = Env::new().await;
    let csv = std::fs::read_to_string(env.path("samples.csv")).unwrap();

    let without_n2: String = csv
        .lines()
        .filter(|l| !l.contains(",N2,"))
        .map(|l| format!("{l}\n"))
        .collect();
    env.write("samples.csv", &without_n2);
    let err = env.refused(&env.spec());
    assert!(err.contains("call[T2]"), "{err}");
    assert!(err.contains("patient = P2"), "{err}");
    assert!(err.contains("no task of merge"), "{err}");

    env.write("samples.csv", &csv);
    env.add_row("P1,0,N3,L1,data/N1_L1.txt");
    let err = env.refused(&env.spec());
    assert!(err.contains("call[T1]"), "{err}");
    assert!(err.contains("patient = P1"), "{err}");
    assert!(err.contains("merge[N1], merge[N3]"), "{err}");
}

#[tokio::test]
async fn a_misspelt_status_is_refused_where_the_pipeline_says_what_it_accepts() {
    let env = Env::new().await;
    let plain = env.lock(&env.spec()).unwrap();
    let mut spec = env.spec();
    spec["tables"]["samples"]["accepts"] = json!({ "status": ["0", "1"] });
    // Not part of the plan: earlier runs can still be reused.
    assert_eq!(env.lock(&spec).unwrap().plan_hash, plain.plan_hash);

    let csv = std::fs::read_to_string(env.path("samples.csv")).unwrap();
    env.write("samples.csv", &csv.replace("P2,1,T2", "P2,tumour,T2"));
    let err = env.refused(&spec);
    assert!(err.contains("T2 has status \"tumour\" on line 6"), "{err}");
    assert!(err.contains("accepts only 0 or 1"), "{err}");

    // What a pipeline accepts must be about columns that hold values.
    env.write("samples.csv", &csv);
    for (accepts, why) in [
        (json!({ "reads": ["a"] }), "reads is a file column"),
        (json!({ "status": [] }), "status has no values"),
        (json!({ "stage": ["1"] }), "no column stage"),
    ] {
        spec["tables"]["samples"]["accepts"] = accepts;
        let err = env.refused(&spec);
        assert!(err.contains(why), "{err}");
    }
}

#[tokio::test]
async fn a_form_may_start_a_column_with_a_value_the_pipeline_accepts() {
    let env = Env::new().await;
    let plain = env.lock(&env.spec()).unwrap();
    let mut spec = env.spec();
    spec["tables"]["samples"]["accepts"] = json!({ "status": ["0", "1"] });
    spec["tables"]["samples"]["from_folder"] = json!("fastq");
    spec["tables"]["samples"]["prefill"] = json!({ "status": "1" });
    // Only the form uses it: earlier runs can still be reused.
    assert_eq!(env.lock(&spec).unwrap().plan_hash, plain.plan_hash);

    // A samplesheet's own empty cell is still refused.
    let csv = std::fs::read_to_string(env.path("samples.csv")).unwrap();
    env.write("samples.csv", &csv.replace("P2,1,T2", "P2,,T2"));
    let err = env.refused(&spec);
    assert!(err.contains("T2 has no status on line 6"), "{err}");

    // A misspelled column or value would leave the form without its start.
    env.write("samples.csv", &csv);
    for (prefill, why) in [
        (
            json!({ "status": "2" }),
            "prefill: status starts with \"2\", which accepts doesn't list",
        ),
        (
            json!({ "stauts": "1" }),
            "prefill: accepts doesn't list stauts",
        ),
    ] {
        spec["tables"]["samples"]["prefill"] = prefill;
        let err = env.refused(&spec);
        assert!(err.contains(why), "{err}");
    }
}

#[tokio::test]
async fn a_column_that_differs_between_a_samples_lanes_cannot_be_read_once_per_sample() {
    let env = Env::new().await;
    let mut spec = env.spec();
    spec["steps"]["merge"]["outputs"]["out"]["path"] = json!("{row.lane}.txt");
    let err = env.refused(&spec);
    assert!(err.contains("merge[T1]"), "{err}");
    assert!(err.contains("lane differs between the rows of T1"), "{err}");
    // A column with one value per task can be read: a lane's patient.
    let mut spec = env.spec();
    spec["steps"]["align"]["outputs"]["out"]["path"] = json!("{row.patient}_{row.lane}.txt");
    env.lock(&spec).unwrap();
}

#[tokio::test]
async fn each_tumour_is_called_once_per_region_and_its_regions_are_gathered() {
    let env = Env::new().await;
    let r = env.run(&env.spec()).await;
    let regions: Vec<&str> = r
        .executed()
        .into_iter()
        .filter(|s| s.starts_with("by_region["))
        .collect();
    assert_eq!(
        regions,
        [
            "by_region[T1,chr1]",
            "by_region[T1,chr2]",
            "by_region[T2,chr1]",
            "by_region[T2,chr2]"
        ]
    );
    assert_eq!(
        env.output(&r, "by_region[T2,chr2]"),
        "T2 LANE 1\nN2 LANE 1\nchr2\n"
    );
    assert_eq!(
        env.output(&r, "gather[T2]"),
        "T2 LANE 1\nN2 LANE 1\nchr1\nT2 LANE 1\nN2 LANE 1\nchr2\n"
    );
    // A column name in both tables is refused.
    std::fs::write(
        env.path("regions.csv"),
        "region,bed,lane\nchr1,data/chr1.txt,L1\n",
    )
    .unwrap();
    let err = env.refused(&env.spec());
    assert!(
        err.contains("lane is a column of both samples and regions"),
        "{err}"
    );
}

#[tokio::test]
async fn adding_a_lane_reruns_only_that_lane_and_what_follows() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    env.write("data/T2_L2.txt", "t2 lane 2\n");
    env.add_row("P2,1,T2,L2,data/T2_L2.txt");
    let r = env.reuse(&env.spec(), first).await;
    assert_eq!(
        r.executed(),
        [
            "align[T2,L2]",
            "by_region[T2,chr1]",
            "by_region[T2,chr2]",
            "call[T2]",
            "gather[T2]",
            "merge[T2]"
        ]
    );
}
