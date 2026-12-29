//! Every attempt that runs records its usage in the history
//! (ARCHITECTURE.md §6.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::event::{Event, RunStatus};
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
        Self { dir, engine }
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
        .unwrap()
    }

    async fn run_with(
        &self,
        spec: &Value,
        cancel: CancellationToken,
    ) -> (engine::run::RunReport, Vec<Event>) {
        let report = self.engine.run(&self.lock(spec), cancel).await.unwrap();
        let events = self
            .engine
            .log()
            .run_events(report.run_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect();
        (report, events)
    }

    async fn run(&self, spec: &Value) -> (engine::run::RunReport, Vec<Event>) {
        self.run_with(spec, CancellationToken::new()).await
    }

    /// Runs `spec`, reusing every eligible step from `from`.
    async fn reuse(
        &self,
        spec: &Value,
        from: core_types::ids::RunId,
    ) -> (engine::run::RunReport, Vec<Event>) {
        let report = self
            .engine
            .run_reusing(
                &self.lock(spec),
                Some(testkit::reuse_from(from)),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let events = self
            .engine
            .log()
            .run_events(report.run_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect();
        (report, events)
    }
}

fn measured(events: &[Event]) -> Vec<&Event> {
    events
        .iter()
        .filter(|e| matches!(e, Event::AttemptMeasured { .. }))
        .collect()
}

/// The event that ends `attempt`'s run comes right after its usage.
fn assert_measured_before_its_end(events: &[Event], attempt: core_types::ids::AttemptId) {
    let at = events
        .iter()
        .position(|e| matches!(e, Event::AttemptMeasured { attempt: a, .. } if *a == attempt))
        .unwrap_or_else(|| panic!("no usage for {attempt}: {events:#?}"));
    assert!(
        matches!(
            events.get(at + 1),
            Some(
                Event::TaskSucceeded { .. }
                    | Event::TaskFailed { .. }
                    | Event::TaskCancelled { .. }
            )
        ),
        "usage must come just before the attempt's end: {events:#?}"
    );
}

#[tokio::test]
async fn every_attempt_that_runs_records_its_usage() {
    let env = Env::new().await;
    let mut spec = env.spec();
    spec["steps"]["repeat"]["resources"] = json!({"cpus": 2, "memory_mb": 512});
    // count fails, after the others succeed.
    spec["steps"]["count"]["command"] = json!({"argv": ["toytool", "fail", "3"]});
    let (report, events) = env.run(&spec).await;
    assert_eq!(report.status, RunStatus::Failed);

    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::TaskStarted { attempt, .. } => Some(*attempt),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 3);
    assert_eq!(measured(&events).len(), 3);
    for attempt in started {
        assert_measured_before_its_end(&events, attempt);
    }
    for e in measured(&events) {
        let Event::AttemptMeasured { step, usage, .. } = e else {
            unreachable!()
        };
        assert!(usage.complete);
        assert!(usage.cpu_usec.is_some(), "{usage:?}");
        assert!(usage.memory_peak_bytes.is_some(), "{usage:?}");
        assert!(usage.scratch_peak_bytes.is_some(), "{usage:?}");
        if step.as_str() == "repeat" {
            assert_eq!((usage.requested.cpus, usage.requested.memory_mb), (2, 512));
        }
    }
}

#[tokio::test]
async fn a_cancelled_attempt_records_its_usage() {
    let env = Env::new().await;
    let mut spec = env.spec();
    // Held until it is cancelled: the gate is never opened.
    let gate = testkit::Gate::new(env.dir.path());
    spec["steps"]["repeat"]["command"] = json!({"script": format!(
        "toytool say stderr started && toytool use --hold-until '{}' {{outputs.out}}",
        gate.path()
    )});
    spec["steps"]["repeat"]["params"] = json!({});
    let lock = env.lock(&spec);
    let cancel = CancellationToken::new();
    let run_id = core_types::ids::RunId::new();
    let start = engine::run::Start {
        run_id: Some(run_id),
        ..Default::default()
    };
    // Cancelled once the step has written its first line, however long a
    // busy machine takes to get there.
    let trigger = async {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "the step never wrote its line");
            let attempt = env
                .engine
                .log()
                .run_events(run_id)
                .await
                .unwrap()
                .into_iter()
                .find_map(|e| match e.event {
                    Event::TaskStarted { step, attempt, .. } if step.as_str() == "repeat" => {
                        Some(attempt)
                    }
                    _ => None,
                });
            if let Some(attempt) = attempt
                && env
                    .engine
                    .live()
                    .text_of(attempt)
                    .await
                    .unwrap()
                    .contains("started")
            {
                cancel.cancel();
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (report, ()) = tokio::join!(
        env.engine.run_started(&lock, None, cancel.clone(), start),
        trigger
    );
    let report = report.unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
    let events: Vec<Event> = env
        .engine
        .log()
        .run_events(run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    let Some(Event::TaskCancelled { attempt, .. }) = events
        .iter()
        .find(|e| matches!(e, Event::TaskCancelled { .. }))
    else {
        panic!("no cancellation: {events:#?}")
    };
    assert_measured_before_its_end(&events, *attempt);
    let Some(Event::AttemptMeasured { usage, .. }) = measured(&events).first().copied() else {
        unreachable!()
    };
    assert!(usage.wall_ms > 0, "{usage:?}");
}

#[tokio::test]
async fn a_cache_hit_records_no_usage() {
    let env = Env::new().await;
    let spec = env.spec();
    let (first_run, first) = env.run(&spec).await;
    assert_eq!(measured(&first).len(), 3);
    let (second, events) = env.reuse(&spec, first_run.run_id).await;
    assert!(second.executed().is_empty());
    assert!(measured(&events).is_empty(), "{events:#?}");
}

#[tokio::test]
async fn usage_appears_in_the_historys_json() {
    let env = Env::new().await;
    let (_, events) = env.run(&env.spec()).await;
    let json = serde_json::to_value(measured(&events)).unwrap();
    let entries = json.as_array().unwrap();
    assert_eq!(entries.len(), 3);
    for entry in entries {
        assert_eq!(entry["type"], "attempt_measured");
        let usage = &entry["usage"];
        assert!(usage["wall_ms"].is_u64(), "{usage}");
        for figure in ["cpu_usec", "memory_peak_bytes", "scratch_peak_bytes"] {
            assert!(usage[figure]["value"].is_u64(), "{figure}: {usage}");
            assert!(usage[figure]["accuracy"].is_string(), "{figure}: {usage}");
        }
    }
}

#[tokio::test]
async fn a_rerun_is_a_cache_hit_whatever_its_usage() {
    let env = Env::new().await;
    let spec = env.spec();
    let lock = env.lock(&spec);
    let (first, first_events) = env.run(&spec).await;
    assert_eq!(measured(&first_events).len(), 3);
    let (second, _) = env.reuse(&spec, first.run_id).await;
    assert_eq!(env.lock(&spec).plan_hash, lock.plan_hash);
    assert!(second.executed().is_empty());
    for (step, s) in &second.steps {
        assert_eq!(s.state, "reused");
        assert_eq!(s.manifest, first.steps[step].manifest);
    }
}
