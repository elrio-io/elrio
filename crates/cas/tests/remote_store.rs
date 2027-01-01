//! RemoteStore against an in-memory object store (always) and against S3
//! (when `ELRIO_TEST_S3` is set; see CLAUDE.md for the LocalStack setup).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use cas::tree::{materialise_dir, put_dir};
use cas::{BlobStore, CasError, RemoteStore};
use core_types::Digest;

fn in_memory(tmp: &std::path::Path) -> RemoteStore {
    RemoteStore::new(
        Arc::new(object_store::memory::InMemory::new()),
        "test",
        tmp.join("dl"),
    )
    .unwrap()
}

fn s3(tmp: &std::path::Path) -> Option<RemoteStore> {
    // With ELRIO_TEST_S3 only.
    let base = testkit::s3_base()?;
    // A fresh prefix per test keeps runs independent.
    let url = format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate());
    Some(RemoteStore::s3(&url, tmp.join("dl")).unwrap())
}

async fn suite(store: RemoteStore, tmp: &std::path::Path) {
    let store = Arc::new(store);

    // Round trip and idempotence.
    let r = store.put_bytes(b"hello\n".to_vec()).await.unwrap();
    assert_eq!(r.digest, Digest::of_blob(b"hello\n"));
    assert!(r.created);
    assert!(store.has(&r.digest).await.unwrap());
    assert_eq!(store.read_verified(&r.digest).await.unwrap(), b"hello\n");
    assert!(!store.put_bytes(b"hello\n".to_vec()).await.unwrap().created);

    // Files, including a multipart upload; mismatches store nothing.
    let small = tmp.join("small");
    std::fs::write(&small, b"data").unwrap();
    let err = store
        .put_file(&small, Some(Digest::of_blob(b"x")))
        .await
        .unwrap_err();
    assert!(matches!(err, CasError::DigestMismatch { .. }));
    assert!(!store.has(&Digest::of_blob(b"data")).await.unwrap());
    let big = tmp.join("big");
    let big_bytes: Vec<u8> = (0..40 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&big, &big_bytes).unwrap();
    let rb = store.put_file(&big, None).await.unwrap();
    assert_eq!(rb.digest, Digest::of_blob(&big_bytes));
    assert_eq!(rb.size, big_bytes.len() as u64);

    // Materialise: verified download, read-only modes, missing blobs.
    let dest = tmp.join("big.out");
    store.materialise(&rb.digest, &dest, false).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), big_bytes);
    assert_eq!(
        std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o444
    );
    let exe = tmp.join("exe");
    store.materialise(&r.digest, &exe, true).await.unwrap();
    assert_eq!(
        std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
        0o555
    );
    let missing = Digest::of_blob(b"nope");
    assert!(matches!(
        store.materialise(&missing, &tmp.join("m"), false).await,
        Err(CasError::NotFound(_))
    ));
    assert!(matches!(
        store.open(&missing).await,
        Err(CasError::NotFound(_))
    ));

    // Directories.
    let d = tmp.join("dir");
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("a.txt"), "A").unwrap();
    std::fs::write(d.join("sub/b.txt"), "B").unwrap();
    let stored = put_dir(store.as_ref(), &d).await.unwrap();
    materialise_dir(store.as_ref(), &stored.digest, &tmp.join("dir.out"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(tmp.join("dir.out/sub/b.txt")).unwrap(),
        "B"
    );
}

#[tokio::test]
async fn in_memory_backend() {
    let tmp = tempfile::tempdir().unwrap();
    suite(in_memory(tmp.path()), tmp.path()).await;
}

#[tokio::test]
async fn s3_backend() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(store) = s3(tmp.path()) else { return };
    suite(store, tmp.path()).await;
}

