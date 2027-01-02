//! Image builds as a process of their own, with a history anyone can open
//! (ARCHITECTURE.md §6.7). A stand-in
//! executor builds, so no container runtime is needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, ImageRecipe, PinnedImage,
    env_lock_for,
};
use core_types::identity::EnvLock;
use core_types::plan::ResolvedEnv;
use core_types::reuse::Actor;
use engine::builds::{BuildState, Wanted};
use engine::run::Engine;
use tokio::sync::Notify;

/// Builds by writing a log and naming the image after its tag. Can be told
/// to fail, and to take a while.
#[derive(Debug, Default)]
struct StandIn {
    builds: AtomicUsize,
    /// Builds running now, and the most that ever ran at once.
    running: AtomicUsize,
    most_at_once: AtomicUsize,
    fail: bool,
    slow: bool,
    /// Hold each build until this many are running at once (at most 30 s),
    /// so a test of builds overlapping does not depend on timing.
    together: usize,
    /// The platform it builds for; `linux/amd64` if not given.
    platform: Option<&'static str>,
    /// Holds the build after it wrote its log until the test lets it go
    /// (at most 60 s), so the test sees it running however busy the machine.
    hold: Option<Arc<Notify>>,
    /// Holds saving the image in the same way.
    save_hold: Option<Arc<Notify>>,
}

#[async_trait]
impl Executor for StandIn {
    fn name(&self) -> &str {
        "stand-in"
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        Ok(env_lock_for(env))
    }

    async fn execute(
        &self,
        _req: ExecRequest,
        _cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        Ok(ExecOutcome::Exited { code: 0 })
    }

    async fn has_image(&self, _id: &str) -> Result<bool, ExecError> {
        Ok(true)
    }

    async fn save_image(&self, _id: &str, dest: &Path) -> Result<(), ExecError> {
        wait(self.save_hold.as_deref()).await;
        // An empty archive: two zero blocks.
        std::fs::write(dest, [0u8; 1024]).unwrap();
        Ok(())
    }

    async fn build_platform(&self) -> Result<String, ExecError> {
        Ok(self.platform.unwrap_or("linux/amd64").into())
    }

    async fn build_image(
        &self,
        recipe: &ImageRecipe,
        log: &Path,
    ) -> Result<PinnedImage, ExecError> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_at_once.fetch_max(now, Ordering::SeqCst);
        std::fs::write(log, "#5 RUN pixi install --locked\n#5 installed jq 1.7.1\n").unwrap();
        if self.slow {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while self.running.load(Ordering::SeqCst) < self.together
            && self.most_at_once.load(Ordering::SeqCst) < self.together
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        wait(self.hold.as_deref()).await;
        if self.fail {
            return Err(ExecError::Runtime(
                "pixi.lock does not match pixi.toml: run `pixi lock`".into(),
            ));
        }
        Ok(PinnedImage {
            digest: format!("sha256:{}", blake3::hash(recipe.tag.as_bytes()).to_hex()),
            platform: "linux/amd64".into(),
            pull_ref: None,
        })
    }
}

/// Waits until `hold` is notified, for at most 60 s; at once without one.
async fn wait(hold: Option<&Notify>) {
    if let Some(n) = hold {
        let _ = tokio::time::timeout(Duration::from_secs(60), n.notified()).await;
    }
}

fn wanted(lock: &str) -> Wanted {
    let files = BTreeMap::from([
        (
            "Dockerfile".to_owned(),
            format!("FROM x\n# {lock}\n").into_bytes(),
        ),
        (
            "pixi.toml".to_owned(),
            b"[dependencies]\njq = \"1.7.*\"\n".to_vec(),
        ),
        ("pixi.lock".to_owned(), lock.as_bytes().to_vec()),
    ]);
    Wanted {
        recipe: ImageRecipe {
            tag: format!("elrio-pixi:{}", blake3::hash(lock.as_bytes()).to_hex()),
            files,
        },
        folder: "env".into(),
        steps: vec!["count".parse().unwrap()],
        pipeline: Some("count".parse().unwrap()),
    }
}

