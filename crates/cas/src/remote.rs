//! Object-store backend (S3 and compatible), via the `object_store` crate.
//!
//! ```text
//! <prefix>/imports/ab/cd/<hex>      imported blobs (Scope::Imports)
//! <prefix>/runs/<run>/ab/cd/<hex>   one run's blobs (Scope::Run)
//! <prefix>/cas/ab/cd/<hex>   the old shared area: unscoped stores, and reads
//!                            that a scoped area cannot answer
//! <prefix>/ac/                the old action cache: no longer read or written
//! <prefix>/logs/<run>/<step>/<attempt>/<file>   saved logs, gzip, write-once
//! ```
//!
//! Blob uploads are unconditional: keys are content addresses, so an
//! overwrite writes identical bytes. Files are hashed locally first, so the
//! key is known before upload.
//!
//! On S3, every upload carries a CRC64NVME checksum, so S3 refuses one whose
//! bytes differ from those hashed here, and a copy between areas is made on
//! the server side and checked against its source's checksum (`s3raw`).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use core_types::Digest;
use core_types::logs::LogKey;
use futures::TryStreamExt;
use object_store::path::Path as ObjPath;
use object_store::{
    Attribute, Attributes, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload,
    WriteMultipart,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::s3raw::{CopyLimits, S3Raw};
use crate::{BlobStore, CasError, ImageIndex, LogStore, PutLog, PutReceipt, Result, Scope};

/// Files at or above this size are uploaded in parts.
const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
const PART_SIZE: usize = 16 * 1024 * 1024;
const UPLOAD_CONCURRENCY: usize = 8;

#[derive(Debug, Clone)]
pub struct RemoteStore {
    pub(crate) store: Arc<dyn ObjectStore>,
    /// The same, but soon gives up when it can't be reached. For its marker,
    /// which is read before anything else.
    pub(crate) first: Arc<dyn ObjectStore>,
    /// Signs links to blobs, when the store can (S3).
    signer: Option<Arc<dyn object_store::signer::Signer>>,
    pub(crate) prefix: String,
    /// Where it is, for messages and the install's history:
    /// `s3://bucket/prefix`, or the object store and prefix.
    pub(crate) location: String,
    /// Local directory for partial downloads (renamed into place when complete).
    tmp: PathBuf,
    /// The area blobs are written to and read from first; `None` is the old
    /// shared area, `cas/`.
    scope: Option<Scope>,
    /// Server-side copies and checksums, when the store is S3.
    raw: Option<Arc<S3Raw>>,
}

fn remote<'a>(
    op: &'static str,
    key: &'a ObjPath,
) -> impl FnOnce(object_store::Error) -> CasError + 'a {
    move |e| CasError::Remote {
        op,
        key: key.to_string(),
        message: crate::chain(&e),
    }
}

impl RemoteStore {
    pub fn new(store: Arc<dyn ObjectStore>, prefix: &str, tmp: impl Into<PathBuf>) -> Result<Self> {
        let tmp = tmp.into();
        std::fs::create_dir_all(&tmp)
            .map_err(|e| CasError::io("create dir", tmp.display().to_string(), e))?;
        let prefix = prefix.trim_matches('/').to_owned();
        Ok(Self {
            location: format!("{store}/{prefix}"),
            first: store.clone(),
            store,
            signer: None,
            prefix,
            tmp,
            scope: None,
            raw: None,
        })
    }

    /// The same store, bound to `scope`'s area.
    pub fn with_scope(&self, scope: Scope) -> Self {
        let mut s = self.clone();
        s.scope = Some(scope);
        s
    }

    /// Changes when a server-side copy becomes a multipart copy, and its part
    /// size. For tests, which cannot afford objects over 5 GB.
    pub fn with_copy_limits(mut self, limits: CopyLimits) -> Self {
        if let Some(raw) = &self.raw {
            let mut copied = S3Raw::clone(raw);
            copied.limits = limits;
            self.raw = Some(Arc::new(copied));
        }
        self
    }

