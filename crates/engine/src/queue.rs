//! Postgres work queue (ARCHITECTURE.md §14.3).
//!
//! One table. Workers claim rows with `FOR UPDATE SKIP LOCKED` and hold
//! them with a lease that heartbeats extend. An expired lease makes the row
//! claimable again; after `max_claims` lost workers the task fails instead of
//! being retried forever. Correctness never depends on the queue: commits go
//! through the store's create-if-absent, so a duplicate attempt costs time
//! and nothing else.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use core_types::event::{FailureReason, MachineFault, ReclaimNotice};
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::usage::Usage;
use tokio::sync::oneshot;

use crate::live::{AttemptLogs, TRY_ROWS};
use crate::run::{AttemptOutcome, Attempted, Dispatcher, EngineError, HandBack, Job, Result};

/// How a worker chooses among claimable tasks, once every run has its fair
/// share (`turns`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Oldest first.
    Fifo,
    /// Prefer tasks whose input bytes this worker already holds. A task that
    /// another live worker holds more of is left for that worker until it has
    /// waited `delay` (delay scheduling), so nobody idles waiting for a cache hit.
    Affinity { delay: Duration },
}

use crate::db::pg;
use crate::session::{Db, DbError, Session};

/// A worker's size and what is free on it right now. A job claims
/// `min(needs, total)`, so a job bigger than every worker still runs, alone,
/// on an otherwise idle one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub total_cpus: u32,
    pub free_cpus: u32,
    /// `None`: memory is not tracked.
    pub total_memory_mb: Option<u64>,
    pub free_memory_mb: Option<u64>,
    pub takes: Takes,
}

/// Which jobs a worker takes, by what they ask for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Takes {
    /// Any: one that asks for more than the machine has takes all of it.
    #[default]
    Any,
    /// Only those that fit, because other machines may be larger
    /// (ARCHITECTURE.md §14.3).
    WhatFits {
        /// What the next smaller machines have, in CPUs and MB. Jobs that ask
        /// for more need this one, so it takes them first.
        smaller: Option<(u32, u64)>,
    },
}

impl Capacity {
    /// What a job needing `(cpus, memory_mb)` takes from this worker.
    pub fn take(&self, (cpus, memory_mb): (u32, u64)) -> (u32, u64) {
        (
            cpus.min(self.total_cpus),
            self.total_memory_mb.map_or(0, |t| memory_mb.min(t)),
        )
    }
}

impl Takes {
    /// The most that a worker with `cpus` and `memory_mb` takes, if there is
    /// a most.
    pub fn most(self, cpus: u32, memory_mb: Option<u64>) -> Option<(u32, u64)> {
        match self {
            Self::Any => None,
            Self::WhatFits { .. } => Some((cpus, memory_mb.unwrap_or(u64::MAX))),
        }
    }

    /// SQL condition: the job may run on this worker at all, given the
    /// parameters of [`fits`].
    fn may_run(self, n: usize) -> String {
        match self {
            Self::Any => "TRUE".into(),
            Self::WhatFits { .. } => format!(
                "(t.cpus <= ${n}::int AND (${m}::bigint IS NULL OR t.memory_mb <= ${m}::bigint))",
                m = n + 2
            ),
        }
    }

    /// SQL condition: the job is too large for the next smaller machines.
    fn needs_this_size(self) -> String {
        match self {
            Self::WhatFits {
                smaller: Some((cpus, memory_mb)),
            } => format!("(t.cpus > {cpus} OR t.memory_mb > {memory_mb})"),
            _ => "FALSE".into(),
        }
    }
}

/// SQL condition: the job fits now, given parameters `$n..$n+3` = total CPUs,
/// free CPUs, total memory and free memory (memory NULL = untracked).
fn fits(n: usize) -> String {
    format!(
        "LEAST(t.cpus, ${a}::int) <= ${b}::int AND (${c}::bigint IS NULL OR LEAST(t.memory_mb, ${c}::bigint) <= ${d}::bigint)",
        a = n,
        b = n + 1,
        c = n + 2,
        d = n + 3
    )
}

/// How long a worker that could not run a job leaves it to the others. After
/// that it may try again, since there may be no other.
pub const LEFT_TO_OTHERS: Duration = Duration::from_secs(120);

/// SQL condition: this worker has not just handed the job back for a fault
/// of its own machine, given parameters `$worker` and `$secs`.
fn left_to_others(worker: usize, secs: usize) -> String {
    format!(
        "NOT (t.updated_at > now() - make_interval(secs => ${secs}) AND EXISTS (
           SELECT 1 FROM jsonb_array_elements(t.handbacks) h
           WHERE h->>'worker' = ${worker} AND jsonb_typeof(h->'fault') = 'object'))"
    )
}

/// SQL condition: nobody waits for the run's orchestrator to be replaced
/// (ARCHITECTURE.md §14.8). Until somebody does that, a silent run starts
/// nothing. Straight after the database was away, silence says nothing.
fn not_held(session: &Session) -> String {
    let after = crate::run::RUN_LOST_AFTER;
    if session.reachable_for() <= after {
        return "TRUE".into();
    }
    format!(
        "NOT EXISTS (SELECT 1 FROM elrio_runs r WHERE r.run_id = t.run_id
                     AND r.last_seen < now() - make_interval(secs => {}))",
        after.as_secs()
    )
}

/// SQL expression: how much of a whole worker a job takes, by whichever of
/// CPUs and memory it takes more of, given parameters `$cpus` and `$memory`
/// = a worker's total CPUs and memory. Untracked memory (NULL) counts for
/// nothing, said outright because LEAST and GREATEST skip a NULL.
fn portion(cpus: usize, memory: usize) -> String {
    format!(
        "GREATEST(LEAST(t.cpus, ${cpus}::int)::float8 / GREATEST(${cpus}::int, 1),
                  CASE WHEN ${memory}::bigint IS NULL THEN 0
                       ELSE LEAST(t.memory_mb, ${memory}::bigint)::float8 / GREATEST(${memory}::bigint, 1) END)"
    )
}

/// Every run is guaranteed one part in this many of the busy machines, and
/// always one step at a time (ARCHITECTURE.md §14.3, "Fair shares").
const SHARE: f64 = 8.0;

/// How long a run with nothing running waits for a large step before one
/// more machine keeps room for it.
const ONE_MORE_KEEPS_ROOM: Duration = Duration::from_secs(600);

/// The position of a run that has its share: after all that do not.
const HAS_ITS_SHARE: i32 = i32::MAX;

/// A run with unfinished jobs, as the fair shares see it.
#[derive(Debug, Clone, PartialEq)]
struct Standing {
    run: String,
    /// What its running jobs take, in whole workers.
    held: f64,
    /// When a job of it last ended (Unix time), if one has.
    last_end: Option<f64>,
}

/// Each run's place in the queue: runs below their share first, those that
/// hold least before the others, and of equals the one that has gone longest
/// without finishing a step. Equals share a position.
fn turns(mut runs: Vec<Standing>) -> Vec<(Standing, i32)> {
    let busy: f64 = runs.iter().map(|r| r.held).sum();
    let order = |a: &Standing, b: &Standing| {
        a.held
            .total_cmp(&b.held)
            .then_with(|| match (a.last_end, b.last_end) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                (a, b) => a.is_some().cmp(&b.is_some()),
            })
    };
    runs.sort_by(order);
    let mut placed: Vec<(Standing, i32)> = Vec::with_capacity(runs.len());
    for (i, run) in runs.into_iter().enumerate() {
        let position = if run.held > 0.0 && run.held >= busy / SHARE {
            HAS_ITS_SHARE
        } else {
            match placed.last() {
                Some((before, p)) if order(before, &run).is_eq() => *p,
                _ => i32::try_from(i).unwrap_or(HAS_ITS_SHARE - 1),
            }
        };
        placed.push((run, position));
    }
    placed
}

