//! The worker pool (ARCHITECTURE.md §14.3): starts worker machines for the
//! steps that wait, and ends those past their time or on which elrio never
//! ran. What every cloud does differently is behind [`Machines`], one small
//! part for each; everything here is the same on all of them.
//!
//! `elrio run --workers` runs `elrio pool scale` as its scale hook, a process
//! of its own, so that an upgrade also mends it for runs that started before.
//! `elrio serve` looks after the machines when no run does ([`tend`]).

mod aws;
mod sizes;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use core_types::plan::Lockfile;
use engine::machines::Seen;
use engine::queue::Asked;
use serde::{Deserialize, Serialize};

use sizes::{Have, Places, Plan, Size};

/// Where a server machine of an install keeps the pool's settings
/// (deploy/aws/scripts/elrio-settings.sh).
const CONFIG: &str = "/etc/elrio/pool.json";
/// Held while counting and launching.
const LOCK: &str = "pool.lock";
/// What the pool remembers of machines on which elrio has not run.
const STARTS: &str = "pool-starts.json";

/// A new machine has this long until elrio first runs on it.
const TO_START: i64 = 20 * 60;
/// And elrio must have been missing for this long: a worker that leaves is
/// gone from the database a moment before its machine is.
const MISSING_FOR: i64 = 2 * 60;
/// After the replacements failed too, how long until one machine is tried.
const TRY_AGAIN: i64 = 60 * 60;
/// How long the place of a machine that makes room is waited for. Its steps
/// may take days, so after that another is asked.
const ROOM_WITHIN: i64 = 60 * 60;
/// An hour's grace past a machine's time, in which it ends or tags itself.
const GRACE_HOURS: u64 = 1;
/// How long to wait for the cloud to list a machine it has just launched,
/// and how often to look.
const LISTED_WITHIN: Duration = Duration::from_secs(30);
const LISTED_POLL: Duration = Duration::from_secs(2);
/// How often `elrio serve` looks.
const TEND_EVERY: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, clap::Subcommand)]
pub enum PoolAction {
    /// Launch the workers that the waiting steps need (the scale hook).
    Scale {
        /// The CPUs that all unfinished steps ask for, if that is all that is
        /// known of them.
        #[arg(long, env = "ELRIO_OUTSTANDING_CPUS", default_value_t = 0)]
        cpus: u64,
        /// What they ask for, as JSON: a list of engine::queue::Asked.
        #[arg(long, env = "ELRIO_OUTSTANDING_STEPS")]
        steps: Option<String>,
        /// The elrio version the workers must run.
        #[arg(long = "for-version", env = "ELRIO_VERSION")]
        version: Option<String>,
    },
    /// Launch up to N workers now (0: end all).
    Set {
        workers: u64,
        #[arg(long = "for-version", env = "ELRIO_VERSION")]
        version: Option<String>,
    },
    /// End workers past their time, and those that never started working.
    Sweep,
    /// List the pool's machines.
    List,
}

#[derive(Debug, Clone, Deserialize)]
struct Config {
    /// Smallest first.
    sizes: Vec<Size>,
    /// The largest size that may start, by its memory.
    largest_worker_gb: u64,
    /// The most machines at once, of all versions together.
    max_workers: u64,
    max_age_hours: u64,
    /// For a machine that is finishing its steps. A server set up before
    /// this limit keeps to the first.
    max_busy_hours: Option<u64>,
    /// How long the database must have been within reach before a worker
    /// missing from it means anything. Workers say that they are alive every
    /// 40 s, and try again soon after a database that was away is back.
    #[serde(default = "settled")]
    database_settled_seconds: u64,
    /// The cloud's own settings: AWS's, the only one so far.
    #[serde(flatten)]
    aws: aws::Settings,
}

fn settled() -> u64 {
    180
}

impl Config {
    fn read(text: &[u8]) -> Result<Self> {
        let cfg: Self = serde_json::from_slice(text)?;
        let n = cfg.allowed();
        anyhow::ensure!(
            n > 0,
            "no worker machine has as little as {} GB",
            cfg.largest_worker_gb
        );
        let grow =
            |w: &[Size]| w[0].steps_memory_mb < w[1].steps_memory_mb && w[0].cpus <= w[1].cpus;
        anyhow::ensure!(
            cfg.sizes.windows(2).all(grow),
            "the sizes of worker machine do not go from small to large"
        );
        Ok(cfg)
    }

    /// How many of the sizes may start.
    fn allowed(&self) -> usize {
        self.sizes
            .iter()
            .take_while(|s| s.memory_gb <= self.largest_worker_gb)
            .count()
    }

    /// Which of the sizes allowed a machine counts as. One launched without
    /// a size, or before the sizes changed, is at least as large.
    fn size_of(&self, m: &Machine) -> usize {
        let has = m.steps_memory_mb.unwrap_or(0);
        let up_to = &self.sizes[..self.allowed()];
        up_to
            .iter()
            .rposition(|s| s.steps_memory_mb <= has)
            .unwrap_or(0)
    }
}

/// A machine that is starting or running.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Machine {
    /// Also its worker's id.
    id: String,
    /// Unix time, in seconds.
    launched: i64,
    /// None for one launched by hand without a version.
    version: Option<String>,
    /// What steps get of its memory, as its size said when it was launched.
    steps_memory_mb: Option<u64>,
    /// Takes no more steps and only finishes those it has: past its day (the
    /// cloud's list says so), or its worker left early, as after faults of
    /// the machine (the database says so).
    finishing: bool,
}

