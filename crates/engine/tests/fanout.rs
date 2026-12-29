//! Fan-out acceptance criteria (ARCHITECTURE.md §4.2).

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
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fanout")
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

    async fn run(&self, spec: &Value) -> RunReport {
        let r = self
            .engine
            .run(&self.lock(spec).unwrap(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(r.status, core_types::event::RunStatus::Succeeded, "{r:#?}");
        r
    }

    /// Runs `spec` reusing every eligible step from `from`.
    async fn reuse(&self, spec: &Value, from: RunReport) -> RunReport {
        self.reuse_with(spec, from.run_id, core_types::reuse::Selection::All)
            .await
    }

    async fn reuse_with(
        &self,
        spec: &Value,
        from: core_types::ids::RunId,
        select: core_types::reuse::Selection,
    ) -> RunReport {
        let plan = core_types::reuse::ReusePlan {
            from_run: from,
            resume: false,
            select,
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

    fn output(&self, r: &RunReport, step: &str, out: &str) -> String {
        let d = r.steps[&step.parse().unwrap()].outputs[&out.parse().unwrap()];
        let store = cas::LocalStore::open(self.path("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(r.run_id));
        std::fs::read_to_string(store.blob_path(&d)).unwrap()
    }
}

const ALL: [&str; 11] = [
    "count[alpha]",
    "count[beta]",
    "count[gamma]",
    "merge[alpha]",
    "merge[beta]",
    "merge[gamma]",
    "prefix",
    "report",
    "transform[alpha]",
    "transform[beta]",
    "transform[gamma]",
];

#[tokio::test]
async fn expands_groups_variants_and_gathers() {
    let env = Env::new().await;
    let r = env.run(&env.spec()).await;
    assert_eq!(r.executed(), ALL);
    // alpha's two runs (non-adjacent rows) are concatenated in row order.
    assert_eq!(
        env.output(&r, "merge[alpha]", "out"),
        "alpha one\nalpha two\n"
    );
    // beta takes the `lower` variant; the others `upper`.
    assert_eq!(env.output(&r, "transform[beta]", "out"), "prefix:\nbeta\n");
    assert_eq!(
        env.output(&r, "transform[gamma]", "out"),
        "PREFIX:\nGAMMA\n"
    );
    // The gather sees every sample, sorted by key.
    assert_eq!(env.output(&r, "report", "out"), "3 5 28\n2 2 13\n2 2 14\n");
}

/// 1. Adding a sample and reusing from the earlier run runs only that
/// sample's instances, plus every gather.
#[tokio::test]
async fn criterion_1_adding_a_sample_runs_only_it_and_gathers() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    env.write("data/delta.txt", "delta\n");
    let csv =
        std::fs::read_to_string(env.path("samples.csv")).unwrap() + "delta,data/delta.txt,lower\n";
    env.write("samples.csv", &csv);
    let r = env.reuse(&env.spec(), first).await;
    assert_eq!(
        r.executed(),
        ["count[delta]", "merge[delta]", "report", "transform[delta]"]
    );
}

/// 2. Removing or reordering rows changes no identity except the gathers'.
#[tokio::test]
async fn criterion_2_reordering_is_free_and_removing_reruns_only_gathers() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let csv = std::fs::read_to_string(env.path("samples.csv")).unwrap();
    let mut lines: Vec<&str> = csv.lines().collect();
    let header = lines.remove(0);
    // Reverse the rows but keep alpha's two runs in their original relative order.
    let reordered = format!(
        "{header}\n{}\n{}\n{}\n{}\n",
        lines[3], lines[0], lines[1], lines[2]
    );
    env.write("samples.csv", &reordered);
    let lock = env.lock(&env.spec()).unwrap();
    assert_eq!(
        lock.plan_hash, first.plan_hash,
        "row order does not change the plan"
    );
    let again = env.reuse(&env.spec(), first.clone()).await;
    assert!(again.executed().is_empty());

    let without_gamma: String = csv
        .lines()
        .filter(|l| !l.starts_with("gamma"))
        .map(|l| format!("{l}\n"))
        .collect();
    env.write("samples.csv", &without_gamma);
    let r = env.reuse(&env.spec(), first).await;
    assert_eq!(r.executed(), ["report"]);
    assert_eq!(env.output(&r, "report", "out"), "3 5 28\n2 2 13\n");
}

/// 3. Changing a shared step reruns every instance downstream of it, and nothing else.
#[tokio::test]
async fn criterion_3_shared_step_change_reruns_downstream_instances() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    env.write("prefix.txt", "OTHER PREFIX:\n");
    let r = env.reuse(&env.spec(), first).await;
    let expected: Vec<&str> = ALL
        .iter()
        .copied()
        .filter(|s| !s.starts_with("merge"))
        .collect();
    assert_eq!(r.executed(), expected);
}

/// 4. Editing a samplesheet value reruns only that sample's affected instances.
#[tokio::test]
async fn criterion_4_per_sample_value_change_reruns_only_that_sample() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let csv = std::fs::read_to_string(env.path("samples.csv"))
        .unwrap()
        .replace("beta,data/beta.txt,lower", "beta,data/beta.txt,upper");
    env.write("samples.csv", &csv);
    let r = env.reuse(&env.spec(), first).await;
    // Upper- and lower-case text have the same counts, so count[beta]'s bytes
    // are unchanged and the report is reused (early cutoff).
    assert_eq!(r.executed(), ["count[beta]", "transform[beta]"]);
    assert_eq!(env.output(&r, "transform[beta]", "out"), "PREFIX:\nBETA\n");
}

/// 5. The plan hash does not depend on where the spec and samplesheet live.
#[tokio::test]
async fn criterion_5_plan_hash_is_location_independent_and_golden() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    copy_dir(&fixture(), a.path());
    copy_dir(&fixture(), &b.path().join("x/y"));
    let lock = |dir: &Path| {
        let spec: Spec =
            serde_json::from_slice(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
        resolve(
            &spec,
            ResolveOptions {
                spec_dir: dir,
                images: &NoImages,
                normalisers: &[],
                remote: &core_types::exec::NoRemote,
            },
        )
        .unwrap()
    };
    let (la, lb) = (lock(a.path()), lock(&b.path().join("x/y")));
    assert_eq!(la.plan_hash, lb.plan_hash);
    assert_ne!(la.bindings, lb.bindings);

    let golden_path = fixture().join("plan_hash.txt");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden_path, format!("{}\n", la.plan_hash)).unwrap();
    } else {
        let golden = std::fs::read_to_string(&golden_path).unwrap_or_default();
        assert_eq!(
            la.plan_hash.to_hex(),
            golden.trim(),
            "golden plan hash changed"
        );
    }
}

