//! The few S3 requests `object_store` cannot make (ARCHITECTURE.md §16.3): a
//! server-side copy of any size, and reading an object's checksum.
//!
//! `object_store` copies with a single `CopyObject`, or a single
//! `UploadPartCopy`, both of which S3 caps at 5 GB, and never reads a
//! checksum back. It does export its signer, credentials and HTTP client,
//! so these requests are signed exactly as its own are. Every upload and
//! copy uses S3's CRC64NVME whole-object checksum, which does not depend on
//! where multipart parts were cut, so a copy's checksum can be compared
//! with its source's.

use std::fmt;

use http::{HeaderMap, Method, StatusCode};
use object_store::ClientOptions;
use object_store::aws::{AmazonS3, AmazonS3Builder, AmazonS3ConfigKey, AwsAuthorizer};
use object_store::client::{HttpClient, HttpConnector, HttpRequest, ReqwestConnector};

use crate::{CasError, Result};

/// Header that asks S3 to compute, or to return, an object's CRC64NVME.
const ALGORITHM: (&str, &str) = ("x-amz-checksum-algorithm", "CRC64NVME");

/// The tag that a cleanup puts on a file before deleting it. The bucket keeps
/// old copies with it for less time (`CLEANED_UP_DAYS` in
/// `deploy/aws/lib/elrio-stack.ts`).
const CLEANED_UP: &str =
    "<Tagging><TagSet><Tag><Key>elrio</Key><Value>cleaned-up</Value></Tag></TagSet></Tagging>";

/// The MD5 of [`CLEANED_UP`], which S3 asks for with a tag.
const CLEANED_UP_MD5: &str = "JQWcnVMooTjmlEsLWJdX8A==";

/// Seconds to wait before each retry: about half a minute in all.
const RETRY_PAUSES: [u64; 4] = [1, 3, 9, 20];

/// When a copy needs a multipart upload, and how big its parts are.
#[derive(Debug, Clone, Copy)]
pub struct CopyLimits {
    /// Objects up to this size are copied with one `CopyObject` (S3 allows
    /// up to 5 GB).
    pub single: u64,
    /// Part size above that (S3 allows 5 MiB to 5 GB per part).
    pub part: u64,
}

impl Default for CopyLimits {
    fn default() -> Self {
        Self {
            single: 5 * 1024 * 1024 * 1024,
            part: 1024 * 1024 * 1024,
        }
    }
}

/// Why one try at a request failed, and whether another might work.
struct Failed {
    message: String,
    retry: bool,
}

/// What a `HEAD` says about an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Head {
    pub size: u64,
    /// Base64 CRC64NVME, when the object was uploaded with one.
    pub crc64nvme: Option<String>,
}

#[derive(Clone)]
pub(crate) struct S3Raw {
    http: HttpClient,
    store: std::sync::Arc<AmazonS3>,
    region: String,
    bucket: String,
    /// `https://s3.<region>.amazonaws.com/<bucket>`, or the endpoint and
    /// bucket, as `object_store` forms it.
    bucket_endpoint: String,
    pub limits: CopyLimits,
    /// The pauses before each retry of a request that S3 dropped or asked
    /// to be tried again; one retry per pause.
    pub pauses: Vec<std::time::Duration>,
}

impl fmt::Debug for S3Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Raw")
            .field("bucket_endpoint", &self.bucket_endpoint)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

fn config(builder: &AmazonS3Builder, key: AmazonS3ConfigKey) -> Option<String> {
    builder.get_config_value(&key).filter(|v| !v.is_empty())
}

/// `key` with each path segment percent-encoded, as S3 expects in a URL
/// and in `x-amz-copy-source`.
fn encode(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for b in key.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The text of the first `<tag>…</tag>` in an S3 XML response.
fn xml_text<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&format!("</{tag}>"))? + start;
    Some(&body[start..end])
}

