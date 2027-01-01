//! Carrying on a run whose orchestrator went silent (ARCHITECTURE.md §14.8):
//! who is in charge of a run, and where it stood, worked out from its
//! history and the queue.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use core_types::event::{Event, FailureReason, LoggedEvent, SourceFailure};
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::plan::Lockfile;
use core_types::project::{AnalysisNumber, ProjectKey};
use core_types::reuse::{Actor, ReusePlan};
use core_types::{Digest, SourceId, StepId};
use serde::{Deserialize, Serialize};

use crate::eventlog::{EventLog, EventLogError, Silent, is_replaced, now_ms};
use crate::run::{Engine, EngineError, Result, RunReport, Start, host_name};
use crate::session::DbError;
use crate::task::{TaskState, apply, event_step};

/// How long a run waits to be taken over, unless told otherwise, before it
/// is recorded as lost. A takeover starts machines, so a server that was off
/// for a month must not carry on all it was doing then.
pub const HELD_FOR: Duration = Duration::from_secs(60 * 60);

/// A run whose silence ends its wait, or has it taken over, must have been
/// silent for this long while this process looked. On a laptop that was
/// asleep, everyone has been silent, and most are about to speak.
pub const WATCHED_FOR: Duration = Duration::from_secs(20);

/// A run that keeps ending its orchestrator, as by filling the machine's
/// memory, is not taken over forever: after this many times in a row it
/// waits for a person, and then is lost.
const TAKEOVERS_IN_A_ROW: i64 = 5;

/// What a takeover needs to know of a run that its history does not hold
/// until later, or at all. Kept in the run's row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub(crate) lock: Lockfile,
    pub(crate) project: Option<ProjectKey>,
    pub(crate) analysis: Option<AnalysisNumber>,
    pub(crate) title: Option<String>,
    pub(crate) started_by: Option<Actor>,
}

impl Kept {
    pub(crate) fn new(lock: &Lockfile, start: &Start) -> Self {
        Self {
            lock: lock.clone(),
            project: start.project.clone(),
            analysis: start.analysis,
            title: start.title.clone(),
            started_by: start.started_by.clone(),
        }
    }
}

/// An attempt or step that was under way at a takeover, with what the
/// history already holds of it, so that nothing is recorded twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnderWay {
    pub(crate) task_hash: Digest,
    /// The attempt that started, if one did.
    pub(crate) attempt: Option<AttemptId>,
    pub(crate) handbacks: usize,
    pub(crate) logged: bool,
    pub(crate) measured: bool,
    pub(crate) succeeded: bool,
}

impl UnderWay {
    /// Nothing but its fingerprint is in the history.
    pub(crate) fn new(task_hash: Digest) -> Self {
        Self {
            task_hash,
            attempt: None,
            handbacks: 0,
            logged: false,
            measured: false,
            succeeded: false,
        }
    }
}

/// A step that had ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub(crate) task_hash: Option<Digest>,
    pub(crate) state: TaskState,
    pub(crate) decision: Option<String>,
    pub(crate) failure: Option<FailureReason>,
}

/// Where a run stood.
#[derive(Debug, Default)]
pub(crate) struct Stood {
    pub(crate) sources: BTreeMap<SourceId, (Digest, u64)>,
    pub(crate) failed_inputs: BTreeMap<SourceId, SourceFailure>,
    /// The steps that had ended, in that order.
    pub(crate) ended: Vec<(StepId, Ended)>,
    pub(crate) under_way: BTreeMap<StepId, UnderWay>,
    /// The steps whose tables the history says were planned from.
    pub(crate) planned: BTreeSet<StepId>,
    /// Input copies that are on the queue.
    pub(crate) copies: BTreeMap<SourceId, AttemptId>,
}

