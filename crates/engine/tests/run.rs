//! In-process engine tests with the process executor.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use core_types::event::{Event, RunStatus, SkipReason};
use core_types::exec::{CancellationToken, NoImages};
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::Engine;
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy")
}

struct Env {
    dir: tempfile::TempDir,
    db: String,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::copy(
            fixture_dir().join("data/words.txt"),
            dir.path().join("data/words.txt"),
        )
        .unwrap();
        let ex = Arc::new(ProcessExecutor::new(format!(
            "{}:/bin:/usr/bin",
            testkit::toytool_path_var()
        )));
        let engine = common::open_local(&dir.path().join("store"), &db, ex, 4)
            .await
            .unwrap();
        Self { dir, db, engine }
    }

    fn spec(&self) -> Value {
        serde_json::from_slice(&std::fs::read(fixture_dir().join("spec.json")).unwrap()).unwrap()
    }

    fn lock(&self, spec: &Value) -> Lockfile {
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
        .unwrap()
    }

    async fn run(&self, spec: &Value) -> engine::run::RunReport {
        self.engine
            .run(&self.lock(spec), CancellationToken::new())
            .await
            .unwrap()
    }

    /// A result's file, read from the run's own area of the store.
    fn read_output(&self, report: &engine::run::RunReport, step: &str, output: &str) -> String {
        let d = report.steps[&step.parse().unwrap()].outputs[&output.parse().unwrap()];
        std::fs::read_to_string(self.blob_file(report.run_id, &d)).unwrap()
    }

    fn blob_file(&self, run: core_types::ids::RunId, d: &core_types::Digest) -> PathBuf {
        cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(run))
            .blob_path(d)
    }

    /// Results the run committed (`OutputsCommitted`, the commit point).
    async fn committed(&self, run: core_types::ids::RunId) -> usize {
        self.engine
            .log()
            .run_events(run)
            .await
            .unwrap()
            .iter()
            .filter(|e| matches!(e.event, Event::OutputsCommitted { .. }))
            .count()
    }
}

#[tokio::test]
async fn a_second_run_of_the_same_plan_runs_every_step() {
    let env = Env::new().await;
    let spec = env.spec();
    let first = env.run(&spec).await;
    assert_eq!(first.status, RunStatus::Succeeded);
    assert_eq!(first.executed(), ["count", "repeat", "transform"]);
    assert_eq!(env.read_output(&first, "count", "out"), "6 9 51\n");
    assert_eq!(
        env.read_output(&first, "transform", "out"),
        "ALPHA BETA\nGAMMA\n".repeat(3)
    );

    let second = env.run(&spec).await;
    assert_eq!(second.status, RunStatus::Succeeded);
    assert_eq!(second.executed(), ["count", "repeat", "transform"]);
    assert!(second.steps.values().all(|s| s.state == "committed"));
    // The same bytes, and each run holds its own copy of them.
    let count = "count".parse().unwrap();
    assert_eq!(second.steps[&count].manifest, first.steps[&count].manifest);
    let d = second.steps[&count].outputs[&"out".parse().unwrap()];
    assert!(env.blob_file(first.run_id, &d).exists());
    assert!(env.blob_file(second.run_id, &d).exists());
    assert_eq!(env.committed(second.run_id).await, 3);
}

#[tokio::test]
async fn failed_task_commits_nothing_and_skips_downstream() {
    let env = Env::new().await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["command"] = json!({"argv": ["toytool", "fail", "3"]});
    spec["steps"]["transform"]["params"] = json!({});
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.steps[&"transform".parse().unwrap()].state, "failed");
    assert_eq!(r.steps[&"count".parse().unwrap()].state, "skipped");
    assert_eq!(env.committed(r.run_id).await, 1, "only `repeat` committed");

    let events = env.engine.log().run_events(r.run_id).await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.event,
        Event::TaskSkipped { reason: SkipReason::UpstreamFailed { upstream }, .. } if upstream.as_str() == "transform"
    )));
}

#[tokio::test]
async fn missing_output_fails_the_task() {
    let env = Env::new().await;
    let mut spec = env.spec();
    spec["steps"]["count"]["command"] =
        json!({"argv": ["toytool", "count", "{inputs.src}", "out/elsewhere.txt"]});
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.steps[&"count".parse().unwrap()].state, "failed");
    assert_eq!(env.committed(r.run_id).await, 2);
}

#[tokio::test]
async fn source_changed_after_planning_is_rejected() {
    let env = Env::new().await;
    let lock = env.lock(&env.spec());
    std::fs::write(env.dir.path().join("data/words.txt"), "tampered\n").unwrap();
    let r = env
        .engine
        .run(&lock, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, RunStatus::Failed);
    assert!(r.executed().is_empty(), "nothing ran on the changed file");
    let failed: Vec<_> = r.failed_inputs.values().collect();
    assert!(
        matches!(
            failed[..],
            [core_types::event::SourceFailure::Changed { .. }]
        ),
        "{failed:?}"
    );
}

