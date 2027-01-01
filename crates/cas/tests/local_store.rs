#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use cas::tree::{materialise_dir, put_dir};
use cas::{BlobStore, CasError, LocalStore};
use core_types::Digest;
use tokio::io::AsyncReadExt;

fn store() -> (tempfile::TempDir, LocalStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalStore::open(dir.path().join("store")).unwrap();
    (dir, store)
}

fn tmp_is_empty(s: &LocalStore) -> bool {
    std::fs::read_dir(s.root().join("tmp"))
        .unwrap()
        .next()
        .is_none()
}

#[tokio::test]
async fn put_open_roundtrip_is_content_addressed() {
    let (_d, s) = store();
    let r = s.put_bytes(b"hello\n".to_vec()).await.unwrap();
    assert_eq!(r.digest, Digest::of_blob(b"hello\n"));
    assert!(r.created);
    assert!(s.has(&r.digest).await.unwrap());

    let mut buf = Vec::new();
    s.open(&r.digest)
        .await
        .unwrap()
        .read_to_end(&mut buf)
        .await
        .unwrap();
    assert_eq!(buf, b"hello\n");

    let again = s.put_bytes(b"hello\n".to_vec()).await.unwrap();
    assert!(!again.created);
    assert!(tmp_is_empty(&s));

    let mode = std::fs::metadata(s.blob_path(&r.digest))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o444);
}

#[tokio::test]
async fn put_file_rejects_digest_mismatch_and_leaves_nothing() {
    let (d, s) = store();
    let src = d.path().join("f");
    std::fs::write(&src, b"data").unwrap();
    let wrong = Digest::of_blob(b"other");
    let err = s.put_file(&src, Some(wrong)).await.unwrap_err();
    assert!(matches!(err, CasError::DigestMismatch { .. }));
    assert!(!s.has(&Digest::of_blob(b"data")).await.unwrap());
    assert!(tmp_is_empty(&s));

    let ok = s
        .put_file(&src, Some(Digest::of_blob(b"data")))
        .await
        .unwrap();
    assert_eq!(ok.size, 4);
}

#[tokio::test]
async fn missing_blob_is_not_found() {
    let (d, s) = store();
    let missing = Digest::of_blob(b"nope");
    assert!(matches!(s.open(&missing).await, Err(CasError::NotFound(_))));
    let dest = d.path().join("x");
    assert!(matches!(
        s.materialise(&missing, &dest, false).await,
        Err(CasError::NotFound(_))
    ));
}

#[tokio::test]
async fn materialise_keeps_store_blob_mode() {
    let (d, s) = store();
    let r = s.put_bytes(b"#!/bin/sh\n".to_vec()).await.unwrap();
    s.materialise(&r.digest, &d.path().join("a"), false)
        .await
        .unwrap();
    s.materialise(&r.digest, &d.path().join("x"), true)
        .await
        .unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&d.path().join("a")), 0o444);
    assert_eq!(mode(&d.path().join("x")), 0o555);
    assert_eq!(mode(&s.blob_path(&r.digest)), 0o444);
}

#[tokio::test]
async fn concurrent_puts_of_same_content_agree() {
    let (_d, s) = store();
    let s = Arc::new(s);
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let s = s.clone();
            tokio::spawn(async move { s.put_bytes(vec![7u8; 1 << 20]).await.unwrap() })
        })
        .collect();
    let mut digests = Vec::new();
    for h in handles {
        digests.push(h.await.unwrap().digest);
    }
    digests.dedup();
    assert_eq!(digests.len(), 1);
    assert!(tmp_is_empty(&s));
}

