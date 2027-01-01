//! Cleaning up a run (ARCHITECTURE.md §16.9): what goes, what stays, and
//! what an interruption, another run or the project's setting does to it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use core_types::Digest;
use core_types::event::{Event, Verdict};
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::ids::RunId;
use core_types::plan::Lockfile;
use core_types::project::ProjectKey;
use core_types::reuse::{Actor, ReusePlan, Selection};
use core_types::spec::Spec;
use engine::cleanup::{Cleaned, Cleaner};
use engine::eventlog::Filing;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use engine::view::{OutputView, RunView, load_outputs, load_run};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

const DAY: i64 = 24 * 60 * 60 * 1000;

struct Env {
    dir: tempfile::TempDir,
    db: String,
    engine: Engine,
}

fn sh(script: &str, inputs: Value, outputs: Value) -> Value {
    json!({ "env": { "process": {} }, "command": { "script": script },
            "inputs": inputs, "outputs": outputs })
}

/// `trim` makes a folder, `align` reads it, `count` reads the alignments:
/// so `counts` alone is an end result.
fn spec() -> Value {
    json!({
        "scheme": 1,
        "pipeline": "toy",
        "inputs": { "reads": { "path": "reads.txt" } },
        "steps": {
            "trim": sh(
                "mkdir -p {outputs.dir}/more; sed s/x// {inputs.reads} > {outputs.dir}/r.txt; echo tiny > {outputs.dir}/more/note.txt",
                json!({ "reads": { "from": "inputs.reads", "stage_as": "reads.txt" } }),
                json!({ "dir": { "path": "trimmed", "kind": "dir" } }),
            ),
            "align": sh(
                "cat {inputs.dir}/r.txt {inputs.dir}/r.txt > {outputs.bam}",
                json!({ "dir": { "from": "steps.trim.outputs.dir", "stage_as": "trimmed" } }),
                json!({ "bam": { "path": "a.bam" } }),
            ),
            "count": sh(
                "wc -c < {inputs.bam} | tr -d ' ' > {outputs.counts}",
                json!({ "bam": { "from": "steps.align.outputs.bam", "stage_as": "a.bam" } }),
                json!({ "counts": { "path": "counts.txt" } }),
            ),
        }
    })
}

/// The same, with the alignments marked as a result.
fn marked() -> Value {
    let mut s = spec();
    s["steps"]["align"]["outputs"]["bam"]["result"] = json!(true);
    s
}

