//! Decisions as recorded outputs (ARCHITECTURE.md §11).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use core_types::event::{Event, RunStatus, SkipReason};
use core_types::exec::{CancellationToken, NoImages};
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use engine::task::{TaskState, apply, event_step};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

fn spec(threshold: i64) -> Value {
    // The branches must differ: identical tasks share one identity whatever
    // their step names, so the second would be a cache hit.
    let gated = |value: &str, mode: &str| {
        json!({
            "env": {"process": {}},
            "command": {"argv": ["toytool", "case", mode, "{inputs.src}", "{outputs.out}"]},
            "inputs": {"src": {"from": "inputs.data"}},
            "outputs": {"out": {"path": "out.txt"}},
            "when": {"decision": "choose", "equals": value}
        })
    };
    json!({
        "scheme": 1,
        "inputs": {"data": {"path": "data.txt"}},
        "steps": {
            "choose": {
                "kind": "decision",
                "env": {"process": {}},
                "command": {"argv": ["toytool", "decide", "{inputs.src}", "{params.threshold}", "{outputs.decision}"]},
                "inputs": {"src": {"from": "inputs.data"}},
                "params": {"threshold": threshold},
                "outputs": {"decision": {"path": "decision.json"}}
            },
            "big": gated("big", "upper"),
            "small": gated("small", "lower"),
            "after_small": {
                "env": {"process": {}},
                "command": {"argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"]},
                "inputs": {"src": {"from": "steps.small.outputs.out"}},
                "outputs": {"out": {"path": "n.txt"}}
            }
        }
    })
}

struct Env {
    dir: tempfile::TempDir,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        std::fs::write(dir.path().join("data.txt"), "seventeen bytes!\n").unwrap();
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

    async fn run(&self, v: Value) -> RunReport {
        self.run_reusing(v, None).await
    }

    async fn run_reusing(
        &self,
        v: Value,
        reuse: Option<core_types::reuse::ReusePlan>,
    ) -> RunReport {
        let spec: Spec = serde_json::from_value(v).unwrap();
        let lock = common::named(
            resolve(
                &spec,
                ResolveOptions {
                    spec_dir: self.dir.path(),
                    images: &NoImages,
                    normalisers: &[],
                    remote: &core_types::exec::NoRemote,
                },
            )
            .unwrap(),
        );
        let report = self
            .engine
            .run_reusing(&lock, reuse, CancellationToken::new())
            .await
            .unwrap();
        self.assert_replays(&report).await;
        report
    }

    /// Every event of the run is a legal transition under `apply`.
    async fn assert_replays(&self, report: &RunReport) {
        let mut states: BTreeMap<String, TaskState> = BTreeMap::new();
        for e in self.engine.log().run_events(report.run_id).await.unwrap() {
            if let Some(step) = event_step(&e.event) {
                let s = states.entry(step.to_string()).or_insert(TaskState::Pending);
                *s = apply(s, &e.event).unwrap();
            }
        }
        assert!(states.values().all(TaskState::is_terminal));
    }

    async fn events(&self, report: &RunReport) -> Vec<Event> {
        self.engine
            .log()
            .run_events(report.run_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect()
    }
}

fn state<'a>(r: &'a RunReport, step: &str) -> &'a str {
    r.steps[&step.parse().unwrap()].state
}

#[tokio::test]
async fn decision_selects_branch_and_records_the_value() {
    let env = Env::new().await;
    let r = env.run(spec(5)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(
        r.steps[&"choose".parse().unwrap()].decision.as_deref(),
        Some("big")
    );
    assert_eq!(state(&r, "big"), "committed");
    assert_eq!(state(&r, "small"), "skipped");
    assert_eq!(state(&r, "after_small"), "skipped");
    let events = env.events(&r).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::DecisionRecorded { value, .. } if value == "big"))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TaskSkipped { reason: SkipReason::DecisionGate { recorded, .. }, .. } if recorded == "big"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::TaskSkipped { reason: SkipReason::UpstreamSkipped { upstream }, .. } if upstream.as_str() == "small"
    )));

    // A different input to the decision flips the branch.
    let flipped = env.run(spec(100)).await;
    assert_eq!(
        flipped.steps[&"choose".parse().unwrap()]
            .decision
            .as_deref(),
        Some("small")
    );
    assert_eq!(state(&flipped, "big"), "skipped");
    assert_eq!(flipped.executed(), ["after_small", "choose", "small"]);
}

#[tokio::test]
async fn invalid_decision_record_fails_without_committing() {
    let env = Env::new().await;
    let mut v = spec(5);
    v["steps"]["choose"]["command"] =
        json!({"argv": ["toytool", "count", "{inputs.src}", "{outputs.decision}"]});
    v["steps"]["choose"]["params"] = json!({});
    let r = env.run(v).await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(state(&r, "choose"), "failed");
    assert_eq!(state(&r, "big"), "skipped");
    assert!(
        !env.events(&r)
            .await
            .iter()
            .any(|e| matches!(e, Event::OutputsCommitted { .. }))
    );
}

#[tokio::test]
async fn a_new_run_decides_again() {
    let env = Env::new().await;
    env.run(spec(5)).await;
    let again = env.run(spec(5)).await;
    assert_eq!(state(&again, "choose"), "committed");
    assert!(
        again.executed().contains(&"choose"),
        "the decision step ran"
    );
    assert_eq!(
        again.steps[&"choose".parse().unwrap()].decision.as_deref(),
        Some("big")
    );
}

#[tokio::test]
async fn a_reused_decision_is_kept() {
    let env = Env::new().await;
    let first = env.run(spec(5)).await;
    let again = env
        .run_reusing(spec(5), Some(testkit::reuse_from(first.run_id)))
        .await;
    assert!(again.executed().is_empty());
    assert_eq!(state(&again, "choose"), "reused");
    assert_eq!(
        again.steps[&"choose".parse().unwrap()].decision.as_deref(),
        Some("big")
    );
    // The steps it gates follow the reused decision.
    assert_eq!(state(&again, "big"), "reused");
    assert_eq!(state(&again, "small"), "skipped");
    assert!(
        env.events(&again)
            .await
            .iter()
            .any(|e| matches!(e, Event::DecisionRecorded { value, .. } if value == "big"))
    );
}
