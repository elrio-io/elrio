//! A stand-in for S3 that checks who asks and where, as LocalStack doesn't:
//! each bucket is in a region and answers one access key. It lists and
//! serves files, and writes nothing.

// For tests only: anything that goes wrong must stop the test.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// A bucket: its region, the access key it answers, and its files.
#[derive(Debug, Clone)]
pub struct Bucket {
    pub region: &'static str,
    pub key: &'static str,
    pub files: BTreeMap<&'static str, &'static str>,
}

#[derive(Debug)]
pub struct S3StandIn {
    /// Such as `http://127.0.0.1:41234`.
    pub address: String,
}

impl S3StandIn {
    /// Answers until the test ends.
    pub fn start(buckets: BTreeMap<&'static str, Bucket>) -> Self {
        Self::start_busy(buckets, 0)
    }

    /// The first `busy` times it is asked where a bucket is, it says to slow
    /// down instead, as S3 does now and then.
    pub fn start_busy(buckets: BTreeMap<&'static str, Bucket>, busy: usize) -> Self {
        let busy = Arc::new(AtomicUsize::new(busy));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let buckets = Arc::new(buckets);
        std::thread::spawn(move || {
            for socket in listener.incoming().map_while(Result::ok) {
                let (buckets, busy) = (Arc::clone(&buckets), Arc::clone(&busy));
                std::thread::spawn(move || answer(socket, &buckets, &busy));
            }
        });
        Self { address }
    }
}

fn answer(
    mut socket: TcpStream,
    buckets: &BTreeMap<&'static str, Bucket>,
    busy: &AtomicUsize,
) -> Option<()> {
    let mut lines = BufReader::new(socket.try_clone().ok()?).lines();
    let first = lines.next()?.ok()?;
    let mut login = None;
    for line in lines.map_while(Result::ok).take_while(|l| !l.is_empty()) {
        // `authorization: AWS4-HMAC-SHA256 Credential=KEY/20270101/eu-west-1/s3/…`
        if let Some((_, c)) = line.split_once("Credential=") {
            let mut parts = c.split('/').map(str::to_owned);
            login = Some((parts.next()?, parts.nth(1)?));
        }
    }
    let one_less = |n: usize| n.checked_sub(1);
    if login.is_none() && busy.try_update(SeqCst, SeqCst, one_less).is_ok() {
        let slow = "HTTP/1.1 503 Slow Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        return socket.write_all(slow.as_bytes()).ok();
    }
    let mut words = first.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (bucket, file) = path[1..].split_once('/').unwrap_or((&path[1..], ""));
    let error = |status: &str, code: &str| {
        let body = format!("<Error><Code>{code}</Code><Message>{code}</Message></Error>");
        (status.to_owned(), body)
    };
    let mut region = "";
    let (status, body) = match buckets.get(bucket) {
        None => error("404 Not Found", "NoSuchBucket"),
        Some(b) => {
            region = b.region;
            match &login {
                Some((key, _)) if key != b.key => error("403 Forbidden", "AccessDenied"),
                Some((_, asked)) if asked != b.region => {
                    error("301 Moved Permanently", "PermanentRedirect")
                }
                None => error("403 Forbidden", "AccessDenied"),
                Some(_) if file.is_empty() => ("200 OK".into(), listing(b, query)),
                Some(_) => match b.files.get(file) {
                    Some(text) => ("200 OK".into(), (*text).to_owned()),
                    None => error("404 Not Found", "NoSuchKey"),
                },
            }
        }
    };
    let length = body.len();
    let body = if method == "HEAD" { "" } else { &body };
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nx-amz-bucket-region: {region}\r\n\
         ETag: \"{length}-{file}\"\r\nLast-Modified: Fri, 01 Jan 2027 12:00:00 GMT\r\n\
         Connection: close\r\n\r\n{body}"
    )
    .ok()
}

/// What is right under the prefix that the query names.
fn listing(bucket: &Bucket, query: &str) -> String {
    let prefix = query
        .split('&')
        .find_map(|p| p.strip_prefix("prefix="))
        .unwrap_or("")
        .replace("%2F", "/");
    let mut folders = std::collections::BTreeSet::new();
    let mut files = String::new();
    for (key, text) in &bucket.files {
        let Some(rest) = key.strip_prefix(prefix.as_str()) else {
            continue;
        };
        match rest.split_once('/') {
            Some((folder, _)) => {
                folders.insert(format!("{prefix}{folder}/"));
            }
            None => files.push_str(&format!(
                "<Contents><Key>{key}</Key><Size>{}</Size>\
                 <LastModified>2027-01-01T12:00:00.000Z</LastModified></Contents>",
                text.len()
            )),
        }
    }
    let folders: String = folders
        .iter()
        .map(|f| format!("<CommonPrefixes><Prefix>{f}</Prefix></CommonPrefixes>"))
        .collect();
    format!("<ListBucketResult>{files}{folders}</ListBucketResult>")
}