fn me() -> Cleaner {
    Cleaner::Asked {
        by: Actor::Operator,
        approved_by: None,
    }
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        std::fs::write(dir.path().join("reads.txt"), "xACGT\n").unwrap();
        let engine = Self::open(&dir, &db).await;
        Self { dir, db, engine }
    }

    async fn open(dir: &tempfile::TempDir, db: &str) -> Engine {
        let path = format!("{}:/bin:/usr/bin", testkit::toytool_path_var());
        let ex = Arc::new(ProcessExecutor::new(path));
        common::open_local(&dir.path().join("store"), db, ex, 4)
            .await
            .unwrap()
    }

    fn lock(&self, spec: &Value) -> Lockfile {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        let opts = ResolveOptions {
            spec_dir: self.dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        };
        resolve(&spec, opts).unwrap()
    }

    async fn run(&self, spec: &Value) -> RunId {
        let report = self
            .engine
            .run(&self.lock(spec), CancellationToken::new())
            .await
            .unwrap();
        report.run_id
    }

    fn plan(from_run: RunId) -> ReusePlan {
        ReusePlan {
            from_run,
            resume: false,
            select: Selection::All,
            proposed_by: Actor::Operator,
            approved_by: None,
        }
    }

    async fn reuse(&self, spec: &Value, from: RunId) -> RunReport {
        self.engine
            .run_reusing(
                &self.lock(spec),
                Some(Self::plan(from)),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    async fn view(&self, run: RunId) -> RunView {
        let mut v = load_run(&self.engine, run).await.unwrap().unwrap();
        load_outputs(&self.engine, &mut v).await.unwrap();
        v
    }

    async fn output(&self, run: RunId, step: &str) -> OutputView {
        self.view(run).await.steps[step].outputs[0].clone()
    }

    fn file(&self, run: RunId, d: &Digest) -> PathBuf {
        cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(run))
            .blob_path(d)
    }

    /// The texts of the files the run's own area holds, without elrio's
    /// JSON records.
    fn texts(&self, run: RunId) -> Vec<String> {
        let store = cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(run));
        let mut all: Vec<String> = store
            .list_blobs()
            .iter()
            .map(|(d, ..)| std::fs::read_to_string(store.blob_path(d)).unwrap())
            .filter(|t| !t.starts_with('{'))
            .collect();
        all.sort();
        all
    }

    async fn kinds(&self, run: RunId) -> BTreeMap<&'static str, usize> {
        let mut n = BTreeMap::new();
        for e in self.engine.log().run_events(run).await.unwrap() {
            *n.entry(e.event.kind()).or_default() += 1;
        }
        n
    }

    async fn project(&self, run: RunId) -> ProjectKey {
        let projects = self.engine.log().projects();
        let key = projects.create("Atlas", None, None).await.unwrap();
        self.engine
            .log()
            .file_run(run, Filing::Project(Some(key.clone())), None)
            .await
            .unwrap();
        key
    }

    async fn clean_up_after_30_days(&self, key: &ProjectKey) {
        let projects = self.engine.log().projects();
        let set = projects.set_cleanup(key, Some(30), Actor::Operator);
        assert!(set.await.unwrap());
    }

    /// Makes everything that has happened so many days older.
    fn days_go_by(&self, days: i64) {
        for table in [
            "elrio_events",
            "elrio_project_events",
            "elrio_analysis_events",
        ] {
            testkit::sql(
                &self.db,
                &format!(
                    "ALTER TABLE {table} DISABLE TRIGGER USER;
                     UPDATE {table} SET ts_ms = ts_ms - {};
                     ALTER TABLE {table} ENABLE TRIGGER USER",
                    days * DAY
                ),
            );
        }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

#[tokio::test]
async fn a_cleanup_deletes_what_steps_made_for_each_other_and_keeps_the_results() {
    let env = Env::new().await;
    let run = env.run(&spec()).await;
    assert_eq!(
        env.texts(run),
        ["10\n", "ACGT\n", "ACGT\nACGT\n", "tiny\n", "xACGT\n"]
    );
    let before = env.engine.cleanup_preview(run).await.unwrap();
    let parts: Vec<_> = before
        .parts
        .iter()
        .map(|p| (p.step.as_str(), p.output.as_str(), p.files, p.bytes))
        .collect();
    // 5 + 5 bytes each; the run's copy of the reads is 6.
    assert_eq!(parts, [("align", "bam", 1, 10), ("trim", "dir", 2, 10)]);
    assert_eq!((before.input_files, before.input_bytes), (1, 6));
    assert_eq!((before.files, before.bytes), (4, 26));
    // The copy of the reads shares its place with the imported one.
    assert_eq!(before.frees_bytes, 20);
    // Looking deletes nothing.
    assert_eq!(env.texts(run).len(), 5);

    let done = env.engine.clean_up(run, me()).await.unwrap();
    assert_eq!(
        done,
        Cleaned::Now {
            files: 4,
            bytes: 26
        }
    );
    assert_eq!(env.texts(run), ["10\n"]);

    // The run still shows every file, and says which are gone.
    let v = env.view(run).await;
    let c = v.cleanup.as_ref().unwrap();
    assert!(c.done);
    assert_eq!((c.files, c.bytes, &c.by), (4, 26, &Some(Actor::Operator)));
    let gone: Vec<_> = v
        .steps
        .values()
        .map(|s| (s.name.as_str(), s.outputs[0].deleted, s.outputs[0].result))
        .collect();
    assert_eq!(
        gone,
        [
            ("align", true, false),
            ("count", false, true),
            ("trim", true, false)
        ]
    );
    // What is exported is what it was.
    let placed = engine::results::placed(&v, false).unwrap();
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].path, "count/counts.txt");
    // The folder still lists its files.
    let dir = env.output(run, "trim").await.digest;
    let listing = engine::view::list_folder(&env.engine, dir).await.unwrap();
    assert_eq!(listing.entries.len(), 2);
    // The input is still there, as imported data.
    let reads = v.sources[0].digest.unwrap();
    let store = env.engine.store_for(reads).await.unwrap();
    assert_eq!(store.read_verified(&reads).await.unwrap(), b"xACGT\n");
}

