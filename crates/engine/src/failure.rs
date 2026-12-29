//! Naming a failed attempt's cause (ARCHITECTURE.md §6.4): out of disk, or
//! the tool's own last error line, from the evidence on the machine that
//! ran it. Out of memory and out of time come from the executor, and a
//! reclaimed machine from the queue (§14.3).

use std::path::Path;

use core_types::event::FailureReason;

/// The operating system's message for ENOSPC, which every tool prints the
/// same way because it comes from `strerror`.
const NO_SPACE: &str = "No space left on device";

/// Words that make a log line read like an error, in any case.
const ERROR_WORDS: &[&str] = &[
    "error",
    "fatal",
    "exception",
    "failed",
    "cannot",
    "invalid",
    "denied",
    "not found",
    "no such file",
];

/// Characters of a quoted error line.
const LINE_LIMIT: usize = 200;

/// Space on the filesystem holding an attempt's folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

impl Disk {
    /// Less than 1% of it is free.
    fn nearly_full(self) -> bool {
        self.free_bytes.saturating_mul(100) < self.total_bytes
    }
}

/// What a failed attempt left behind.
#[derive(Debug, Clone, Copy, Default)]
pub struct Evidence<'a> {
    /// The end of its stderr, then of its stdout.
    pub logs: &'a [&'a str],
    pub disk: Option<Disk>,
    pub scratch_peak_bytes: Option<u64>,
}

/// The cause to record for `reason`. Out of disk wins over the symptoms it
/// causes (an exit code, a signal, a missing or wrong output); out of
/// memory, out of time and elrio's own errors are kept as they are.
pub fn name_cause(reason: FailureReason, ev: &Evidence<'_>) -> FailureReason {
    let symptom = matches!(
        reason,
        FailureReason::Exited { .. }
            | FailureReason::Signalled { .. }
            | FailureReason::MissingOutput { .. }
            | FailureReason::WrongOutputKind { .. }
    );
    if !symptom {
        return reason;
    }
    let in_log = ev.logs.iter().any(|l| l.contains(NO_SPACE));
    if in_log || ev.disk.is_some_and(Disk::nearly_full) {
        return FailureReason::OutOfDisk {
            scratch_peak_mb: ev.scratch_peak_bytes.map(|b| b >> 20),
            free_mb: ev.disk.map(|d| d.free_bytes >> 20),
        };
    }
    match reason {
        FailureReason::Exited { code, last_error } => FailureReason::Exited {
            code,
            last_error: last_error.or_else(|| ev.logs.iter().find_map(|l| last_error_line(l))),
        },
        other => other,
    }
}

/// The last line of `log` that reads like an error, trimmed and cut to
/// [`LINE_LIMIT`] characters.
pub fn last_error_line(log: &str) -> Option<String> {
    let line = log.lines().rev().map(str::trim).find(|line| {
        let lower = line.to_lowercase();
        ERROR_WORDS.iter().any(|w| lower.contains(w))
    })?;
    let mut cut: String = line.chars().take(LINE_LIMIT).collect();
    if cut.len() < line.len() {
        cut.push('…');
    }
    Some(cut)
}

/// Free and total space on the filesystem holding `path`, if it can be read.
// `statvfs`'s field types differ by platform (u32 block counts on macOS,
// u64 on Linux), so a conversion that is needed on one is useless on the other.
#[allow(clippy::useless_conversion)]
pub fn disk_of(path: &Path) -> Option<Disk> {
    let s = nix::sys::statvfs::statvfs(path).ok()?;
    let unit = u64::from(s.fragment_size());
    Some(Disk {
        free_bytes: u64::from(s.blocks_available()).saturating_mul(unit),
        total_bytes: u64::from(s.blocks()).saturating_mul(unit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::Name;

    const ROOMY: Disk = Disk {
        free_bytes: 50 << 30,
        total_bytes: 100 << 30,
    };

    fn exited(code: i32) -> FailureReason {
        FailureReason::Exited {
            code,
            last_error: None,
        }
    }

    #[test]
    fn the_real_cause_wins_over_its_symptoms() {
        let full = Evidence {
            logs: &["sort: write failed: /tmp/x: No space left on device"],
            disk: Some(ROOMY),
            scratch_peak_bytes: Some(61_200 << 20),
        };
        let out_of_disk = FailureReason::OutOfDisk {
            scratch_peak_mb: Some(61_200),
            free_mb: Some(50 << 10),
        };
        let missing = FailureReason::MissingOutput {
            output: "bam".parse::<Name>().unwrap(),
        };
        // Out of disk beats an exit code, a signal and a missing output.
        for symptom in [exited(1), FailureReason::Signalled { signal: 6 }, missing] {
            assert_eq!(name_cause(symptom, &full), out_of_disk);
        }
        // Out of memory and out of time are already the real cause.
        let oom = FailureReason::OutOfMemory { limit_mb: 8000 };
        assert_eq!(name_cause(oom.clone(), &full), oom);
        assert_eq!(
            name_cause(FailureReason::TimedOut, &full),
            FailureReason::TimedOut
        );
        // Without evidence of a full disk, a tool error stays a tool error.
        let quiet = Evidence {
            disk: Some(ROOMY),
            ..Evidence::default()
        };
        assert_eq!(name_cause(exited(1), &quiet), exited(1));
    }

    #[test]
    fn the_last_error_line_is_quoted() {
        let log =
            "loading index\nERROR: the index was built for a different salmon version\nexiting\n";
        assert_eq!(
            last_error_line(log).as_deref(),
            Some("ERROR: the index was built for a different salmon version")
        );
        // The last of several, in any case.
        assert_eq!(
            last_error_line("Error: first\n  fatal: second  \ndone").as_deref(),
            Some("fatal: second")
        );
        assert_eq!(last_error_line("all good\nfinished\n"), None);
        let long = format!("error: {}", "x".repeat(500));
        let cut = last_error_line(&long).unwrap();
        assert_eq!(cut.chars().count(), LINE_LIMIT + 1);
        assert!(cut.ends_with('…'));
        // stderr is read before stdout.
        let ev = Evidence {
            logs: &["error: from stderr", "error: from stdout"],
            disk: Some(ROOMY),
            scratch_peak_bytes: None,
        };
        assert_eq!(
            name_cause(exited(1), &ev),
            FailureReason::Exited {
                code: 1,
                last_error: Some("error: from stderr".into())
            }
        );
    }
}
