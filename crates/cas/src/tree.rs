//! Storing and restoring directories as Tree blobs (ARCHITECTURE.md §4.4).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use core_types::Digest;
use core_types::manifest::{Tree, TreeEntry};
use core_types::spec::OutputKind;

use crate::{BlobStore, CasError, Result};

/// The result of storing a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDir {
    /// Digest of the root Tree blob.
    pub digest: Digest,
    /// Total size of all file contents.
    pub size: u64,
    /// Every blob written: files and Tree blobs, root last.
    pub blobs: Vec<Digest>,
}

/// Recursively stores a directory. Symlinks and special files are rejected.
pub async fn put_dir(store: &dyn BlobStore, dir: &Path) -> Result<StoredDir> {
    let mut blobs = Vec::new();
    let (digest, size) = put_dir_inner(store, dir.to_owned(), &mut blobs).await?;
    Ok(StoredDir {
        digest,
        size,
        blobs,
    })
}

async fn put_dir_inner(
    store: &dyn BlobStore,
    dir: PathBuf,
    blobs: &mut Vec<Digest>,
) -> Result<(Digest, u64)> {
    let mut entries = Vec::new();
    let mut total = 0u64;
    for (name, path, meta) in list_dir(&dir)? {
        let ft = meta.file_type();
        let entry = if ft.is_dir() {
            let (digest, size) = Box::pin(put_dir_inner(store, path, blobs)).await?;
            TreeEntry {
                name,
                kind: OutputKind::Dir,
                executable: false,
                digest,
                size,
            }
        } else if ft.is_file() {
            let r = store.put_file(&path, None).await?;
            blobs.push(r.digest);
            TreeEntry {
                name,
                kind: OutputKind::File,
                executable: meta.permissions().mode() & 0o111 != 0,
                digest: r.digest,
                size: r.size,
            }
        } else {
            let kind = if ft.is_symlink() {
                "symlink"
            } else {
                "special file"
            };
            return Err(CasError::Unsupported {
                path: path.display().to_string(),
                kind,
            });
        };
        total += entry.size;
        entries.push(entry);
    }
    let bytes = core_types::canonical::to_canonical_bytes(&Tree::new(entries))?;
    let r = store.put_bytes(bytes).await?;
    blobs.push(r.digest);
    Ok((r.digest, total))
}

fn list_dir(dir: &Path) -> Result<Vec<(String, PathBuf, fs::Metadata)>> {
    let err = |op, e| CasError::io(op, dir.display().to_string(), e);
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| err("read dir", e))? {
        let entry = entry.map_err(|e| err("read dir", e))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| CasError::io("stat", path.display().to_string(), e))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| CasError::Unsupported {
                path: path.display().to_string(),
                kind: "non-UTF-8 file name",
            })?;
        out.push((name, path, meta));
    }
    Ok(out)
}

/// Loads and validates a Tree blob.
pub async fn read_tree(store: &dyn BlobStore, digest: &Digest) -> Result<Tree> {
    parse_tree(digest, &store.read_verified(digest).await?)
}

/// Validates the bytes of a Tree blob, which the caller has checked against
/// `digest`.
pub fn parse_tree(digest: &Digest, bytes: &[u8]) -> Result<Tree> {
    let tree: Tree = serde_json::from_slice(bytes).map_err(|e| CasError::InvalidTree {
        digest: *digest,
        message: e.to_string(),
    })?;
    for e in &tree.entries {
        if e.name.is_empty()
            || e.name == "."
            || e.name == ".."
            || e.name.contains('/')
            || e.name.contains('\0')
        {
            return Err(CasError::InvalidTree {
                digest: *digest,
                message: format!("bad entry name {:?}", e.name),
            });
        }
    }
    Ok(tree)
}

/// Recreates a stored directory at `dest` (which must not exist).
pub async fn materialise_dir(store: &dyn BlobStore, digest: &Digest, dest: &Path) -> Result<()> {
    fs::create_dir(dest).map_err(|e| CasError::io("create dir", dest.display().to_string(), e))?;
    for e in read_tree(store, digest).await?.entries {
        let path = dest.join(&e.name);
        match e.kind {
            OutputKind::Dir => Box::pin(materialise_dir(store, &e.digest, &path)).await?,
            OutputKind::File => store.materialise(&e.digest, &path, e.executable).await?,
        }
    }
    Ok(())
}