#[tokio::test]
async fn an_output_marked_as_a_result_stays_and_counts_as_one() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    let bam = env.output(run, "align").await;
    assert!(bam.read_by_a_step && bam.result);
    let placed = engine::results::placed(&env.view(run).await, false).unwrap();
    let paths: Vec<_> = placed.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths, ["align/a.bam", "count/counts.txt"]);
    env.engine.clean_up(run, me()).await.unwrap();
    assert_eq!(env.texts(run), ["10\n", "ACGT\nACGT\n"]);
}

#[tokio::test]
async fn marking_a_result_changes_no_fingerprint() {
    let env = Env::new().await;
    assert_eq!(env.lock(&spec()).plan_hash, env.lock(&marked()).plan_hash);
    let first = env.run(&spec()).await;
    let second = env.reuse(&marked(), first).await;
    assert!(second.steps.values().all(|s| s.state == "reused"));
}

#[tokio::test]
async fn a_result_with_the_same_bytes_as_an_intermediate_file_stays() {
    let env = Env::new().await;
    let mut s = spec();
    // A result that is a plain copy of the alignments.
    s["steps"]["copy"] = sh(
        "cat {inputs.bam} > {outputs.copy}",
        json!({ "bam": { "from": "steps.align.outputs.bam", "stage_as": "a.bam" } }),
        json!({ "copy": { "path": "copy.bam" } }),
    );
    let run = env.run(&s).await;
    // The alignments are no result themselves: only `copy` keeps them.
    assert!(!env.output(run, "align").await.result);
    env.engine.clean_up(run, me()).await.unwrap();
    let copy = env.output(run, "copy").await;
    assert!(!copy.deleted);
    assert!(env.file(run, &copy.digest).exists());
}

#[tokio::test]
async fn a_cleanup_leaves_the_files_of_a_run_that_reused_them() {
    let env = Env::new().await;
    let first = env.run(&spec()).await;
    let second = env.reuse(&spec(), first).await.run_id;
    let held = env.texts(second);
    // On one disk they share their place, so nothing is freed.
    let preview = env.engine.cleanup_preview(first).await.unwrap();
    assert_eq!((preview.bytes, preview.frees_bytes), (26, 0));
    env.engine.clean_up(first, me()).await.unwrap();
    assert_eq!(env.texts(second), held);
    let bam = env.output(second, "align").await;
    assert!(!bam.deleted);
}

#[tokio::test]
async fn reusing_from_a_cleaned_up_run_runs_the_steps_whose_files_are_gone() {
    let env = Env::new().await;
    let first = env.run(&spec()).await;
    env.engine.clean_up(first, me()).await.unwrap();
    // Said before the run starts.
    let preview = env
        .engine
        .preview(&env.lock(&spec()), Env::plan(first))
        .await
        .unwrap();
    let trim = preview
        .steps
        .iter()
        .find(|s| s.step.as_str() == "trim")
        .unwrap();
    assert!(!trim.reused);
    let why = trim.reason.as_ref().unwrap();
    assert!(why.contains("was cleaned up"), "{why}");
    let second = env.reuse(&spec(), first).await;
    let states: Vec<_> = second
        .steps
        .iter()
        .map(|(n, s)| (n.as_str(), s.state))
        .collect();
    // `count` gets the same bytes as before, and its own result is there.
    assert_eq!(
        states,
        [
            ("align", "committed"),
            ("count", "reused"),
            ("trim", "committed")
        ]
    );
}

