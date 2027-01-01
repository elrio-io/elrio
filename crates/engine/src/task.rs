//! The task state machine (ARCHITECTURE.md §9).
//!
//! Two layers. [`Task<S>`] is a typestate: transitions are consuming methods
//! that exist only on legal source states, so illegal transitions do not
//! compile, and every transition returns the [`Event`] it implies. [`TaskState`]
//! is the runtime mirror for collections and for replaying the log, which is
//! untrusted input; [`apply`] checks each transition at runtime.
//!
//! ```text
//! Pending ─► Ready ─┬─► Reused
//!    │              ├─► Running ─┬─► Succeeded ─┬─► Committed
//!    │              │            │              └─► Failed
//!    │              │            ├─► Failed
//!    │              │            └─► Cancelled
//!    │              └─► Failed
//!    └─► Skipped
//! ```
//!
//! Skipping `Ready` does not compile:
//!
//! ```compile_fail
//! use engine::task::Task;
//! let t = Task::new("s".parse().unwrap());
//! let _ = t.start(core_types::ids::AttemptId::new());
//! ```
//!
//! Nor does committing outputs of a task that has not succeeded:
//!
//! ```compile_fail
//! use engine::task::Task;
//! let (t, _) = Task::new("s".parse().unwrap()).ready(core_types::Digest::of_blob(b"t"));
//! let _ = t.commit(core_types::Digest::of_blob(b"m"), vec![]);
//! ```
//!
//! The legal path compiles:
//!
//! ```
//! use engine::task::Task;
//! let (t, _) = Task::new("s".parse().unwrap()).ready(core_types::Digest::of_blob(b"t"));
//! let (t, _) = t.start(core_types::ids::AttemptId::new());
//! let (t, _) = t.succeed();
//! let _ = t.commit(core_types::Digest::of_blob(b"m"), vec![]);
//! ```

use core_types::event::{Event, FailureReason, SkipReason};
use core_types::ids::{AttemptId, RunId};
use core_types::{Digest, StepId};

/// A task in state `S`.
#[derive(Debug)]
pub struct Task<S> {
    step: StepId,
    state: S,
}

#[derive(Debug)]
pub struct Pending;
#[derive(Debug)]
pub struct Ready {
    pub task_hash: Digest,
}
#[derive(Debug)]
pub struct Running {
    pub task_hash: Digest,
    pub attempt: AttemptId,
}
#[derive(Debug)]
pub struct Succeeded {
    pub task_hash: Digest,
    pub attempt: AttemptId,
}
#[derive(Debug)]
pub struct Committed {
    pub task_hash: Digest,
    pub manifest: Digest,
}
#[derive(Debug)]
pub struct Reused {
    pub task_hash: Digest,
    pub manifest: Digest,
    pub from_run: RunId,
}
#[derive(Debug)]
pub struct Failed;
#[derive(Debug)]
pub struct Skipped;
#[derive(Debug)]
pub struct Cancelled;

impl<S> Task<S> {
    pub fn step(&self) -> &StepId {
        &self.step
    }

    pub fn state(&self) -> &S {
        &self.state
    }

    fn to<T>(self, state: T) -> Task<T> {
        Task {
            step: self.step,
            state,
        }
    }
}

impl Task<Pending> {
    pub fn new(step: StepId) -> Self {
        Self {
            step,
            state: Pending,
        }
    }

    /// All inputs are available and the identity is known.
    pub fn ready(self, task_hash: Digest) -> (Task<Ready>, Event) {
        let e = Event::TaskReady {
            step: self.step.clone(),
            task_hash,
        };
        (self.to(Ready { task_hash }), e)
    }

    pub fn skip(self, reason: SkipReason) -> (Task<Skipped>, Event) {
        let e = Event::TaskSkipped {
            step: self.step.clone(),
            reason,
            unplanned: false,
        };
        (self.to(Skipped), e)
    }

