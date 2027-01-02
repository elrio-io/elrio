//! Numbered changes to the database's tables (ARCHITECTURE.md §10). Each is
//! applied once per database, in order, and recorded in
//! `elrio_schema_changes`. Connecting only reads that record.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::db::pg;
use crate::install::InstallError;
use crate::run::{EngineError, Result};

/// One change to the tables.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Its place in the order: 1, 2, 3, with no gaps.
    pub number: i32,
    pub name: &'static str,
    sql: &'static str,
    /// Whether programs made before it can no longer use the database.
    /// `false` for a change that only adds: runs in progress finish on the
    /// version they started with, beside a newer one.
    breaks_older: bool,
}

/// Every change, oldest first. A released one is never edited or removed.
const ALL: &[Migration] = &[
    Migration {
        number: 1,
        name: "all tables",
        sql: include_str!("../migrations/0001_all_tables.sql"),
        breaks_older: false,
    },
    Migration {
        number: 2,
        name: "the images of published versions",
        sql: include_str!("../migrations/0002_version_images.sql"),
        breaks_older: false,
    },
    Migration {
        number: 3,
        name: "runs that another orchestrator can take over",
        sql: include_str!("../migrations/0003_takeovers.sql"),
        breaks_older: false,
    },
    Migration {
        number: 4,
        name: "worker machines of several sizes",
        sql: include_str!("../migrations/0004_worker_sizes.sql"),
        breaks_older: false,
    },
];

/// Lets one process at a time change the tables.
const SCHEMA_LOCK: i64 = 0x7462_6471;

/// How long a change waits for one table. Shorter than the second after
/// which Postgres looks for a deadlock, so that a change in the way of a
/// page or a run is the one that gives up, and tries again.
const LOCK_WAIT: &str = "SET LOCAL lock_timeout = '500ms'";
const RETRY_EVERY: Duration = Duration::from_millis(250);
/// How long to keep trying on a busy database.
const GIVE_UP: Duration = Duration::from_secs(120);

/// What a database needs before this program can use it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// No elrio tables yet.
    Empty,
    Ready,
    /// Made or last updated by an older elrio.
    Behind,
}

/// Reads which changes the database has had; changes and locks nothing.
pub(crate) async fn state(client: &Client) -> Result<State> {
    Ok(look(client, ALL).await?.0)
}

/// Applies the changes the database has not had, and returns them. Safe to
/// call from many processes at once, and while others use the database.
pub(crate) async fn apply(client: &mut Client) -> Result<Vec<Migration>> {
    apply_all(client, ALL, GIVE_UP).await
}

async fn look<C: tokio_postgres::GenericClient>(
    c: &C,
    all: &[Migration],
) -> Result<(State, BTreeSet<i32>)> {
    let row = c
        .query_one(
            "SELECT to_regclass('elrio_schema_changes') IS NOT NULL,
                    to_regclass('elrio_events') IS NOT NULL,
                    to_regclass('elrio_install') IS NOT NULL,
                    EXISTS (SELECT 1 FROM information_schema.columns
                      WHERE table_schema = current_schema() AND table_name = 'elrio_run_numbers'
                        AND column_name = 'project')",
            &[],
        )
        .await
        .map_err(pg)?;
    let (recorded, has_events, has_install, numbered_by_project): (bool, bool, bool, bool) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    if !recorded {
        // From before install IDs, or before 2026-12-05, when runs were
        // numbered in projects: refused before anything is created
        // (ARCHITECTURE.md §5.3, §18).
        if (has_events && !has_install) || numbered_by_project {
            return Err(InstallError::OldDatabase.into());
        }
        let state = if has_events {
            State::Behind
        } else {
            State::Empty
        };
        return Ok((state, BTreeSet::new()));
    }
    let mut had = BTreeSet::new();
    for r in c
        .query(
            "SELECT number, breaks_older, elrio_version FROM elrio_schema_changes ORDER BY number",
            &[],
        )
        .await
        .map_err(pg)?
    {
        let number: i32 = r.get(0);
        if r.get(1) && !all.iter().any(|m| m.number == number) {
            return Err(InstallError::NewerDatabase { by: r.get(2) }.into());
        }
        had.insert(number);
    }
    let state = if all.iter().all(|m| had.contains(&m.number)) {
        State::Ready
    } else {
        State::Behind
    };
    Ok((state, had))
}

