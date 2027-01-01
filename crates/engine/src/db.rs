//! The Postgres database: event log, work queue and placement data
//! (ARCHITECTURE.md §10, §14.3). One database holds everything shared;
//! blobs live in the store (local or S3).

use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::migrations::{self, Migration, State};
use crate::run::{EngineError, Result};
use crate::session::DbError;

pub(crate) fn pg(e: impl Into<DbError>) -> EngineError {
    let e = e.into();
    match crate::eventlog::is_replaced(&e) {
        true => EngineError::EventLog(crate::eventlog::EventLogError::Replaced),
        false => EngineError::Database(e.to_string()),
    }
}

/// Connects to a database this program can use, creating the tables in an
/// empty one. One that an older elrio made is refused until [`migrate`]
/// updates it, so that no command does so by surprise.
pub async fn connect(url: &str) -> Result<Client> {
    let mut client = open(url).await?;
    match migrations::state(&client).await? {
        State::Ready => {}
        State::Empty => {
            migrations::apply(&mut client).await?;
        }
        State::Behind => return Err(crate::install::InstallError::DatabaseBehind.into()),
    }
    Ok(client)
}

/// Brings the database up to this program's version, and returns the
/// changes made: none if it was up to date.
pub async fn migrate(url: &str) -> Result<Vec<Migration>> {
    let mut client = open(url).await?;
    match migrations::state(&client).await? {
        State::Ready => Ok(Vec::new()),
        State::Empty | State::Behind => migrations::apply(&mut client).await,
    }
}

/// Connects, without looking at the tables.
///
/// TLS follows the URL's `sslmode` (`disable`, `prefer` (default) or
/// `require`). With `sslrootcert=<file>` the server is verified against that
/// PEM bundle (e.g. Amazon RDS's global bundle); otherwise against the
/// standard public roots.
pub(crate) async fn open(url: &str) -> Result<Client> {
    Ok(open_watched(url).await?.0)
}

/// Why no connection could be made.
#[derive(Debug)]
pub(crate) struct CannotConnect {
    pub(crate) message: String,
    /// The database answered and refused, as for a wrong password, so
    /// trying again will not help.
    pub(crate) refused: bool,
}

impl From<CannotConnect> for EngineError {
    fn from(e: CannotConnect) -> Self {
        Self::Database(e.message)
    }
}

/// A server that vanishes without a word, as when AWS moves the database to
/// another machine, is noticed within about a minute by a connection that
/// is only waiting, and within [`UNANSWERED`] once something is sent, which
/// its machine confirms at once however long a statement then takes.
const UNANSWERED: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_secs(30);
const PROBE_EVERY: Duration = Duration::from_secs(10);
const PROBES: u32 = 3;
const CONNECT_WITHIN: Duration = Duration::from_secs(10);

/// [`open`], with a task that ends when the connection does.
pub(crate) async fn open_watched(
    url: &str,
) -> Result<(Client, tokio::task::JoinHandle<()>), CannotConnect> {
    let fails = |message: String| CannotConnect {
        message,
        refused: true,
    };
    let (url, rootcert) = split_rootcert(url);
    let mut config: tokio_postgres::Config = url
        .parse()
        .map_err(|e| fails(format!("bad database URL {}: {e}", redact(&url))))?;
    if config.get_connect_timeout().is_none() {
        config.connect_timeout(CONNECT_WITHIN);
    }
    if !url.contains("keepalives") {
        config
            .keepalives_idle(QUIET)
            .keepalives_interval(PROBE_EVERY)
            .keepalives_retries(PROBES);
    }
    if config.get_tcp_user_timeout().is_none() {
        config.tcp_user_timeout(UNANSWERED);
    }
    let tls = tls(rootcert.as_deref()).map_err(|e| fails(e.to_string()))?;
    let (client, connection) = config.connect(tls).await.map_err(|e| {
        // tokio-postgres hides the cause (e.g. which TLS check failed); show the chain.
        let mut msg = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            msg.push_str(&format!(": {cause}"));
            source = cause.source();
        }
        let hint = if msg.contains("Connection refused") {
            " (start one with `elrio db up`)"
        } else {
            ""
        };
        CannotConnect {
            message: format!("cannot connect to {}: {msg}{hint}", redact(&url)),
            refused: e.code().is_some_and(|c| !comes_back(c)),
        }
    })?;
    let ended = tokio::spawn(async move {
        if let Err(e) = connection.await {
            tracing::debug!(error = %e, "postgres connection closed");
        }
    });
    Ok((client, ended))
}

/// Whether a database refusing a connection with `code` may soon accept
/// one: it is starting, stopping, or has too many.
fn comes_back(code: &SqlState) -> bool {
    [
        SqlState::CANNOT_CONNECT_NOW,
        SqlState::ADMIN_SHUTDOWN,
        SqlState::CRASH_SHUTDOWN,
        SqlState::TOO_MANY_CONNECTIONS,
    ]
    .contains(code)
}

/// Removes `sslrootcert=<path>` from the URL's query (tokio-postgres does
/// not understand it) and returns it separately.
fn split_rootcert(url: &str) -> (String, Option<String>) {
    let Some((base, query)) = url.split_once('?') else {
        return (url.to_owned(), None);
    };
    let mut rootcert = None;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|kv| match kv.strip_prefix("sslrootcert=") {
            Some(path) => {
                rootcert = Some(path.to_owned());
                false
            }
            None => true,
        })
        .collect();
    let url = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    (url, rootcert)
}

fn tls(rootcert: Option<&str>) -> Result<MakeRustlsConnect> {
    let bad = |m: String| EngineError::Database(m);
    let mut roots = rustls::RootCertStore::empty();
    match rootcert {
        Some(path) => {
            for cert in CertificateDer::pem_file_iter(path)
                .map_err(|e| bad(format!("read sslrootcert {path}: {e}")))?
            {
                let cert = cert.map_err(|e| bad(format!("parse sslrootcert {path}: {e}")))?;
                roots
                    .add(cert)
                    .map_err(|e| bad(format!("sslrootcert {path}: {e}")))?;
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    // An explicit provider, so it never depends on which rustls features
    // other crates happen to enable.
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| bad(format!("TLS setup: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

/// The URL without its password, for messages.
pub fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(scheme), Some(at)) if at > scheme => {
            let creds = &url[scheme + 3..at];
            let user = creds.split(':').next().unwrap_or_default();
            format!("{}{user}:***{}", &url[..scheme + 3], &url[at..])
        }
        _ => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn splits_sslrootcert_out_of_the_url() {
        let (u, r) =
            super::split_rootcert("postgres://u:p@h/db?sslmode=require&sslrootcert=/etc/ca.pem");
        assert_eq!(
            (u.as_str(), r.as_deref()),
            ("postgres://u:p@h/db?sslmode=require", Some("/etc/ca.pem"))
        );
        let (u, r) = super::split_rootcert("postgres://h/db?sslrootcert=/x.pem");
        assert_eq!(
            (u.as_str(), r.as_deref()),
            ("postgres://h/db", Some("/x.pem"))
        );
        let (u, r) = super::split_rootcert("postgres://h/db?options=-c%20search_path%3Dx");
        assert_eq!(
            (u.as_str(), r),
            ("postgres://h/db?options=-c%20search_path%3Dx", None)
        );
    }

    #[test]
    fn redacts_passwords() {
        assert_eq!(
            super::redact("postgres://elrio:secret@host:5433/db"),
            "postgres://elrio:***@host:5433/db"
        );
        assert_eq!(super::redact("postgres://host/db"), "postgres://host/db");
    }
}
