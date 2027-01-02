//! Test helpers shared by integration tests.

mod faults;
pub mod flaky;
pub mod outage;
pub mod s3_stand_in;
pub mod sign_in;

pub use faults::{SlowStart, overwrite_s3};

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Path to the `toytool` binary, building it if needed.
///
/// Integration tests in other packages cannot use `CARGO_BIN_EXE_toytool`, so
/// this looks next to the running test binary (`target/<profile>/deps/..`)
/// and falls back to `cargo build -p testkit` once per process.
#[allow(clippy::expect_used)]
pub fn toytool() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let exe = std::env::current_exe().expect("current_exe");
        let profile_dir = exe
            .parent()
            .and_then(|deps| deps.parent())
            .expect("test binary lives in target/<profile>/deps")
            .to_owned();
        let candidate = profile_dir.join("toytool");
        if !candidate.exists() {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.args(["build", "-q", "-p", "testkit", "--bin", "toytool"]);
            if profile_dir.file_name().is_some_and(|n| n == "release") {
                cmd.arg("--release");
            }
            let status = cmd.status().expect("run cargo build");
            assert!(status.success(), "building toytool failed");
        }
        candidate
    })
    .clone()
}

/// A `PATH` value containing the directory of `toytool`.
#[allow(clippy::expect_used)]
pub fn toytool_path_var() -> String {
    toytool()
        .parent()
        .expect("toytool has a parent dir")
        .display()
        .to_string()
}

/// The bucket for tests that need S3, with `ELRIO_TEST_S3`; `None` without
/// it. Fails unless `AWS_ENDPOINT_URL` says where the imitation of S3 is:
/// without it, the tests would send their requests to the real AWS.
pub fn s3_base() -> Option<String> {
    std::env::var_os("ELRIO_TEST_S3")?;
    assert!(
        std::env::var_os("AWS_ENDPOINT_URL").is_some_and(|v| !v.is_empty()),
        "ELRIO_TEST_S3 is set and AWS_ENDPOINT_URL is not, so this test would use the real AWS. \
         Set it to LocalStack's address (CLAUDE.md, \"S3 tests\")."
    );
    Some(std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into()))
}

/// The Postgres server tests use: `ELRIO_TEST_PG_URL`, or the one `elrio db up`
/// starts.
pub fn pg_server_url() -> String {
    std::env::var("ELRIO_TEST_PG_URL")
        .unwrap_or_else(|_| "postgres://elrio:elrio@localhost:5433/elrio".into())
}

/// A database URL scoped to a new, empty schema, so every test gets its own
/// event log and queue. Panics with setup instructions if Postgres is not
/// reachable: tests must not silently skip.
#[allow(clippy::expect_used, clippy::panic)]
pub fn fresh_db() -> String {
    let server = pg_server_url();
    let schema = format!("t_{}", ulid::Ulid::generate().to_string().to_lowercase());
    let create = format!("CREATE SCHEMA {schema}");
    let url = server.clone();
    // Own thread and runtime, so this works from sync and async tests alike.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                .await
                .unwrap_or_else(|e| {
                    panic!(
                        "tests need Postgres at {url} ({e}).\n\
                     Start one with `elrio db up`, or:\n  docker run -d --name elrio-db -p 5433:5432 \
                     -e POSTGRES_USER=elrio -e POSTGRES_PASSWORD=elrio -e POSTGRES_DB=elrio postgres:17\n\
                     or point ELRIO_TEST_PG_URL at another server."
                    )
                });
            tokio::spawn(conn);
            client
                .batch_execute(&create)
                .await
                .expect("create test schema");
            // Once per test process, tidy up after earlier runs.
            static SWEPT: OnceLock<()> = OnceLock::new();
            if SWEPT.set(()).is_ok() {
                sweep(&client, OLD_SCHEMA_MS, 20).await;
            }
        });
    })
    .join()
    .expect("schema setup thread");
    let sep = if server.contains('?') { '&' } else { '?' };
    format!("{server}{sep}options=-c%20search_path%3D{schema}")
}

/// How old a test schema must be before [`fresh_db`] removes it: a day, far
/// longer than any test runs.
pub const OLD_SCHEMA_MS: u64 = 24 * 60 * 60 * 1000;

/// When a test schema was made, from the time in its name (`t_<ulid>`).
fn schema_made_ms(name: &str) -> Option<u64> {
    let id = name.strip_prefix("t_")?.to_uppercase();
    Some(ulid::Ulid::from_string(&id).ok()?.timestamp_ms())
}

