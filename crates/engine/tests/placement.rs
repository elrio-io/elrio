//! Cache-aware placement (ARCHITECTURE.md 14.3).
//!
//! Workers and the orchestrator share an in-memory "remote" store, each with
//! its own local cache, so every byte a worker needs but did not produce is
//! a real, counted download.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cas::RemoteStore;
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::spec::Spec;
use engine::queue::{PgQueue, Placement, QueueDispatcher};
use engine::resolve::{ResolveOptions, resolve};
use engine::run::Engine;
use engine::worker::{WorkerConfig, WorkerStats, run_worker};
use executor_local::ProcessExecutor;
use serde_json::json;

const SAMPLES: [&str; 4] = ["s1", "s2", "s3", "s4"];

async fn cached_engine_limited(
    root: &Path,
    remote: &Arc<object_store::memory::InMemory>,
    db: &str,
    limit: Option<u64>,
) -> Engine {
    std::fs::create_dir_all(root).unwrap();
    let remote = RemoteStore::new(remote.clone(), "p", root.join("dl")).unwrap();
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    let engine = Engine::open_remote(root, remote, limit, db, ex, 64)
        .await
        .unwrap();
    common::join_catalogue(&engine).await;
    engine
}

async fn cached_engine(
    root: &Path,
    remote: &Arc<object_store::memory::InMemory>,
    db: &str,
) -> Engine {
    cached_engine_limited(root, remote, db, None).await
}

/// Per sample: a ~1 MB intermediate, then two steps that read the previous output.
fn write_pipeline(dir: &Path) -> core_types::plan::Lockfile {
    let mut csv = String::from("sample,reads\n");
    for s in SAMPLES {
        std::fs::write(
            dir.join(format!("{s}.txt")),
            format!("seed for sample {s}\n"),
        )
        .unwrap();
        csv.push_str(&format!("{s},{s}.txt\n"));
    }
    std::fs::write(dir.join("samples.csv"), csv).unwrap();
    let step = |cmd: &str, from: &str| {
        json!({
            "for_each": "samples",
            "env": {"process": {}},
            "command": {"script": cmd},
            "inputs": {"src": {"from": from, "stage_as": "src.txt"}},
            "outputs": {"out": {"path": "out.txt"}}
        })
    };
    let spec = json!({
        "scheme": 1,
        "tables": {"samples": {"path": "samples.csv", "key": "sample", "files": ["reads"]}},
        "steps": {
            "big": step("toytool repeat {inputs.src} 50000 {outputs.out}", "row.reads"),
            "mid": step("toytool case upper {inputs.src} {outputs.out}", "steps.big.outputs.out"),
            "last": step("toytool count {inputs.src} {outputs.out}", "steps.mid.outputs.out"),
        }
    });
    let mut spec = spec;
    // `row.reads` is a list input, so it needs a per-item stage_as.
    spec["steps"]["big"]["inputs"]["src"]["stage_as"] = json!("src/{i}.txt");
    let spec: Spec = serde_json::from_value(spec).unwrap();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .map(common::named)
    .unwrap()
}

struct Outcome {
    placements: BTreeMap<String, String>,
    workers: Vec<WorkerStats>,
}

/// How long a task waits for the worker that holds its inputs. Far longer
/// than any of these runs, so a slow machine never splits a sample: the
/// worker holding a task's inputs stays live (a 30 s lease keeps it so for
/// 90 s without a word) and always takes the task itself.
const AFFINITY_DELAY: Duration = Duration::from_secs(300);

async fn run_with(placement: Placement) -> Outcome {
    run_with_limit(placement, None).await
}

async fn run_with_limit(placement: Placement, limit: Option<u64>) -> Outcome {
    let url = &testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let remote = Arc::new(object_store::memory::InMemory::new());
    let name = format!("placement-{}", ulid::Ulid::generate());
    let lock = write_pipeline(tmp.path());

    let stop = CancellationToken::new();
    let mut handles = Vec::new();
    for w in ["wa", "wb"] {
        let engine = cached_engine_limited(&tmp.path().join(w), &remote, url, limit).await;
        let queue = Arc::new(PgQueue::connect(url, &name).await.unwrap());
        let cfg = WorkerConfig {
            id: w.into(),
            lease: Duration::from_secs(30),
            max_claims: 3,
            concurrency: 1,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(50),
            idle_exit: None,
            placement,
            takes: engine::queue::Takes::Any,
            cloud: None,
        };
        handles.push(tokio::spawn(run_worker(engine, queue, cfg, stop.clone())));
    }
    let orch = cached_engine(&tmp.path().join("orch"), &remote, url).await;
    let queue = Arc::new(PgQueue::connect(url, &name).await.unwrap());
    let orch = orch.with_dispatcher(QueueDispatcher::new(
        queue.clone(),
        Duration::from_millis(50),
    ));
    let r = orch.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(r.status, core_types::event::RunStatus::Succeeded, "{r:#?}");

    let placements = queue
        .placements(r.run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|(step, w)| (step, w.unwrap_or_default()))
        .collect();
    stop.cancel();
    let mut workers = Vec::new();
    for h in handles {
        workers.push(h.await.unwrap().unwrap());
    }
    Outcome {
        placements,
        workers,
    }
}