impl S3Raw {
    pub(crate) fn new(
        builder: &AmazonS3Builder,
        store: std::sync::Arc<AmazonS3>,
        options: &ClientOptions,
    ) -> Result<Self> {
        let bucket = config(builder, AmazonS3ConfigKey::Bucket)
            .ok_or_else(|| CasError::Config("no S3 bucket".into()))?;
        let region =
            config(builder, AmazonS3ConfigKey::Region).unwrap_or_else(|| "us-east-1".into());
        let virtual_hosted = config(builder, AmazonS3ConfigKey::VirtualHostedStyleRequest)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        // The same rule as `AmazonS3Builder::build`.
        let bucket_endpoint = match (config(builder, AmazonS3ConfigKey::Endpoint), virtual_hosted) {
            (Some(endpoint), true) => endpoint,
            (Some(endpoint), false) => format!("{}/{bucket}", endpoint.trim_end_matches('/')),
            (None, true) => format!("https://{bucket}.s3.{region}.amazonaws.com"),
            (None, false) => format!("https://s3.{region}.amazonaws.com/{bucket}"),
        };
        let http = ReqwestConnector::default()
            .connect(options)
            .map_err(|e| CasError::Config(crate::chain(&e)))?;
        Ok(Self {
            http,
            store,
            region,
            bucket,
            bucket_endpoint,
            limits: CopyLimits::default(),
            pauses: RETRY_PAUSES
                .iter()
                .map(|s| std::time::Duration::from_secs(*s))
                .collect(),
        })
    }

