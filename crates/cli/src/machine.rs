//! What the server machine of an install on AWS tells `elrio` through small
//! files (ARCHITECTURE.md §14.7): that `elrio cloud upgrade` is about
//! to replace the machine, and that AWS starts no worker machine. Elsewhere
//! neither file exists.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Where the files are, unless `ELRIO_RUN_DIR` names another folder. A
/// machine that starts again starts without them.
pub const RUN_DIR: &str = "/run/elrio";
/// While it is fresh, new runs wait: an upgrade is replacing this
/// machine, or getting the bucket ready to keep deleted files.
pub const HELD: &str = "launches-held";
/// How long `HELD` lasts unless it is renewed, so that an upgrade whose
/// laptop went away does not hold runs for ever.
pub const HELD_FOR: Duration = Duration::from_secs(15 * 60);
/// How far ahead `HELD` is dated once AWS is replacing the machine: AWS
/// carries on without the laptop, so the hold must last without it too.
pub const HELD_FOR_THE_CHANGE: Duration = Duration::from_secs(2 * 60 * 60);
/// The start of the names of the files written by the worker pool each minute
/// that work waits, one for each elrio version, or by `elrio run` when the
/// pool's program fails without a word. Runs from before there was one for
/// each version write the one without.
const POOL_STATUS: &str = "pool-status";
/// After this long, the worker pool's word no longer says how things are.
const STATUS_FOR: Duration = Duration::from_secs(5 * 60);

pub fn run_dir() -> PathBuf {
    std::env::var_os("ELRIO_RUN_DIR").map_or_else(|| PathBuf::from(RUN_DIR), PathBuf::from)
}

fn file(name: &str) -> PathBuf {
    run_dir().join(name)
}

/// Writes a small file whole, so that nobody reads half of it. Several
/// processes may each do this at once.
pub fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&new, bytes)?;
    std::fs::rename(&new, path)
}

fn status_file(version: Option<&str>) -> String {
    let plain = |v: &&str| {
        let ok = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
        !v.is_empty() && v.chars().all(ok)
    };
    match version.filter(plain) {
        Some(v) => format!("{POOL_STATUS}-{v}.json"),
        None => format!("{POOL_STATUS}.json"),
    }
}

/// Keeps in `dir` whether the worker pool can start machines for runs on
/// `version`, for `elrio serve`.
pub fn keep_pool_status(
    dir: &Path,
    version: Option<&str>,
    problem: Option<String>,
) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let said = Status {
        at: now.as_secs(),
        problem,
    };
    replace(&dir.join(status_file(version)), &serde_json::to_vec(&said)?)
}

/// Whether new runs wait for the upgrade that is replacing this machine.
pub fn launches_held() -> bool {
    std::fs::metadata(file(HELD)).is_ok_and(|m| holds(&m, SystemTime::now()))
}

/// Whether the file `HELD` holds runs at `now`. One dated ahead does too.
pub fn holds(held: &std::fs::Metadata, now: SystemTime) -> bool {
    held.modified()
        .is_ok_and(|t| now.duration_since(t).unwrap_or_default() < HELD_FOR)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Status {
    at: u64,
    problem: Option<String>,
}

/// Says that the worker pool's program, started at `started`, failed, unless
/// it said why itself.
pub fn pool_failed(status: std::process::ExitStatus, started: SystemTime) {
    tokio::task::spawn_blocking(move || {
        if let Err(e) = keep_failure(status, started) {
            tracing::warn!(error = %e, "could not say that the worker pool failed");
        }
    });
}

fn keep_failure(status: std::process::ExitStatus, started: SystemTime) -> std::io::Result<()> {
    let version = Some(core_types::VERSION);
    let path = file(&status_file(version));
    if std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .is_ok_and(|said| said >= started)
    {
        return Ok(());
    }
    let problem = format!(
        "The program on the server machine that starts worker machines failed ({status}). \
         Why is in the run's log there. elrio tries again every minute."
    );
    keep_pool_status(&run_dir(), version, Some(problem))
}

/// Why no worker machine can start for a run on `version`, if the worker
/// pool said so lately.
pub fn no_workers(version: Option<&str>) -> Option<String> {
    let fresh = |version| {
        let said = std::fs::read(file(&status_file(version))).ok()?;
        let s: Status = serde_json::from_slice(&said).ok()?;
        let at = std::time::UNIX_EPOCH + Duration::from_secs(s.at);
        (at.elapsed().unwrap_or_default() < STATUS_FOR).then_some(s)
    };
    version
        .and_then(|v| fresh(Some(v)))
        .or_else(|| fresh(None))?
        .problem
}