/// What a cloud made of a request for machines.
#[derive(Debug, Default)]
struct Launched {
    ids: Vec<String>,
    /// Why it started none at all, in words for the run's page.
    problem: Option<String>,
}

/// What differs between clouds.
trait Machines {
    /// The pool's machines that are starting or running.
    async fn list(&self) -> Result<Vec<Machine>>;
    /// Launches up to `count` machines of this size whose workers run
    /// `version`. `smaller` is the next smaller size.
    async fn launch(
        &self,
        count: u64,
        version: Option<&str>,
        size: &Size,
        smaller: Option<&Size>,
    ) -> Result<Launched>;
    async fn end(&self, ids: &[String]) -> Result<()>;
    /// How a person sees why a machine that is gone did not start elrio.
    fn how_to_see_why(&self) -> &'static str;
}

/// What the pool remembers of its machines (`STARTS`).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Starts {
    /// Machines on which elrio has run: it may leave one a while before the
    /// machine goes, and that is no failed start.
    worked: BTreeSet<String>,
    /// Machines without elrio at the last look, and since when.
    missing: BTreeMap<String, i64>,
    /// Those that never had it and were ended, until one started after them
    /// works or a new run starts.
    failed: Vec<Failed>,
    /// Machines launched while `failed` held one of their version: its
    /// replacements.
    replacements: BTreeSet<String>,
    /// When a machine was last tried after the replacements failed too, by
    /// version ("" for none): it may go away by itself, and so never be
    /// among `failed`.
    tried: BTreeMap<String, i64>,
    /// The machines asked to make room, and when: their workers sign off at
    /// once, and the database then knows no more of it.
    making_room: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Failed {
    id: String,
    version: Option<String>,
    ended: i64,
    /// It was a replacement itself.
    again: bool,
}

impl Starts {
    /// Compares the machines with what the database has seen, and returns
    /// those to end because elrio does not run on them.
    fn look(&mut self, launched: &[Machine], seen: &Seen, now: i64) -> Vec<String> {
        // Someone started a run since: that is worth another try.
        if let Some(newest) = seen.newest_run_ms {
            self.failed
                .retain(|f| f.ended.saturating_mul(1000) >= newest);
        }
        let mut end = Vec::new();
        let mut missing = BTreeMap::new();
        self.worked
            .retain(|id| launched.iter().any(|m| m.id == *id));
        self.making_room
            .retain(|id, _| launched.iter().any(|m| m.id == *id));
        for m in launched {
            let at_work = seen.at_work.contains(&m.id);
            if at_work || m.finishing || seen.known.contains(&m.id) {
                self.worked.insert(m.id.clone());
                if self.replacements.contains(&m.id) {
                    self.failed.retain(|f| f.version != m.version);
                }
            }
            if at_work {
                continue;
            }
            // Only one on which elrio has yet to run needs time to start.
            let worked = self.worked.contains(&m.id);
            let since = self.missing.get(&m.id).copied().unwrap_or(now);
            if (worked || now - m.launched >= TO_START) && now - since >= MISSING_FOR {
                end.push(m.id.clone());
                if !worked {
                    self.failed.push(Failed {
                        id: m.id.clone(),
                        version: m.version.clone(),
                        ended: now,
                        again: self.replacements.contains(&m.id),
                    });
                }
            } else {
                missing.insert(m.id.clone(), since);
            }
        }
        self.missing = missing;
        if self.failed.is_empty() {
            self.replacements.clear();
            self.tried.clear();
        }
        end
    }

    fn failed(&self, version: Option<&str>) -> impl Iterator<Item = &Failed> {
        self.failed
            .iter()
            .filter(move |f| f.version.as_deref() == version)
    }

    /// Whether the replacements of machines that never had elrio did not
    /// have it either: launching more would only cost money.
    fn gave_up(&self, version: Option<&str>) -> bool {
        self.failed(version).any(|f| f.again)
    }

    /// How many of the `missing` workers of `version` to launch now. After
    /// the replacements failed too, that is one an hour, and only while the
    /// version has no machine that takes steps: a run must not wait for ever
    /// for a person, nor money go to machines that do nothing.
    fn allowed(&self, version: Option<&str>, launched: &[Machine], missing: u64, now: i64) -> u64 {
        if !self.gave_up(version) {
            return missing;
        }
        let left = |m: &Machine| m.version.as_deref() == version && !m.finishing;
        let tried = self.tried.get(version.unwrap_or_default()).copied();
        let last = self.failed(version).map(|f| f.ended).chain(tried).max();
        let due = last.is_none_or(|at| now - at >= TRY_AGAIN);
        match due && !launched.iter().any(left) {
            true => missing.min(1),
            false => 0,
        }
    }