async fn engine(root: &Path, db: &str, ex: Arc<StandIn>) -> Engine {
    Engine::open_local(root, db, ex, 2).await.unwrap()
}

#[tokio::test]
async fn a_build_records_who_asked_its_log_and_the_image_it_made() {
    let tmp = tempfile::tempdir().unwrap();
    let ex = Arc::new(StandIn::default());
    let engine = engine(tmp.path(), &testkit::fresh_db(), ex.clone()).await;
    let w = wanted("lock-1");

    let built = engine
        .ensure_built(std::slice::from_ref(&w), &Actor::Operator, &|_| {})
        .await
        .unwrap();
    let image = &built[&w.recipe.tag];

    let builds = engine.log().builds().list().await.unwrap();
    assert_eq!(builds.len(), 1, "{builds:?}");
    let b = &builds[0];
    assert_eq!(b.state, BuildState::Succeeded);
    assert_eq!(b.asked_by, Actor::Operator);
    assert_eq!(b.platform, "linux/amd64");
    assert_eq!(b.pipeline.as_ref().unwrap().as_str(), "count");
    assert_eq!(b.steps, vec!["count".parse().unwrap()]);
    assert_eq!(b.image.as_deref(), Some(image.digest.as_str()));
    assert!(b.host.is_some() && b.finished_ms.is_some());
    let log = engine.build_log(b.build).await.unwrap().unwrap();
    assert!(log.contains("installed jq 1.7.1"), "{log}");
}

