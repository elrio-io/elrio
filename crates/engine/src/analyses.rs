//! Analyses (ARCHITECTURE.md §18): the analyses' own append-only history,
//! with the current analyses as a projection written in the same statement
//! as each event. A run in an analysis is in the analysis's project, read
//! through `elrio_run_places`.

use core_types::ids::RunId;
use core_types::project::{AnalysisEvent, AnalysisNumber, ProjectKey};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::EventLogError;
use crate::session::{Db, DbError};

type Result<T> = std::result::Result<T, EventLogError>;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

/// An analysis, with how many runs are in it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AnalysisSummary {
    pub number: AnalysisNumber,
    pub name: String,
    /// The project it is in, if any; its runs are in it too.
    pub project: Option<ProjectKey>,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    pub runs: u64,
}

/// One holder at a time within this process, which shares its session and so
/// its lock.
static MOVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MOVING_LOCK: &str = "analyses-moving";

/// While this is held, no server moves an analysis to another project, and
/// no run that was checked for an analysis's project starts in one
/// (ARCHITECTURE.md §18). Dropping it lets go.
#[derive(Debug)]
pub struct Still {
    client: Db,
    here: Option<tokio::sync::MutexGuard<'static, ()>>,
}

impl Drop for Still {
    fn drop(&mut self) {
        let (client, here) = (self.client.clone(), self.here.take());
        tokio::spawn(async move {
            if let Err(e) = client.unlock(MOVING_LOCK).await {
                tracing::warn!(error = %e, "could not let go of the analyses");
            }
            drop(here);
        });
    }
}

/// Handle to the analyses.
#[derive(Debug, Clone)]
pub struct Analyses {
    client: Db,
}