    /// What to say on the run's page.
    fn problem(&self, version: Option<&str>, how: &str) -> Option<String> {
        let ids: Vec<&str> = self.failed(version).map(|f| f.id.as_str()).collect();
        if ids.is_empty() {
            return None;
        }
        let (ids, minutes) = (ids.join(", "), TO_START / 60);
        Some(if self.gave_up(version) {
            format!(
                "Worker machines start, but elrio does not run on them. elrio switched them off after \
                 {minutes} minutes ({ids}), replaced them once, and to save money now tries only one an hour, \
                 when no other machine is left. {how} Once the cause is gone, the next one that works brings the rest. \
                 To try at once, start or resume any run."
            )
        } else {
            format!(
                "A worker machine started, but elrio was not running on it after {minutes} minutes, so elrio \
                 switched it off ({ids}). elrio replaces it once. {how}"
            )
        })
    }
}

/// How many workers of `version` to launch: up to `want` of that version
/// that take steps, without the pool, all its machines together, passing
/// `max`.
fn to_launch(launched: &[Machine], version: Option<&str>, want: u64, max: u64) -> u64 {
    let have = launched
        .iter()
        .filter(|m| m.version.as_deref() == version && !m.finishing)
        .count() as u64;
    let room = max.saturating_sub(launched.len() as u64);
    want.saturating_sub(have).min(room)
}

/// What workers are needed for.
#[derive(Debug, Clone)]
enum Want {
    /// Steps that ask for this, those already running included.
    Steps(Vec<Asked>),
    /// Steps that ask for this many CPUs, and nothing else is known of them.
    Cpus(u64),
    /// Nothing that is known: this many of the smallest, asked for by hand.
    Workers(u64),
}

/// The machines left after a look.
#[derive(Default)]
struct Swept {
    launched: Vec<Machine>,
    /// The database said the following.
    looked: bool,
    /// By machine, what the steps that it runs ask for.
    jobs: BTreeMap<String, Vec<Asked>>,
    can_make_room: BTreeSet<String>,
    /// Those that were asked, and have yet to sign off.
    making_room: BTreeSet<String>,
    /// Those that were asked within [`ROOM_WITHIN`].
    asked_lately: BTreeSet<String>,
}

impl Swept {
    /// The steps for which machines that take steps are needed, of all those
    /// of `version`: what a machine that takes no more runs needs no other.
    fn to_place(&self, want: &Want, version: Option<&str>) -> Vec<Asked> {
        let of = |m: &&Machine| m.version.as_deref() == version && !self.takes_steps(m);
        let there = self.launched.iter().filter(of);
        let there = there.filter_map(|m| self.jobs.get(&m.id));
        let there: Vec<Asked> = there.flatten().copied().collect();
        match want {
            Want::Steps(steps) => {
                let mut steps = steps.clone();
                for s in steps.iter_mut().filter(|_| self.looked) {
                    // Of those that ran when they were counted, some have ended.
                    let same = |a: &&Asked| (a.cpus, a.memory_mb) == (s.cpus, s.memory_mb);
                    let run = self.jobs.values().flatten().filter(same);
                    s.running = s.running.min(run.map(|a| a.running).sum());
                }
                sizes::without(steps, &there)
            }
            Want::Cpus(cpus) => {
                let there: u64 = there.iter().map(Asked::all_cpus).sum();
                vec![Asked {
                    cpus: 1,
                    memory_mb: 0,
                    queued: cpus.saturating_sub(there),
                    running: 0,
                }]
            }
            Want::Workers(_) => Vec::new(),
        }
    }

    fn takes_steps(&self, m: &Machine) -> bool {
        !m.finishing && !self.making_room.contains(&m.id)
    }

    /// Of a machine that takes no more steps: whether its place is worth
    /// waiting for. Those that it still runs may take days.
    fn leaves_soon(&self, m: &Machine) -> bool {
        !self.jobs.contains_key(&m.id) || self.asked_lately.contains(&m.id)
    }

    /// The CPUs that the steps on a machine ask for.
    fn busy(&self, id: &str) -> u64 {
        let jobs = self.jobs.get(id).into_iter().flatten();
        jobs.map(Asked::all_cpus).sum()
    }

    /// What to launch, and what has to make room.
    fn plan(&self, cfg: &Config, want: &Want, version: Option<&str>) -> Plan {
        let up_to = &cfg.sizes[..cfg.allowed()];
        if let Want::Workers(n) = want {
            let mut launch = vec![0; up_to.len()];
            launch[0] = to_launch(&self.launched, version, *n, cfg.max_workers);
            return Plan {
                launch,
                make_room: vec![0; up_to.len()],
                too_large: None,
            };
        }
        let mut have = vec![Have::default(); up_to.len()];
        let mut coming = 0;
        for m in &self.launched {
            if !self.takes_steps(m) {
                coming += u64::from(self.leaves_soon(m));
            } else if m.version.as_deref() == version {
                let have = &mut have[cfg.size_of(m)];
                have.machines += 1;
                // Of `Cpus` it is not known which of them are running.
                if matches!(want, Want::Steps(_)) {
                    have.jobs.extend(self.jobs.get(&m.id).into_iter().flatten());
                }
            }
        }
        let free = cfg.max_workers.saturating_sub(self.launched.len() as u64);
        let places = Places { free, coming };
        sizes::plan(up_to, &self.to_place(want, version), &have, places)
    }