    /// Skips a step that waited for a table that will never be made, under
    /// its name without a key (ARCHITECTURE.md §4.5).
    pub fn skip_unplanned(self, reason: SkipReason) -> (Task<Skipped>, Event) {
        let e = Event::TaskSkipped {
            step: self.step.clone(),
            reason,
            unplanned: true,
        };
        (self.to(Skipped), e)
    }
}

impl Task<Ready> {
    /// A step that the run's history already says is ready (ARCHITECTURE.md
    /// §14.8).
    pub(crate) fn ready_already(step: StepId, task_hash: Digest) -> Self {
        let state = Ready { task_hash };
        Self { step, state }
    }

    /// Its result was copied in from `from_run` and checked: `blobs` is
    /// every blob copied, besides the manifest.
    pub fn reuse(
        self,
        manifest: Digest,
        from_run: RunId,
        blobs: Vec<Digest>,
    ) -> (Task<Reused>, Event) {
        let task_hash = self.state.task_hash;
        let e = Event::TaskReused {
            step: self.step.clone(),
            task_hash,
            manifest,
            from_run,
            blobs,
        };
        (
            self.to(Reused {
                task_hash,
                manifest,
                from_run,
            }),
            e,
        )
    }

    pub fn start(self, attempt: AttemptId) -> (Task<Running>, Event) {
        let task_hash = self.state.task_hash;
        let e = Event::TaskStarted {
            step: self.step.clone(),
            task_hash,
            attempt,
        };
        (self.to(Running { task_hash, attempt }), e)
    }

    /// Failure before the task process started (e.g. staging inputs).
    pub fn fail(self, reason: FailureReason) -> (Task<Failed>, Event) {
        let e = Event::TaskFailed {
            step: self.step.clone(),
            task_hash: self.state.task_hash,
            attempt: None,
            reason,
        };
        (self.to(Failed), e)
    }
}

impl Task<Running> {
    /// A step whose attempt the run's history already says is running.
    pub(crate) fn running_already(step: StepId, task_hash: Digest, attempt: AttemptId) -> Self {
        let state = Running { task_hash, attempt };
        Self { step, state }
    }

    pub fn succeed(self) -> (Task<Succeeded>, Event) {
        let Running { task_hash, attempt } = self.state;
        let e = Event::TaskSucceeded {
            step: self.step.clone(),
            task_hash,
            attempt,
        };
        (self.to(Succeeded { task_hash, attempt }), e)
    }

    pub fn fail(self, reason: FailureReason) -> (Task<Failed>, Event) {
        let Running { task_hash, attempt } = self.state;
        let e = Event::TaskFailed {
            step: self.step.clone(),
            task_hash,
            attempt: Some(attempt),
            reason,
        };
        (self.to(Failed), e)
    }

    pub fn cancel(self) -> (Task<Cancelled>, Event) {
        let Running { task_hash, attempt } = self.state;
        let e = Event::TaskCancelled {
            step: self.step.clone(),
            task_hash,
            attempt,
        };
        (self.to(Cancelled), e)
    }
}

impl Task<Succeeded> {
    /// This attempt's manifest won the commit race.
    pub fn commit(self, manifest: Digest, blobs: Vec<Digest>) -> (Task<Committed>, Event) {
        let task_hash = self.state.task_hash;
        let e = Event::OutputsCommitted {
            step: self.step.clone(),
            task_hash,
            manifest,
            blobs,
        };
        (
            self.to(Committed {
                task_hash,
                manifest,
            }),
            e,
        )
    }

    /// Another attempt already committed the identical manifest.
    pub fn dedupe(self, manifest: Digest) -> (Task<Committed>, Event) {
        let task_hash = self.state.task_hash;
        let e = Event::CommitDeduplicated {
            step: self.step.clone(),
            task_hash,
            manifest,
        };
        (
            self.to(Committed {
                task_hash,
                manifest,
            }),
            e,
        )
    }

