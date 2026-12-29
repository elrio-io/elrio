//! Reuse only when chosen (ARCHITECTURE.md §16): reuse plans, eligibility,
//! copying reused results in, approval for agents, and the preview.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use core_types::event::{Event, RunStatus};
use core_types::exec::{CancellationToken, NoImages};
use core_types::ids::RunId;
use core_types::plan::Lockfile;
use core_types::reuse::{Actor, ReusePlan, Selection, StepSelector};
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, EngineError, RunReport};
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
        .unwrap()
    }

    async fn run(&self, spec: &Value) -> RunReport {
        self.engine
            .run(&self.lock(spec), CancellationToken::new())
            .await
            .unwrap()
    }

    async fn try_reuse(&self, spec: &Value, plan: ReusePlan) -> Result<RunReport, EngineError> {
        self.engine
            .run_reusing(&self.lock(spec), Some(plan), CancellationToken::new())
            .await
    }

    async fn reuse(&self, spec: &Value, plan: ReusePlan) -> RunReport {
        self.try_reuse(spec, plan).await.unwrap()
    }

    async fn events(&self, run: RunId) -> Vec<Event> {
        self.engine
            .log()
            .run_events(run)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect()
    }

    fn blob_file(&self, run: RunId, d: &core_types::Digest) -> PathBuf {
        cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(run))
            .blob_path(d)
    }
}

/// A person's reuse plan, as `elrio run` makes one.
fn from(run: RunId, resume: bool, select: Selection) -> ReusePlan {
    ReusePlan {
        from_run: run,
        resume,
        select,
        proposed_by: Actor::Operator,
        approved_by: Some(Actor::Operator),
    }
}

fn reuse_from(run: RunId) -> ReusePlan {
    from(run, false, Selection::All)
}

fn resume(run: RunId) -> ReusePlan {
    from(run, true, Selection::All)
}

fn steps(names: &[&str]) -> Vec<StepSelector> {
    names.iter().map(|n| StepSelector((*n).into())).collect()
}

fn state(r: &RunReport, step: &str) -> &'static str {
    r.steps[&step.parse().unwrap()].state
}

fn reused_from(r: &RunReport, step: &str) -> Option<RunId> {
    r.steps[&step.parse().unwrap()].reused_from
}

/// The toy pipeline with `transform` failing.
fn failing(env: &Env) -> Value {
    let mut spec = env.spec();
    spec["steps"]["transform"]["command"] = json!({"argv": ["toytool", "fail", "3"]});
    spec["steps"]["transform"]["params"] = json!({});
    spec
}