#[tokio::test]
async fn cached_store_downloads_once_and_keeps_what_it_produces() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = Arc::new(object_store::memory::InMemory::new());
    let open = |name: &str| {
        let root = tmp.path().join(name);
        let remote = Arc::new(RemoteStore::new(shared.clone(), "p", root.join("dl")).unwrap());
        cas::CachedStore::new(
            cas::LocalStore::open(&root).unwrap(),
            remote.clone(),
            remote,
        )
    };
    let (a, b) = (open("a"), open("b"));

    // A produces a blob: uploaded once, kept locally, never downloaded by A.
    let src = tmp.path().join("f");
    std::fs::write(&src, vec![9u8; 100_000]).unwrap();
    let r = a.put_file(&src, None).await.unwrap();
    a.materialise(&r.digest, &tmp.path().join("a-out"), false)
        .await
        .unwrap();
    assert_eq!(
        a.stats(),
        cas::TransferStats {
            downloaded: 0,
            uploaded: 100_000
        }
    );
    assert_eq!(a.cached(&[r.digest]), vec![(r.digest, 100_000)]);

    // B needs it: one download, then served from B's cache.
    assert!(b.has(&r.digest).await.unwrap(), "has() asks the remote");
    assert!(b.cached(&[r.digest]).is_empty());
    b.materialise(&r.digest, &tmp.path().join("b1"), false)
        .await
        .unwrap();
    b.materialise(&r.digest, &tmp.path().join("b2"), false)
        .await
        .unwrap();
    assert_eq!(b.read_verified(&r.digest).await.unwrap().len(), 100_000);
    assert_eq!(b.stats().downloaded, 100_000, "downloaded exactly once");
}

#[tokio::test]
async fn a_large_blob_is_streamed_without_being_kept_here() {
    use tokio::io::AsyncReadExt;
    let tmp = tempfile::tempdir().unwrap();
    let shared = Arc::new(object_store::memory::InMemory::new());
    let root = tmp.path().join("server");
    let remote = Arc::new(RemoteStore::new(shared.clone(), "p", root.join("dl")).unwrap());
    let server = cas::CachedStore::new(
        cas::LocalStore::open(&root).unwrap(),
        remote.clone(),
        remote.clone(),
    );
    let large = vec![7u8; 3 << 20];
    let d = remote.put_bytes(large.clone()).await.unwrap().digest;
    // Its start, then all of it.
    let mut start = vec![0u8; 1 << 20];
    let mut reader = server.stream(&d).await.unwrap();
    reader.read_exact(&mut start).await.unwrap();
    assert!(start.iter().all(|b| *b == 7));
    drop(reader);
    let mut whole = Vec::new();
    let mut reader = server.stream(&d).await.unwrap();
    reader.read_to_end(&mut whole).await.unwrap();
    assert!(whole == large);
    assert!(server.cached(&[d]).is_empty(), "nothing is kept here");
    assert_eq!(server.stats().downloaded, 0);

    // Someone changed it in the bucket: its reader must not take it for the
    // file that was asked for, even by counting the bytes.
    use object_store::ObjectStoreExt;
    let hex = d.to_hex();
    let key = format!("p/cas/{}/{}/{hex}", &hex[..2], &hex[2..4]);
    let key = object_store::path::Path::from(key);
    shared.head(&key).await.unwrap();
    shared.put(&key, vec![8u8; 3 << 20].into()).await.unwrap();
    let mut reader = server.stream(&d).await.unwrap();
    whole.clear();
    let e = reader.read_to_end(&mut whole).await.unwrap_err();
    assert!(e.to_string().contains("corrupt"), "{e}");
    assert!(whole.len() < large.len(), "all {} bytes", whole.len());
    // Of a small one, nothing is handed on.
    let small = remote
        .put_bytes(b"12 lines\n".to_vec())
        .await
        .unwrap()
        .digest;
    let hex = small.to_hex();
    let key = format!("p/cas/{}/{}/{hex}", &hex[..2], &hex[2..4]);
    let key = object_store::path::Path::from(key);
    shared
        .put(&key, b"99 lines\n".to_vec().into())
        .await
        .unwrap();
    whole.clear();
    let mut reader = server.stream(&small).await.unwrap();
    assert!(reader.read_to_end(&mut whole).await.is_err());
    assert_eq!(whole, b"");

    // One that is here already is read here.
    let here = server.put_bytes(b"here".to_vec()).await.unwrap().digest;
    whole.clear();
    let mut reader = server.stream(&here).await.unwrap();
    reader.read_to_end(&mut whole).await.unwrap();
    assert_eq!(whole, b"here");
}

