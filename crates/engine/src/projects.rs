//! Projects (ARCHITECTURE.md §18): the projects' own append-only history,
//! with the current projects as a projection written in the same statement
//! as each event.

use std::collections::{BTreeMap, BTreeSet};

use core_types::project::{ProjectEvent, ProjectKey, Reach};
use core_types::reuse::Actor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::EventLogError;
use crate::session::{Db, DbError};

type Result<T> = std::result::Result<T, EventLogError>;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

/// A project, with how many runs are in it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectView {
    pub key: ProjectKey,
    pub name: String,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    pub runs: u64,
    /// Its runs are cleaned up this many days after they succeed; absent
    /// when that is only done by hand (ARCHITECTURE.md §16.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_after_days: Option<u32>,
}

/// An S3 folder that only its project's members may browse or launch on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectFolder {
    pub project: ProjectKey,
    /// `s3://<bucket>/<folder>/`.
    pub folder: String,
}

/// A place in one of the team's own buckets, and whose runs may use it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BucketConnection {
    /// `s3://<bucket>/` or `s3://<bucket>/<folder>/`.
    pub place: String,
    pub to: Reach,
}

/// A project's setting that its runs are cleaned up by themselves
/// (ARCHITECTURE.md §16.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupSetting {
    /// This many days after a run succeeds.
    pub after_days: u32,
    /// When it was set.
    pub since_ms: i64,
}

/// Handle to the projects.
#[derive(Debug, Clone)]
pub struct Projects {
    client: Db,
}

