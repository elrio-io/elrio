//! A per-machine cache in front of a remote store (ARCHITECTURE.md §14.1,
//! §16.8).
//!
//! The remote store is the source of truth: `has` asks it, and every write
//! goes to it before returning. What this machine downloads *or produces*
//! also stays in a local [`LocalStore`], so later tasks here stage it with a
//! hardlink instead of a download. That is what makes cache-aware placement
//! pay off.
//!
//! A machine's disk is how bytes reach a step, not a record (§16.8), so it
//! keeps two kinds of local copy. Imported data (inputs, and references once
//! they exist) is kept across runs, and serves every run that reads the same
//! digest: it never changes and every download is checked. A run's own files
//! are kept only while the run lasts: [`CachedStore::forget_run`] deletes
//! them once it has ended. A view scoped to a run that downloads a blob the
//! store's imported data holds keeps it as imported data, so the next run
//! does not download it again.
//!
//! The local copy is bounded: when it grows past `max_bytes`, the least
//! recently used blobs are deleted (down to 90% of the limit). Eviction never
//! touches the remote store, so nothing is lost; an evicted blob is simply
//! downloaded again if needed. Blobs in use are pinned and never evicted, and
//! inputs already staged are hardlinks, which survive the cache file's removal.
//!
//! Saved logs go straight to the remote store and are never kept locally:
//! they are read rarely, and must not take room from inputs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::pin::Pin as Pinned;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use core_types::Digest;
use core_types::ids::RunId;
use core_types::logs::LogKey;
use tokio::io::{AsyncRead, ReadBuf};

use crate::{BlobStore, CasError, LocalStore, LogStore, PutLog, PutReceipt, Result, Scope};

/// A local copy: the area it is in (`None` for the old shared area) and its
/// digest.
type Key = (Option<Scope>, Digest);

#[derive(Debug, Clone)]
pub struct CachedStore {
    shared: Arc<Shared>,
    /// The area this view reads and writes.
    scope: Option<Scope>,
    /// The remote store, bound to this view's area.
    remote: Arc<dyn BlobStore>,
}

/// What every scoped view of one machine's cache shares.
#[derive(Debug)]
struct Shared {
    local: LocalStore,
    remote: Arc<dyn BlobStore>,
    remote_logs: Arc<dyn LogStore>,
    max_bytes: Option<u64>,
    lru: Mutex<Lru>,
    downloaded: AtomicU64,
    uploaded: AtomicU64,
}

/// Bytes moved between this machine and the remote store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferStats {
    pub downloaded: u64,
    pub uploaded: u64,
}

/// Recency bookkeeping for the local copy.
#[derive(Debug, Default)]
struct Lru {
    /// key -> (size, last-use tick)
    entries: HashMap<Key, (u64, u64)>,
    /// last-use tick -> key, oldest first
    order: BTreeMap<u64, Key>,
    total: u64,
    tick: u64,
    /// Blobs in use right now, in any area; never evicted.
    pins: HashMap<Digest, usize>,
    /// Removed since the last [`CachedStore::drain_evicted`].
    evicted: Vec<Key>,
}

impl Lru {
    fn touch(&mut self, key: Key, size: u64) {
        self.tick += 1;
        if let Some((old_size, old_tick)) = self.entries.insert(key, (size, self.tick)) {
            self.order.remove(&old_tick);
            self.total -= old_size;
        }
        self.order.insert(self.tick, key);
        self.total += size;
    }

    fn forget(&mut self, key: &Key) {
        if let Some((size, tick)) = self.entries.remove(key) {
            self.order.remove(&tick);
            self.total -= size;
        }
    }

    /// Least recently used unpinned blobs to delete to get under `target`.
    fn victims(&self, target: u64) -> Vec<Key> {
        let mut total = self.total;
        let mut out = Vec::new();
        for key in self.order.values() {
            if total <= target {
                break;
            }
            if self.pins.get(&key.1).copied().unwrap_or(0) == 0 {
                total -= self.entries.get(key).map_or(0, |e| e.0);
                out.push(*key);
            }
        }
        out
    }
}