#[tokio::test]
async fn cache_limit_evicts_least_recently_used_and_redownloads() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = Arc::new(object_store::memory::InMemory::new());
    let root = tmp.path().join("node");
    let open = |limit: u64| {
        let remote = Arc::new(RemoteStore::new(shared.clone(), "p", root.join("dl")).unwrap());
        cas::CachedStore::with_limit(
            cas::LocalStore::open(&root).unwrap(),
            remote.clone(),
            remote,
            Some(limit),
        )
    };
    let blob = |n: u8| vec![n; 100_000];
    let store = open(250_000);

    let a = store.put_bytes(blob(1)).await.unwrap().digest;
    let b = store.put_bytes(blob(2)).await.unwrap().digest;
    // Touch `a`, so `b` is now the least recently used.
    let staged = tmp.path().join("staged-a");
    store.materialise(&a, &staged, false).await.unwrap();
    let c = store.put_bytes(blob(3)).await.unwrap().digest;

    // 300 KB > 250 KB: evict down to 90% (225 KB), i.e. drop `b` only.
    assert_eq!(
        store
            .cached(&[a, b, c])
            .iter()
            .map(|x| x.0)
            .collect::<Vec<_>>(),
        vec![a, c]
    );
    assert_eq!(store.local_bytes(), 200_000);
    assert_eq!(store.drain_evicted(), vec![(None, b)]);
    assert!(store.drain_evicted().is_empty());

    // Eviction is local only: `b` is still in the remote and comes back on demand.
    assert!(store.has(&b).await.unwrap());
    let before = store.stats().downloaded;
    assert_eq!(store.read_verified(&b).await.unwrap(), blob(2));
    assert_eq!(store.stats().downloaded - before, 100_000);

    // A staged input is a hardlink: it survives its cache copy being evicted.
    store.put_bytes(blob(4)).await.unwrap();
    store.put_bytes(blob(5)).await.unwrap();
    assert!(store.cached(&[a]).is_empty(), "a was evicted");
    assert_eq!(std::fs::read(&staged).unwrap(), blob(1));

    // Reopening with a smaller limit adopts what is on disk and enforces it.
    drop(store);
    let small = open(150_000);
    assert!(small.local_bytes() <= 135_000, "{}", small.local_bytes());
}

fn log_key(file: core_types::logs::LogFile) -> core_types::logs::LogKey {
    core_types::logs::LogKey::new(
        core_types::ids::RunId::new(),
        "star[WT_REP1]".parse().unwrap(),
        core_types::ids::AttemptId::new(),
        file,
    )
}

/// Saved-log checks for one backend; `raw` reads objects behind the store.
async fn log_suite(store: &RemoteStore, raw: &dyn object_store::ObjectStore, prefix: &str) {
    use cas::{LogStore, PutLog};
    use core_types::logs::{LogFile, Stream};
    use object_store::{Attribute, ObjectStoreExt};

    // Never overwritten.
    let key = log_key(LogFile::Stream(Stream::Stderr));
    let first = cas::gz::compress(b"first\n");
    assert_eq!(
        store.put_log(&key, first.clone()).await.unwrap(),
        PutLog::Created
    );
    let second = cas::gz::compress(b"second\n");
    assert_eq!(store.put_log(&key, second).await.unwrap(), PutLog::Exists);

    // Reads back through the store, as gzip (or plain text if a client
    // decompressed it), and either decodes to what was written.
    let got = store.get_log(&key).await.unwrap();
    assert_eq!(cas::gz::decompress(&got).unwrap(), b"first\n");

    // Labelled as gzip-encoded text, so a browser shows it as text.
    let path = object_store::path::Path::from(format!("{prefix}/{}", key.path()));
    let res = raw.get(&path).await.unwrap();
    let attr = |a: &Attribute| res.attributes.get(a).map(|v| v.as_ref().to_owned());
    assert_eq!(attr(&Attribute::ContentEncoding).as_deref(), Some("gzip"));
    assert_eq!(
        attr(&Attribute::ContentType).as_deref(),
        Some("text/plain; charset=utf-8")
    );
    let readings = log_key(LogFile::Readings);
    store
        .put_log(&readings, cas::gz::compress(b"{}\n"))
        .await
        .unwrap();
    let path = object_store::path::Path::from(format!("{prefix}/{}", readings.path()));
    let res = raw.get(&path).await.unwrap();
    assert_eq!(
        res.attributes
            .get(&Attribute::ContentType)
            .map(|v| v.as_ref().to_owned())
            .as_deref(),
        Some("application/x-ndjson")
    );

    // A missing log is not found.
    let missing = log_key(LogFile::Stream(Stream::Stdout));
    assert!(matches!(
        store.get_log(&missing).await.unwrap_err(),
        CasError::LogNotFound(_)
    ));
}

