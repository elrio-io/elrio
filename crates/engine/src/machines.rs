//! What the database knows of the machines workers run on, for the worker
//! pool that starts and ends them (ARCHITECTURE.md §14.3). A worker's id is
//! its machine's there.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::db::pg;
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
    /// a job in hand. A job whose lease has run out is in nobody's hand:
    /// any worker may take it.
    pub at_work: BTreeSet<String>,
    /// Those of them that take no more jobs and only finish what they have,
    /// with the CPUs that these jobs ask for, counted as the scale hook's
    /// total is: without the jobs of lost runs.
    pub leaving: BTreeMap<String, u64>,
    /// When the newest run started, in milliseconds since the Unix epoch.
    pub newest_run_ms: Option<i64>,
}

impl Machines {
    pub async fn connect(url: &str) -> Result<Self> {
        Ok(Self {
            client: Db::connect(url).await?,
        })
    }

    /// Nothing until the database has been within reach for `settled`: a
    /// worker may not have said yet that it is there.
    pub async fn seen(&self, settled: Duration) -> Result<Option<Seen>> {
        // A worker that was told to stop has no row, but finishes its jobs,
        // whose leases it extends. One on a frozen machine does neither. The
        // leases count only because the database is within reach for longer
        // than one of them (`settled`, below).
        let rows = self
            .client
            .query(
                "SELECT worker FROM elrio_workers
                 WHERE last_seen > now() - make_interval(secs => $1)
                 UNION SELECT worker FROM elrio_tasks
                 WHERE state = 'claimed' AND worker IS NOT NULL AND lease_expires > now()",
                &[&SILENT_FOR.as_secs_f64()],
            )
            .await
            .map_err(pg)?;
        let leaving = self
            .client
            .query(
                "SELECT t.worker, COALESCE(sum(t.cpus) FILTER (WHERE NOT EXISTS (
                     SELECT 1 FROM elrio_runs r WHERE r.run_id = t.run_id
                     AND r.last_seen < now() - make_interval(secs => $2))), 0)::BIGINT
                 FROM elrio_tasks t
                 WHERE t.state = 'claimed' AND t.worker IS NOT NULL AND t.lease_expires > now()
                   AND NOT EXISTS (
                     SELECT 1 FROM elrio_workers w WHERE w.queue = t.queue AND w.worker = t.worker
                     AND w.last_seen > now() - make_interval(secs => $1))
                 GROUP BY t.worker",
                &[&SILENT_FOR.as_secs_f64(), &RUN_LOST_AFTER.as_secs_f64()],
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
        Ok(Some(Seen {
            at_work: rows.iter().map(|r| r.get(0)).collect(),
            leaving: leaving
                .iter()
                .map(|r| (r.get(0), u64::try_from(r.get::<_, i64>(1)).unwrap_or(0)))
                .collect(),
            newest_run_ms: newest.map(|r| r.get(0)),
        }))
    }
}
