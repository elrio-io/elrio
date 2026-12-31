//! S3 sources (ARCHITECTURE.md §14.4). Run with `ELRIO_TEST_S3` (see CLAUDE.md).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cas::S3Sources;
use core_types::exec::{CancellationToken, NoImages};
use core_types::plan::{Lockfile, SourcePin};
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::{Engine, EngineError};
use executor_local::ProcessExecutor;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload, path::Path as ObjPath};
use serde_json::{Value, json};

struct S3 {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    prefix: String,
}

impl S3 {
    fn new() -> Option<Self> {
        std::env::var_os("ELRIO_TEST_S3")?;
        let base = std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
        let bucket = base
            .trim_start_matches("s3://")
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let store = object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(&bucket)
            .build()
            .unwrap();
        Some(Self {
            store: Arc::new(store),
            bucket,
            prefix: format!("inputs/{}", ulid::Ulid::generate()),
        })
    }

    async fn put(&self, name: &str, bytes: &[u8]) -> String {
        let key = format!("{}/{name}", self.prefix);
        self.store
            .put(
                &ObjPath::from(key.as_str()),
                PutPayload::from(bytes.to_vec()),
            )
            .await
            .unwrap();
        format!("s3://{}/{key}", self.bucket)
    }

    async fn delete(&self, url: &str) {
        let key = url.trim_start_matches(&format!("s3://{}/", self.bucket));
        self.store.delete(&ObjPath::from(key)).await.unwrap();
    }
}

fn fixture_spec() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy/spec.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn lock_for(spec: &Value, dir: &Path) -> Lockfile {
    let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
    let remote = S3Sources::default();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images: &NoImages,
            normalisers: &[],
            remote: &remote,
        },
    )
    .map(common::named)
    .unwrap()
}

async fn engine(root: &Path) -> Engine {
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    common::open_local(root, &testkit::fresh_db(), ex, 4)
        .await
        .unwrap()
}

const WORDS: &[u8] = b"alpha beta\ngamma\n";

#[tokio::test]
async fn s3_sources_pin_without_download_and_ingest_once() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);

    let lock = lock_for(&spec, tmp.path());
    let pin = &lock.plan.sources[&"words".parse().unwrap()];
    assert!(matches!(pin, SourcePin::Remote { size: 17, .. }), "{pin:?}");
    assert_eq!(lock.bindings[&"words".parse().unwrap()], url);

    // The same bytes elsewhere give the same plan hash (the pin is ETag + size).
    let mut moved = spec.clone();
    moved["inputs"]["words"]["path"] = json!(s3.put("elsewhere/copy.txt", WORDS).await);
    assert_eq!(lock_for(&moved, tmp.path()).plan_hash, lock.plan_hash);

    let eng = engine(&tmp.path().join("store")).await;
    let r = eng.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(r.executed(), ["count", "repeat", "transform"]);

    // Once ingested, the object is not needed again: delete it and rerun.
    s3.delete(&url).await;
    let r = eng.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(r.status, core_types::event::RunStatus::Succeeded);
    assert_eq!(r.executed(), ["count", "repeat", "transform"]);
}

#[tokio::test]
async fn s3_source_changed_after_planning_is_rejected() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);
    let lock = lock_for(&spec, tmp.path());

    s3.put("words.txt", b"different content\n").await;
    let engine = engine(&tmp.path().join("store")).await;
    let err = engine
        .run(&lock, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::SourceCopy {
                cause: core_types::event::SourceFailure::Changed { .. },
                ..
            }
        ),
        "{err}"
    );
    assert!(err.to_string().contains("words"), "{err}");
    // The history says so too, without retrying.
    let run = engine.log().latest_run().await.unwrap().unwrap();
    let events: Vec<_> = engine
        .log()
        .run_events(run)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    assert!(
        events.iter().any(|e| matches!(
            e,
            core_types::event::Event::SourceFailed {
                attempts: 1,
                cause: core_types::event::SourceFailure::Changed { .. },
                ..
            }
        )),
        "{events:#?}"
    );
}

