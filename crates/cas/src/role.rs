//! What a local folder is for (ARCHITECTURE.md §5.3): the store itself,
//! whose files may be the only copy, or a cache of a store in S3, from
//! which files are deleted. Neither the role nor the lock is a blob, and
//! neither is hashed.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_types::Digest;
use core_types::install::Place;
use core_types::logs::LogKey;
use serde::{Deserialize, Serialize};

use crate::{BlobStore, CasError, ImageIndex, LocalStore, LogStore, RemoteStore, Result, Scope};

/// The file at a folder's root that says what it is for.
const ROLE: &str = "role.json";

/// Locked by every process that uses the folder (shared), and by one that
/// changes its role (exclusive): so nobody's role changes under them.
const LOCK: &str = "store.lock";

/// How long to wait for another process that is checking the folder.
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_POLL: Duration = Duration::from_millis(100);

/// What [`LocalStore::lock_as`] found.
#[derive(Debug)]
pub enum Locked {
    /// The folder has the role, and keeps it while this is in use.
    Ready(LocalStore),
    /// The folder has another role or none, and nobody else is using it.
    ToChange(LocalStore),
    /// Another process is using the folder in this role, or changing it.
    Busy(Option<Place>),
}

/// Unknown fields are ignored, so later versions may add some.
#[derive(Debug, Serialize, Deserialize)]
struct Role {
    place: Place,
}

/// A file in a local store that a run or its record needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    Blob {
        area: Option<Scope>,
        digest: Digest,
        size: u64,
    },
    Log {
        key: LogKey,
        size: u64,
    },
    /// Which archive holds a container image.
    Image {
        id: String,
        platform: String,
        size: u64,
    },
}

impl Held {
    pub fn size(&self) -> u64 {
        match self {
            Self::Blob { size, .. } | Self::Log { size, .. } | Self::Image { size, .. } => *size,
        }
    }
}

impl LocalStore {
    /// What this folder was last used as; `None` if no elrio that records
    /// it has used it.
    pub fn role(&self) -> Result<Option<Place>> {
        let path = self.root().join(ROLE);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(CasError::io("read", path.display().to_string(), e)),
        };
        serde_json::from_slice::<Role>(&bytes)
            .map(|r| Some(r.place))
            .map_err(|e| CasError::io("read", path.display().to_string(), e.into()))
    }

    /// Whether the role is now recorded: not if this account can only read
    /// the folder, and so cannot add or delete anything either.
    pub fn try_set_role(&self, place: Place) -> Result<bool> {
        match self.set_role(place) {
            Ok(()) => Ok(true),
            Err(CasError::Io { source, .. }) if may_not_write(&source) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn set_role(&self, place: Place) -> Result<()> {
        let path = self.root().join(ROLE);
        let err = |e| CasError::io("write", path.display().to_string(), e);
        let bytes = serde_json::to_vec(&Role { place }).map_err(|e| err(e.into()))?;
        let tmp = self.marker_temp(&bytes)?;
        fs::rename(&tmp, &path).map_err(err)
    }

    /// Locks the folder until the returned store and its clones are gone:
    /// shared if it already is a `place`, so that it stays one, or else
    /// exclusive, so that it can become one.
    pub async fn lock_as(&self, place: Place) -> Result<Locked> {
        let file = self.lock_file()?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            let was = self.role()?;
            let shared = was == Some(place);
            if self.try_lock(file.as_ref(), shared)? {
                // Only the role read under the lock counts.
                if self.role()? == was {
                    let store = file.map_or_else(|| self.clone(), |f| self.with_lock(Arc::new(f)));
                    return Ok(if shared {
                        Locked::Ready(store)
                    } else {
                        Locked::ToChange(store)
                    });
                }
                if let Some(f) = &file {
                    f.unlock().map_err(|e| self.lock_error(e))?;
                }
            } else if Instant::now() >= deadline {
                return Ok(Locked::Busy(was));
            } else {
                tokio::time::sleep(LOCK_POLL).await;
            }
        }
    }

    fn lock_error(&self, e: io::Error) -> CasError {
        CasError::io("lock", self.root().join(LOCK).display().to_string(), e)
    }

    /// `None` if there is no lock file and this account may not create one.
    fn lock_file(&self) -> Result<Option<File>> {
        let path = self.root().join(LOCK);
        let opened = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path);
        match opened {
            Ok(f) => Ok(Some(f)),
            // A file that can only be read can still be locked.
            Err(e) if may_not_write(&e) => match File::open(&path) {
                Ok(f) => Ok(Some(f)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(self.lock_error(e)),
            },
            Err(e) => Err(self.lock_error(e)),
        }
    }

    /// Whether the lock was free. Without a lock to take, it always is.
    fn try_lock(&self, file: Option<&File>, shared: bool) -> Result<bool> {
        let Some(file) = file else { return Ok(true) };
        let got = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match got {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) if has_no_locks(&e) => {
                tracing::warn!(root = %self.root().display(), "this filesystem has no locks");
                Ok(true)
            }
            Err(TryLockError::Error(e)) => Err(self.lock_error(e)),
        }
    }

    /// Every blob, saved log and image record here. Blocking.
    pub fn held(&self) -> Vec<Held> {
        let mut out = Vec::new();
        for area in self.areas() {
            for (digest, size, _) in self.in_area(area).list_blobs() {
                out.push(Held::Blob { area, digest, size });
            }
        }
        out.extend(self.held_records());
        out
    }

    /// Saved logs and image records: a cache never holds any, so a folder
    /// with some was used as the store.
    pub fn held_records(&self) -> Vec<Held> {
        let mut out = Vec::new();
        self.each_file("logs", &mut |path, size| match LogKey::parse(path) {
            Some(key) => out.push(Held::Log { key, size }),
            None => tracing::warn!(path, "not a saved log"),
        });
        self.each_file("images", &mut |path, size| {
            let mut parts = path.split('/').skip(1);
            if let (Some(platform), Some(hex), None) = (parts.next(), parts.next(), parts.next()) {
                out.push(Held::Image {
                    id: format!("sha256:{hex}"),
                    platform: platform.replace('-', "/"),
                    size,
                });
            }
        });
        out
    }

    /// Calls `f` with each file under `dir`, by its path from the root.
    fn each_file(&self, dir: &str, f: &mut dyn FnMut(&str, u64)) {
        let mut todo = vec![self.root().join(dir)];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let path = e.path();
                match e.metadata() {
                    Ok(m) if m.is_dir() => todo.push(path),
                    Ok(m) => {
                        if let Some(p) = relative(self.root(), &path) {
                            f(p, m.len());
                        }
                    }
                    Err(_) => {}
                }
            }
        }
    }
}

