//! Container figures (ARCHITECTURE.md §6.4). On Linux with Docker's systemd
//! cgroup driver, each attempt's container gets its own slice, whose
//! `memory.peak`, `cpu.stat` and `memory.events` outlive the container and so
//! give exact final figures. Elsewhere, `docker stats` is sampled.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use core_types::usage::Figure;

use crate::meter::{Live, Probe};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// How container usage is measured on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Slice,
    Sampled,
}

/// The slice mode needs Linux, cgroup v2 on this host, and the systemd driver.
pub(crate) fn detect(program: &Path) -> Mode {
    if !cfg!(target_os = "linux") || !Path::new(CGROUP_ROOT).join("cgroup.controllers").exists() {
        return Mode::Sampled;
    }
    let out = std::process::Command::new(program)
        .args(["info", "--format", "{{.CgroupDriver}} {{.CgroupVersion}}"])
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "systemd 2" => Mode::Slice,
        _ => Mode::Sampled,
    }
}

/// One attempt's slice. dockerd creates it from `--cgroup-parent`.
#[derive(Debug, Clone)]
pub(crate) struct Slice {
    pub name: String,
    dir: PathBuf,
}

impl Slice {
    /// `id` must contain no `-`: systemd reads a dash as nesting.
    pub(crate) fn new(id: &str) -> Self {
        let name = format!("elrio-{id}.slice");
        let dir = Path::new(CGROUP_ROOT).join("elrio.slice").join(&name);
        Self { name, dir }
    }

    fn file(&self, f: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(f)).ok()
    }

    fn number(&self, f: &str) -> Option<u64> {
        self.file(f)?.trim().parse().ok()
    }

    fn field(&self, f: &str, key: &str) -> Option<u64> {
        self.file(f)?.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == key).then(|| v.trim().parse().ok())?
        })
    }

    /// Exact figures so far; empty until the container has started.
    pub(crate) fn read(&self) -> Live {
        Live {
            memory_bytes: self.number("memory.current").map(Figure::exact),
            memory_peak_bytes: self.number("memory.peak").map(Figure::exact),
            memory_in_use_bytes: self.in_use().map(Figure::sampled),
            memory_in_use_peak_bytes: None,
            cpu_usec: self.field("cpu.stat", "usage_usec").map(Figure::exact),
        }
    }

    /// Memory without the file cache the kernel would free before an OOM
    /// kill, from `memory.stat` alone.
    fn in_use(&self) -> Option<u64> {
        in_use(&self.file("memory.stat")?)
    }

    pub(crate) fn oom_killed(&self) -> bool {
        self.field("memory.events", "oom_kill")
            .is_some_and(|n| n > 0)
    }

    /// Removes the empty slice. Needs root; without it the slice stays,
    /// holding no processes or memory, until the machine restarts.
    pub(crate) fn stop(&self) {
        static WARNED: AtomicBool = AtomicBool::new(false);
        let ok = std::process::Command::new("systemctl")
            .args(["stop", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok && !WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(slice = %self.name, "cannot stop container slices (not root?); empty ones stay until reboot");
        }
    }
}

/// Memory in use from `memory.stat`: the step's own memory (`anon`), the
/// kernel's memory for it, network buffers, and tmpfs and shared memory
/// (`shmem`), which cannot be freed with no swap. Never `memory.current`
/// less `file`: `memory.current` is exact but `memory.stat` is refreshed
/// lazily, so mixing them can count fresh file cache as in use. `None`
/// without `anon`.
fn in_use(stat: &str) -> Option<u64> {
    let field = |key: &str| {
        stat.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == key).then(|| v.trim().parse::<u64>().ok())?
        })
    };
    // `kernel` (Linux 5.18 and later) sums the kernel's parts; older
    // kernels list them only one by one.
    let kernel = field("kernel").unwrap_or_else(|| {
        ["slab", "kernel_stack", "pagetables", "percpu"]
            .iter()
            .filter_map(|k| field(k))
            .sum()
    });
    let rest: u64 = ["shmem", "sock"].iter().filter_map(|k| field(k)).sum();
    Some(field("anon")?.saturating_add(kernel).saturating_add(rest))
}

