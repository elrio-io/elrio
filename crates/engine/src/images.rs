//! Container images kept in the store (ARCHITECTURE.md §6.6). The runtime saves
//! an image as a tar archive; each file in it, such as a layer, is stored once
//! as a blob in [`Scope::Imports`], and an [`ImageArchive`] lists them in
//! order. A machine without the image writes the archive back and loads it,
//! under the same ID, with no registry involved.

use std::path::{Path, PathBuf};

use cas::Scope;
use core_types::Digest;
use core_types::image::{ArchiveEntry, ArchiveFile, ImageArchive};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::run::{Engine, EngineError, Result};
use crate::tar::{self, BLOCK, Header};

/// An image kept in the store.
#[derive(Debug, Clone)]
pub struct KeptImage {
    /// The digest of its [`ImageArchive`] blob.
    pub digest: Digest,
    pub archive: ImageArchive,
    /// False if the store already held it.
    pub saved: bool,
    /// Bytes of files this call added to the store; files that other
    /// images share were already there.
    pub bytes_added: u64,
}

impl Engine {
    /// Keeps the image with this ID, which must be on this machine, in the
    /// store, unless the store already holds it.
    pub async fn keep_image(&self, id: &str, platform: &str) -> Result<KeptImage> {
        self.keep_image_noting(id, platform, &|_| {}).await
    }

    /// [`Engine::keep_image`], saying what it does as it goes, as a
    /// build's log does after the build tool ends.
    pub(crate) async fn keep_image_noting(
        &self,
        id: &str,
        platform: &str,
        note: &(dyn Fn(&str) + Sync),
    ) -> Result<KeptImage> {
        let inner = self.inner();
        let err = |message: String| EngineError::Image {
            id: id.to_owned(),
            message,
        };
        if let Some(digest) = inner.images.get_image(id, platform).await? {
            let archive = read_archive(self, &digest).await.map_err(err)?;
            note("The store already holds this image.");
            return Ok(KeptImage {
                digest,
                archive,
                saved: false,
                bytes_added: 0,
            });
        }
        let dir = Scratch::new(&inner.scratch, "keep")?;
        let tar = dir.0.join("image.tar");
        note("Saving the image as an archive.");
        inner
            .executor
            .save_image(id, &tar)
            .await
            .map_err(|e| err(format!("cannot save it: {e}")))?;
        let saved = std::fs::metadata(&tar).map_or(0, |m| m.len());
        note(&format!(
            "Saved it: {}. Copying it into the store.",
            human_bytes(saved)
        ));
        let (archive, bytes_added) = split(self, &tar, &dir.0).await?;
        let digest = self
            .inner()
            .blobs
            .scoped(Scope::Imports)
            .put_bytes(archive.to_bytes()?)
            .await?
            .digest;
        inner.images.put_image(id, platform, &digest).await?;
        tracing::info!(%id, platform, size = archive.size(), bytes_added, "kept image in the store");
        note(&format!(
            "Kept the image in the store: {} new, the rest already there.",
            human_bytes(bytes_added)
        ));
        Ok(KeptImage {
            digest,
            archive,
            saved: true,
            bytes_added,
        })
    }

    /// Loads the image with this ID from the store into this machine's
    /// runtime. `Ok(false)` if the store does not hold it.
    pub async fn load_image(&self, id: &str, platform: &str) -> Result<bool> {
        let inner = self.inner();
        let err = |message: String| EngineError::Image {
            id: id.to_owned(),
            message,
        };
        let Some(digest) = inner.images.get_image(id, platform).await? else {
            return Ok(false);
        };
        let archive = read_archive(self, &digest).await.map_err(err)?;
        let dir = Scratch::new(&inner.scratch, "load")?;
        let tar = dir.0.join("image.tar");
        write_tar(self, &archive, &tar).await?;
        inner
            .executor
            .load_image(&tar)
            .await
            .map_err(|e| err(format!("cannot load it: {e}")))?;
        if !inner.executor.has_image(id).await.unwrap_or(false) {
            return Err(err(
                "loaded from the store, but the runtime gave it another ID".into(),
            ));
        }
        tracing::info!(%id, platform, size = archive.size(), "loaded image from the store");
        Ok(true)
    }