/// One change to the projects' folders at a time within this process.
static CHANGING_FOLDERS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl Projects {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// Adds a project. Without a key, one is suggested from the name, with a
    /// number added if it is taken. Returns its key.
    pub async fn create(
        &self,
        name: &str,
        key: Option<ProjectKey>,
        by: Option<Actor>,
    ) -> Result<ProjectKey> {
        let name = check_name(name)?;
        let key = match key {
            Some(k) => k,
            None => self.free_key(&ProjectKey::suggest(&name)).await?,
        };
        let event = ProjectEvent::Created {
            key: key.clone(),
            name: name.clone(),
            by,
        };
        let added = self
            .client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_project_events (ts_ms, payload)
                   SELECT $3, $4 WHERE NOT EXISTS (SELECT 1 FROM elrio_projects WHERE key = $1)
                   RETURNING seq, ts_ms)
                 INSERT INTO elrio_projects (key, name, created_ms, seq)
                 SELECT $1, $2, ts_ms, seq FROM e",
                &[
                    &key.as_str(),
                    &name,
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await;
        match added {
            Ok(1) => Ok(key),
            // Taken before, or by someone else at the same moment.
            Ok(_) => Err(taken(&key)),
            Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                Err(taken(&key))
            }
            Err(e) => Err(db(e)),
        }
    }

    /// Renames a project. Its key stays.
    pub async fn rename(&self, key: &ProjectKey, name: &str, by: Option<Actor>) -> Result<()> {
        let name = check_name(name)?;
        let event = ProjectEvent::Renamed {
            key: key.clone(),
            name: name.clone(),
            by,
        };
        let renamed = self
            .client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_project_events (ts_ms, payload)
                   SELECT $3, $4 WHERE EXISTS (SELECT 1 FROM elrio_projects WHERE key = $1)
                   RETURNING seq)
                 UPDATE elrio_projects SET name = $2, seq = e.seq FROM e WHERE key = $1",
                &[
                    &key.as_str(),
                    &name,
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        if renamed == 0 {
            return Err(missing(key));
        }
        Ok(())
    }

    /// Whether a project with this key exists.
    pub async fn exists(&self, key: &ProjectKey) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_projects WHERE key = $1)",
                &[&key.as_str()],
            )
            .await
            .map_err(db)?;
        Ok(row.get(0))
    }

    /// Lets an account see the project's runs. False, with nothing
    /// appended, when it is a member already.
    pub async fn add_member(
        &self,
        key: &ProjectKey,
        account: core_types::account::AccountNumber,
        by: Actor,
    ) -> Result<bool> {
        if !self.exists(key).await? {
            return Err(EventLogError::Refused(format!(
                "there is no project {key}; `elrio projects` lists them"
            )));
        }
        let event = ProjectEvent::MemberAdded {
            key: key.clone(),
            account,
            by,
        };
        let added = self
            .client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_project_events (ts_ms, payload)
                   SELECT $3, $4 WHERE NOT EXISTS (
                     SELECT 1 FROM elrio_project_members WHERE project = $1 AND account = $2)
                   RETURNING seq)
                 INSERT INTO elrio_project_members (project, account, seq)
                 SELECT $1, $2, seq FROM e
                 ON CONFLICT DO NOTHING",
                &[
                    &key.as_str(),
                    &account_i64(account),
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        Ok(added == 1)
    }

    /// Stops an account seeing the project's runs. False, with nothing
    /// appended, when it was no member.
    pub async fn remove_member(
        &self,
        key: &ProjectKey,
        account: core_types::account::AccountNumber,
        by: Actor,
    ) -> Result<bool> {
        let event = ProjectEvent::MemberRemoved {
            key: key.clone(),
            account,
            by,
        };
        let removed = self
            .client
            .execute_unrepeated(
                "WITH gone AS (
                   DELETE FROM elrio_project_members WHERE project = $1 AND account = $2
                   RETURNING 1)
                 INSERT INTO elrio_project_events (ts_ms, payload)
                 SELECT $3, $4 FROM gone",
                &[
                    &key.as_str(),
                    &account_i64(account),
                    &crate::live::now_ms(),
                    &serde_json::to_value(&event)?,
                ],
            )
            .await
            .map_err(db)?;
        Ok(removed == 1)
    }

    /// A project's members, by account number.
    pub async fn members(
        &self,
        key: &ProjectKey,
    ) -> Result<Vec<core_types::account::AccountNumber>> {
        let rows = self
            .client
            .query(
                "SELECT account FROM elrio_project_members WHERE project = $1 ORDER BY account",
                &[&key.as_str()],
            )
            .await
            .map_err(db)?;
        Ok(rows.iter().filter_map(|r| number_of(r.get(0))).collect())
    }

    /// The projects an account is a member of.
    pub async fn of(&self, account: core_types::account::AccountNumber) -> Result<Vec<ProjectKey>> {
        let rows = self
            .client
            .query(
                "SELECT project FROM elrio_project_members WHERE account = $1 ORDER BY project",
                &[&account_i64(account)],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let k: String = r.get(0);
                k.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad project key {k}"),
                })
            })
            .collect()
    }

    /// Every project's S3 folders, by folder: those added and not removed
    /// since. Read from the history, which holds few of them.
    pub async fn folders(&self) -> Result<Vec<ProjectFolder>> {
        let rows = self
            .client
            .query(
                "SELECT seq, payload FROM elrio_project_events
                 WHERE payload->>'type' IN ('folder_added', 'folder_removed') ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        let mut now: BTreeMap<String, ProjectKey> = BTreeMap::new();
        for r in &rows {
            let event = serde_json::from_value(r.get(1)).map_err(|e| EventLogError::Corrupt {
                seq: r.get(0),
                message: e.to_string(),
            })?;
            match event {
                ProjectEvent::FolderAdded { key, folder, .. } => {
                    now.insert(folder, key);
                }
                ProjectEvent::FolderRemoved { folder, .. } => {
                    now.remove(&folder);
                }
                _ => {}
            }
        }
        Ok(now
            .into_iter()
            .map(|(folder, project)| ProjectFolder { project, folder })
            .collect())
    }

    /// What is connected of the team's own buckets, by place: everything
    /// connected and not disconnected since.
    pub async fn buckets(&self) -> Result<Vec<BucketConnection>> {
        let rows = self
            .client
            .query(
                "SELECT seq, payload FROM elrio_project_events
                 WHERE payload->>'type' IN ('bucket_connected', 'bucket_disconnected')
                 ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        let mut now = BTreeSet::new();
        for r in &rows {
            let event = serde_json::from_value(r.get(1)).map_err(|e| EventLogError::Corrupt {
                seq: r.get(0),
                message: e.to_string(),
            })?;
            match event {
                ProjectEvent::BucketConnected { place, to, .. } => {
                    now.insert(BucketConnection { place, to });
                }
                ProjectEvent::BucketDisconnected { place, to, .. } => {
                    now.remove(&BucketConnection { place, to });
                }
                _ => {}
            }
        }
        Ok(now.into_iter().collect())
    }

    /// Lets runs that go in `to` use a place in one of the team's own
    /// buckets. Returns it as kept, and false, with nothing appended, when
    /// they could already through the same connection.
    pub async fn connect_bucket(
        &self,
        place: &str,
        to: Reach,
        by: Actor,
    ) -> Result<(BucketConnection, bool)> {
        let place = check_folder(place)?;
        if let Reach::Project { key } = &to
            && !self.exists(key).await?
        {
            return Err(missing(key));
        }
        self.change_bucket(BucketConnection { place, to }, true, by)
            .await
    }

    /// Takes a connection away. Returns it as kept, and false, with nothing
    /// appended, when there was none.
    pub async fn disconnect_bucket(
        &self,
        place: &str,
        to: Reach,
        by: Actor,
    ) -> Result<(BucketConnection, bool)> {
        let place = check_folder(place)?;
        self.change_bucket(BucketConnection { place, to }, false, by)
            .await
    }

    async fn change_bucket(
        &self,
        c: BucketConnection,
        connect: bool,
        by: Actor,
    ) -> Result<(BucketConnection, bool)> {
        let projects = self.clone();
        self.locked(async move {
            if projects.buckets().await?.contains(&c) == connect {
                return Ok((c, false));
            }
            let (place, to) = (c.place.clone(), c.to.clone());
            projects
                .append(&match connect {
                    true => ProjectEvent::BucketConnected { place, to, by },
                    false => ProjectEvent::BucketDisconnected { place, to, by },
                })
                .await?;
            Ok((c, true))
        })
        .await
    }

    /// The projects whose runs are cleaned up by themselves, and when.
    pub async fn cleanups(&self) -> Result<BTreeMap<ProjectKey, CleanupSetting>> {
        let rows = self
            .client
            .query(
                "SELECT seq, ts_ms, payload FROM elrio_project_events
                 WHERE payload->>'type' = 'cleanup_set' ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        let mut now = BTreeMap::new();
        for r in &rows {
            let event = serde_json::from_value(r.get(2)).map_err(|e| EventLogError::Corrupt {
                seq: r.get(0),
                message: e.to_string(),
            })?;
            if let ProjectEvent::CleanupSet {
                key, after_days, ..
            } = event
            {
                match after_days {
                    Some(after_days) => {
                        let since_ms = r.get(1);
                        now.insert(
                            key,
                            CleanupSetting {
                                after_days,
                                since_ms,
                            },
                        );
                    }
                    None => {
                        now.remove(&key);
                    }
                }
            }
        }
        Ok(now)
    }

    /// Cleans up the project's runs `after_days` after they succeed, or with
    /// `None` no longer by themselves. False, with nothing appended, when it
    /// was so already.
    pub async fn set_cleanup(
        &self,
        key: &ProjectKey,
        after_days: Option<u32>,
        by: Actor,
    ) -> Result<bool> {
        if !self.exists(key).await? {
            return Err(missing(key));
        }
        if after_days == Some(0) {
            return Err(EventLogError::Refused(
                "the number of days must be 1 or more".into(),
            ));
        }
        if self.cleanups().await?.get(key).map(|s| s.after_days) == after_days {
            return Ok(false);
        }
        self.append(&ProjectEvent::CleanupSet {
            key: key.clone(),
            after_days,
            by,
        })
        .await?;
        Ok(true)
    }

    /// Closes an S3 folder to everyone but the project's members. Returns it
    /// as kept, and false, with nothing appended, when it was the project's
    /// already. Refused if it overlaps another project's, since who may read
    /// the overlap would be unclear.
    pub async fn add_folder(
        &self,
        key: &ProjectKey,
        folder: &str,
        by: Actor,
    ) -> Result<(String, bool)> {
        let folder = check_folder(folder)?;
        if !self.exists(key).await? {
            return Err(missing(key));
        }
        let (projects, key) = (self.clone(), key.clone());
        self.locked(async move {
            for f in projects.folders().await? {
                if f.project != key
                    && (cas::s3_inside(&folder, &f.folder) || cas::s3_inside(&f.folder, &folder))
                {
                    return Err(EventLogError::Refused(format!(
                        "{folder} overlaps {}, which is project {}'s: a folder belongs to one project",
                        f.folder, f.project
                    )));
                }
                if f.folder == folder {
                    return Ok((folder, false));
                }
            }
            let added = ProjectEvent::FolderAdded {
                key,
                folder: folder.clone(),
                by,
            };
            projects.append(&added).await?;
            Ok((folder, true))
        })
        .await
    }

    /// Opens a project's S3 folder again. Returns it as kept, and false,
    /// with nothing appended, when it was not the project's.
    pub async fn remove_folder(
        &self,
        key: &ProjectKey,
        folder: &str,
        by: Actor,
    ) -> Result<(String, bool)> {
        let folder = check_folder(folder)?;
        let (projects, key) = (self.clone(), key.clone());
        self.locked(async move {
            let theirs = projects
                .folders()
                .await?
                .iter()
                .any(|f| f.project == key && f.folder == folder);
            if theirs {
                let removed = ProjectEvent::FolderRemoved {
                    key,
                    folder: folder.clone(),
                    by,
                };
                projects.append(&removed).await?;
            }
            Ok((folder, theirs))
        })
        .await
    }

    /// Runs `change` while nothing else changes the folders: the database
    /// lock keeps out other processes, and [`CHANGING_FOLDERS`] the rest of
    /// this one, which shares its session and so its lock. It runs in a task
    /// of its own, so that it lets go of the lock even if whoever asked
    /// stops waiting.
    async fn locked<T: Send + 'static>(
        &self,
        change: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        const LOCK: &str = "project-folders";
        let client = self.client.clone();
        let changed = tokio::spawn(async move {
            let _changing = CHANGING_FOLDERS.lock().await;
            let mut tries = 0;
            while !client.try_lock(LOCK).await.map_err(db)? {
                tries += 1;
                if tries > 50 {
                    return Err(EventLogError::Refused(
                        "someone else is changing the projects' folders: try again".into(),
                    ));
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            let done = change.await;
            client.unlock(LOCK).await.map_err(db)?;
            done
        });
        changed
            .await
            .map_err(|e| EventLogError::Database(format!("the change did not finish: {e}")))?
    }

    async fn append(&self, event: &ProjectEvent) -> Result<()> {
        self.client
            .execute_unrepeated(
                "INSERT INTO elrio_project_events (ts_ms, payload) VALUES ($1, $2)",
                &[&crate::live::now_ms(), &serde_json::to_value(event)?],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Every project, by key, with the number of runs in each now.
    pub async fn list(&self) -> Result<Vec<ProjectView>> {
        let rows = self
            .client
            .query(
                "SELECT p.key, p.name, p.created_ms, count(c.run_id)
                 FROM elrio_projects p
                 LEFT JOIN elrio_run_places c ON c.project = p.key
                 GROUP BY p.key, p.name, p.created_ms ORDER BY p.key",
                &[],
            )
            .await
            .map_err(db)?;
        let cleanups = self.cleanups().await?;
        rows.iter()
            .map(|r| {
                let key: String = r.get(0);
                let runs: i64 = r.get(3);
                let key: ProjectKey = key.parse().map_err(|_| EventLogError::Corrupt {
                    seq: -1,
                    message: format!("bad project key {key}"),
                })?;
                Ok(ProjectView {
                    cleanup_after_days: cleanups.get(&key).map(|s| s.after_days),
                    key,
                    name: r.get(1),
                    created_ms: r.get(2),
                    runs: u64::try_from(runs).unwrap_or(0),
                })
            })
            .collect()
    }

    /// `key`, or it with the first number that makes it free.
    async fn free_key(&self, key: &ProjectKey) -> Result<ProjectKey> {
        if !self.exists(key).await? {
            return Ok(key.clone());
        }
        for n in 2..1000 {
            let k = key.with_suffix(n);
            if !self.exists(&k).await? {
                return Ok(k);
            }
        }
        Err(taken(key))
    }
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(EventLogError::Refused(
            "a project's name must be 1 to 100 characters".into(),
        ));
    }
    Ok(name.to_owned())
}

fn check_folder(folder: &str) -> Result<String> {
    cas::s3_folder(folder).ok_or_else(|| {
        EventLogError::Refused(format!(
            "{folder} is not an S3 folder, such as s3://lab-data/client-a/"
        ))
    })
}

fn taken(key: &ProjectKey) -> EventLogError {
    EventLogError::Refused(format!("the project key {key} is taken"))
}

fn missing(key: &ProjectKey) -> EventLogError {
    EventLogError::Refused(format!(
        "there is no project {key}; `elrio projects` lists them"
    ))
}

fn account_i64(n: core_types::account::AccountNumber) -> i64 {
    i64::try_from(n.get()).unwrap_or(i64::MAX)
}

fn number_of(n: i64) -> Option<core_types::account::AccountNumber> {
    u64::try_from(n)
        .ok()
        .and_then(core_types::account::AccountNumber::new)
}
