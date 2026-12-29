//! One store per install (ARCHITECTURE.md §5.3). An install is one database
//! and the one store it writes to. Each database has an install ID; the
//! first time it uses a store (and each machine's cache of it) it writes
//! the ID there, and any other install is refused before anything is read
//! or written. A person can take a store over on purpose, which is
//! recorded in the install's own history. Nothing here is hashed.

use std::path::{Path, PathBuf};

use cas::{Held, LocalStore, Locked, Marked, RemoteStore};
use core_types::ids::InstallId;
use core_types::install::{InstallEvent, Place, StoreMarker};
use core_types::reuse::Actor;
use futures::{StreamExt, TryStreamExt};

use crate::eventlog::EventLogError;
use crate::session::{Db, DbError};

/// Why an install cannot use a database or a store.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error(
        "this database was made by an older elrio (before install IDs, or with runs numbered \
         in projects), and cannot be used; start a fresh one and point `--db` at it (for the one `elrio db up` starts: \
         `docker rm -f elrio-db && docker volume rm elrio-db`, then `elrio db up`)"
    )]
    OldDatabase,
    #[error(
        "this database was last used by an older elrio, and needs updating before this one can \
         use it; update it with `elrio db migrate`, which keeps everything in it"
    )]
    DatabaseBehind,
    #[error(
        "this database was updated by a newer elrio ({by}), and this one ({}) can no longer \
         use it; install the newest elrio",
        core_types::VERSION
    )]
    NewerDatabase { by: String },
    #[error("{what} {location} belongs to another install ({owner}); point `{flag}` at {yours}")]
    OtherInstall {
        what: &'static str,
        location: String,
        owner: InstallId,
        flag: &'static str,
        yours: &'static str,
    },
    #[error(
        "{what} {location} holds files from before install IDs; point `{flag}` at a new one, \
         or take it over with `elrio store take-over --from none`"
    )]
    FromBefore {
        what: &'static str,
        location: String,
        flag: &'static str,
    },
    #[error("{what} {location} has an install marker that cannot be read: {message}")]
    BadMarker {
        what: &'static str,
        location: String,
        message: String,
    },
    #[error("cannot take over {what} {location}: {why}; nothing was changed")]
    TakeOver {
        what: &'static str,
        location: String,
        why: String,
    },
    #[error(
        "{location} holds {files} files ({}) from runs made without S3, and some are not in \
         {remote}, so this may be their only copy. With S3 on, elrio deletes files from this \
         folder to save space, so it stopped, and changed nothing. To use S3, copy them first \
         with `elrio --store {} --cas {remote} store copy-to-s3`, or point `--store` at a new \
         folder and leave them here",
        crate::images::human_bytes(*bytes),
        shell_word(location)
    )]
    OnlyCopy {
        location: String,
        remote: String,
        files: usize,
        bytes: u64,
    },
    #[error(
        "another elrio command is using {location} without S3, and may still write results \
         there; stop it, then try again (`elrio serve --stop` stops the web server an agent \
         started)"
    )]
    InUse { location: String },
    #[error(
        "another elrio command is using {location} as its cache of results in S3, and deletes \
         files there to make room; use the same S3 store with `--cas` (or ELRIO_CAS), point \
         `--store` at another folder, or stop that command and try again (`elrio serve --stop` \
         stops the web server an agent started)"
    )]
    InUseAsCache { location: String },
    #[error("the files in {location} are being copied to S3; try again when that has finished")]
    BeingCopied { location: String },
    #[error("no S3 store to copy to; name one with `--cas s3://<bucket>/<prefix>`")]
    NoRemote,
    #[error(
        "{} of {files} files could not be copied, so S3 stays off for this folder; nothing \
         was deleted, and running this again carries on:\n{}",
        failed.len(),
        failed.iter().take(20).map(|f| format!("  - {f}")).collect::<Vec<_>>().join("\n")
    )]
    NotCopied { files: usize, failed: Vec<String> },
    #[error(transparent)]
    Cas(#[from] cas::CasError),
    #[error(transparent)]
    EventLog(#[from] EventLogError),
}

type Result<T> = std::result::Result<T, InstallError>;

/// How many files are looked up in, or copied to, S3 at once.
const AT_ONCE: usize = 16;

/// Each file with whether `remote` has it, in any order.
fn look_up(
    remote: &RemoteStore,
    held: Vec<Held>,
) -> impl futures::Stream<Item = cas::Result<(Held, bool)>> + Unpin + Send {
    futures::stream::iter(held)
        .map(move |h: Held| async move {
            let there = remote.has_held(&h).await?;
            Ok((h, there))
        })
        .buffer_unordered(AT_ONCE)
}

/// `s` as one word of a shell command.
pub fn shell_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn db(e: DbError) -> InstallError {
    InstallError::EventLog(EventLogError::Database(e.to_string()))
}

/// Handle to the install's ID and its own history.
#[derive(Debug, Clone)]
pub struct Install {
    client: Db,
}

impl Install {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// This database's install ID, made when its schema was created.
    pub async fn id(&self) -> Result<InstallId> {
        let row = self
            .client
            .query_one("SELECT id FROM elrio_install", &[])
            .await
            .map_err(db)?;
        let id: String = row.get(0);
        id.parse().map_err(|e| {
            InstallError::EventLog(EventLogError::Database(format!(
                "install ID {id:?} is not a ULID: {e}"
            )))
        })
    }

    /// Records that `by` moved the install from one elrio version to another.
    pub async fn record_upgrade(&self, from: Option<&str>, to: &str, by: Actor) -> Result<()> {
        self.append(&InstallEvent::Upgraded {
            from: from.map(str::to_owned),
            to: to.to_owned(),
            by,
        })
        .await
    }

    /// Records that `by` took the install's machines down, or brought them
    /// back.
    pub async fn record_change(
        &self,
        change: crate::launch::Change,
        version: &str,
        by: Actor,
    ) -> Result<InstallChange> {
        let version = version.to_owned();
        let event = match change {
            crate::launch::Change::Up => InstallEvent::Up {
                version: version.clone(),
                by: by.clone(),
            },
            crate::launch::Change::Down => InstallEvent::Down {
                version: version.clone(),
                by: by.clone(),
            },
        };
        self.append(&event).await?;
        Ok(InstallChange {
            ts_ms: crate::live::now_ms(),
            change,
            version,
            by,
        })
    }

    /// Every upgrade, newest first.
    pub async fn upgrades(&self) -> Result<Vec<Upgrade>> {
        let mut out: Vec<Upgrade> = self
            .history()
            .await?
            .into_iter()
            .filter_map(|(ts_ms, e)| match e {
                InstallEvent::Upgraded { from, to, by } => Some(Upgrade {
                    ts_ms,
                    from,
                    to,
                    by,
                }),
                _ => None,
            })
            .collect();
        out.reverse();
        Ok(out)
    }

    async fn append(&self, event: &InstallEvent) -> Result<()> {
        let payload = serde_json::to_value(event).map_err(EventLogError::from)?;
        self.client
            .execute_unrepeated(
                "INSERT INTO elrio_install_events (ts_ms, payload) VALUES ($1, $2)",
                &[&crate::live::now_ms(), &payload],
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Every claim and takeover, oldest first, with its time in
    /// milliseconds since the Unix epoch.
    pub async fn history(&self) -> Result<Vec<(i64, InstallEvent)>> {
        let rows = self
            .client
            .query(
                "SELECT ts_ms, payload FROM elrio_install_events ORDER BY seq",
                &[],
            )
            .await
            .map_err(db)?;
        rows.iter()
            .map(|r| {
                let payload: serde_json::Value = r.get(1);
                Ok((
                    r.get(0),
                    serde_json::from_value(payload).map_err(EventLogError::from)?,
                ))
            })
            .collect()
    }
}

/// Who a place belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Its marker names this install.
    Ours,
    /// No marker and no files: the first install to use it claims it.
    Unclaimed,
    /// Its marker names another install.
    Other(InstallId),
    /// No marker, but files: used before install IDs.
    FromBefore,
}

/// A place to check, and how to talk about it.
struct Target<'a> {
    place: Place,
    what: &'static str,
    flag: &'static str,
    yours: &'static str,
    marked: &'a dyn Marked,
}

impl Target<'_> {
    async fn marker(&self) -> Result<Option<InstallId>> {
        let Some(bytes) = self.marked.read_marker().await? else {
            return Ok(None);
        };
        serde_json::from_slice::<StoreMarker>(&bytes)
            .map(|m| Some(m.install))
            .map_err(|e| InstallError::BadMarker {
                what: self.what,
                location: self.marked.location(),
                message: e.to_string(),
            })
    }

    async fn owner(&self, us: InstallId) -> Result<Owner> {
        let of = |id: InstallId| {
            if id == us {
                Owner::Ours
            } else {
                Owner::Other(id)
            }
        };
        if let Some(id) = self.marker().await? {
            return Ok(of(id));
        }
        if !self.marked.holds_files().await? {
            return Ok(Owner::Unclaimed);
        }
        // A process of the same install may have claimed it since we
        // looked: a claim writes the marker before any file.
        Ok(self.marker().await?.map_or(Owner::FromBefore, of))
    }

    /// Why this place cannot be used, if it cannot.
    fn refusal(&self, owner: Owner) -> Option<InstallError> {
        match owner {
            Owner::Ours | Owner::Unclaimed => None,
            Owner::Other(owner) => Some(InstallError::OtherInstall {
                what: self.what,
                location: self.marked.location(),
                owner,
                flag: self.flag,
                yours: self.yours,
            }),
            Owner::FromBefore => Some(InstallError::FromBefore {
                what: self.what,
                location: self.marked.location(),
                flag: self.flag,
            }),
        }
    }

    /// Writes our marker if there is none and records the claim.
    async fn claim(&self, install: &Install, us: InstallId) -> Result<()> {
        if self.marked.create_marker(marker_bytes(us)?).await? {
            return install
                .append(&InstallEvent::StoreClaimed {
                    place: self.place,
                    location: self.marked.location(),
                })
                .await;
        }
        // Someone wrote one first: ours, or another install's.
        match self.marker().await? {
            Some(id) if id == us => Ok(()),
            Some(id) => Err(InstallError::OtherInstall {
                what: self.what,
                location: self.marked.location(),
                owner: id,
                flag: self.flag,
                yours: self.yours,
            }),
            None => Err(InstallError::BadMarker {
                what: self.what,
                location: self.marked.location(),
                message: "it was written and then removed".into(),
            }),
        }
    }
}