    /// Keeps each of the plan's images in the store, before its steps run,
    /// so that machines without them load them from there. An image that
    /// is neither in the store nor on this machine, such as one in a
    /// lockfile planned elsewhere, is left to be pulled as before.
    pub(crate) async fn keep_images(&self, plan: &core_types::plan::Plan) -> Result<()> {
        let images: std::collections::BTreeSet<(&str, &str)> = plan
            .steps
            .values()
            .filter_map(|s| match &s.env {
                core_types::plan::ResolvedEnv::Container {
                    image_digest,
                    platform,
                } => Some((image_digest.as_str(), platform.as_str())),
                core_types::plan::ResolvedEnv::Process {} => None,
            })
            .collect();
        for (id, platform) in images {
            self.keep_if_here(id, platform).await?;
        }
        Ok(())
    }

    /// Keeps the image in the store if it is on this machine. Returns
    /// whether the store has it now.
    pub(crate) async fn keep_if_here(&self, id: &str, platform: &str) -> Result<bool> {
        let inner = self.inner();
        if inner.images.get_image(id, platform).await?.is_some() {
            return Ok(true);
        }
        if !inner.executor.has_image(id).await.unwrap_or(false) {
            return Ok(false);
        }
        self.keep_image(id, platform).await?;
        Ok(true)
    }

    /// Makes sure the image is on this machine: from the store if it holds
    /// it. Otherwise the executor pulls it as before.
    pub(crate) async fn ensure_image_here(&self, id: &str, platform: &str) -> Result<()> {
        if self.inner().executor.has_image(id).await.unwrap_or(true) {
            return Ok(());
        }
        self.load_image(id, platform).await.map(|_| ())
    }
}

async fn read_archive(engine: &Engine, digest: &Digest) -> Result<ImageArchive, String> {
    let bytes = engine
        .inner()
        .blobs
        .scoped(Scope::Imports)
        .read_verified(digest)
        .await
        .map_err(|e| format!("cannot read its archive: {e}"))?;
    let archive: ImageArchive =
        serde_json::from_slice(&bytes).map_err(|e| format!("its archive is unreadable: {e}"))?;
    if archive.scheme != core_types::image::IMAGE_ARCHIVE_SCHEME {
        return Err(format!(
            "its archive has scheme {}, and this elrio reads {}",
            archive.scheme,
            core_types::image::IMAGE_ARCHIVE_SCHEME
        ));
    }
    Ok(archive)
}

/// Splits a saved archive into blobs. Returns its listing and the bytes
/// that were new to the store.
async fn split(engine: &Engine, tar: &Path, dir: &Path) -> Result<(ImageArchive, u64)> {
    let io = |source| EngineError::Io {
        path: tar.to_owned(),
        source,
    };
    let bad = |message: String| EngineError::Image {
        id: tar.display().to_string(),
        message: format!("the saved archive: {message}"),
    };
    let store = engine.inner().blobs.scoped(Scope::Imports);
    let mut file = tokio::fs::File::open(tar).await.map_err(io)?;
    let mut entries = Vec::new();
    let mut added = 0u64;
    let mut next_name: Option<String> = None;
    let mut block = [0u8; BLOCK];
    loop {
        file.read_exact(&mut block).await.map_err(io)?;
        let Some(header) = tar::read_header(&block).map_err(bad)? else {
            break;
        };
        match header {
            Header::Dir(path) => entries.push(ArchiveEntry {
                path: next_name.take().unwrap_or(path),
                file: None,
            }),
            Header::File { path, size } => {
                let path = next_name.take().unwrap_or(path);
                let tmp = dir.join(format!("{}", entries.len()));
                let digest = copy_hashed(&mut file, &tmp, size).await?;
                let r = store.adopt_hashed(&tmp, digest, size).await?;
                if r.created {
                    added += size;
                }
                entries.push(ArchiveEntry {
                    path,
                    file: Some(ArchiveFile { digest, size }),
                });
                skip(&mut file, tar::padding(size)).await.map_err(io)?;
            }
            Header::LongName { pax, size } => {
                let len =
                    usize::try_from(size).map_err(|_| bad("a long name is too long".into()))?;
                let mut data = vec![0u8; len];
                file.read_exact(&mut data).await.map_err(io)?;
                skip(&mut file, tar::padding(size)).await.map_err(io)?;
                next_name = Some(tar::long_name(pax, &data).map_err(bad)?);
            }
            Header::Global { size } => {
                skip(&mut file, usize::try_from(size).unwrap_or(usize::MAX))
                    .await
                    .map_err(io)?;
                skip(&mut file, tar::padding(size)).await.map_err(io)?;
            }
        }
    }
    Ok((ImageArchive::new(entries), added))
}