async fn apply_all(
    client: &mut Client,
    all: &[Migration],
    give_up: Duration,
) -> Result<Vec<Migration>> {
    let started = Instant::now();
    loop {
        match try_apply(client, all).await {
            Err(Tried::Busy) if started.elapsed() < give_up => {
                tokio::time::sleep(RETRY_EVERY).await;
            }
            Err(Tried::Busy) => {
                return Err(EngineError::Database(format!(
                    "could not update the tables within {} seconds, because something is using \
                     them without a pause; nothing was changed",
                    give_up.as_secs()
                )));
            }
            Err(Tried::Failed(e)) => return Err(e),
            Ok(done) => return Ok(done),
        }
    }
}

enum Tried {
    /// A table was in use.
    Busy,
    Failed(EngineError),
}

impl From<EngineError> for Tried {
    fn from(e: EngineError) -> Self {
        Self::Failed(e)
    }
}

impl From<tokio_postgres::Error> for Tried {
    fn from(e: tokio_postgres::Error) -> Self {
        match e.code() {
            Some(c)
                if [
                    SqlState::LOCK_NOT_AVAILABLE,
                    SqlState::T_R_DEADLOCK_DETECTED,
                ]
                .contains(c) =>
            {
                Self::Busy
            }
            _ => Self::Failed(pg(e)),
        }
    }
}

