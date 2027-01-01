//! A run's results as a folder of ordinary files (ARCHITECTURE.md §15.4):
//! where each goes, and writing them so that the folder appears complete or
//! not at all.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cas::{BlobStore, CasError};
use core_types::Digest;
use core_types::spec::OutputKind;
use futures::{StreamExt, TryStreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::view::{OutputView, RunState, RunView};

/// How many files are copied, or folders listed, at a time.
const AT_ONCE: usize = 8;

/// How much of a file is copied at a time.
const CHUNK: usize = 1 << 20;

/// The waits before a file that broke off on its way is asked for again.
const PAUSES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(20),
];

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("{} is already there, and elrio doesn't write over anything: name a new folder", .0.display())]
    Taken(PathBuf),
    #[error("{result}: {source}")]
    Result {
        result: String,
        #[source]
        source: CasError,
    },
    #[error("{result}: it broke off on its way from the store: {source}")]
    BrokeOff {
        result: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{result}: what the store holds is not what the step made ({actual}, not {digest})")]
    Changed {
        result: String,
        digest: Digest,
        actual: Digest,
    },
    #[error(
        "two results would both be {0}: this disk doesn't tell capital and small letters apart, so save them on one that does"
    )]
    SameName(String),
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

type Result<T, E = ExportError> = std::result::Result<T, E>;

/// A result of a run and its place in the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    /// `<step>/<sample>/<file>`, or `<step>/<file>` for a step run once.
    pub path: String,
    pub digest: Digest,
    pub size: u64,
    pub kind: OutputKind,
}

/// The results of a run that succeeded, each at its place: its end results,
/// or with `all` what its steps made for each other too. `None` for any other
/// run, whose results are not complete.
pub fn placed(v: &RunView, all: bool) -> Option<Vec<Placed>> {
    if v.state != RunState::Succeeded {
        return None;
    }
    let mut out = Vec::new();
    for s in v.steps.values() {
        let folder = match &s.key {
            Some(key) => format!("{}/{key}", s.group),
            None => s.group.clone(),
        };
        // Two outputs of a step can have one file name, in different folders
        // of its own. The output's name then tells them apart, whether or
        // not both are end results, so that a file has one place.
        let names: BTreeSet<String> = s
            .outputs
            .iter()
            .map(|o| file_name(o).to_lowercase())
            .collect();
        let apart = names.len() < s.outputs.len();
        for o in s.outputs.iter().filter(|o| all || !o.read_by_a_step) {
            let file = file_name(o);
            out.push(Placed {
                path: if apart {
                    format!("{folder}/{}/{file}", o.name)
                } else {
                    format!("{folder}/{file}")
                },
                digest: o.digest,
                size: o.size,
                kind: o.kind,
            });
        }
    }
    Some(out)
}

fn file_name(o: &OutputView) -> &str {
    if o.file_name.is_empty() {
        &o.name
    } else {
        &o.file_name
    }
}

/// One file to copy.
#[derive(Debug, Clone)]
struct File {
    path: String,
    digest: Digest,
    executable: bool,
}

/// Every folder, each after the one it is in, and every file of `results`.
async fn listed(store: &dyn BlobStore, results: &[Placed]) -> Result<(Vec<String>, Vec<File>)> {
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for r in results {
        match r.kind {
            OutputKind::File => files.push(File {
                path: r.path.clone(),
                digest: r.digest,
                executable: false,
            }),
            OutputKind::Dir => folders.push((r.path.clone(), r.digest)),
        }
    }
    let mut dirs: Vec<String> = Vec::new();
    // A level at a time, several folders at once: each comes from S3.
    while !folders.is_empty() {
        dirs.extend(folders.iter().map(|(path, _)| path.clone()));
        let trees: Vec<_> = futures::stream::iter(std::mem::take(&mut folders))
            .map(async |(path, digest)| {
                let tree = cas::tree::read_tree(store, &digest)
                    .await
                    .map_err(|source| ExportError::Result {
                        result: path.clone(),
                        source,
                    })?;
                Ok::<_, ExportError>((path, tree))
            })
            .buffered(AT_ONCE)
            .try_collect()
            .await?;
        for (path, tree) in trees {
            for e in tree.entries {
                let inside = format!("{path}/{}", e.name);
                match e.kind {
                    OutputKind::Dir => folders.push((inside, e.digest)),
                    OutputKind::File => files.push(File {
                        path: inside,
                        digest: e.digest,
                        executable: e.executable,
                    }),
                }
            }
        }
    }
    Ok((dirs, files))
}

/// The folder while it is being written, beside its place. Gone when
/// dropped, unless it was moved there.
struct Unfinished(PathBuf);

impl Drop for Unfinished {
    fn drop(&mut self) {
        // A write that was under way when the copy was given up can still
        // put a file in it.
        for _ in 0..10 {
            match std::fs::remove_dir_all(&self.0) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => return,
            }
        }
    }
}

/// Refuses a place where there is something, even an empty folder: it can be
/// where a shell is, or another disk's.
fn check_free(dest: &Path) -> Result<()> {
    match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ExportError::Write {
            path: dest.to_owned(),
            source,
        }),
        Ok(_) => Err(ExportError::Taken(dest.to_owned())),
    }
}