/// Copies `size` bytes from `from` to a new file `to`, hashing as it goes.
async fn copy_hashed(from: &mut tokio::fs::File, to: &Path, size: u64) -> Result<Digest> {
    let io = |source| EngineError::Io {
        path: to.to_owned(),
        source,
    };
    let mut out = tokio::fs::File::create(to).await.map_err(io)?;
    let mut hasher = blake3::Hasher::new();
    let mut left = size;
    let mut buf = vec![0u8; 1 << 20];
    while left > 0 {
        let want = usize::try_from(left.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = from.read(&mut buf[..want]).await.map_err(io)?;
        if n == 0 {
            return Err(io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).await.map_err(io)?;
        left -= n as u64;
    }
    out.flush().await.map_err(io)?;
    Ok(Digest::from_bytes(*hasher.finalize().as_bytes()))
}

async fn skip(file: &mut tokio::fs::File, n: usize) -> std::io::Result<()> {
    let mut buf = vec![0u8; n.min(1 << 20)];
    let mut left = n;
    while left > 0 {
        let want = left.min(buf.len());
        file.read_exact(&mut buf[..want]).await?;
        left -= want;
    }
    Ok(())
}

/// Writes the archive's entries back as a tar file, each file read from the
/// store and checked against its digest.
async fn write_tar(engine: &Engine, archive: &ImageArchive, dest: &Path) -> Result<()> {
    let io = |source| EngineError::Io {
        path: dest.to_owned(),
        source,
    };
    let bad = |message: String| EngineError::Image {
        id: dest.display().to_string(),
        message,
    };
    let store = engine.inner().blobs.scoped(Scope::Imports);
    let mut out = tokio::fs::File::create(dest).await.map_err(io)?;
    for e in &archive.entries {
        let header = tar::header(&e.path, e.file.map(|f| f.size)).map_err(bad)?;
        out.write_all(&header).await.map_err(io)?;
        let Some(f) = e.file else { continue };
        let mut from = store.open(&f.digest).await?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut written = 0u64;
        loop {
            let n = from.read(&mut buf).await.map_err(io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).await.map_err(io)?;
            written += n as u64;
        }
        let actual = Digest::from_bytes(*hasher.finalize().as_bytes());
        if actual != f.digest || written != f.size {
            return Err(EngineError::Cas(cas::CasError::Corrupt {
                digest: f.digest,
                actual,
            }));
        }
        out.write_all(&vec![0u8; tar::padding(f.size)])
            .await
            .map_err(io)?;
    }
    // Two zero blocks end an archive.
    out.write_all(&[0u8; 2 * BLOCK]).await.map_err(io)?;
    out.flush().await.map_err(io)?;
    Ok(())
}

/// A folder of its own under scratch, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(scratch: &Path, what: &str) -> Result<Self> {
        let dir = scratch.join(format!(
            "image-{what}-{}",
            ulid::Ulid::generate().to_string().to_lowercase()
        ));
        std::fs::create_dir_all(&dir).map_err(|source| EngineError::Io {
            path: dir.clone(),
            source,
        })?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A size as people read it, such as `512 MB`.
pub(crate) fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["bytes", "KB", "MB", "GB"];
    let mut size = n;
    let mut unit = 0;
    while size >= 1000 && unit < UNITS.len() - 1 {
        size /= 1000;
        unit += 1;
    }
    format!("{size} {}", UNITS[unit])
}