    /// Another attempt committed a different manifest; the committed one wins.
    pub fn lose_to(self, ours: Digest, committed: Digest) -> (Task<Committed>, Event) {
        let task_hash = self.state.task_hash;
        let e = Event::DeterminismViolation {
            step: self.step.clone(),
            task_hash,
            ours,
            committed,
        };
        (
            self.to(Committed {
                task_hash,
                manifest: committed,
            }),
            e,
        )
    }

    /// The process exited 0 but its outputs could not be committed.
    pub fn fail(self, reason: FailureReason) -> (Task<Failed>, Event) {
        let Succeeded { task_hash, attempt } = self.state;
        let e = Event::TaskFailed {
            step: self.step.clone(),
            task_hash,
            attempt: Some(attempt),
            reason,
        };
        (self.to(Failed), e)
    }
}

/// Runtime mirror of the typestates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    Pending,
    Ready {
        task_hash: Digest,
    },
    Running {
        task_hash: Digest,
        attempt: AttemptId,
    },
    Succeeded {
        task_hash: Digest,
        attempt: AttemptId,
    },
    Committed {
        task_hash: Digest,
        manifest: Digest,
    },
    /// Copied in from another run: the one its reuse plan names, or `None`
    /// for an automatic cache hit in a history written by an older version.
    Reused {
        task_hash: Digest,
        manifest: Digest,
        from_run: Option<RunId>,
    },
    Failed,
    Skipped,
    Cancelled,
}