    /// Sends one request, and again after each of [`Self::pauses`] while S3
    /// drops the connection or asks for a retry. Only requests that are
    /// safe to repeat are retried: a `POST` starts or finishes a multipart
    /// upload, and repeating it would start a second one or fail.
    async fn send(
        &self,
        op: &'static str,
        method: Method,
        key: &str,
        query: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> Result<(StatusCode, HeaderMap, String)> {
        let mut pauses = self.pauses.iter();
        loop {
            let tried = self
                .send_once(method.clone(), key, query, headers, body.clone())
                .await;
            match tried {
                Ok(answer) => return Ok(answer),
                Err(Failed { message, retry }) => {
                    let pause = pauses.next().filter(|_| retry && method != Method::POST);
                    let Some(pause) = pause else {
                        return Err(CasError::Remote {
                            op,
                            key: key.to_owned(),
                            message,
                        });
                    };
                    tracing::warn!(op, key, %message, ?pause, "retrying an S3 request");
                    tokio::time::sleep(*pause).await;
                }
            }
        }
    }

    async fn send_once(
        &self,
        method: Method,
        key: &str,
        query: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> std::result::Result<(StatusCode, HeaderMap, String), Failed> {
        let fatal = |message: String| Failed {
            message,
            retry: false,
        };
        // The connection broke: S3 may well answer the next one.
        let dropped = |message: String| Failed {
            message,
            retry: true,
        };
        let is_head = method == Method::HEAD;
        let mut url = format!("{}/{}", self.bucket_endpoint, encode(key));
        if !query.is_empty() {
            url.push('?');
            url.push_str(query);
        }
        let mut request = http::Request::builder().method(method).uri(&url);
        for (name, value) in headers {
            request = request.header(*name, value.as_str());
        }
        let mut request: HttpRequest = request
            .body(body.into())
            .map_err(|e| fatal(e.to_string()))?;
        let credential = self
            .store
            .credentials()
            .get_credential()
            .await
            .map_err(|e| fatal(crate::chain(&e)))?;
        AwsAuthorizer::new(&credential, "s3", &self.region)
            .try_authorize(&mut request, None)
            .map_err(|e| fatal(crate::chain(&e)))?;
        let response = self
            .http
            .execute(request)
            .await
            .map_err(|e| dropped(crate::chain(&e)))?;
        let (parts, body) = response.into_parts();
        let bytes = body.bytes().await.map_err(|e| dropped(crate::chain(&e)))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // A HEAD's 404 is an answer. S3 can also answer 200 with an error
        // document (CompleteMultipartUpload, UploadPartCopy).
        let missing = is_head && parts.status == StatusCode::NOT_FOUND;
        if !parts.status.is_success() && !missing || text.contains("<Error>") {
            let code = xml_text(&text, "Code").unwrap_or_default();
            // 501 is a store that doesn't have this, now or later.
            let broke =
                parts.status.is_server_error() && parts.status != StatusCode::NOT_IMPLEMENTED;
            let retry = broke
                || parts.status == StatusCode::TOO_MANY_REQUESTS
                || matches!(code, "InternalError" | "SlowDown" | "ServiceUnavailable");
            return Err(Failed {
                message: format!("{}: {}", parts.status, text.trim()),
                retry,
            });
        }
        Ok((parts.status, parts.headers, text))
    }

    /// The object's size and checksum, or `None` if it does not exist.
    pub(crate) async fn head(&self, key: &str) -> Result<Option<Head>> {
        let (status, headers, _) = self
            .send(
                "head",
                Method::HEAD,
                key,
                "",
                &[("x-amz-checksum-mode", "ENABLED".into())],
                Vec::new(),
            )
            .await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        Ok(Some(Head {
            size: text("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            crc64nvme: text("x-amz-checksum-crc64nvme").map(str::to_owned),
        }))
    }

    /// Deletes an object, if there is one. It gets the tag of a cleanup
    /// first, which stays on the copy that a versioned bucket keeps.
    pub(crate) async fn remove(&self, key: &str) -> Result<()> {
        // Gone already, as after an interruption.
        if self.head(key).await?.is_none() {
            return Ok(());
        }
        let md5 = [("content-md5", CLEANED_UP_MD5.into())];
        let tagged = self.send("tag", Method::PUT, key, "tagging=", &md5, CLEANED_UP.into());
        // Without the tag, a bucket that keeps old copies keeps this one for
        // as long as any other. It is deleted all the same.
        if let Err(e) = tagged.await {
            tracing::warn!(error = %e, "deleting a file that could not be tagged");
        }
        self.send("delete", Method::DELETE, key, "", &[], Vec::new())
            .await?;
        Ok(())
    }

    /// Copies `src` to `dst` on the server side, whatever its size, and
    /// returns the new object's CRC64NVME. The copy has no tags: a multipart
    /// one never gets its source's.
    pub(crate) async fn copy(&self, src: &str, dst: &str, size: u64) -> Result<Option<String>> {
        let source = format!("{}/{}", self.bucket, encode(src));
        if size <= self.limits.single {
            let (_, _, body) = self
                .send(
                    "copy",
                    Method::PUT,
                    dst,
                    "",
                    &[
                        ("x-amz-copy-source", source),
                        // No tags, or the copy of a file that an interrupted
                        // cleanup has tagged would have its tag.
                        ("x-amz-tagging-directive", "REPLACE".into()),
                        (ALGORITHM.0, ALGORITHM.1.into()),
                    ],
                    Vec::new(),
                )
                .await?;
            return Ok(xml_text(&body, "ChecksumCRC64NVME").map(str::to_owned));
        }
        let (_, _, body) = self
            .send(
                "start multipart copy",
                Method::POST,
                dst,
                "uploads=",
                &[
                    (ALGORITHM.0, ALGORITHM.1.into()),
                    ("x-amz-checksum-type", "FULL_OBJECT".into()),
                ],
                Vec::new(),
            )
            .await?;
        let upload_id = xml_text(&body, "UploadId")
            .ok_or_else(|| CasError::Remote {
                op: "start multipart copy",
                key: dst.to_owned(),
                message: "no UploadId in the response".into(),
            })?
            .to_owned();
        let result = self.copy_parts(&source, dst, size, &upload_id).await;
        if result.is_err() {
            let _ = self
                .send(
                    "abort multipart copy",
                    Method::DELETE,
                    dst,
                    &format!("uploadId={}", encode(&upload_id)),
                    &[],
                    Vec::new(),
                )
                .await;
        }
        result
    }

    async fn copy_parts(
        &self,
        source: &str,
        dst: &str,
        size: u64,
        upload_id: &str,
    ) -> Result<Option<String>> {
        let id = encode(upload_id);
        let mut complete = String::from("<CompleteMultipartUpload>");
        let (mut start, mut number) = (0u64, 1u32);
        while start < size {
            let end = (start + self.limits.part).min(size) - 1;
            let (_, _, body) = self
                .send(
                    "copy part",
                    Method::PUT,
                    dst,
                    &format!("partNumber={number}&uploadId={id}"),
                    &[
                        ("x-amz-copy-source", source.to_owned()),
                        ("x-amz-copy-source-range", format!("bytes={start}-{end}")),
                    ],
                    Vec::new(),
                )
                .await?;
            let etag = xml_text(&body, "ETag").ok_or_else(|| CasError::Remote {
                op: "copy part",
                key: dst.to_owned(),
                message: format!("no ETag for part {number}"),
            })?;
            complete.push_str(&format!(
                "<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>"
            ));
            start = end + 1;
            number += 1;
        }
        complete.push_str("</CompleteMultipartUpload>");
        let (_, _, body) = self
            .send(
                "finish multipart copy",
                Method::POST,
                dst,
                &format!("uploadId={id}"),
                &[("content-type", "application/xml".into())],
                complete.into_bytes(),
            )
            .await?;
        Ok(xml_text(&body, "ChecksumCRC64NVME").map(str::to_owned))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keys_are_encoded_segment_by_segment() {
        assert_eq!(super::encode("p/runs/01J9/ab/cd"), "p/runs/01J9/ab/cd");
        assert_eq!(super::encode("a b+c"), "a%20b%2Bc");
    }

    #[test]
    fn xml_text_reads_the_first_tag() {
        let body = "<R><ETag>&quot;x&quot;</ETag><ChecksumCRC64NVME>n6z=</ChecksumCRC64NVME></R>";
        assert_eq!(super::xml_text(body, "ETag"), Some("&quot;x&quot;"));
        assert_eq!(super::xml_text(body, "ChecksumCRC64NVME"), Some("n6z="));
        assert_eq!(super::xml_text(body, "UploadId"), None);
    }

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use object_store::ClientOptions;
    use object_store::aws::AmazonS3Builder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// What the fake S3 does to the next request that copies a part.
    #[derive(Debug, Clone, Copy)]
    enum Fault {
        /// Closes the connection without answering, as S3 did to RNASEQ-2
        /// on 2026-12-14 ("connection closed before message completed").
        Drop,
        /// Answers 503 SlowDown, S3's "try again".
        SlowDown,
        /// Answers 200 with an InternalError document, as `UploadPartCopy`
        /// can.
        InternalError,
        /// Answers 501, as a store without tags does.
        NoTags,
    }

    /// A fake S3 that answers a multipart copy, applying `faults` in turn
    /// to the requests that copy a part or set a tag, and records each request's line.
    async fn fake_s3(faults: Vec<Fault>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let faults = Arc::new(Mutex::new(faults.into_iter()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let (conn, _) = listener.accept().await.unwrap();
                tokio::spawn(serve(conn, log.clone(), faults.clone()));
            }
        });
        (format!("http://{addr}"), seen)
    }

    async fn serve(
        mut conn: TcpStream,
        seen: Arc<Mutex<Vec<String>>>,
        faults: Arc<Mutex<std::vec::IntoIter<Fault>>>,
    ) {
        let mut buf = Vec::new();
        loop {
            // One request's head; these requests carry small bodies only.
            let end = loop {
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
                let mut chunk = [0u8; 4096];
                match conn.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            };
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let length: usize = head
                .lines()
                .find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            while buf.len() < end + length {
                let mut chunk = [0u8; 4096];
                match conn.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            buf.drain(..end + length);
            let line = head.lines().next().unwrap_or_default().to_owned();
            let no_tags = head
                .to_lowercase()
                .contains("x-amz-tagging-directive: replace");
            let note = if no_tags { " without tags" } else { "" };
            seen.lock().unwrap().push(format!("{line}{note}"));
            let part = line.contains("partNumber=");
            let fault = if part || line.contains("?tagging=") {
                faults.lock().unwrap().next()
            } else {
                None
            };
            let (status, body) = match fault {
                Some(Fault::Drop) => return,
                Some(Fault::SlowDown) => (
                    "503 Slow Down",
                    "<Error><Code>SlowDown</Code></Error>".to_owned(),
                ),
                Some(Fault::InternalError) => (
                    "200 OK",
                    "<Error><Code>InternalError</Code></Error>".to_owned(),
                ),
                Some(Fault::NoTags) => (
                    "501 Not Implemented",
                    "<Error><Code>NotImplemented</Code></Error>".to_owned(),
                ),
                None if line.starts_with("POST") && line.contains("uploads=") => (
                    "200 OK",
                    "<InitiateMultipartUploadResult><UploadId>u1</UploadId></InitiateMultipartUploadResult>".to_owned(),
                ),
                None if part => (
                    "200 OK",
                    "<CopyPartResult><ETag>&quot;e&quot;</ETag></CopyPartResult>".to_owned(),
                ),
                None if line.starts_with("POST") => (
                    "200 OK",
                    "<CompleteMultipartUploadResult><ChecksumCRC64NVME>abc=</ChecksumCRC64NVME></CompleteMultipartUploadResult>".to_owned(),
                ),
                None => ("204 No Content", String::new()),
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            if conn.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    fn raw(endpoint: &str) -> super::S3Raw {
        let builder = AmazonS3Builder::new()
            .with_bucket_name("b")
            .with_region("us-east-1")
            .with_endpoint(endpoint)
            .with_allow_http(true)
            .with_access_key_id("k")
            .with_secret_access_key("s");
        let store = Arc::new(builder.clone().build().unwrap());
        let options = ClientOptions::new().with_allow_http(true);
        let mut raw = super::S3Raw::new(&builder, store, &options).unwrap();
        // Two parts of 4 bytes for an 8-byte object.
        raw.limits = super::CopyLimits { single: 1, part: 4 };
        raw.pauses = vec![Duration::from_millis(10); 3];
        raw
    }

    fn parts(seen: &Mutex<Vec<String>>) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("partNumber="))
            .map(|l| l.split("partNumber=").nth(1).unwrap()[..1].to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_copy_tries_a_part_again_when_s3_drops_the_connection_or_says_try_again() {
        let (endpoint, seen) =
            fake_s3(vec![Fault::Drop, Fault::SlowDown, Fault::InternalError]).await;
        let crc = raw(&endpoint).copy("src", "dst", 8).await.unwrap();
        assert_eq!(crc.as_deref(), Some("abc="));
        // Part 1 failed three ways, then succeeded; part 2 went first time.
        assert_eq!(parts(&seen), ["1", "1", "1", "1", "2"]);
    }

    /// S3 copies an object's tags with it, unless it is told not to. A file
    /// that an interrupted cleanup tagged may still be reused by a run.
    #[tokio::test]
    async fn a_copy_does_not_get_the_tags_of_its_source() {
        let (endpoint, seen) = fake_s3(vec![]).await;
        let mut raw = raw(&endpoint);
        raw.limits.single = 8;
        raw.copy("src", "dst", 8).await.unwrap();
        let seen = seen.lock().unwrap();
        assert!(
            seen.len() == 1 && seen[0].ends_with(" without tags"),
            "{seen:?}"
        );
    }

    /// What deleting a file asks of an S3 that answers tags with `faults`.
    async fn asked_to_delete(faults: Vec<Fault>) -> Vec<&'static str> {
        let (endpoint, seen) = fake_s3(faults).await;
        raw(&endpoint).remove("p/x").await.unwrap();
        let seen = seen.lock().unwrap();
        seen.iter()
            .map(|l| match l.split_once(' ').unwrap() {
                ("PUT", rest) if rest.contains("?tagging=") => "tag",
                ("HEAD", _) => "look",
                ("DELETE", _) => "delete",
                _ => "other",
            })
            .collect()
    }

    /// The tag must be on the copy that the bucket keeps.
    #[tokio::test]
    async fn a_file_is_tagged_before_it_is_deleted() {
        assert_eq!(asked_to_delete(vec![]).await, ["look", "tag", "delete"]);
    }

    /// Not every store that speaks S3 has tags, and not every login may set
    /// them.
    #[tokio::test]
    async fn a_file_is_deleted_where_it_cannot_be_tagged() {
        let asked = asked_to_delete(vec![Fault::NoTags]).await;
        assert_eq!(asked, ["look", "tag", "delete"]);
    }

    #[test]
    fn the_cleanup_tag_is_the_one_the_bucket_ends_sooner() {
        // The rule's test is in deploy/aws/test/data-kept.test.ts.
        assert!(super::CLEANED_UP.contains("<Key>elrio</Key><Value>cleaned-up</Value>"));
    }

    #[tokio::test]
    async fn a_copy_gives_up_after_its_tries_and_abandons_the_upload() {
        let (endpoint, seen) = fake_s3(vec![Fault::Drop; 4]).await;
        let err = raw(&endpoint).copy("src", "dst", 8).await.unwrap_err();
        assert!(err.to_string().contains("copy part"), "{err}");
        // One try and three more, then the half-made upload is abandoned.
        assert_eq!(parts(&seen), ["1", "1", "1", "1"]);
        assert!(seen.lock().unwrap().last().unwrap().starts_with("DELETE"));
    }
}