/// Two runs at the same time of a step whose bytes differ every time.
#[tokio::test]
async fn different_bytes_in_runs_at_once_stay_with_their_run() {
    let env = Env::new().await;
    let other = common::open_local(
        &env.dir.path().join("store"),
        &env.db,
        Arc::new(ProcessExecutor::new(format!(
            "{}:/bin:/usr/bin",
            testkit::toytool_path_var()
        ))),
        4,
    )
    .await
    .unwrap();
    let spec = json!({
        "scheme": 1,
        "steps": {
            "stamp": {
                "env": {"process": {}},
                "command": {"script": "sleep 1; toytool nondet {outputs.out}"},
                "outputs": {"out": {"path": "stamp.txt"}}
            },
            "copy": {
                "env": {"process": {}},
                "command": {"argv": ["toytool", "concat", "{outputs.out}", "{inputs.src}"]},
                "inputs": {"src": {"from": "steps.stamp.outputs.out"}},
                "outputs": {"out": {"path": "copy.txt"}}
            }
        }
    });
    let lock = env.lock(&spec);
    let (a, b) = tokio::join!(
        env.engine.run(&lock, CancellationToken::new()),
        other.run(&lock, CancellationToken::new())
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let (stamp, copy) = ("stamp".parse().unwrap(), "copy".parse().unwrap());
    let out = "out".parse().unwrap();
    assert_ne!(
        a.steps[&stamp].manifest, b.steps[&stamp].manifest,
        "each run keeps its own bytes"
    );
    // The step after it reads its own run's bytes.
    assert_eq!(
        env.read_output(&a, "copy", "out"),
        env.read_output(&a, "stamp", "out")
    );
    assert_eq!(
        env.read_output(&b, "copy", "out"),
        env.read_output(&b, "stamp", "out")
    );
    assert_ne!(a.steps[&copy].outputs[&out], b.steps[&copy].outputs[&out]);

    let events: Vec<Event> = env
        .engine
        .log()
        .all_events()
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let count = |kind: &str| events.iter().filter(|e| e.kind() == kind).count();
    assert_eq!(count("outputs_committed"), 4, "each run commits its own");
    assert_eq!(count("determinism_violation"), 0);
    assert_eq!(count("commit_deduplicated"), 0);
}

#[tokio::test]
async fn failure_reports_reason_and_stderr() {
    let env = Env::new().await;
    let spec = json!({
        "scheme": 1,
        "steps": {"boom": {
            "env": {"process": {}},
            "command": {"script": "echo 'something went wrong' >&2; exit 4"},
            "outputs": {"out": {"path": "x"}}
        }}
    });
    let r = env.run(&spec).await;
    let f = r.steps[&"boom".parse().unwrap()]
        .failure
        .clone()
        .expect("failure recorded");
    assert_eq!(
        f.reason,
        core_types::event::FailureReason::Exited {
            code: 4,
            last_error: None,
        }
    );
    assert_eq!(f.stderr_tail.as_deref(), Some("something went wrong\n"));
    assert!(
        std::path::Path::new(&f.scratch.unwrap())
            .join("stderr.log")
            .exists()
    );
}

#[tokio::test]
async fn an_output_is_only_ever_a_file_of_its_own_step() {
    let env = Env::new().await;
    let elsewhere = env.dir.path().join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("sub")).unwrap();
    std::fs::write(elsewhere.join("notes.txt"), "not the step's\n").unwrap();
    std::fs::write(elsewhere.join("sub/notes.txt"), "not the step's\n").unwrap();
    let step = |script: String, path: &str, kind: &str| {
        json!({
            "env": { "process": {} },
            "command": { "script": script },
            "outputs": { "out": { "path": path, "kind": kind } }
        })
    };
    let away = elsewhere.display();
    let to_there = format!("rm -rf out/d; ln -s {away} out/d");
    let spec = json!({ "scheme": 1, "steps": {
        "file": step(to_there.clone(), "d/notes.txt", "file"),
        "folder": step(to_there.clone(), "d/sub", "dir"),
        "deeper": step(format!("rm -rf out/a/d; mkdir -p out/a; ln -s {away} out/a/d"), "a/d/sub/notes.txt", "file"),
        "itself": step(format!("ln -s {away}/notes.txt out/d"), "d", "file"),
        // A link to the step's own files still works.
        "own": step("rm -rf out/latest; mkdir out/one; echo mine > out/one/x; ln -s one out/latest".into(), "latest/x", "file"),
    } });
    let r = env.run(&spec).await;
    assert_eq!(env.read_output(&r, "own", "out"), "mine\n");
    for name in ["file", "folder", "deeper", "itself"] {
        let s = &r.steps[&name.parse().unwrap()];
        assert_eq!((s.state, s.outputs.len()), ("failed", 0), "{name}");
    }
    assert_eq!(env.committed(r.run_id).await, 1);
}