#[tokio::test]
async fn resume_after_a_failure_reruns_only_the_failed_step_and_what_follows() {
    let env = Env::new().await;
    let failed = env.run(&failing(&env)).await;
    assert_eq!(failed.status, RunStatus::Failed);

    let r = env.reuse(&env.spec(), resume(failed.run_id)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_ne!(r.run_id, failed.run_id, "a resumed run is a new run");
    assert_eq!(reused_from(&r, "repeat"), Some(failed.run_id));
    assert_eq!(r.executed(), ["count", "transform"]);
}

#[tokio::test]
async fn resume_after_raising_a_steps_memory_reuses_every_finished_step() {
    let env = Env::new().await;
    let mut spec = env.spec();
    spec["steps"]["count"]["command"] = json!({"argv": ["toytool", "fail", "3"]});
    let failed = env.run(&spec).await;
    assert_eq!(state(&failed, "count"), "failed");

    // Fix the failing step, and raise every step's memory.
    let mut fixed = env.spec();
    for step in ["repeat", "transform", "count"] {
        fixed["steps"][step]["resources"] = json!({"cpus": 1, "memory_mb": 9999});
    }
    let r = env.reuse(&fixed, resume(failed.run_id)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(reused_from(&r, "repeat"), Some(failed.run_id));
    assert_eq!(reused_from(&r, "transform"), Some(failed.run_id));
    assert_eq!(r.executed(), ["count"]);
}

#[tokio::test]
async fn resume_refuses_a_run_that_succeeded() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let runs_before = env
        .engine
        .log()
        .run_ids(None, 10, None)
        .await
        .unwrap()
        .len();
    let err = env
        .try_reuse(&env.spec(), resume(first.run_id))
        .await
        .unwrap_err();
    let message = err.to_string();
    assert!(matches!(err, EngineError::Reuse(_)), "{message}");
    assert!(
        message.contains("succeeded") && message.contains("--reuse-from"),
        "{message}"
    );
    assert_eq!(
        env.engine
            .log()
            .run_ids(None, 10, None)
            .await
            .unwrap()
            .len(),
        runs_before,
        "no run starts"
    );
}

#[tokio::test]
async fn reuse_after_a_param_change_reruns_only_that_step_and_what_follows() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    let r = env.reuse(&spec, reuse_from(first.run_id)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(state(&r, "repeat"), "reused");
    assert_eq!(r.executed(), ["count", "transform"]);
}

#[tokio::test]
async fn reuse_from_a_run_of_another_pipeline() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    // Another pipeline, whose only step is `repeat` under another name.
    let mut spec = env.spec();
    let repeat = spec["steps"]["repeat"].clone();
    spec["steps"] = json!({ "again": repeat });
    let r = env.reuse(&spec, reuse_from(first.run_id)).await;
    assert_eq!(reused_from(&r, "again"), Some(first.run_id));
    assert!(r.executed().is_empty());
}

#[tokio::test]
async fn rerun_runs_a_step_that_nothing_changed() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let r = env
        .reuse(
            &env.spec(),
            from(first.run_id, false, Selection::Rerun(steps(&["transform"]))),
        )
        .await;
    assert_eq!(state(&r, "repeat"), "reused");
    assert_eq!(r.executed(), ["transform"]);
    // It gave the same bytes, so the step after it is still reused.
    assert_eq!(state(&r, "count"), "reused");
}

#[tokio::test]
async fn a_misspelt_rerun_step_is_refused() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let err = env
        .try_reuse(
            &env.spec(),
            from(first.run_id, false, Selection::Rerun(steps(&["transfrom"]))),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("transfrom"), "{err}");
    let only = env
        .try_reuse(
            &env.spec(),
            from(first.run_id, false, Selection::Only(steps(&["nope"]))),
        )
        .await
        .unwrap_err();
    assert!(
        only.to_string().contains("--reuse-only names nope"),
        "{only}"
    );
}

#[tokio::test]
async fn reuse_only_keeps_the_named_steps_and_runs_the_rest() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let r = env
        .reuse(
            &env.spec(),
            from(first.run_id, false, Selection::Only(steps(&["repeat"]))),
        )
        .await;
    assert_eq!(state(&r, "repeat"), "reused");
    assert_eq!(
        r.executed(),
        ["count", "transform"],
        "nothing changed, but they run"
    );
}

#[tokio::test]
async fn a_reuse_only_step_that_is_not_eligible_runs() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    let plan = from(
        first.run_id,
        false,
        Selection::Only(steps(&["repeat", "transform"])),
    );
    let preview = env
        .engine
        .preview(&env.lock(&spec), plan.clone())
        .await
        .unwrap();
    let t = preview
        .steps
        .iter()
        .find(|s| s.step.as_str() == "transform")
        .unwrap();
    assert!(!t.reused);
    assert!(
        t.reason.as_deref().unwrap().contains("param mode changed"),
        "{t:?}"
    );
    let r = env.reuse(&spec, plan).await;
    assert_eq!(state(&r, "repeat"), "reused");
    assert_eq!(r.executed(), ["count", "transform"]);
}

