//! Local-filesystem backend.
//!
//! ```text
//! <root>/imports/ab/cd/<hex>      imported blobs, mode 0444 (Scope::Imports)
//! <root>/runs/<run>/ab/cd/<hex>   one run's blobs, mode 0444 (Scope::Run)
//! <root>/cas/ab/cd/<hex>   the old shared area: unscoped stores, and reads
//!                          that a scoped area cannot answer
//! <root>/ac/                the old action cache: no longer read or written
//! <root>/tmp/              temp files; same filesystem, so rename/link are atomic
//! <root>/logs/<run>/<step>/<attempt>/<file>   saved logs, mode 0444, write-once
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use core_types::Digest;
use core_types::logs::LogKey;
use tokio::io::AsyncRead;

use crate::{BlobStore, CasError, ImageIndex, LogStore, PutLog, PutReceipt, Result, Scope};

const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
    /// The area blobs are written to and read from first; `None` is the old
    /// shared area, `cas/`.
    scope: Option<Scope>,
    /// Roots of stores used before this one, only read, and only for what
    /// this one does not hold ([`LocalStore::also_reading`]).
    earlier: Arc<[PathBuf]>,
    /// Holds the folder's lock while this store or a clone is in use
    /// ([`LocalStore::locked`]).
    lock: Option<Arc<File>>,
}