#[tokio::test]
async fn only_a_run_that_succeeded_can_be_cleaned_up() {
    let env = Env::new().await;
    let mut s = spec();
    s["steps"]["count"]["command"] = json!({ "script": "exit 3" });
    let run = env.run(&s).await;
    let held = env.texts(run);
    for e in [
        env.engine.cleanup_preview(run).await.unwrap_err(),
        env.engine.clean_up(run, me()).await.unwrap_err(),
    ] {
        assert!(e.to_string().contains("failed, and only a run that"), "{e}");
    }
    assert_eq!(env.texts(run), held);
    assert!(!env.kinds(run).await.contains_key("run_cleanup_started"));
}

#[tokio::test]
async fn a_run_is_not_cleaned_up_while_another_reuses_from_it() {
    let env = Env::new().await;
    let first = env.run(&spec()).await;
    // A run that has started with a reuse plan, and is alive.
    let second = env.reuse(&spec(), first).await.run_id;
    let started = env.engine.log().run_events(second).await.unwrap();
    let going = RunId::new();
    env.engine.log().run_alive(going, "here").await.unwrap();
    env.engine
        .log()
        .append(going, started[0].event.clone())
        .await
        .unwrap();
    let e = env.engine.clean_up(first, me()).await.unwrap_err();
    assert!(
        e.to_string().contains("has not ended and reuses steps"),
        "{e}"
    );
    assert_eq!(env.texts(first).len(), 5);
    let ended = started.last().unwrap().event.clone();
    assert!(matches!(ended, Event::RunFinished { .. }));
    env.engine.log().append(going, ended).await.unwrap();
    env.engine.clean_up(first, me()).await.unwrap();
}

#[tokio::test]
async fn a_run_is_not_cleaned_up_while_an_interrupted_one_that_reuses_it_may_go_on() {
    let env = Env::new().await;
    let first = env.run(&spec()).await;
    let second = env.reuse(&spec(), first).await.run_id;
    let started = env.engine.log().run_events(second).await.unwrap();
    // A run whose orchestrator is gone, and which waits an hour for another
    // to take it over.
    let waits = RunId::new();
    env.engine.log().run_alive(waits, "here").await.unwrap();
    env.engine
        .log()
        .append(waits, started[0].event.clone())
        .await
        .unwrap();
    let silent_for = |minutes: u32| {
        let sql = format!(
            "UPDATE elrio_runs SET held_for_s = 3600,
                    last_seen = now() - interval '{minutes} minutes'
             WHERE run_id = '{waits}' RETURNING run_id"
        );
        assert_eq!(testkit::sql(&env.db, &sql).len(), 1);
    };
    silent_for(59);
    let e = env.engine.clean_up(first, me()).await.unwrap_err();
    assert!(
        e.to_string().contains("has not ended and reuses steps"),
        "{e}"
    );
    assert_eq!(env.texts(first).len(), 5);
    // Nobody can take it over any more.
    silent_for(61);
    env.engine.clean_up(first, me()).await.unwrap();
    assert_eq!(env.texts(first), ["10\n"]);
}

#[tokio::test]
async fn an_interrupted_cleanup_is_finished_and_deletes_no_more() {
    let env = Env::new().await;
    let run = env.run(&spec()).await;
    // As if elrio was killed after the history had it, and one file was gone.
    let v = env.view(run).await;
    let bam = v.steps["align"].outputs[0].digest;
    let outputs = BTreeMap::from(
        [("align", "bam"), ("trim", "dir")]
            .map(|(s, o)| (s.parse().unwrap(), [o.parse().unwrap()].into())),
    );
    let started = Event::RunCleanupStarted {
        by: Some(Actor::Operator),
        approved_by: None,
        after_days: None,
        outputs,
        files: 4,
        bytes: 26,
    };
    env.engine.log().append(run, started).await.unwrap();
    std::fs::remove_file(env.file(run, &bam)).unwrap();
    let v = env.view(run).await;
    assert!(!v.cleanup.as_ref().unwrap().done);
    assert!(v.steps["trim"].outputs[0].deleted);

    // Another process, as `elrio serve` is.
    let other = Env::open(&env.dir, &env.db).await;
    other.clean_up_due(now()).await.unwrap();
    assert_eq!(env.texts(run), ["10\n"]);
    assert!(env.view(run).await.cleanup.unwrap().done);
    assert_eq!(
        env.engine.clean_up(run, me()).await.unwrap(),
        Cleaned::Before
    );
    let kinds = env.kinds(run).await;
    assert_eq!(
        (kinds["run_cleanup_started"], kinds["run_cleaned_up"]),
        (1, 1)
    );
}