fn marker_bytes(us: InstallId) -> Result<Vec<u8>> {
    let mut bytes =
        serde_json::to_vec(&StoreMarker { install: us }).map_err(EventLogError::from)?;
    bytes.push(b'\n');
    Ok(bytes)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| cas::CasError::Join(e.to_string()).into())
}

/// A place that was taken over, and from whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenOver {
    pub place: Place,
    pub location: String,
    pub from: Option<InstallId>,
}

/// How far [`Places::copy_to_s3`] has got, and what it did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Copied {
    /// Files copied, and their size.
    pub files: usize,
    pub bytes: u64,
    /// Files to copy in all, and their size.
    pub of_files: usize,
    pub of_bytes: u64,
}

/// What one install's commands read and write: the local root (the store
/// itself, or this machine's cache) and, if blobs live in S3, the bucket.
#[derive(Debug)]
pub struct Places {
    pub local: LocalStore,
    pub remote: Option<RemoteStore>,
}

impl Places {
    /// The places `--store` and `--cas` name, as `Engine::open` opens them.
    /// Creates the local root, but writes no marker.
    pub fn open(root: &Path, cas: Option<&str>) -> crate::run::Result<Self> {
        let root = crate::run::absolute_root(root)?;
        let remote = cas
            .map(|url| RemoteStore::s3(url, root.join("tmp").join("download")))
            .transpose()?;
        Ok(Self {
            local: LocalStore::open(&root)?,
            remote,
        })
    }

