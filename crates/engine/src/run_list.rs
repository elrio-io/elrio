//! The list of runs, kept up to date by reading only what is new in the
//! history (ARCHITECTURE.md §15). A page asks for it every 2 seconds, and
//! reading 50 long histories again takes seconds.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use core_types::Digest;
use core_types::event::LoggedEvent;
use core_types::ids::RunId;

use crate::run::{Engine, EngineError};
use crate::task::event_step;
use crate::view::{RunFilter, RunFold, RunState, RunSummary, StepCounts};

/// How long after an entry was first seen no earlier one can still appear.
/// Entries get their places in the history in order, but one that is still
/// being written shows only once it is.
const SETTLED_AFTER: Duration = Duration::from_secs(30);

/// When a run is read for the first time, its entries written this long ago
/// are settled at once, so a server that has just started reads long
/// histories only once. Far longer than [`SETTLED_AFTER`], because the time
/// is by the writer's clock. Later, an entry can arrive with an old time: a
/// run that waited for the database records when it first tried.
const OLD_MS: i64 = 10 * 60 * 1000;

/// How many runs are kept at most. A page lists 50, and at most 200.
const KEPT: usize = 500;

/// Where the reader of runs' histories has got to in each. One for as long
/// as a server runs; a command that lists runs once uses a new one.
#[derive(Debug)]
pub struct RunLists {
    kept: tokio::sync::Mutex<BTreeMap<RunId, Kept>>,
    settled_after: Duration,
}

impl Default for RunLists {
    fn default() -> Self {
        Self::settling_after(SETTLED_AFTER)
    }
}

/// One run, as far as its history has been read.
#[derive(Debug)]
struct Kept {
    fold: RunFold,
    /// The counts of a run that ended, whose steps are not kept.
    ended: Option<StepCounts>,
    /// How many tasks of each step the history of that run names.
    started: BTreeMap<String, usize>,
    /// Whether the steps it will have are known.
    planned: bool,
    /// Every entry up to this one has been applied, and none can still
    /// appear before it.
    settled: i64,
    /// What had settled when it was last read from its beginning, if this is
    /// not the first time.
    before: Option<i64>,
    /// The entries after it that have been applied, and when each was first
    /// seen. They are read again, in case one appeared among them.
    recent: BTreeMap<i64, Instant>,
    used: Instant,
}

impl Kept {
    fn new(run: RunId, before: Option<i64>) -> Self {
        Self {
            fold: RunFold::new(run),
            ended: None,
            started: BTreeMap::new(),
            planned: false,
            settled: 0,
            before,
            recent: BTreeMap::new(),
            used: Instant::now(),
        }
    }

    /// Whether the steps it will have are wanted and not known yet. The
    /// history of a run that succeeded names them all.
    fn to_plan(&self) -> bool {
        !self.planned && self.fold.view().state != RunState::Succeeded
    }

    /// Applies what was read after `settled`. False if the run must be read
    /// from its beginning: an entry appeared before one already applied, or
    /// a step of a run that had ended changed.
    fn take(
        &mut self,
        entries: &[LoggedEvent],
        settled_after: Duration,
    ) -> Result<bool, EngineError> {
        let now = Instant::now();
        let old = crate::live::now_ms() - OLD_MS;
        let first = self.fold.last_seq() == 0;
        for e in entries {
            if self.recent.contains_key(&e.seq) {
                continue;
            }
            let late = e.seq < self.fold.last_seq();
            if late || (self.ended.is_some() && event_step(&e.event).is_some()) {
                return Ok(false);
            }
            self.fold.apply(e)?;
            let at_once = match self.before {
                Some(settled) => e.seq <= settled,
                None => first && e.ts_ms < old,
            };
            if at_once && self.recent.is_empty() {
                self.settled = e.seq;
            } else {
                self.recent.insert(e.seq, now);
            }
        }
        while let Some(first) = self.recent.first_entry()
            && now.duration_since(*first.get()) >= settled_after
        {
            self.settled = first.remove_entry().0;
        }
        let v = self.fold.view();
        if self.ended.is_none() && (v.status.is_some() || v.lost.is_some()) {
            // Counted without what waited when the list was last read.
            self.fold.apply_waiting(&BTreeMap::new());
            self.ended = Some(self.fold.view().counts());
            self.started = self.fold.view().started();
            self.fold.forget_steps();
        }
        Ok(true)
    }
}