#[tokio::test]
async fn s3_files_in_samplesheets() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let a = s3.put("a.txt", b"aaa\n").await;
    let b = s3.put("b.txt", b"bbb\n").await;
    std::fs::write(
        tmp.path().join("samples.csv"),
        format!("sample,reads\nx,{a}\ny,{b}\n"),
    )
    .unwrap();
    let spec = json!({
        "scheme": 1,
        "tables": {"samples": {"path": "samples.csv", "key": "sample", "files": ["reads"]}},
        "steps": {
            "up": {
                "for_each": "samples",
                "env": {"process": {}},
                "command": {"script": "toytool case upper {inputs.r} {outputs.out}"},
                "inputs": {"r": {"from": "row.reads", "stage_as": "r/{i}.txt"}},
                "outputs": {"out": {"path": "{key}.txt"}}
            }
        }
    });
    let lock = lock_for(&spec, tmp.path());
    let r = engine(&tmp.path().join("store"))
        .await
        .run(&lock, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.executed(), ["up[x]", "up[y]"]);
}

#[tokio::test]
async fn workers_mirror_s3_sources_once() {
    use core_types::event::{Event, RunStatus};
    use engine::queue::{PgQueue, Placement, QueueDispatcher};
    use engine::worker::{WorkerConfig, run_worker};
    use std::time::Duration;

    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);
    let lock = lock_for(&spec, tmp.path());

    let db = testkit::fresh_db();
    let name = format!("test-{}", ulid::Ulid::generate());
    let store = tmp.path().join("store");
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    let q = Arc::new(PgQueue::connect(&db, &name).await.unwrap());
    let stop = CancellationToken::new();
    let worker = tokio::spawn(run_worker(
        common::open(&store, None, &db, ex.clone(), 2)
            .await
            .unwrap(),
        Arc::new(PgQueue::connect(&db, &name).await.unwrap()),
        WorkerConfig {
            id: "w".into(),
            lease: Duration::from_secs(10),
            max_claims: 3,
            concurrency: 2,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(100),
            idle_exit: None,
            placement: Placement::Fifo,
            cloud: None,
        },
        stop.clone(),
    ));
    let orch = common::open(&store, None, &db, ex, 8)
        .await
        .unwrap()
        .with_dispatcher(QueueDispatcher::new(q.clone(), Duration::from_millis(100)));

    let mirrored = |events: &[core_types::event::LoggedEvent]| -> Vec<bool> {
        events
            .iter()
            .filter_map(|e| match &e.event {
                Event::SourceMirrored { fetched, .. } => Some(*fetched),
                _ => None,
            })
            .collect()
    };

    // The worker mirrors the object, as an ingest job on the queue.
    let r = orch.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let placed = q.placements(r.run_id).await.unwrap();
    assert!(
        placed.contains(&("source:words".to_owned(), Some("w".to_owned()))),
        "{placed:?}"
    );
    let events = orch.log().run_events(r.run_id).await.unwrap();
    assert!(matches!(events[0].event, Event::RunStarted { .. }));
    assert_eq!(mirrored(&events), [true]);

    // A second run knows the object is imported without asking a worker
    // to download it; its steps run again.
    let again = orch.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(again.executed(), ["count", "repeat", "transform"]);
    let events = orch.log().run_events(again.run_id).await.unwrap();
    assert_eq!(mirrored(&events), [false]);
    assert!(
        !q.placements(again.run_id)
            .await
            .unwrap()
            .iter()
            .any(|(job, _)| job == "source:words"),
        "no ingest job"
    );

    stop.cancel();
    worker.await.unwrap().unwrap();
}

