//! Content-addressed storage (ARCHITECTURE.md §5).
//!
//! [`BlobStore`] is an immutable map from BLAKE3 digest to bytes, in areas
//! ([`Scope`]): one per run and one for imported data. It needs no rename,
//! list or locks, so an S3 backend fits behind it. [`LogStore`] keeps saved
//! logs under `logs/`, write-once. A task's outputs are committed when its
//! run's history records them, not here (ARCHITECTURE.md §16.2).

mod cached;
mod error;
pub mod gz;
mod local;
mod login;
mod marker;
mod remote;
mod role;
mod s3;
mod s3raw;
pub mod sources;
pub mod tree;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use core_types::Digest;
use core_types::ids::RunId;
use core_types::logs::LogKey;
use tokio::io::AsyncRead;

pub use cached::{CachedStore, TransferStats, default_cache_limit};
pub use error::{CasError, chain};
pub use local::LocalStore;
pub use marker::{MARKER, Marked, is_store};
pub use remote::RemoteStore;
pub use role::{Held, Locked};
pub use s3raw::CopyLimits;
pub use sources::{Connected, Folder, FolderFile, S3Sources, s3_folder, s3_inside, s3_inside_one};

pub type Result<T, E = CasError> = std::result::Result<T, E>;

/// An area of the store (ARCHITECTURE.md §16.3). Blobs keep their digests
/// as names in every area. A store that is not scoped reads and writes the
/// old shared area, `cas/`, which scoped stores also fall back to for reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// Data brought in from outside: written once, never changed.
    Imports,
    /// One run's own files: results, manifests, trees, input copies and
    /// reused copies.
    Run(RunId),
}

