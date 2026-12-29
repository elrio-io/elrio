//! `elrio compare` (ARCHITECTURE.md §16.6): two runs, step by step and file
//! by file, from their histories alone. It reads, and writes nothing.
//!
//! A step whose fingerprint is the same in both runs either gave the same
//! bytes, or "differs though nothing changed": it did not reproduce. A step
//! whose fingerprint differs is explained by [`identity_changes`], which the
//! reuse preview uses too.

use std::collections::{BTreeMap, BTreeSet};

use core_types::event::Event;
use core_types::identity::{ExecutorLock, TaskIdentity};
use core_types::ids::RunId;
use core_types::manifest::OutputManifest;
use core_types::spec::OutputKind;
use core_types::{Digest, Name, StepId};
use serde::Serialize;

use crate::eventlog::RunResult;
use crate::run::{Engine, EngineError, Result};

/// One way two task identities differ, in plain words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Change {
    /// The container image, or between a container and process mode.
    Program {
        a: String,
        b: String,
    },
    Command,
    /// An input's files, or its name, list or staging.
    Input {
        name: Name,
    },
    Param {
        name: Name,
        a: Option<String>,
        b: Option<String>,
    },
    Outputs,
    /// The sandbox or the identity rules themselves.
    Sandbox,
}

impl std::fmt::Display for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Program { a, b } => write!(f, "its program changed ({a} → {b})"),
            Self::Command => f.write_str("its command changed"),
            Self::Input { name } => write!(f, "its input {name} changed"),
            Self::Param { name, a, b } => {
                let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "unset".into());
                write!(f, "its param {name} changed ({} → {})", show(a), show(b))
            }
            Self::Outputs => f.write_str("its declared outputs changed"),
            Self::Sandbox => f.write_str("its sandbox changed"),
        }
    }
}

fn program(lock: &ExecutorLock) -> String {
    match lock {
        ExecutorLock::Container { image_digest, .. } => {
            let short = image_digest.split(':').next_back().unwrap_or(image_digest);
            format!("image {}", &short[..short.len().min(12)])
        }
        ExecutorLock::Process {} => "process mode".into(),
    }
}