/// Why asking for work failed. Asking again is always right, so a lost
/// connection needs no warning about what may have been saved.
fn asking(e: DbError) -> EngineError {
    match e {
        DbError::Unsure => pg(DbError::Unreachable("the connection was lost".into())),
        e => pg(e),
    }
}

fn json(e: serde_json::Error) -> EngineError {
    EngineError::Queue(format!("bad queue payload: {e}"))
}

#[derive(Debug, Clone)]
pub struct PgQueue {
    client: Db,
    name: String,
    /// The elrio version of the jobs this queue adds, and of those it
    /// claims: each run finishes on the version it started with
    /// (ARCHITECTURE.md §14.7).
    version: String,
    /// [`LEFT_TO_OTHERS`].
    left_to_others: Duration,
}

#[derive(Debug, Clone)]
pub struct Claimed {
    pub id: i64,
    pub job: Job,
    /// How many times this row has been claimed, including this one.
    pub claims: u32,
    /// How many of those ended with a fault of the machine.
    pub faults: u32,
}

/// A job that a worker keeps room for, and its run's position (`turns`).
#[derive(Debug)]
struct Kept {
    run: String,
    position: i32,
    job: i64,
    /// Its CPUs and MB.
    asks: (i32, i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heartbeat {
    Held {
        cancel_requested: bool,
    },
    /// Another worker reclaimed the task, or it is finished.
    Lost,
}

impl PgQueue {
    /// Connects and creates the schema if needed. `name` partitions one
    /// database into independent queues.
    pub async fn connect(url: &str, name: &str) -> Result<Self> {
        let client = Db::connect(url).await?;
        Ok(Self {
            client,
            name: name.to_owned(),
            version: core_types::VERSION.to_owned(),
            left_to_others: LEFT_TO_OTHERS,
        })
    }

    /// The same queue, for work that waits for as long as the database is
    /// away, or for a moment once `stop` is cancelled (ARCHITECTURE.md §10).
    pub fn patient(&self, stop: CancellationToken) -> Self {
        Self {
            client: self.client.patient(stop),
            ..self.clone()
        }
    }

    /// As another elrio version would: for tests of two versions at once.
    pub fn with_version(mut self, version: &str) -> Self {
        self.version = version.to_owned();
        self
    }

    /// Leaves a job to other workers this long after a fault, instead of
    /// [`LEFT_TO_OTHERS`]. For tests.
    pub fn with_left_to_others(mut self, wait: Duration) -> Self {
        self.left_to_others = wait;
        self
    }

    /// The elrio version of the jobs it adds and claims.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// The queue's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub async fn enqueue(&self, job: &Job) -> Result<i64> {
        self.enqueue_as(None, job).await
    }

    /// Queues `job` as the orchestrator with this number for its run
    /// (ARCHITECTURE.md §14.8). One that is on the queue already, put there
    /// by the orchestrator before this one, stays as it is.
    pub async fn enqueue_as(&self, token: Option<i64>, job: &Job) -> Result<i64> {
        let payload = serde_json::to_value(job).map_err(json)?;
        let inputs = job.input_sizes();
        let digests: Vec<String> = inputs.keys().map(|d| d.to_hex()).collect();
        let sizes: Vec<i64> = inputs
            .values()
            .map(|s| i64::try_from(*s).unwrap_or(i64::MAX))
            .collect();
        // Ingest jobs are keyed by the object they mirror.
        let task_hash = match job {
            Job::Task(t) => t.task_hash.to_hex(),
            Job::Ingest(i) => i.memo_key()?.to_hex(),
            Job::Build(b) => {
                core_types::Digest::of_blob(format!("{}|{}", b.tag, b.platform).as_bytes()).to_hex()
            }
        };
        let (cpus, memory_mb) = job.needs();
        let cpus = i32::try_from(cpus).unwrap_or(i32::MAX);
        let memory_mb = i64::try_from(memory_mb).unwrap_or(i64::MAX);
        let attempt = job.attempt().to_string();
        // Once, even if the database restarts meanwhile.
        let rows = self
            .client
            .once(
                (
                    "WITH t AS (
                   INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state, cpus, memory_mb, version)
                   SELECT $1::text, $2::text, $3::text, $4::text, $5::text, $6::jsonb, 'queued',
                          $9::int, $10::bigint, $11::text
                   FROM (SELECT elrio_in_charge($2::text, $12::bigint) AS ours) c WHERE c.ours
                   ON CONFLICT (attempt) DO NOTHING RETURNING id),
                 i AS (
                   INSERT INTO elrio_task_inputs (task_id, digest, size)
                   SELECT t.id, u.d, u.s FROM t, unnest($7::text[], $8::bigint[]) AS u(d, s))
                 SELECT id FROM t
                 UNION ALL SELECT id FROM elrio_tasks WHERE attempt = $3::text",
                    &[
                        &self.name,
                        &job.run_id().to_string(),
                        &attempt,
                        &task_hash,
                        &job.label(),
                        &payload,
                        &digests,
                        &sizes,
                        &cpus,
                        &memory_mb,
                        &self.version,
                        &token,
                    ],
                ),
                (
                    "SELECT id FROM elrio_tasks WHERE attempt = $1",
                    &[&attempt],
                ),
            )
            .await
            .map_err(pg)?;
        match rows.first() {
            Some(row) => Ok(row.get(0)),
            None => Err(EngineError::Queue("the job was not queued".into())),
        }
    }

    /// Marks a worker alive; placement only defers to live workers.
    pub async fn touch_worker(&self, worker: &str) -> Result<()> {
        self.touch_sized(worker, None).await.map(|_| ())
    }

    /// The same for a worker that takes only what fits its `(cpus, MB)`, if
    /// given. Returns whether its place is needed for a larger machine, so
    /// that it must leave.
    pub async fn touch_sized(&self, worker: &str, size: Option<(u32, u64)>) -> Result<bool> {
        let cpus = size.map(|s| i32::try_from(s.0).unwrap_or(i32::MAX));
        let memory = size.map(|s| i64::try_from(s.1).unwrap_or(i64::MAX));
        let row = self
            .client
            .query_one(
                "INSERT INTO elrio_workers (queue, worker, last_seen, cpus, memory_mb)
                 VALUES ($1, $2, now(), $3, $4)
                 ON CONFLICT (queue, worker) DO UPDATE SET last_seen = now(), cpus = $3, memory_mb = $4
                 RETURNING make_room",
                &[&self.name, &worker, &cpus, &memory],
            )
            .await
            .map_err(pg)?;
        Ok(row.get(0))
    }

    /// Records blobs a worker now holds in its local cache, with the run
    /// whose own area holds each, or `None` for imported data, which serves
    /// every run (ARCHITECTURE.md §16.8).
    pub async fn report_blobs(
        &self,
        worker: &str,
        blobs: &[(core_types::Digest, u64, Option<RunId>)],
    ) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let digests: Vec<String> = blobs.iter().map(|(d, _, _)| d.to_hex()).collect();
        let sizes: Vec<i64> = blobs
            .iter()
            .map(|(_, s, _)| i64::try_from(*s).unwrap_or(i64::MAX))
            .collect();
        let runs: Vec<String> = blobs
            .iter()
            .map(|(_, _, r)| r.map(|r| r.to_string()).unwrap_or_default())
            .collect();
        self.client
            .execute(
                "INSERT INTO elrio_worker_blobs (queue, worker, digest, size, run_id)
                 SELECT $1, $2, u.d, u.s, u.r FROM unnest($3::text[], $4::bigint[], $5::text[]) AS u(d, s, r)
                 ON CONFLICT DO NOTHING",
                &[&self.name, &worker, &digests, &sizes, &runs],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Removes blobs a worker no longer holds (evicted, or its run ended),
    /// with the run whose area held each, or `None` for imported data.
    pub async fn forget_blobs(
        &self,
        worker: &str,
        blobs: &[(Option<RunId>, core_types::Digest)],
    ) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let hex: Vec<String> = blobs.iter().map(|(_, d)| d.to_hex()).collect();
        let runs: Vec<String> = blobs
            .iter()
            .map(|(r, _)| r.map(|r| r.to_string()).unwrap_or_default())
            .collect();
        self.client
            .execute(
                "DELETE FROM elrio_worker_blobs b USING unnest($3::text[], $4::text[]) AS u(d, r)
                 WHERE b.queue = $1 AND b.worker = $2 AND b.digest = u.d AND b.run_id = u.r",
                &[&self.name, &worker, &hex, &runs],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Says that a worker takes no more jobs, though it may still finish some:
    /// no job is left for it, and no other worker counts on it.
    pub async fn sign_off(&self, worker: &str) -> Result<()> {
        self.client
            .impatient()
            .execute(
                "DELETE FROM elrio_workers WHERE queue = $1 AND worker = $2",
                &[&self.name, &worker],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Forgets a worker and its inventory (on clean exit).
    pub async fn retire_worker(&self, worker: &str) -> Result<()> {
        for sql in [
            "DELETE FROM elrio_worker_blobs WHERE queue = $1 AND worker = $2",
            "DELETE FROM elrio_workers WHERE queue = $1 AND worker = $2",
        ] {
            self.client
                .execute(sql, &[&self.name, &worker])
                .await
                .map_err(pg)?;
        }
        Ok(())
    }

    /// `(worker, bytes)` of every live worker's inventory, for tests and diagnostics.
    pub async fn inventory(&self) -> Result<Vec<(String, i64)>> {
        let rows = self
            .client
            .query(
                "SELECT worker, COALESCE(sum(size), 0)::BIGINT FROM elrio_worker_blobs WHERE queue = $1
                 GROUP BY worker ORDER BY worker",
                &[&self.name],
            )
            .await
            .map_err(pg)?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// Which worker ran each attempt of a run, by step.
    pub async fn placements(&self, run: RunId) -> Result<Vec<(String, Option<String>)>> {
        let rows = self
            .client
            .query(
                "SELECT step, worker FROM elrio_tasks WHERE run_id = $1 ORDER BY step",
                &[&run.to_string()],
            )
            .await
            .map_err(pg)?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// Claims the oldest claimable task: queued, or claimed with an expired
    /// lease. Tasks whose workers were lost `max_claims` times are failed first.
    pub async fn claim(
        &self,
        worker: &str,
        lease: Duration,
        max_claims: u32,
    ) -> Result<Option<Claimed>> {
        self.claim_with(worker, lease, max_claims, Placement::Fifo, None)
            .await
    }

    /// Like [`Self::claim`], choosing among claimable tasks by `placement`,
    /// and only those that fit `capacity` (any, if `None`).
    pub async fn claim_with(
        &self,
        worker: &str,
        lease: Duration,
        max_claims: u32,
        placement: Placement,
        capacity: Option<Capacity>,
    ) -> Result<Option<Claimed>> {
        let max = i32::try_from(max_claims).unwrap_or(i32::MAX);
        let int = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let big = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        let c = capacity.unwrap_or(Capacity {
            total_cpus: u32::MAX,
            free_cpus: u32::MAX,
            total_memory_mb: None,
            free_memory_mb: None,
            takes: Takes::Any,
        });
        let (total_cpus, free_cpus) = (int(c.total_cpus), int(c.free_cpus));
        let (total_mem, free_mem) = (c.total_memory_mb.map(big), c.free_memory_mb.map(big));
        // All on one connection: how long it has been up decides whose
        // silence counts, so nothing here may be repeated on a later one.
        // The worker asks again instead.
        let client = self.client.brief();
        let session = &client.session().await.map_err(asking)?;
        // A lease that ran out while the database was away was not the
        // worker's to renew: it gets one more, from when it can.
        let lapse = session.reachable_for() > lease;
        self.fail_lost(session, max, lapse).await?;
        self.cancel_orphans(session, lapse).await?;

        let apart = self.left_to_others.as_secs_f64();
        let runs = self
            .standings(session, total_cpus, total_mem, lapse)
            .await?;
        let runs = turns(runs);
        let names: Vec<&str> = runs.iter().map(|(r, _)| r.run.as_str()).collect();
        let positions: Vec<i32> = runs.iter().map(|(_, p)| *p).collect();
        let large = c.takes.needs_this_size();
        // (id, run, position, needs this size), best first. A run that joined since is new,
        // so it goes first.
        let rows = match placement {
            Placement::Fifo => session
                .query(
                    &format!(
                        "SELECT t.id, t.run_id, COALESCE(p.position, 0) AS position, {large} AS large
                         FROM elrio_tasks t
                         LEFT JOIN unnest($9::text[], $10::int[]) AS p(run_id, position) ON p.run_id = t.run_id
                         WHERE t.queue = $1
                           AND (t.state = 'queued' OR (t.state = 'claimed' AND $8::bool AND t.lease_expires < now() AND t.claims < $2))
                           AND {} AND {}
                           AND t.version IN ($7, '')
                           AND {}
                           AND {}
                         ORDER BY position, large DESC, t.id LIMIT 64",
                        fits(3),
                        c.takes.may_run(3),
                        left_to_others(11, 12),
                        not_held(session)
                    ),
                    &[&self.name, &max, &total_cpus, &free_cpus, &total_mem, &free_mem, &self.version, &lapse, &names, &positions, &worker, &apart],
                )
                .await
                .map_err(asking)?,
            Placement::Affinity { delay } => {
                // Bytes of each task's inputs held by this worker, and the most
                // held by any other live worker. A lapsed lease never waits.
                let alive = (lease * 3).as_secs_f64();
                session
                    .query(
                        &format!("SELECT t.id, t.run_id, COALESCE(p.position, 0) AS position, {large} AS large
                         FROM elrio_tasks t
                         LEFT JOIN unnest($12::text[], $13::int[]) AS p(run_id, position) ON p.run_id = t.run_id
                         LEFT JOIN LATERAL (
                           SELECT sum(i.size) AS bytes FROM elrio_task_inputs i
                           JOIN elrio_worker_blobs b ON b.queue = t.queue AND b.worker = $3 AND b.digest = i.digest
                                                    AND (b.run_id = '' OR b.run_id = t.run_id)
                           WHERE i.task_id = t.id) mine ON TRUE
                         LEFT JOIN LATERAL (
                           SELECT max(x.bytes) AS bytes FROM (
                             SELECT sum(i.size) AS bytes FROM elrio_task_inputs i
                             JOIN elrio_worker_blobs b ON b.queue = t.queue AND b.digest = i.digest AND b.worker <> $3
                                                      AND (b.run_id = '' OR b.run_id = t.run_id)
                             JOIN elrio_workers w ON w.queue = t.queue AND w.worker = b.worker
                                               AND w.last_seen > now() - make_interval(secs => $5)
                             WHERE i.task_id = t.id
                             GROUP BY b.worker) x) other ON TRUE
                         WHERE t.queue = $1
                           AND (t.state = 'queued' OR (t.state = 'claimed' AND $11::bool AND t.lease_expires < now() AND t.claims < $2))
                           AND {} AND {}
                           AND t.version IN ($10, '')
                           AND (COALESCE(mine.bytes, 0) >= COALESCE(other.bytes, 0)
                                OR t.created_at < now() - make_interval(secs => $4) OR t.state = 'claimed')
                           AND {}
                           AND {}
                         ORDER BY position, large DESC, COALESCE(mine.bytes, 0) DESC, t.id
                         LIMIT 64", fits(6), c.takes.may_run(6), left_to_others(3, 14), not_held(session)),
                        &[&self.name, &max, &worker, &delay.as_secs_f64(), &alive, &total_cpus, &free_cpus, &total_mem, &free_mem, &self.version, &lapse, &names, &positions, &apart],
                    )
                    .await
                    .map_err(asking)?
            }
        };
        let mut candidates: Vec<(i64, String, i32, bool)> = rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        // An idle worker has room for any job.
        let idle = free_cpus >= total_cpus && free_mem >= total_mem;
        if !idle {
            let delay = match placement {
                Placement::Fifo => Duration::ZERO,
                Placement::Affinity { delay } => delay,
            };
            let kept = self
                .kept_for(session, worker, lease, c, delay, max, lapse, &runs)
                .await?;
            if let Some(kept) = kept {
                candidates.retain(|(id, run, position, _)| {
                    *run == kept.run || (*position, *id) < (kept.position, kept.job)
                });
            }
            if let Some(first) = self
                .large_waits(session, worker, c, max, lapse, &runs)
                .await?
            {
                candidates.retain(|(_, _, position, large)| *large || *position < first);
            }
        }

        for (id, _, _, _) in candidates {
            let claimed = session
                .query(
                    "WITH c AS (
                     UPDATE elrio_tasks
                     SET state = 'claimed', worker = $2, lease_expires = now() + make_interval(secs => $3),
                         claims = claims + 1, updated_at = now()
                     WHERE id = (
                       SELECT id FROM elrio_tasks
                       WHERE id = $1
                         AND (state = 'queued' OR (state = 'claimed' AND $5::bool AND lease_expires < now() AND claims < $4))
                       FOR UPDATE SKIP LOCKED)
                     RETURNING id, spec, claims, handbacks, attempt),
                     -- A machine before this one left readings: one of 0 ms,
                     -- numbered just before this try's own, says that time
                     -- and memory start again.
                     again AS (
                     INSERT INTO elrio_readings (attempt, run_id, seq, ts_ms, reading, cpus, memory_mb)
                     SELECT r.attempt, r.run_id, (c.claims - 1) * $6::int,
                            (EXTRACT(EPOCH FROM now()) * 1000)::bigint,
                            '{\"elapsed_ms\": 0}'::jsonb, r.cpus, r.memory_mb
                     FROM c CROSS JOIN LATERAL (
                       SELECT * FROM elrio_readings WHERE attempt = c.attempt
                       ORDER BY seq DESC LIMIT 1) r
                     ON CONFLICT DO NOTHING)
                     SELECT id, spec, claims, handbacks FROM c",
                    &[&id, &worker, &lease.as_secs_f64(), &max, &lapse, &TRY_ROWS],
                )
                .await;
            let rows = match claimed {
                // It may be ours all the same: then we run it, rather than
                // leave it until the lease runs out.
                Err(DbError::Unsure) => {
                    client
                        .query(
                            "SELECT id, spec, claims, handbacks FROM elrio_tasks
                             WHERE id = $1 AND worker = $2 AND state = 'claimed'
                               AND lease_expires > now()",
                            &[&id, &worker],
                        )
                        .await
                }
                done => done,
            }
            .map_err(asking)?;
            if let Some(row) = rows.first() {
                let job: Job = match serde_json::from_value(row.get(1)) {
                    Ok(job) => job,
                    Err(e) => {
                        // E.g. queued by an older elrio. Fail it rather than
                        // the worker, or every worker that claims it dies.
                        tracing::warn!(id, error = %e, "unreadable job; failing it");
                        self.complete(
                            id,
                            worker,
                            &AttemptOutcome::Failed {
                                reason: FailureReason::Engine {
                                    message: format!("unreadable job: {e}"),
                                },
                                scratch: None,
                                stderr_tail: None,
                            },
                            None,
                            None,
                        )
                        .await?;
                        continue;
                    }
                };
                let claims: i32 = row.get(2);
                let handbacks: Vec<HandBack> = serde_json::from_value(row.get(3)).map_err(json)?;
                return Ok(Some(Claimed {
                    id: row.get(0),
                    job,
                    claims: u32::try_from(claims).unwrap_or(0),
                    faults: faults(&handbacks),
                }));
            }
        }
        Ok(None)
    }

    /// The runs with unfinished jobs of this version, and what each holds.
    async fn standings(
        &self,
        session: &Session,
        total_cpus: i32,
        total_mem: Option<i64>,
        lapse: bool,
    ) -> Result<Vec<Standing>> {
        let rows = session
            .query(
                &format!(
                    "SELECT t.run_id,
                            COALESCE(sum({}) FILTER (WHERE t.state = 'claimed'
                                AND NOT ($5::bool AND t.lease_expires < now())), 0)::float8,
                            (SELECT EXTRACT(EPOCH FROM max(d.updated_at))::float8 FROM elrio_tasks d
                             WHERE d.run_id = t.run_id AND d.state = 'done')
                     FROM elrio_tasks t
                     WHERE t.queue = $1 AND t.state IN ('queued', 'claimed') AND t.version IN ($2, '')
                     GROUP BY t.run_id",
                    portion(3, 4)
                ),
                &[&self.name, &self.version, &total_cpus, &total_mem, &lapse],
            )
            .await
            .map_err(asking)?;
        Ok(rows
            .iter()
            .map(|r| Standing {
                run: r.get(0),
                held: r.get(1),
                last_end: r.get(2),
            })
            .collect())
    }

    /// The position of the first run with a job that needs a machine of this
    /// size and for which this one has no room yet. Smaller jobs have
    /// machines of their own, and would fill each gap before it. Those of
    /// runs before it, which are below their share, go on getting it here.
    async fn large_waits(
        &self,
        session: &Session,
        worker: &str,
        c: Capacity,
        max: i32,
        lapse: bool,
        runs: &[(Standing, i32)],
    ) -> Result<Option<i32>> {
        if !matches!(c.takes, Takes::WhatFits { smaller: Some(_) }) {
            return Ok(None);
        }
        let int = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let big = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        let rows = session
            .query(
                &format!(
                    "SELECT DISTINCT t.run_id FROM elrio_tasks t
                     WHERE t.queue = $1 AND t.version IN ($7, '')
                       AND (t.state = 'queued' OR (t.state = 'claimed' AND $8::bool AND t.lease_expires < now() AND t.claims < $2))
                       AND NOT ({}) AND {} AND {}
                       AND {}
                       AND {}",
                    fits(3),
                    c.takes.may_run(3),
                    c.takes.needs_this_size(),
                    left_to_others(9, 10),
                    not_held(session)
                ),
                &[
                    &self.name,
                    &max,
                    &int(c.total_cpus),
                    &int(c.free_cpus),
                    &c.total_memory_mb.map(big),
                    &c.free_memory_mb.map(big),
                    &self.version,
                    &lapse,
                    &worker,
                    &self.left_to_others.as_secs_f64(),
                ],
            )
            .await
            .map_err(asking)?;
        let position = |run: &str| {
            let run = runs.iter().find(|(r, _)| r.run == run);
            run.map_or(0, |(_, p)| *p)
        };
        Ok(rows.iter().map(|r| position(r.get(0))).min())
    }

    /// The job this busy worker keeps its free room for, if any: one of a
    /// run below its share that this worker may take (`left_to_others`) but
    /// that does not fit here yet, and never would while
    /// smaller jobs take each gap. The workers with least to finish do it:
    /// one, and one more for every [`ONE_MORE_KEEPS_ROOM`] that a run has
    /// waited with nothing running. Each works this out alone, and agrees
    /// with the others because all count the same CPUs. Meanwhile the room
    /// may go to smaller jobs of the same run: it gets its share that way,
    /// and the large job its place once they are fewer.
    #[allow(clippy::too_many_arguments)]
    async fn kept_for(
        &self,
        session: &Session,
        worker: &str,
        lease: Duration,
        capacity: Capacity,
        delay: Duration,
        max: i32,
        lapse: bool,
        runs: &[(Standing, i32)],
    ) -> Result<Option<Kept>> {
        let below: Vec<&str> = runs
            .iter()
            .filter(|(_, p)| *p != HAS_ITS_SHARE)
            .map(|(r, _)| r.run.as_str())
            .collect();
        // Alone, a run has nobody to wait for.
        if below.is_empty() || runs.len() < 2 {
            return Ok(None);
        }
        let int = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let big = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        let (total_cpus, free_cpus) = (int(capacity.total_cpus), int(capacity.free_cpus));
        let total_mem = capacity.total_memory_mb.map(big);
        let free_mem = capacity.free_memory_mb.map(big);
        let rows = session
            .query(
                &format!(
                    "SELECT DISTINCT ON (t.run_id) t.run_id, t.id,
                            EXTRACT(EPOCH FROM now() - min(t.created_at) OVER (PARTITION BY t.run_id))::float8,
                            EXTRACT(EPOCH FROM now())::float8, t.cpus, t.memory_mb
                     FROM elrio_tasks t
                     WHERE t.queue = $1 AND t.run_id = ANY($9::text[]) AND t.version IN ($7, '')
                       AND (t.state = 'queued' OR (t.state = 'claimed' AND $8::bool AND t.lease_expires < now() AND t.claims < $2))
                       AND t.created_at <= now() - make_interval(secs => $10)
                       AND NOT ({}) AND {}
                       AND {}
                       AND {}
                     ORDER BY t.run_id, t.id",
                    fits(3),
                    capacity.takes.may_run(3),
                    left_to_others(11, 12),
                    not_held(session)
                ),
                &[
                    &self.name,
                    &max,
                    &total_cpus,
                    &free_cpus,
                    &total_mem,
                    &free_mem,
                    &self.version,
                    &lapse,
                    &below,
                    &delay.as_secs_f64(),
                    &worker,
                    &self.left_to_others.as_secs_f64(),
                ],
            )
            .await
            .map_err(asking)?;
        let mut waiting: Vec<(Kept, f64)> = Vec::new();
        for row in &rows {
            let run: String = row.get(0);
            let (waited, now): (f64, f64) = (row.get(2), row.get(3));
            let Some((standing, position)) = runs.iter().find(|(r, _)| r.run == run) else {
                continue;
            };
            let waited = match standing {
                s if s.held > 0.0 => 0.0,
                s => s.last_end.map_or(waited, |end| waited.min(now - end)),
            };
            waiting.push((
                Kept {
                    run,
                    position: *position,
                    job: row.get(1),
                    asks: (row.get(4), row.get(5)),
                },
                waited,
            ));
        }
        if waiting.is_empty() {
            return Ok(None);
        }
        // The workers that have less to finish than this one, and the most that
        // each takes. One that is leaving has signed off, so nobody waits for
        // it.
        let rows = session
            .query(
                "WITH load AS (
                   SELECT t.worker, sum(t.cpus) AS cpus FROM elrio_tasks t
                   WHERE t.queue = $1 AND t.state = 'claimed' AND t.version IN ($2, '')
                     AND NOT ($3::bool AND t.lease_expires < now())
                   GROUP BY t.worker),
                 mine AS (SELECT COALESCE((SELECT cpus FROM load WHERE worker = $4), 0) AS cpus)
                 SELECT w.cpus, w.memory_mb FROM load
                 JOIN elrio_workers w ON w.queue = $1 AND w.worker = load.worker
                                     AND w.last_seen > now() - make_interval(secs => $5)
                 CROSS JOIN mine
                 WHERE load.worker <> $4 AND (load.cpus, load.worker) < (mine.cpus, $4)",
                &[
                    &self.name,
                    &self.version,
                    &lapse,
                    &worker,
                    &(lease * 3).as_secs_f64(),
                ],
            )
            .await
            .map_err(asking)?;
        let most: Vec<(Option<i32>, Option<i64>)> =
            rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        // Only those that could take the job themselves are ahead.
        #[allow(clippy::cast_precision_loss)]
        let ahead = |(cpus, memory_mb): (i32, i64)| {
            most.iter()
                .filter(|m| m.0.is_none_or(|c| cpus <= c) && m.1.is_none_or(|t| memory_mb <= t))
                .count() as f64
        };
        waiting.sort_by_key(|(k, _)| (k.position, k.job));
        Ok(waiting
            .into_iter()
            .find(|(kept, waited)| {
                ahead(kept.asks) < 1.0 + (waited / ONE_MORE_KEEPS_ROOM.as_secs_f64()).floor()
            })
            .map(|(kept, _)| kept))
    }

    /// What the unfinished jobs of every run in this queue that this version's
    /// workers must run ask for; not those of lost runs.
    async fn outstanding(&self) -> Result<Vec<Asked>> {
        let settled = self.client.reachable_for() > crate::run::RUN_LOST_AFTER;
        let rows = self
            .client
            .query(
                "SELECT t.cpus, t.memory_mb, count(*) FILTER (WHERE t.state = 'queued'),
                        count(*) FILTER (WHERE t.state = 'claimed')
                 FROM elrio_tasks t
                 WHERE t.queue = $1 AND t.state IN ('queued', 'claimed') AND t.version = $2
                   AND NOT ($3::bool AND EXISTS (
                     SELECT 1 FROM elrio_runs r WHERE r.run_id = t.run_id
                     AND r.last_seen < now() - make_interval(secs => $4)))
                 GROUP BY t.cpus, t.memory_mb ORDER BY t.cpus, t.memory_mb",
                &[
                    &self.name,
                    &self.version,
                    &settled,
                    &crate::run::RUN_LOST_AFTER.as_secs_f64(),
                ],
            )
            .await
            .map_err(pg)?;
        Ok(rows
            .iter()
            .map(|r| Asked {
                cpus: u32::try_from(r.get::<_, i32>(0)).unwrap_or(0),
                memory_mb: u64::try_from(r.get::<_, i64>(1)).unwrap_or(0),
                queued: u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
                running: u64::try_from(r.get::<_, i64>(3)).unwrap_or(0),
            })
            .collect())
    }

    /// Cancels jobs nobody is waiting for: those of runs whose orchestrator
    /// is gone and that nobody takes over any more (ARCHITECTURE.md §14.3).
    /// Jobs already running are left to finish. Nobody is lost until the
    /// database has been within reach for long enough to hear from them.
    async fn cancel_orphans(&self, session: &Session, lapse: bool) -> Result<()> {
        if session.reachable_for() <= crate::run::RUN_LOST_AFTER {
            return Ok(());
        }
        let cancelled = serde_json::to_value(AttemptOutcome::Cancelled).map_err(json)?;
        session
            .execute(
                "UPDATE elrio_tasks t SET state = 'done', result = $3, updated_at = now()
                 WHERE t.queue = $1
                   AND (t.state = 'queued' OR (t.state = 'claimed' AND $4::bool AND t.lease_expires < now()))
                   AND EXISTS (SELECT 1 FROM elrio_runs r WHERE r.run_id = t.run_id
                               AND r.last_seen < now() - make_interval(secs => $2)
                               AND (r.ended_at IS NOT NULL
                                    OR r.last_seen < now() - make_interval(secs => r.held_for_s)))",
                &[
                    &self.name,
                    &crate::run::RUN_LOST_AFTER.as_secs_f64(),
                    &cancelled,
                    &lapse,
                ],
            )
            .await
            .map_err(asking)?;
        Ok(())
    }

    /// Fails tasks whose workers were lost `max` times, whether their last
    /// lease expired or their last worker handed them back (`release`).
    async fn fail_lost(&self, session: &Session, max: i32, lapse: bool) -> Result<()> {
        let rows = session
            .query(
                "SELECT id, claims, handbacks FROM elrio_tasks
                 WHERE queue = $1 AND claims >= $2
                   AND ((state = 'claimed' AND $3::bool AND lease_expires < now()) OR state = 'queued')",
                &[&self.name, &max, &lapse],
            )
            .await
            .map_err(asking)?;
        for row in rows {
            let (id, claims): (i64, i32) = (row.get(0), row.get(1));
            let claims = u32::try_from(claims).unwrap_or(0);
            let handbacks: Vec<HandBack> = serde_json::from_value(row.get(2)).map_err(json)?;
            // Reclaimed only if every machine it lost was taken back with
            // notice (ARCHITECTURE.md §14.3).
            let reclaimed = handbacks.iter().filter(|h| h.notice.is_some()).count();
            let all = |n: usize| claims > 0 && usize::try_from(claims).is_ok_and(|c| n >= c);
            let fault = handbacks.last().and_then(|h| h.fault.clone());
            let reason = match fault {
                _ if all(reclaimed) => FailureReason::MachineReclaimed { times: claims },
                // The last machine said what went wrong, rather than going
                // quiet.
                Some(fault) if all(handbacks.len()) => FailureReason::MachineFault {
                    times: faults(&handbacks),
                    fault,
                },
                _ => FailureReason::WorkerLost { claims },
            };
            let outcome = AttemptOutcome::Failed {
                reason,
                scratch: None,
                stderr_tail: None,
            };
            let result = serde_json::to_value(&outcome).map_err(json)?;
            session
                .execute(
                    "UPDATE elrio_tasks SET state = 'done', result = $2, updated_at = now()
                     WHERE id = $1 AND ((state = 'claimed' AND $3::bool AND lease_expires < now()) OR state = 'queued')",
                    &[&id, &result, &lapse],
                )
                .await
                .map_err(asking)?;
        }
        Ok(())
    }

    /// Extends the lease, and stores the attempt's latest reading if given.
    pub async fn heartbeat(
        &self,
        id: i64,
        worker: &str,
        lease: Duration,
        usage: Option<&Usage>,
    ) -> Result<Heartbeat> {
        let usage = usage.map(serde_json::to_value).transpose().map_err(json)?;
        let row = self
            .client
            .query_opt(
                "UPDATE elrio_tasks SET lease_expires = now() + make_interval(secs => $3), updated_at = now(),
                        usage = COALESCE($4, usage)
                 WHERE id = $1 AND worker = $2 AND state = 'claimed'
                 RETURNING cancel_requested",
                &[&id, &worker, &lease.as_secs_f64(), &usage],
            )
            .await
            .map_err(pg)?;
        Ok(match row {
            Some(r) => Heartbeat::Held {
                cancel_requested: r.get(0),
            },
            None => Heartbeat::Lost,
        })
    }

    /// Hands a claimed job back to the queue unfinished, for another worker
    /// (this one is shutting down, or met `fault`), and records the hand-back
    /// with the cloud's notice, the fault and the attempt's last reading
    /// (`usage`, or else its latest heartbeat's). The claim still counts towards `max_claims`, so
    /// a job that keeps getting killed eventually fails. One that was
    /// cancelled meanwhile ends as cancelled instead: nobody waits for it.
    pub async fn release(
        &self,
        id: i64,
        worker: &str,
        notice: Option<&ReclaimNotice>,
        fault: Option<&MachineFault>,
        usage: Option<&Usage>,
    ) -> Result<bool> {
        let cancelled = serde_json::to_value(AttemptOutcome::Cancelled).map_err(json)?;
        let fault = fault.map(serde_json::to_value).transpose().map_err(json)?;
        let notice = notice.map(serde_json::to_value).transpose().map_err(json)?;
        let usage = usage.map(serde_json::to_value).transpose().map_err(json)?;
        let n = self
            .client
            .execute(
                "UPDATE elrio_tasks SET state = CASE WHEN cancel_requested THEN 'done' ELSE 'queued' END,
                        result = CASE WHEN cancel_requested THEN $6::jsonb END,
                        worker = NULL, lease_expires = NULL, updated_at = now(),
                        handbacks = handbacks || jsonb_build_array(jsonb_build_object(
                            'worker', $2::text, 'notice', $3::jsonb, 'usage', COALESCE($4::jsonb, usage),
                            'fault', $5::jsonb))
                 WHERE id = $1 AND worker = $2 AND state = 'claimed'",
                &[&id, &worker, &notice, &usage, &fault, &cancelled],
            )
            .await
            .map_err(pg)?;
        Ok(n == 1)
    }

    /// Records the outcome. Returns false if this worker no longer held the
    /// task (its result is discarded; any commit it made still stands).
    /// Records a finished attempt, with its usage and saved logs if its
    /// command ran.
    pub async fn complete(
        &self,
        id: i64,
        worker: &str,
        outcome: &AttemptOutcome,
        usage: Option<&Usage>,
        logs: Option<&AttemptLogs>,
    ) -> Result<bool> {
        let result = serde_json::to_value(outcome).map_err(json)?;
        let usage = usage.map(serde_json::to_value).transpose().map_err(json)?;
        let logs = logs.map(serde_json::to_value).transpose().map_err(json)?;
        let n = self
            .client
            .execute(
                "UPDATE elrio_tasks SET state = 'done', result = $3, usage = COALESCE($4, usage),
                        logs = $5, lease_expires = NULL, updated_at = now()
                 WHERE id = $1 AND worker = $2 AND state = 'claimed'",
                &[&id, &worker, &result, &usage, &logs],
            )
            .await
            .map_err(pg)?;
        if n == 1 {
            return Ok(true);
        }
        // Recorded already, if the database restarted as it was.
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_tasks
                 WHERE id = $1 AND worker = $2 AND state = 'done' AND result = $3)",
                &[&id, &worker, &result],
            )
            .await
            .map_err(pg)?;
        Ok(row.get(0))
    }

    /// Outcomes of the given attempts that have finished, with their usage:
    /// final, or a lost worker's last heartbeat reading.
    pub async fn results(
        &self,
        attempts: &[AttemptId],
    ) -> Result<Vec<(AttemptId, AttemptOutcome, Option<Usage>)>> {
        Ok(self
            .finished(attempts)
            .await?
            .into_iter()
            .map(|(a, f)| (a, f.outcome, f.usage))
            .collect())
    }

    /// Like [`Self::results`], with where each attempt's logs were saved.
    pub async fn finished(&self, attempts: &[AttemptId]) -> Result<Vec<(AttemptId, Attempted)>> {
        let ids: Vec<String> = attempts.iter().map(ToString::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT attempt, result, usage, logs, handbacks FROM elrio_tasks WHERE state = 'done' AND attempt = ANY($1)",
                &[&ids],
            )
            .await
            .map_err(pg)?;
        rows.into_iter()
            .map(|r| {
                let attempt: String = r.get(0);
                let attempt = attempt
                    .parse()
                    .map_err(|_| EngineError::Queue(format!("bad attempt id {attempt}")))?;
                Ok((
                    attempt,
                    Attempted {
                        outcome: serde_json::from_value(r.get(1)).map_err(json)?,
                        usage: opt_json(r.get(2))?,
                        logs: opt_json(r.get(3))?,
                        handbacks: serde_json::from_value(r.get(4)).map_err(json)?,
                    },
                ))
            })
            .collect()
    }

    /// Cancels one attempt: queued ones finish as cancelled at once; running
    /// ones are asked to stop at their next heartbeat.
    pub async fn cancel_attempt(&self, attempt: AttemptId) -> Result<()> {
        self.cancel_where("attempt = $1", &attempt.to_string(), None)
            .await
    }

    /// Cancels every unfinished attempt of a run.
    pub async fn cancel_run(&self, run: RunId) -> Result<()> {
        self.cancel_where("run_id = $1", &run.to_string(), None)
            .await
    }

    /// Cancels what matches `cond`, as the orchestrator with this number for
    /// this run, if any: one that was replaced cancels nothing.
    async fn cancel_where(
        &self,
        cond: &str,
        value: &str,
        charge: Option<(RunId, i64)>,
    ) -> Result<()> {
        let run = charge.map(|(r, _)| r.to_string());
        let token = charge.map(|(_, t)| t);
        let cancelled = serde_json::to_value(AttemptOutcome::Cancelled).map_err(json)?;
        // One statement, so that a job being handed back at this moment is
        // either still claimed or queued already, never missed.
        self.client
            .execute(
                &format!(
                    "UPDATE elrio_tasks
                     SET cancel_requested = TRUE,
                         result = CASE WHEN state = 'queued' THEN $2 ELSE result END,
                         updated_at = CASE WHEN state = 'queued' THEN now() ELSE updated_at END,
                         state = CASE WHEN state = 'queued' THEN 'done' ELSE state END
                     FROM (SELECT elrio_in_charge($3::text, $4::bigint) AS ours) c
                     WHERE c.ours AND {cond} AND state IN ('queued', 'claimed')"
                ),
                &[&value, &cancelled, &run, &token],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// `(state, claims, worker)` of an attempt, for tests and diagnostics.
    pub async fn attempt_state(
        &self,
        attempt: AttemptId,
    ) -> Result<Option<(String, u32, Option<String>)>> {
        let row = self
            .client
            .query_opt(
                "SELECT state, claims, worker FROM elrio_tasks WHERE attempt = $1",
                &[&attempt.to_string()],
            )
            .await
            .map_err(pg)?;
        Ok(row.map(|r| {
            let claims: i32 = r.get(1);
            (r.get(0), u32::try_from(claims).unwrap_or(0), r.get(2))
        }))
    }

    /// What the attempt has used: its latest heartbeat's reading while it
    /// runs, then its final usage.
    pub async fn usage(&self, attempt: AttemptId) -> Result<Option<Usage>> {
        let row = self
            .client
            .query_opt(
                "SELECT usage FROM elrio_tasks WHERE attempt = $1",
                &[&attempt.to_string()],
            )
            .await
            .map_err(pg)?;
        let usage: Option<serde_json::Value> = row.and_then(|r| r.get(0));
        usage.map(serde_json::from_value).transpose().map_err(json)
    }

    /// The input copies of a run that are queued or being made, by input:
    /// the newest of each.
    pub(crate) async fn copies_under_way(
        &self,
        run: RunId,
    ) -> Result<std::collections::BTreeMap<core_types::SourceId, AttemptId>> {
        let rows = self
            .client
            .query(
                "SELECT spec FROM elrio_tasks
                 WHERE run_id = $1 AND step LIKE 'source:%' AND state IN ('queued', 'claimed')
                   AND NOT cancel_requested
                 ORDER BY id",
                &[&run.to_string()],
            )
            .await
            .map_err(pg)?;
        let mut out = std::collections::BTreeMap::new();
        for r in rows {
            if let Job::Ingest(i) = serde_json::from_value(r.get(0)).map_err(json)? {
                out.insert(i.source, i.attempt);
            }
        }
        Ok(out)
    }

    /// Attempts of a step in a run, oldest first.
    pub async fn attempts_for(&self, run: RunId, step: &str) -> Result<Vec<AttemptId>> {
        let rows = self
            .client
            .query(
                "SELECT attempt FROM elrio_tasks WHERE run_id = $1 AND step = $2 ORDER BY id",
                &[&run.to_string(), &step],
            )
            .await
            .map_err(pg)?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<_, String>(0).parse().ok())
            .collect())
    }
}

/// How many of these hand-backs were for a fault of the machine.
fn faults(handbacks: &[HandBack]) -> u32 {
    let n = handbacks.iter().filter(|h| h.fault.is_some()).count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn opt_json<T: serde::de::DeserializeOwned>(v: Option<serde_json::Value>) -> Result<Option<T>> {
    v.map(serde_json::from_value).transpose().map_err(json)
}

/// Unfinished jobs that all ask for the same, as the worker pool is told of
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Asked {
    pub cpus: u32,
    pub memory_mb: u64,
    /// How many wait for a worker, and how many have one.
    pub queued: u64,
    pub running: u64,
}

impl Asked {
    pub fn jobs(&self) -> u64 {
        self.queued + self.running
    }

    /// The CPUs that all of them ask for together.
    pub fn all_cpus(&self) -> u64 {
        u64::from(self.cpus) * self.jobs()
    }

    /// And the memory.
    pub fn all_memory_mb(&self) -> u64 {
        self.memory_mb.saturating_mul(self.jobs())
    }
}

/// `all`, with at least the jobs that this process waits for itself, by what
/// each asks for: some may not be queued yet.
fn with_own(mut all: Vec<Asked>, own: impl Iterator<Item = (u32, u64)>) -> Vec<Asked> {
    let mut mine: BTreeMap<(u32, u64), u64> = BTreeMap::new();
    for asks in own {
        *mine.entry(asks).or_default() += 1;
    }
    for ((cpus, memory_mb), jobs) in mine {
        match all
            .iter_mut()
            .find(|a| (a.cpus, a.memory_mb) == (cpus, memory_mb))
        {
            Some(a) => a.queued += jobs.saturating_sub(a.jobs()),
            None => all.push(Asked {
                cpus,
                memory_mb,
                queued: jobs,
                running: 0,
            }),
        }
    }
    all
}

/// Each outstanding job's result channel and the CPUs and MB it asks for.
type Finished = Attempted;
type Waiters = Mutex<HashMap<AttemptId, (oneshot::Sender<Finished>, (u32, u64))>>;

/// A command run while work is waiting, so a worker pool can grow to meet it
/// (e.g. by raising an autoscaling group's desired capacity). It gets
/// `ELRIO_OUTSTANDING`, the number of jobs queued or running for every run of
/// this version in the queue, `ELRIO_OUTSTANDING_CPUS`, the CPUs they request,
/// `ELRIO_OUTSTANDING_STEPS`, what they request as JSON (a list of [`Asked`]),
/// and `ELRIO_VERSION`, the elrio version that must run them. It runs again
/// whenever this dispatcher's own job count grows, and every `every` while any work
/// is outstanding (workers may have left while idle), so it must be
/// idempotent and must never shrink the pool: running workers leave on their
/// own when idle.
#[derive(Debug, Clone)]
pub struct ScaleHook {
    pub command: String,
    pub every: Duration,
    /// Called with how the command ended and when it started, each time it
    /// fails. It must not block.
    pub on_failure: Option<fn(std::process::ExitStatus, std::time::SystemTime)>,
}

/// When to run the [`ScaleHook`] next.
#[derive(Debug)]
struct Scaler {
    hook: ScaleHook,
    last: Option<(std::time::Instant, usize)>,
    child: Option<(tokio::process::Child, std::time::SystemTime)>,
    /// The version of this dispatcher's jobs, so the pool starts workers of
    /// that version.
    version: String,
}

impl Scaler {
    /// Whether to run the hook now, with `own` jobs of this dispatcher
    /// outstanding.
    fn due(&mut self, own: usize) -> bool {
        if own == 0 {
            return false;
        }
        if let Some((child, started)) = &mut self.child {
            match child.try_wait() {
                Ok(None) => return false, // still running
                Ok(Some(status)) if !status.success() => {
                    tracing::warn!(command = %self.hook.command, %status, "scale hook failed");
                    if let Some(tell) = self.hook.on_failure {
                        tell(status, *started);
                    }
                }
                _ => {}
            }
            self.child = None;
        }
        match self.last {
            None => true,
            Some((at, n)) => own > n || at.elapsed() >= self.hook.every,
        }
    }

    /// Runs the hook for the jobs of all runs.
    fn run(&mut self, own: usize, all: &[Asked]) {
        let jobs: u64 = all.iter().map(Asked::jobs).sum();
        let cpus: u64 = all.iter().map(Asked::all_cpus).sum();
        let steps = serde_json::to_string(all).unwrap_or_default();
        self.last = Some((std::time::Instant::now(), own));
        let started = std::time::SystemTime::now();
        // stdout is the run's report; the hook's output goes to stderr.
        match tokio::process::Command::new("sh")
            .arg("-c")
            .arg(&self.hook.command)
            .env("ELRIO_OUTSTANDING", jobs.to_string())
            .env("ELRIO_OUTSTANDING_CPUS", cpus.to_string())
            .env("ELRIO_OUTSTANDING_STEPS", steps)
            .env("ELRIO_VERSION", &self.version)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(false)
            .spawn()
        {
            Ok(child) => self.child = Some((child, started)),
            Err(e) => {
                tracing::warn!(command = %self.hook.command, error = %e, "scale hook did not start")
            }
        }
    }
}

/// Dispatches attempts through a [`PgQueue`]. One background poller per
/// dispatcher collects finished outcomes and hands them to their waiters.
#[derive(Debug)]
pub struct QueueDispatcher {
    queue: Arc<PgQueue>,
    waiters: Arc<Waiters>,
}

impl QueueDispatcher {
    pub fn new(queue: Arc<PgQueue>, poll: Duration) -> Arc<Self> {
        Self::with_scaling(queue, poll, None)
    }

    /// Like [`Self::new`], running `scale` while work is outstanding.
    pub fn with_scaling(
        queue: Arc<PgQueue>,
        poll: Duration,
        scale: Option<ScaleHook>,
    ) -> Arc<Self> {
        let version = queue.version().to_owned();
        // For as long as it takes: a run whose results stopped coming would
        // hang without a word.
        let polled = queue.patient(CancellationToken::new());
        let this = Arc::new(Self {
            queue,
            waiters: Arc::default(),
        });
        let weak: Weak<Self> = Arc::downgrade(&this);
        let mut scaler = scale.map(|hook| Scaler {
            hook,
            last: None,
            child: None,
            version,
        });
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(poll).await;
                let Some(this) = weak.upgrade() else { return };
                let (pending, own): (Vec<AttemptId>, Vec<(u32, u64)>) = match this.waiters.lock() {
                    Ok(w) => (
                        w.keys().copied().collect(),
                        w.values().map(|(_, asks)| *asks).collect(),
                    ),
                    Err(_) => return,
                };
                if pending.is_empty() {
                    continue;
                }
                match polled.finished(&pending).await {
                    Ok(done) => {
                        // Only once the database has answered: machines
                        // started without it would have nothing to do.
                        if let Some(s) = &mut scaler
                            && s.due(pending.len())
                        {
                            match polled.outstanding().await {
                                Ok(all) => {
                                    s.run(pending.len(), &with_own(all, own.into_iter()));
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e, "counting the waiting steps failed");
                                }
                            }
                        }
                        if let Ok(mut w) = this.waiters.lock() {
                            for (attempt, finished) in done {
                                if let Some((tx, _)) = w.remove(&attempt) {
                                    let _ = tx.send(finished);
                                }
                            }
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "polling queue results failed"),
                }
            }
        });
        this
    }
}

