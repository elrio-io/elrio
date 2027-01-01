//! Saving a run's results as a folder, from a store that breaks off
//! (ARCHITECTURE.md §15.4).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cas::BlobStore;
use core_types::spec::OutputKind;
use engine::results::{ExportError, Placed, save};
use testkit::flaky::{Fault, Flaky};

#[tokio::test]
async fn a_download_that_breaks_off_is_asked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let s3 = Flaky::new();
    let store: Arc<dyn BlobStore> =
        Arc::new(cas::RemoteStore::new(s3.clone(), "store", dir.path().join("download")).unwrap());
    let bytes = vec![7u8; 100_000];
    let put = store.put_bytes(bytes.clone()).await.unwrap();
    let results = [Placed {
        path: "count/counts.txt".into(),
        digest: put.digest,
        size: put.size,
        kind: OutputKind::File,
    }];
    let copied = AtomicU64::new(0);
    let dest = dir.path().join("out");

    // Once for the question whether it is there, which has no body to break.
    s3.fail_next(Fault::BreakAfter(40_000), 2);
    let files = save(store.clone(), &results, &dest, &copied).await.unwrap();
    assert_eq!(files, 1);
    assert_eq!(std::fs::read(dest.join("count/counts.txt")).unwrap(), bytes);
    // What arrived twice counts once.
    assert_eq!(copied.load(Ordering::Relaxed), 100_000);

    // A file that isn't there is not waited for, and nothing is left.
    s3.fail_next(Fault::NotFound, 1);
    let started = std::time::Instant::now();
    let e = save(store, &results, &dir.path().join("none"), &copied)
        .await
        .unwrap_err();
    assert!(matches!(e, ExportError::Result { .. }), "{e}");
    assert!(started.elapsed().as_millis() < 900, "it waited");
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n != "download")
        .collect();
    assert_eq!(left, ["out"]);
}
