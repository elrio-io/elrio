//! One read model of runs (ARCHITECTURE.md §15).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use core_types::Digest;
use core_types::event::{Event, RunStatus};
use core_types::exec::{CancellationToken, NoImages};
use core_types::ids::RunId;
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::Engine;
use engine::view::{RunState, StepState, load_run};
use executor_local::ProcessExecutor;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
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

async fn engine(dir: &Path, db: &str) -> Engine {
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    common::open_local(&dir.join("store"), db, ex, 4)
        .await
        .unwrap()
}

#[tokio::test]
async fn fanned_out_steps_are_grouped_by_step_name() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    copy_dir(&fixture("fanout"), dir.path());
    let engine = engine(dir.path(), &db).await;
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(dir.path().join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
    .unwrap();
    let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, RunStatus::Succeeded);

    let view = load_run(&engine, report.run_id).await.unwrap().unwrap();
    assert_eq!(view.state, RunState::Succeeded);
    let mut groups: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    for s in view.steps.values() {
        groups
            .entry(s.group.clone())
            .or_default()
            .push(s.key.clone());
    }
    let some = |v: &[&str]| v.iter().map(|s| Some((*s).to_owned())).collect::<Vec<_>>();
    assert_eq!(groups["count"], some(&["alpha", "beta", "gamma"]));
    assert_eq!(groups["transform"], some(&["alpha", "beta", "gamma"]));
    assert_eq!(groups["report"], vec![None]);
    // In an order they can run in, unlike the alphabet's: report reads count.
    assert_eq!(view.order.last().map(String::as_str), Some("report"));
    assert_eq!(view.order.len(), groups.len());
    let count_alpha = &view.steps["count[alpha]"];
    assert_eq!(count_alpha.state, StepState::Committed);
    assert_eq!(count_alpha.attempts.len(), 1);
    assert!(count_alpha.manifest.is_some());
    assert_eq!(view.summary().steps.total, 11);
    assert_eq!(view.summary().steps.done, 11);
}

#[tokio::test]
async fn a_lost_runs_view_names_its_host() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let run = RunId::new();
    engine
        .log()
        .append(
            run,
            Event::RunStarted {
                plan_hash: Digest::of_blob(b"plan"),
                engine_version: "test".into(),
                executor: "process".into(),
                bindings: BTreeMap::new(),
                reuse: None,
                pipeline: None,
                samplesheets: Default::default(),
                started_by: None,
                approved_by: None,
                pipeline_version: None,
                results: Default::default(),
                settings: Default::default(),
                left_out: Default::default(),
            },
        )
        .await
        .unwrap();
    engine
        .log()
        .append(
            run,
            Event::RunLost {
                host: "orchestrator-1".into(),
                last_seen_ms: 1_000,
            },
        )
        .await
        .unwrap();
    let view = load_run(&engine, run).await.unwrap().unwrap();
    assert_eq!(view.state, RunState::Lost);
    assert_eq!(view.host.as_deref(), Some("orchestrator-1"));
    assert_eq!(view.lost.unwrap().last_seen_ms, 1_000);
    assert!(load_run(&engine, RunId::new()).await.unwrap().is_none());
}

fn started() -> Event {
    Event::RunStarted {
        plan_hash: Digest::of_blob(b"plan"),
        engine_version: "test".into(),
        executor: "process".into(),
        bindings: BTreeMap::new(),
        reuse: None,
        pipeline: None,
        samplesheets: Default::default(),
        started_by: None,
        approved_by: None,
        pipeline_version: None,
        results: Default::default(),
        settings: Default::default(),
        left_out: Default::default(),
    }
}