#[async_trait::async_trait]
impl Dispatcher for QueueDispatcher {
    async fn dispatch(
        &self,
        job: Job,
        token: Option<i64>,
        cancel: CancellationToken,
    ) -> Result<Finished> {
        let attempt = job.attempt();
        let charge = token.map(|t| (job.run_id(), t));
        let (tx, mut rx) = oneshot::channel();
        self.waiters
            .lock()
            .map_err(|_| EngineError::Queue("waiters poisoned".into()))?
            .insert(attempt, (tx, job.needs()));
        let queue = self.queue.patient(cancel.clone());
        if let Err(e) = queue.enqueue_as(token, &job).await {
            if let Ok(mut w) = self.waiters.lock() {
                w.remove(&attempt);
            }
            return Err(e);
        }
        tokio::select! {
            outcome = &mut rx => outcome.map_err(|_| EngineError::Queue("result poller stopped".into())),
            () = cancel.cancelled() => {
                queue
                    .cancel_where("attempt = $1", &attempt.to_string(), charge)
                    .await?;
                rx.await.map_err(|_| EngineError::Queue("result poller stopped".into()))
            }
        }
    }

    async fn give_up(&self, run: RunId, token: Option<i64>) -> Result<()> {
        let charge = token.map(|t| (run, t));
        self.queue
            .cancel_where("run_id = $1", &run.to_string(), charge)
            .await
    }

