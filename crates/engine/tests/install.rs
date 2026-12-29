//! One store per install (ARCHITECTURE.md §5.3): each machine's local copy
//! of the store belongs to the install too, and is checked before it is
//! used, as `elrio worker` opens it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use cas::{BlobStore, LocalStore, LogStore, Marked, RemoteStore, Scope};
use core_types::Digest;
use core_types::ids::{AttemptId, RunId};
use core_types::logs::{LogFile, LogKey, Stream};
use engine::install::Places;
use engine::run::Engine;
use executor_local::ProcessExecutor;
use object_store::memory::InMemory;

async fn open(
    cache: &Path,
    bucket: &Arc<InMemory>,
    db: &str,
    limit: Option<u64>,
) -> engine::run::Result<Engine> {
    let remote = RemoteStore::new(bucket.clone(), "p", cache.join("tmp").join("download")).unwrap();
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    Engine::open_remote(cache, remote, limit, db, ex, 4).await
}

#[tokio::test]
async fn a_worker_cache_that_belongs_to_another_install_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");

    // Install A's worker: its bucket, and this machine's cache, which holds
    // a file afterwards.
    let (db_a, bucket_a) = (testkit::fresh_db(), Arc::new(InMemory::new()));
    let a = open(&cache, &bucket_a, &db_a, None).await.unwrap();
    let a_id = a.log().install_id().await.unwrap();
    drop(a);
    let kept = LocalStore::open(&cache)
        .unwrap()
        .put_bytes(b"a result install A's worker kept".to_vec())
        .await
        .unwrap()
        .digest;
    let cached = LocalStore::open(&cache).unwrap();
    assert!(cached.has(&kept).await.unwrap());

    // Install B, with a bucket of its own, on the same machine. A cache
    // limit of 0 would empty the cache if it were opened.
    let (db_b, bucket_b) = (testkit::fresh_db(), Arc::new(InMemory::new()));
    let err = open(&cache, &bucket_b, &db_b, Some(0))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(&format!(
            "this machine's cache {} belongs to another install ({a_id})",
            std::fs::canonicalize(&cache).unwrap().display()
        )),
        "{err}"
    );
    assert!(
        err.contains("point `--store` at a folder of your own"),
        "{err}"
    );

    // Nothing was removed from the cache, and B's bucket was not claimed.
    assert!(cached.has(&kept).await.unwrap(), "the cache was emptied");
    let b = RemoteStore::new(bucket_b.clone(), "p", tmp.path().join("dl")).unwrap();
    assert_eq!(
        b.read_marker().await.unwrap(),
        None,
        "B's bucket was claimed"
    );
    assert!(!b.holds_files().await.unwrap());

    // Install A's worker still opens it.
    open(&cache, &bucket_a, &db_a, Some(0)).await.unwrap();
}

fn executor() -> Arc<ProcessExecutor> {
    Arc::new(ProcessExecutor::new("/bin:/usr/bin"))
}

/// Opens `store` with S3 off.
async fn open_local(store: &Path, db: &str) -> engine::run::Result<Engine> {
    Engine::open(store, None, db, executor(), 4).await
}

/// What a run on a laptop without S3 leaves in its store: a result, a saved
/// log and an imported input.
struct Kept {
    run: RunId,
    result: Digest,
    input: Digest,
    log: LogKey,
}

async fn leave_results(store: &Path) -> Kept {
    let store = LocalStore::open(store).unwrap();
    let run = RunId::new();
    let put = |scope, bytes: &str| {
        let area = store.scoped(scope);
        let bytes = bytes.as_bytes().to_vec();
        async move { area.put_bytes(bytes).await.unwrap().digest }
    };
    let result = put(Scope::Run(run), "gene counts").await;
    let input = put(Scope::Imports, "reads").await;
    let log = LogKey::new(
        run,
        "count".parse().unwrap(),
        AttemptId::new(),
        LogFile::Stream(Stream::Stdout),
    );
    store.put_log(&log, b"a log".to_vec()).await.unwrap();
    Kept {
        run,
        result,
        input,
        log,
    }
}

impl Kept {
    async fn is_in(&self, blobs: &dyn BlobStore, logs: &dyn LogStore) -> bool {
        let own = blobs.scoped(Scope::Run(self.run));
        own.has(&self.result).await.unwrap()
            && blobs.scoped(Scope::Imports).has(&self.input).await.unwrap()
            && logs.get_log(&self.log).await.is_ok()
    }
}