impl Stood {
    /// Replays a run's history.
    pub(crate) fn read(events: &[LoggedEvent]) -> Result<Self> {
        let mut out = Self::default();
        let mut states: BTreeMap<StepId, TaskState> = BTreeMap::new();
        for e in events {
            match &e.event {
                Event::SourceMirrored {
                    source,
                    digest,
                    size,
                    ..
                } => {
                    out.sources.insert(source.clone(), (*digest, *size));
                }
                Event::SourceFailed { source, cause, .. } => {
                    out.failed_inputs.insert(source.clone(), cause.clone());
                }
                Event::StepsPlanned { step, .. } => {
                    out.planned.insert(step.clone());
                }
                Event::TaskHandedBack { step, .. } => out.of(step, |u| u.handbacks += 1),
                Event::AttemptLogged { step, .. } => out.of(step, |u| u.logged = true),
                Event::AttemptMeasured { step, .. } => out.of(step, |u| u.measured = true),
                _ => {}
            }
            let Some(step) = event_step(&e.event) else {
                continue;
            };
            let before = states.get(step).unwrap_or(&TaskState::Pending);
            let state = apply(before, &e.event)
                .map_err(|source| EngineError::InconsistentLog { seq: e.seq, source })?;
            states.insert(step.clone(), state.clone());
            if let Event::DecisionRecorded { value, .. } = &e.event {
                if let Some((_, ended)) = out.ended.iter_mut().rfind(|(s, _)| s == step) {
                    ended.decision = Some(value.clone());
                }
                continue;
            }
            match &state {
                TaskState::Pending => {}
                TaskState::Ready { task_hash } => {
                    out.under_way
                        .insert(step.clone(), UnderWay::new(*task_hash));
                }
                TaskState::Running { attempt, .. } => {
                    let attempt = *attempt;
                    out.of(step, |u| u.attempt = Some(attempt));
                }
                TaskState::Succeeded { .. } => out.of(step, |u| u.succeeded = true),
                _ => {
                    let before = out.under_way.remove(step);
                    let failure = match &e.event {
                        Event::TaskFailed { reason, .. } => Some(reason.clone()),
                        _ => None,
                    };
                    let ended = Ended {
                        task_hash: before.map(|u| u.task_hash),
                        state,
                        decision: None,
                        failure,
                    };
                    out.ended.push((step.clone(), ended));
                }
            }
        }
        Ok(out)
    }

    fn of(&mut self, step: &StepId, change: impl FnOnce(&mut UnderWay)) {
        if let Some(u) = self.under_way.get_mut(step) {
            change(u);
        }
    }
}

/// A run to take over, as its row had it.
struct Row {
    host: String,
    token: i64,
    last_seen_ms: i64,
    held_for_s: i64,
    engine_version: String,
    kept: Kept,
}

fn db(e: DbError) -> EventLogError {
    match is_replaced(&e) {
        true => EventLogError::Replaced,
        false => EventLogError::Database(e.to_string()),
    }
}