    /// Opens `s3://bucket[/prefix]`. Credentials, region and endpoint come
    /// from the standard `AWS_*` environment variables (e.g.
    /// `AWS_ENDPOINT_URL` and `AWS_ALLOW_HTTP=true` for a local emulator).
    pub fn s3(url: &str, tmp: impl Into<PathBuf>) -> Result<Self> {
        let rest = url
            .strip_prefix("s3://")
            .ok_or_else(|| CasError::Config(format!("not an s3:// URL: {url}")))?;
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        Self::from_s3(bucket, prefix, tmp, &crate::s3::builder(bucket))
    }

    /// The store at `prefix` of `bucket`, which `client` reaches.
    pub(crate) fn from_s3(
        bucket: &str,
        prefix: &str,
        tmp: impl Into<PathBuf>,
        client: &object_store::aws::AmazonS3Builder,
    ) -> Result<Self> {
        let quick = client
            .clone()
            .with_conditional_put(object_store::aws::S3ConditionalPut::ETagMatch)
            .with_checksum_algorithm(object_store::aws::Checksum::CRC64NVME);
        let builder = quick.clone().with_retry(crate::s3::retries());
        let build = |b: object_store::aws::AmazonS3Builder| {
            b.build()
                .map(Arc::new)
                .map_err(|e| CasError::Config(crate::chain(&e)))
        };
        let store = build(builder.clone())?;
        let mut s = Self::new(store.clone(), prefix, tmp)?;
        s.first = build(quick)?;
        s.location = match s.prefix.as_str() {
            "" => format!("s3://{bucket}"),
            p => format!("s3://{bucket}/{p}"),
        };
        s.raw = Some(Arc::new(S3Raw::new(
            &builder,
            store.clone(),
            &crate::s3::client_options(),
        )?));
        s.signer = Some(store);
        Ok(s)
    }

    pub(crate) fn key(&self, rest: String) -> ObjPath {
        if self.prefix.is_empty() {
            ObjPath::from(rest)
        } else {
            ObjPath::from(format!("{}/{rest}", self.prefix))
        }
    }

    fn key_in(&self, scope: Option<&Scope>, d: &Digest) -> ObjPath {
        let h = d.to_hex();
        let area = scope.map_or_else(|| "cas".to_owned(), Scope::dir);
        self.key(format!("{area}/{}/{}/{h}", &h[..2], &h[2..4]))
    }

    /// Where this store writes `d`: in its own area.
    fn blob_key(&self, d: &Digest) -> ObjPath {
        self.key_in(self.scope.as_ref(), d)
    }

