//! What the database knows of the machines workers run on, for the worker
//! pool that starts and ends them (ARCHITECTURE.md §14.3). A worker's id is
//! its machine's there.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::db::pg;
use crate::queue::Asked;
use crate::run::{RUN_LOST_AFTER, Result};
use crate::session::Db;

/// A worker says every 40 s that it is alive. One that is silent for this
/// long has left, though the database was away when it signed off, or its
/// machine is frozen.
const SILENT_FOR: Duration = Duration::from_secs(360);

#[derive(Debug, Clone)]
pub struct Machines {
    client: Db,
}

/// What the database said of the machines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// The workers that say they are alive and have not left, and those with
    /// a job in hand of which they have said something as lately.
    pub at_work: BTreeSet<String>,
    /// All that the database knows of, frozen ones too: elrio did run there.
    pub known: BTreeSet<String>,
    /// Those of them that take no more jobs and only finish what they have,
    /// with what these jobs ask for, counted as the scale hook's are: without
    /// the jobs of lost runs.
    pub leaving: BTreeMap<String, Vec<Asked>>,
    /// The CPUs that the jobs of each live worker ask for, if it is one that
    /// makes room for a larger machine when asked.
    pub busy: BTreeMap<String, u64>,
    /// Those of them that have been asked.
    pub making_room: BTreeSet<String>,
    /// When the newest run started, in milliseconds since the Unix epoch.
    pub newest_run_ms: Option<i64>,
}

impl Machines {
    pub async fn connect(url: &str) -> Result<Self> {
        Ok(Self {
            client: Db::connect(url).await?,
        })
    }

    /// Asks these workers to take no more jobs and to leave once they have
    /// finished those they have, and returns how many of them it knows.
    pub async fn make_room(&self, workers: &[String]) -> Result<u64> {
        self.client
            .execute(
                "UPDATE elrio_workers SET make_room = TRUE WHERE worker = ANY($1)",
                &[&workers],
            )
            .await
            .map_err(pg)
    }

    /// Nothing until the database has been within reach for `settled`: a
    /// worker may not have said yet that it is there.
    pub async fn seen(&self, settled: Duration) -> Result<Option<Seen>> {
        // A worker that was told to stop has no row, but finishes its jobs,
        // and says so (`heartbeat`). One on a frozen machine says nothing.
        let rows = self
            .client
            .query(
                "SELECT worker, bool_or(heard) FROM (
                   SELECT worker, last_seen > now() - make_interval(secs => $1) AS heard
                   FROM elrio_workers
                   UNION ALL
                   SELECT worker, lease_expires > now() OR updated_at > now() - make_interval(secs => $1)
                   FROM elrio_tasks WHERE state = 'claimed' AND worker IS NOT NULL) w
                 GROUP BY worker",
                &[&SILENT_FOR.as_secs_f64()],
            )
            .await
            .map_err(pg)?;
        let leaving = self
            .client
            .query(
                "SELECT t.worker, t.cpus, t.memory_mb, count(*) FILTER (WHERE NOT EXISTS (
                     SELECT 1 FROM elrio_runs r WHERE r.run_id = t.run_id
                     AND r.last_seen < now() - make_interval(secs => $2)))
                 FROM elrio_tasks t
                 WHERE t.state = 'claimed' AND t.worker IS NOT NULL
                   AND NOT EXISTS (
                     SELECT 1 FROM elrio_workers w WHERE w.queue = t.queue AND w.worker = t.worker
                     AND w.last_seen > now() - make_interval(secs => $1))
                 GROUP BY t.worker, t.cpus, t.memory_mb",
                &[&SILENT_FOR.as_secs_f64(), &RUN_LOST_AFTER.as_secs_f64()],
            )
            .await
            .map_err(pg)?;
        let sized = self
            .client
            .query(
                "SELECT w.worker, bool_or(w.make_room), COALESCE(sum(t.cpus), 0)::BIGINT
                 FROM elrio_workers w
                 LEFT JOIN elrio_tasks t ON t.queue = w.queue AND t.worker = w.worker AND t.state = 'claimed'
                 WHERE w.cpus IS NOT NULL AND w.last_seen > now() - make_interval(secs => $1)
                 GROUP BY w.worker",
                &[&SILENT_FOR.as_secs_f64()],
            )
            .await
            .map_err(pg)?;
        let newest = self
            .client
            .query_opt(
                "SELECT ts_ms FROM elrio_events WHERE kind = 'run_started' ORDER BY seq DESC LIMIT 1",
                &[],
            )
            .await
            .map_err(pg)?;
        // Asked last, since the questions may have waited for the database.
        if self.client.reachable_for() <= settled {
            return Ok(None);
        }
        let mut by_worker: BTreeMap<String, Vec<Asked>> = BTreeMap::new();
        for r in &leaving {
            by_worker.entry(r.get(0)).or_default().push(Asked {
                cpus: u32::try_from(r.get::<_, i32>(1)).unwrap_or(0),
                memory_mb: u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
                queued: 0,
                running: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
            });
        }
        Ok(Some(Seen {
            at_work: rows
                .iter()
                .filter(|r| r.get::<_, Option<bool>>(1) == Some(true))
                .map(|r| r.get(0))
                .collect(),
            known: rows.iter().map(|r| r.get(0)).collect(),
            leaving: by_worker,
            busy: sized
                .iter()
                .map(|r| (r.get(0), u64::try_from(r.get::<_, i64>(2)).unwrap_or(0)))
                .collect(),
            making_room: sized
                .iter()
                .filter(|r| r.get(1))
                .map(|r| r.get(0))
                .collect(),
            newest_run_ms: newest.map(|r| r.get(0)),
        }))
    }
}