    /// The machines that make room: of each size so many, those first whose
    /// steps are the least.
    fn which(&self, cfg: &Config, make_room: &[u64], version: Option<&str>) -> Vec<String> {
        let mut which = Vec::new();
        for (i, n) in make_room.iter().enumerate() {
            let of = |m: &&Machine| {
                m.version.as_deref() == version && self.takes_steps(m) && cfg.size_of(m) == i
            };
            let mut can: Vec<(u64, &str)> = self
                .launched
                .iter()
                .filter(of)
                .filter(|m| self.can_make_room.contains(&m.id))
                .map(|m| (self.busy(&m.id), m.id.as_str()))
                .collect();
            can.sort_unstable();
            let n = usize::try_from(*n).unwrap_or(usize::MAX);
            which.extend(can.into_iter().take(n).map(|(_, id)| id.to_owned()));
        }
        which
    }
}

/// The machines past their time.
fn too_old(launched: &[Machine], now: i64, cfg: &Config) -> Vec<String> {
    let hours = |m: &Machine| match m.finishing {
        true => cfg.max_busy_hours.unwrap_or(cfg.max_age_hours),
        false => cfg.max_age_hours,
    };
    launched
        .iter()
        .filter(|m| (now - m.launched).max(0) as u64 > (hours(m) + GRACE_HOURS) * 3600)
        .map(|m| m.id.clone())
        .collect()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A pool on one cloud. `dir` is this machine's folder for its small files.
struct Pool<M> {
    cfg: Config,
    machines: M,
    dir: PathBuf,
    db: String,
}

impl<M: Machines> Pool<M> {
    /// Waits for its turn to count and launch: every run calls the hook, for
    /// the CPUs of all runs together. The lock goes with the process.
    async fn turn(&self) -> Result<nix::fcntl::Flock<std::fs::File>> {
        let (dir, path) = (self.dir.clone(), self.dir.join(LOCK));
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir)?;
            // Never written to, so whoever made it, anyone may hold it.
            let file = std::fs::File::open(&path).or_else(|_| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
            })?;
            nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusive)
                .map_err(|(_, e)| std::io::Error::from(e))
        })
        .await?
        .with_context(|| format!("cannot lock {}", self.dir.join(LOCK).display()))
    }

    /// What the database has seen, or nothing if it cannot say: machines are
    /// then started, and ended by age only.
    async fn seen(&self) -> Option<Seen> {
        let settled = Duration::from_secs(self.cfg.database_settled_seconds);
        let asked = async {
            let machines = engine::machines::Machines::connect(&self.db).await?;
            machines.seen(settled).await
        };
        asked.await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cannot tell on which machines elrio runs");
            None
        })
    }

    fn starts(&self) -> Starts {
        // Unreadable is as good as gone: it is only what was seen lately.
        std::fs::read(self.dir.join(STARTS))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn keep(&self, starts: &Starts) -> Result<()> {
        crate::machine::replace(&self.dir.join(STARTS), &serde_json::to_vec(starts)?)
            .context("cannot keep what the pool knows of its machines")
    }

    async fn end(&self, ids: &[String], why: &str) -> Result<()> {
        if !ids.is_empty() {
            self.machines.end(ids).await?;
            eprintln!("elrio pool: ended {} ({why})", ids.join(" "));
        }
        Ok(())
    }

    /// Ends the machines past their time (one that hangs never idles out)
    /// and those on which elrio does not run, and returns the rest. Only in
    /// one's [`Self::turn`].
    async fn sweep(&self, starts: &mut Starts) -> Result<Swept> {
        let mut launched = self.machines.list().await?;
        // The cloud may still list one that was just ended.
        launched.retain(|m| !starts.failed.iter().any(|f| f.id == m.id));
        let old = too_old(&launched, now(), &self.cfg);
        self.end(&old, "past their time").await?;
        launched.retain(|m| !old.contains(&m.id));
        let mut swept = Swept::default();
        // Asked only now: a worker may have started while this waited for its
        // turn, or for the cloud.
        if let Some(seen) = self.seen().await {
            let mut after = starts.clone();
            // The time only now, too: the question may have waited for a
            // database that hung, and workers could not reach it either.
            let never = after.look(&launched, &seen, now());
            // Not remembered as ended unless the cloud took it.
            self.end(&never, "elrio does not run on them").await?;
            launched.retain(|m| !never.contains(&m.id));
            for m in &mut launched {
                // One that has left and whose machine is still there takes
                // no steps either.
                let left = after.worked.contains(&m.id) && !seen.at_work.contains(&m.id);
                m.finishing |= left || seen.leaving.contains(&m.id);
            }
            swept.looked = true;
            swept.jobs = seen.jobs;
            swept.can_make_room = seen.can_make_room;
            swept.making_room = seen.making_room;
            let lately = |at: &i64| now() - at < ROOM_WITHIN;
            let asked = after.making_room.iter().filter(|(_, at)| lately(at));
            swept.asked_lately = asked.map(|(id, _)| id.clone()).collect();
            *starts = after;
            self.keep(starts)?;
        } else if !starts.missing.is_empty() {
            // The workers may not have reached the database either, so they
            // are missing only from when it can say again.
            starts.missing.clear();
            self.keep(starts)?;
        }
        swept.launched = launched;
        Ok(swept)
    }

    /// Launches what is missing of the workers wanted; why no machine is at
    /// work, if elrio knows.
    async fn grow_to(&self, want: Want, version: Option<&str>) -> Result<Option<String>> {
        let by_hand = matches!(want, Want::Workers(_));
        let _turn = self.turn().await?;
        let mut starts = self.starts();
        let swept = self.sweep(&mut starts).await?;
        let plan = swept.plan(&self.cfg, &want, version);
        if by_hand {
            starts.failed.retain(|f| f.version.as_deref() != version);
        }
        let failed = starts.problem(version, self.machines.how_to_see_why());
        let too_large = plan.too_large.map(|a| {
            let (all, allowed) = (&self.cfg.sizes, self.cfg.allowed());
            let why = sizes::no_machine(a.cpus, a.memory_mb, all, allowed);
            format!("A step {why}. It waits until then.")
        });
        let go = swept.which(&self.cfg, &plan.make_room, version);
        if !go.is_empty() {
            let machines = engine::machines::Machines::connect(&self.db).await?;
            machines.make_room(&go).await?;
            let at = now();
            let asked = go.iter().map(|id| (id.clone(), at));
            starts.making_room.extend(asked);
            self.keep(&starts)?;
            let go = go.join(" ");
            eprintln!("elrio pool: {go} finish their steps and make room for larger machines");
        }

        let mut ids = Vec::new();
        let mut none = None;
        // The largest first: only it can run what it is for.
        for (i, n) in plan.launch.iter().enumerate().rev() {
            // Those on which these steps could run instead.
            let serve = |m: &&Machine| self.cfg.size_of(m) >= i;
            let serving: Vec<Machine> = swept.launched.iter().filter(serve).cloned().collect();
            let n = starts.allowed(version, &serving, *n, now());
            if n == 0 {
                continue;
            }
            let size = &self.cfg.sizes[i];
            eprintln!(
                "elrio pool: {} workers, {n} more with {} GB for {}",
                swept.launched.len(),
                size.memory_gb,
                version.unwrap_or("any version")
            );
            let smaller = i.checked_sub(1).map(|i| &self.cfg.sizes[i]);
            let got = self.machines.launch(n, version, size, smaller).await?;
            eprintln!(
                "elrio pool: launched {} of {n}: {}",
                got.ids.len(),
                got.ids.join(" ")
            );
            let at_work = |m: &Machine| m.version.as_deref() == version && swept.takes_steps(m);
            if !serving.iter().any(at_work) {
                none = none.or(got.problem);
            }
            ids.extend(got.ids);
            // After failed starts, one machine is tried, not one of each size.
            if starts.gave_up(version) {
                break;
            }
        }
        if !ids.is_empty() && (failed.is_some() || by_hand) {
            if failed.is_some() {
                if starts.gave_up(version) {
                    let version = version.unwrap_or_default().to_owned();
                    starts.tried.insert(version, now());
                }
                starts.replacements.extend(ids.iter().cloned());
            }
            self.keep(&starts)?;
        }
        if !ids.is_empty() {
            self.wait_until_listed(&ids).await;
        }
        // What nothing but a person can change is said first, then that steps
        // have no machine at all.
        Ok(too_large.or(none).or(failed))
    }

    /// Waits for the cloud to list the machines it has just launched, so that
    /// the next to count them finds them.
    async fn wait_until_listed(&self, ids: &[String]) {
        let until = Instant::now() + LISTED_WITHIN;
        while Instant::now() < until {
            match self.machines.list().await {
                Ok(all) if ids.iter().all(|i| all.iter().any(|m| m.id == *i)) => return,
                Ok(_) => {}
                Err(e) => eprintln!("elrio pool: {e:#}"),
            }
            tokio::time::sleep(LISTED_POLL).await;
        }
    }

    /// The scale hook, which keeps why no worker can start for `elrio serve`.
    async fn scale(&self, want: Want, version: Option<&str>) -> Result<()> {
        let got = self.grow_to(want, version).await;
        let problem = match &got {
            Ok(problem) => problem.clone(),
            Err(e) => Some(format!(
                "elrio could not get a worker machine: {e:#}. It tries again every minute."
            )),
        };
        crate::machine::keep_pool_status(&self.dir, version, problem)?;
        got.map(|_| ())
    }
}

