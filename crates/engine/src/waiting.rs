//! Launches that do not start at once: those that wait for their images
//! (ARCHITECTURE.md §6.7), and those that are slow to start
//! (§15). They have an append-only history of their own, so that a launch
//! keeps waiting through a restart of `elrio serve`.

use core_types::ids::RunId;
use core_types::plan::Lockfile;
use core_types::reuse::Actor;
use serde::{Deserialize, Serialize};

use crate::eventlog::EventLogError;
use crate::launch::{ImageWait, LaunchRequest, LaunchState, LaunchView};
use crate::session::{Db, DbError, Params};

type Result<T> = std::result::Result<T, EventLogError>;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

/// One entry of `elrio_launch_events`. One per row, so the size
/// difference between variants does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchEvent {
    /// A launch waits for images to be built; its run starts once they are.
    Waiting {
        run_id: RunId,
        request: LaunchRequest,
        /// The plan its preview showed: the run starts only if its files
        /// are still the same.
        before: Box<Lockfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_by: Option<Actor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Actor>,
        waiting_for: Vec<ImageWait>,
    },
    /// A launch that waited for nothing is taking a while to start, and
    /// whoever asked was told so. The server that recorded this follows it.
    Starting {
        run_id: RunId,
        request: LaunchRequest,
    },
    Started {
        run_id: RunId,
    },
    Failed {
        run_id: RunId,
        message: String,
    },
    /// Someone stopped it before its run started (ARCHITECTURE.md §15.2).
    /// If its run starts after all, it stops at once.
    Stopped {
        run_id: RunId,
        by: Actor,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_by: Option<Actor>,
    },
}

impl LaunchEvent {
    pub fn run_id(&self) -> RunId {
        match self {
            Self::Waiting { run_id, .. }
            | Self::Starting { run_id, .. }
            | Self::Started { run_id }
            | Self::Failed { run_id, .. }
            | Self::Stopped { run_id, .. } => *run_id,
        }
    }
}

/// A launch still waiting, with what it needs to start.
#[derive(Debug, Clone)]
pub struct Waiting {
    pub run_id: RunId,
    pub request: LaunchRequest,
    pub before: Lockfile,
    pub started_by: Option<Actor>,
    pub approved_by: Option<Actor>,
}

/// Handle to the history of waiting launches.
#[derive(Debug, Clone)]
pub struct WaitingLaunches {
    client: Db,
}