#[tokio::test]
async fn a_step_whose_files_are_missing_is_not_reused() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let d = first.steps[&"transform".parse().unwrap()].outputs[&"out".parse().unwrap()];
    std::fs::remove_file(env.blob_file(first.run_id, &d)).unwrap();

    let r = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(state(&r, "repeat"), "reused");
    assert!(r.executed().contains(&"transform"));
    let why = env
        .events(r.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::ReuseRefused { step, reason, .. } if step.as_str() == "transform" => {
                Some(reason)
            }
            _ => None,
        });
    assert!(why.unwrap().contains("can no longer be read"));
}

#[tokio::test]
async fn a_corrupted_file_is_not_reused() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let d = first.steps[&"transform".parse().unwrap()].outputs[&"out".parse().unwrap()];
    let path = env.blob_file(first.run_id, &d);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&path, "tampered\n").unwrap();

    let r = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    assert!(r.executed().contains(&"transform"));
    let why = env
        .events(r.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::ReuseRefused { step, reason, .. } if step.as_str() == "transform" => {
                Some(reason)
            }
            _ => None,
        });
    assert!(why.unwrap().contains("did not match"));
}

#[tokio::test]
async fn a_changed_step_that_gives_the_same_bytes_keeps_later_steps_reused() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    // delay_ms changes transform's fingerprint but not its output bytes.
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["delay_ms"] = json!(1);
    let r = env.reuse(&spec, reuse_from(first.run_id)).await;
    assert_eq!(r.executed(), ["transform"]);
    assert_eq!(reused_from(&r, "count"), Some(first.run_id));
}

#[tokio::test]
async fn a_reused_result_is_copied_into_the_new_run() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let r = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    // The new run stands on its own: delete the first run's files.
    std::fs::remove_dir_all(
        env.dir
            .path()
            .join("store")
            .join(cas::Scope::Run(first.run_id).dir()),
    )
    .unwrap();
    for step in ["repeat", "transform", "count"] {
        let s = &r.steps[&step.parse().unwrap()];
        assert!(env.blob_file(r.run_id, &s.manifest.unwrap()).exists());
        for d in s.outputs.values() {
            assert!(env.blob_file(r.run_id, d).exists(), "{step}");
        }
    }
    let count = "count".parse().unwrap();
    assert_eq!(r.steps[&count].outputs, first.steps[&count].outputs);
}

#[tokio::test]
async fn an_agents_plan_without_approval_is_refused() {
    let env = Env::new().await;
    let failed = env.run(&failing(&env)).await;
    let mut plan = resume(failed.run_id);
    plan.proposed_by = Actor::agent("triage");
    plan.approved_by = None;
    let err = env.try_reuse(&env.spec(), plan).await.unwrap_err();
    assert!(
        err.to_string().contains("needs a person's approval"),
        "{err}"
    );
}

#[tokio::test]
async fn an_approved_agents_plan_runs_and_names_both() {
    let env = Env::new().await;
    let failed = env.run(&failing(&env)).await;
    let mut plan = resume(failed.run_id);
    plan.proposed_by = Actor::agent("triage");
    plan.approved_by = Some(Actor::Operator);
    let r = env.reuse(&env.spec(), plan.clone()).await;
    assert_eq!(r.status, RunStatus::Succeeded);
    let recorded = env
        .events(r.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::RunStarted { reuse, .. } => reuse,
            _ => None,
        });
    assert_eq!(recorded, Some(plan));
}

#[tokio::test]
async fn a_persons_own_reuse_names_the_operator_as_both() {
    let env = Env::new().await;
    let failed = env.run(&failing(&env)).await;
    let r = env.reuse(&env.spec(), resume(failed.run_id)).await;
    let recorded = env
        .events(r.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::RunStarted { reuse, .. } => reuse,
            _ => None,
        })
        .unwrap();
    assert_eq!(recorded.proposed_by, Actor::Operator);
    assert_eq!(recorded.approved_by, Some(Actor::Operator));
}