fn bucket_view(bucket: &Arc<InMemory>, tmp: &Path) -> RemoteStore {
    RemoteStore::new(bucket.clone(), "p", tmp.join("download")).unwrap()
}

#[tokio::test]
async fn turning_on_s3_never_deletes_the_only_copy_of_results() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    drop(open_local(&store, &db).await.unwrap());
    let kept = leave_results(&store).await;

    // A cache limit of 0 would delete every file as the cache is opened.
    let err = open(&store, &bucket, &db, Some(0))
        .await
        .expect_err("S3 was turned on over results that are nowhere else")
        .to_string();
    assert!(err.contains("holds 3 files"), "{err}");
    assert!(err.contains("store copy-to-s3"), "{err}");
    let local = LocalStore::open(&store).unwrap();
    assert!(kept.is_in(&local, &local).await, "results were deleted");
    // Nothing was written to the bucket, and the folder works as before.
    assert!(
        !bucket_view(&bucket, tmp.path())
            .holds_files()
            .await
            .unwrap()
    );
    assert_eq!(
        bucket_view(&bucket, tmp.path())
            .read_marker()
            .await
            .unwrap(),
        None
    );
    open_local(&store, &db).await.unwrap();
}

#[tokio::test]
async fn results_from_before_folders_had_a_role_are_kept_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    drop(open_local(&store, &db).await.unwrap());
    let kept = leave_results(&store).await;
    // As an earlier elrio left it.
    std::fs::remove_file(store.join("role.json")).unwrap();
    open(&store, &Arc::new(InMemory::new()), &db, Some(0))
        .await
        .expect_err("S3 was turned on over results that are nowhere else");
    let local = LocalStore::open(&store).unwrap();
    assert!(kept.is_in(&local, &local).await, "results were deleted");
}

#[tokio::test]
async fn a_worker_cache_from_before_folders_had_a_role_still_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let (cache, db) = (tmp.path().join("cache"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    drop(open(&cache, &bucket, &db, None).await.unwrap());
    // Half written when the worker's machine stopped: here, not in S3.
    LocalStore::open(&cache)
        .unwrap()
        .put_bytes(b"not uploaded".to_vec())
        .await
        .unwrap();
    std::fs::remove_file(cache.join("role.json")).unwrap();
    open(&cache, &bucket, &db, None).await.unwrap();
}

#[tokio::test]
async fn results_made_with_s3_off_for_a_while_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    drop(open(&store, &bucket, &db, None).await.unwrap());
    // Opened with S3 off, but nothing made: S3 can be turned on again.
    drop(open_local(&store, &db).await.unwrap());
    drop(open(&store, &bucket, &db, Some(0)).await.unwrap());

    drop(open_local(&store, &db).await.unwrap());
    let kept = leave_results(&store).await;
    open(&store, &bucket, &db, Some(0))
        .await
        .expect_err("S3 was turned on over results that are nowhere else");
    let local = LocalStore::open(&store).unwrap();
    assert!(kept.is_in(&local, &local).await, "results were deleted");
}

#[tokio::test]
async fn copying_results_to_s3_lets_it_be_turned_on() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    let engine = open_local(&store, &db).await.unwrap();
    let install = engine.log().install();
    let kept = leave_results(&store).await;
    let places = || Places {
        local: LocalStore::open(&store).unwrap(),
        remote: Some(bucket_view(&bucket, tmp.path())),
    };

    // Not while anything may still write results here.
    let err = places()
        .copy_to_s3(&install, &|_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("is using"), "{err}");
    drop(engine);

    // A damaged file is never copied as if it were good.
    let damaged = LocalStore::open(&store)
        .unwrap()
        .with_scope(Scope::Run(kept.run))
        .blob_path(&kept.result);
    let good = std::fs::read(&damaged).unwrap();
    let write = |bytes: &[u8]| {
        std::fs::remove_file(&damaged).unwrap();
        std::fs::write(&damaged, bytes).unwrap();
    };
    write(b"damaged");
    let err = places()
        .copy_to_s3(&install, &|_| {})
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&kept.result.to_hex()), "{err}");
    open(&store, &bucket, &db, Some(0))
        .await
        .expect_err("one result is still only here");
    write(&good);

    let copied = places().copy_to_s3(&install, &|_| {}).await.unwrap();
    assert!(copied.files >= 1, "{copied:?}");
    let remote = bucket_view(&bucket, tmp.path());
    assert!(kept.is_in(&remote, &remote).await);
    open(&store, &bucket, &db, Some(0)).await.unwrap();
    // Copying again finds nothing to do.
    let again = places().copy_to_s3(&install, &|_| {}).await.unwrap();
    assert_eq!(again.files, 0);
}