impl LocalStore {
    /// Opens (creating if needed) a store rooted at `root`.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        for sub in ["cas", "tmp"] {
            let p = root.join(sub);
            fs::create_dir_all(&p)
                .map_err(|e| CasError::io("create dir", p.display().to_string(), e))?;
        }
        Ok(Self {
            root,
            scope: None,
            earlier: Arc::default(),
            lock: None,
        })
    }

    pub(crate) fn with_lock(&self, lock: Arc<File>) -> Self {
        Self {
            lock: Some(lock),
            ..self.clone()
        }
    }

    /// The same store, which also reads what it does not hold from the stores
    /// at `earlier`, in order. It never writes there.
    pub fn also_reading(self, earlier: Vec<PathBuf>) -> Self {
        Self {
            earlier: earlier.into(),
            ..self
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The same store, bound to `scope`'s area.
    pub fn with_scope(&self, scope: Scope) -> Self {
        self.in_area(Some(scope))
    }

    /// The same store, bound to `scope`'s area, or to the old shared area
    /// for `None`.
    pub fn in_area(&self, scope: Option<Scope>) -> Self {
        Self {
            root: self.root.clone(),
            scope,
            earlier: self.earlier.clone(),
            lock: self.lock.clone(),
        }
    }

    /// The areas that hold blobs here: the old shared area (`None`),
    /// imported data, and each run's.
    pub fn areas(&self) -> Vec<Option<Scope>> {
        let mut out = Vec::new();
        if self.root.join("cas").is_dir() {
            out.push(None);
        }
        if self.root.join("imports").is_dir() {
            out.push(Some(Scope::Imports));
        }
        for e in fs::read_dir(self.root.join("runs"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Some(run) = e.file_name().to_str().and_then(|n| n.parse().ok()) {
                out.push(Some(Scope::Run(run)));
            }
        }
        out
    }

    /// Deletes this store's whole area. Hardlinks to its blobs elsewhere
    /// (staged inputs) and open readers are unaffected.
    pub fn remove_area(&self) -> Result<()> {
        let dir = self.area(self.scope.as_ref());
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CasError::io("remove", dir.display().to_string(), e)),
        }
    }

    fn area(&self, scope: Option<&Scope>) -> PathBuf {
        match scope {
            None => self.root.join("cas"),
            Some(s) => self.root.join(s.dir()),
        }
    }

    /// Where the store at `root` keeps `d`.
    fn path_in(root: &Path, scope: Option<&Scope>, d: &Digest) -> PathBuf {
        let h = d.to_hex();
        let area = scope.map_or_else(|| "cas".to_owned(), Scope::dir);
        root.join(area).join(&h[..2]).join(&h[2..4]).join(&h)
    }

    /// Where this store writes `d`: in its own area.
    pub fn blob_path(&self, d: &Digest) -> PathBuf {
        Self::path_in(&self.root, self.scope.as_ref(), d)
    }

    /// This store's root, then those of earlier stores.
    fn roots(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.root()).chain(self.earlier.iter().map(PathBuf::as_path))
    }

    /// Where `d` can be read: this store's area, or else the old shared area,
    /// and then the same in each earlier store.
    fn read_path(&self, d: &Digest) -> PathBuf {
        let scope = self.scope.as_ref();
        self.roots()
            .flat_map(|root| [Self::path_in(root, scope, d), Self::path_in(root, None, d)])
            .find(|p| p.exists())
            .unwrap_or_else(|| self.blob_path(d))
    }

    /// The file at `path` under the root, or under an earlier store's;
    /// `None` if there is none.
    async fn read_file(&self, path: &str) -> Result<Option<Vec<u8>>> {
        for root in self.roots() {
            let p = root.join(path);
            match tokio::fs::read(&p).await {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(CasError::io("read", p.display().to_string(), e)),
            }
        }
        Ok(None)
    }

    /// A fresh path in the store's temp dir (same filesystem as the blobs).
    pub fn tmp_path(&self) -> PathBuf {
        self.root
            .join("tmp")
            .join(ulid::Ulid::generate().to_string())
    }

    /// Streams `reader` into a temp file, returning its digest and size.
    fn write_temp(&self, mut reader: impl Read) -> Result<(PathBuf, Digest, u64)> {
        let tmp = self.tmp_path();
        let io_err = |op, e| CasError::io(op, tmp.display().to_string(), e);
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| io_err("create temp", e))?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; CHUNK];
        let mut size = 0u64;
        let result = (|| {
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(io_err("read source", e)),
                };
                hasher.update(&buf[..n]);
                out.write_all(&buf[..n])
                    .map_err(|e| io_err("write temp", e))?;
                size += n as u64;
            }
            out.sync_all().map_err(|e| io_err("fsync temp", e))
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok((tmp, hasher.finalize().into(), size))
    }

    /// Adopts a temp file (from [`Self::tmp_path`]) whose digest the caller
    /// has already verified, without hashing it again.
    pub fn adopt(&self, tmp: &Path, digest: &Digest, size: u64) -> Result<PutReceipt> {
        self.install_blob(tmp, digest, size)
    }

    /// Every stored blob with its size and modification time, for cache
    /// bookkeeping. Unreadable entries are skipped.
    pub fn list_blobs(&self) -> Vec<(Digest, u64, std::time::SystemTime)> {
        let mut out = Vec::new();
        let walk = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .collect::<Vec<_>>()
        };
        for a in walk(&self.area(self.scope.as_ref())) {
            for b in walk(&a) {
                for f in walk(&b) {
                    let digest = f
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.parse::<Digest>().ok());
                    if let (Some(d), Ok(meta)) = (digest, fs::metadata(&f)) {
                        out.push((
                            d,
                            meta.len(),
                            meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                        ));
                    }
                }
            }
        }
        out
    }

    /// Deletes a blob. Hardlinks to it elsewhere (staged inputs) and open
    /// readers are unaffected.
    pub fn remove_blob(&self, d: &Digest) -> Result<()> {
        let p = self.blob_path(d);
        match fs::remove_file(&p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CasError::io("remove", p.display().to_string(), e)),
        }
    }

    /// Size of a stored blob, if present.
    pub fn blob_size(&self, d: &Digest) -> Option<u64> {
        fs::metadata(self.blob_path(d)).ok().map(|m| m.len())
    }

    /// Moves a verified temp file into place. Renaming over an existing blob
    /// is harmless: the content is identical.
    fn install_blob(&self, tmp: &Path, digest: &Digest, size: u64) -> Result<PutReceipt> {
        let dest = self.blob_path(digest);
        if dest.exists() {
            let _ = fs::remove_file(tmp);
            return Ok(PutReceipt {
                digest: *digest,
                size,
                created: false,
            });
        }
        let parent = parent_of(&dest);
        fs::create_dir_all(parent)
            .map_err(|e| CasError::io("create dir", parent.display().to_string(), e))?;
        fs::set_permissions(tmp, fs::Permissions::from_mode(0o444))
            .map_err(|e| CasError::io("chmod", tmp.display().to_string(), e))?;
        fs::rename(tmp, &dest)
            .map_err(|e| CasError::io("rename", dest.display().to_string(), e))?;
        sync_dir(parent)?;
        Ok(PutReceipt {
            digest: *digest,
            size,
            created: true,
        })
    }

    fn put_reader(&self, reader: impl Read, expected: Option<Digest>) -> Result<PutReceipt> {
        let (tmp, digest, size) = self.write_temp(reader)?;
        if let Some(expected) = expected
            && expected != digest
        {
            let _ = fs::remove_file(&tmp);
            return Err(CasError::DigestMismatch {
                expected,
                actual: digest,
            });
        }
        self.install_blob(&tmp, &digest, size)
    }

    /// Links `d` from `from`'s area into this store's area, then hashes the
    /// linked file: a link shares the source's bytes, so this checks the
    /// source as it is now. A copy that does not match is removed.
    fn copy_in_sync(&self, from: Scope, d: &Digest, wanted: &Wanted) -> Result<PutReceipt> {
        let dest = self.blob_path(d);
        if let Ok(meta) = fs::metadata(&dest) {
            return Ok(PutReceipt {
                digest: *d,
                size: meta.len(),
                created: false,
            });
        }
        let src = self.with_scope(from).read_path(d);
        if !src.exists() {
            return Err(CasError::NotFound(*d));
        }
        let linked = self.tmp_path();
        let (tmp, actual, size) = if fs::hard_link(&src, &linked).is_ok() {
            let check = (|| {
                let mut hasher = blake3::Hasher::new();
                hasher.update_reader(wanted.reader(File::open(&linked)?))?;
                Ok((Digest::from(hasher.finalize()), hasher.count()))
            })();
            match check {
                Ok((actual, size)) => (linked, actual, size),
                Err(e) => {
                    let _ = fs::remove_file(&linked);
                    return Err(CasError::io("read", linked.display().to_string(), e));
                }
            }
        } else {
            // Another filesystem: copy the bytes instead.
            let f =
                File::open(&src).map_err(|e| CasError::io("open", src.display().to_string(), e))?;
            self.write_temp(wanted.reader(f))?
        };
        if actual != *d {
            let _ = fs::remove_file(&tmp);
            return Err(CasError::CopyMismatch {
                digest: *d,
                detail: format!("its bytes hash to {actual}"),
            });
        }
        let parent = parent_of(&dest);
        fs::create_dir_all(parent)
            .map_err(|e| CasError::io("create dir", parent.display().to_string(), e))?;
        // A linked file already has the blob's mode (0444); a copied one gets it.
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o444));
        fs::rename(&tmp, &dest)
            .map_err(|e| CasError::io("rename", dest.display().to_string(), e))?;
        sync_dir(parent)?;
        Ok(PutReceipt {
            digest: *d,
            size,
            created: true,
        })
    }

    fn materialise_sync(&self, d: &Digest, dest: &Path, executable: bool) -> Result<()> {
        let src = self.read_path(d);
        if !src.exists() {
            return Err(CasError::NotFound(*d));
        }
        // A hard link shares the store's inode (mode 0444), so it can only be
        // used for non-executable files; chmod on it would change the blob.
        if !executable {
            match fs::hard_link(&src, dest) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(CasError::io("link", dest.display().to_string(), e));
                }
                // Cross-device or unsupported: fall back to a copy.
                Err(_) => {}
            }
        }
        let mode = if executable { 0o555 } else { 0o444 };
        fs::copy(&src, dest).map_err(|e| CasError::io("copy", dest.display().to_string(), e))?;
        fs::set_permissions(dest, fs::Permissions::from_mode(mode))
            .map_err(|e| CasError::io("chmod", dest.display().to_string(), e))
    }

    fn put_log_sync(&self, key: &LogKey, gz: &[u8]) -> Result<PutLog> {
        self.put_once_sync(&key.path(), gz)
    }

    /// Writes `bytes` at `path` under the root, unless a file is already
    /// there.
    fn put_once_sync(&self, path: &str, bytes: &[u8]) -> Result<PutLog> {
        let dest = self.root.join(path);
        let parent = parent_of(&dest);
        fs::create_dir_all(parent)
            .map_err(|e| CasError::io("create dir", parent.display().to_string(), e))?;
        let (tmp, _, _) = self.write_temp(bytes)?;
        let linked = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o444))
            .map_err(|e| CasError::io("chmod", tmp.display().to_string(), e))
            // link() fails with EEXIST if dest exists: atomic create-if-absent.
            .map(|()| fs::hard_link(&tmp, &dest));
        let _ = fs::remove_file(&tmp);
        match linked? {
            Ok(()) => {
                sync_dir(parent)?;
                Ok(PutLog::Created)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(PutLog::Exists),
            Err(e) => Err(CasError::io("link", dest.display().to_string(), e)),
        }
    }
}