impl TaskState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Committed { .. }
                | Self::Reused { .. }
                | Self::Failed
                | Self::Skipped
                | Self::Cancelled
        )
    }

    /// The task's fingerprint, once it is known.
    pub fn task_hash(&self) -> Option<Digest> {
        match self {
            Self::Ready { task_hash }
            | Self::Running { task_hash, .. }
            | Self::Succeeded { task_hash, .. }
            | Self::Committed { task_hash, .. }
            | Self::Reused { task_hash, .. } => Some(*task_hash),
            Self::Pending | Self::Failed | Self::Skipped | Self::Cancelled => None,
        }
    }

    /// The committed manifest, if the task finished successfully.
    pub fn manifest(&self) -> Option<Digest> {
        match self {
            Self::Committed { manifest, .. } | Self::Reused { manifest, .. } => Some(*manifest),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("illegal transition for step {step:?}: {from:?} on {event}")]
pub struct IllegalTransition {
    pub step: Option<StepId>,
    pub from: Box<TaskState>,
    pub event: &'static str,
}

/// The step an event belongs to, if it is a task event.
pub fn event_step(event: &Event) -> Option<&StepId> {
    match event {
        // Verification never changes a task's state.
        Event::RunStarted { .. }
        | Event::RunFinished { .. }
        | Event::RunLost { .. }
        | Event::RunTakenOver { .. }
        | Event::RunNumbered { .. }
        | Event::RunFiled { .. }
        | Event::RunTitled { .. }
        | Event::RunSignedOff { .. }
        | Event::RunStopAsked { .. }
        | Event::RunCleanupStarted { .. }
        | Event::RunCleanedUp {}
        | Event::SourceMirrored { .. }
        | Event::SourceRetried { .. }
        | Event::SourceFailed { .. }
        | Event::TaskVerified { .. }
        | Event::ReuseRefused { .. }
        | Event::StepsPlanned { .. }
        | Event::AttemptMeasured { .. }
        | Event::AttemptLogged { .. }
        | Event::TaskHandedBack { .. } => None,
        Event::TaskReady { step, .. }
        | Event::TaskCacheHit { step, .. }
        | Event::TaskReused { step, .. }
        | Event::TaskStarted { step, .. }
        | Event::TaskSucceeded { step, .. }
        | Event::TaskFailed { step, .. }
        | Event::TaskCancelled { step, .. }
        | Event::OutputsCommitted { step, .. }
        | Event::CommitDeduplicated { step, .. }
        | Event::DeterminismViolation { step, .. }
        | Event::DecisionRecorded { step, .. }
        | Event::TaskSkipped { step, .. } => Some(step),
    }
}

/// Applies a task event to a state, checking that the transition is legal.
pub fn apply(state: &TaskState, event: &Event) -> Result<TaskState, IllegalTransition> {
    use TaskState as S;
    let next = match (state, event) {
        (S::Pending, Event::TaskReady { task_hash, .. }) => Some(S::Ready {
            task_hash: *task_hash,
        }),
        (S::Pending, Event::TaskSkipped { .. }) => Some(S::Skipped),
        (
            S::Ready { task_hash },
            Event::TaskCacheHit {
                task_hash: h,
                manifest,
                ..
            },
        ) if h == task_hash => Some(S::Reused {
            task_hash: *h,
            manifest: *manifest,
            from_run: None,
        }),
        (
            S::Ready { task_hash },
            Event::TaskReused {
                task_hash: h,
                manifest,
                from_run,
                ..
            },
        ) if h == task_hash => Some(S::Reused {
            task_hash: *h,
            manifest: *manifest,
            from_run: Some(*from_run),
        }),
        (
            S::Ready { task_hash },
            Event::TaskStarted {
                task_hash: h,
                attempt,
                ..
            },
        ) if h == task_hash => Some(S::Running {
            task_hash: *h,
            attempt: *attempt,
        }),
        (
            S::Ready { task_hash },
            Event::TaskFailed {
                task_hash: h,
                attempt: None,
                ..
            },
        ) if h == task_hash => Some(S::Failed),
        (
            S::Running { task_hash, attempt },
            Event::TaskSucceeded {
                task_hash: h,
                attempt: a,
                ..
            },
        ) if h == task_hash && a == attempt => Some(S::Succeeded {
            task_hash: *h,
            attempt: *a,
        }),
        (
            S::Running { task_hash, attempt },
            Event::TaskFailed {
                task_hash: h,
                attempt: Some(a),
                ..
            },
        )
        | (
            S::Succeeded { task_hash, attempt },
            Event::TaskFailed {
                task_hash: h,
                attempt: Some(a),
                ..
            },
        ) if h == task_hash && a == attempt => Some(S::Failed),
        (
            S::Running { task_hash, attempt },
            Event::TaskCancelled {
                task_hash: h,
                attempt: a,
                ..
            },
        ) if h == task_hash && a == attempt => Some(S::Cancelled),
        (
            S::Succeeded { task_hash, .. },
            Event::OutputsCommitted {
                task_hash: h,
                manifest,
                ..
            },
        )
        | (
            S::Succeeded { task_hash, .. },
            Event::CommitDeduplicated {
                task_hash: h,
                manifest,
                ..
            },
        )
        | (
            S::Succeeded { task_hash, .. },
            Event::DeterminismViolation {
                task_hash: h,
                committed: manifest,
                ..
            },
        ) if h == task_hash => Some(S::Committed {
            task_hash: *h,
            manifest: *manifest,
        }),
        // A decision is recorded once its task has finished successfully.
        (
            S::Committed { task_hash, .. } | S::Reused { task_hash, .. },
            Event::DecisionRecorded { task_hash: h, .. },
        ) if h == task_hash => Some(state.clone()),
        _ => None,
    };
    next.ok_or_else(|| IllegalTransition {
        step: event_step(event).cloned(),
        from: Box::new(state.clone()),
        event: event.kind(),
    })
}

macro_rules! impl_state_of {
    ($($ty:ident => |$s:ident| $e:expr),* $(,)?) => {
        $(impl From<&Task<$ty>> for TaskState {
            fn from(t: &Task<$ty>) -> Self {
                let $s = &t.state;
                $e
            }
        })*
    };
}

impl_state_of! {
    Pending => |_s| TaskState::Pending,
    Ready => |s| TaskState::Ready { task_hash: s.task_hash },
    Running => |s| TaskState::Running { task_hash: s.task_hash, attempt: s.attempt },
    Succeeded => |s| TaskState::Succeeded { task_hash: s.task_hash, attempt: s.attempt },
    Committed => |s| TaskState::Committed { task_hash: s.task_hash, manifest: s.manifest },
    Reused => |s| TaskState::Reused { task_hash: s.task_hash, manifest: s.manifest, from_run: Some(s.from_run) },
    Failed => |_s| TaskState::Failed,
    Skipped => |_s| TaskState::Skipped,
    Cancelled => |_s| TaskState::Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Walks the typestate API using `choices` to pick each transition,
    /// returning the events emitted and the final state.
    fn walk(choices: &[u8]) -> (Vec<Event>, TaskState) {
        let mut c = choices.iter().copied().chain(std::iter::repeat(0));
        let mut pick = |n: u8| c.next().unwrap_or(0) % n;
        let h = Digest::of_blob(b"t");
        let m = Digest::of_blob(b"m");
        let mut events = Vec::new();
        let p = Task::new("s".parse().unwrap());
        if pick(4) == 0 {
            let (t, e) = p.skip(SkipReason::UpstreamFailed {
                upstream: "u".parse().unwrap(),
            });
            events.push(e);
            return (events, (&t).into());
        }
        let (r, e) = p.ready(h);
        events.push(e);
        let running = match pick(3) {
            0 => {
                let (t, e) = r.reuse(m, RunId::new(), vec![]);
                events.push(e);
                return (events, (&t).into());
            }
            1 => {
                let (t, e) = r.fail(FailureReason::Engine {
                    message: "stage".into(),
                });
                events.push(e);
                return (events, (&t).into());
            }
            _ => {
                let (t, e) = r.start(AttemptId::new());
                events.push(e);
                t
            }
        };
        let succeeded = match pick(3) {
            0 => {
                let (t, e) = running.fail(FailureReason::Exited {
                    code: 1,
                    last_error: None,
                });
                events.push(e);
                return (events, (&t).into());
            }
            1 => {
                let (t, e) = running.cancel();
                events.push(e);
                return (events, (&t).into());
            }
            _ => {
                let (t, e) = running.succeed();
                events.push(e);
                t
            }
        };
        let (t, e) = match pick(4) {
            0 => succeeded.commit(m, vec![]),
            1 => succeeded.dedupe(m),
            2 => succeeded.lose_to(Digest::of_blob(b"o"), m),
            _ => {
                let (t, e) = succeeded.fail(FailureReason::MissingOutput {
                    output: "o".parse().unwrap(),
                });
                events.push(e);
                return (events, (&t).into());
            }
        };
        events.push(e);
        (events, (&t).into())
    }

    proptest! {
        /// Every path through the typestate API is accepted by `apply` and
        /// ends in the same state.
        #[test]
        fn typestate_and_apply_agree(choices in proptest::collection::vec(any::<u8>(), 0..8)) {
            let (events, end) = walk(&choices);
            let mut s = TaskState::Pending;
            for e in &events {
                s = apply(&s, e).unwrap();
            }
            prop_assert_eq!(s.clone(), end);
            prop_assert!(s.is_terminal());
        }
    }

    #[test]
    fn apply_rejects_illegal_and_mismatched_transitions() {
        let h = Digest::of_blob(b"t");
        let step: StepId = "s".parse().unwrap();
        let started = Event::TaskStarted {
            step: step.clone(),
            task_hash: h,
            attempt: AttemptId::new(),
        };
        assert!(
            apply(&TaskState::Pending, &started).is_err(),
            "Pending -> Running skips Ready"
        );
        let other = Event::TaskStarted {
            step,
            task_hash: Digest::of_blob(b"x"),
            attempt: AttemptId::new(),
        };
        assert!(
            apply(&TaskState::Ready { task_hash: h }, &other).is_err(),
            "hash must match"
        );
        assert!(
            apply(&TaskState::Failed, &started).is_err(),
            "terminal states are final"
        );
    }
}