#[tokio::test]
async fn results_in_an_old_store_without_saved_logs_are_kept_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    drop(open_local(&store, &db).await.unwrap());
    let result = LocalStore::open(&store)
        .unwrap()
        .put_bytes(b"gene counts".to_vec())
        .await
        .unwrap()
        .digest;
    // As an earlier elrio left it: only the history says it was the store.
    std::fs::remove_file(store.join("role.json")).unwrap();
    open(&store, &Arc::new(InMemory::new()), &db, Some(0))
        .await
        .expect_err("S3 was turned on over results that are nowhere else");
    let local = LocalStore::open(&store).unwrap();
    assert!(local.has(&result).await.unwrap(), "results were deleted");
}

#[tokio::test]
async fn a_folder_in_use_with_s3_is_not_opened_without_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    // Such as a worker, which deletes files here to make room.
    let worker = open(&store, &bucket, &db, Some(0)).await.unwrap();
    let err = open_local(&store, &db)
        .await
        .expect_err("results would be written where the worker deletes files")
        .to_string();
    assert!(err.contains("as its cache of results in S3"), "{err}");
    assert!(err.contains("--cas"), "{err}");
    // Others may use it as a cache too, and once all have stopped it can be
    // the store.
    let second = open(&store, &bucket, &db, Some(0)).await.unwrap();
    drop((worker, second));
    open_local(&store, &db).await.unwrap();
}

#[tokio::test]
async fn a_cache_being_copied_to_s3_does_not_become_the_store_meanwhile() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    let bucket = Arc::new(InMemory::new());
    let engine = open(&store, &bucket, &db, None).await.unwrap();
    let install = engine.log().install();
    drop(engine);
    leave_results(&store).await;
    let places = Places {
        local: LocalStore::open(&store).unwrap(),
        remote: Some(bucket_view(&bucket, tmp.path())),
    };
    // Another command opens the folder without S3 as the copy starts.
    let opened = std::sync::OnceLock::new();
    places
        .copy_to_s3(&install, &|_| {
            opened.get_or_init(|| {
                let (store, db) = (store.clone(), db.clone());
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Runtime::new().unwrap();
                    rt.block_on(async { open_local(&store, &db).await.map(drop) })
                        .map_err(|e| e.to_string())
                })
                .join()
                .unwrap()
            });
        })
        .await
        .unwrap();
    let err = opened.get().unwrap().as_ref().unwrap_err();
    assert!(err.contains("as its cache of results in S3"), "{err}");
}

/// Changes what may be done with everything directly in `dir`, and `dir`.
#[cfg(unix)]
fn chmod(dir: &Path, file: u32, folder: u32) {
    use std::os::unix::fs::PermissionsExt;
    let set = |p: &Path, mode| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set(dir, 0o755);
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        set(&path, if path.is_dir() { folder } else { file });
    }
    set(dir, folder);
}

/// As a second account on the machine sees a store it may only read. (Root
/// may write anywhere, so as root this proves nothing.)
#[cfg(unix)]
#[tokio::test]
async fn a_store_that_can_only_be_read_still_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, db) = (tmp.path().join("store"), testkit::fresh_db());
    drop(open_local(&store, &db).await.unwrap());
    let kept = leave_results(&store).await;
    let opens = || async {
        chmod(&store, 0o444, 0o555);
        let opened = open_local(&store, &db).await;
        let found = match &opened {
            Ok(e) => {
                kept.is_in(e.blobs(), &LocalStore::open(&store).unwrap())
                    .await
            }
            Err(_) => false,
        };
        chmod(&store, 0o644, 0o755);
        opened.map(|_| found).map_err(|e| e.to_string())
    };
    assert_eq!(opens().await, Ok(true));
    // Nor does it matter that an earlier elrio was the last to write here.
    std::fs::remove_file(store.join("role.json")).unwrap();
    std::fs::remove_file(store.join("store.lock")).unwrap();
    assert_eq!(opens().await, Ok(true));
}
