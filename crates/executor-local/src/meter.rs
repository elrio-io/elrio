//! Readings while an attempt runs (ARCHITECTURE.md §6.4). Both executors
//! share this: it walks the attempt's `out/` and `tmp/` for scratch disk,
//! asks the executor's probe for memory and CPU, and sends a reading every
//! interval and a last one when the command has stopped.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_types::exec::ExecRequest;
use core_types::usage::{Figure, Reading};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// Memory and CPU as an executor sees them at one moment.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Live {
    pub memory_bytes: Option<Figure>,
    /// The peak so far, when the executor can read one; otherwise the meter
    /// keeps the highest `memory_bytes` seen.
    pub memory_peak_bytes: Option<Figure>,
    /// Memory without file cache now. The meter keeps the highest seen.
    pub memory_in_use_bytes: Option<Figure>,
    /// A peak without file cache, when the executor has one (`ru_maxrss`).
    pub memory_in_use_peak_bytes: Option<Figure>,
    pub cpu_usec: Option<Figure>,
}

/// Reads the executor's live figures. Called off the async runtime.
pub(crate) type Probe = Arc<dyn Fn() -> Live + Send + Sync>;

#[derive(Debug)]
struct State {
    start: Instant,
    scratch_now: Option<u64>,
    scratch_peak: Option<u64>,
    memory_peak: Option<Figure>,
    memory_in_use_peak: Option<Figure>,
    live: Live,
}

impl State {
    fn record_scratch(&mut self, bytes: u64) {
        self.scratch_now = Some(bytes);
        self.scratch_peak = Some(self.scratch_peak.map_or(bytes, |p| p.max(bytes)));
    }

    fn record_live(&mut self, live: Live) {
        self.memory_peak = highest(
            self.memory_peak,
            live.memory_peak_bytes.or(live.memory_bytes),
        );
        self.memory_in_use_peak = highest(
            self.memory_in_use_peak,
            live.memory_in_use_peak_bytes.or(live.memory_in_use_bytes),
        );
        // A figure the executor no longer has (a stopped container's
        // `docker stats`) keeps its last value.
        self.live = Live {
            memory_bytes: live.memory_bytes.or(self.live.memory_bytes),
            memory_peak_bytes: live.memory_peak_bytes.or(self.live.memory_peak_bytes),
            memory_in_use_bytes: live.memory_in_use_bytes.or(self.live.memory_in_use_bytes),
            memory_in_use_peak_bytes: live
                .memory_in_use_peak_bytes
                .or(self.live.memory_in_use_peak_bytes),
            cpu_usec: live.cpu_usec.or(self.live.cpu_usec),
        };
    }

    fn reading(&self) -> Reading {
        Reading {
            elapsed_ms: u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX),
            cpu_usec: self.live.cpu_usec,
            memory_bytes: self.live.memory_bytes,
            memory_peak_bytes: self.memory_peak,
            memory_in_use_bytes: self.live.memory_in_use_bytes,
            memory_in_use_peak_bytes: self.memory_in_use_peak,
            scratch_bytes: self.scratch_now.map(Figure::sampled),
            scratch_peak_bytes: self.scratch_peak.map(Figure::sampled),
        }
    }
}

/// The higher of two figures; a tie keeps the newer one.
fn highest(old: Option<Figure>, new: Option<Figure>) -> Option<Figure> {
    match (old, new) {
        (Some(old), Some(new)) => Some(if new.value >= old.value { new } else { old }),
        (old, new) => new.or(old),
    }
}

/// Takes readings until [`Meter::finish`].
#[derive(Debug)]
pub(crate) struct Meter {
    state: Arc<Mutex<State>>,
    tx: watch::Sender<Reading>,
    workdir: PathBuf,
    ticker: JoinHandle<()>,
}

impl Meter {
    /// Starts the clock and the readings. Call just before the command starts.
    pub(crate) fn start(req: &ExecRequest, probe: Probe) -> Self {
        let state = Arc::new(Mutex::new(State {
            start: Instant::now(),
            scratch_now: None,
            scratch_peak: None,
            memory_peak: None,
            memory_in_use_peak: None,
            live: Live::default(),
        }));
        let ticker = tokio::spawn(tick(
            state.clone(),
            req.usage.clone(),
            req.workdir.clone(),
            req.reading_interval,
            probe,
        ));
        Self {
            state,
            tx: req.usage.clone(),
            workdir: req.workdir.clone(),
            ticker,
        }
    }

    /// Stops the readings and sends the last one, with the executor's final
    /// figures. Call once the command has stopped and before returning.
    pub(crate) async fn finish(self, last: Live) {
        self.ticker.abort();
        // Wait until it has stopped, so no reading can follow the last one.
        let _ = self.ticker.await;
        let bytes = walk_off_runtime(self.workdir).await;
        let reading = {
            let mut s = lock(&self.state);
            if let Some(b) = bytes {
                s.record_scratch(b);
            }
            s.record_live(last);
            s.reading()
        };
        self.tx.send_replace(reading);
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    // A panic while holding the lock leaves plain numbers behind, which are
    // still fine to read.
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn tick(
    state: Arc<Mutex<State>>,
    tx: watch::Sender<Reading>,
    workdir: PathBuf,
    interval: Duration,
    probe: Probe,
) {
    loop {
        tokio::time::sleep(interval).await;
        // One walk at a time: a slow walk delays the next reading instead
        // of overlapping it.
        let bytes = walk_off_runtime(workdir.clone()).await;
        let p = probe.clone();
        let live = tokio::task::spawn_blocking(move || p())
            .await
            .unwrap_or_default();
        let reading = {
            let mut s = lock(&state);
            if let Some(b) = bytes {
                s.record_scratch(b);
            }
            s.record_live(live);
            s.reading()
        };
        tx.send_replace(reading);
    }
}

async fn walk_off_runtime(workdir: PathBuf) -> Option<u64> {
    tokio::task::spawn_blocking(move || scratch_bytes(&workdir))
        .await
        .ok()
}

/// Bytes on disk under `out/` and `tmp/`, counting each hard-linked file
/// once. The staged inputs in `in/` never count.
pub(crate) fn scratch_bytes(workdir: &Path) -> u64 {
    let mut seen = BTreeSet::new();
    ["out", "tmp"]
        .iter()
        .map(|sub| dir_bytes(&workdir.join(sub), &mut seen))
        .sum()
}

fn dir_bytes(dir: &Path, seen: &mut BTreeSet<(u64, u64)>) -> u64 {
    // Files can vanish while the step runs; whatever is gone counts as 0.
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            total += dir_bytes(&entry.path(), seen);
        } else if meta.is_file() && (meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino()))) {
            total += meta.blocks() * 512;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_links_are_counted_once() {
        let d = tempfile::tempdir().unwrap();
        for sub in ["in", "out", "tmp"] {
            std::fs::create_dir_all(d.path().join(sub)).unwrap();
        }
        std::fs::write(d.path().join("out/a"), vec![1u8; 1 << 20]).unwrap();
        let once = scratch_bytes(d.path());
        std::fs::hard_link(d.path().join("out/a"), d.path().join("tmp/b")).unwrap();
        assert_eq!(scratch_bytes(d.path()), once);
        assert!(once >= 1 << 20);
    }
}