#[tokio::test]
async fn a_saved_log_is_never_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = Arc::new(object_store::memory::InMemory::new());
    let store = RemoteStore::new(raw.clone(), "test", tmp.path().join("dl")).unwrap();
    log_suite(&store, raw.as_ref(), "test").await;
}

#[tokio::test]
async fn a_saved_log_in_s3_is_labelled_as_gzip_encoded_text() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((store, raw, prefix)) = s3_raw(tmp.path()) else {
        return;
    };
    log_suite(&store, raw.as_ref(), &prefix).await;
}

#[tokio::test]
async fn a_saved_log_reads_back_through_the_s3_store() {
    use cas::LogStore;
    use core_types::logs::{LogFile, Stream};
    let tmp = tempfile::tempdir().unwrap();
    let Some((store, _raw, _prefix)) = s3_raw(tmp.path()) else {
        return;
    };
    let text = "line one\nline two\n".repeat(1000);
    let key = log_key(LogFile::Stream(Stream::Stdout));
    store
        .put_log(&key, cas::gz::compress(text.as_bytes()))
        .await
        .unwrap();
    let got = store.get_log(&key).await.unwrap();
    let plain = cas::gz::decompress(&got).unwrap();
    assert_eq!(Digest::of_blob(&plain), Digest::of_blob(text.as_bytes()));
}

/// An S3 store and the raw object store behind it, under a fresh prefix.
fn s3_raw(
    tmp: &std::path::Path,
) -> Option<(RemoteStore, Arc<dyn object_store::ObjectStore>, String)> {
    // With ELRIO_TEST_S3 only.
    let base = testkit::s3_base()?;
    let rest = base.trim_end_matches('/').strip_prefix("s3://").unwrap();
    let (bucket, base_prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let prefix = [base_prefix, &ulid::Ulid::generate().to_string()]
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    let raw: Arc<dyn object_store::ObjectStore> = Arc::new(
        object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(bucket)
            .with_conditional_put(object_store::aws::S3ConditionalPut::ETagMatch)
            .build()
            .unwrap(),
    );
    let store = RemoteStore::new(raw.clone(), &prefix, tmp.join("dl")).unwrap();
    Some((store, raw, prefix))
}

#[tokio::test]
async fn a_saved_log_bypasses_the_machines_local_copy() {
    use cas::LogStore;
    use core_types::logs::{LogFile, Stream};
    let tmp = tempfile::tempdir().unwrap();
    let shared = Arc::new(object_store::memory::InMemory::new());
    let open = |name: &str| {
        let root = tmp.path().join(name);
        let remote = Arc::new(RemoteStore::new(shared.clone(), "p", root.join("dl")).unwrap());
        cas::CachedStore::new(
            cas::LocalStore::open(&root).unwrap(),
            remote.clone(),
            remote,
        )
    };
    let (a, b) = (open("a"), open("b"));
    let key = log_key(LogFile::Stream(Stream::Stderr));
    a.put_log(&key, cas::gz::compress(b"warn\n")).await.unwrap();
    // Nothing kept under A's own root; B, another machine, reads it.
    assert!(!tmp.path().join("a").join("logs").exists());
    let got = b.get_log(&key).await.unwrap();
    assert_eq!(cas::gz::decompress(&got).unwrap(), b"warn\n");
    assert_eq!(
        a.stats().uploaded,
        0,
        "logs are not counted as blob transfers"
    );
}

fn run_scope() -> cas::Scope {
    cas::Scope::Run(core_types::ids::RunId::new())
}

/// Random bytes, so that neither S3 nor a cache can shortcut them.
fn noise(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut x = blake3::hash(&(len as u64).to_le_bytes());
    while out.len() < len {
        out.extend_from_slice(x.as_bytes());
        x = blake3::hash(x.as_bytes());
    }
    out.truncate(len);
    out
}

async fn areas_suite(store: RemoteStore) {
    let (a, b) = (run_scope(), run_scope());
    // A run's blobs are under its own place, and an old shared blob is
    // still readable from any area.
    let r = store
        .scoped(a)
        .put_bytes(b"run a\n".to_vec())
        .await
        .unwrap();
    assert!(store.scoped(a).has(&r.digest).await.unwrap());
    assert!(!store.scoped(b).has(&r.digest).await.unwrap());
    assert!(!store.has(&r.digest).await.unwrap());
    let old = store.put_bytes(b"old\n".to_vec()).await.unwrap();
    assert_eq!(
        store.scoped(b).read_verified(&old.digest).await.unwrap(),
        b"old\n"
    );

    // A copy survives deleting its source.
    let copy = store.scoped(b).copy_in(a, &r.digest).await.unwrap();
    assert!(copy.created);
    assert!(!store.scoped(b).copy_in(a, &r.digest).await.unwrap().created);
    assert_eq!(
        store.scoped(b).read_verified(&r.digest).await.unwrap(),
        b"run a\n"
    );
}

#[tokio::test]
async fn a_runs_blobs_are_under_its_own_place_in_a_remote_store() {
    let tmp = tempfile::tempdir().unwrap();
    areas_suite(in_memory(tmp.path())).await;
}

#[tokio::test]
async fn a_runs_blobs_are_under_its_own_place_in_s3() {
    let tmp = tempfile::tempdir().unwrap();
    if let Some(s) = s3(tmp.path()) {
        areas_suite(s).await;
    }
}

#[tokio::test]
async fn a_copy_survives_deleting_its_source_in_a_remote_store() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = Arc::new(object_store::memory::InMemory::new());
    let store = RemoteStore::new(raw.clone(), "p", tmp.path().join("dl")).unwrap();
    let (a, b) = (run_scope(), run_scope());
    let r = store.scoped(a).put_bytes(b"kept\n".to_vec()).await.unwrap();
    store.scoped(b).copy_in(a, &r.digest).await.unwrap();
    let h = r.digest.to_hex();
    let key = object_store::path::Path::from(format!("p/{}/{}/{}/{h}", a.dir(), &h[..2], &h[2..4]));
    object_store::ObjectStoreExt::delete(raw.as_ref(), &key)
        .await
        .unwrap();
    assert!(!store.scoped(a).has(&r.digest).await.unwrap());
    assert_eq!(
        store.scoped(b).read_verified(&r.digest).await.unwrap(),
        b"kept\n"
    );
}

