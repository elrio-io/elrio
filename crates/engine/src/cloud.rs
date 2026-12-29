//! A cloud's notice that it is taking a worker's machine back
//! (ARCHITECTURE.md §14.3), read from the machine's own metadata address.
//! AWS first; other clouds' notices go behind the same [`Cloud`].
//!
//! The metadata address speaks plain HTTP on a link-local address, so this
//! is a few lines of HTTP/1.1 over a TCP socket rather than an HTTP library.

use std::time::Duration;

use core_types::event::{Cloud, ReclaimNotice};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Where to read reclaim notices from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudNotices {
    pub cloud: Cloud,
    /// `host:port` of the metadata address.
    pub address: String,
    /// How long reading a notice may take, so a machine without one is not
    /// held up on its way down. [`LIMIT`] unless set with
    /// [`CloudNotices::with_limit`].
    pub limit: Duration,
}

impl CloudNotices {
    /// The cloud's own metadata address.
    pub fn of(cloud: Cloud) -> Self {
        match cloud {
            Cloud::Aws => Self {
                cloud,
                address: "169.254.169.254:80".into(),
                limit: LIMIT,
            },
        }
    }

    /// The same notices, read within `limit` instead.
    #[must_use]
    pub fn with_limit(self, limit: Duration) -> Self {
        Self { limit, ..self }
    }
}

/// How long reading a notice may take by default: the metadata address is
/// on the machine itself, so it answers well within this.
pub const LIMIT: Duration = Duration::from_secs(2);

/// The notice, if the cloud has given one. Any error reads as no notice:
/// the hand-back is then recorded as "its machine shut down".
pub async fn reclaim_notice(from: &CloudNotices) -> Option<ReclaimNotice> {
    let read = async {
        match from.cloud {
            Cloud::Aws => aws(&from.address).await,
        }
    };
    match tokio::time::timeout(from.limit, read).await {
        Ok(Ok(notice)) => notice,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "reading the reclaim notice failed");
            None
        }
        Err(_) => {
            tracing::warn!("reading the reclaim notice timed out");
            None
        }
    }
}

/// AWS's spot interruption notice, through IMDSv2: a session token, then
/// `spot/instance-action`, which is 404 until AWS gives notice.
async fn aws(address: &str) -> std::io::Result<Option<ReclaimNotice>> {
    let (status, token) = http(
        address,
        "PUT",
        "/latest/api/token",
        &[("X-aws-ec2-metadata-token-ttl-seconds", "60")],
    )
    .await?;
    if status != 200 {
        return Err(std::io::Error::other(format!(
            "metadata token: HTTP {status}"
        )));
    }
    let (status, body) = http(
        address,
        "GET",
        "/latest/meta-data/spot/instance-action",
        &[("X-aws-ec2-metadata-token", token.trim())],
    )
    .await?;
    match status {
        200 => {
            #[derive(Deserialize)]
            struct InstanceAction {
                action: String,
                time: String,
            }
            let a: InstanceAction = serde_json::from_str(&body).map_err(std::io::Error::other)?;
            Ok(Some(ReclaimNotice {
                cloud: Cloud::Aws,
                action: a.action,
                time: a.time,
            }))
        }
        404 => Ok(None),
        other => Err(std::io::Error::other(format!(
            "spot instance-action: HTTP {other}"
        ))),
    }
}

/// One HTTP/1.1 request with an empty body; returns the status and body.
async fn http(
    address: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(address).await?;
    let host = address.split(':').next().unwrap_or(address);
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: 0\r\n"
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| std::io::Error::other("not an HTTP response"))?;
    Ok((status, body.to_owned()))
}