#[tokio::test]
async fn the_preview_names_what_changed() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    let p = env
        .engine
        .preview(&env.lock(&spec), reuse_from(first.run_id))
        .await
        .unwrap();
    let get = |name: &str| p.steps.iter().find(|s| s.step.as_str() == name).unwrap();
    assert!(get("repeat").reused);
    assert!(!get("transform").reused);
    assert_eq!(
        get("transform").reason.as_deref(),
        Some("its param mode changed (upper → lower)")
    );
    assert_eq!(
        get("count").reason.as_deref(),
        Some("to run, unless transform's output comes out the same")
    );
    assert_eq!((p.reused, p.to_run), (1, 2));
    // It ran nothing.
    assert_eq!(
        env.engine
            .log()
            .run_ids(None, 10, None)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_memory_change_changes_nothing_in_the_preview() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["count"]["resources"] = json!({"cpus": 1, "memory_mb": 4096});
    let p = env
        .engine
        .preview(&env.lock(&spec), reuse_from(first.run_id))
        .await
        .unwrap();
    assert!(p.steps.iter().all(|s| s.reused), "{p:?}");
    let count = p.steps.iter().find(|s| s.step.as_str() == "count").unwrap();
    assert!(
        count
            .reason
            .as_deref()
            .unwrap()
            .contains("not part of any fingerprint"),
        "{count:?}"
    );
}

#[tokio::test]
async fn the_preview_matches_what_runs() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    let lock = env.lock(&spec);
    let p = env
        .engine
        .preview(&lock, reuse_from(first.run_id))
        .await
        .unwrap();
    let r = env
        .engine
        .run_reusing(
            &lock,
            Some(reuse_from(first.run_id)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    for s in &p.steps {
        if s.reused {
            assert_eq!(r.steps[&s.step].state, "reused", "{}", s.step);
        }
    }
}

#[tokio::test]
async fn a_process_mode_step_is_reused_on_the_same_machine() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let r = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    assert!(r.executed().is_empty(), "every process-mode step is reused");
}

#[tokio::test]
async fn a_process_mode_step_from_another_machine_runs() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    // As if the first run had been made on another machine.
    let client = engine::db::connect(&env.db).await.unwrap();
    client
        .execute(
            "UPDATE elrio_runs SET host = 'elsewhere' WHERE run_id = $1",
            &[&first.run_id.to_string()],
        )
        .await
        .unwrap();
    let p = env
        .engine
        .preview(&env.lock(&env.spec()), reuse_from(first.run_id))
        .await
        .unwrap();
    assert!(p.steps.iter().all(|s| !s.reused));
    assert!(
        p.steps[0]
            .reason
            .as_deref()
            .unwrap()
            .starts_with("process mode")
    );
    let r = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    assert_eq!(r.executed(), ["count", "repeat", "transform"]);
    let refused = env
        .events(r.run_id)
        .await
        .into_iter()
        .filter(|e| matches!(e, Event::ReuseRefused { reason, .. } if reason.starts_with("process mode")))
        .count();
    // Each step is refused once it is reached: those after repeat too, as
    // repeat's rerun gives the same bytes.
    assert_eq!(refused, 3);
}

#[tokio::test]
async fn a_crash_before_the_result_is_recorded_reruns_on_resume() {
    let env = Env::new().await;
    let failed = env.run(&failing(&env)).await;
    // As if transform had stored its files and the engine died before
    // recording them: its bytes are in the run's area, with no event.
    let good = env.run(&env.spec()).await;
    let t = &good.steps[&"transform".parse().unwrap()];
    let store = cas::LocalStore::open(env.dir.path().join("store")).unwrap();
    for d in t.outputs.values().chain(t.manifest.iter()) {
        cas::BlobStore::scoped(&store, cas::Scope::Run(failed.run_id))
            .copy_in(cas::Scope::Run(good.run_id), d)
            .await
            .unwrap();
    }
    let r = env.reuse(&env.spec(), resume(failed.run_id)).await;
    assert_eq!(
        r.executed(),
        ["count", "transform"],
        "unrecorded files are not a result"
    );
}

