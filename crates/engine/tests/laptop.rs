//! A run on one machine, without workers, starts only the steps that fit in
//! the machine's memory. Any run stops as soon as it is told to.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use core_types::event::{Event, RunStatus};
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, NoImages, NoRemote,
    RemoteSources, env_lock_for,
};
use core_types::identity::EnvLock;
use core_types::plan::{Lockfile, ResolvedEnv};
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use object_store::{ObjectStoreExt, path::Path as ObjPath};
use serde_json::{Value, json};
use testkit::flaky::{Fault, Flaky};

/// Pretends to run steps, and counts how many it runs at once.
#[derive(Debug, Default)]
struct Counting {
    now: AtomicUsize,
    most: AtomicUsize,
    /// The memory its containers can have, as Docker's machine on a Mac does.
    containers_mb: Option<u64>,
}

#[async_trait::async_trait]
impl Executor for Counting {
    fn name(&self) -> &str {
        "counting"
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        Ok(env_lock_for(env))
    }

    fn memory_mb(&self, _env: &ResolvedEnv) -> Option<u64> {
        self.containers_mb
    }

    async fn execute(
        &self,
        req: ExecRequest,
        _cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(400)).await;
        std::fs::write(&req.stdout, "").unwrap();
        std::fs::write(&req.stderr, "").unwrap();
        std::fs::write(req.workdir.join("out/out.txt"), "done").unwrap();
        self.now.fetch_sub(1, Ordering::SeqCst);
        Ok(ExecOutcome::Exited { code: 0 })
    }
}

fn lock(spec: Value, dir: &Path, remote: &dyn RemoteSources) -> Lockfile {
    let spec: Spec = serde_json::from_value(spec).unwrap();
    let options = ResolveOptions {
        spec_dir: dir,
        images: &NoImages,
        normalisers: &[],
        remote,
    };
    common::named(resolve(&spec, options).unwrap())
}

/// The most steps that ran at once, of four that each ask for `memory_mb`,
/// where containers can have `containers_mb`.
async fn most_at_once(memory_mb: u64, containers_mb: Option<u64>) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let steps: serde_json::Map<String, Value> = (0..4)
        .map(|i| {
            let step = json!({
                "env": { "process": {} },
                "command": { "argv": ["tool", i.to_string()] },
                "outputs": { "out": { "path": "out.txt" } },
                "resources": { "memory_mb": memory_mb }
            });
            (format!("s{i}"), step)
        })
        .collect();
    let lock = lock(
        json!({ "scheme": 1, "steps": steps }),
        dir.path(),
        &NoRemote,
    );
    let counting = Arc::new(Counting {
        containers_mb,
        ..Counting::default()
    });
    let engine = common::open_local(
        &dir.path().join("store"),
        &testkit::fresh_db(),
        counting.clone(),
        4,
    )
    .await
    .unwrap();
    let report = engine.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(report.status, RunStatus::Succeeded, "{report:#?}");
    counting.most.load(Ordering::SeqCst)
}

/// More memory than any machine has, so that each step fills it.
const TOO_MUCH_MB: u64 = 1 << 40;

#[tokio::test]
async fn steps_wait_until_the_machine_has_memory_for_them() {
    assert_eq!(most_at_once(TOO_MUCH_MB, None).await, 1);
}

#[tokio::test]
async fn steps_that_fit_in_memory_run_together() {
    assert_eq!(most_at_once(1, None).await, 4);
}

/// Docker often has less than the machine, above all on a Mac.
#[tokio::test]
async fn container_steps_wait_for_the_memory_docker_has() {
    assert_eq!(most_at_once(41, Some(80)).await, 1);
    assert_eq!(most_at_once(40, Some(80)).await, 2);
}

