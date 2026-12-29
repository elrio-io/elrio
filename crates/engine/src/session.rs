//! A connection to the database that is made again when it is lost, as when
//! the database restarts (ARCHITECTURE.md §10, "Losing the database").
//!
//! One background task per [`Db`] watches its connection and makes the next
//! one. A statement whose connection was lost may or may not have been
//! carried out, so each caller says which of these it is:
//!
//! - safe to repeat ([`Db::query`], [`Db::execute`] and the like): repeated,
//! - to be done exactly once, and possible to find afterwards ([`Db::once`]):
//!   looked for, and repeated only if it is not there,
//! - neither ([`Db::execute_unrepeated`]): reported as [`DbError::Unsure`].
//!
//! A new connection is used only after the database has ended the old one,
//! so what the old one did not do by then it never will.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime};

use core_types::exec::CancellationToken;
use tokio::sync::watch;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Error, Row};

use crate::install::InstallError;
use crate::migrations::{self, State};
use crate::run::{EngineError, Result};

/// How long a page or a command waits for the database before it says so.
pub const BRIEFLY: Duration = Duration::from_secs(10);
/// What every error for a database that is away contains, whichever error
/// type carries it on: `elrio serve` answers those with 503, not 500.
pub const UNREACHABLE: &str = "cannot reach the database";
/// How long a run or worker that was told to stop still waits for the
/// database, to record how it ended.
pub const STOPPING: Duration = Duration::from_secs(10);

/// Pauses between tries to connect: doubling from the first to the last.
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LAST_PAUSE: Duration = Duration::from_secs(5);
/// How often to say that the database still cannot be reached.
const SAY_EVERY: Duration = Duration::from_secs(60);

pub(crate) type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

/// Why a statement failed.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The database refused the statement.
    #[error("{}", describe(.0))]
    Refused(#[from] Error),
    #[error("{UNREACHABLE}; elrio connects again by itself once it is back ({0})")]
    Unreachable(String),
    #[error(
        "the connection to the database was lost while this was being saved, so it may or may \
         not have been; look before trying again"
    )]
    Unsure,
}

impl DbError {
    /// The database's own code for the refusal, if it gave one.
    pub fn code(&self) -> Option<&SqlState> {
        match self {
            Self::Refused(e) => e.code(),
            _ => None,
        }
    }
}

/// The server's message, not just "db error".
pub(crate) fn describe(e: &Error) -> String {
    match e.as_db_error() {
        Some(db) => format!("{}: {}", db.code().code(), db.message()),
        None => e.to_string(),
    }
}

/// Whether `e` means that the connection is gone or ending, rather than that
/// a statement was refused.
fn is_lost(e: &Error) -> bool {
    if let Some(code) = e.code() {
        return [SqlState::ADMIN_SHUTDOWN, SqlState::CRASH_SHUTDOWN].contains(code);
    }
    let cause = std::error::Error::source(e);
    e.is_closed() || cause.is_some_and(|c| c.is::<std::io::Error>())
}

/// How long a statement waits while the database is away.
#[derive(Debug, Clone)]
enum Patience {
    None,
    Briefly,
    /// Until it is back, or for [`STOPPING`] once told to stop.
    UntilStopped(CancellationToken),
}

/// One connection.
#[derive(Debug, Clone)]
pub(crate) struct Session {
    client: Arc<Client>,
    number: u64,
    since: Instant,
    /// How long everyone could reach the database before `since`, as far as
    /// this process knows: how long it had been open, or nothing if this
    /// process had lost it.
    reachable_before: Duration,
}

impl Session {
    /// How long the database has certainly been within reach. What others
    /// have not said for longer than this may only be that they could not
    /// (ARCHITECTURE.md §14.3).
    pub(crate) fn reachable_for(&self) -> Duration {
        self.reachable_before + self.since.elapsed()
    }

    /// Runs a statement on this connection only.
    pub(crate) async fn query(&self, sql: &str, params: Params<'_>) -> Result<Vec<Row>, DbError> {
        let rows = self.client.query(sql, params).await;
        rows.map_err(|e| match is_lost(&e) {
            true => DbError::Unsure,
            false => DbError::Refused(e),
        })
    }

    pub(crate) async fn execute(&self, sql: &str, params: Params<'_>) -> Result<u64, DbError> {
        let n = self.client.execute(sql, params).await;
        n.map_err(|e| match is_lost(&e) {
            true => DbError::Unsure,
            false => DbError::Refused(e),
        })
    }
}

#[derive(Debug)]
enum Link {
    Up(Session),
    Down {
        why: String,
        /// Waiting will not help, such as a refused password.
        for_good: bool,
    },
}