/// Writes `results` from `store` to the new folder `dest`, and returns how
/// many files that was. Each is checked against its fingerprint. They are
/// written beside `dest`, reach the disk, and are moved there in one step, so
/// `dest` has all of them or does not exist. They are copies: changing one
/// leaves the store as it was. `copied` counts the bytes as they arrive.
pub async fn save(
    store: Arc<dyn BlobStore>,
    results: &[Placed],
    dest: &Path,
    copied: &AtomicU64,
) -> Result<usize> {
    let at = |path: &Path| {
        let path = path.to_owned();
        move |source| ExportError::Write { path, source }
    };
    let dest = &std::path::absolute(dest).map_err(at(dest))?;
    check_free(dest)?;
    let (folders, files) = listed(store.as_ref(), results).await?;
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let parent = dest.parent().unwrap_or(dest);
    let tmp = Unfinished(parent.join(format!("{name}.unfinished-{}", ulid::Ulid::generate())));
    std::fs::create_dir_all(&tmp.0).map_err(at(&tmp.0))?;
    // Each folder is made once. One that is there already has the name of
    // another, on a disk where `A` and `a` are the same.
    let mut made = BTreeSet::from([tmp.0.clone()]);
    for path in results.iter().map(|r| &r.path) {
        if let Some((holder, _)) = path.rsplit_once('/') {
            let mut dir = tmp.0.clone();
            for part in holder.split('/') {
                dir.push(part);
                if made.insert(dir.clone()) {
                    match std::fs::create_dir(&dir) {
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            return Err(ExportError::SameName(holder.to_owned()));
                        }
                        other => other.map_err(at(&dir))?,
                    }
                }
            }
        }
    }
    for path in &folders {
        let dir = tmp.0.join(path);
        match std::fs::create_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(ExportError::SameName(path.clone()));
            }
            other => other.map_err(at(&dir))?,
        }
        made.insert(dir);
    }
    futures::stream::iter(&files)
        .map(async |f| copy(store.as_ref(), f, &tmp.0.join(&f.path), copied).await)
        .buffer_unordered(AT_ONCE)
        .try_collect::<Vec<()>>()
        .await?;
    // The names in a folder reach the disk with the folder.
    for dir in &made {
        sync_dir(dir).map_err(at(dir))?;
    }
    std::fs::rename(&tmp.0, dest).map_err(|source| {
        // Somebody filled the place in the meantime.
        match check_free(dest) {
            Err(taken @ ExportError::Taken(_)) => taken,
            _ => at(dest)(source),
        }
    })?;
    sync_dir(parent).map_err(at(parent))?;
    Ok(files.len())
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Copies one file, and asks for it again when it breaks off on its way.
async fn copy(store: &dyn BlobStore, f: &File, dest: &Path, copied: &AtomicU64) -> Result<()> {
    let mut pauses = PAUSES.iter();
    loop {
        let so_far = AtomicU64::new(0);
        let e = match copy_once(store, f, dest, copied, &so_far).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        let may_pass = match &e {
            ExportError::Result { source, .. } => source.may_pass(),
            // A store that checks what it reads says this of wrong bytes.
            ExportError::BrokeOff { source, .. } => {
                source.kind() != std::io::ErrorKind::InvalidData
            }
            _ => false,
        };
        let Some(pause) = pauses.next().filter(|_| may_pass) else {
            return Err(e);
        };
        copied.fetch_sub(so_far.into_inner(), Ordering::Relaxed);
        match std::fs::remove_file(dest) {
            Err(source) if source.kind() != std::io::ErrorKind::NotFound => {
                return Err(ExportError::Write {
                    path: dest.to_owned(),
                    source,
                });
            }
            _ => {}
        }
        tracing::warn!("{e}; trying again");
        tokio::time::sleep(*pause).await;
    }
}

async fn copy_once(
    store: &dyn BlobStore,
    f: &File,
    dest: &Path,
    copied: &AtomicU64,
    so_far: &AtomicU64,
) -> Result<()> {
    let wrong = |source: std::io::Error| match source.kind() {
        std::io::ErrorKind::AlreadyExists => ExportError::SameName(f.path.clone()),
        _ => ExportError::Write {
            path: dest.to_owned(),
            source,
        },
    };
    let mut from = store
        .stream(&f.digest)
        .await
        .map_err(|source| ExportError::Result {
            result: f.path.clone(),
            source,
        })?;
    let mut to = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if f.executable { 0o777 } else { 0o666 })
        .open(dest)
        .await
        .map_err(wrong)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = from
            .read(&mut buf)
            .await
            .map_err(|source| ExportError::BrokeOff {
                result: f.path.clone(),
                source,
            })?;
        if n == 0 {
            break;
        }
        let piece = buf.get(..n).unwrap_or_default();
        hasher.update(piece);
        to.write_all(piece).await.map_err(wrong)?;
        so_far.fetch_add(n as u64, Ordering::Relaxed);
        copied.fetch_add(n as u64, Ordering::Relaxed);
    }
    to.flush().await.map_err(wrong)?;
    to.sync_all().await.map_err(wrong)?;
    let actual = Digest::from(hasher.finalize());
    if actual != f.digest {
        return Err(ExportError::Changed {
            result: f.path.clone(),
            digest: f.digest,
            actual,
        });
    }
    Ok(())
}