#[tokio::test]
async fn the_run_results_projection_matches_the_history() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let second = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    for r in [&first, &second] {
        let rows = env.engine.log().run_results(r.run_id).await.unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            let s = &r.steps[&row.step];
            assert_eq!(Some(row.manifest), s.manifest);
            assert_eq!(Some(row.task_hash), s.task_hash);
            assert_eq!(row.from_run, s.reused_from);
        }
    }
    assert!(
        env.engine
            .log()
            .run_results(second.run_id)
            .await
            .unwrap()
            .iter()
            .all(|r| r.from_run == Some(first.run_id))
    );
}

#[tokio::test]
async fn old_runs_are_backfilled_into_run_results() {
    let env = Env::new().await;
    let client = engine::db::connect(&env.db).await.unwrap();
    // A history written before the projection existed.
    let run = RunId::new();
    let committed = Event::OutputsCommitted {
        step: "count".parse().unwrap(),
        task_hash: core_types::Digest::of_blob(b"t"),
        manifest: core_types::Digest::of_blob(b"m"),
        blobs: vec![],
    };
    let hit = Event::TaskCacheHit {
        step: "repeat".parse().unwrap(),
        task_hash: core_types::Digest::of_blob(b"t2"),
        manifest: core_types::Digest::of_blob(b"m2"),
    };
    for e in [&committed, &hit] {
        client
            .execute(
                "INSERT INTO elrio_events (run_id, ts_ms, kind, payload) VALUES ($1, 0, $2, $3)",
                &[
                    &run.to_string(),
                    &e.kind(),
                    &serde_json::to_value(e).unwrap(),
                ],
            )
            .await
            .unwrap();
    }
    client
        .batch_execute(
            "DELETE FROM elrio_migrations; DROP TABLE elrio_schema_changes, elrio_version_images",
        )
        .await
        .unwrap();
    // Updating it backfills, once.
    engine::db::migrate(&env.db).await.unwrap();
    let log = engine::eventlog::EventLog::connect(&env.db).await.unwrap();
    let rows = log.run_results(run).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].step.as_str(), "count");
    assert_eq!(rows[0].manifest, core_types::Digest::of_blob(b"m"));
    assert_eq!(rows[1].step.as_str(), "repeat");
    engine::db::migrate(&env.db).await.unwrap();
    assert_eq!(log.run_results(run).await.unwrap().len(), 2);
}

#[tokio::test]
async fn each_run_holds_its_own_copy_of_an_input() {
    let env = Env::new().await;
    let (a, b) = (env.run(&env.spec()).await, env.run(&env.spec()).await);
    let words = env
        .events(a.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::SourceMirrored { digest, copied, .. } => {
                assert!(copied);
                Some(digest)
            }
            _ => None,
        })
        .unwrap();
    assert!(env.blob_file(a.run_id, &words).exists());
    assert!(env.blob_file(b.run_id, &words).exists());
    // Imported once.
    let imported = cas::LocalStore::open(env.dir.path().join("store"))
        .unwrap()
        .with_scope(cas::Scope::Imports)
        .blob_path(&words);
    assert!(imported.exists());
    std::fs::remove_dir_all(
        env.dir
            .path()
            .join("store")
            .join(cas::Scope::Run(a.run_id).dir()),
    )
    .unwrap();
    assert!(env.blob_file(b.run_id, &words).exists());
    assert!(imported.exists());
}

#[tokio::test]
async fn the_same_bytes_imported_twice_are_stored_once() {
    let env = Env::new().await;
    let (a, b) = (env.run(&env.spec()).await, env.run(&env.spec()).await);
    let fetched = |events: Vec<Event>| {
        events.into_iter().find_map(|e| match e {
            Event::SourceMirrored { fetched, .. } => Some(fetched),
            _ => None,
        })
    };
    assert_eq!(fetched(env.events(a.run_id).await), Some(true));
    assert_eq!(
        fetched(env.events(b.run_id).await),
        Some(false),
        "already imported"
    );
    let imports = env.dir.path().join("store/imports");
    let mut files = 0;
    for a in std::fs::read_dir(&imports).unwrap().flatten() {
        for b in std::fs::read_dir(a.path()).unwrap().flatten() {
            files += std::fs::read_dir(b.path()).unwrap().count();
        }
    }
    assert_eq!(files, 1);
}