#[tokio::test]
async fn a_copy_that_does_not_match_is_refused_in_a_remote_store() {
    let tmp = tempfile::tempdir().unwrap();
    let raw = Arc::new(object_store::memory::InMemory::new());
    let store = RemoteStore::new(raw.clone(), "p", tmp.path().join("dl")).unwrap();
    let (a, b) = (run_scope(), run_scope());
    let r = store
        .scoped(a)
        .put_bytes(b"original\n".to_vec())
        .await
        .unwrap();
    let h = r.digest.to_hex();
    let key = object_store::path::Path::from(format!("p/{}/{}/{}/{h}", a.dir(), &h[..2], &h[2..4]));
    object_store::ObjectStoreExt::put(raw.as_ref(), &key, b"tampered\n".to_vec().into())
        .await
        .unwrap();
    let err = store.scoped(b).copy_in(a, &r.digest).await.unwrap_err();
    assert!(matches!(err, CasError::CopyMismatch { .. }), "{err}");
    assert!(!store.scoped(b).has(&r.digest).await.unwrap());
}

#[tokio::test]
async fn a_server_side_copy_keeps_the_bytes_and_checksum() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(store) = s3(tmp.path()) else { return };
    // Lowered limits, so a 20 MiB object takes the multipart path that S3
    // needs above 5 GB, in 4 parts of 5 MiB (S3's smallest part).
    let store = store.with_copy_limits(cas::CopyLimits {
        single: 1024 * 1024,
        part: 5 * 1024 * 1024,
    });
    let (a, b) = (run_scope(), run_scope());
    for len in [1024, 20 * 1024 * 1024] {
        let bytes = noise(len);
        let src = tmp.path().join(format!("src-{len}"));
        std::fs::write(&src, &bytes).unwrap();
        let r = store.scoped(a).put_file(&src, None).await.unwrap();
        let want = store.with_scope(a).crc64nvme(&r.digest).await.unwrap();
        assert!(want.is_some(), "uploads carry a checksum");

        let copy = store.scoped(b).copy_in(a, &r.digest).await.unwrap();
        assert!(copy.created);
        assert_eq!(copy.size, len as u64);
        assert_eq!(
            store.with_scope(b).crc64nvme(&r.digest).await.unwrap(),
            want
        );
        let dest = tmp.path().join(format!("dest-{len}"));
        // Materialising hashes every byte.
        store
            .scoped(b)
            .materialise(&r.digest, &dest, false)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    }
}

