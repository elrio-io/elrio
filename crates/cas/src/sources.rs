//! S3 source objects: metadata lookups at plan time and pinned downloads at
//! ingestion. Separate from [`crate::RemoteStore`] because inputs can live in
//! any bucket.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use core_types::Digest;
use core_types::event::SourceFailure;
use core_types::exec::{RemoteObject, RemoteSources};
use futures::TryStreamExt;
use object_store::path::Path as ObjPath;
use object_store::{GetOptions, ObjectStore, ObjectStoreExt};
use tokio::io::AsyncWriteExt;

use crate::login::Region;
use crate::{CasError, Result};

/// S3 clients per bucket, configured from the standard `AWS_*` variables.
#[derive(Debug, Clone, Default)]
pub struct S3Sources {
    clients: Arc<Mutex<BTreeMap<String, Arc<dyn ObjectStore>>>>,
    /// Folders [`Self::without`] closed.
    closed: Vec<String>,
    /// What [`Self::only_connected`] left open of a team's own buckets.
    connected: Connected,
}

/// A team's own buckets, which are closed but for the places an admin
/// connected (ARCHITECTURE.md §18).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Connected {
    /// The buckets, by name.
    pub buckets: Vec<String>,
    /// The places in them that may be used, such as `s3://lab-data/batch-3/`.
    pub open: Vec<String>,
}

impl Connected {
    /// Whether `url` may be used: it is in another bucket, or in a place
    /// that is open. An address that cannot be compared is not.
    pub fn allows(&self, url: &str) -> bool {
        if self.buckets.is_empty() {
            return true;
        }
        match place(url) {
            None => false,
            Some((bucket, _)) => {
                !self.buckets.contains(&bucket) || self.open.iter().any(|o| s3_inside(url, o))
            }
        }
    }
}

/// A folder's contents, in S3 or on this machine: names and sizes only.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Folder {
    pub location: String,
    /// Each sub-folder's `s3://` address or path, ending in `/`.
    pub folders: Vec<String>,
    pub files: Vec<FolderFile>,
    /// How many more files and sub-folders there are than are listed here.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub not_listed: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One file in a [`Folder`].
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct FolderFile {
    pub name: String,
    pub location: String,
    pub size: u64,
}

/// Splits `s3://bucket/key`.
pub fn parse_s3_url(url: &str) -> Option<(&str, &str)> {
    let (bucket, key) = url.strip_prefix("s3://")?.split_once('/')?;
    (is_bucket(bucket) && !key.is_empty()).then_some((bucket, key))
}