impl RunLists {
    /// For tests: one whose entries settle `after` this long.
    pub fn settling_after(after: Duration) -> Self {
        Self {
            kept: tokio::sync::Mutex::default(),
            settled_after: after,
        }
    }

    /// Runs newest first, a page at a time: at most `limit`, started before
    /// `before` when it is given.
    pub async fn list(
        &self,
        engine: &Engine,
        before: Option<RunId>,
        limit: i64,
        filter: &RunFilter,
    ) -> Result<Vec<RunSummary>, EngineError> {
        let log = engine.log();
        let ids = log
            .run_ids_seen(
                before,
                limit,
                filter.project.as_ref(),
                filter.analysis,
                filter.seen.as_deref(),
                filter.state,
            )
            .await?;
        // One reader at a time: what it reads serves the next.
        let mut kept = self.kept.lock().await;
        self.read(engine, &mut kept, &ids).await?;
        // The pipelines are in the store, which may be slow or away: nobody
        // else waits for it, because the lock is let go meanwhile.
        let unread: BTreeSet<Digest> = ids
            .iter()
            .filter_map(|r| kept.get(r).filter(|k| k.to_plan()))
            .filter_map(|k| engine.unread_pipeline(k.fold.view()))
            .collect();
        if !unread.is_empty() {
            drop(kept);
            engine.read_pipelines(unread).await;
            kept = self.kept.lock().await;
            self.read(engine, &mut kept, &ids).await?;
        }
        let unfinished: Vec<RunId> = ids
            .iter()
            .filter(|r| kept.get(r).is_some_and(|k| k.fold.view().status.is_none()))
            .copied()
            .collect();
        let (mut last_seen, mut waiting) = (BTreeMap::new(), BTreeMap::new());
        if !unfinished.is_empty() {
            last_seen = log.runs_last_seen(&unfinished).await?;
            waiting = log.waiting_attempts(&unfinished).await?;
        }
        let mut places = log.run_places(&ids).await?;
        let mut out = Vec::with_capacity(ids.len());
        for run in &ids {
            let Some(k) = kept.get_mut(run) else { continue };
            k.used = Instant::now();
            if k.to_plan()
                && let Some(steps) = engine.planned_steps(k.fold.view())
            {
                k.fold.plan(steps);
                k.planned = true;
            }
            k.fold.settle(last_seen.remove(run));
            k.fold.apply_waiting(&waiting);
            let mut summary = k.fold.view().summary();
            if let Some(counts) = &k.ended {
                summary.steps = counts.clone();
                let planned = &k.fold.view().planned;
                summary
                    .steps
                    .add_planned(summary.state, &k.started, planned);
            }
            // Where it is now can change without an entry in its own history.
            let place = places.remove(run).unwrap_or_default();
            summary.analysis = place.analysis;
            summary.project = place.project;
            out.push(summary);
        }
        while kept.len() > KEPT {
            let oldest = kept.iter().min_by_key(|(_, k)| k.used).map(|(r, _)| *r);
            let Some(oldest) = oldest else { break };
            kept.remove(&oldest);
        }
        Ok(out)
    }

    /// Brings `ids` up to date in `kept`.
    async fn read(
        &self,
        engine: &Engine,
        kept: &mut BTreeMap<RunId, Kept>,
        ids: &[RunId],
    ) -> Result<(), EngineError> {
        let known: Vec<(RunId, i64)> = ids
            .iter()
            .filter_map(|r| kept.get(r).map(|k| (*r, k.settled)))
            .collect();
        let mut again: BTreeMap<RunId, i64> = BTreeMap::new();
        if !known.is_empty() {
            let mut new: BTreeMap<RunId, Vec<LoggedEvent>> = BTreeMap::new();
            for e in engine.log().listed_events_since(&known).await? {
                new.entry(e.run_id).or_default().push(e);
            }
            for (run, settled) in &known {
                let Some(k) = kept.get_mut(run) else { continue };
                let entries = new.remove(run).unwrap_or_default();
                // A run that fails half way is read from its beginning.
                if !matches!(k.take(&entries, self.settled_after), Ok(true)) {
                    kept.remove(run);
                    again.insert(*run, *settled);
                }
            }
        }
        // One at a time, so that long histories are never all in memory.
        for run in ids {
            if !kept.contains_key(run) {
                let mut k = Kept::new(*run, again.get(run).copied());
                let entries = engine.log().listed_events_since(&[(*run, 0)]).await?;
                k.take(&entries, self.settled_after)?;
                kept.insert(*run, k);
            }
        }
        Ok(())
    }
}
