//! The file at a store's root that says which install it belongs to
//! (ARCHITECTURE.md §5.3). This crate only keeps the bytes; the engine
//! decides what they mean. The marker is never a blob and never hashed.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::TryStreamExt;
use object_store::path::Path as ObjPath;
use object_store::{ObjectStoreExt, PutMode, PutOptions, PutPayload};

use crate::{CasError, LocalStore, RemoteStore, Result};

/// The marker's name at the root of a store.
pub const MARKER: &str = "install.json";

/// The areas whose files show that a folder was used as a store.
const AREAS: [&str; 6] = ["cas", "imports", "runs", "logs", "ac", "images"];

/// A place that can carry a marker: a store, or one machine's cache.
#[async_trait]
pub trait Marked: Send + Sync {
    /// `s3://bucket/prefix`, or the folder's path.
    fn location(&self) -> String;
    /// The marker's bytes, if there is one.
    async fn read_marker(&self) -> Result<Option<Vec<u8>>>;
    /// Writes the marker if there is none. False if one was already there,
    /// in which case nothing is written.
    async fn create_marker(&self, bytes: Vec<u8>) -> Result<bool>;
    /// Writes the marker, replacing any.
    async fn replace_marker(&self, bytes: Vec<u8>) -> Result<()>;
    /// Whether the place holds any file but the marker: blobs or logs, in
    /// any area.
    async fn holds_files(&self) -> Result<bool>;
}

/// Whether `dir` is the root of a store that an install has used.
pub fn is_store(dir: &Path) -> bool {
    dir.join(MARKER).is_file() && dir.join("cas").is_dir()
}

impl LocalStore {
    fn marker_path(&self) -> PathBuf {
        self.root().join(MARKER)
    }

    /// Writes `bytes` to a new temp file in the store, synced.
    pub(crate) fn marker_temp(&self, bytes: &[u8]) -> Result<PathBuf> {
        let tmp = self.tmp_path();
        let io_err = |e| CasError::io("write", tmp.display().to_string(), e);
        if let Some(parent) = tmp.parent() {
            fs::create_dir_all(parent).map_err(io_err)?;
        }
        let mut f = fs::File::create(&tmp).map_err(io_err)?;
        f.write_all(bytes).map_err(io_err)?;
        f.sync_all().map_err(io_err)?;
        Ok(tmp)
    }
}

/// Whether `dir` holds a regular file anywhere below it.
fn any_file(dir: &Path) -> bool {
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                Ok(_) => return true,
                Err(_) => {}
            }
        }
    }
    false
}

#[async_trait]
impl Marked for LocalStore {
    fn location(&self) -> String {
        self.root().display().to_string()
    }

    async fn read_marker(&self) -> Result<Option<Vec<u8>>> {
        let path = self.marker_path();
        match fs::read(&path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(CasError::io("read", path.display().to_string(), e)),
        }
    }

    async fn create_marker(&self, bytes: Vec<u8>) -> Result<bool> {
        let tmp = self.marker_temp(&bytes)?;
        let path = self.marker_path();
        // link() refuses to replace, so of two writers exactly one wins.
        let linked = fs::hard_link(&tmp, &path);
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(CasError::io("create", path.display().to_string(), e)),
        }
    }

    async fn replace_marker(&self, bytes: Vec<u8>) -> Result<()> {
        let tmp = self.marker_temp(&bytes)?;
        let path = self.marker_path();
        fs::rename(&tmp, &path).map_err(|e| CasError::io("replace", path.display().to_string(), e))
    }

    async fn holds_files(&self) -> Result<bool> {
        Ok(AREAS.iter().any(|a| any_file(&self.root().join(a))))
    }
}

impl RemoteStore {
    fn marker_key(&self) -> ObjPath {
        self.key(MARKER.to_owned())
    }

    fn remote_err<'a>(
        op: &'static str,
        key: &'a ObjPath,
    ) -> impl FnOnce(object_store::Error) -> CasError + 'a {
        move |e| CasError::Remote {
            op,
            key: key.to_string(),
            message: crate::chain(&e),
        }
    }
}

#[async_trait]
impl Marked for RemoteStore {
    fn location(&self) -> String {
        self.location.clone()
    }

    async fn read_marker(&self) -> Result<Option<Vec<u8>>> {
        let key = self.marker_key();
        match self.first.get(&key).await {
            Ok(got) => Ok(Some(
                got.bytes()
                    .await
                    .map_err(Self::remote_err("read", &key))?
                    .to_vec(),
            )),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(Self::remote_err("read", &key)(e)),
        }
    }

    async fn create_marker(&self, bytes: Vec<u8>) -> Result<bool> {
        let key = self.marker_key();
        let opts = PutOptions {
            mode: PutMode::Create,
            ..PutOptions::default()
        };
        match self
            .first
            .put_opts(&key, PutPayload::from(bytes), opts)
            .await
        {
            Ok(_) => Ok(true),
            Err(object_store::Error::AlreadyExists { .. }) => Ok(false),
            Err(e) => Err(Self::remote_err("create", &key)(e)),
        }
    }

    async fn replace_marker(&self, bytes: Vec<u8>) -> Result<()> {
        let key = self.marker_key();
        self.first
            .put(&key, PutPayload::from(bytes))
            .await
            .map_err(Self::remote_err("replace", &key))?;
        Ok(())
    }

    async fn holds_files(&self) -> Result<bool> {
        let marker = self.marker_key();
        let prefix = (!self.prefix.is_empty()).then(|| ObjPath::from(self.prefix.as_str()));
        let mut listing = self.store.list(prefix.as_ref());
        while let Some(meta) = listing
            .try_next()
            .await
            .map_err(Self::remote_err("list", &marker))?
        {
            if meta.location != marker {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