#[tokio::test]
async fn affinity_keeps_each_sample_on_one_worker_and_avoids_downloads() {
    let affine = run_with(Placement::Affinity {
        delay: AFFINITY_DELAY,
    })
    .await;
    for s in SAMPLES {
        let w: Vec<&String> = ["big", "mid", "last"]
            .iter()
            .map(|st| &affine.placements[&format!("{st}[{s}]")])
            .collect();
        assert!(
            w.iter().all(|x| *x == w[0]),
            "sample {s} split across workers: {w:?}"
        );
    }
    let downloaded: u64 = affine.workers.iter().map(|w| w.downloaded).sum();
    let uploaded: u64 = affine.workers.iter().map(|w| w.uploaded).sum();
    // Only the 4 tiny source files ever cross the network into a worker;
    // the ~4 MB of intermediates stay where they were produced.
    assert!(uploaded > 4_000_000, "uploaded {uploaded}");
    assert!(downloaded < 1_000, "workers downloaded {downloaded} bytes");

    let fifo = run_with(Placement::Fifo).await;
    let fifo_downloaded: u64 = fifo.workers.iter().map(|w| w.downloaded).sum();
    eprintln!("downloaded bytes: affinity {downloaded}, fifo {fifo_downloaded}");
    assert!(fifo_downloaded >= downloaded);
}

/// Worker caches far smaller than the pipeline's data: blobs are evicted
/// mid-run and fetched again, and the results are still correct.
#[tokio::test]
async fn tiny_caches_still_produce_correct_results() {
    let out = run_with_limit(
        Placement::Affinity {
            delay: AFFINITY_DELAY,
        },
        Some(1_500_000),
    )
    .await;
    assert_eq!(out.placements.len(), 12, "all 12 tasks ran");
    let downloaded: u64 = out.workers.iter().map(|w| w.downloaded).sum();
    // With only room for about one intermediate per worker, some re-downloads are expected.
    eprintln!("downloaded with tiny caches: {downloaded}");
}

/// Imported data stays on a worker between runs, so placement sends a later
/// run's step to the machine that already holds its index (ARCHITECTURE.md
/// §16.8).
#[tokio::test]
async fn a_step_goes_to_the_machine_that_holds_its_index_in_a_later_run() {
    let url = &testkit::fresh_db();
    let tmp = tempfile::tempdir().unwrap();
    let remote = Arc::new(object_store::memory::InMemory::new());
    let name = format!("placement-{}", ulid::Ulid::generate());
    // A 1 MB "index", read by one step.
    std::fs::write(tmp.path().join("index.bin"), vec![b'i'; 1_000_000]).unwrap();
    let spec: Spec = serde_json::from_value(json!({
        "scheme": 1,
        "inputs": {"index": {"path": "index.bin"}},
        "steps": {"use": {
            "env": {"process": {}},
            "command": {"argv": ["toytool", "count", "{inputs.index}", "{outputs.out}"]},
            "inputs": {"index": {"from": "inputs.index"}},
            "outputs": {"out": {"path": "out.txt"}}
        }}
    }))
    .unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: tmp.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .map(common::named)
    .unwrap();

    let stop = CancellationToken::new();
    let mut handles = Vec::new();
    for w in ["wa", "wb"] {
        let engine = cached_engine(&tmp.path().join(w), &remote, url).await;
        let queue = Arc::new(PgQueue::connect(url, &name).await.unwrap());
        let cfg = WorkerConfig {
            id: w.into(),
            lease: Duration::from_secs(30),
            max_claims: 3,
            concurrency: 1,
            cpus: 64,
            memory_mb: None,
            poll: Duration::from_millis(50),
            idle_exit: None,
            placement: Placement::Affinity {
                delay: AFFINITY_DELAY,
            },
            takes: engine::queue::Takes::Any,
            cloud: None,
        };
        handles.push(tokio::spawn(run_worker(engine, queue, cfg, stop.clone())));
    }
    let queue = Arc::new(PgQueue::connect(url, &name).await.unwrap());
    let orch = cached_engine(&tmp.path().join("orch"), &remote, url)
        .await
        .with_dispatcher(QueueDispatcher::new(
            queue.clone(),
            Duration::from_millis(50),
        ));
    let mut placed = Vec::new();
    for _ in 0..2 {
        let r = orch.run(&lock, CancellationToken::new()).await.unwrap();
        assert_eq!(r.status, core_types::event::RunStatus::Succeeded, "{r:#?}");
        assert_eq!(r.executed(), ["use"], "a later run runs again");
        let w = queue.placements(r.run_id).await.unwrap();
        placed.push(w.into_iter().find(|(s, _)| s == "use").unwrap().1.unwrap());
    }
    assert_eq!(
        placed[0], placed[1],
        "the second run goes where the index is"
    );
    stop.cancel();
    let mut downloaded = 0;
    for h in handles {
        downloaded += h.await.unwrap().unwrap().downloaded;
    }
    assert!(
        (1_000_000..1_100_000).contains(&downloaded),
        "the index is downloaded once: {downloaded} bytes"
    );
}