#[tokio::test]
async fn runs_are_listed_newest_first_with_their_status() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let log = engine.log();
    let first = RunId::new();
    log.append(first, started()).await.unwrap();
    log.append(
        first,
        Event::RunFinished {
            status: RunStatus::Succeeded,
            reason: None,
        },
    )
    .await
    .unwrap();
    let second = RunId::new();
    let step: core_types::StepId = "count".parse().unwrap();
    let task_hash = Digest::of_blob(b"count");
    let attempt = core_types::ids::AttemptId::new();
    log.append(second, started()).await.unwrap();
    for e in [
        Event::TaskReady {
            step: step.clone(),
            task_hash,
        },
        Event::TaskStarted {
            step: step.clone(),
            task_hash,
            attempt,
        },
        Event::TaskFailed {
            step: step.clone(),
            task_hash,
            attempt: Some(attempt),
            reason: core_types::event::FailureReason::Exited {
                code: 3,
                last_error: None,
            },
        },
        Event::RunFinished {
            status: RunStatus::Failed,
            reason: None,
        },
    ] {
        log.append(second, e).await.unwrap();
    }

    let runs = engine::view::list_runs(&engine, None, 50, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        runs.iter().map(|r| r.run_id).collect::<Vec<_>>(),
        [second, first]
    );
    assert_eq!(runs[0].state, RunState::Failed);
    assert_eq!(runs[0].steps.failed, 1);
    assert_eq!(runs[0].steps.total, 1);
    assert_eq!(runs[1].state, RunState::Succeeded);
    // A page that starts after the newest run.
    let older = engine::view::list_runs(&engine, Some(second), 50, &Default::default())
        .await
        .unwrap();
    assert_eq!(older.iter().map(|r| r.run_id).collect::<Vec<_>>(), [first]);
    assert_eq!(
        engine::view::list_runs(&engine, None, 1, &Default::default())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_run_whose_orchestrator_died_is_listed_as_lost() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let run = RunId::new();
    engine.log().append(run, started()).await.unwrap();
    engine.log().run_alive(run, "orchestrator-1").await.unwrap();
    let runs = engine::view::list_runs(&engine, None, 50, &Default::default())
        .await
        .unwrap();
    assert_eq!(runs[0].state, RunState::Running, "seen just now");
    // ... then its orchestrator stops, and more than a minute passes.
    testkit::long_running_pg();
    let (client, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
        .execute(
            "UPDATE elrio_runs SET last_seen = now() - interval '10 minutes' WHERE run_id = $1",
            &[&run.to_string()],
        )
        .await
        .unwrap();
    let runs = engine::view::list_runs(&engine, None, 50, &Default::default())
        .await
        .unwrap();
    assert_eq!(runs[0].state, RunState::Lost);
}

#[tokio::test]
async fn a_finished_attempt_keeps_its_usage_and_logs() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    copy_dir(&fixture("toy"), dir.path());
    let engine = engine(dir.path(), &db).await;
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(dir.path().join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
    .unwrap();
    let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
    let view = load_run(&engine, report.run_id).await.unwrap().unwrap();
    for (name, step) in &view.steps {
        let a = step.current().unwrap();
        assert!(a.usage.is_some(), "{name} has its final usage");
        assert!(a.readings.is_some(), "{name} has its saved readings");
        assert_eq!(a.logs_complete, Some(true), "{name}");
        assert!(step.ended_ms.is_some());
    }
}

/// A history written before reuse was chosen: its automatic cache hits still
/// read as reused, with no source run.
#[test]
fn an_old_cache_hit_still_reads_as_reused() {
    let run = RunId::new();
    let mut fold = engine::view::RunFold::new(run);
    let step: core_types::StepId = "repeat".parse().unwrap();
    let task_hash = Digest::of_blob(b"t");
    for (seq, event) in [
        started(),
        Event::TaskReady {
            step: step.clone(),
            task_hash,
        },
        Event::TaskCacheHit {
            step,
            task_hash,
            manifest: Digest::of_blob(b"m"),
        },
    ]
    .into_iter()
    .enumerate()
    {
        fold.apply(&core_types::event::LoggedEvent {
            seq: seq as i64 + 1,
            run_id: run,
            ts_ms: 0,
            event,
        })
        .unwrap();
    }
    let view = fold.into_view();
    let repeat = &view.steps["repeat"];
    assert_eq!(repeat.state, StepState::Reused);
    assert_eq!(repeat.state.label(), "reused");
    assert_eq!(repeat.reused_from, None);
    assert_eq!(view.summary().steps.reused, 1);
}

#[tokio::test]
async fn a_run_is_never_shown_as_lost_while_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    copy_dir(&fixture("fanout"), dir.path());
    let engine = engine(dir.path(), &db).await;
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(dir.path().join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
    .unwrap();
    // A page polling the run from the moment it appears must never see
    // it lost: it has only just started.
    for _ in 0..10 {
        let run_id = RunId::new();
        let start = engine::run::Start {
            run_id: Some(run_id),
            title: Some("watched as it starts".into()),
            ..Default::default()
        };
        let running = engine.run_started(&lock, None, CancellationToken::new(), start);
        let watch = async {
            loop {
                if let Some(v) = load_run(&engine, run_id).await.unwrap() {
                    assert_ne!(v.state, RunState::Lost, "{v:?}");
                    if v.status.is_some() {
                        return;
                    }
                }
                tokio::task::yield_now().await;
            }
        };
        let (report, ()) = tokio::join!(running, watch);
        assert_eq!(report.unwrap().status, RunStatus::Succeeded);
    }
}

#[tokio::test]
async fn runs_are_counted_and_listed_by_where_they_stand_beyond_the_first_page() {
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let engine = engine(dir.path(), &db).await;
    let log = engine.log();
    let ended = async |status: RunStatus| {
        let run = RunId::new();
        log.append(run, started()).await.unwrap();
        let reason = None;
        log.append(run, Event::RunFinished { status, reason })
            .await
            .unwrap();
        run
    };
    // Oldest first: a failure that newer runs push off a page of two.
    let failed = ended(RunStatus::Failed).await;
    let stopped = ended(RunStatus::Cancelled).await;
    let lost = RunId::new();
    log.append(lost, started()).await.unwrap();
    let (host, last_seen_ms) = ("orchestrator-1".into(), 1_000);
    log.append(lost, Event::RunLost { host, last_seen_ms })
        .await
        .unwrap();
    // Silent, and not yet recorded as lost.
    testkit::long_running_pg();
    let silent = RunId::new();
    log.append(silent, started()).await.unwrap();
    let going = RunId::new();
    log.append(going, started()).await.unwrap();
    log.run_alive(going, "orchestrator-1").await.unwrap();
    ended(RunStatus::Succeeded).await;
    ended(RunStatus::Succeeded).await;

    let counts = engine::view::count_runs(&engine, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        counts,
        engine::view::RunCounts {
            total: 7,
            running: 1,
            succeeded: 2,
            failed: 1,
            cancelled: 1,
            lost: 2,
            ..counts.clone()
        }
    );
    for (state, want) in [
        (RunState::Failed, vec![failed]),
        (RunState::Cancelled, vec![stopped]),
        (RunState::Running, vec![going]),
        (RunState::Lost, vec![silent, lost]),
    ] {
        let filter = engine::view::RunFilter {
            states: vec![state],
            ..Default::default()
        };
        let runs = engine::view::list_runs(&engine, None, 2, &filter)
            .await
            .unwrap();
        assert_eq!(runs.iter().map(|r| r.run_id).collect::<Vec<_>>(), want);
        // The list itself agrees about each one.
        assert!(runs.iter().all(|r| r.state == state), "{state:?}: {runs:?}");
    }
}