/// Removes up to `limit` test schemas older than `age_ms`. Tests never remove
/// their own, so a local Postgres used for months gathered tens of thousands
/// (16 GB on 2026-12-15) and every new one took longer to make.
async fn sweep(client: &tokio_postgres::Client, age_ms: u64, limit: usize) -> usize {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
    let Ok(rows) = client
        .query(
            "SELECT nspname FROM pg_namespace WHERE nspname LIKE 't\\_%'",
            &[],
        )
        .await
    else {
        return 0;
    };
    let mut removed = 0;
    for row in rows {
        let name: String = row.get(0);
        let old = schema_made_ms(&name).is_some_and(|made| now.saturating_sub(made) > age_ms);
        if !old || removed == limit {
            continue;
        }
        // Another test process may be removing it too.
        if client
            .batch_execute(&format!("DROP SCHEMA IF EXISTS \"{name}\" CASCADE"))
            .await
            .is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Removes up to `limit` test schemas older than `age_ms` from the test
/// Postgres, as [`fresh_db`] does once per process, and says how many.
#[allow(clippy::expect_used)]
pub fn sweep_old_schemas(age_ms: u64, limit: usize) -> usize {
    let url = pg_server_url();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                .await
                .expect("connect to the test Postgres");
            tokio::spawn(conn);
            sweep(&client, age_ms, limit).await
        })
    })
    .join()
    .expect("sweep thread")
}

/// Runs SQL against `url` (a [`fresh_db`] URL), outside elrio, and returns
/// the first column of every row as text. For tests that set up a database
/// as something else left it, or read a table elrio has no command for.
#[allow(clippy::expect_used)]
pub fn sql(url: &str, statement: &str) -> Vec<String> {
    let (url, statement) = (url.to_owned(), statement.to_owned());
    // Own thread and runtime, so this works from sync and async tests alike.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                .await
                .expect("connect to the test database");
            tokio::spawn(conn);
            client
                .simple_query(&statement)
                .await
                .expect("run SQL")
                .into_iter()
                .filter_map(|m| match m {
                    tokio_postgres::SimpleQueryMessage::Row(row) => {
                        Some(row.get(0).unwrap_or_default().to_owned())
                    }
                    _ => None,
                })
                .collect()
        })
    })
    .join()
    .expect("SQL thread")
}

/// Leaves a database as it was before numbered migrations: undoes every one
/// but the first, which made all tables of then. A new migration adds here
/// what undoes it.
pub const BEFORE_MIGRATIONS: &str = "
    ALTER TABLE elrio_workers DROP COLUMN cpus, DROP COLUMN memory_mb, DROP COLUMN make_room;
    DROP TRIGGER elrio_events_in_charge ON elrio_events;
    DROP FUNCTION elrio_events_in_charge(), elrio_in_charge(TEXT, BIGINT);
    ALTER TABLE elrio_events DROP COLUMN token;
    ALTER TABLE elrio_runs DROP COLUMN token, DROP COLUMN queue, DROP COLUMN engine_version,
      DROP COLUMN held_for_s, DROP COLUMN launch, DROP COLUMN ended_at;
    DROP TABLE elrio_schema_changes, elrio_version_images;";

/// Ends the lease on queued attempt `attempt` now, as if its worker had
/// stopped renewing it long ago. Tests of lost workers give every worker a
/// long lease and call this once they have stopped one, so a live worker
/// that is merely slow on a busy machine never loses its own task.
pub fn expire_lease(url: &str, attempt: &str) {
    long_running_pg();
    sql(
        url,
        &format!(
            "UPDATE elrio_tasks SET lease_expires = now() - interval '1 second' \
             WHERE attempt = '{}'",
            attempt.replace('\'', "''")
        ),
    );
}

/// A person's plan to reuse every eligible step from `run`, as
/// `elrio run --reuse-from <run>` makes it (ARCHITECTURE.md §16.5).
pub fn reuse_from(run: core_types::ids::RunId) -> core_types::reuse::ReusePlan {
    core_types::reuse::ReusePlan {
        from_run: run,
        resume: false,
        select: core_types::reuse::Selection::All,
        proposed_by: core_types::reuse::Actor::Operator,
        approved_by: Some(core_types::reuse::Actor::Operator),
    }
}

/// Holds a `toytool use --hold-until` step open until the test opens it, so
/// a test that must see a step while it runs never races a timer.
#[derive(Debug)]
pub struct Gate(PathBuf);

impl Gate {
    /// A closed gate in `dir`, which must outlive the step.
    pub fn new(dir: &std::path::Path) -> Self {
        Self(dir.join(format!("gate-{}", ulid::Ulid::generate())))
    }

    /// The path to give `--hold-until`.
    pub fn path(&self) -> String {
        self.0.display().to_string()
    }

    /// Lets every step held by this gate finish.
    #[allow(clippy::expect_used)]
    pub fn open(&self) {
        std::fs::write(&self.0, b"").expect("open the gate");
    }

    /// Closes the gate again, so the next step it holds waits too.
    #[allow(clippy::expect_used)]
    pub fn close(&self) {
        std::fs::remove_file(&self.0).expect("close the gate");
    }
}

/// Waits until the test Postgres has been up for over a minute, for tests
/// of what is lost: elrio counts nobody's silence from before that
/// (ARCHITECTURE.md §14.3). At once, unless it was only just started.
#[allow(clippy::expect_used)]
pub fn long_running_pg() {
    let up = sql(
        &pg_server_url(),
        "SELECT extract(epoch FROM now() - backend_start)::bigint FROM pg_stat_activity
         WHERE backend_type = 'walwriter'",
    );
    let up: u64 = up[0].parse().expect("seconds");
    if up <= 61 {
        std::thread::sleep(std::time::Duration::from_secs(62 - up));
    }
}