impl EventLog {
    /// Records that this orchestrator is about to start `run`, with the
    /// number 1, and what another one needs to take it over: the queue its
    /// steps go to, and for how long it waits. `None` if nobody may.
    pub(crate) async fn begin_run(
        &self,
        run: RunId,
        host: &str,
        held: Option<(&str, Duration, &Kept)>,
    ) -> Result<(), EventLogError> {
        let queue = held.map(|(q, _, _)| q);
        let held_for = held.map_or(0, |(_, d, _)| {
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
        });
        let kept = held.map(|(_, _, k)| serde_json::to_value(k)).transpose()?;
        self.client()
            .execute(
                "INSERT INTO elrio_runs (run_id, host, last_seen, token, queue, engine_version, held_for_s, launch)
                 VALUES ($1, $2, now(), 1, $3, $4, $5, $6)
                 ON CONFLICT (run_id) DO UPDATE SET last_seen = now()",
                &[
                    &run.to_string(),
                    &host,
                    &queue,
                    &core_types::VERSION,
                    &held_for,
                    &kept,
                ],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The queue that a run's steps go to, if another orchestrator may take
    /// the run over.
    pub async fn queue_of(&self, run: RunId) -> Result<Option<String>, EventLogError> {
        let sql = "SELECT queue FROM elrio_runs WHERE run_id = $1";
        let row = self.client().query_opt(sql, &[&run.to_string()]).await;
        Ok(row.map_err(db)?.and_then(|r| r.get(0)))
    }

    /// Says that nobody is to carry this run on: whoever runs it told it to
    /// stop.
    pub(crate) async fn let_go(&self, run: RunId) -> Result<(), EventLogError> {
        self.client()
            .execute(
                "UPDATE elrio_runs SET held_for_s = 0 WHERE run_id = $1 AND token = $2",
                &[&run.to_string(), &self.token(run)],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Records a silent run as lost, unless its orchestrator or another one
    /// was heard from since `seen` was read. If it waited to be taken over,
    /// nobody can any more, and its orchestrator, should it come back, is
    /// refused like one that was replaced. Returns whether it did.
    pub async fn lose(&self, seen: &Silent) -> Result<bool, EventLogError> {
        let event = Event::RunLost {
            host: seen.host.clone(),
            last_seen_ms: seen.last_seen_ms,
        };
        let change = "UPDATE elrio_runs
             SET token = CASE WHEN held_for_s > 0 THEN token + 1 ELSE token END, ended_at = now()
             WHERE run_id = $1 AND ended_at IS NULL
               AND (extract(epoch FROM last_seen) * 1000)::bigint = $5
             RETURNING token";
        self.change_hands(change, seen.run, &event, seen.last_seen_ms)
            .await
    }

    /// Changes a run's row with `change`, which quotes when the run was last
    /// seen (`$5`) and returns its number from then on, and appends `event`
    /// in the same statement. False, with nothing changed, if that is no
    /// longer so.
    async fn change_hands(
        &self,
        change: &str,
        run: RunId,
        event: &Event,
        last_seen_ms: i64,
    ) -> Result<bool, EventLogError> {
        let (run, ts_ms) = (run.to_string(), now_ms());
        let payload = serde_json::to_value(event)?;
        let rows = self
            .client()
            .once(
                (
                    &format!(
                        "WITH r AS ({change})
                         INSERT INTO elrio_events (run_id, ts_ms, kind, payload, token)
                         SELECT $1, $2, $3, $4, r.token FROM r RETURNING seq"
                    ),
                    &[&run, &ts_ms, &event.kind(), &payload, &last_seen_ms],
                ),
                (
                    "SELECT seq FROM elrio_events
                     WHERE run_id = $1 AND ts_ms = $2 AND payload = $3",
                    &[&run, &ts_ms, &payload],
                ),
            )
            .await
            .map_err(db)?;
        Ok(!rows.is_empty())
    }

    /// The row of a run that may be taken over now, or why it may not.
    async fn to_take_over(&self, run: RunId) -> Result<Row> {
        let refused = |why: String| Err(EngineError::TakeOver(why));
        let name = self.run_name(run).await?;
        let ended = |how: &str| refused(format!("{name} {how}, so there is nothing to take over"));
        let events = self.run_events(run).await?;
        if events.is_empty() {
            return Err(EngineError::RunNotFound(run));
        }
        for e in &events {
            match e.event {
                Event::RunFinished { .. } => return ended("has ended"),
                Event::RunLost { .. } => {
                    return refused(format!(
                        "{name} was recorded as lost, so nobody can take it over any more; \
                         carry on from it in a new run with --resume {name}"
                    ));
                }
                _ => {}
            }
        }
        let row = self
            .client()
            .query_opt(
                "SELECT host, token, (extract(epoch FROM last_seen) * 1000)::bigint, held_for_s,
                        engine_version, launch
                 FROM elrio_runs
                 WHERE run_id = $1 AND token IS NOT NULL AND launch IS NOT NULL
                   AND held_for_s > 0 AND engine_version IS NOT NULL",
                &[&run.to_string()],
            )
            .await
            .map_err(db)?;
        let Some(row) = row else {
            return refused(format!(
                "{name} cannot be taken over: only a run whose steps run on workers can be, \
                 and not one that was told to stop"
            ));
        };
        let kept: serde_json::Value = row.get(5);
        let row = Row {
            host: row.get(0),
            token: row.get(1),
            last_seen_ms: row.get(2),
            held_for_s: row.get(3),
            engine_version: row.get(4),
            kept: serde_json::from_value(kept).map_err(EventLogError::from)?,
        };
        if row.engine_version != core_types::VERSION {
            return refused(format!(
                "{name} runs on elrio {}, and this is {}: a run stays on the version it \
                 started with",
                row.engine_version,
                core_types::VERSION
            ));
        }
        Ok(row)
    }

    /// Puts this orchestrator, on `host`, in charge of `run`, if `row` still
    /// holds and the run has been silent for long enough but not too long.
    /// The database decides, in one statement, so of two that ask at once
    /// one is told yes. Returns the number to quote.
    async fn take_charge(&self, run: RunId, row: &Row, host: &str) -> Result<Option<i64>> {
        let token = row.token + 1;
        let event = Event::RunTakenOver {
            host: host.to_owned(),
            from_host: row.host.clone(),
            last_seen_ms: row.last_seen_ms,
            token,
        };
        let change = format!(
            "UPDATE elrio_runs SET token = token + 1, host = $4::jsonb->>'host', last_seen = now()
             WHERE run_id = $1 AND ended_at IS NULL AND token = {}
               AND (extract(epoch FROM last_seen) * 1000)::bigint = $5
               AND last_seen < now() - make_interval(secs => {})
               AND last_seen >= now() - make_interval(secs => held_for_s)
             RETURNING token",
            row.token,
            crate::run::RUN_LOST_AFTER.as_secs()
        );
        let taken = self
            .change_hands(&change, run, &event, row.last_seen_ms)
            .await?;
        Ok(taken.then_some(token))
    }

    /// How often `runs` were taken over lately, for those that were. Counted
    /// for an hour longer than a run waits, so that one that is not taken
    /// over again is lost before it may be.
    async fn takeovers_lately(
        &self,
        runs: &[RunId],
    ) -> Result<BTreeMap<RunId, i64>, EventLogError> {
        let ids: Vec<String> = runs.iter().map(RunId::to_string).collect();
        let rows = self
            .client()
            .query(
                "SELECT e.run_id, count(*) FROM elrio_events e JOIN elrio_runs r USING (run_id)
                 WHERE e.run_id = ANY($1) AND e.kind = 'run_taken_over'
                   AND e.ts_ms > (extract(epoch FROM now()) - r.held_for_s - 3600) * 1000
                 GROUP BY e.run_id",
                &[&ids],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| Ok((crate::eventlog::parse_run_id(r.get(0))?, r.get(1))))
            .collect()
    }
}

/// Since when this process has seen each silent run say nothing.
#[derive(Debug, Default)]
pub(crate) struct Watch(std::sync::Mutex<BTreeMap<RunId, (i64, Instant)>>);

impl Watch {
    /// Whether `run` has said nothing for `long` while this process looked.
    fn silent_for(&self, run: &Silent, long: Duration) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|p| p.into_inner());
        seen.retain(|_, (_, since)| since.elapsed() < HELD_FOR * 24);
        let new = (run.last_seen_ms, Instant::now());
        let known = seen.entry(run.run).or_insert(new);
        if known.0 != run.last_seen_ms {
            *known = new;
        }
        known.1.elapsed() >= long
    }
}

impl Engine {
    /// Records every run whose orchestrator is gone as lost (ARCHITECTURE.md
    /// §1, invariant 6). One that could be taken over is lost only once
    /// nobody did in time. Returns how many it recorded.
    pub async fn record_lost_runs(&self) -> Result<usize> {
        self.record_lost(|_| true).await
    }

    /// [`Self::record_lost_runs`], of those that waited to be taken over.
    pub async fn record_runs_not_taken_over(&self) -> Result<usize> {
        self.record_lost(|r| r.held).await
    }

    async fn record_lost(&self, which: impl Fn(&Silent) -> bool) -> Result<usize> {
        let log = &self.inner().log;
        let mut lost = 0;
        for run in log.lost_runs(crate::run::RUN_LOST_AFTER).await? {
            if !which(&run) || (run.held && !self.watched(&run)) {
                continue;
            }
            if log.lose(&run).await? {
                tracing::warn!(run = %run.run, host = %run.host, "recorded a run whose orchestrator was lost");
                lost += 1;
            }
        }
        Ok(lost)
    }

    fn watched(&self, run: &Silent) -> bool {
        self.inner().watch.silent_for(run, self.inner().watched_for)
    }

    /// The interrupted runs on `queue` that this elrio should take over now:
    /// those of its own version that have said nothing while it looked.
    pub async fn runs_to_take_over(&self, queue: &str) -> Result<Vec<Silent>> {
        let log = &self.inner().log;
        let mut runs = log.interrupted_runs().await?;
        runs.retain(|r| {
            r.queue.as_deref() == Some(queue)
                && r.engine_version.as_deref() == Some(core_types::VERSION)
                && self.watched(r)
        });
        if runs.is_empty() {
            return Ok(runs);
        }
        let ids: Vec<RunId> = runs.iter().map(|r| r.run).collect();
        let lately = log.takeovers_lately(&ids).await?;
        runs.retain(|r| lately.get(&r.run).copied().unwrap_or(0) < TAKEOVERS_IN_A_ROW);
        Ok(runs)
    }

    /// Fails if a run that `--resume` names may still be going by itself:
    /// then two runs would do the same work.
    pub(crate) async fn may_resume(&self, from: RunId) -> Result<()> {
        let log = &self.inner().log;
        if let Some(seen) = log.run_last_seen(from).await?
            && !seen.held_for.is_zero()
            && seen.ago_s <= crate::run::RUN_LOST_AFTER.as_secs_f64()
            && !log.run_ended(from).await?
        {
            let name = log.run_name(from).await?;
            return Err(EngineError::Reuse(format!(
                "{name} has not ended: its orchestrator on {} was there {:.0} seconds ago. \
                 Stop it first; or, if that machine is gone, try again in a minute",
                seen.host, seen.ago_s
            )));
        }
        Ok(())
    }

    /// Ends the wait of an interrupted run that is being resumed by a new
    /// one: it is lost from now on, and nobody can take it over.
    pub(crate) async fn end_wait(&self, from: RunId) -> Result<()> {
        let log = &self.inner().log;
        let waits = log.interrupted_runs().await?;
        if let Some(run) = waits.iter().find(|r| r.run == from) {
            log.lose(run).await?;
        }
        self.may_resume(from).await
    }

    /// Takes over an interrupted run and carries it on to its end, as the
    /// same run (ARCHITECTURE.md §14.8).
    pub async fn take_over(&self, run: RunId, cancel: CancellationToken) -> Result<RunReport> {
        let Some(dispatcher) = &self.inner().dispatcher else {
            return Err(EngineError::TakeOver(
                "a run can be taken over only by an elrio that sends steps to workers".into(),
            ));
        };
        let (this, _stopping) = self.outlasting(&cancel);
        let log = &this.inner().log;
        let host = host_name();
        let row = log.to_take_over(run).await?;
        let Some(token) = log.take_charge(run, &row, &host).await? else {
            let name = log.run_name(run).await?;
            let ago = log.run_last_seen(run).await?.map_or(0.0, |s| s.ago_s);
            #[allow(clippy::cast_precision_loss)]
            let held = row.held_for_s as f64;
            return Err(EngineError::TakeOver(if ago > held {
                format!(
                    "{name} has been silent for too long to be taken over; carry on from it in \
                     a new run with --resume {name}"
                )
            } else {
                format!(
                    "{name} still has an orchestrator, or had one {ago:.0} seconds ago; a run \
                     can be taken over once it has been silent for a minute"
                )
            }));
        };
        tracing::info!(%run, from = %row.host, "took over a run");
        let this = this.in_charge(run, token);
        // Whoever was in charge can write nothing from here on, so this is
        // all there is.
        let events = this.inner().log.run_events(run).await?;
        let mut stood = Stood::read(&events)?;
        if let Some(queue) = dispatcher.queue() {
            stood.copies = queue.copies_under_way(run).await?;
        }
        let reuse: Option<ReusePlan> = events.iter().find_map(|e| match &e.event {
            Event::RunStarted { reuse, .. } => reuse.clone(),
            _ => None,
        });
        this.carry_on(run, row.kept, reuse, stood, &events, cancel)
            .await
    }
}