/// Unpins on drop, then gives eviction a chance to run.
struct Pin<'a> {
    store: &'a Shared,
    digest: Digest,
}

impl Drop for Pin<'_> {
    fn drop(&mut self) {
        if let Ok(mut lru) = self.store.lru.lock()
            && let Some(n) = lru.pins.get_mut(&self.digest)
        {
            *n -= 1;
            if *n == 0 {
                lru.pins.remove(&self.digest);
            }
        }
        self.store.evict();
    }
}

/// The default local cache limit: half the free space on the filesystem
/// holding `path`, measured now. `None` if it cannot be measured.
// statvfs field types differ by platform (u32 on macOS, u64 on Linux), so
// the conversion is needed on one and redundant on the other.
#[allow(clippy::useless_conversion)]
pub fn default_cache_limit(path: &Path) -> Option<u64> {
    let st = nix::sys::statvfs::statvfs(path).ok()?;
    let free = u64::from(st.blocks_available()).saturating_mul(st.fragment_size() as u64);
    Some(free / 2)
}

/// The run a local area belongs to, if it is a run's.
fn run_of(scope: Option<Scope>) -> Option<RunId> {
    match scope {
        Some(Scope::Run(run)) => Some(run),
        _ => None,
    }
}

impl CachedStore {
    /// An unbounded cache.
    pub fn new(
        local: LocalStore,
        remote: Arc<dyn BlobStore>,
        remote_logs: Arc<dyn LogStore>,
    ) -> Self {
        Self::with_limit(local, remote, remote_logs, None)
    }

    /// A cache holding at most `max_bytes` locally. Existing local blobs, in
    /// every area, are adopted (oldest modification time = least recently
    /// used) and the limit is enforced immediately.
    pub fn with_limit(
        local: LocalStore,
        remote: Arc<dyn BlobStore>,
        remote_logs: Arc<dyn LogStore>,
        max_bytes: Option<u64>,
    ) -> Self {
        let mut existing = Vec::new();
        for area in local.areas() {
            for (d, size, mtime) in local.in_area(area).list_blobs() {
                existing.push(((area, d), size, mtime));
            }
        }
        existing.sort_by_key(|(_, _, mtime)| *mtime);
        let mut lru = Lru::default();
        for (key, size, _) in existing {
            lru.touch(key, size);
        }
        let shared = Shared {
            local,
            remote: remote.clone(),
            remote_logs,
            max_bytes,
            lru: Mutex::new(lru),
            downloaded: AtomicU64::new(0),
            uploaded: AtomicU64::new(0),
        };
        shared.evict();
        Self {
            shared: Arc::new(shared),
            scope: None,
            remote,
        }
    }

    pub fn stats(&self) -> TransferStats {
        TransferStats {
            downloaded: self.shared.downloaded.load(Ordering::Relaxed),
            uploaded: self.shared.uploaded.load(Ordering::Relaxed),
        }
    }

    /// Bytes currently held locally.
    pub fn local_bytes(&self) -> u64 {
        self.shared.lru.lock().map(|l| l.total).unwrap_or(0)
    }

    /// Which of `digests` this machine holds for `run`, with sizes: as
    /// imported data (`None`), which serves every run, or in the run's own
    /// area.
    pub fn held(
        &self,
        run: Option<RunId>,
        digests: &[Digest],
    ) -> Vec<(Digest, u64, Option<RunId>)> {
        let local = &self.shared.local;
        let imports = local.in_area(Some(Scope::Imports));
        let own = run.map(|r| local.in_area(Some(Scope::Run(r))));
        digests
            .iter()
            .filter_map(|d| {
                if let Some(size) = imports.blob_size(d) {
                    return Some((*d, size, None));
                }
                if let (Some(own), Some(r)) = (&own, run)
                    && let Some(size) = own.blob_size(d)
                {
                    return Some((*d, size, Some(r)));
                }
                local.blob_size(d).map(|size| (*d, size, None))
            })
            .collect()
    }