    /// The bucket first, then the local root.
    fn targets(&self) -> Vec<Target<'_>> {
        match &self.remote {
            Some(remote) => vec![
                Target {
                    place: Place::Store,
                    what: "the store",
                    flag: "--cas",
                    yours: "a store of your own",
                    marked: remote,
                },
                Target {
                    place: Place::Cache,
                    what: "this machine's cache",
                    flag: "--store",
                    yours: "a folder of your own",
                    marked: &self.local,
                },
            ],
            None => vec![Target {
                place: Place::Store,
                what: "the store",
                flag: "--store",
                yours: "a folder of your own",
                marked: &self.local,
            }],
        }
    }

    /// Who each place belongs to, without claiming anything.
    pub async fn owners(&self, install: &Install) -> Result<Vec<(Place, String, Owner)>> {
        let us = install.id().await?;
        let mut out = Vec::new();
        for t in self.targets() {
            out.push((t.place, t.marked.location(), t.owner(us).await?));
        }
        Ok(out)
    }

    /// Checks that every place is this install's, claiming any unclaimed
    /// one. Refuses, writing nothing, if any belongs to another install or
    /// holds files from before install IDs, or if the local root would become
    /// a cache while it holds the only copy of something.
    ///
    /// The local root stays locked until `self.local` and its clones are
    /// gone, so that meanwhile no other process uses it in another role: as
    /// a cache, it may lose files that a store must keep.
    pub async fn claim(&mut self, install: &Install) -> Result<()> {
        self.check_owners(install).await?;
        let place = match self.remote {
            None => Place::Store,
            Some(_) => Place::Cache,
        };
        loop {
            match self.local.lock_as(place).await? {
                Locked::Ready(local) => {
                    self.local = local;
                    break;
                }
                Locked::ToChange(lock) => {
                    if let Some(remote) = &self.remote {
                        self.check_may_be_cache(install, remote).await?;
                        lock.set_role(place)?;
                    } else if !lock.try_set_role(place)? {
                        // Reading a store needs no lock.
                        break;
                    }
                }
                Locked::Busy(was) => return Err(self.busy(place, was)),
            }
        }
        self.claim_unclaimed(install).await?;
        if self.remote.is_none() {
            let earlier = self.earlier(install).await?;
            self.local = self.local.clone().also_reading(earlier);
        }
        Ok(())
    }

    /// The other folders on this machine that this install has used as its
    /// store and that are still its, the latest first: until 2026-12-27 each
    /// folder elrio ran in had a store of its own.
    pub async fn earlier(&self, install: &Install) -> Result<Vec<PathBuf>> {
        let us = install.id().await?;
        let mut out: Vec<PathBuf> = Vec::new();
        for (_, event) in install.history().await?.into_iter().rev() {
            let (InstallEvent::StoreClaimed {
                place: Place::Store,
                location,
            }
            | InstallEvent::StoreTakenOver {
                place: Place::Store,
                location,
                ..
            }) = event
            else {
                continue;
            };
            let root = PathBuf::from(location);
            if root == self.local.root() || out.contains(&root) || !cas::is_store(&root) {
                continue;
            }
            // One that another install took over, or that cannot be read,
            // holds nothing for this install.
            let Ok(store) = LocalStore::open(&root) else {
                continue;
            };
            let marker = store.read_marker().await.ok().flatten();
            let ours = marker
                .and_then(|m| serde_json::from_slice::<StoreMarker>(&m).ok())
                .is_some_and(|m| m.install == us);
            if ours {
                out.push(root);
            }
        }
        Ok(out)
    }

    /// The earlier folders whose files S3 may lack: those that hold files and
    /// were never copied there, which makes a folder a cache. Each comes with
    /// this one's bucket, so that [`Places::copy_to_s3`] copies it. None
    /// without S3, where earlier folders are read where they are.
    pub async fn earlier_to_copy(&self, install: &Install) -> Result<Vec<Self>> {
        if self.remote.is_none() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for root in self.earlier(install).await? {
            let local = LocalStore::open(&root)?;
            if local.role()? != Some(Place::Cache) && local.holds_files().await? {
                out.push(Self {
                    local,
                    remote: self.remote.clone(),
                });
            }
        }
        Ok(out)
    }

    /// Why the local root cannot be used as a `wanted`: another process is
    /// using it as what it `was`, or is copying it to S3.
    fn busy(&self, wanted: Place, was: Option<Place>) -> InstallError {
        let location = self.local.location();
        match (wanted, was) {
            (Place::Store, Some(Place::Cache)) => InstallError::InUseAsCache { location },
            (Place::Cache, Some(Place::Store) | None) => InstallError::InUse { location },
            _ => InstallError::BeingCopied { location },
        }
    }

    /// Refuses unless everything in the local root is in `remote` too, or
    /// the root has only ever been a cache.
    async fn check_may_be_cache(&self, install: &Install, remote: &RemoteStore) -> Result<()> {
        if !self.local.holds_files().await?
            || (self.local.role()?.is_none() && self.was_only_a_cache(install).await?)
        {
            return Ok(());
        }
        self.refuse_only_copy(remote).await
    }

    /// For a folder last used by an elrio that recorded no role: whether it
    /// was never claimed as the store, and holds none of the files that only
    /// a store has.
    async fn was_only_a_cache(&self, install: &Install) -> Result<bool> {
        let here = self.local.location();
        let was_store = install.history().await?.iter().any(|(_, e)| {
            matches!(e, InstallEvent::StoreClaimed { place: Place::Store, location }
                | InstallEvent::StoreTakenOver { place: Place::Store, location, .. }
                if *location == here)
        });
        let local = self.local.clone();
        let records = blocking(move || local.held_records()).await?;
        Ok(!was_store && records.is_empty())
    }

    async fn refuse_only_copy(&self, remote: &RemoteStore) -> Result<()> {
        let local = self.local.clone();
        let held = blocking(move || local.held()).await?;
        let (files, bytes) = (held.len(), held.iter().map(Held::size).sum());
        let mut found = look_up(remote, held);
        while let Some((_, there)) = found.try_next().await? {
            if !there {
                return Err(InstallError::OnlyCopy {
                    location: self.local.location(),
                    remote: remote.location(),
                    files,
                    bytes,
                });
            }
        }
        Ok(())
    }

    /// Copies everything in the local root that S3 does not have, checking
    /// each result against its digest, and makes the root a cache. Deletes
    /// nothing. Refuses while another process uses the root as the store.
    /// If any file cannot be copied, the root stays the store.
    pub async fn copy_to_s3(
        &self,
        install: &Install,
        progress: &(dyn Fn(Copied) + Sync),
    ) -> Result<Copied> {
        let remote = self.remote.as_ref().ok_or(InstallError::NoRemote)?;
        self.check_owners(install).await?;
        // A cache stays one meanwhile, and a store is used by nobody else.
        let lock = self.local.lock_as(Place::Cache).await?;
        if let Locked::Busy(was) = lock {
            return Err(self.busy(Place::Cache, was));
        }
        self.claim_unclaimed(install).await?;
        let local = self.local.clone();
        let held = blocking(move || local.held()).await?;
        let mut missing = Vec::new();
        let mut looked_up = look_up(remote, held);
        while let Some((h, there)) = looked_up.try_next().await? {
            if !there {
                missing.push(h);
            }
        }
        // Image records last: each names an archive that must be there.
        missing.sort_by_key(|h| matches!(h, Held::Image { .. }));
        let mut done = Copied {
            of_files: missing.len(),
            of_bytes: missing.iter().map(Held::size).sum(),
            ..Copied::default()
        };
        progress(done);
        let mut failed = Vec::new();
        let mut copies = futures::stream::iter(missing)
            .map(|h: Held| async move {
                let copied = remote.copy_held(&self.local, &h).await;
                (h, copied)
            })
            .buffered(AT_ONCE);
        while let Some((h, copied)) = copies.next().await {
            match copied {
                Ok(()) => {
                    done.files += 1;
                    done.bytes += h.size();
                    progress(done);
                }
                Err(e) => failed.push(e.to_string()),
            }
        }
        if !failed.is_empty() {
            return Err(InstallError::NotCopied {
                files: done.of_files,
                failed,
            });
        }
        if let Locked::ToChange(local) = &lock {
            local.set_role(Place::Cache)?;
        }
        Ok(done)
    }

    async fn check_owners(&self, install: &Install) -> Result<()> {
        let us = install.id().await?;
        for t in self.targets() {
            if let Some(refusal) = t.refusal(t.owner(us).await?) {
                return Err(refusal);
            }
        }
        Ok(())
    }

    async fn claim_unclaimed(&self, install: &Install) -> Result<()> {
        let us = install.id().await?;
        let targets = self.targets();
        let mut owners = Vec::new();
        for t in &targets {
            owners.push(t.owner(us).await?);
        }
        for (t, owner) in targets.iter().zip(owners) {
            if owner == Owner::Unclaimed {
                t.claim(install, us).await?;
            }
        }
        Ok(())
    }

    /// Makes every place this install's: each must be ours already,
    /// unclaimed, or belong to `from` (`None`: hold files from before
    /// install IDs). Otherwise nothing changes. Each takeover is recorded.
    pub async fn take_over(
        &self,
        install: &Install,
        from: Option<InstallId>,
        by: Actor,
    ) -> Result<Vec<TakenOver>> {
        let us = install.id().await?;
        let targets = self.targets();
        let mut owners = Vec::new();
        for t in &targets {
            let owner = t.owner(us).await?;
            let why = match (owner, from) {
                (Owner::Ours | Owner::Unclaimed, _) => None,
                (Owner::Other(id), Some(f)) if id == f => None,
                (Owner::FromBefore, None) => None,
                (Owner::Other(id), Some(f)) => Some(format!(
                    "it belongs to install {id}, and `--from` names {f}"
                )),
                (Owner::Other(id), None) => Some(format!(
                    "it belongs to install {id}, and `--from none` is for files from before install IDs"
                )),
                (Owner::FromBefore, Some(_)) => Some(
                    "it holds files from before install IDs, so take it over with `--from none`"
                        .into(),
                ),
            };
            if let Some(why) = why {
                return Err(InstallError::TakeOver {
                    what: t.what,
                    location: t.marked.location(),
                    why,
                });
            }
            owners.push(owner);
        }
        let mut taken = Vec::new();
        for (t, owner) in targets.iter().zip(owners) {
            match owner {
                Owner::Ours => {}
                Owner::Unclaimed => t.claim(install, us).await?,
                Owner::Other(_) | Owner::FromBefore => {
                    t.marked.replace_marker(marker_bytes(us)?).await?;
                    let location = t.marked.location();
                    install
                        .append(&InstallEvent::StoreTakenOver {
                            place: t.place,
                            location: location.clone(),
                            from,
                            by: by.clone(),
                        })
                        .await?;
                    taken.push(TakenOver {
                        place: t.place,
                        location,
                        from,
                    });
                }
            }
        }
        Ok(taken)
    }
}

/// `elrio cloud up` or `down`, as the install's history keeps it.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct InstallChange {
    /// When, in milliseconds since the Unix epoch.
    pub ts_ms: i64,
    pub change: crate::launch::Change,
    pub version: String,
    pub by: Actor,
}

/// One upgrade of the install, as the API lists it.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Upgrade {
    /// When, in milliseconds since the Unix epoch.
    pub ts_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub to: String,
    pub by: Actor,
}