fn parent_of(p: &Path) -> &Path {
    p.parent().unwrap_or(Path::new("."))
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|e| CasError::io("fsync dir", dir.display().to_string(), e))
}

/// Whether anyone still waits for a copy. Blocking work cannot be aborted, so
/// it asks between pieces ([`Wanted::reader`]).
#[derive(Clone)]
struct Wanted(Arc<AtomicBool>);

impl Wanted {
    fn reader<R: Read>(&self, inner: R) -> WhileWanted<R> {
        WhileWanted {
            inner,
            wanted: self.clone(),
        }
    }
}

/// Reads `inner` until nobody wants it any more, which is an error.
struct WhileWanted<R> {
    inner: R,
    wanted: Wanted,
}

impl<R: Read> Read for WhileWanted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.wanted.0.load(Ordering::Relaxed) {
            self.inner.read(buf)
        } else {
            Err(io::Error::other("given up"))
        }
    }
}

/// Like [`blocking`], for a copy that stops when its future is dropped, as a
/// cancelled run drops it. A copy that stops removes what it has written.
async fn while_wanted<T: Send + 'static>(
    f: impl FnOnce(&Wanted) -> Result<T> + Send + 'static,
) -> Result<T> {
    struct GiveUp(Wanted);
    impl Drop for GiveUp {
        fn drop(&mut self) {
            self.0.0.store(false, Ordering::Relaxed);
        }
    }
    let wanted = Wanted(Arc::new(AtomicBool::new(true)));
    let _give_up = GiveUp(wanted.clone());
    blocking(move || f(&wanted)).await
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CasError::Join(e.to_string()))?
}