impl WaitingLaunches {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    pub async fn append(&self, event: &LaunchEvent) -> Result<()> {
        let payload = serde_json::to_value(event).map_err(|e| EventLogError::Corrupt {
            seq: -1,
            message: e.to_string(),
        })?;
        let run = event.run_id().to_string();
        let ts_ms = crate::live::now_ms();
        let params: Params<'_> = &[&run, &ts_ms, &payload];
        self.client
            .once(
                (
                    "INSERT INTO elrio_launch_events (run_id, ts_ms, payload) VALUES ($1, $2, $3)
                     RETURNING seq",
                    params,
                ),
                (
                    "SELECT seq FROM elrio_launch_events
                     WHERE run_id = $1 AND ts_ms = $2 AND payload = $3",
                    params,
                ),
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The history of `run`'s launch, or of every launch that has not ended.
    async fn events(&self, run: Option<RunId>) -> Result<Vec<(i64, LaunchEvent)>> {
        let rows = match run {
            Some(r) => {
                self.client
                    .query(
                        "SELECT seq, ts_ms, payload FROM elrio_launch_events WHERE run_id = $1 ORDER BY seq",
                        &[&r.to_string()],
                    )
                    .await
            }
            None => {
                self.client
                    .query(
                        "SELECT seq, ts_ms, payload FROM elrio_launch_events w
                         WHERE NOT EXISTS (
                           SELECT 1 FROM elrio_launch_events e
                           WHERE e.run_id = w.run_id AND e.payload->>'type' <> 'waiting')
                         ORDER BY seq",
                        &[],
                    )
                    .await
            }
        }
        .map_err(db)?;
        rows.into_iter()
            .map(|row| {
                let seq: i64 = row.get(0);
                let payload: serde_json::Value = row.get(2);
                serde_json::from_value(payload)
                    .map(|e| (row.get(1), e))
                    .map_err(|e| EventLogError::Corrupt {
                        seq,
                        message: e.to_string(),
                    })
            })
            .collect()
    }

    /// The launch of `run`, if it did not start at once.
    pub async fn get(&self, run: RunId) -> Result<Option<LaunchView>> {
        let mut view: Option<LaunchView> = None;
        for (ts, e) in self.events(Some(run)).await? {
            match e {
                LaunchEvent::Waiting {
                    run_id,
                    request,
                    waiting_for,
                    ..
                } => {
                    view = Some(LaunchView {
                        run_id,
                        pipeline: request.pipeline,
                        state: LaunchState::Waiting,
                        waiting_for,
                        message: None,
                        stopped_by: None,
                        asked_ms: ts,
                    });
                }
                LaunchEvent::Starting { run_id, request } => {
                    view = Some(LaunchView {
                        run_id,
                        pipeline: request.pipeline,
                        state: LaunchState::Starting,
                        waiting_for: Vec::new(),
                        message: None,
                        stopped_by: None,
                        asked_ms: ts,
                    });
                }
                LaunchEvent::Started { .. } => {
                    if let Some(v) = &mut view {
                        v.state = LaunchState::Started;
                    }
                }
                // Its process ends without a run, which was the point.
                LaunchEvent::Failed { message, .. } => {
                    if let Some(v) = &mut view
                        && v.state != LaunchState::Stopped
                    {
                        v.state = LaunchState::Failed;
                        v.message = Some(message);
                    }
                }
                LaunchEvent::Stopped { by, .. } => {
                    if let Some(v) = &mut view {
                        v.state = LaunchState::Stopped;
                        v.stopped_by = Some(by);
                    }
                }
            }
        }
        Ok(view)
    }

    /// What was asked for in the launch of `run`, if it did not start at once.
    pub async fn request(&self, run: RunId) -> Result<Option<LaunchRequest>> {
        Ok(self
            .events(Some(run))
            .await?
            .into_iter()
            .find_map(|(_, e)| match e {
                LaunchEvent::Waiting { request, .. } | LaunchEvent::Starting { request, .. } => {
                    Some(request)
                }
                _ => None,
            }))
    }

    /// Who stopped the launch of `run`, and who agreed to it, if anyone did.
    pub async fn stopped(&self, run: RunId) -> Result<Option<(Actor, Option<Actor>)>> {
        Ok(self
            .events(Some(run))
            .await?
            .into_iter()
            .find_map(|(_, e)| match e {
                LaunchEvent::Stopped {
                    by, approved_by, ..
                } => Some((by, approved_by)),
                _ => None,
            }))
    }

    /// Takes the launch of `run` in hand, unless another process has it. A
    /// process that ends lets go of it.
    pub async fn claim(&self, run: RunId) -> Result<bool> {
        self.client.try_lock(&Self::key(run)).await.map_err(db)
    }

    pub async fn release(&self, run: RunId) -> Result<()> {
        self.client.unlock(&Self::key(run)).await.map_err(db)
    }

    fn key(run: RunId) -> String {
        format!("launch:{run}")
    }

    /// Every launch still waiting, oldest first.
    pub async fn open(&self) -> Result<Vec<Waiting>> {
        let mut open: Vec<Waiting> = Vec::new();
        for (_, e) in self.events(None).await? {
            match e {
                LaunchEvent::Waiting {
                    run_id,
                    request,
                    before,
                    started_by,
                    approved_by,
                    ..
                } => open.push(Waiting {
                    run_id,
                    request,
                    before: *before,
                    started_by,
                    approved_by,
                }),
                LaunchEvent::Starting { run_id, .. }
                | LaunchEvent::Started { run_id }
                | LaunchEvent::Failed { run_id, .. }
                | LaunchEvent::Stopped { run_id, .. } => {
                    open.retain(|w| w.run_id != run_id);
                }
            }
        }
        Ok(open)
    }
}
