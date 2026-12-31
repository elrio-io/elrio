//! The worker pool (ARCHITECTURE.md §14.3): starts worker machines for the
//! steps that wait, and ends those past their time or on which elrio never
//! ran. What every cloud does differently is behind [`Machines`], one small
//! part for each; everything here is the same on all of them.
//!
//! `elrio run --workers` runs `elrio pool scale` as its scale hook, a process
//! of its own, so that an upgrade also mends it for runs that started before.
//! `elrio serve` looks after the machines when no run does ([`tend`]).

mod aws;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use engine::machines::Seen;
use serde::{Deserialize, Serialize};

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
        /// The CPUs that all unfinished steps ask for.
        #[arg(long, env = "ELRIO_OUTSTANDING_CPUS", default_value_t = 0)]
        cpus: u64,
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
    cpus_per_worker: u64,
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

/// A machine that is starting or running.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Machine {
    /// Also its worker's id.
    id: String,
    /// Unix time, in seconds.
    launched: i64,
    /// None for one launched by hand without a version.
    version: Option<String>,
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
    /// Launches up to `count` machines whose workers run `version`.
    async fn launch(&self, count: u64, version: Option<&str>) -> Result<Launched>;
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

/// How many workers to grow to.
#[derive(Debug, Clone, Copy)]
enum Want {
    /// As many as run steps that ask for this many CPUs, those already
    /// running included.
    Cpus(u64),
    /// This many, asked for by hand.
    Workers(u64),
}

/// The machines left after a look, and what those that are leaving still run.
struct Swept {
    launched: Vec<Machine>,
    /// By machine, the CPUs that its steps ask for.
    leaving: BTreeMap<String, u64>,
}

impl Swept {
    /// The CPUs for which machines that take steps are needed, of the `cpus`
    /// that all steps of `version` ask for: what a leaving machine runs needs
    /// no other.
    fn to_place(&self, cpus: u64, version: Option<&str>) -> u64 {
        let of = |m: &&Machine| m.version.as_deref() == version;
        let there = self.launched.iter().filter(of);
        let there: u64 = there.filter_map(|m| self.leaving.get(&m.id)).sum();
        cpus.saturating_sub(there)
    }
}

/// Workers needed to run what is waiting, within the limit.
fn wanted(cpus: u64, cfg: &Config) -> u64 {
    cpus.div_ceil(cfg.cpus_per_worker.max(1))
        .min(cfg.max_workers)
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
        let mut leaving = BTreeMap::new();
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
                m.finishing |= seen.leaving.contains_key(&m.id);
            }
            leaving = seen.leaving;
            *starts = after;
            self.keep(starts)?;
        } else if !starts.missing.is_empty() {
            // The workers may not have reached the database either, so they
            // are missing only from when it can say again.
            starts.missing.clear();
            self.keep(starts)?;
        }
        Ok(Swept { launched, leaving })
    }

    /// Launches what is missing of the workers wanted; why no machine is at
    /// work, if elrio knows.
    async fn grow_to(&self, want: Want, version: Option<&str>) -> Result<Option<String>> {
        let by_hand = matches!(want, Want::Workers(_));
        let _turn = self.turn().await?;
        let mut starts = self.starts();
        let swept = self.sweep(&mut starts).await?;
        let want = match want {
            Want::Cpus(cpus) => wanted(swept.to_place(cpus, version), &self.cfg),
            Want::Workers(n) => n.min(self.cfg.max_workers),
        };
        let launched = swept.launched;
        if by_hand {
            starts.failed.retain(|f| f.version.as_deref() != version);
        }
        let failed = starts.problem(version, self.machines.how_to_see_why());
        let n = to_launch(&launched, version, want, self.cfg.max_workers);
        let n = starts.allowed(version, &launched, n, now());
        if n == 0 {
            return Ok(failed);
        }
        eprintln!(
            "elrio pool: {} workers, want {want} of {}",
            launched.len(),
            version.unwrap_or("any version")
        );
        let got = self.machines.launch(n, version).await?;
        eprintln!(
            "elrio pool: launched {} of {n}: {}",
            got.ids.len(),
            got.ids.join(" ")
        );
        if failed.is_some() || by_hand {
            if failed.is_some() {
                if starts.gave_up(version) && !got.ids.is_empty() {
                    let version = version.unwrap_or_default().to_owned();
                    starts.tried.insert(version, now());
                }
                starts.replacements.extend(got.ids.iter().cloned());
            }
            self.keep(&starts)?;
        }
        self.wait_until_listed(&got.ids).await;
        Ok(match launched.is_empty() {
            // Nothing can start at all: that is what to say first.
            true => got.problem.or(failed),
            false => failed,
        })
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
    async fn scale(&self, cpus: u64, version: Option<&str>) -> Result<()> {
        let got = self.grow_to(Want::Cpus(cpus), version).await;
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
    let cfg: Config = serde_json::from_slice(&text)
        .with_context(|| format!("{} is not the worker pool's settings", path.display()))?;
    let machines = aws::Ec2::new(cfg.aws.clone(), cfg.cpus_per_worker, cfg.max_workers)?;
    Ok(Pool {
        cfg,
        machines,
        dir: crate::machine::run_dir(),
        db: db.to_owned(),
    })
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
        PoolAction::Scale { cpus, version } => {
            pool.scale(*cpus, of(version).as_deref()).await?;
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
                    "{} {since} {} {}",
                    m.id,
                    m.version.as_deref().unwrap_or("-"),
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
            "subnets": ["subnet-a", "subnet-b"], "instance_types": ["m6i.2xlarge", "m6a.2xlarge"],
            "cpus_per_worker": 8, "max_workers": 4, "max_age_hours": 24, "max_busy_hours": 72,
        });
        for (k, v) in json.as_object().unwrap() {
            all[k] = v.clone();
        }
        serde_json::from_value(all).unwrap()
    }

    fn machine(id: &str, minutes: i64) -> Machine {
        Machine {
            id: id.into(),
            launched: NOW - minutes * 60,
            version: Some("0.1.12".into()),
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

    #[test]
    fn the_workers_wanted_round_up_within_the_limit() {
        let cfg = cfg(serde_json::json!({}));
        let got: Vec<u64> = [0, 1, 8, 9, 34].map(|cpus| wanted(cpus, &cfg)).into();
        assert_eq!(got, [0, 1, 1, 2, 4]);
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
            launched: vec![finishing("leaves", 90), of("0.1.13", "other")],
            leaving: [("leaves", 4), ("other", 2), ("gone", 1)]
                .map(|(id, cpus)| (id.to_owned(), cpus))
                .into(),
        };
        // The steps of a machine that is gone will need another.
        assert_eq!(swept.to_place(16, V), 12);
        assert_eq!(swept.to_place(16, Some("0.1.13")), 14);
        assert_eq!(swept.to_place(3, V), 0);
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