#[tokio::test]
async fn dir_roundtrip_is_deterministic_and_rejects_symlinks() {
    let (d, s) = store();
    let make = |root: &std::path::Path, reverse: bool| {
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let mut files = vec![("b.txt", "B"), ("a.txt", "A"), ("sub/c.txt", "C")];
        if reverse {
            files.reverse();
        }
        for (p, c) in files {
            std::fs::write(root.join(p), c).unwrap();
        }
        let tool = root.join("tool.sh");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    make(&d.path().join("one"), false);
    make(&d.path().join("two"), true);

    let one = put_dir(&s, &d.path().join("one")).await.unwrap();
    let two = put_dir(&s, &d.path().join("two")).await.unwrap();
    assert_eq!(one.digest, two.digest, "creation order must not matter");
    assert_eq!(one.size, 3 + 10);

    let out = d.path().join("restored");
    materialise_dir(&s, &one.digest, &out).await.unwrap();
    assert_eq!(std::fs::read_to_string(out.join("sub/c.txt")).unwrap(), "C");
    let mode = std::fs::metadata(out.join("tool.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o555);
    assert_eq!(put_dir(&s, &out).await.unwrap().digest, one.digest);

    std::os::unix::fs::symlink("a.txt", d.path().join("one/link")).unwrap();
    assert!(matches!(
        put_dir(&s, &d.path().join("one")).await,
        Err(CasError::Unsupported {
            kind: "symlink",
            ..
        })
    ));
}

#[tokio::test]
async fn adopt_hashed_moves_the_file_into_place() {
    let (dir, s) = store();
    let tmp = dir.path().join("scratch-file");
    std::fs::write(&tmp, b"mirrored").unwrap();
    let d = Digest::of_blob(b"mirrored");
    let r = s.adopt_hashed(&tmp, d, 8).await.unwrap();
    assert!(r.created);
    assert!(!tmp.exists(), "the temp file is consumed");
    assert_eq!(s.read_verified(&d).await.unwrap(), b"mirrored");

    // Adopting the same content again is a no-op that still consumes the file.
    std::fs::write(&tmp, b"mirrored").unwrap();
    assert!(!s.adopt_hashed(&tmp, d, 8).await.unwrap().created);
    assert!(!tmp.exists());
}

fn log_key(file: core_types::logs::LogFile) -> core_types::logs::LogKey {
    core_types::logs::LogKey::new(
        core_types::ids::RunId::new(),
        "star[WT_REP1]".parse().unwrap(),
        core_types::ids::AttemptId::new(),
        file,
    )
}

#[tokio::test]
async fn a_saved_log_is_never_overwritten() {
    use cas::{LogStore, PutLog};
    use core_types::logs::{LogFile, Stream};
    let (_d, s) = store();
    let key = log_key(LogFile::Stream(Stream::Stderr));
    let first = cas::gz::compress(b"first\n");
    assert_eq!(
        s.put_log(&key, first.clone()).await.unwrap(),
        PutLog::Created
    );
    let second = cas::gz::compress(b"second\n");
    assert_eq!(s.put_log(&key, second).await.unwrap(), PutLog::Exists);
    assert_eq!(s.get_log(&key).await.unwrap(), first);
    assert!(s.root().join(key.path()).is_file());
    assert!(tmp_is_empty(&s));
}

#[tokio::test]
async fn a_saved_log_is_read_only_on_disk() {
    use cas::LogStore;
    use core_types::logs::LogFile;
    let (_d, s) = store();
    let key = log_key(LogFile::Readings);
    s.put_log(&key, cas::gz::compress(b"{}\n")).await.unwrap();
    let mode = std::fs::metadata(s.root().join(key.path()))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o444);
}

#[tokio::test]
async fn a_missing_saved_log_is_not_found() {
    use cas::LogStore;
    use core_types::logs::{LogFile, Stream};
    let (_d, s) = store();
    let err = s
        .get_log(&log_key(LogFile::Stream(Stream::Stdout)))
        .await
        .unwrap_err();
    assert!(matches!(err, CasError::LogNotFound(_)), "{err}");
}

fn run_scope() -> cas::Scope {
    cas::Scope::Run(core_types::ids::RunId::new())
}

fn blob_file(root: &std::path::Path, area: &str, d: &Digest) -> std::path::PathBuf {
    let h = d.to_hex();
    root.join(area).join(&h[..2]).join(&h[2..4]).join(&h)
}

#[tokio::test]
async fn a_runs_blobs_are_under_its_own_place() {
    let (_d, s) = store();
    let (a, b) = (run_scope(), run_scope());
    let r = s
        .scoped(a)
        .put_bytes(b"run a's result\n".to_vec())
        .await
        .unwrap();
    assert!(blob_file(s.root(), &a.dir(), &r.digest).exists());
    assert!(!blob_file(s.root(), "cas", &r.digest).exists());
    // Another run does not hold it, and neither does the imported data.
    assert!(!s.scoped(b).has(&r.digest).await.unwrap());
    assert!(!s.scoped(cas::Scope::Imports).has(&r.digest).await.unwrap());

    let i = s
        .scoped(cas::Scope::Imports)
        .put_bytes(b"an input\n".to_vec())
        .await
        .unwrap();
    assert!(blob_file(s.root(), "imports", &i.digest).exists());
}

#[tokio::test]
async fn an_old_runs_blobs_are_still_readable() {
    let (_d, s) = store();
    // Written before stores had areas: in the old shared area.
    let old = s.put_bytes(b"from before\n".to_vec()).await.unwrap();
    assert!(blob_file(s.root(), "cas", &old.digest).exists());
    let run = s.scoped(run_scope());
    assert!(run.has(&old.digest).await.unwrap());
    assert_eq!(
        run.read_verified(&old.digest).await.unwrap(),
        b"from before\n"
    );
    let dest = s.root().join("staged");
    run.materialise(&old.digest, &dest, false).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"from before\n");
}

#[tokio::test]
async fn a_copy_survives_deleting_its_source() {
    let (_d, s) = store();
    let (a, b) = (run_scope(), run_scope());
    let r = s.scoped(a).put_bytes(b"copied\n".to_vec()).await.unwrap();
    let copy = s.scoped(b).copy_in(a, &r.digest).await.unwrap();
    assert!(copy.created);
    assert_eq!(copy.size, 7);
    assert!(!s.scoped(b).copy_in(a, &r.digest).await.unwrap().created);

    // Delete run a's files: run b still holds its own.
    std::fs::remove_dir_all(s.root().join(a.dir())).unwrap();
    assert!(!s.scoped(a).has(&r.digest).await.unwrap());
    assert_eq!(
        s.scoped(b).read_verified(&r.digest).await.unwrap(),
        b"copied\n"
    );
    assert!(tmp_is_empty(&s));
}

#[tokio::test]
async fn a_copy_that_does_not_match_is_refused() {
    let (_d, s) = store();
    let (a, b) = (run_scope(), run_scope());
    let r = s.scoped(a).put_bytes(b"original\n".to_vec()).await.unwrap();
    // Someone changes run a's file by hand.
    let path = blob_file(s.root(), &a.dir(), &r.digest);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&path, b"tampered\n").unwrap();

    let err = s.scoped(b).copy_in(a, &r.digest).await.unwrap_err();
    assert!(matches!(err, CasError::CopyMismatch { .. }), "{err}");
    assert!(!s.scoped(b).has(&r.digest).await.unwrap());
    assert!(tmp_is_empty(&s));
}