#[derive(Debug)]
struct Shared {
    link: watch::Sender<Link>,
    /// Advisory locks this process holds, taken again on a new connection.
    locks: Mutex<BTreeSet<String>>,
    /// When a waiting statement first noticed, in this outage, that it was
    /// told to stop. All that follow share its [`STOPPING`], so that a run
    /// with several things left to record still ends within it.
    stopping: Mutex<Option<Instant>>,
}

/// Handle to the database. Cheap to clone; clones share one connection.
#[derive(Debug, Clone)]
pub(crate) struct Db {
    shared: Arc<Shared>,
    patience: Patience,
}

/// Runs a statement, repeating it on a new connection while the one it ran
/// on is lost.
macro_rules! repeating {
    ($db:expr, $client:ident => $statement:expr) => {{
        let since = Instant::now();
        let mut lost = None;
        loop {
            let session = $db.session_after(lost, since).await?;
            let $client = &session.client;
            match $statement.await {
                Err(e) if is_lost(&e) => lost = Some(session.number),
                done => break done.map_err(DbError::Refused),
            }
        }
    }};
}

impl Db {
    /// Connects to a database this program can use, creating the tables in
    /// an empty one, as [`crate::db::connect`] does.
    pub(crate) async fn connect(url: &str) -> Result<Self> {
        let (mut client, ended) = crate::db::open_watched(url).await?;
        match migrations::state(&client).await? {
            State::Ready => {}
            State::Empty => {
                migrations::apply(&mut client).await?;
            }
            State::Behind => return Err(InstallError::DatabaseBehind.into()),
        }
        let who = Backend::of(&client).await.map_err(crate::db::pg)?;
        let session = Session {
            client: Arc::new(client),
            number: 0,
            since: Instant::now(),
            reachable_before: who.open_for,
        };
        let shared = Arc::new(Shared {
            link: watch::Sender::new(Link::Up(session)),
            locks: Mutex::default(),
            stopping: Mutex::default(),
        });
        tokio::spawn(keep_connected(
            Arc::downgrade(&shared),
            url.to_owned(),
            who,
            ended,
        ));
        Ok(Self {
            shared,
            patience: Patience::Briefly,
        })
    }

    /// A handle whose statements wait for as long as the database is away,
    /// for work that must not fail because of it. Once `stop` is cancelled
    /// they wait [`STOPPING`] at most, all together.
    pub(crate) fn patient(&self, stop: CancellationToken) -> Self {
        self.with(Patience::UntilStopped(stop))
    }

    /// A handle whose statements wait [`BRIEFLY`].
    pub(crate) fn brief(&self) -> Self {
        self.with(Patience::Briefly)
    }

    /// A handle whose statements fail at once while the database is away.
    pub(crate) fn impatient(&self) -> Self {
        self.with(Patience::None)
    }

    fn with(&self, patience: Patience) -> Self {
        Self {
            shared: self.shared.clone(),
            patience,
        }
    }

    /// Starts [`STOPPING`] now if the database is away, for a run that was
    /// told to stop but has other things to end before it records that.
    pub(crate) fn told_to_stop(&self) {
        if self.reachable_for().is_zero() {
            self.shared.stopping().get_or_insert_with(Instant::now);
        }
    }

    /// Returns when a statement that began waiting at `since` should give up.
    async fn patience_runs_out(&self, since: Instant) {
        let until = match &self.patience {
            Patience::None => return,
            Patience::Briefly => since + BRIEFLY,
            Patience::UntilStopped(stop) => {
                stop.cancelled().await;
                *self.shared.stopping().get_or_insert_with(Instant::now) + STOPPING
            }
        };
        tokio::time::sleep_until(until.into()).await;
    }

    /// The connection now in use, waiting for one if there is none.
    pub(crate) async fn session(&self) -> Result<Session, DbError> {
        self.session_after(None, Instant::now()).await
    }

    /// A connection other than number `lost`, for a statement that began
    /// waiting at `since`.
    async fn session_after(&self, lost: Option<u64>, since: Instant) -> Result<Session, DbError> {
        let mut link = self.shared.link.subscribe();
        loop {
            let why = match &*link.borrow_and_update() {
                Link::Up(s) if Some(s.number) != lost && !s.client.is_closed() => {
                    return Ok(s.clone());
                }
                Link::Down {
                    why,
                    for_good: true,
                } => return Err(DbError::Unreachable(why.clone())),
                Link::Down { why, .. } => why.clone(),
                Link::Up(_) => "the connection was lost".to_owned(),
            };
            tokio::select! {
                biased;
                changed = link.changed() => {
                    if changed.is_err() {
                        return Err(DbError::Unreachable(why));
                    }
                }
                () = self.patience_runs_out(since) => return Err(DbError::Unreachable(why)),
            }
        }
    }

