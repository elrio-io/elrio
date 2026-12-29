//! What can go wrong around a run, brought about on purpose.

#![allow(clippy::unwrap_used, clippy::expect_used)]

/// Runs that cannot record their start while this lives, as if they were
/// still copying a large image.
#[derive(Debug)]
pub struct SlowStart {
    done: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SlowStart {
    pub fn new(db: &str) -> Self {
        let db = db.to_owned();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let (held, is_held) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async {
                let (c, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                tokio::spawn(conn);
                // A run says that it is alive just before it starts.
                c.batch_execute("BEGIN; LOCK TABLE elrio_runs IN SHARE MODE")
                    .await
                    .unwrap();
                held.send(()).unwrap();
                tokio::task::spawn_blocking(move || wait.recv())
                    .await
                    .unwrap()
                    .ok();
                c.batch_execute("COMMIT").await.unwrap();
            });
        });
        is_held.recv().unwrap();
        Self {
            done,
            thread: Some(thread),
        }
    }

    pub fn end(mut self) {
        self.done.send(()).unwrap();
        self.thread.take().unwrap().join().unwrap();
    }
}

/// Replaces every object under `root` (`s3://bucket/prefix`) whose name ends
/// with `ending`, as someone with access to the bucket can.
pub fn overwrite_s3(root: &str, ending: &str, bytes: &str) {
    use futures::TryStreamExt;
    use object_store::{ObjectStore, ObjectStoreExt};
    let (bucket, prefix) = root.trim_start_matches("s3://").split_once('/').unwrap();
    let store = object_store::aws::AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .build()
        .unwrap();
    let prefix = object_store::path::Path::from(prefix);
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let all: Vec<_> = store.list(Some(&prefix)).try_collect().await.unwrap();
        let mut found = 0;
        for o in all.iter().filter(|o| o.location.as_ref().ends_with(ending)) {
            store
                .put(&o.location, bytes.to_owned().into())
                .await
                .unwrap();
            found += 1;
        }
        assert!(found > 0, "nothing under {root} ends with {ending}");
    });
}
