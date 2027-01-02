//! S3 clients for inputs and for the store (ARCHITECTURE.md §14.4).

use std::time::Duration;

use object_store::aws::AmazonS3Builder;
use object_store::{BackoffConfig, ClientOptions, RetryConfig};

/// A download fails only if no data arrives for this long.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Settings for every S3 client: no limit on a request's total time, so a
/// large download is never cut off for taking long, but a stall ends it.
/// (`object_store`'s default 30 s limit, with its 3-minute retry window,
/// failed any download that needed more than about 3 minutes; measured in
/// `deploy/aws/runs/download-bench`.)
pub(crate) fn client_options() -> ClientOptions {
    // These options replace those `from_env` read, so keep the one we use.
    let allow_http = std::env::var("AWS_ALLOW_HTTP").is_ok_and(|v| v.eq_ignore_ascii_case("true"));
    ClientOptions::new()
        .with_timeout_disabled()
        .with_read_timeout(STALL_TIMEOUT)
        .with_connect_timeout(CONNECT_TIMEOUT)
        .with_allow_http(allow_http)
}

/// How a request to the store that S3 refuses or drops is tried again: at least 12
/// seconds, and about a minute on average. `object_store`'s own pauses start
/// at 0.1 s and grow so slowly that its 10 tries were over in about 3 s. Those
/// stay where someone waits for an answer: planning, and a store's marker,
/// which is read first and so finds a wrong address or missing sign-in.
pub(crate) fn retries() -> RetryConfig {
    RetryConfig {
        backoff: BackoffConfig {
            init_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(15),
            base: 3.0,
        },
        max_retries: 12,
        retry_timeout: Duration::from_secs(3 * 60),
    }
}

/// An S3 builder for `bucket`, configured from the standard `AWS_*`
/// variables or the AWS command line's login, with [`client_options`].
pub(crate) fn builder(bucket: &str) -> AmazonS3Builder {
    crate::login::with_login(
        AmazonS3Builder::from_env()
            .with_bucket_name(bucket)
            .with_client_options(client_options()),
    )
}

#[cfg(test)]
mod tests {
    use object_store::ClientConfigKey;
    use object_store::aws::AmazonS3ConfigKey;

    /// A server that answers 503 until `for_secs` have passed, then 200.
    fn away_for(for_secs: u64) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let start = std::time::Instant::now();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let _ = socket.read(&mut [0; 8192]);
                let status = match start.elapsed().as_secs() < for_secs {
                    true => "503 Slow Down",
                    false => "200 OK",
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nETag: \"e\"\r\n\
                     Last-Modified: Fri, 25 Dec 2026 12:00:00 GMT\r\nConnection: close\r\n\r\n"
                );
            }
        });
        address
    }

    #[tokio::test]
    async fn a_request_outlasts_s3_refusing_for_some_seconds() {
        use object_store::ObjectStoreExt;
        // As `builder` reads them from the environment.
        let store = super::builder("bucket")
            .with_retry(super::retries())
            .with_endpoint(format!("http://{}", away_for(8)))
            .with_client_options(super::client_options().with_allow_http(true))
            .with_region("us-east-1")
            .with_access_key_id("test")
            .with_secret_access_key("test")
            .build()
            .unwrap();
        let head = store.head(&object_store::path::Path::from("f")).await;
        assert!(head.is_ok(), "{head:?}");
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_reached_is_reported_within_seconds() {
        use crate::Marked;
        let client = super::builder("bucket")
            .with_endpoint("http://127.0.0.1:9")
            .with_client_options(super::client_options().with_allow_http(true))
            .with_region("us-east-1")
            .with_access_key_id("test")
            .with_secret_access_key("test");
        // As `RemoteStore::s3` makes it, with nothing listening there.
        let dir = tempfile::tempdir().unwrap();
        let store = crate::RemoteStore::from_s3("bucket", "", dir.path(), &client).unwrap();
        let start = std::time::Instant::now();
        assert!(store.read_marker().await.is_err());
        assert!(start.elapsed().as_secs() < 15, "{:?}", start.elapsed());
    }

    #[test]
    fn downloads_stop_only_when_they_stall() {
        let b = super::builder("bucket");
        let get = |k| b.get_config_value(&AmazonS3ConfigKey::Client(k));
        // No limit on a request's total time: a long download is fine.
        assert_eq!(get(ClientConfigKey::Timeout), None);
        // But data must keep arriving.
        assert_eq!(get(ClientConfigKey::ReadTimeout).as_deref(), Some("1m"));
        assert_eq!(get(ClientConfigKey::ConnectTimeout).as_deref(), Some("5s"));
    }
}