/// Two machines over one in-memory "S3": `A` imports `input` and copies it
/// into runs `r1` and `r2`; `B` is a worker.
async fn two_machines_with_an_input(
    tmp: &std::path::Path,
    limit: Option<u64>,
) -> (cas::CachedStore, cas::Scope, cas::Scope, Digest, Vec<u8>) {
    let shared = Arc::new(object_store::memory::InMemory::new());
    let open = |name: &str, limit| {
        let root = tmp.join(name);
        let remote = Arc::new(RemoteStore::new(shared.clone(), "p", root.join("dl")).unwrap());
        cas::CachedStore::with_limit(
            cas::LocalStore::open(&root).unwrap(),
            remote.clone(),
            remote,
            limit,
        )
    };
    let (a, b) = (open("a", None), open("b", limit));
    let (r1, r2) = (
        cas::Scope::Run(core_types::ids::RunId::new()),
        cas::Scope::Run(core_types::ids::RunId::new()),
    );
    let input = vec![7u8; 100_000];
    let d = a
        .scoped(cas::Scope::Imports)
        .put_bytes(input.clone())
        .await
        .unwrap()
        .digest;
    for run in [r1, r2] {
        a.scoped(run)
            .copy_in(cas::Scope::Imports, &d)
            .await
            .unwrap();
    }
    (b, r1, r2, d, input)
}

#[tokio::test]
async fn a_worker_downloads_a_shared_input_once_across_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let (b, r1, r2, d, input) = two_machines_with_an_input(tmp.path(), None).await;
    b.scoped(r1)
        .materialise(&d, &tmp.path().join("for-r1"), false)
        .await
        .unwrap();
    b.scoped(r2)
        .materialise(&d, &tmp.path().join("for-r2"), false)
        .await
        .unwrap();
    assert_eq!(std::fs::read(tmp.path().join("for-r2")).unwrap(), input);
    assert_eq!(
        b.stats().downloaded,
        100_000,
        "downloaded once, for both runs"
    );
    let cas::Scope::Run(run2) = r2 else {
        unreachable!()
    };
    assert_eq!(
        b.held(Some(run2), &[d]),
        vec![(d, 100_000, None)],
        "as imported data"
    );
}

#[tokio::test]
async fn a_runs_own_files_leave_the_worker_when_it_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let (b, r1, _, d, _) = two_machines_with_an_input(tmp.path(), None).await;
    b.scoped(r1)
        .materialise(&d, &tmp.path().join("in"), false)
        .await
        .unwrap();
    let result = b
        .scoped(r1)
        .put_bytes(b"r1's result\n".to_vec())
        .await
        .unwrap()
        .digest;
    let cas::Scope::Run(run1) = r1 else {
        unreachable!()
    };
    assert_eq!(b.local_runs(), vec![run1]);
    assert_eq!(
        b.held(Some(run1), &[result]),
        vec![(result, 12, Some(run1))]
    );

    b.forget_run(run1).unwrap();
    assert!(!tmp.path().join("b").join(r1.dir()).exists());
    assert!(b.local_runs().is_empty());
    assert_eq!(
        b.held(Some(run1), &[d]),
        vec![(d, 100_000, None)],
        "imported data stays"
    );
    assert_eq!(b.drain_evicted(), vec![(Some(run1), result)]);
    // The store still has it.
    assert_eq!(
        b.scoped(r1).read_verified(&result).await.unwrap(),
        b"r1's result\n"
    );
}

#[tokio::test]
async fn ended_runs_files_are_evicted_before_imports() {
    let tmp = tempfile::tempdir().unwrap();
    let (b, r1, r2, d, _) = two_machines_with_an_input(tmp.path(), Some(250_000)).await;
    // The input is the oldest local copy.
    b.scoped(r1)
        .materialise(&d, &tmp.path().join("in"), false)
        .await
        .unwrap();
    let x = b
        .scoped(r1)
        .put_bytes(vec![1u8; 100_000])
        .await
        .unwrap()
        .digest;
    let cas::Scope::Run(run1) = r1 else {
        unreachable!()
    };
    b.forget_run(run1).unwrap();
    // A new run's 100 KB fits once run 1's files are gone, so the input stays.
    let cas::Scope::Run(run2) = r2 else {
        unreachable!()
    };
    let y = b
        .scoped(r2)
        .put_bytes(vec![2u8; 100_000])
        .await
        .unwrap()
        .digest;
    assert_eq!(b.held(Some(run2), &[d, y]).len(), 2);
    assert!(b.held(Some(run1), &[x]).is_empty());
    assert_eq!(b.local_bytes(), 200_000);
}