/// `SourceMirrored` of a run's only source: (digest, fetched, copied).
async fn mirrored(eng: &Engine, run: core_types::ids::RunId) -> (core_types::Digest, bool, bool) {
    eng.log()
        .run_events(run)
        .await
        .unwrap()
        .into_iter()
        .find_map(|e| match e.event {
            core_types::event::Event::SourceMirrored {
                digest,
                fetched,
                copied,
                ..
            } => Some((digest, fetched, copied)),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_second_run_does_not_download_an_s3_input_again() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);
    let lock = lock_for(&spec, tmp.path());
    let eng = engine(&tmp.path().join("store")).await;
    let first = eng.run(&lock, CancellationToken::new()).await.unwrap();
    let (digest, fetched, copied) = mirrored(&eng, first.run_id).await;
    assert!(fetched && copied);

    // Gone from its source: the second run copies it within the store.
    s3.delete(&url).await;
    let second = eng.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(second.status, core_types::event::RunStatus::Succeeded);
    assert_eq!(second.executed(), ["count", "repeat", "transform"]);
    assert_eq!(
        mirrored(&eng, second.run_id).await,
        (digest, false, true),
        "already imported, and copied into the run"
    );
    assert!(eng.run_blobs(second.run_id).has(&digest).await.unwrap());
}

#[tokio::test]
async fn a_replaced_object_is_brought_in_again() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);
    let eng = engine(&tmp.path().join("store")).await;
    let first = eng
        .run(&lock_for(&spec, tmp.path()), CancellationToken::new())
        .await
        .unwrap();
    let (old, _, _) = mirrored(&eng, first.run_id).await;

    // Replaced with different bytes, then planned again.
    s3.put("words.txt", b"delta epsilon\n").await;
    let second = eng
        .run(&lock_for(&spec, tmp.path()), CancellationToken::new())
        .await
        .unwrap();
    let (new, fetched, _) = mirrored(&eng, second.run_id).await;
    assert!(fetched, "the new bytes are brought in");
    assert_ne!(new, old);
    let imports = cas::LocalStore::open(tmp.path().join("store"))
        .unwrap()
        .with_scope(cas::Scope::Imports);
    assert!(imports.blob_path(&old).exists() && imports.blob_path(&new).exists());
}

/// A spec that fans out over a samplesheet given at launch.
fn sheet_spec() -> Value {
    json!({
        "scheme": 1,
        "tables": { "samples": { "key": "sample", "files": ["text"] } },
        "steps": {
            "count": {
                "for_each": "samples",
                "env": { "process": {} },
                "command": { "script": "toytool concat {outputs.out} {inputs.src}" },
                "inputs": { "src": { "from": "row.text" } },
                "outputs": { "out": { "path": "count.txt" } }
            }
        }
    })
}

fn lock_with_sheet(sheet: &str, dir: &Path) -> Result<Lockfile, engine::resolve::ResolveError> {
    lock_spec_with_sheet(sheet_spec(), sheet, dir)
}

fn lock_spec_with_sheet(
    spec: Value,
    sheet: &str,
    dir: &Path,
) -> Result<Lockfile, engine::resolve::ResolveError> {
    let spec: Spec = serde_json::from_value(spec).unwrap();
    let remote = S3Sources::default();
    let launch = engine::resolve::Launch {
        tables: [("samples".parse().unwrap(), sheet.to_owned())].into(),
        base: dir.to_owned(),
        ..Default::default()
    };
    engine::resolve::resolve_launch(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images: &NoImages,
            normalisers: &[],
            remote: &remote,
        },
        &launch,
    )
    .map(common::named)
}

#[tokio::test]
async fn a_samplesheet_is_read_from_s3() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let a = s3.put("reads/a.txt", b"a\n").await;
    let b = s3.put("other/b.txt", b"b\n").await;
    let sheet = s3
        .put(
            "sheets/samples.csv",
            format!("sample,text\nA,{a}\nB,{b}\n").as_bytes(),
        )
        .await;
    let lock = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        let sheet = sheet.clone();
        move || lock_with_sheet(&sheet, &dir)
    })
    .await
    .unwrap()
    .unwrap();
    let steps: Vec<String> = lock.plan.steps.keys().map(|s| s.to_string()).collect();
    assert_eq!(steps, ["count[A]", "count[B]"]);
    assert_eq!(lock.samplesheets[&"samples".parse().unwrap()], sheet);

    // It runs, and each sample's file comes from S3.
    let engine = engine(tmp.path()).await;
    let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, core_types::event::RunStatus::Succeeded);
}