#[tokio::test]
async fn a_copy_that_does_not_match_fails_the_input() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let words = env
        .events(first.run_id)
        .await
        .into_iter()
        .find_map(|e| match e {
            Event::SourceMirrored { digest, .. } => Some(digest),
            _ => None,
        })
        .unwrap();
    // Someone changes the imported data by hand.
    let imported = cas::LocalStore::open(env.dir.path().join("store"))
        .unwrap()
        .with_scope(cas::Scope::Imports)
        .blob_path(&words);
    std::fs::set_permissions(&imported, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&imported, "tampered\n").unwrap();

    let err = env
        .engine
        .run(&env.lock(&env.spec()), CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::SourceCopy {
                cause: core_types::event::SourceFailure::CopyMismatch { .. },
                ..
            }
        ),
        "{err}"
    );
    let run = env.engine.log().latest_run().await.unwrap().unwrap();
    let failed = env.events(run).await.into_iter().any(|e| {
        matches!(
            e,
            Event::SourceFailed {
                cause: core_types::event::SourceFailure::CopyMismatch { .. },
                attempts: 1,
                ..
            }
        )
    });
    assert!(failed, "recorded, and not retried");
}

#[tokio::test]
async fn reused_results_lead_back_to_the_run_that_made_them() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let second = env.reuse(&env.spec(), reuse_from(first.run_id)).await;
    let d = second.steps[&"count".parse().unwrap()].outputs[&"out".parse().unwrap()];
    let p = env.engine.provenance(d, false).await.unwrap();
    assert_eq!(p.producers.len(), 1, "one run made it");
    assert_eq!(p.producers[0].run_id, first.run_id);
    assert_eq!(p.producers[0].reused_by, [second.run_id]);
}

#[tokio::test]
async fn compare_says_why_steps_differ() {
    let env = Env::new().await;
    let first = env.run(&env.spec()).await;
    let mut spec = env.spec();
    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    let second = env.reuse(&spec, reuse_from(first.run_id)).await;
    let c = env
        .engine
        .compare(first.run_id, second.run_id)
        .await
        .unwrap();
    use engine::compare::{Change, StepStatus};
    let get = |n: &str| &c.steps[&n.parse::<core_types::StepId>().unwrap()];
    assert_eq!(get("repeat").status, StepStatus::Reused);
    assert_eq!(get("transform").status, StepStatus::Differs);
    assert_eq!(
        get("transform").changes,
        [Change::Param {
            name: "mode".parse().unwrap(),
            a: Some("upper".into()),
            b: Some("lower".into())
        }]
    );
    assert_eq!(
        get("count").changes,
        [Change::Input {
            name: "src".parse().unwrap()
        }]
    );
    assert!(!c.same());
    let _ = env.db;
}

#[tokio::test]
async fn a_reuse_is_listed_only_under_the_run_it_came_from() {
    let env = Env::new().await;
    // Two runs make the same bytes; a third reuses from the second, and a
    // fourth from the third.
    let (a, b) = (env.run(&env.spec()).await, env.run(&env.spec()).await);
    let c = env.reuse(&env.spec(), reuse_from(b.run_id)).await;
    let d = env.reuse(&env.spec(), reuse_from(c.run_id)).await;
    let out = a.steps[&"count".parse().unwrap()].outputs[&"out".parse().unwrap()];
    let p = env.engine.provenance(out, false).await.unwrap();
    let by = |run: RunId| {
        p.producers
            .iter()
            .find(|p| p.run_id == run)
            .unwrap()
            .reused_by
            .clone()
    };
    assert!(by(a.run_id).is_empty());
    assert_eq!(by(b.run_id), [c.run_id, d.run_id]);
}