/// A plan with one step, which reads `reads.fq` from S3, and the S3 it is in.
async fn reads_from_s3(dir: &Path) -> (Lockfile, Arc<Flaky>, cas::S3Sources) {
    let s3 = Flaky::new();
    s3.put(&ObjPath::from("reads.fq"), vec![b'A'; 1000].into())
        .await
        .unwrap();
    let sources = cas::S3Sources::default().with_store("data", s3.clone());
    let spec = json!({
        "scheme": 1,
        "inputs": { "reads": { "path": "s3://data/reads.fq" } },
        "steps": { "count": {
            "env": { "process": {} },
            "command": { "argv": ["tool", "{inputs.src}"] },
            "inputs": { "src": { "from": "inputs.reads" } },
            "outputs": { "out": { "path": "out.txt" } }
        } }
    });
    (lock(spec, dir, &sources), s3, sources)
}

/// With workers, a copy that no worker has begun is taken back, so that a
/// run that is over never has worker machines started for it.
#[tokio::test]
async fn cancelling_a_run_takes_back_its_queued_inputs() {
    use engine::queue::{PgQueue, QueueDispatcher};
    let dir = tempfile::tempdir().unwrap();
    let (lock, _s3, sources) = reads_from_s3(dir.path()).await;
    let db = testkit::fresh_db();
    let queue = Arc::new(PgQueue::connect(&db, "default").await.unwrap());
    let engine = common::open_local(
        &dir.path().join("store"),
        &db,
        Arc::new(Counting::default()),
        4,
    )
    .await
    .unwrap()
    .with_remote_sources(sources)
    .with_dispatcher(QueueDispatcher::new(queue, Duration::from_millis(50)));
    let cancel = CancellationToken::new();
    let run = tokio::spawn({
        let cancel = cancel.clone();
        async move { engine.run(&lock, cancel).await }
    });
    let states = || testkit::sql(&db, "SELECT state FROM elrio_tasks");
    let start = std::time::Instant::now();
    while states() != ["queued"] {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", states());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cancel.cancel();
    let report = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the run stops without waiting for a worker")
        .unwrap()
        .unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
    assert_eq!(states(), ["done"]);
}

#[tokio::test]
async fn cancelling_a_run_does_not_wait_for_its_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let (lock, s3, sources) = reads_from_s3(dir.path()).await;
    let store = dir.path().join("store");
    let engine = common::open_local(
        &store,
        &testkit::fresh_db(),
        Arc::new(Counting::default()),
        4,
    )
    .await
    .unwrap()
    .with_remote_sources(sources);
    // Copying it takes over a quarter of an hour.
    let every = Duration::from_secs(1);
    s3.fail_next(Fault::Slow { piece: 1, every }, 1);
    let planned = s3.reads();
    let cancel = CancellationToken::new();
    let run = tokio::spawn({
        let (engine, cancel) = (engine.clone(), cancel.clone());
        async move { engine.run(&lock, cancel).await }
    });
    while s3.reads() == planned {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cancel.cancel();
    let report = tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the run stops without waiting for the copy")
        .unwrap()
        .unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
    let events = engine.log().run_events(report.run_id).await.unwrap();
    assert!(matches!(
        events.last().unwrap().event,
        Event::RunFinished {
            status: RunStatus::Cancelled,
            ..
        }
    ));
    let left: Vec<_> = std::fs::read_dir(store.join("scratch")).unwrap().collect();
    assert!(left.is_empty(), "part of the input is left: {left:?}");
}

/// Dropping a download can't take back a file that another thread is still
/// waiting to make, so its caller would tidy up too early. Here the only
/// thread for such work is busy until the download has been dropped.
#[test]
fn a_download_that_is_dropped_makes_no_file_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("part");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (_, s3, sources) = reads_from_s3(dir.path()).await;
        let url = "s3://data/reads.fq";
        let etag = sources.head_async(url).await.unwrap().etag;
        let every = Duration::from_secs(1);
        s3.fail_next(Fault::Slow { piece: 1, every }, 1);
        let (let_go, busy) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || busy.recv());
        let download = sources.download(url, &etag, None, &dest);
        let some_time = Duration::from_millis(200);
        assert!(tokio::time::timeout(some_time, download).await.is_err());
        let _ = std::fs::remove_file(&dest);
        let_go.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        // Runs after anything the download left waiting for the thread.
        tokio::task::spawn_blocking(|| ()).await.unwrap();
    });
    assert!(!dest.exists(), "the file was made after the download ended");
}
