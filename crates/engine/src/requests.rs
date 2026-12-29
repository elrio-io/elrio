//! The request history (ARCHITECTURE.md §15.1): every request from an agent
//! that a rule had to allow, and how it was answered. Its own append-only
//! table, like the catalogue's.

use std::collections::BTreeMap;

use core_types::ids::{RequestId, RunId};
use core_types::permissions::{Action, RequestEvent};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::Serialize;

use crate::eventlog::EventLogError;
use crate::session::{Db, DbError};

type Result<T> = std::result::Result<T, EventLogError>;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

/// How long a request waits for a person: 7 days, as a login and a Cognito
/// invite do (decided 2026-12-15).
pub const REQUEST_LIFE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Whether a request asked at `asked_ms` still waits at `now_ms`.
pub fn still_waits(asked_ms: i64, now_ms: i64) -> bool {
    now_ms - asked_ms < REQUEST_LIFE_MS
}

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// Waiting for a person.
    Waiting,
    Approved,
    Declined,
    /// A rule of never refused it.
    Refused,
    /// The rules allowed it without asking.
    Allowed,
    /// Asked, and not answered within [`REQUEST_LIFE_MS`].
    Lapsed,
}

/// One request, folded from its history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RequestView {
    pub request: RequestId,
    pub state: RequestState,
    /// The agent that asked.
    pub by: Actor,
    pub actions: Vec<Action>,
    /// The pipeline it starts; empty for a request that starts no run.
    pub pipeline: String,
    /// What it asks, in words, for a request that starts no run, such as
    /// "file RNASEQ-3 in ATLAS".
    pub about: Option<String>,
    /// The run it starts, would have started, or changes.
    pub run_id: Option<RunId>,
    /// Milliseconds since the Unix epoch.
    pub asked_ms: i64,
    /// The operator, a prompt in the agent's app, or a logged-in account.
    pub answered_by: Option<Actor>,
    pub answered_ms: Option<i64>,
    /// What a request still waiting would do, in words, such as
    /// "claude-code asks to start rnaseq on 2 samples (8 files, 38.0 GB)";
    /// kept with the request while it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The least role that may answer it: the least that may take every
    /// action it asks for.
    pub needs: core_types::account::Role,
}

/// Handle to the request history.
#[derive(Debug, Clone)]
pub struct Requests {
    client: Db,
}