/// Samples `docker stats`: memory now, and CPU time estimated as the CPU
/// percentage times the time since the last sample.
pub(crate) fn stats_probe(program: PathBuf, container: String) -> Probe {
    let last: Mutex<(Option<Instant>, u64)> = Mutex::new((None, 0));
    Arc::new(move || {
        let out = std::process::Command::new(&program)
            .args([
                "stats",
                "--no-stream",
                "--format",
                "{{.MemUsage}}|{{.CPUPerc}}",
            ])
            .arg(&container)
            .stderr(Stdio::null())
            .output();
        let text = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            _ => return Live::default(),
        };
        let (mem, cpu) = text.trim().split_once('|').unwrap_or(("", ""));
        let memory = mem.split('/').next().and_then(parse_size);
        let mut state = last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if let (Some(prev), Some(hundredths)) = (state.0, parse_percent_hundredths(cpu)) {
            let usec = u64::try_from(now.duration_since(prev).as_micros()).unwrap_or(u64::MAX);
            state.1 = state
                .1
                .saturating_add(hundredths.saturating_mul(usec) / 10_000);
        }
        state.0 = Some(now);
        Live {
            memory_bytes: memory.map(Figure::sampled),
            memory_peak_bytes: None,
            // Docker has already left out inactive file cache.
            memory_in_use_bytes: memory.map(Figure::sampled),
            memory_in_use_peak_bytes: None,
            cpu_usec: Some(Figure::sampled(state.1)),
        }
    })
}

/// `"12.5MiB"` as bytes. Docker prints binary (`KiB`) and decimal (`kB`)
/// units.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = s.split_at(split);
    let unit_bytes: u64 = match unit {
        "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        "kB" | "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        _ => return None,
    };
    let (whole, frac) = num.split_once('.').unwrap_or((num, ""));
    let whole: u64 = whole.parse().ok()?;
    // Up to three decimals, in whole numbers.
    let digits: String = frac.chars().take(3).collect();
    let scale = 10u64.pow(u32::try_from(digits.len()).ok()?);
    let frac: u64 = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    Some(whole * unit_bytes + frac * unit_bytes / scale)
}

/// `"12.34%"` as 1234.
fn parse_percent_hundredths(s: &str) -> Option<u64> {
    let s = s.trim().strip_suffix('%')?;
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut frac: String = frac.chars().take(2).collect();
    while frac.len() < 2 {
        frac.push('0');
    }
    Some(whole.parse::<u64>().ok()? * 100 + frac.parse::<u64>().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_stats_figures_parse() {
        assert_eq!(parse_size("1.5MiB"), Some(3 << 19));
        assert_eq!(parse_size("512B"), Some(512));
        assert_eq!(parse_size("2kB"), Some(2_000));
        assert_eq!(
            parse_size("7.625GiB"),
            Some(7 * (1 << 30) + 625 * (1 << 30) / 1000)
        );
        assert_eq!(parse_size("bogus"), None);
        assert_eq!(parse_percent_hundredths("12.34%"), Some(1234));
        assert_eq!(parse_percent_hundredths("250.5%"), Some(25050));
        assert_eq!(parse_percent_hundredths("0.00%"), Some(0));
        assert_eq!(parse_percent_hundredths("--"), None);
    }

    #[test]
    fn a_slice_name_has_no_dashes_but_the_prefix() {
        let s = Slice::new("01jabc");
        assert_eq!(s.name, "elrio-01jabc.slice");
        assert!(s.dir.ends_with("elrio.slice/elrio-01jabc.slice"));
    }

    #[test]
    fn memory_in_use_leaves_out_file_cache_but_keeps_shared_memory() {
        let mib = 1 << 20;
        let stat = "anon 1048576\nfile 629145600\nkernel 2097152\nshmem 10485760\nsock 0\n";
        assert_eq!(in_use(stat), Some(mib + 2 * mib + 10 * mib));
        // A kernel before 5.18 has no `kernel` line.
        let old = "anon 1048576\nfile 629145600\nslab 1048576\nkernel_stack 16384\npagetables 49152\npercpu 0\nshmem 0\n";
        assert_eq!(in_use(old), Some(mib + mib + 16384 + 49152));
        assert_eq!(in_use(""), None);
    }
}