#[tokio::test]
async fn two_requests_for_the_same_image_share_one_build() {
    let tmp = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let ex = Arc::new(StandIn {
        slow: true,
        ..Default::default()
    });
    // Two processes of one install, as far as the database can tell: one
    // store, two connections.
    let a = engine(tmp.path(), &db, ex.clone()).await;
    let b = engine(tmp.path(), &db, ex.clone()).await;
    let w = wanted("lock-2");
    let none = |_: &str| {};
    let (ra, rb, rc) = tokio::join!(
        a.ensure_built(std::slice::from_ref(&w), &Actor::Operator, &none),
        a.ensure_built(std::slice::from_ref(&w), &Actor::WebPage, &none),
        b.ensure_built(std::slice::from_ref(&w), &Actor::Operator, &none),
    );
    let (ra, rb, rc) = (ra.unwrap(), rb.unwrap(), rc.unwrap());
    assert_eq!(ra, rb);
    assert_eq!(ra, rc);
    assert_eq!(ex.builds.load(Ordering::SeqCst), 1);
    assert_eq!(a.log().builds().list().await.unwrap().len(), 1);

    // Asked again later: it is built already.
    b.ensure_built(std::slice::from_ref(&w), &Actor::Operator, &none)
        .await
        .unwrap();
    assert_eq!(ex.builds.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_build_keeps_its_log_and_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let ex = Arc::new(StandIn {
        fail: true,
        ..Default::default()
    });
    let engine = engine(tmp.path(), &testkit::fresh_db(), ex.clone()).await;
    let err = engine
        .ensure_built(&[wanted("lock-3")], &Actor::Operator, &|_| {})
        .await
        .unwrap_err()
        .to_string();
    let builds = engine.log().builds().list().await.unwrap();
    let b = &builds[0];
    assert_eq!(b.state, BuildState::Failed);
    assert!(
        err.contains(&b.build.to_string()) && err.contains("run `pixi lock`"),
        "{err}"
    );
    assert!(b.message.as_deref().unwrap().contains("run `pixi lock`"));
    let log = engine.build_log(b.build).await.unwrap().unwrap();
    assert!(log.contains("pixi install"), "{log}");

    // Asked again, it is built again: a failure is not remembered as a result.
    let _ = engine
        .ensure_built(&[wanted("lock-3")], &Actor::Operator, &|_| {})
        .await;
    assert_eq!(ex.builds.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn different_images_are_built_at_the_same_time() {
    let tmp = tempfile::tempdir().unwrap();
    let ex = Arc::new(StandIn {
        together: 3,
        ..Default::default()
    });
    let engine = engine(tmp.path(), &testkit::fresh_db(), ex.clone()).await;
    let built = engine
        .ensure_built(
            &[wanted("lock-4"), wanted("lock-5"), wanted("lock-6")],
            &Actor::Operator,
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!(built.len(), 3);
    // All three ran at once: each waited for the others, which could not
    // happen if they were built one after another.
    assert_eq!(ex.most_at_once.load(Ordering::SeqCst), 3);
}

/// A worker serving `db`'s queue `name` with its own stand-in, sharing the
/// orchestrator's store.
fn worker(
    root: &Path,
    db: &str,
    name: &str,
    id: &str,
    ex: Arc<StandIn>,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<engine::run::Result<engine::worker::WorkerStats>> {
    let (root, db, name, id) = (
        root.to_owned(),
        db.to_owned(),
        name.to_owned(),
        id.to_owned(),
    );
    tokio::spawn(async move {
        let eng = Engine::open_local(&root, &db, ex, 2).await.unwrap();
        let queue = Arc::new(engine::queue::PgQueue::connect(&db, &name).await.unwrap());
        let cfg = engine::worker::WorkerConfig {
            id,
            lease: Duration::from_secs(30),
            max_claims: 3,
            concurrency: 2,
            cpus: 8,
            memory_mb: None,
            poll: Duration::from_millis(100),
            idle_exit: None,
            placement: engine::queue::Placement::Fifo,
            takes: engine::queue::Takes::Any,
            cloud: None,
        };
        engine::worker::run_worker(eng, queue, cfg, stop).await
    })
}

async fn orchestrator(root: &Path, db: &str, name: &str, ex: Arc<StandIn>) -> Engine {
    let queue = Arc::new(engine::queue::PgQueue::connect(db, name).await.unwrap());
    let dispatcher = engine::queue::QueueDispatcher::new(queue, Duration::from_millis(100));
    engine(root, db, ex).await.with_dispatcher(dispatcher)
}

#[tokio::test]
async fn a_build_runs_on_a_worker_and_records_which() {
    let tmp = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let name = format!("builds-{}", ulid::Ulid::generate());
    let here = Arc::new(StandIn::default());
    let there = Arc::new(StandIn::default());
    let stop = CancellationToken::new();
    let w = worker(
        tmp.path(),
        &db,
        &name,
        "worker-1",
        there.clone(),
        stop.clone(),
    );
    let orch = orchestrator(tmp.path(), &db, &name, here.clone()).await;

    let wanted = wanted("lock-7");
    let built = orch
        .ensure_built(std::slice::from_ref(&wanted), &Actor::Operator, &|_| {})
        .await
        .unwrap();
    stop.cancel();
    w.await.unwrap().unwrap();

    assert_eq!(
        here.builds.load(Ordering::SeqCst),
        0,
        "the orchestrator never builds"
    );
    assert_eq!(there.builds.load(Ordering::SeqCst), 1);
    let b = &orch.log().builds().list().await.unwrap()[0];
    assert_eq!(b.state, BuildState::Succeeded);
    assert!(b.host.as_deref().unwrap().contains("worker-1"), "{b:?}");
    assert_eq!(
        b.image.as_deref(),
        Some(built[&wanted.recipe.tag].digest.as_str())
    );
    let log = orch.build_log(b.build).await.unwrap().unwrap();
    assert!(log.contains("installed jq 1.7.1"), "{log}");
}

#[tokio::test]
async fn a_worker_builds_only_for_its_own_platform() {
    let tmp = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let name = format!("builds-{}", ulid::Ulid::generate());
    // The orchestrator plans for Intel; the only worker is ARM.
    let there = Arc::new(StandIn {
        platform: Some("linux/arm64"),
        ..Default::default()
    });
    let stop = CancellationToken::new();
    let w = worker(
        tmp.path(),
        &db,
        &name,
        "worker-arm",
        there.clone(),
        stop.clone(),
    );
    let orch = orchestrator(tmp.path(), &db, &name, Arc::new(StandIn::default())).await;

    let err = orch
        .ensure_built(&[wanted("lock-8")], &Actor::Operator, &|_| {})
        .await
        .unwrap_err()
        .to_string();
    stop.cancel();
    w.await.unwrap().unwrap();
    assert!(
        err.contains("linux/amd64") && err.contains("linux/arm64"),
        "{err}"
    );
    assert_eq!(there.builds.load(Ordering::SeqCst), 0);
    let b = &orch.log().builds().list().await.unwrap()[0];
    assert_eq!(b.state, BuildState::Failed);
}

#[tokio::test]
async fn a_builds_log_can_be_read_while_it_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let name = format!("builds-{}", ulid::Ulid::generate());
    let hold = Arc::new(Notify::new());
    let there = Arc::new(StandIn {
        hold: Some(hold.clone()),
        ..Default::default()
    });
    let stop = CancellationToken::new();
    let w = worker(tmp.path(), &db, &name, "worker-1", there, stop.clone());
    let orch = orchestrator(tmp.path(), &db, &name, Arc::new(StandIn::default())).await;
    let reader = engine(tmp.path(), &db, Arc::new(StandIn::default())).await;

    let wanted = [wanted("lock-9")];
    let building = orch.ensure_built(&wanted, &Actor::Operator, &|_| {});
    let follow = async {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            assert!(std::time::Instant::now() < deadline, "never saw the log");
            if let Some(b) = reader.log().builds().list().await.unwrap().first()
                && let Some(d) = reader.build_detail(b.build).await.unwrap()
                && d.build.state == BuildState::Building
                && d.log.contains("installed jq 1.7.1")
            {
                hold.notify_one();
                return b.build;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (built, id) = tokio::join!(building, follow);
    built.unwrap();
    stop.cancel();
    w.await.unwrap().unwrap();
    // Once it ended, the saved log is the one shown.
    let d = reader.build_detail(id).await.unwrap().unwrap();
    assert_eq!(d.build.state, BuildState::Succeeded);
    assert!(d.log.contains("installed jq 1.7.1"), "{}", d.log);
}

#[tokio::test]
async fn a_builds_log_says_while_its_image_is_saved_and_kept_in_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let name = format!("builds-{}", ulid::Ulid::generate());
    // The build tool is quick, and saving its image takes a while, as a
    // large image does.
    let hold = Arc::new(Notify::new());
    let there = Arc::new(StandIn {
        save_hold: Some(hold.clone()),
        ..Default::default()
    });
    let stop = CancellationToken::new();
    let w = worker(tmp.path(), &db, &name, "worker-1", there, stop.clone());
    let orch = orchestrator(tmp.path(), &db, &name, Arc::new(StandIn::default())).await;
    let reader = engine(tmp.path(), &db, Arc::new(StandIn::default())).await;

    let wanted = [wanted("lock-10")];
    let building = orch.ensure_built(&wanted, &Actor::Operator, &|_| {});
    let follow = async {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "never saw the image being saved"
            );
            if let Some(b) = reader.log().builds().list().await.unwrap().first()
                && let Some(d) = reader.build_detail(b.build).await.unwrap()
                && d.build.state == BuildState::Building
                && d.log.contains("Saving the image")
            {
                hold.notify_one();
                return b.build;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let (built, id) = tokio::join!(building, follow);
    built.unwrap();
    stop.cancel();
    w.await.unwrap().unwrap();
    let d = reader.build_detail(id).await.unwrap().unwrap();
    assert_eq!(d.build.state, BuildState::Succeeded);
    let log = d.log;
    let tool = log.find("installed jq 1.7.1").unwrap();
    let saving = log.find("Saving the image").unwrap();
    let kept = log.find("Kept the image in the store").unwrap();
    assert!(tool < saving && saving < kept, "{log}");
}