    async fn exists(&self, key: &ObjPath) -> Result<bool> {
        match self.store.head(key).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(remote("head", key)(e)),
        }
    }

    /// Whether a saved file is here.
    pub(crate) async fn has_log(&self, key: &LogKey) -> Result<bool> {
        self.exists(&self.key(key.path())).await
    }

    /// Where `d` can be read: this store's area, or else the old shared area.
    async fn read_key(&self, d: &Digest) -> Result<Option<ObjPath>> {
        let own = self.blob_key(d);
        if self.exists(&own).await? {
            return Ok(Some(own));
        }
        if self.scope.is_some() {
            let legacy = self.key_in(None, d);
            if self.exists(&legacy).await? {
                return Ok(Some(legacy));
            }
        }
        Ok(None)
    }

    /// The CRC64NVME checksum S3 holds for `d` in this store's area (or the
    /// old shared area), when the store is S3 and the blob was uploaded with
    /// one.
    pub async fn crc64nvme(&self, d: &Digest) -> Result<Option<String>> {
        let (Some(raw), Some(key)) = (&self.raw, self.read_key(d).await?) else {
            return Ok(None);
        };
        Ok(raw.head(key.as_ref()).await?.and_then(|h| h.crc64nvme))
    }

    /// Checks a copy that `object_store` made, by downloading it: for stores
    /// that are not S3, which are small and used in tests.
    async fn check_by_download(&self, key: &ObjPath, d: &Digest) -> Result<u64> {
        let got = self.store.get(key).await.map_err(remote("get", key))?;
        let bytes = got.bytes().await.map_err(remote("get", key))?;
        let actual = Digest::of_blob(&bytes);
        if actual != *d {
            return Err(CasError::CopyMismatch {
                digest: *d,
                detail: format!("its bytes hash to {actual}"),
            });
        }
        Ok(bytes.len() as u64)
    }

    async fn upload_file(&self, src: &Path, key: &ObjPath, size: u64) -> Result<()> {
        let mut file = tokio::fs::File::open(src)
            .await
            .map_err(|e| CasError::io("open", src.display().to_string(), e))?;
        if size < MULTIPART_THRESHOLD {
            let mut buf = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
            file.read_to_end(&mut buf)
                .await
                .map_err(|e| CasError::io("read", src.display().to_string(), e))?;
            self.store
                .put(key, PutPayload::from(buf))
                .await
                .map_err(remote("put", key))?;
            return Ok(());
        }
        let upload = self
            .store
            .put_multipart(key)
            .await
            .map_err(remote("start multipart", key))?;
        let mut writer = WriteMultipart::new_with_chunk_size(upload, PART_SIZE);
        let mut buf = vec![0u8; PART_SIZE];
        loop {
            let n = file
                .read(&mut buf)
                .await
                .map_err(|e| CasError::io("read", src.display().to_string(), e))?;
            if n == 0 {
                break;
            }
            writer
                .wait_for_capacity(UPLOAD_CONCURRENCY)
                .await
                .map_err(remote("upload part", key))?;
            writer.write(&buf[..n]);
        }
        writer
            .finish()
            .await
            .map_err(remote("finish multipart", key))?;
        Ok(())
    }
}

/// Hashes a local file without loading it into memory.
async fn hash_file(src: &Path) -> Result<(Digest, u64)> {
    let src = src.to_owned();
    tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&src)
            .map_err(|e| CasError::io("open", src.display().to_string(), e))?;
        let mut hasher = blake3::Hasher::new();
        hasher
            .update_reader(f)
            .map_err(|e| CasError::io("read", src.display().to_string(), e))?;
        let size = hasher.count();
        Ok((Digest::from(hasher.finalize()), size))
    })
    .await
    .map_err(|e| CasError::Join(e.to_string()))?
}

#[async_trait]
impl BlobStore for RemoteStore {
    async fn signed_url(
        &self,
        d: &Digest,
        expires_in: std::time::Duration,
        save_as: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(signer) = &self.signer else {
            return Ok(None);
        };
        let key = self.read_key(d).await?.unwrap_or_else(|| self.blob_key(d));
        // S3 sends the header that the link asks for, and the signature
        // covers it.
        let mut options = object_store::signer::SignedUrlOptions::default();
        if let Some(header) = save_as {
            options = options.with_query([("response-content-disposition", header)]);
        }
        let url = signer
            .signed_url_opts(
                object_store::signer::Method::GET,
                &key,
                expires_in,
                &options,
            )
            .await
            .map_err(remote("sign", &key))?;
        Ok(Some(url.to_string()))
    }

    fn scoped(&self, scope: Scope) -> Arc<dyn BlobStore> {
        Arc::new(self.with_scope(scope))
    }