#[tokio::test]
async fn a_step_can_take_a_whole_samplesheet_from_s3() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    s3.put("batch/a.txt", b"a\n").await;
    let text = b"sample,text,group\nA,a.txt,drug\n";
    let sheet = s3.put("batch/samples.csv", text).await;
    let mut spec = sheet_spec();
    spec["steps"]["compare"] = json!({
        "env": { "process": {} },
        "command": { "script": "toytool concat {outputs.out} {inputs.sheet}" },
        "inputs": { "sheet": { "from": "tables.samples" } },
        "outputs": { "out": { "path": "out.txt" } }
    });
    let lock = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        move || lock_spec_with_sheet(spec, &sheet, &dir)
    })
    .await
    .unwrap()
    .unwrap();
    let engine = engine(tmp.path()).await;
    let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, core_types::event::RunStatus::Succeeded);
    let out = report.steps[&"compare".parse().unwrap()].outputs[&"out".parse().unwrap()];
    assert_eq!(out, core_types::Digest::from(blake3::hash(text)));
}

#[tokio::test]
async fn relative_paths_in_an_s3_samplesheet_are_found_next_to_it() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let a = s3.put("batch/reads/a.txt", b"a\n").await;
    let sheet = s3
        .put("batch/samples.csv", b"sample,text\nA,reads/a.txt\n")
        .await;
    let lock = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        move || lock_with_sheet(&sheet, &dir)
    })
    .await
    .unwrap()
    .unwrap();
    let bound: Vec<&String> = lock.bindings.values().collect();
    assert_eq!(bound, [&a]);
}

#[tokio::test]
async fn a_missing_s3_samplesheet_names_its_address() {
    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let missing = format!("s3://{}/{}/nowhere/samples.csv", s3.bucket, s3.prefix);
    let err = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        let missing = missing.clone();
        move || lock_with_sheet(&missing, &dir)
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(err.to_string().contains(&missing), "{err}");
}

#[tokio::test]
async fn an_input_waiting_for_a_worker_machine_says_so() {
    use core_types::event::RunStatus;
    use engine::queue::{PgQueue, Placement, QueueDispatcher};
    use engine::worker::{WorkerConfig, run_worker};
    use std::time::Duration;

    let Some(s3) = S3::new() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let url = s3.put("words.txt", WORDS).await;
    let mut spec = fixture_spec();
    spec["inputs"]["words"]["path"] = json!(url);
    let lock = lock_for(&spec, tmp.path());

    let db = testkit::fresh_db();
    let name = format!("test-{}", ulid::Ulid::generate());
    let store = tmp.path().join("store");
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    let q = Arc::new(PgQueue::connect(&db, &name).await.unwrap());
    let orch = common::open(&store, None, &db, ex.clone(), 8)
        .await
        .unwrap()
        .with_dispatcher(QueueDispatcher::new(q, Duration::from_millis(100)));
    let reader = common::open(&store, None, &db, ex.clone(), 1)
        .await
        .unwrap();

    // No worker yet, as on AWS while a worker machine starts: the copy
    // waits in the queue, and the run says so.
    let run = tokio::spawn({
        let orch = orch.clone();
        let lock = lock.clone();
        async move { orch.run(&lock, CancellationToken::new()).await }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let run_id = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "never said it was waiting"
        );
        let runs = engine::view::list_runs(&reader, None, 1, &Default::default())
            .await
            .unwrap();
        if let Some(r) = runs.first()
            && let Some(v) = engine::view::load_run(&reader, r.run_id).await.unwrap()
            && v.inputs.waiting_for_worker == 1
        {
            assert_eq!(v.inputs.copied, 0);
            break r.run_id;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    // A worker starts, copies it, and nothing is waiting any more.
    let stop = CancellationToken::new();
    let worker = tokio::spawn(run_worker(
        common::open(&store, None, &db, ex, 2).await.unwrap(),
        Arc::new(PgQueue::connect(&db, &name).await.unwrap()),
        WorkerConfig {
            id: "w".into(),
            lease: Duration::from_secs(10),
            max_claims: 3,
            concurrency: 2,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(100),
            idle_exit: None,
            placement: Placement::Fifo,
            cloud: None,
        },
        stop.clone(),
    ));
    let r = run.await.unwrap().unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let v = engine::view::load_run(&reader, run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.inputs.waiting_for_worker, 0);
    assert_eq!(v.inputs.copied, 1);
    stop.cancel();
    worker.await.unwrap().unwrap();
}