fn config_path() -> PathBuf {
    std::env::var_os("ELRIO_POOL_CONFIG").map_or_else(|| PathBuf::from(CONFIG), PathBuf::from)
}

fn open(path: &Path, db: &str) -> Result<Pool<aws::Ec2>> {
    let text = std::fs::read(path).with_context(|| {
        format!(
            "cannot read the worker pool's settings, {}, which the server machine of an install has",
            path.display()
        )
    })?;
    let cfg = Config::read(&text)
        .with_context(|| format!("{} is not the worker pool's settings", path.display()))?;
    let most = cfg.sizes[cfg.allowed() - 1].cpus;
    let machines = aws::Ec2::new(cfg.aws.clone(), u64::from(most) * cfg.max_workers)?;
    Ok(Pool {
        cfg,
        machines,
        dir: crate::machine::run_dir(),
        db: db.to_owned(),
    })
}

/// Steps of `lock` that fit no worker machine that this install may start, in
/// words, each with what to do about it. None where machines are not ours to
/// choose, as without a pool.
pub fn too_large(lock: &Lockfile) -> Result<Vec<String>> {
    let path = config_path();
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let cfg = Config::read(&text)
        .with_context(|| format!("{} is not the worker pool's settings", path.display()))?;
    Ok(sizes::too_large(lock, &cfg.sizes, cfg.allowed()))
}