#[async_trait]
impl BlobStore for LocalStore {
    fn scoped(&self, scope: Scope) -> Arc<dyn BlobStore> {
        Arc::new(self.with_scope(scope))
    }

    async fn copy_in(&self, from: Scope, d: &Digest) -> Result<PutReceipt> {
        let this = self.clone();
        let d = *d;
        while_wanted(move |wanted| this.copy_in_sync(from, &d, wanted)).await
    }

    async fn has(&self, d: &Digest) -> Result<bool> {
        let p = self.read_path(d);
        tokio::fs::try_exists(&p)
            .await
            .map_err(|e| CasError::io("stat", p.display().to_string(), e))
    }

    async fn put_file(&self, src: &Path, expected: Option<Digest>) -> Result<PutReceipt> {
        // Copy rather than link: a straggling task process could otherwise
        // still modify the file after it has been committed.
        let this = self.clone();
        let src = src.to_owned();
        while_wanted(move |wanted| {
            let f =
                File::open(&src).map_err(|e| CasError::io("open", src.display().to_string(), e))?;
            this.put_reader(wanted.reader(f), expected)
        })
        .await
    }

    async fn put_bytes(&self, bytes: Vec<u8>) -> Result<PutReceipt> {
        let this = self.clone();
        blocking(move || this.put_reader(bytes.as_slice(), None)).await
    }

    async fn adopt_hashed(&self, tmp: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        let this = self.clone();
        let tmp = tmp.to_owned();
        blocking(move || {
            // A rename, when `tmp` is on the store's filesystem.
            if let Ok(r) = this.install_blob(&tmp, &digest, size) {
                return Ok(r);
            }
            let copied = File::open(&tmp)
                .map_err(|e| CasError::io("open", tmp.display().to_string(), e))
                .and_then(|f| this.put_reader(f, Some(digest)));
            let _ = fs::remove_file(&tmp);
            copied
        })
        .await
    }

    async fn open(&self, d: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        let p = self.read_path(d);
        match tokio::fs::File::open(&p).await {
            Ok(f) => Ok(Box::new(f)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(CasError::NotFound(*d)),
            Err(e) => Err(CasError::io("open", p.display().to_string(), e)),
        }
    }

    async fn remove(&self, d: &Digest) -> Result<()> {
        let this = self.clone();
        let d = *d;
        blocking(move || this.remove_blob(&d)).await
    }

    async fn held(&self, d: &Digest) -> Result<Option<crate::OwnCopy>> {
        use std::os::unix::fs::MetadataExt;
        let p = self.blob_path(d);
        match tokio::fs::metadata(&p).await {
            Ok(m) => Ok(Some(crate::OwnCopy {
                size: m.len(),
                frees: if m.nlink() > 1 { 0 } else { m.len() },
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CasError::io("stat", p.display().to_string(), e)),
        }
    }

    async fn materialise(&self, d: &Digest, dest: &Path, executable: bool) -> Result<()> {
        let this = self.clone();
        let (d, dest) = (*d, dest.to_owned());
        blocking(move || this.materialise_sync(&d, &dest, executable)).await
    }
}

#[async_trait]
impl LogStore for LocalStore {
    async fn put_log(&self, key: &LogKey, gz: Vec<u8>) -> Result<PutLog> {
        let this = self.clone();
        let key = key.clone();
        blocking(move || this.put_log_sync(&key, &gz)).await
    }

    async fn get_log(&self, key: &LogKey) -> Result<Vec<u8>> {
        let bytes = self.read_file(&key.path()).await?;
        bytes.ok_or_else(|| CasError::LogNotFound(key.path()))
    }
}

#[async_trait]
impl ImageIndex for LocalStore {
    async fn put_image(&self, id: &str, platform: &str, archive: &Digest) -> Result<PutLog> {
        let path = crate::image_path(id, platform)?;
        let this = self.clone();
        let text = archive.to_hex();
        blocking(move || this.put_once_sync(&path, text.as_bytes())).await
    }

    async fn get_image(&self, id: &str, platform: &str) -> Result<Option<Digest>> {
        let path = crate::image_path(id, platform)?;
        let bytes = self.read_file(&path).await?;
        bytes
            .map(|b| crate::parse_image_entry(&path, &b))
            .transpose()
    }
}
