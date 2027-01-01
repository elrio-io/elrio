//! What people and agents did to a run (ARCHITECTURE.md §15): who started
//! it, titled it, moved it, signed it off or asked it to stop, read from its
//! history. A sign-off that a later one replaced is still in it.

use core_types::event::{Event, LoggedEvent, Verdict};
use core_types::ids::RunId;
use core_types::project::{AnalysisNumber, ProjectKey, RunNumber};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The kinds of event that are something somebody did.
pub const KINDS: &[&str] = &[
    "run_started",
    "run_filed",
    "run_titled",
    "run_signed_off",
    "run_stop_asked",
    "run_cleanup_started",
];

/// What people and agents did to a run, newest first
/// (`GET /api/v1/runs/{run}/history`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunHistory {
    pub deeds: Vec<Deed>,
    /// The numbers of the other runs it names, of those the caller sees.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub numbers: BTreeMap<RunId, RunNumber>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Deed {
    /// Its place in the run's history.
    pub seq: i64,
    /// Milliseconds since the Unix epoch.
    pub ts_ms: i64,
    /// Who did it. Absent in older histories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Actor>,
    /// Who agreed, when an agent asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<Actor>,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum What {
    Started,
    /// Filed in an analysis, in a project, or in neither.
    Filed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        analysis: Option<AnalysisNumber>,
        /// It went to a project that the caller does not see, so neither the
        /// project nor the analysis is given.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    /// Given a title, or none.
    Titled {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    SignedOff {
        verdict: Verdict,
    },
    StopAsked,
    /// Its intermediate files were deleted, by a person or, with
    /// `after_days`, by its project's setting.
    CleanedUp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_days: Option<u32>,
        bytes: u64,
    },
}

/// The deeds among a run's events, newest first. `sees` says whether the
/// caller sees a project.
pub fn deeds(events: Vec<LoggedEvent>, sees: impl Fn(&ProjectKey) -> bool) -> Vec<Deed> {
    let deed = |e: LoggedEvent| {
        let (by, approved_by, what) = match e.event {
            Event::RunStarted {
                started_by,
                approved_by,
                ..
            } => (started_by, approved_by, What::Started),
            Event::RunFiled {
                project,
                analysis,
                by,
            } => {
                let hidden = project.as_ref().is_some_and(|p| !sees(p));
                let what = What::Filed {
                    project: project.filter(|_| !hidden),
                    analysis: analysis.filter(|_| !hidden),
                    hidden,
                };
                (by, None, what)
            }
            Event::RunTitled { title, by } => (by, None, What::Titled { title }),
            Event::RunSignedOff { verdict, by, .. } => (by, None, What::SignedOff { verdict }),
            Event::RunStopAsked { by, approved_by } => (Some(by), approved_by, What::StopAsked),
            Event::RunCleanupStarted {
                by,
                approved_by,
                after_days,
                bytes,
                ..
            } => (by, approved_by, What::CleanedUp { after_days, bytes }),
            _ => return None,
        };
        Some(Deed {
            seq: e.seq,
            ts_ms: e.ts_ms,
            by,
            approved_by,
            what,
        })
    };
    let mut all: Vec<Deed> = events.into_iter().filter_map(deed).collect();
    all.reverse();
    all
}