#[tokio::test]
async fn nothing_is_cleaned_up_by_itself_unless_the_project_says_so() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    env.project(run).await;
    env.engine.clean_up_due(now() + 1000 * DAY).await.unwrap();
    assert_eq!(env.texts(run).len(), 5);
}

#[tokio::test]
async fn a_projects_runs_are_cleaned_up_once_their_days_are_over() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    let outside = env.run(&marked()).await;
    let unmarked = env.run(&spec()).await;
    let accepted = env.run(&marked()).await;
    let key = env.project(run).await;
    let log = env.engine.log();
    let file = async |run, filing| log.file_run(run, filing, None).await.unwrap();
    file(unmarked, Filing::Project(Some(key.clone()))).await;
    let analyses = log.analyses();
    let analysis = analyses.create("Batch", Some(&key), None).await.unwrap();
    file(accepted, Filing::Analysis(Some(analysis))).await;
    log.sign_off(accepted, Verdict::Accepted, None)
        .await
        .unwrap();
    let projects = log.projects();
    let set = async |days| {
        projects
            .set_cleanup(&key, days, Actor::Operator)
            .await
            .unwrap()
    };
    assert!(set(Some(30)).await);
    assert!(!set(Some(30)).await);
    env.engine.clean_up_due(now() + 29 * DAY).await.unwrap();
    assert_eq!(env.texts(run).len(), 5);
    env.engine.clean_up_due(now() + 31 * DAY).await.unwrap();
    assert_eq!(env.texts(run), ["10\n", "ACGT\nACGT\n"]);
    let c = env.view(run).await.cleanup.unwrap();
    assert_eq!((c.by, c.after_days), (None, Some(30)));
    // In no project; of a pipeline that doesn't say what its results are;
    // and accepted by someone.
    for other in [outside, unmarked, accepted] {
        assert_eq!(env.texts(other).len(), 5);
    }
    // Someone can still do it by hand.
    env.engine.clean_up(accepted, me()).await.unwrap();
    assert_eq!(env.texts(accepted).len(), 2);
}

#[tokio::test]
async fn the_days_count_from_the_setting_too() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    let key = env.project(run).await;
    env.days_go_by(40);
    env.clean_up_after_30_days(&key).await;
    env.engine.clean_up_due(now() + 1000).await.unwrap();
    assert_eq!(env.texts(run).len(), 5);
    env.days_go_by(31);
    env.engine.clean_up_due(now()).await.unwrap();
    assert_eq!(env.texts(run).len(), 2);
}

#[tokio::test]
async fn the_days_count_from_when_a_run_was_moved_to_the_project() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    let projects = env.engine.log().projects();
    let key = projects.create("Atlas", None, None).await.unwrap();
    env.clean_up_after_30_days(&key).await;
    env.days_go_by(40);
    let here = Filing::Project(Some(key));
    env.engine.log().file_run(run, here, None).await.unwrap();
    env.engine.clean_up_due(now() + 1000).await.unwrap();
    assert_eq!(env.texts(run).len(), 5);
    env.days_go_by(31);
    env.engine.clean_up_due(now()).await.unwrap();
    assert_eq!(env.texts(run).len(), 2);
}