/// `--rerun` of one sample runs only that sample's instance; the steps after
/// it stay reused when its bytes come out the same.
#[tokio::test]
async fn rerun_one_sample_runs_only_it_and_what_follows() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let r = env
        .reuse_with(
            &env.spec(),
            first.run_id,
            core_types::reuse::Selection::Rerun(vec![core_types::reuse::StepSelector(
                "transform[beta]".into(),
            )]),
        )
        .await;
    assert_eq!(r.executed(), ["transform[beta]"]);
    assert_eq!(r.steps[&"count[beta]".parse().unwrap()].state, "reused");
    assert_eq!(
        r.steps[&"transform[alpha]".parse().unwrap()].state,
        "reused"
    );
}

/// A consumer of one file inside a directory output stays reusable when
/// other files in that directory change.
#[tokio::test]
async fn path_into_directory_output_gives_fine_grained_cutoff() {
    let env = Env::new().await;
    let spec = |salt: i64| {
        json!({
            "scheme": 1,
            "steps": {
                "make": {
                    "env": {"process": {}},
                    "command": {"script": "mkdir {outputs.d} && echo stable > {outputs.d}/keep.txt && toytool nondet {outputs.d}/stamp"},
                    "params": {"salt": salt},
                    "outputs": {"d": {"path": "d", "kind": "dir"}}
                },
                "use": {
                    "env": {"process": {}},
                    "command": {"argv": ["toytool", "case", "upper", "{inputs.f}", "{outputs.out}"]},
                    "inputs": {"f": {"from": "steps.make.outputs.d/keep.txt"}},
                    "outputs": {"out": {"path": "out.txt"}}
                }
            }
        })
    };
    let first = env.run(&spec(1)).await;
    assert_eq!(env.output(&first, "use", "out"), "STABLE\n");
    let r = env.reuse(&spec(2), first).await;
    assert_eq!(r.executed(), ["make"], "use only depends on keep.txt");

    let mut bad = spec(1);
    bad["steps"]["use"]["inputs"]["f"]["from"] = json!("steps.make.outputs.d/missing.txt");
    let report = env
        .engine
        .run(&env.lock(&bad).unwrap(), CancellationToken::new())
        .await;
    assert!(
        report.is_err(),
        "a missing path inside the output is an error"
    );
}

#[tokio::test]
async fn rejects_invalid_fan_out() {
    let env = Env::new().await;
    let check = |mutate: &dyn Fn(&mut Value), needle: &str| {
        let mut s = env.spec();
        mutate(&mut s);
        let err = env.lock(&s).unwrap_err().to_string();
        assert!(err.contains(needle), "expected {needle:?} in: {err}");
    };
    check(
        &|s| s["steps"]["report"]["inputs"]["counts"]["from"] = json!("steps.count.outputs.out"),
        "use steps.count[*]",
    );
    check(
        &|s| s["steps"]["prefix"]["inputs"]["p"]["from"] = json!("steps.report[*].outputs.out"),
        "does not fan out",
    );
    check(
        &|s| s["steps"]["report"]["inputs"]["counts"]["stage_as"] = json!("counts.txt"),
        "must contain {i} or {key}",
    );
    check(
        &|s| s["steps"]["prefix"]["outputs"]["out"]["path"] = json!("{row.mode}.txt"),
        "has no for_each",
    );
    check(
        &|s| {
            s["steps"]["transform"]["variants"]["cases"]
                .as_object_mut()
                .unwrap()
                .retain(|k, _| k == "upper")
        },
        "no variant for row.mode",
    );
    check(
        &|s| s["tables"]["samples"]["files"] = json!(["nope"]),
        "no file column nope",
    );
    check(
        &|s| s["steps"]["merge"]["for_each"] = json!("missing"),
        "unknown table missing",
    );

    std::fs::write(
        env.path("samples.csv"),
        "sample,reads,mode\nalpha,data/alpha_1.txt,upper\nalpha,data/alpha_2.txt,lower\n",
    )
    .unwrap();
    check(&|_| {}, "column mode differs between the rows of alpha");
    std::fs::write(
        env.path("samples.csv"),
        "sample,reads,mode\nalpha,https://example.org/a.txt,upper\n",
    )
    .unwrap();
    check(&|_| {}, "only local paths and s3:// URLs are supported");
}