impl Scope {
    /// The area's path under the store root, as `imports` or `runs/<run>`.
    pub fn dir(&self) -> String {
        match self {
            Self::Imports => "imports".into(),
            Self::Run(run) => format!("runs/{run}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutReceipt {
    pub digest: Digest,
    pub size: u64,
    /// False if the blob was already present.
    pub created: bool,
}

/// A blob in one area of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnCopy {
    pub size: u64,
    /// How many bytes deleting it frees: none when it shares its place on
    /// the disk with another area's.
    pub frees: u64,
}

#[async_trait]
pub trait BlobStore: Send + Sync + std::fmt::Debug {
    async fn has(&self, digest: &Digest) -> Result<bool>;

    /// Copies `src` into the store, hashing as it goes. If `expected` is given
    /// and does not match, nothing is stored. Write-if-absent.
    async fn put_file(&self, src: &Path, expected: Option<Digest>) -> Result<PutReceipt>;

    async fn put_bytes(&self, bytes: Vec<u8>) -> Result<PutReceipt>;

    /// Stores `src`, whose digest and size the caller has just computed
    /// itself (e.g. while writing it), so the store need not hash it again.
    /// `src` is left in place.
    async fn put_hashed(&self, src: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        let _ = size;
        self.put_file(src, Some(digest)).await
    }

    /// Like [`Self::put_hashed`], but takes ownership of `tmp`: the store may
    /// move it into place instead of copying it. `tmp` is gone afterwards,
    /// whatever the result.
    async fn adopt_hashed(&self, tmp: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        let r = self.put_hashed(tmp, digest, size).await;
        let _ = std::fs::remove_file(tmp);
        r
    }

    async fn open(&self, digest: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>>;

    /// Like [`Self::open`], for someone who may read only the start of a
    /// large blob: nothing is fetched before it is read, or kept on this
    /// machine. A blob read to its end is checked, and one that does not
    /// match its digest ends in an error.
    async fn stream(&self, digest: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        self.open(digest).await
    }

    /// A link from which anyone can fetch the blob, without credentials,
    /// for `expires_in`. `None` when the store cannot make one, as a local
    /// store cannot.
    async fn signed_url(
        &self,
        digest: &Digest,
        expires_in: std::time::Duration,
        save_as: Option<&str>,
    ) -> Result<Option<String>> {
        let _ = (digest, expires_in, save_as);
        Ok(None)
    }

    /// Places the blob at `dest` (which must not exist) as a read-only file,
    /// mode 0444, or 0555 if `executable`.
    async fn materialise(&self, digest: &Digest, dest: &Path, executable: bool) -> Result<()>;

    /// The same store, reading and writing `scope`'s area. Reads of a blob
    /// the area does not hold fall back to the old shared area.
    fn scoped(&self, scope: Scope) -> Arc<dyn BlobStore>;

    /// Copies a blob from another area of this store into this store's area,
    /// and checks the copy against the blob's digest (ARCHITECTURE.md
    /// §16.3). A copy that does not match is removed and refused with
    /// [`CasError::CopyMismatch`]. Write-if-absent.
    async fn copy_in(&self, from: Scope, digest: &Digest) -> Result<PutReceipt>;

    /// Deletes a blob from this store's own area, and from no other: the
    /// copies that other runs hold stay (ARCHITECTURE.md §16.9). Deleting one
    /// that is gone is no error. On S3 it is tagged first, so that the bucket
    /// keeps the old copy for less time.
    async fn remove(&self, digest: &Digest) -> Result<()>;

    /// The blob as this store's own area holds it; `None` if it does not.
    async fn held(&self, digest: &Digest) -> Result<Option<OwnCopy>>;

    /// Reads a whole blob into memory and verifies its digest. For small
    /// blobs such as manifests and trees.
    async fn read_verified(&self, digest: &Digest) -> Result<Vec<u8>> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        self.open(digest)
            .await?
            .read_to_end(&mut buf)
            .await
            .map_err(|e| CasError::io("read blob", digest.to_hex(), e))?;
        let actual = Digest::of_blob(&buf);
        if actual != *digest {
            return Err(CasError::Corrupt {
                digest: *digest,
                actual,
            });
        }
        Ok(buf)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutLog {
    /// This call saved the file.
    Created,
    /// A file was already saved at that key; it was kept.
    Exists,
}

/// Saved logs and readings (ARCHITECTURE.md §5.2): gzip files under
/// `logs/`, written once and never deleted.
#[async_trait]
pub trait LogStore: Send + Sync + std::fmt::Debug {
    /// Saves `gz` (gzip bytes) at `key` unless a file is already there.
    async fn put_log(&self, key: &LogKey, gz: Vec<u8>) -> Result<PutLog>;

    /// The saved file's bytes: gzip, or already decoded by an HTTP client
    /// (see [`gz::decompress`]).
    async fn get_log(&self, key: &LogKey) -> Result<Vec<u8>>;
}

/// Which kept image archive holds which container image (ARCHITECTURE.md
/// §6.6): a small file per image under `images/`, written once, naming the
/// archive's blob in [`Scope::Imports`]. Images are software, not results,
/// so they are shared by every run.
#[async_trait]
pub trait ImageIndex: Send + Sync + std::fmt::Debug {
    /// Records that `archive` holds image `id` (`sha256:…`) for `platform`
    /// (such as `linux/amd64`), unless an archive is already recorded.
    async fn put_image(&self, id: &str, platform: &str, archive: &Digest) -> Result<PutLog>;

    /// The archive recorded for the image, if any.
    async fn get_image(&self, id: &str, platform: &str) -> Result<Option<Digest>>;
}

/// `images/<os>-<arch>[-<variant>]/<hex>` for image `sha256:<hex>`. The
/// platform is part of the name because a runtime that stores images by
/// their index gives one ID to every platform.
pub(crate) fn image_path(id: &str, platform: &str) -> Result<String> {
    let bad = |what: &str| CasError::BadImageName(format!("{what}: {id} for {platform}"));
    let hex = id
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| bad("not a sha256 image ID"))?;
    let parts: Vec<&str> = platform.split('/').collect();
    let ok = (2..=3).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        });
    if !ok {
        return Err(bad("not a platform such as linux/amd64"));
    }
    Ok(format!(
        "images/{}/{}",
        parts.join("-"),
        hex.to_ascii_lowercase()
    ))
}

pub(crate) fn parse_image_entry(path: &str, bytes: &[u8]) -> Result<Digest> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| CasError::BadImageName(format!("{path} does not name an archive")))
}