impl Requests {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    pub async fn append(&self, event: &RequestEvent) -> Result<()> {
        let payload = serde_json::to_value(event).map_err(|e| EventLogError::Corrupt {
            seq: -1,
            message: e.to_string(),
        })?;
        self.client
            .execute_unrepeated(
                "INSERT INTO elrio_request_events (ts_ms, payload) VALUES ($1, $2)",
                &[&crate::live::now_ms(), &payload],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Records a request that waits for a person, with its summary and
    /// what it would do once approved, in one statement.
    pub async fn ask(
        &self,
        event: &RequestEvent,
        summary: &str,
        hold: &serde_json::Value,
    ) -> Result<()> {
        let payload = serde_json::to_value(event).map_err(|e| EventLogError::Corrupt {
            seq: -1,
            message: e.to_string(),
        })?;
        self.client
            .execute_unrepeated(
                "WITH asked AS (INSERT INTO elrio_request_events (ts_ms, payload) VALUES ($1, $2)) \
                 INSERT INTO elrio_request_holds (request, summary, hold) VALUES ($3, $4, $5)",
                &[
                    &crate::live::now_ms(),
                    &payload,
                    &event.request().to_string(),
                    &summary,
                    hold,
                ],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// What a request would do once approved, as [`Self::ask`] kept it.
    pub async fn hold(&self, request: RequestId) -> Result<Option<serde_json::Value>> {
        let row = self
            .client
            .query_opt(
                "SELECT hold FROM elrio_request_holds WHERE request = $1",
                &[&request.to_string()],
            )
            .await
            .map_err(db)?;
        Ok(row.map(|r| r.get(0)))
    }

    /// What every request kept would do or would have done, by request.
    pub async fn holds(&self) -> Result<BTreeMap<String, serde_json::Value>> {
        Ok(self
            .client
            .query("SELECT request, hold FROM elrio_request_holds", &[])
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    }

    /// One request, as [`Self::all`] shows it.
    pub async fn get(&self, request: RequestId, now_ms: i64) -> Result<Option<RequestView>> {
        Ok(self
            .all(now_ms)
            .await?
            .into_iter()
            .find(|v| v.request == request))
    }

    /// Every request, newest first. One asked and not answered waits, with
    /// its summary, for [`REQUEST_LIFE_MS`] and has lapsed after that, as
    /// has one asked before requests were kept (2026-12-15).
    pub async fn all(&self, now_ms: i64) -> Result<Vec<RequestView>> {
        let summaries: BTreeMap<String, String> = self
            .client
            .query("SELECT request, summary FROM elrio_request_holds", &[])
            .await
            .map_err(db)?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let rows = self
            .client
            .query(
                "SELECT seq, ts_ms, payload FROM elrio_request_events ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        let mut views: BTreeMap<RequestId, (i64, RequestView)> = BTreeMap::new();
        for r in &rows {
            let seq: i64 = r.get(0);
            let ts_ms: i64 = r.get(1);
            let event: RequestEvent =
                serde_json::from_value(r.get(2)).map_err(|e| EventLogError::Corrupt {
                    seq,
                    message: e.to_string(),
                })?;
            let new = |state,
                       by: &Actor,
                       actions: &[Action],
                       pipeline: &str,
                       about: &Option<String>,
                       run_id| {
                (
                    seq,
                    RequestView {
                        request: event.request(),
                        state,
                        by: by.clone(),
                        actions: actions.to_vec(),
                        pipeline: pipeline.to_owned(),
                        about: about.clone(),
                        run_id,
                        asked_ms: ts_ms,
                        answered_by: None,
                        answered_ms: None,
                        summary: None,
                        needs: actions
                            .iter()
                            .map(|a| core_types::account::Role::least_for(*a))
                            .max()
                            .unwrap_or(core_types::account::Role::Member),
                    },
                )
            };
            match &event {
                RequestEvent::Asked {
                    request,
                    by,
                    actions,
                    run_id,
                    pipeline,
                    about,
                } => {
                    let v = new(RequestState::Waiting, by, actions, pipeline, about, *run_id);
                    views.insert(*request, v);
                }
                RequestEvent::Allowed {
                    request,
                    by,
                    actions,
                    run_id,
                    pipeline,
                    about,
                } => {
                    let v = new(RequestState::Allowed, by, actions, pipeline, about, *run_id);
                    views.insert(*request, v);
                }
                RequestEvent::Refused {
                    request,
                    by,
                    actions,
                    pipeline,
                    about,
                    ..
                } => {
                    let v = new(RequestState::Refused, by, actions, pipeline, about, None);
                    views.insert(*request, v);
                }
                RequestEvent::Answered {
                    request,
                    approved,
                    by,
                } => {
                    if let Some((_, v)) = views.get_mut(request) {
                        v.state = if *approved {
                            RequestState::Approved
                        } else {
                            RequestState::Declined
                        };
                        v.answered_by = Some(by.clone());
                        v.answered_ms = Some(ts_ms);
                    }
                }
            }
        }
        for (_, v) in views.values_mut() {
            if v.state != RequestState::Waiting {
                continue;
            }
            match summaries.get(&v.request.to_string()) {
                Some(s) if still_waits(v.asked_ms, now_ms) => v.summary = Some(s.clone()),
                Some(s) => {
                    v.state = RequestState::Lapsed;
                    v.summary = Some(s.clone());
                }
                None => v.state = RequestState::Lapsed,
            }
        }
        let mut out: Vec<(i64, RequestView)> = views.into_values().collect();
        out.sort_by_key(|(seq, _)| std::cmp::Reverse(*seq));
        Ok(out.into_iter().map(|(_, v)| v).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_waits_seven_days_and_then_lapses() {
        let asked = 1_797_254_620_031;
        let day = 24 * 60 * 60 * 1000;
        assert!(still_waits(asked, asked + 6 * day));
        assert!(still_waits(asked, asked + 7 * day - 1));
        assert!(!still_waits(asked, asked + 7 * day));
    }
}