    async fn copy_in(&self, from: Scope, d: &Digest) -> Result<PutReceipt> {
        let dst = self.blob_key(d);
        if let Ok(meta) = self.store.head(&dst).await {
            return Ok(PutReceipt {
                digest: *d,
                size: meta.size,
                created: false,
            });
        }
        let src = self
            .with_scope(from)
            .read_key(d)
            .await?
            .ok_or(CasError::NotFound(*d))?;
        let Some(raw) = &self.raw else {
            self.store
                .copy(&src, &dst)
                .await
                .map_err(remote("copy", &dst))?;
            return match self.check_by_download(&dst, d).await {
                Ok(size) => Ok(PutReceipt {
                    digest: *d,
                    size,
                    created: true,
                }),
                Err(e) => {
                    let _ = self.store.delete(&dst).await;
                    Err(e)
                }
            };
        };
        let head = raw
            .head(src.as_ref())
            .await?
            .ok_or(CasError::NotFound(*d))?;
        let copied = raw.copy(src.as_ref(), dst.as_ref(), head.size).await?;
        // A source uploaded before checksums were sent has none; its copy is
        // then checked when it is read, which always hashes.
        if let (Some(want), Some(got)) = (&head.crc64nvme, &copied)
            && want != got
        {
            let _ = self.store.delete(&dst).await;
            return Err(CasError::CopyMismatch {
                digest: *d,
                detail: format!("its CRC64NVME is {got}, its source's {want}"),
            });
        }
        Ok(PutReceipt {
            digest: *d,
            size: head.size,
            created: true,
        })
    }

    async fn remove(&self, d: &Digest) -> Result<()> {
        let key = self.blob_key(d);
        if let Some(raw) = &self.raw {
            return raw.remove(key.as_ref()).await;
        }
        match self.store.delete(&key).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(remote("delete", &key)(e)),
        }
    }

    async fn held(&self, d: &Digest) -> Result<Option<crate::OwnCopy>> {
        let key = self.blob_key(d);
        match self.store.head(&key).await {
            Ok(meta) => Ok(Some(crate::OwnCopy {
                size: meta.size,
                frees: meta.size,
            })),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(remote("head", &key)(e)),
        }
    }

    async fn has(&self, d: &Digest) -> Result<bool> {
        Ok(self.read_key(d).await?.is_some())
    }

    async fn put_file(&self, src: &Path, expected: Option<Digest>) -> Result<PutReceipt> {
        let (digest, size) = hash_file(src).await?;
        if let Some(expected) = expected
            && expected != digest
        {
            return Err(CasError::DigestMismatch {
                expected,
                actual: digest,
            });
        }
        if self.exists(&self.blob_key(&digest)).await? {
            return Ok(PutReceipt {
                digest,
                size,
                created: false,
            });
        }
        self.upload_file(src, &self.blob_key(&digest), size).await?;
        Ok(PutReceipt {
            digest,
            size,
            created: true,
        })
    }

    async fn put_hashed(&self, src: &Path, digest: Digest, size: u64) -> Result<PutReceipt> {
        if self.exists(&self.blob_key(&digest)).await? {
            return Ok(PutReceipt {
                digest,
                size,
                created: false,
            });
        }
        self.upload_file(src, &self.blob_key(&digest), size).await?;
        Ok(PutReceipt {
            digest,
            size,
            created: true,
        })
    }

    async fn put_bytes(&self, bytes: Vec<u8>) -> Result<PutReceipt> {
        let digest = Digest::of_blob(&bytes);
        let size = bytes.len() as u64;
        if self.exists(&self.blob_key(&digest)).await? {
            return Ok(PutReceipt {
                digest,
                size,
                created: false,
            });
        }
        let key = self.blob_key(&digest);
        self.store
            .put(&key, PutPayload::from(bytes))
            .await
            .map_err(remote("put", &key))?;
        Ok(PutReceipt {
            digest,
            size,
            created: true,
        })
    }

    async fn open(&self, d: &Digest) -> Result<Box<dyn AsyncRead + Send + Unpin>> {
        let key = self.read_key(d).await?.ok_or(CasError::NotFound(*d))?;
        let got = match self.store.get(&key).await {
            Ok(g) => g,
            Err(object_store::Error::NotFound { .. }) => return Err(CasError::NotFound(*d)),
            Err(e) => return Err(remote("get", &key)(e)),
        };
        let stream = got.into_stream().map_err(std::io::Error::other);
        Ok(Box::new(tokio_util::io::StreamReader::new(stream)))
    }

    async fn materialise(&self, d: &Digest, dest: &Path, executable: bool) -> Result<()> {
        let tmp = self.tmp.join(ulid::Ulid::generate().to_string());
        let io = |op, p: &Path, e| CasError::io(op, p.display().to_string(), e);
        let result = async {
            let mut reader = self.open(d).await?;
            let mut out = tokio::fs::File::create_new(&tmp)
                .await
                .map_err(|e| io("create", &tmp, e))?;
            let mut hasher = blake3::Hasher::new();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = reader
                    .read(&mut buf)
                    .await
                    .map_err(|e| io("download", &tmp, e))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                out.write_all(&buf[..n])
                    .await
                    .map_err(|e| io("write", &tmp, e))?;
            }
            out.sync_all().await.map_err(|e| io("fsync", &tmp, e))?;
            let actual = Digest::from(hasher.finalize());
            if actual != *d {
                return Err(CasError::Corrupt { digest: *d, actual });
            }
            let mode = if executable { 0o555 } else { 0o444 };
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
                .map_err(|e| io("chmod", &tmp, e))?;
            if dest.exists() {
                return Err(io(
                    "create",
                    dest,
                    std::io::Error::from(std::io::ErrorKind::AlreadyExists),
                ));
            }
            std::fs::rename(&tmp, dest).map_err(|e| io("rename", dest, e))
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }
}