/// Whether S3 could have a bucket of this name: letters, digits, `.`, `-` and
/// `_`, with a letter or a digit at both ends and no two dots together.
fn is_bucket(name: &str) -> bool {
    let end = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let bytes = name.as_bytes();
    end(bytes.first())
        && end(bytes.last())
        && !name.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// An S3 address as its bucket and key, with two spellings of one place, such
/// as `s3://lab/a//b` and `s3://lab/a/b`, made equal: asking S3 for a key
/// (`ObjPath::from`) drops empty parts too, and changes nothing else that
/// could make two different keys one. `None` if it is not an S3 address.
fn place(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("s3://")?;
    let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
    let parts: Vec<&str> = key.split('/').filter(|p| !p.is_empty()).collect();
    is_bucket(bucket).then(|| (bucket.to_lowercase(), parts.join("/")))
}

/// The folder `url` names, spelled one way and ending in `/`, or `None` if
/// it is not an S3 address.
pub fn s3_folder(url: &str) -> Option<String> {
    let (bucket, key) = place(url.trim())?;
    Some(match key.as_str() {
        "" => format!("s3://{bucket}/"),
        key => format!("s3://{bucket}/{key}/"),
    })
}

/// Whether `url`, a file or a folder, is `folder` or inside it.
pub fn s3_inside(url: &str, folder: &str) -> bool {
    let (Some(url), Some(folder)) = (s3_folder(url), s3_folder(folder)) else {
        return false;
    };
    url.starts_with(&folder)
}

/// Whether `url` is in one of these buckets.
pub fn s3_inside_one(url: &str, buckets: &[String]) -> bool {
    place(url).is_some_and(|(bucket, _)| buckets.contains(&bucket))
}

impl S3Sources {
    /// Refuses to look up, read or list anything in these folders
    /// (ARCHITECTURE.md §18).
    pub fn without(mut self, closed: &[String]) -> Self {
        self.closed.extend_from_slice(closed);
        self
    }

    /// Of a team's own buckets, looks up, reads and lists only what is
    /// connected (ARCHITECTURE.md §18).
    pub fn only_connected(mut self, connected: &Connected) -> Self {
        self.connected = connected.clone();
        self
    }

    fn open_to_caller(&self, url: &str) -> Result<()> {
        if !self.connected.allows(url) {
            return Err(CasError::NotConnected(url.to_owned()));
        }
        // An address that cannot be compared is refused too.
        let closed = !self.closed.is_empty()
            && (place(url).is_none() || self.closed.iter().any(|c| s3_inside(url, c)));
        match closed {
            true => Err(CasError::Closed(url.to_owned())),
            false => Ok(()),
        }
    }

    /// Serves `bucket` from `store` instead of S3. For tests.
    pub fn with_store(self, bucket: &str, store: Arc<dyn ObjectStore>) -> Self {
        if let Ok(mut clients) = self.clients.lock() {
            clients.insert(bucket.to_owned(), store);
        }
        self
    }

    async fn client(&self, bucket: &str) -> Result<Arc<dyn ObjectStore>> {
        if !is_bucket(bucket) {
            return Err(CasError::Config(format!(
                "{bucket:?} is not the name of an S3 bucket"
            )));
        }
        let clients = || {
            self.clients
                .lock()
                .map_err(|_| CasError::Config("client cache poisoned".into()))
        };
        if let Some(c) = clients()?.get(bucket) {
            return Ok(c.clone());
        }
        let mut builder = crate::s3::builder(bucket);
        // A bucket answers only in its own region.
        let region = crate::login::region_of(bucket, &crate::s3::client_options()).await;
        if let Region::Is(region) = &region {
            builder = builder.with_region(region);
        }
        let store: Arc<dyn ObjectStore> = Arc::new(
            builder
                .build()
                .map_err(|e| CasError::Config(crate::chain(&e)))?,
        );
        // It may be for the wrong region, so the next file asks again.
        if region == Region::NoAnswer {
            return Ok(store);
        }
        Ok(clients()?.entry(bucket.to_owned()).or_insert(store).clone())
    }

    async fn locate(&self, url: &str) -> Result<(Arc<dyn ObjectStore>, ObjPath, String)> {
        self.open_to_caller(url)?;
        let (bucket, key) = parse_s3_url(url)
            .ok_or_else(|| CasError::Config(format!("not an s3://bucket/key URL: {url}")))?;
        let store = self.client(bucket).await?;
        Ok((store, ObjPath::from(key), bucket.to_owned()))
    }

    pub async fn head_async(&self, url: &str) -> Result<RemoteObject> {
        let (store, key, bucket) = self.locate(url).await?;
        let meta = store
            .head(&key)
            .await
            .map_err(|e| refused("head", url, &e))?;
        crate::login::it_answered(&bucket);
        let etag = meta.e_tag.ok_or_else(|| CasError::Remote {
            op: "head",
            key: url.to_owned(),
            message: "no ETag".into(),
        })?;
        Ok(RemoteObject {
            etag,
            size: meta.size,
            version: meta.version,
        })
    }

    /// Lists an `s3://bucket/prefix/` folder: its sub-folders and its files
    /// with their sizes, at most `max` of each, and how many it left out.
    /// Never reads a file.
    pub async fn list_async(&self, url: &str, max: usize) -> Result<Folder> {
        let rest = url
            .strip_prefix("s3://")
            .ok_or_else(|| CasError::Config(format!("not an s3:// address: {url}")))?;
        let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
        self.open_to_caller(url)?;
        let store = self.client(bucket).await?;
        let prefix = key.trim_end_matches('/');
        let listing = store
            .list_with_delimiter((!prefix.is_empty()).then(|| ObjPath::from(prefix)).as_ref())
            .await
            .map_err(|e| refused("list", url, &e))?;
        crate::login::it_answered(bucket);
        let base = format!("s3://{bucket}/");
        // What is closed is left out as if it were not there.
        let shown = |p: &ObjPath| self.open_to_caller(&format!("{base}{p}")).is_ok();
        let mut listing = listing;
        listing.common_prefixes.retain(shown);
        listing.objects.retain(|o| shown(&o.location));
        let over = |n: usize| n.saturating_sub(max);
        let not_listed = over(listing.common_prefixes.len()) + over(listing.objects.len());
        let folders = listing
            .common_prefixes
            .iter()
            .take(max)
            .map(|p| format!("{base}{p}/"))
            .collect();
        let files = listing
            .objects
            .iter()
            .take(max)
            .map(|o| FolderFile {
                name: o.location.filename().unwrap_or_default().to_owned(),
                location: format!("{base}{}", o.location),
                size: o.size,
            })
            .collect();
        Ok(Folder {
            location: url.to_owned(),
            folders,
            files,
            not_listed,
        })
    }

    /// Reads the object whole, refusing one larger than `max` bytes.
    pub async fn get_async(&self, url: &str, max: u64) -> Result<Vec<u8>> {
        let (store, key, bucket) = self.locate(url).await?;
        let remote = |message: String| CasError::Remote {
            op: "get",
            key: url.to_owned(),
            message,
        };
        let got = store.get(&key).await.map_err(|e| refused("get", url, &e))?;
        crate::login::it_answered(&bucket);
        if got.meta.size > max {
            return Err(remote(format!(
                "{} bytes is more than the limit of {max} bytes",
                got.meta.size
            )));
        }
        let bytes = got.bytes().await.map_err(|e| remote(crate::chain(&e)))?;
        Ok(bytes.to_vec())
    }

    /// Downloads the object to `dest`, failing if it no longer has `etag`
    /// (or, when given, `version`). Hashes while downloading and returns the
    /// BLAKE3 digest and size, so the file never needs reading again.
    pub async fn download(
        &self,
        url: &str,
        etag: &str,
        version: Option<&str>,
        dest: &Path,
    ) -> Result<(Digest, u64)> {
        let (store, key, bucket) = self.locate(url).await?;
        let opts = GetOptions {
            if_match: Some(etag.to_owned()),
            version: version.map(str::to_owned),
            ..Default::default()
        };
        let failed = |cause| CasError::SourceCopy {
            url: url.to_owned(),
            cause,
        };
        let got = store.get_opts(&key, opts).await.map_err(|e| {
            failed(match e {
                object_store::Error::Precondition { .. }
                | object_store::Error::NotModified { .. } => SourceFailure::Changed {
                    message: format!("expected ETag {etag}: {}", crate::chain(&e)),
                },
                e => cause_of(&e),
            })
        })?;
        crate::login::it_answered(&bucket);
        let local = |op: &str, e: std::io::Error| {
            failed(SourceFailure::Local {
                message: format!("{op} {}: {}", dest.display(), crate::chain(&e)),
            })
        };
        // On this thread: another one may still make the file after this
        // download is dropped, when its caller has already tidied up.
        let out = std::fs::File::create_new(dest).map_err(|e| local("create", e))?;
        let mut out = tokio::fs::File::from_std(out);
        let mut stream = got.into_stream();
        let mut hasher = blake3::Hasher::new();
        // A body that breaks partway is a network fault, whatever the error.
        while let Some(chunk) = stream.try_next().await.map_err(|e| {
            failed(SourceFailure::Network {
                message: crate::chain(&e),
            })
        })? {
            hasher.update(&chunk);
            out.write_all(&chunk).await.map_err(|e| local("write", e))?;
        }
        out.sync_all().await.map_err(|e| local("fsync", e))?;
        Ok((Digest::from(hasher.finalize()), hasher.count()))
    }
}

/// Why S3 did not answer `op`, saying what to do when the reason is who
/// elrio is.
fn refused(op: &'static str, url: &str, e: &object_store::Error) -> CasError {
    use object_store::Error::{PermissionDenied, Unauthenticated};
    let message = crate::chain(e);
    match e {
        // Asked at an address that only a machine on AWS has.
        _ if message.contains("169.254.169.254") => CasError::NoLogin(url.to_owned()),
        Unauthenticated { path, .. } if path == "~/.aws" => CasError::BadLogin {
            url: url.to_owned(),
            message,
        },
        PermissionDenied { .. } | Unauthenticated { .. } => CasError::NotAllowed(url.to_owned()),
        _ => CasError::Remote {
            op,
            key: url.to_owned(),
            message,
        },
    }
}

/// The cause of a failed request (ARCHITECTURE.md §14.4).
fn cause_of(e: &object_store::Error) -> SourceFailure {
    let message = crate::chain(e);
    match e {
        object_store::Error::NotFound { .. } => SourceFailure::Gone { message },
        object_store::Error::PermissionDenied { .. }
        | object_store::Error::Unauthenticated { .. } => SourceFailure::Denied { message },
        _ => SourceFailure::Network { message },
    }
}

/// Plan-time lookups are synchronous; each runs on its own thread with its
/// own small runtime, so this is safe from any calling context.
impl RemoteSources for S3Sources {
    fn head(&self, url: &str) -> std::result::Result<RemoteObject, String> {
        blocking(|| self.head_async(url))
    }

    fn get(&self, url: &str, max: u64) -> std::result::Result<Vec<u8>, String> {
        blocking(|| self.get_async(url, max))
    }
}

/// Runs a lookup on its own thread with its own small runtime.
fn blocking<T: Send, F: std::future::Future<Output = Result<T>>>(
    f: impl FnOnce() -> F + Send,
) -> std::result::Result<T, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                rt.block_on(f()).map_err(|e| e.to_string())
            })
            .join()
            .map_err(|_| "remote lookup thread panicked".to_owned())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_has_a_name_that_s3_allows() {
        for name in ["lab-data", "raw.data", "Old_Lab", "1lab"] {
            assert!(is_bucket(name), "{name}");
            assert!(parse_s3_url(&format!("s3://{name}/x")).is_some(), "{name}");
        }
        for name in [
            "",
            "-lab",
            "lab-",
            ".lab",
            ".",
            "..",
            "lab..data",
            "lab data",
            "lab%2e",
            "lab?x",
        ] {
            assert!(!is_bucket(name), "{name}");
            assert_eq!(parse_s3_url(&format!("s3://{name}/x")), None, "{name}");
            assert_eq!(s3_folder(&format!("s3://{name}/x")), None, "{name}");
        }
    }

    #[tokio::test]
    async fn nothing_is_asked_of_a_bucket_that_s3_cannot_have() {
        let s3 = S3Sources::default();
        let dir = tempfile::tempdir().unwrap();
        for url in ["s3://-lab/a/x", "s3://./a/x", "s3://../a/x"] {
            assert!(matches!(s3.head_async(url).await, Err(CasError::Config(_))));
            assert!(matches!(
                s3.get_async(url, 9).await,
                Err(CasError::Config(_))
            ));
            assert!(matches!(
                s3.list_async(url, 9).await,
                Err(CasError::Config(_))
            ));
            let to = dir.path().join("x");
            let copied = s3.download(url, "e", None, &to).await;
            assert!(matches!(copied, Err(CasError::Config(_))));
        }
    }

    #[test]
    fn a_teams_bucket_is_open_only_where_it_is_connected_however_it_is_spelt() {
        let c = Connected {
            buckets: vec!["lab-data".into()],
            open: vec!["s3://lab-data/client-a/".into()],
        };
        for open in ["s3://lab-data/client-a/x", "s3://public/x"] {
            assert!(c.allows(open), "{open}");
        }
        for closed in [
            "s3://lab-data/",
            "s3://lab-data/client-ab/x",
            "s3://LAB-DATA/client-b/x",
            "s3://lab-data//client-b/x",
            "s3:///x",
        ] {
            assert!(!c.allows(closed), "{closed}");
        }
    }

    #[test]
    fn a_folder_holds_what_is_under_it_however_it_is_spelt() {
        let folder = "s3://lab-data/client-a/";
        for inside in [
            "s3://lab-data/client-a",
            "s3://lab-data/client-a/",
            "s3://lab-data/client-a/x.fastq.gz",
            "s3://lab-data//client-a//deep/x",
            "s3://LAB-DATA/client-a/x",
        ] {
            assert!(s3_inside(inside, folder), "{inside}");
        }
        for outside in [
            "s3://lab-data/client-ab/x",
            "s3://lab-data/",
            "s3://other/client-a/x",
            "/client-a/x",
        ] {
            assert!(!s3_inside(outside, folder), "{outside}");
        }
        assert_eq!(s3_folder("s3://lab-data"), Some("s3://lab-data/".into()));
        assert_eq!(s3_folder("s3:///x"), None);
        assert_eq!(s3_folder("/data"), None);
    }

    #[tokio::test]
    async fn a_closed_folder_is_neither_read_nor_listed() {
        let s3: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
        for key in ["client-a/reads/x.fq", "shared/genome.fa", "loose.txt"] {
            s3.put(&ObjPath::from(key), b"data".to_vec().into())
                .await
                .unwrap();
        }
        let open = S3Sources::default().with_store("lab", s3);
        let closed = open.clone().without(&["s3://lab/client-a/".to_owned()]);
        let file = "s3://lab/client-a/reads/x.fq";
        assert!(open.head_async(file).await.is_ok());
        for refused in [
            closed.head_async(file).await.unwrap_err(),
            closed
                .head_async("s3://lab//client-a/reads/x.fq")
                .await
                .unwrap_err(),
            closed.get_async(file, 100).await.unwrap_err(),
            closed
                .list_async("s3://lab/client-a", 10)
                .await
                .unwrap_err(),
            closed
                .list_async("s3://lab/client-a/reads/", 10)
                .await
                .unwrap_err(),
            // One that cannot be compared with it.
            closed
                .head_async("s3://lab%2Fclient-a/reads/x.fq")
                .await
                .unwrap_err(),
        ] {
            assert!(matches!(refused, CasError::Closed(_)), "{refused}");
        }
        // The folder above does not say that it is there, even in a count.
        let above = closed.list_async("s3://lab/", 1).await.unwrap();
        assert_eq!(above.folders, ["s3://lab/shared/"]);
        assert_eq!(above.not_listed, 0);
        assert!(closed.head_async("s3://lab/shared/genome.fa").await.is_ok());
    }
}