/// `elrio pool`.
pub async fn command(db: &str, action: &PoolAction) -> Result<ExitCode> {
    let path = config_path();
    let of = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
    let pool = match open(&path, db) {
        Ok(pool) => pool,
        Err(e) => {
            if let PoolAction::Scale { version, .. } = action {
                let why = format!("elrio could not get a worker machine: {e:#}.");
                crate::machine::keep_pool_status(
                    &crate::machine::run_dir(),
                    of(version).as_deref(),
                    Some(why),
                )?;
            }
            return Err(e);
        }
    };
    match action {
        PoolAction::Scale {
            cpus,
            steps,
            version,
        } => {
            let want = match steps.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => Want::Steps(
                    serde_json::from_str(s)
                        .context("ELRIO_OUTSTANDING_STEPS is not a list of steps")?,
                ),
                None => Want::Cpus(*cpus),
            };
            pool.scale(want, of(version).as_deref()).await?;
        }
        PoolAction::Set { workers: 0, .. } => {
            let _turn = pool.turn().await?;
            let all = pool.machines.list().await?;
            let all: Vec<String> = all.into_iter().map(|m| m.id).collect();
            pool.end(&all, "set 0").await?;
        }
        PoolAction::Set { workers, version } => {
            let want = Want::Workers(*workers);
            let problem = pool.grow_to(want, of(version).as_deref()).await?;
            if let Some(problem) = problem {
                eprintln!("elrio pool: {problem}");
            }
        }
        PoolAction::Sweep => {
            let _turn = pool.turn().await?;
            pool.sweep(&mut pool.starts()).await?;
        }
        PoolAction::List => {
            for m in pool.machines.list().await? {
                let since = aws_sdk_ssm::primitives::DateTime::from_secs(m.launched);
                outln!(
                    "{} {since} {} {} GB {}",
                    m.id,
                    m.version.as_deref().unwrap_or("-"),
                    pool.cfg.sizes[pool.cfg.size_of(&m)].memory_gb,
                    if m.finishing { "finishing" } else { "" }
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Looks after the pool's machines for as long as `elrio serve` runs, since
/// one that never started working may be left when no run is. Returns at once
/// where there is no pool.
pub async fn tend(db: String) {
    let path = config_path();
    if !path.exists() {
        return;
    }
    loop {
        let look = async {
            // Read again each time: an upgrade may have changed it.
            let pool = open(&path, &db)?;
            let _turn = pool.turn().await?;
            pool.sweep(&mut pool.starts()).await
        };
        if let Err(e) = look.await {
            tracing::warn!(
                error = format!("{e:#}"),
                "looking after the worker machines failed"
            );
        }
        tokio::time::sleep(TEND_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const V: Option<&str> = Some("0.1.12");

    fn cfg(json: serde_json::Value) -> Config {
        let mut all = serde_json::json!({
            "pool": "elrio", "region": "eu-west-1", "launch_template_id": "lt-123",
            "subnets": ["subnet-a", "subnet-b"], "largest_worker_gb": 64,
            "sizes": [
                { "memory_gb": 32, "cpus": 8, "steps_memory_mb": 29000, "machine_types": ["m6i.2xlarge"] },
                { "memory_gb": 64, "cpus": 8, "steps_memory_mb": 58000, "machine_types": ["r6i.2xlarge"] },
                { "memory_gb": 128, "cpus": 16, "steps_memory_mb": 116000, "machine_types": ["r6i.4xlarge"] },
            ],
            "max_workers": 4, "max_age_hours": 24, "max_busy_hours": 72,
        });
        for (k, v) in json.as_object().unwrap() {
            all[k] = v.clone();
        }
        Config::read(all.to_string().as_bytes()).unwrap()
    }

    fn machine(id: &str, minutes: i64) -> Machine {
        Machine {
            id: id.into(),
            launched: NOW - minutes * 60,
            version: Some("0.1.12".into()),
            steps_memory_mb: None,
            finishing: false,
        }
    }

    fn finishing(id: &str, minutes: i64) -> Machine {
        Machine {
            finishing: true,
            ..machine(id, minutes)
        }
    }

    fn of(version: &str, id: &str) -> Machine {
        Machine {
            version: Some(version.into()),
            ..machine(id, 1)
        }
    }

    fn seen(at_work: &[&str]) -> Seen {
        Seen {
            at_work: at_work.iter().map(|w| (*w).to_owned()).collect(),
            ..Seen::default()
        }
    }

    /// A step that runs.
    fn one(cpus: u32) -> Vec<Asked> {
        vec![Asked {
            cpus,
            memory_mb: 1000,
            queued: 0,
            running: 1,
        }]
    }

    fn sized(id: &str, steps_memory_mb: u64) -> Machine {
        Machine {
            steps_memory_mb: Some(steps_memory_mb),
            ..machine(id, 1)
        }
    }

    #[test]
    fn the_workers_wanted_round_up_within_the_limit() {
        let (cfg, swept) = (cfg(serde_json::json!({})), Swept::default());
        let launch = |cpus| swept.plan(&cfg, &Want::Cpus(cpus), V).launch;
        let got = [0, 1, 8, 9, 34].map(launch);
        assert_eq!(got, [[0, 0], [1, 0], [1, 0], [2, 0], [4, 0]]);
    }

    #[test]
    fn a_machine_counts_as_the_largest_size_that_it_has_and_that_is_allowed() {
        let cfg = cfg(serde_json::json!({}));
        let of = |mb| cfg.size_of(&sized("i", mb));
        // The last was launched before an admin lowered the limit.
        let got = [29_000, 57_999, 58_000, 116_000].map(of);
        assert_eq!(got, [0, 0, 1, 1]);
        assert_eq!(cfg.size_of(&machine("by-hand", 1)), 0);
    }

    #[test]
    fn the_machine_with_the_least_to_finish_makes_room_and_is_then_not_counted() {
        let cfg = cfg(serde_json::json!({}));
        let step = |cpus, memory_mb, queued| Asked {
            cpus,
            memory_mb,
            queued,
            running: 0,
        };
        let want = Want::Steps(vec![step(2, 1000, 50), step(4, 40_000, 1)]);
        let mut swept = Swept {
            launched: ["a", "b", "c", "new"].map(|id| sized(id, 29_000)).into(),
            jobs: [("a", 8), ("b", 2), ("c", 4)]
                .map(|(id, cpus)| (id.to_owned(), one(cpus)))
                .into(),
            can_make_room: ["a", "b", "c"].map(str::to_owned).into(),
            ..Swept::default()
        };
        let plan = swept.plan(&cfg, &want, V);
        assert_eq!((&plan.launch, &plan.make_room), (&vec![0, 0], &vec![1, 0]));
        assert_eq!(swept.which(&cfg, &plan.make_room, V), ["b"]);
        // Once asked, no other is for a while.
        swept.making_room.insert("b".into());
        swept.asked_lately.insert("b".into());
        assert_eq!(swept.plan(&cfg, &want, V).make_room, [0, 0]);
        swept.asked_lately.clear();
        assert_eq!(swept.plan(&cfg, &want, V).make_room, [1, 0]);
        // It is gone: the larger one gets its place.
        swept.launched.retain(|m| m.id != "b");
        assert_eq!(swept.plan(&cfg, &want, V).launch, [0, 1]);
    }

    #[test]
    fn workers_are_counted_for_their_own_version_within_the_pools_limit() {
        let launched = [of("0.1.12", "a"), of("0.1.12", "b"), of("0.1.13", "c")];
        assert_eq!(to_launch(&launched, Some("0.1.13"), 3, 4), 1);
        assert_eq!(to_launch(&launched, Some("0.1.13"), 2, 8), 1);
        assert_eq!(to_launch(&launched, Some("0.1.12"), 2, 8), 0);
        assert_eq!(to_launch(&launched, Some("0.1.14"), 1, 3), 0);
    }

    #[test]
    fn a_finishing_machine_is_no_help_to_steps_that_wait() {
        let launched = [finishing("busy", 30 * 60)];
        assert_eq!(to_launch(&launched, V, 1, 4), 1);
        assert_eq!(to_launch(&launched, V, 1, 1), 0);
    }

    #[test]
    fn steps_on_leaving_machines_of_the_version_need_no_other() {
        let swept = Swept {
            launched: vec![
                finishing("leaves", 90),
                Machine {
                    finishing: true,
                    ..of("0.1.13", "other")
                },
                machine("stays", 90),
            ],
            jobs: [("leaves", 4), ("other", 2), ("gone", 1), ("stays", 1)]
                .map(|(id, cpus)| (id.to_owned(), one(cpus)))
                .into(),
            ..Swept::default()
        };
        let cpus = |want, version| -> u64 {
            let placed = swept.to_place(&want, version);
            placed.iter().map(Asked::all_cpus).sum()
        };
        // The steps of a machine that is gone will need another.
        assert_eq!(cpus(Want::Cpus(16), V), 12);
        assert_eq!(cpus(Want::Cpus(16), Some("0.1.13")), 14);
        assert_eq!(cpus(Want::Cpus(3), V), 0);
        let steps = [one(4), one(1)].concat();
        assert_eq!(cpus(Want::Steps(steps), V), 1);
    }

    #[test]
    fn a_machine_past_its_day_is_ended_only_if_it_is_not_finishing_a_step() {
        let launched = [
            machine("young", 2 * 60),
            machine("tagging", 24 * 60 + 30),
            machine("stuck", 26 * 60),
            finishing("busy", 60 * 60),
            finishing("too-long", 74 * 60),
        ];
        let new = cfg(serde_json::json!({}));
        assert_eq!(too_old(&launched, NOW, &new), ["stuck", "too-long"]);
        let old = cfg(serde_json::json!({ "max_busy_hours": null }));
        assert_eq!(too_old(&launched, NOW, &old), ["stuck", "busy", "too-long"]);
    }

    #[test]
    fn a_machine_without_elrio_is_ended_after_20_minutes_and_a_second_look() {
        let mut starts = Starts::default();
        let none = seen(&[]);
        assert!(starts.look(&[machine("i-1", 19)], &none, NOW).is_empty());
        let later = NOW + 120;
        assert_eq!(starts.look(&[machine("i-1", 19)], &none, later), ["i-1"]);
        // Seen for the first time, however old: its worker may just have left.
        let mut starts = Starts::default();
        let old = [machine("i-2", 300)];
        assert!(starts.look(&old, &none, NOW).is_empty());
        assert!(starts.look(&old, &none, NOW + 60).is_empty());
        assert_eq!(starts.look(&old, &none, NOW + 120), ["i-2"]);
    }

    #[test]
    fn a_machine_that_works_or_finishes_its_steps_is_left_alone() {
        let mut starts = Starts::default();
        let launched = [machine("works", 300), finishing("finishes", 300)];
        for minute in 0..60 {
            let both = seen(&["works", "finishes"]);
            let end = starts.look(&launched, &both, NOW + minute * 60);
            assert!(end.is_empty(), "{end:?}");
        }
        assert!(starts.missing.is_empty() && starts.failed.is_empty());
        // Its tag alone does not keep one that is silent.
        starts.look(&launched, &seen(&["works"]), NOW + 3600);
        let end = starts.look(&launched, &seen(&["works"]), NOW + 3720);
        assert_eq!(end, ["finishes"]);
        assert!(starts.failed.is_empty(), "elrio did run on it");
    }

    #[test]
    fn a_worker_that_left_a_slow_machine_is_no_failed_start() {
        let mut starts = Starts::default();
        let launched = [machine("i-1", 300)];
        starts.look(&launched, &seen(&["i-1"]), NOW);
        starts.look(&launched, &seen(&[]), NOW + 60);
        // The machine is ended if it stays, but elrio did run on it.
        assert_eq!(starts.look(&launched, &seen(&[]), NOW + 180), ["i-1"]);
        assert_eq!(starts.problem(V, ""), None);
    }

    #[test]
    fn the_database_must_be_back_for_3_minutes_unless_the_settings_say_otherwise() {
        assert_eq!(cfg(serde_json::json!({})).database_settled_seconds, 180);
    }

    /// `i-1` never had elrio and was ended; `i-2` was launched in its place.
    fn replaced() -> Starts {
        let mut starts = Starts::default();
        starts.look(&[machine("i-1", 25)], &seen(&[]), NOW);
        let end = starts.look(&[machine("i-1", 25)], &seen(&[]), NOW + 120);
        assert_eq!(end, ["i-1"]);
        assert!(!starts.gave_up(V), "it is replaced once");
        let said = starts.problem(V, "Look there.").unwrap();
        assert!(said.contains("(i-1)"), "{said}");
        assert!(said.contains("replaces it once. Look there."), "{said}");
        assert_eq!(starts.problem(Some("0.1.13"), ""), None);
        starts.replacements.insert("i-2".into());
        starts
    }

    /// And `i-2` did not have it either.
    fn gave_up() -> Starts {
        let mut starts = replaced();
        let launched = [machine("i-2", 0)];
        starts.look(&launched, &seen(&[]), NOW + 180);
        let end = starts.look(&launched, &seen(&[]), NOW + 21 * 60);
        assert_eq!(end, ["i-2"]);
        starts
    }

    #[test]
    fn a_replacement_that_does_not_start_either_is_the_last() {
        let starts = gave_up();
        assert!(starts.gave_up(V));
        assert!(!starts.gave_up(Some("0.1.13")), "another version may start");
        let said = starts.problem(V, "Look there.").unwrap();
        assert!(said.contains("(i-1, i-2)"), "{said}");
        assert!(said.contains("only one an hour"), "{said}");
    }

    #[test]
    fn after_two_failed_starts_one_machine_an_hour_is_tried_when_none_is_left() {
        let starts = gave_up();
        let ended = NOW + 21 * 60;
        let hour = ended + 3600;
        assert_eq!(starts.allowed(V, &[], 3, hour - 1), 0);
        assert_eq!(starts.allowed(V, &[], 3, hour), 1);
        assert_eq!(starts.allowed(V, &[], 0, hour), 0, "nothing waits");
        assert_eq!(starts.allowed(V, &[machine("works", 90)], 3, hour), 0);
        // One that takes no more steps does not help the run.
        let leaving = [finishing("leaves", 90), of("0.1.13", "other")];
        assert_eq!(starts.allowed(V, &leaving, 3, hour), 1);
        assert_eq!(starts.allowed(Some("0.1.13"), &[], 3, ended), 3);
    }

    #[test]
    fn a_replacement_that_works_ends_the_matter() {
        let mut starts = replaced();
        // One that worked all along says nothing about new ones.
        starts.look(&[machine("old", 90)], &seen(&["old"]), NOW + 180);
        assert!(starts.problem(V, "").is_some());
        starts.look(&[machine("i-2", 0)], &seen(&["i-2"]), NOW + 240);
        assert_eq!(starts.problem(V, ""), None);
        assert!(!starts.gave_up(V) && starts.replacements.is_empty());
    }

    #[test]
    fn a_new_run_is_worth_another_try() {
        let mut starts = gave_up();
        let run = |at: i64| Seen {
            newest_run_ms: Some(at * 1000),
            ..Seen::default()
        };
        starts.look(&[], &run(NOW), NOW + 3600);
        assert!(starts.gave_up(V), "a run from before");
        starts.look(&[], &run(NOW + 3500), NOW + 3600);
        assert_eq!(starts, Starts::default());
    }
}