/// Whether an error means that this account, or anyone, can only read here.
fn may_not_write(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Whether an error means that a filesystem cannot lock files, as some
/// network drives cannot: they either do not know the call, or have no lock
/// service to ask.
fn has_no_locks(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Unsupported
        || e.raw_os_error() == Some(nix::errno::Errno::ENOLCK as i32)
}

fn relative<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    path.strip_prefix(root).ok()?.to_str()
}

impl RemoteStore {
    fn in_area(&self, area: Option<Scope>) -> Self {
        area.map_or_else(|| self.clone(), |s| self.with_scope(s))
    }

    /// Whether this store has the file a local store holds.
    pub async fn has_held(&self, held: &Held) -> Result<bool> {
        match held {
            Held::Blob { area, digest, .. } => self.in_area(*area).has(digest).await,
            Held::Log { key, .. } => self.has_log(key).await,
            Held::Image { id, platform, .. } => Ok(self.get_image(id, platform).await?.is_some()),
        }
    }

    /// Copies a file that `local` holds, checking a blob against its digest
    /// first.
    pub async fn copy_held(&self, local: &LocalStore, held: &Held) -> Result<()> {
        match held {
            Held::Blob { area, digest, .. } => {
                let path = local.in_area(*area).blob_path(digest);
                self.in_area(*area).put_file(&path, Some(*digest)).await?;
            }
            Held::Log { key, .. } => {
                self.put_log(key, local.get_log(key).await?).await?;
            }
            Held::Image { id, platform, .. } => {
                if let Some(archive) = local.get_image(id, platform).await? {
                    self.put_image(id, platform, &archive).await?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_without_a_lock_service_is_used_without_locks() {
        use nix::errno::Errno;
        let e = |errno: Errno| io::Error::from_raw_os_error(errno as i32);
        assert!(has_no_locks(&e(Errno::ENOLCK)));
        assert!(has_no_locks(&e(Errno::EOPNOTSUPP)));
        assert!(!has_no_locks(&e(Errno::EIO)));
    }
}