/// A copy of a large input stops when the run is cancelled, which drops it.
#[tokio::test]
async fn a_copy_that_is_given_up_stops_and_leaves_nothing() {
    use std::io::Write;
    let (d, s) = store();
    // A file that never ends, however fast it is read.
    let endless = d.path().join("endless");
    let made = std::process::Command::new("mkfifo")
        .arg(&endless)
        .status()
        .unwrap();
    assert!(made.success());
    let writer = std::thread::spawn({
        let endless = endless.clone();
        move || {
            let mut f = std::fs::File::create(endless).unwrap();
            // Ends with an error once nobody reads any more.
            while f.write_all(&[0; 1024]).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    });
    let copy = s.put_file(&endless, None);
    let given_up = tokio::time::timeout(std::time::Duration::from_millis(300), copy).await;
    assert!(given_up.is_err());
    let start = std::time::Instant::now();
    while !(writer.is_finished() && tmp_is_empty(&s)) {
        assert!(start.elapsed().as_secs() < 10, "it is still copying");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A store kept in another folder before is read, and never written.
#[tokio::test]
async fn files_kept_in_an_earlier_folder_are_read_from_there() {
    use cas::{LogStore, Scope};
    use core_types::ids::{AttemptId, RunId};
    let (d, s) = store();
    let earlier = LocalStore::open(d.path().join("earlier")).unwrap();
    let run = RunId::new();
    let r = earlier
        .with_scope(Scope::Run(run))
        .put_bytes(b"made before".to_vec())
        .await
        .unwrap();
    let key = core_types::logs::LogKey::new(
        run,
        "count".parse().unwrap(),
        AttemptId::new(),
        core_types::logs::LogFile::Readings,
    );
    earlier.put_log(&key, b"log".to_vec()).await.unwrap();

    let s = s.also_reading(vec![earlier.root().to_owned()]);
    let old = s.with_scope(Scope::Run(run));
    assert!(old.has(&r.digest).await.unwrap());
    assert_eq!(old.read_verified(&r.digest).await.unwrap(), b"made before");
    assert_eq!(s.get_log(&key).await.unwrap(), b"log");
    // Another run does not see it, and gets a checked copy of its own.
    let other = s.with_scope(Scope::Run(RunId::new()));
    assert!(!other.has(&r.digest).await.unwrap());
    other.copy_in(Scope::Run(run), &r.digest).await.unwrap();
    assert!(other.blob_path(&r.digest).starts_with(s.root()));
    assert!(other.blob_path(&r.digest).exists());
    std::fs::remove_dir_all(earlier.root()).unwrap();
    assert!(other.has(&r.digest).await.unwrap());
}

#[tokio::test]
async fn removing_a_file_from_one_run_leaves_another_runs_copy() {
    use cas::Scope;
    use core_types::ids::RunId;
    let (_d, s) = store();
    let (one, two) = (Scope::Run(RunId::new()), Scope::Run(RunId::new()));
    let (a, b) = (s.scoped(one), s.scoped(two));
    let d = a.put_bytes(b"aligned\n".to_vec()).await.unwrap().digest;
    assert_eq!(
        a.held(&d).await.unwrap().map(|h| (h.size, h.frees)),
        Some((8, 8))
    );
    b.copy_in(one, &d).await.unwrap();
    // They share one place on the disk, so deleting one frees nothing.
    assert_eq!(
        a.held(&d).await.unwrap().map(|h| (h.size, h.frees)),
        Some((8, 0))
    );
    a.remove(&d).await.unwrap();
    assert!(!a.has(&d).await.unwrap());
    assert_eq!(a.held(&d).await.unwrap(), None);
    assert_eq!(b.read_verified(&d).await.unwrap(), b"aligned\n");
    assert_eq!(
        b.held(&d).await.unwrap().map(|h| (h.size, h.frees)),
        Some((8, 8))
    );
    // Again, as after an interruption.
    a.remove(&d).await.unwrap();
}

#[tokio::test]
async fn removing_a_file_of_a_run_never_touches_the_old_shared_area() {
    use cas::Scope;
    let (_d, s) = store();
    let d = s.put_bytes(b"old\n".to_vec()).await.unwrap().digest;
    let run = s.scoped(Scope::Run(core_types::ids::RunId::new()));
    assert!(run.has(&d).await.unwrap());
    assert_eq!(run.held(&d).await.unwrap(), None);
    run.remove(&d).await.unwrap();
    assert!(s.has(&d).await.unwrap());
}