/// What differs between two identities of the same step, empty if they are
/// the same. Settings outside the fingerprint, such as memory, never appear.
pub fn identity_changes(a: &TaskIdentity, b: &TaskIdentity) -> Vec<Change> {
    let mut out = Vec::new();
    if a.env_lock.executor != b.env_lock.executor {
        out.push(Change::Program {
            a: program(&a.env_lock.executor),
            b: program(&b.env_lock.executor),
        });
    } else if a.env_lock != b.env_lock || a.scheme != b.scheme {
        out.push(Change::Sandbox);
    }
    if a.command != b.command {
        out.push(Change::Command);
    }
    let names: BTreeSet<&Name> = a.inputs.keys().chain(b.inputs.keys()).collect();
    for name in names {
        if a.inputs.get(name) != b.inputs.get(name) {
            out.push(Change::Input { name: name.clone() });
        }
    }
    let params: BTreeSet<&Name> = a.params.keys().chain(b.params.keys()).collect();
    let show = |v: Option<&core_types::spec::ParamValue>| {
        v.map(|v| {
            serde_json::to_string(v)
                .unwrap_or_default()
                .trim_matches('"')
                .to_owned()
        })
    };
    for name in params {
        if a.params.get(name) != b.params.get(name) {
            out.push(Change::Param {
                name: name.clone(),
                a: show(a.params.get(name)),
                b: show(b.params.get(name)),
            });
        }
    }
    if a.outputs != b.outputs {
        out.push(Change::Outputs);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Same fingerprint, same bytes.
    Same,
    /// One run reused it from the other, or both from the same run.
    Reused,
    /// Its fingerprint differs: see `changes`.
    Differs,
    /// Same fingerprint, different bytes: it did not reproduce.
    DiffersThoughNothingChanged,
    OnlyInA,
    OnlyInB,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputComparison {
    pub a: Option<Digest>,
    pub b: Option<Digest>,
    pub same: bool,
    /// Signs that the output can never reproduce, such as its run's date.
    pub warnings: Vec<String>,
}

/// Settings that are not part of the fingerprint, as each run had them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Outside {
    pub cpus: Option<(u32, u32)>,
    pub memory_mb: Option<(u64, u64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepComparison {
    pub status: StepStatus,
    pub changes: Vec<Change>,
    pub outputs: BTreeMap<Name, OutputComparison>,
    /// The run each side's result was reused from, if it was.
    pub a_from: Option<RunId>,
    pub b_from: Option<RunId>,
    /// Differences outside the fingerprint, when there are any.
    pub outside: Option<Outside>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareReport {
    pub a: RunId,
    pub b: RunId,
    pub steps: BTreeMap<StepId, StepComparison>,
}

impl CompareReport {
    /// Whether both runs have the same steps and every one is the same.
    pub fn same(&self) -> bool {
        self.steps
            .values()
            .all(|s| matches!(s.status, StepStatus::Same | StepStatus::Reused))
    }
}

/// What a run asked for, by step: its latest attempt's CPUs and memory.
fn requested(events: &[core_types::event::LoggedEvent]) -> BTreeMap<StepId, (u32, u64)> {
    let mut out = BTreeMap::new();
    for e in events {
        if let Event::AttemptMeasured { step, usage, .. } = &e.event {
            out.insert(
                step.clone(),
                (usage.requested.cpus, usage.requested.memory_mb),
            );
        }
    }
    out
}

/// When a run started, in seconds since the Unix epoch.
fn started(events: &[core_types::event::LoggedEvent]) -> Option<u64> {
    events
        .iter()
        .find(|e| matches!(e.event, Event::RunStarted { .. }))
        .and_then(|e| u64::try_from(e.ts_ms / 1000).ok())
}

impl Engine {
    /// Compares two runs (ARCHITECTURE.md §16.6). Reads only.
    pub async fn compare(&self, a: RunId, b: RunId) -> Result<CompareReport> {
        let log = self.log();
        let mut sides = Vec::new();
        for run in [a, b] {
            let events = log.run_events(run).await?;
            if events.is_empty() {
                return Err(EngineError::RunNotFound(run));
            }
            let results: BTreeMap<StepId, RunResult> = log
                .run_results(run)
                .await?
                .into_iter()
                .map(|r| (r.step.clone(), r))
                .collect();
            sides.push((events, results));
        }
        let (events_b, results_b) = sides.pop().unwrap_or_default();
        let (events_a, results_a) = sides.pop().unwrap_or_default();
        let (req_a, req_b) = (requested(&events_a), requested(&events_b));
        let when_b = started(&events_b);

        let names: BTreeSet<&StepId> = results_a.keys().chain(results_b.keys()).collect();
        let mut steps = BTreeMap::new();
        for step in names {
            let (ra, rb) = (results_a.get(step), results_b.get(step));
            let (Some(ra), Some(rb)) = (ra, rb) else {
                let status = if ra.is_some() {
                    StepStatus::OnlyInA
                } else {
                    StepStatus::OnlyInB
                };
                steps.insert(
                    step.clone(),
                    StepComparison {
                        status,
                        changes: Vec::new(),
                        outputs: BTreeMap::new(),
                        a_from: ra.and_then(|r| r.from_run),
                        b_from: rb.and_then(|r| r.from_run),
                        outside: None,
                    },
                );
                continue;
            };
            let ma = self.manifest_in(a, &ra.manifest).await?;
            let mb = self.manifest_in(b, &rb.manifest).await?;
            let outputs = self.compare_outputs(b, &ma, &mb, when_b).await;
            let reused = rb.from_run == Some(a)
                || ra.from_run == Some(b)
                || (ra.from_run.is_some() && ra.from_run == rb.from_run);
            let changes = identity_changes(&ma.identity, &mb.identity);
            let status = if ra.task_hash != rb.task_hash {
                StepStatus::Differs
            } else if outputs.values().all(|o| o.same) {
                if reused {
                    StepStatus::Reused
                } else {
                    StepStatus::Same
                }
            } else {
                StepStatus::DiffersThoughNothingChanged
            };
            let outside = match (req_a.get(step), req_b.get(step)) {
                (Some(x), Some(y)) if x != y => Some(Outside {
                    cpus: (x.0 != y.0).then_some((x.0, y.0)),
                    memory_mb: (x.1 != y.1).then_some((x.1, y.1)),
                }),
                _ => None,
            };
            steps.insert(
                step.clone(),
                StepComparison {
                    status,
                    changes,
                    outputs,
                    a_from: ra.from_run,
                    b_from: rb.from_run,
                    outside,
                },
            );
        }
        Ok(CompareReport { a, b, steps })
    }

    async fn compare_outputs(
        &self,
        b: RunId,
        ma: &OutputManifest,
        mb: &OutputManifest,
        when_b: Option<u64>,
    ) -> BTreeMap<Name, OutputComparison> {
        let names: BTreeSet<&Name> = ma.outputs.keys().chain(mb.outputs.keys()).collect();
        let mut out = BTreeMap::new();
        for name in names {
            let (ea, eb) = (ma.outputs.get(name), mb.outputs.get(name));
            // Once normalisers exist, a known harmless difference is ignored.
            let key =
                |e: &core_types::manifest::OutputEntry| e.normalised_digest.unwrap_or(e.digest);
            let same = matches!((ea, eb), (Some(x), Some(y)) if key(x) == key(y));
            let mut warnings = Vec::new();
            if !same
                && let Some(eb) = eb
                && eb.kind == OutputKind::File
                && eb.size <= SCAN_LIMIT
                && let Ok(bytes) = self.run_blobs(b).read_verified(&eb.digest).await
            {
                warnings = warnings_for(&bytes, when_b.unwrap_or_else(now_secs));
            }
            out.insert(
                name.clone(),
                OutputComparison {
                    a: ea.map(|e| e.digest),
                    b: eb.map(|e| e.digest),
                    same,
                    warnings,
                },
            );
        }
        out
    }
}

/// Largest output scanned for warning patterns.
const SCAN_LIMIT: u64 = 64 * 1024 * 1024;

/// Signs in an output made at `when` (seconds since the Unix epoch) that it
/// can never reproduce: the date it was made, or a gzip header stamped then.
pub fn warnings_for(bytes: &[u8], when: u64) -> Vec<String> {
    let mut out = Vec::new();
    // gzip (RFC 1952) stores MTIME in bytes 4..8 (BGZF writes 0). Only one
    // near when it was made suggests the tool stamped the time; an old one is
    // usually inherited from an input (e.g. by concatenation).
    if bytes.len() >= 10 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mtime = u64::from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]));
        if mtime != 0 && when.abs_diff(mtime) < 2 * 86_400 {
            out.push("its gzip header records when it was made".into());
        }
    }
    let (y, m, d) = civil(when);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS[usize::try_from(m - 1).unwrap_or(0)];
    for pat in [
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}{m:02}{d:02}"),
        format!("{y:04}/{m:02}/{d:02}"),
        // C `asctime` style, e.g. "Oct 20" or "Oct  5".
        format!("{mon} {d:>2}"),
    ] {
        if contains(bytes, pat.as_bytes()) {
            out.push(format!("it contains the date of its run ({pat})"));
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The UTC date of `secs` (Howard Hinnant's civil-from-days algorithm).
pub(crate) fn civil(secs: u64) -> (i64, u32, u32) {
    let z = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_on_gzip_mtime_and_the_runs_date() {
        let now = now_secs();
        let stamp = u32::try_from(now).unwrap().to_le_bytes();
        let gz = [
            0x1f, 0x8b, 8, 0, stamp[0], stamp[1], stamp[2], stamp[3], 0, 3,
        ];
        assert_eq!(
            warnings_for(&gz, now),
            ["its gzip header records when it was made"]
        );
        let old = [0x1f, 0x8b, 8, 0, 1, 2, 3, 4, 0, 3];
        assert!(
            warnings_for(&old, now).is_empty(),
            "an inherited old MTIME is not flagged"
        );
        let bgzf = [0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 0xff];
        assert!(warnings_for(&bgzf, now).is_empty());

        let (y, m, day) = civil(now);
        let vcf = format!("##fileDate={y:04}{m:02}{day:02}\n");
        assert_eq!(warnings_for(vcf.as_bytes(), now).len(), 1);
        // A date compares with the run's own date, not today's.
        assert!(warnings_for(vcf.as_bytes(), now - 10 * 86_400).is_empty());

        let months = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let asctime = format!(
            "Date=Tue {} {day:>2} 14:01:49 {y}",
            months[(m - 1) as usize]
        );
        assert_eq!(warnings_for(asctime.as_bytes(), now).len(), 1);
    }

    #[test]
    fn civil_date_is_sane() {
        let (y, m, d) = civil(now_secs());
        assert!(y >= 2025 && (1..=12).contains(&m) && (1..=31).contains(&d));
        assert_eq!(civil(0), (1970, 1, 1));
    }
}