impl Analyses {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// Adds an analysis, optionally in a project, with the next number.
    pub async fn create(
        &self,
        name: &str,
        project: Option<&ProjectKey>,
        by: Option<Actor>,
    ) -> Result<AnalysisNumber> {
        let name = check_name(name)?;
        self.check_project(project).await?;
        // Two analyses added at once can pick the same number: the loser's
        // insert fails on the primary key, and it tries the next.
        for _ in 0..100 {
            let next: i64 = self
                .client
                .query_one(
                    "SELECT COALESCE(max(number), 0) + 1 FROM elrio_analyses",
                    &[],
                )
                .await
                .map_err(db)?
                .get(0);
            let number = AnalysisNumber::new(u64::try_from(next).unwrap_or(1))
                .ok_or_else(|| EventLogError::Database(format!("bad analysis number {next}")))?;
            let event = AnalysisEvent::Created {
                number,
                name: name.clone(),
                project: project.cloned(),
                by: by.clone(),
            };
            let added = self
                .client
                .execute_unrepeated(
                    "WITH e AS (
                       INSERT INTO elrio_analysis_events (ts_ms, payload) VALUES ($4, $5)
                       RETURNING seq, ts_ms)
                     INSERT INTO elrio_analyses (number, name, project, created_ms, seq)
                     SELECT $1, $2, $3, ts_ms, seq FROM e",
                    &[
                        &next,
                        &name,
                        &project.map(ProjectKey::as_str),
                        &crate::live::now_ms(),
                        &serde_json::to_value(&event)?,
                    ],
                )
                .await;
            match added {
                Ok(_) => return Ok(number),
                Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {}
                Err(e) => return Err(db(e)),
            }
        }
        Err(EventLogError::Database(
            "could not number an analysis: too many added at once".into(),
        ))
    }

    /// Renames an analysis. Its number stays.
    pub async fn rename(
        &self,
        number: AnalysisNumber,
        name: &str,
        by: Option<Actor>,
    ) -> Result<()> {
        let name = check_name(name)?;
        let event = AnalysisEvent::Renamed {
            number,
            name: name.clone(),
            by,
        };
        let renamed = self
            .client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_analysis_events (ts_ms, payload)
                   SELECT $3, $4 WHERE EXISTS (SELECT 1 FROM elrio_analyses WHERE number = $1)
                   RETURNING seq)
                 UPDATE elrio_analyses SET name = $2, seq = e.seq FROM e WHERE number = $1",
                &[
                    &number_i64(number),
                    &name,
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        if renamed == 0 {
            return Err(missing(number));
        }
        Ok(())
    }

    /// Files an analysis, and so its runs, in a project or in none. False,
    /// with nothing recorded, when it is there already.
    pub async fn file(
        &self,
        number: AnalysisNumber,
        project: Option<&ProjectKey>,
        by: Option<Actor>,
    ) -> Result<bool> {
        self.check_project(project).await?;
        let now = self.get(number).await?.ok_or_else(|| missing(number))?;
        if now.project.as_ref() == project {
            return Ok(false);
        }
        let event = AnalysisEvent::Filed {
            number,
            project: project.cloned(),
            by,
        };
        self.client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_analysis_events (ts_ms, payload) VALUES ($3, $4)
                   RETURNING seq)
                 UPDATE elrio_analyses SET project = $2, seq = e.seq FROM e WHERE number = $1",
                &[
                    &number_i64(number),
                    &project.map(ProjectKey::as_str),
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        Ok(true)
    }

    /// Waits until nothing else moves an analysis or starts a run in one
    /// that it was checked for, and keeps it so. It waits in a task of its
    /// own: if whoever asked stops waiting, the task still gets the lock or
    /// fails to, and a [`Still`] that nobody receives lets go.
    pub async fn hold_still(&self) -> Result<Still> {
        let this = self.clone();
        let held = tokio::spawn(async move { this.take_still().await });
        held.await
            .map_err(|e| EventLogError::Database(e.to_string()))?
    }

    async fn take_still(&self) -> Result<Still> {
        let here = MOVING.lock().await;
        let mut tries = 0;
        while !self.client.try_lock(MOVING_LOCK).await.map_err(db)? {
            if tries == 0 {
                tracing::debug!("waiting for an analysis that is held still");
            }
            tries += 1;
            if tries > 300 {
                return Err(EventLogError::Refused(
                    "someone else is moving an analysis or starting a run in one: try again".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok(Still {
            client: self.client.clone(),
            here: Some(here),
        })
    }

    /// One analysis, if it exists.
    pub async fn get(&self, number: AnalysisNumber) -> Result<Option<AnalysisSummary>> {
        Ok(self.query(Some(number)).await?.into_iter().next())
    }

    /// Every analysis, by number, with the number of runs in each now.
    pub async fn list(&self) -> Result<Vec<AnalysisSummary>> {
        self.query(None).await
    }

    /// The runs in an analysis now, oldest filing first.
    pub async fn runs(&self, number: AnalysisNumber) -> Result<Vec<RunId>> {
        let rows = self
            .client
            .query(
                "SELECT p.run_id FROM elrio_run_places p
                 JOIN elrio_events s ON s.run_id = p.run_id AND s.kind = 'run_started'
                 WHERE p.analysis = $1 ORDER BY s.seq DESC",
                &[&number_i64(number)],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let s: String = r.get(0);
                s.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad run id {s}"),
                })
            })
            .collect()
    }

    async fn query(&self, only: Option<AnalysisNumber>) -> Result<Vec<AnalysisSummary>> {
        let rows = self
            .client
            .query(
                "SELECT a.number, a.name, a.project, a.created_ms, count(p.run_id)
                 FROM elrio_analyses a
                 LEFT JOIN elrio_run_places p ON p.analysis = a.number
                 WHERE $1::bigint IS NULL OR a.number = $1
                 GROUP BY a.number, a.name, a.project, a.created_ms ORDER BY a.number",
                &[&only.map(number_i64)],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let number: i64 = r.get(0);
                let project: Option<String> = r.get(2);
                let runs: i64 = r.get(4);
                let corrupt = |message: String| EventLogError::Corrupt { seq: -1, message };
                Ok(AnalysisSummary {
                    number: u64::try_from(number)
                        .ok()
                        .and_then(AnalysisNumber::new)
                        .ok_or_else(|| corrupt(format!("bad analysis number {number}")))?,
                    name: r.get(1),
                    project: project
                        .map(|k| {
                            k.parse()
                                .map_err(|_| corrupt(format!("bad project key {k}")))
                        })
                        .transpose()?,
                    created_ms: r.get(3),
                    runs: u64::try_from(runs).unwrap_or(0),
                })
            })
            .collect()
    }

    async fn check_project(&self, project: Option<&ProjectKey>) -> Result<()> {
        if let Some(p) = project {
            let row = self
                .client
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM elrio_projects WHERE key = $1)",
                    &[&p.as_str()],
                )
                .await
                .map_err(db)?;
            if !row.get::<_, bool>(0) {
                return Err(EventLogError::Refused(format!(
                    "there is no project {p}; `elrio projects` lists them"
                )));
            }
        }
        Ok(())
    }
}

pub(crate) fn number_i64(n: AnalysisNumber) -> i64 {
    i64::try_from(n.get()).unwrap_or(i64::MAX)
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(EventLogError::Refused(
            "an analysis's name must be 1 to 100 characters".into(),
        ));
    }
    Ok(name.to_owned())
}

pub(crate) fn missing(number: AnalysisNumber) -> EventLogError {
    EventLogError::Refused(format!(
        "there is no analysis {number}; `elrio analyses` lists them"
    ))
}
