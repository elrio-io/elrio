//! A fake S3 that breaks on cue, for fault-injection tests
//! (ARCHITECTURE.md §1, invariant 6). It is an in-memory object store whose
//! reads can be made to break partway, arrive slowly, or be refused, and
//! which can refuse everything for a while.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, GetResultPayload, ListResult, MultipartUpload, ObjectMeta,
    ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

/// What the next reads do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The body breaks after this many bytes.
    BreakAfter(usize),
    /// The object is reported missing.
    NotFound,
    /// Reading is refused.
    Denied,
    /// The body arrives in pieces of this many bytes, this far apart.
    Slow { piece: usize, every: Duration },
}

/// The error a broken body ends with, like a reset connection.
#[derive(Debug)]
struct Injected(&'static str);

impl fmt::Display for Injected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Injected {}

/// An in-memory object store whose reads fail as told.
#[derive(Debug, Default)]
pub struct Flaky {
    inner: Arc<InMemory>,
    /// Refuse every request while set, and how many were.
    away: AtomicBool,
    refused: AtomicUsize,
    /// Faults for the next reads, in order; reads after them are normal.
    faults: Mutex<Vec<Fault>>,
    reads: Mutex<usize>,
}

impl fmt::Display for Flaky {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Flaky({})", self.inner)
    }
}

impl Flaky {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Another machine's way to the same objects, with faults of its own.
    pub fn beside(&self) -> Arc<Self> {
        Arc::new(Self {
            inner: self.inner.clone(),
            ..Self::default()
        })
    }

    /// Refuses every request from now on, as S3 does when it is away, or
    /// answers them again.
    pub fn set_away(&self, away: bool) {
        self.away.store(away, Ordering::SeqCst);
    }

    /// How many requests were refused while it was away.
    pub fn refused(&self) -> usize {
        self.refused.load(Ordering::SeqCst)
    }

    fn here(&self) -> Result<()> {
        if !self.away.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.refused.fetch_add(1, Ordering::SeqCst);
        Err(object_store::Error::Generic {
            store: "Flaky",
            source: injected("connection refused (injected)"),
        })
    }

    /// The next `times` reads get `fault`, after any already queued.
    pub fn fail_next(&self, fault: Fault, times: usize) {
        let mut faults = self.faults.lock().unwrap_or_else(|e| e.into_inner());
        faults.extend(std::iter::repeat_n(fault, times));
    }

    /// How many reads (GETs) there have been.
    pub fn reads(&self) -> usize {
        *self.reads.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_fault(&self) -> Option<Fault> {
        *self.reads.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        let mut faults = self.faults.lock().unwrap_or_else(|e| e.into_inner());
        (!faults.is_empty()).then(|| faults.remove(0))
    }
}

fn injected(what: &'static str) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(Injected(what))
}

#[async_trait]
impl ObjectStore for Flaky {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        self.here()?;
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.here()?;
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.here()?;
        let fault = self.next_fault();
        match fault {
            Some(Fault::NotFound) => {
                return Err(object_store::Error::NotFound {
                    path: location.to_string(),
                    source: injected("the object does not exist (injected)"),
                });
            }
            Some(Fault::Denied) => {
                return Err(object_store::Error::PermissionDenied {
                    path: location.to_string(),
                    source: injected("access denied (injected)"),
                });
            }
            _ => {}
        }
        let got = self.inner.get_opts(location, options).await?;
        let GetResultPayload::Stream(body) = got.payload else {
            return Ok(got);
        };
        let body: BoxStream<'static, Result<Bytes>> = match fault {
            Some(Fault::BreakAfter(limit)) => {
                // Pass `limit` bytes, then end with an error.
                let mut sent = 0usize;
                body.flat_map(move |chunk| {
                    let out: Vec<Result<Bytes>> = match chunk {
                        Ok(b) if sent + b.len() <= limit => {
                            sent += b.len();
                            vec![Ok(b)]
                        }
                        Ok(b) if sent < limit => {
                            let keep = b.slice(..limit - sent);
                            sent = limit;
                            vec![Ok(keep), Err(broken())]
                        }
                        Ok(_) => vec![Err(broken())],
                        Err(e) => vec![Err(e)],
                    };
                    futures::stream::iter(out)
                })
                .scan(false, |failed, item| {
                    // Nothing after the first error.
                    if *failed {
                        return futures::future::ready(None);
                    }
                    *failed = item.is_err();
                    futures::future::ready(Some(item))
                })
                .boxed()
            }
            Some(Fault::Slow { piece, every }) => body
                .flat_map(move |chunk| {
                    let pieces: Vec<Result<Bytes>> = match chunk {
                        Ok(b) => (0..b.len())
                            .step_by(piece.max(1))
                            .map(|i| Ok(b.slice(i..(i + piece.max(1)).min(b.len()))))
                            .collect(),
                        Err(e) => vec![Err(e)],
                    };
                    futures::stream::iter(pieces)
                })
                .then(move |item| async move {
                    tokio::time::sleep(every).await;
                    item
                })
                .boxed(),
            _ => body,
        };
        Ok(GetResult {
            payload: GetResultPayload::Stream(body),
            ..got
        })
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.here()?;
        self.inner.copy_opts(from, to, options).await
    }
}

fn broken() -> object_store::Error {
    object_store::Error::Generic {
        store: "Flaky",
        source: injected("request or response body error: connection reset by peer (injected)"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use object_store::ObjectStoreExt;

    #[tokio::test]
    async fn a_broken_read_errors_partway_and_the_next_read_succeeds() {
        let store = Flaky::new();
        let path = Path::from("f");
        let data = vec![7u8; 10_000];
        store
            .put(&path, PutPayload::from(data.clone()))
            .await
            .unwrap();
        store.fail_next(Fault::BreakAfter(1000), 1);

        let mut body = store.get(&path).await.unwrap().into_stream();
        let mut got = 0;
        let mut failed = false;
        while let Some(chunk) = body.next().await {
            match chunk {
                Ok(b) => got += b.len(),
                Err(e) => {
                    failed = true;
                    assert!(e.to_string().contains("connection reset"), "{e}");
                }
            }
        }
        assert!(failed && got == 1000, "broke after {got} bytes");

        let again = store.get(&path).await.unwrap().bytes().await.unwrap();
        assert_eq!(again.to_vec(), data);
        assert_eq!(store.reads(), 2);
    }

    #[tokio::test]
    async fn refused_and_slow_reads() {
        let store = Flaky::new();
        let path = Path::from("f");
        store
            .put(&path, PutPayload::from(vec![1u8; 100]))
            .await
            .unwrap();
        store.fail_next(Fault::NotFound, 1);
        store.fail_next(Fault::Denied, 1);
        store.fail_next(
            Fault::Slow {
                piece: 10,
                every: Duration::from_millis(20),
            },
            1,
        );
        assert!(matches!(
            store.get(&path).await,
            Err(object_store::Error::NotFound { .. })
        ));
        assert!(matches!(
            store.get(&path).await,
            Err(object_store::Error::PermissionDenied { .. })
        ));
        let t = std::time::Instant::now();
        let slow = store.get(&path).await.unwrap().bytes().await.unwrap();
        assert_eq!(slow.len(), 100);
        assert!(
            t.elapsed() >= Duration::from_millis(180),
            "{:?}",
            t.elapsed()
        );
    }
}