    /// How long the database has certainly been within reach; nothing while
    /// it is away. See [`Session::reachable_for`].
    pub(crate) fn reachable_for(&self) -> Duration {
        match &*self.shared.link.borrow() {
            Link::Up(s) => s.reachable_for(),
            Link::Down { .. } => Duration::ZERO,
        }
    }

    // Statements that are safe to repeat: reads, and writes that change
    // nothing the second time.

    pub(crate) async fn query(&self, sql: &str, params: Params<'_>) -> Result<Vec<Row>, DbError> {
        repeating!(self, c => c.query(sql, params))
    }

    pub(crate) async fn query_one(&self, sql: &str, params: Params<'_>) -> Result<Row, DbError> {
        repeating!(self, c => c.query_one(sql, params))
    }

    pub(crate) async fn query_opt(
        &self,
        sql: &str,
        params: Params<'_>,
    ) -> Result<Option<Row>, DbError> {
        repeating!(self, c => c.query_opt(sql, params))
    }

    pub(crate) async fn execute(&self, sql: &str, params: Params<'_>) -> Result<u64, DbError> {
        repeating!(self, c => c.execute(sql, params))
    }

    /// Runs a write that must happen exactly once and returns its rows. If
    /// its connection is lost, `find` looks for what it wrote, returning the
    /// same rows, and it is repeated only if that finds nothing.
    pub(crate) async fn once(
        &self,
        (write, params): (&str, Params<'_>),
        (find, find_params): (&str, Params<'_>),
    ) -> Result<Vec<Row>, DbError> {
        let since = Instant::now();
        let mut lost = None;
        loop {
            let session = self.session_after(lost, since).await?;
            if lost.is_some() {
                match session.client.query(find, find_params).await {
                    Ok(found) if !found.is_empty() => return Ok(found),
                    Ok(_) => {}
                    Err(e) if is_lost(&e) => {
                        lost = Some(session.number);
                        continue;
                    }
                    Err(e) => return Err(DbError::Refused(e)),
                }
            }
            match session.client.query(write, params).await {
                Err(e) if is_lost(&e) => lost = Some(session.number),
                done => return done.map_err(DbError::Refused),
            }
        }
    }

    // Writes that nothing here can find afterwards, each asked for by
    // someone who can look and try again.

    pub(crate) async fn execute_unrepeated(
        &self,
        sql: &str,
        params: Params<'_>,
    ) -> Result<u64, DbError> {
        self.session().await?.execute(sql, params).await
    }

    pub(crate) async fn query_unrepeated(
        &self,
        sql: &str,
        params: Params<'_>,
    ) -> Result<Vec<Row>, DbError> {
        self.session().await?.query(sql, params).await
    }

    /// Takes this database's lock `key`, unless another process holds it. It
    /// is this process's until [`Self::unlock`], or until the process ends.
    /// It is taken again after the database was away, when another process
    /// may be quicker.
    pub(crate) async fn try_lock(&self, key: &str) -> Result<bool, DbError> {
        let locked: bool = self.query_one(LOCK, &[&key]).await?.get(0);
        if locked {
            self.shared.held().insert(key.to_owned());
        }
        Ok(locked)
    }

    pub(crate) async fn unlock(&self, key: &str) -> Result<(), DbError> {
        // First, so that no new connection takes it again. A lost
        // connection has let go of it already.
        self.shared.held().remove(key);
        match self.execute_unrepeated(UNLOCK, &[&key]).await {
            Ok(_) | Err(DbError::Unsure) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

const LOCK: &str = "SELECT pg_try_advisory_lock(hashtext(current_schema()), hashtext($1))";
const UNLOCK: &str = "SELECT pg_advisory_unlock(hashtext(current_schema()), hashtext($1))";

impl Shared {
    fn held(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.locks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopping(&self) -> MutexGuard<'_, Option<Instant>> {
        self.stopping.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The server process behind a connection.
#[derive(Debug, Clone, Copy)]
struct Backend {
    pid: i32,
    started: SystemTime,
    /// How long the server had been open to everyone when this was read.
    open_for: Duration,
}

/// This connection's process, and how long the server has been open.
///
/// Postgres starts its WAL writer when it opens for writing: after it has
/// recovered from a crash, which can take minutes, and again after each
/// crash that its main process survives. Seeing that takes the
/// `pg_read_all_stats` role, which a superuser has, as in Docker. On AWS the
/// owner sees every connection (`rds_superuser`), but whether that includes
/// the WAL writer is not checked. Without it, the main process's start is
/// the nearest thing.
const OPENED: &str = "SELECT a.pid, a.backend_start,
        extract(epoch FROM clock_timestamp() - coalesce(
            (SELECT max(w.backend_start) FROM pg_stat_activity w
             WHERE w.backend_type = 'walwriter'),
            pg_postmaster_start_time()))::float8
     FROM pg_stat_activity a WHERE a.pid = pg_backend_pid()";

impl Backend {
    async fn of(client: &Client) -> Result<Self, Error> {
        let row = client.query_one(OPENED, &[]).await?;
        Ok(Self {
            pid: row.get(0),
            started: row.get(1),
            open_for: Duration::try_from_secs_f64(row.get(2)).unwrap_or_default(),
        })
    }

    /// Ends this connection on the server, if it is still there, as when
    /// only the network failed, and waits until it is gone.
    async fn end(self, client: &Client) -> Result<(), Error> {
        while client
            .execute(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                 WHERE pid = $1 AND backend_start = $2",
                &[&self.pid, &self.started],
            )
            .await?
            > 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }
}

/// Why a try to connect again failed.
struct Failed {
    why: String,
    for_good: bool,
}

impl From<Error> for Failed {
    fn from(e: Error) -> Self {
        Self {
            why: describe(&e),
            for_good: false,
        }
    }
}

type Ended = tokio::task::JoinHandle<()>;

/// Connects again and makes sure that `old` is over.
async fn connect_again(
    url: &str,
    old: Backend,
    shared: &Shared,
) -> Result<(Client, Backend, Ended), Failed> {
    let (client, ended) = match crate::db::open_watched(url).await {
        Ok(opened) => opened,
        Err(e) => {
            return Err(Failed {
                why: e.message,
                for_good: e.refused,
            });
        }
    };
    // It may have been updated, or replaced, while it was away. Its tables
    // are never made here: an empty database is not the one we lost.
    let refused = |why: String| Failed {
        why,
        for_good: true,
    };
    match migrations::state(&client).await {
        Ok(State::Ready) => {}
        Ok(State::Empty) => return Err(refused("the database is empty now".into())),
        Ok(State::Behind) => return Err(refused(InstallError::DatabaseBehind.to_string())),
        Err(e) => {
            return Err(Failed {
                why: e.to_string(),
                for_good: matches!(e, EngineError::Install(_)),
            });
        }
    }
    old.end(&client).await?;
    let held: Vec<String> = shared.held().iter().cloned().collect();
    for key in held {
        if !client.query_one(LOCK, &[&key]).await?.get::<_, bool>(0) {
            tracing::warn!(
                key,
                "another process took a lock while the database was away"
            );
        }
    }
    let who = Backend::of(&client).await?;
    Ok((client, who, ended))
}

/// Makes a new connection whenever the last one is lost, until nobody uses
/// the database any more.
async fn keep_connected(db: Weak<Shared>, url: String, mut who: Backend, mut ended: Ended) {
    for number in 1.. {
        let _ = (&mut ended).await;
        let lost_at = Instant::now();
        {
            let Some(shared) = db.upgrade() else { return };
            shared.link.send_replace(Link::Down {
                why: "the connection was lost".into(),
                for_good: false,
            });
        }
        tracing::warn!("lost the connection to the database; connecting again");
        let mut pause = FIRST_PAUSE;
        let mut said_at = lost_at;
        let client = loop {
            let Some(shared) = db.upgrade() else { return };
            match connect_again(&url, who, &shared).await {
                Ok((client, now, ends)) => {
                    (who, ended) = (now, ends);
                    break client;
                }
                Err(Failed { why, for_good }) => {
                    if said_at.elapsed() >= SAY_EVERY {
                        said_at = Instant::now();
                        let seconds = lost_at.elapsed().as_secs();
                        tracing::warn!(seconds, %why, "still cannot reach the database; trying again");
                    }
                    shared.link.send_replace(Link::Down { why, for_good });
                }
            }
            drop(shared);
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LAST_PAUSE);
        };
        let Some(shared) = db.upgrade() else { return };
        let seconds = lost_at.elapsed().as_secs();
        tracing::warn!(seconds, "connected to the database again");
        *shared.stopping() = None;
        shared.link.send_replace(Link::Up(Session {
            client: Arc::new(client),
            number,
            since: Instant::now(),
            reachable_before: Duration::ZERO,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use testkit::outage::Relay;

    #[tokio::test]
    async fn a_lock_is_held_again_after_the_database_was_away() {
        let url = testkit::fresh_db();
        let relay = Relay::new(&url);
        let ours = Db::connect(relay.url()).await.unwrap();
        let other = Db::connect(&url).await.unwrap();
        assert!(ours.try_lock("an image").await.unwrap());
        relay.down();
        while !other.try_lock("an image").await.unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Lost with the connection. Whoever took it meanwhile lets go.
        other.unlock("an image").await.unwrap();
        relay.up();
        ours.query("SELECT 1", &[]).await.unwrap();
        assert!(!other.try_lock("an image").await.unwrap());
        ours.unlock("an image").await.unwrap();
        assert!(other.try_lock("an image").await.unwrap());
    }
}