#[async_trait]
impl LogStore for RemoteStore {
    async fn put_log(&self, key: &LogKey, gz: Vec<u8>) -> Result<PutLog> {
        let path = self.key(key.path());
        let mut attributes = Attributes::new();
        attributes.insert(Attribute::ContentType, key.file.content_type().into());
        attributes.insert(Attribute::ContentEncoding, "gzip".into());
        let opts = PutOptions {
            mode: PutMode::Create,
            attributes,
            ..Default::default()
        };
        match self.store.put_opts(&path, PutPayload::from(gz), opts).await {
            Ok(_) => Ok(PutLog::Created),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => Ok(PutLog::Exists),
            Err(e) => Err(remote("conditional put", &path)(e)),
        }
    }

    async fn get_log(&self, key: &LogKey) -> Result<Vec<u8>> {
        let path = self.key(key.path());
        match self.store.get(&path).await {
            Ok(g) => Ok(g.bytes().await.map_err(remote("get", &path))?.to_vec()),
            Err(object_store::Error::NotFound { .. }) => Err(CasError::LogNotFound(key.path())),
            Err(e) => Err(remote("get", &path)(e)),
        }
    }
}

#[async_trait]
impl ImageIndex for RemoteStore {
    async fn put_image(&self, id: &str, platform: &str, archive: &Digest) -> Result<PutLog> {
        let path = self.key(crate::image_path(id, platform)?);
        let opts = PutOptions {
            mode: PutMode::Create,
            ..Default::default()
        };
        let body = PutPayload::from(archive.to_hex().into_bytes());
        match self.store.put_opts(&path, body, opts).await {
            Ok(_) => Ok(PutLog::Created),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => Ok(PutLog::Exists),
            Err(e) => Err(remote("conditional put", &path)(e)),
        }
    }

    async fn get_image(&self, id: &str, platform: &str) -> Result<Option<Digest>> {
        let name = crate::image_path(id, platform)?;
        let path = self.key(name.clone());
        match self.store.get(&path).await {
            Ok(g) => {
                let bytes = g.bytes().await.map_err(remote("get", &path))?;
                crate::parse_image_entry(&name, &bytes).map(Some)
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(remote("get", &path)(e)),
        }
    }
}