    fn queue(&self) -> Option<&PgQueue> {
        Some(&self.queue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standing(run: &str, held: f64, last_end: Option<f64>) -> Standing {
        Standing {
            run: run.into(),
            held,
            last_end,
        }
    }

    #[test]
    fn runs_below_their_share_go_first_and_equals_go_together() {
        let placed = turns(vec![
            standing("most", 7.0, Some(9.0)),
            standing("ended last", 0.0, Some(5.0)),
            standing("new", 0.0, None),
            standing("has its share", 1.5, None),
            standing("ended first", 0.0, Some(4.0)),
            standing("a little", 0.5, None),
            standing("new too", 0.0, None),
        ]);
        let order: Vec<(&str, i32)> = placed.iter().map(|(r, p)| (r.run.as_str(), *p)).collect();
        assert_eq!(
            order,
            [
                ("new", 0),
                ("new too", 0),
                ("ended first", 2),
                ("ended last", 3),
                ("a little", 4),
                ("has its share", HAS_ITS_SHARE),
                ("most", HAS_ITS_SHARE),
            ]
        );
    }

    #[test]
    fn a_run_alone_has_its_share_once_it_runs() {
        assert_eq!(turns(vec![standing("r", 0.1, None)])[0].1, HAS_ITS_SHARE);
        assert_eq!(turns(vec![standing("r", 0.0, None)])[0].1, 0);
    }
}