#[tokio::test]
async fn the_days_count_from_when_a_runs_analysis_was_moved_to_the_project() {
    let env = Env::new().await;
    let run = env.run(&marked()).await;
    let log = env.engine.log();
    let analysis = log.analyses().create("Old", None, None).await.unwrap();
    let here = Filing::Analysis(Some(analysis));
    log.file_run(run, here, None).await.unwrap();
    let key = log.projects().create("Atlas", None, None).await.unwrap();
    env.clean_up_after_30_days(&key).await;
    env.days_go_by(40);
    log.analyses()
        .file(analysis, Some(&key), None)
        .await
        .unwrap();
    env.engine.clean_up_due(now() + 1000).await.unwrap();
    assert_eq!(env.texts(run).len(), 5);
    env.days_go_by(31);
    env.engine.clean_up_due(now()).await.unwrap();
    assert_eq!(env.texts(run).len(), 2);
}

/// `index` makes a folder with a list of reads, an empty list of warnings and
/// a summary, which nothing reads. `check` makes its own empty list of
/// warnings, an end result.
fn with_a_folder(reads_the_list: bool) -> Value {
    let reads = json!({ "reads": { "from": "inputs.reads", "stage_as": "reads.txt" } });
    let mut of_index = json!({
        "warnings": { "from": "steps.index.outputs.dir/warnings.txt", "stage_as": "w.txt" }
    });
    if reads_the_list {
        of_index["list"] =
            json!({ "from": "steps.index.outputs.dir/list.txt", "stage_as": "list.txt" });
    }
    json!({
        "scheme": 1,
        "pipeline": "toy",
        "inputs": { "reads": { "path": "reads.txt" } },
        "steps": {
            "index": sh(
                "mkdir -p {outputs.dir}; cat {inputs.reads} {inputs.reads} > {outputs.dir}/list.txt; : > {outputs.dir}/warnings.txt; echo summary > {outputs.dir}/summary.txt",
                reads.clone(),
                json!({ "dir": { "path": "index", "kind": "dir" } }),
            ),
            "count": sh(
                "wc -c < {inputs.warnings} | tr -d ' ' > {outputs.counts}",
                of_index,
                json!({ "counts": { "path": "counts.txt" } }),
            ),
            "check": sh(
                ": > {outputs.warnings}",
                reads,
                json!({ "warnings": { "path": "warnings.txt" } }),
            ),
        }
    })
}

#[tokio::test]
async fn a_result_with_the_same_bytes_as_a_file_read_out_of_a_folder_stays() {
    let env = Env::new().await;
    for reads_the_list in [true, false] {
        let run = env.run(&with_a_folder(reads_the_list)).await;
        // With nothing else to go by, the folder counts as a result as well.
        let folder = env.output(run, "index").await;
        assert_eq!(folder.result, !reads_the_list);
        env.engine.clean_up(run, me()).await.unwrap();
        let warnings = env.output(run, "check").await;
        assert!(warnings.result && !warnings.deleted);
        assert!(env.file(run, &warnings.digest).exists());
    }
}

#[tokio::test]
async fn a_preview_says_that_a_folder_goes_with_the_files_no_step_read() {
    let env = Env::new().await;
    let run = env.run(&with_a_folder(true)).await;
    let preview = env.engine.cleanup_preview(run).await.unwrap();
    let parts: Vec<_> = preview
        .parts
        .iter()
        .map(|p| (p.step.as_str(), p.files, p.folder))
        .collect();
    assert_eq!(parts, [("index", 2, true)]);
    env.engine.clean_up(run, me()).await.unwrap();
    assert_eq!(env.texts(run), ["", "0\n"]);
}

#[tokio::test]
async fn a_copy_of_an_input_stays_when_it_is_the_only_one() {
    let env = Env::new().await;
    let run = env.run(&spec()).await;
    let reads = env.view(run).await.sources[0].digest.unwrap();
    let imported = cas::LocalStore::open(env.dir.path().join("store"))
        .unwrap()
        .with_scope(cas::Scope::Imports)
        .blob_path(&reads);
    std::fs::remove_file(imported).unwrap();
    assert_eq!(
        env.engine.cleanup_preview(run).await.unwrap().input_files,
        0
    );
    env.engine.clean_up(run, me()).await.unwrap();
    assert_eq!(env.texts(run), ["10\n", "xACGT\n"]);
}