const IMAGE: &str = "sha256:ab3fe4defd29ba6231229a4d41440ac8bde8218e85870e53876277faa24b35c4";

async fn image_suite(store: &dyn cas::ImageIndex) {
    use cas::PutLog;
    let (one, two) = (Digest::of_blob(b"one"), Digest::of_blob(b"two"));
    assert_eq!(store.get_image(IMAGE, "linux/amd64").await.unwrap(), None);
    assert_eq!(
        store.put_image(IMAGE, "linux/amd64", &one).await.unwrap(),
        PutLog::Created
    );
    // Written once: a second archive for the same image is not recorded.
    assert_eq!(
        store.put_image(IMAGE, "linux/amd64", &two).await.unwrap(),
        PutLog::Exists
    );
    assert_eq!(
        store.get_image(IMAGE, "linux/amd64").await.unwrap(),
        Some(one)
    );
    // The same ID for another platform is another image.
    assert_eq!(store.get_image(IMAGE, "linux/arm64").await.unwrap(), None);
    // Only image IDs and platforms make names.
    for (id, platform) in [
        ("sha256:../../etc", "linux/amd64"),
        ("latest", "linux/amd64"),
        (IMAGE, "../linux"),
        (IMAGE, "linux"),
    ] {
        assert!(
            store.get_image(id, platform).await.is_err(),
            "{id} {platform}"
        );
    }
}

#[tokio::test]
async fn an_image_is_recorded_once_per_platform() {
    let tmp = tempfile::tempdir().unwrap();
    image_suite(&in_memory(tmp.path())).await;
    image_suite(&cas::LocalStore::open(tmp.path().join("local")).unwrap()).await;
}

#[tokio::test]
async fn an_image_is_recorded_once_per_platform_in_s3() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(store) = s3(tmp.path()) else { return };
    image_suite(&store).await;
}

async fn removal_suite(store: RemoteStore) {
    let (one, two) = (run_scope(), run_scope());
    let (a, b) = (store.scoped(one), store.scoped(two));
    let d = a.put_bytes(b"aligned\n".to_vec()).await.unwrap().digest;
    b.copy_in(one, &d).await.unwrap();
    assert_eq!(
        a.held(&d).await.unwrap().map(|h| (h.size, h.frees)),
        Some((8, 8))
    );
    a.remove(&d).await.unwrap();
    assert!(!a.has(&d).await.unwrap());
    assert_eq!(a.held(&d).await.unwrap(), None);
    assert_eq!(b.read_verified(&d).await.unwrap(), b"aligned\n");
    a.remove(&d).await.unwrap();
}

#[tokio::test]
async fn removing_a_file_from_one_run_leaves_another_runs_copy() {
    let tmp = tempfile::tempdir().unwrap();
    removal_suite(in_memory(tmp.path())).await;
}

#[tokio::test]
async fn removing_a_file_from_one_run_leaves_another_runs_copy_in_s3() {
    let tmp = tempfile::tempdir().unwrap();
    if let Some(store) = s3(tmp.path()) {
        removal_suite(store).await;
    }
}

#[tokio::test]
async fn a_removed_file_leaves_this_machines_cache_too() {
    let tmp = tempfile::tempdir().unwrap();
    let remote = Arc::new(in_memory(tmp.path()));
    let cached = cas::CachedStore::new(
        cas::LocalStore::open(tmp.path().join("local")).unwrap(),
        remote.clone(),
        remote,
    );
    let run = cached.scoped(run_scope());
    let d = run.put_bytes(b"aligned\n".to_vec()).await.unwrap().digest;
    assert_eq!(cached.local_bytes(), 8);
    run.remove(&d).await.unwrap();
    assert_eq!(cached.local_bytes(), 0);
    assert!(run.read_verified(&d).await.is_err());
}