    /// Sizes of the given blobs this machine holds in any area.
    pub fn cached(&self, digests: &[Digest]) -> Vec<(Digest, u64)> {
        let Ok(lru) = self.shared.lru.lock() else {
            return Vec::new();
        };
        digests
            .iter()
            .filter_map(|d| {
                lru.entries
                    .iter()
                    .find(|((_, k), _)| k == d)
                    .map(|(_, (size, _))| (*d, *size))
            })
            .collect()
    }

    /// Blobs removed since the last call, with the run whose area held them
    /// (`None` for imported data), so placement can forget them.
    pub fn drain_evicted(&self) -> Vec<(Option<RunId>, Digest)> {
        self.shared
            .lru
            .lock()
            .map(|mut l| {
                std::mem::take(&mut l.evicted)
                    .into_iter()
                    .map(|(area, d)| (run_of(area), d))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The runs whose own files this machine holds.
    pub fn local_runs(&self) -> Vec<RunId> {
        let Ok(lru) = self.shared.lru.lock() else {
            return Vec::new();
        };
        let runs: BTreeSet<RunId> = lru.entries.keys().filter_map(|(a, _)| run_of(*a)).collect();
        runs.into_iter().collect()
    }

    /// Deletes a run's own files from this machine, once the run has ended
    /// (§16.8). Imported data stays.
    pub fn forget_run(&self, run: RunId) -> Result<()> {
        let area = Some(Scope::Run(run));
        let shared = &self.shared;
        let Ok(mut lru) = shared.lru.lock() else {
            return Ok(());
        };
        let keys: Vec<Key> = lru
            .entries
            .keys()
            .filter(|(a, _)| *a == area)
            .copied()
            .collect();
        // Blobs in use stay until the next time; a staged input is a hardlink.
        if keys.iter().any(|(_, d)| lru.pins.contains_key(d)) {
            return Ok(());
        }
        shared.local.in_area(area).remove_area()?;
        for key in keys {
            lru.forget(&key);
            lru.evicted.push(key);
        }
        Ok(())
    }

    /// The local areas that may hold a blob this view reads, in order.
    fn areas(&self) -> Vec<Option<Scope>> {
        match self.scope {
            Some(Scope::Run(_)) => vec![Some(Scope::Imports), self.scope],
            _ => vec![self.scope],
        }
    }

    /// The remote area to read `d` from: imported data if it is there, else
    /// this view's own.
    async fn remote_holding(&self, d: &Digest) -> Result<(Option<Scope>, Arc<dyn BlobStore>)> {
        let imports = self.shared.remote.scoped(Scope::Imports);
        if matches!(self.scope, Some(Scope::Run(_))) && imports.has(d).await? {
            return Ok((Some(Scope::Imports), imports));
        }
        Ok((self.scope, self.remote.clone()))
    }

    /// Makes sure `d` is on this machine, downloading it if needed, and says
    /// in which local area: imported data, which serves every run, or this
    /// view's own.
    async fn ensure_local(&self, d: &Digest) -> Result<Option<Scope>> {
        let shared = &self.shared;
        for area in self.areas() {
            if let Some(size) = shared.local.in_area(area).blob_size(d) {
                shared.touch((area, *d), size);
                return Ok(area);
            }
        }
        // A run's copy of imported data is kept as imported data, so the
        // next run on this machine finds it.
        let (area, source) = self.remote_holding(d).await?;
        let local = shared.local.in_area(area);
        let tmp = local.tmp_path();
        // `materialise` verifies the digest while downloading.
        if let Err(e) = source.materialise(d, &tmp, false).await {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
        local.adopt(&tmp, d, size)?;
        shared.touch((area, *d), size);
        shared.downloaded.fetch_add(size, Ordering::Relaxed);
        Ok(area)
    }

    async fn upload_cached(&self, r: PutReceipt) -> Result<PutReceipt> {
        let shared = &self.shared;
        shared.touch((self.scope, r.digest), r.size);
        let _pin = shared.pin(r.digest);
        let path = shared.local.in_area(self.scope).blob_path(&r.digest);
        // The local store just hashed it; no need to hash it again.
        let remote = self.remote.put_hashed(&path, r.digest, r.size).await?;
        if remote.created {
            shared.uploaded.fetch_add(remote.size, Ordering::Relaxed);
        }
        Ok(remote)
    }

    fn local(&self) -> LocalStore {
        self.shared.local.in_area(self.scope)
    }
}

impl Shared {
    fn pin(&self, d: Digest) -> Pin<'_> {
        if let Ok(mut lru) = self.lru.lock() {
            *lru.pins.entry(d).or_insert(0) += 1;
        }
        Pin {
            store: self,
            digest: d,
        }
    }

    fn touch(&self, key: Key, size: u64) {
        if let Ok(mut lru) = self.lru.lock() {
            lru.touch(key, size);
        }
    }

    /// Deletes least recently used, unpinned blobs while over the limit.
    fn evict(&self) {
        let Some(max) = self.max_bytes else { return };
        let Ok(mut lru) = self.lru.lock() else { return };
        if lru.total <= max {
            return;
        }
        // Evict to 90% so a cache at its limit does not evict on every write.
        for key in lru.victims(max / 10 * 9) {
            match self.local.in_area(key.0).remove_blob(&key.1) {
                Ok(()) => {
                    lru.forget(&key);
                    lru.evicted.push(key);
                }
                Err(e) => tracing::warn!(digest = %key.1, error = %e, "cache eviction failed"),
            }
        }
    }
}

#[async_trait]
impl BlobStore for CachedStore {
    fn scoped(&self, scope: Scope) -> Arc<dyn BlobStore> {
        Arc::new(Self {
            shared: self.shared.clone(),
            scope: Some(scope),
            remote: self.shared.remote.scoped(scope),
        })
    }

    async fn copy_in(&self, from: Scope, d: &Digest) -> Result<PutReceipt> {
        // A server-side copy. Locally, imported data already serves every
        // run, and a run's own files are downloaded when first read.
        self.remote.copy_in(from, d).await
    }

    async fn signed_url(
        &self,
        d: &Digest,
        expires_in: std::time::Duration,
        save_as: Option<&str>,
    ) -> Result<Option<String>> {
        self.remote.signed_url(d, expires_in, save_as).await
    }

    async fn remove(&self, d: &Digest) -> Result<()> {
        self.remote.remove(d).await?;
        // This machine's copy, if it kept one of this area. A file in use is
        // open or hard-linked, so whoever uses it still has it.
        let shared = &self.shared;
        shared.local.in_area(self.scope).remove_blob(d)?;
        if let Ok(mut lru) = shared.lru.lock() {
            let key = (self.scope, *d);
            if lru.entries.contains_key(&key) {
                lru.forget(&key);
                lru.evicted.push(key);
            }
        }
        Ok(())
    }

    async fn held(&self, d: &Digest) -> Result<Option<crate::OwnCopy>> {
        self.remote.held(d).await
    }

    async fn has(&self, d: &Digest) -> Result<bool> {
        self.remote.has(d).await
    }

    async fn put_file(&self, src: &Path, expected: Option<Digest>) -> Result<PutReceipt> {
        let r = self.local().put_file(src, expected).await?;
        self.upload_cached(r).await
    }

    async fn put_bytes(&self, bytes: Vec<u8>) -> Result<PutReceipt> {
        let r = self.local().put_bytes(bytes).await?;
        self.upload_cached(r).await
    }

    async fn put_hashed(&self, src: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        let r = self.local().put_hashed(src, digest, size).await?;
        self.upload_cached(r).await
    }

    async fn adopt_hashed(&self, tmp: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        let r = self.local().adopt_hashed(tmp, digest, size).await?;
        self.upload_cached(r).await
    }

    async fn open(&self, d: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        let _pin = self.shared.pin(*d);
        let area = self.ensure_local(d).await?;
        // Once open, eviction cannot affect the reader (unlink keeps the inode).
        self.shared.local.in_area(area).open(d).await
    }

    async fn stream(&self, d: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        {
            let _pin = self.shared.pin(*d);
            for area in self.areas() {
                let local = self.shared.local.in_area(area);
                if let Some(size) = local.blob_size(d) {
                    self.shared.touch((area, *d), size);
                    return local.open(d).await;
                }
            }
        }
        let (_, source) = self.remote_holding(d).await?;
        Ok(Box::new(Checked::new(source.open(d).await?, *d)))
    }

    async fn materialise(&self, d: &Digest, dest: &Path, executable: bool) -> Result<()> {
        let _pin = self.shared.pin(*d);
        let area = self.ensure_local(d).await?;
        match self
            .shared
            .local
            .in_area(area)
            .materialise(d, dest, executable)
            .await
        {
            Err(CasError::NotFound(_)) => Err(CasError::NotFound(*d)),
            other => other,
        }
    }
}

/// How much [`Checked`] reads at once, and so holds back at most.
const CHECKED_CHUNK: usize = 64 * 1024;

/// A blob read straight from the remote store, hashed on the way. Its last
/// piece is handed on only once all of it has matched, so whoever knows its
/// size never takes wrong bytes for the whole file.
struct Checked {
    inner: Box<dyn AsyncRead + Send + Unpin>,
    hasher: blake3::Hasher,
    digest: Digest,
    /// Read, hashed, and safe to hand on: `ready[given..]`.
    ready: Vec<u8>,
    given: usize,
    /// The newest piece, which may be the last.
    held: Vec<u8>,
    ended: bool,
}

impl Checked {
    fn new(inner: Box<dyn AsyncRead + Send + Unpin>, digest: Digest) -> Self {
        Self {
            inner,
            hasher: blake3::Hasher::new(),
            digest,
            ready: Vec::new(),
            given: 0,
            held: Vec::new(),
            ended: false,
        }
    }
}

impl AsyncRead for Checked {
    fn poll_read(
        mut self: Pinned<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let me = &mut *self;
        loop {
            let left = &me.ready[me.given..];
            if !left.is_empty() {
                let n = left.len().min(buf.remaining());
                buf.put_slice(&left[..n]);
                me.given += n;
                return Poll::Ready(Ok(()));
            }
            if me.ended {
                return Poll::Ready(Ok(()));
            }
            let mut piece = vec![0u8; CHECKED_CHUNK];
            let mut into = ReadBuf::new(&mut piece);
            std::task::ready!(Pinned::new(&mut me.inner).poll_read(cx, &mut into))?;
            let n = into.filled().len();
            piece.truncate(n);
            if n == 0 {
                let actual = Digest::from(me.hasher.finalize());
                if actual != me.digest {
                    let digest = me.digest;
                    return Poll::Ready(Err(std::io::Error::other(CasError::Corrupt {
                        digest,
                        actual,
                    })));
                }
                me.ended = true;
            }
            me.hasher.update(&piece);
            me.ready = std::mem::replace(&mut me.held, piece);
            me.given = 0;
        }
    }
}

#[async_trait]
impl LogStore for CachedStore {
    async fn put_log(&self, key: &LogKey, gz: Vec<u8>) -> Result<PutLog> {
        self.shared.remote_logs.put_log(key, gz).await
    }

    async fn get_log(&self, key: &LogKey) -> Result<Vec<u8>> {
        self.shared.remote_logs.get_log(key).await
    }
}