/// All the missing changes in one transaction, so a failure changes nothing.
async fn try_apply(client: &mut Client, all: &[Migration]) -> Result<Vec<Migration>, Tried> {
    let tx = client.transaction().await?;
    tx.execute("SELECT pg_advisory_xact_lock($1)", &[&SCHEMA_LOCK])
        .await?;
    // Looked at again under the lock: another process may have just done it.
    let (state, had) = look(&tx, all).await?;
    if state == State::Ready {
        return Ok(Vec::new());
    }
    tx.batch_execute(LOCK_WAIT).await?;
    let missing: Vec<Migration> = all
        .iter()
        .filter(|m| !had.contains(&m.number))
        .copied()
        .collect();
    for m in &missing {
        tx.batch_execute(m.sql).await?;
        tx.execute(
            "INSERT INTO elrio_schema_changes (number, name, breaks_older, applied_ms, elrio_version)
             VALUES ($1, $2, $3, $4, $5)",
            &[
                &m.number,
                &m.name,
                &m.breaks_older,
                &crate::live::now_ms(),
                &core_types::VERSION,
            ],
        )
        .await?;
    }
    tx.execute(
        "INSERT INTO elrio_install (id, created_ms) SELECT $1, $2
         WHERE NOT EXISTS (SELECT 1 FROM elrio_install)",
        &[
            &core_types::ids::InstallId::new().to_string(),
            &crate::live::now_ms(),
        ],
    )
    .await?;
    tx.commit().await?;
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDS: Migration = Migration {
        number: 5,
        name: "a column",
        sql: "ALTER TABLE elrio_tasks ADD COLUMN extra TEXT",
        breaks_older: false,
    };
    const BREAKS: Migration = Migration {
        number: 5,
        name: "a removed column",
        sql: "ALTER TABLE elrio_tasks DROP COLUMN logs",
        breaks_older: true,
    };

    fn then(next: Migration) -> Vec<Migration> {
        ALL.iter().copied().chain([next]).collect()
    }

    async fn open(url: &str) -> Client {
        crate::db::open(url).await.unwrap()
    }

    fn numbers(done: &[Migration]) -> Vec<i32> {
        done.iter().map(|m| m.number).collect()
    }

    /// A released change that is edited would leave databases that already
    /// had it different from new ones. Add another change instead.
    #[test]
    fn a_released_migration_is_never_edited() {
        let hashes: Vec<(i32, String)> = ALL
            .iter()
            .map(|m| {
                (
                    m.number,
                    blake3::hash(m.sql.as_bytes()).to_hex().to_string(),
                )
            })
            .collect();
        assert_eq!(
            hashes,
            [
                (
                    1,
                    "044a1824a8ab5ec94c81107e9e08bbe4f4aef1e38ba8e167519ec477691e9ff0".to_owned()
                ),
                (
                    2,
                    "caf450e10a4d23e5415dc354990898aa9f2d0856ee107e56613ec6b7c173cf7b".to_owned()
                ),
                (
                    3,
                    "163989c32ce7a18dc2415818c77ccabc9c96641795a94734a9253a69b38773e2".to_owned()
                ),
                (
                    4,
                    "2011633014b005c90dc3ce6d9f6b3f608834b5fd2130783b659e35949b543587".to_owned()
                )
            ]
        );
        assert!(ALL.iter().zip(1..).all(|(m, n)| m.number == n), "no gaps");
    }

    #[tokio::test]
    async fn each_migration_runs_once_and_is_recorded() {
        let db = testkit::fresh_db();
        let mut c = open(&db).await;
        assert_eq!(numbers(&apply(&mut c).await.unwrap()), [1, 2, 3, 4]);
        // Adding a column twice would fail.
        let all = then(ADDS);
        assert_eq!(look(&c, &all).await.unwrap().0, State::Behind);
        assert_eq!(
            numbers(&apply_all(&mut c, &all, GIVE_UP).await.unwrap()),
            [5]
        );
        assert_eq!(
            numbers(&apply_all(&mut c, &all, GIVE_UP).await.unwrap()),
            [0; 0]
        );
        assert_eq!(
            testkit::sql(
                &db,
                "SELECT number || ' ' || name FROM elrio_schema_changes ORDER BY number"
            ),
            [
                "1 all tables",
                "2 the images of published versions",
                "3 runs that another orchestrator can take over",
                "4 worker machines of several sizes",
                "5 a column"
            ]
        );
    }

    #[tokio::test]
    async fn an_older_program_works_beside_a_change_that_only_adds() {
        let db = testkit::fresh_db();
        apply_all(&mut open(&db).await, &then(ADDS), GIVE_UP)
            .await
            .unwrap();
        crate::db::connect(&db).await.unwrap();
    }

    #[tokio::test]
    async fn an_older_program_is_refused_after_a_change_that_breaks_it() {
        let db = testkit::fresh_db();
        apply_all(&mut open(&db).await, &then(BREAKS), GIVE_UP)
            .await
            .unwrap();
        for e in [
            crate::db::connect(&db).await.unwrap_err(),
            crate::db::migrate(&db).await.unwrap_err(),
        ] {
            assert!(e.to_string().contains("newer elrio"), "{e}");
        }
    }

    #[tokio::test]
    async fn a_migration_that_fails_changes_nothing() {
        let db = testkit::fresh_db();
        let mut c = open(&db).await;
        apply(&mut c).await.unwrap();
        let mut all = then(ADDS);
        all.push(Migration {
            number: 5,
            name: "a mistake",
            sql: "ALTER TABLE elrio_no_such_table ADD COLUMN x TEXT",
            breaks_older: false,
        });
        apply_all(&mut c, &all, GIVE_UP).await.unwrap_err();
        assert_eq!(
            numbers(&apply_all(&mut c, &then(ADDS), GIVE_UP).await.unwrap()),
            [5]
        );
    }

    /// The upgrade is the one that waits, never the page.
    #[tokio::test]
    async fn an_upgrade_waits_for_a_page_that_is_reading() {
        let db = testkit::fresh_db();
        let mut c = open(&db).await;
        apply(&mut c).await.unwrap();
        let mut reader = open(&db).await;
        let page = reader.transaction().await.unwrap();
        page.query("SELECT 1 FROM elrio_tasks", &[]).await.unwrap();
        // Locks a table the page reads next, then the one it has read.
        let all = then(Migration {
            sql: "ALTER TABLE elrio_run_filings ADD COLUMN extra TEXT;
                  ALTER TABLE elrio_tasks ADD COLUMN extra TEXT",
            ..ADDS
        });
        let upgrade = tokio::spawn(async move { apply_all(&mut c, &all, GIVE_UP).await });
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            page.query("SELECT 1 FROM elrio_run_filings", &[])
                .await
                .unwrap();
        }
        assert!(!upgrade.is_finished());
        page.commit().await.unwrap();
        assert_eq!(numbers(&upgrade.await.unwrap().unwrap()), [5]);
    }
}
