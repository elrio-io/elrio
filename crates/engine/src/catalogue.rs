//! The pipeline catalogue (ARCHITECTURE.md §17): named versions of
//! pipelines, each a snapshot of a folder kept in the store as a tree, with
//! an append-only history of every change.
//!
//! Snapshots are taken from a local folder or from a git repository at one
//! commit, with the machine's own `git` and sign-in. Running a version
//! materialises its tree once per machine; no machine that runs pipelines
//! reads a repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use cas::BlobStore;
use core_types::catalogue::{CatalogueEvent, PipelineSource};
use core_types::exec::PinnedImage;
use core_types::project::PipelineCode;
use core_types::reuse::Actor;
use core_types::spec::Spec;
use core_types::{Digest, Name};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::pipelines::PIPELINE_FILE;
use crate::session::{Db, DbError};

#[derive(Debug, thiserror::Error)]
pub enum CatalogueError {
    #[error("there is no pipeline {name} in the catalogue; it holds: {available}")]
    NoPipeline { name: String, available: String },
    #[error("pipeline {name} has no version {version}; it has: {versions}")]
    NoVersion {
        name: String,
        version: String,
        versions: String,
    },
    #[error("{name} {version} is retired; its default is {default}")]
    Retired {
        name: String,
        version: String,
        default: String,
    },
    #[error(
        "{name} {version} is already in the catalogue with other files; a version never changes, so add this as a new version"
    )]
    VersionExists { name: String, version: String },
    #[error("{name} {version} is the default; make another version the default first")]
    RetiringDefault { name: String, version: String },
    #[error(
        "{0:?} is not a version label: use letters, digits, `.`, `-` and `_`, starting with a letter or digit"
    )]
    BadVersion(String),
    #[error(
        "{name} has no versions yet; add one with `elrio pipelines add {name} <source> --version <label>`"
    )]
    NoVersions { name: String },
    #[error("{name} is already in the catalogue, with the code {code}")]
    PipelineExists { name: String, code: String },
    #[error("the code {0} is taken; choose another with `--code`")]
    CodeTaken(String),
    #[error(
        "this pipeline.json names the pipeline {named}, not {name}; change its \"pipeline\" line or add it as {named}"
    )]
    WrongPipeline { name: String, named: String },
    #[error("{0}")]
    Source(String),
    #[error("database: {0}")]
    Database(String),
    #[error(transparent)]
    Cas(#[from] cas::CasError),
}

impl From<DbError> for CatalogueError {
    fn from(e: DbError) -> Self {
        Self::Database(e.to_string())
    }
}

type Result<T> = std::result::Result<T, CatalogueError>;

/// One version in the catalogue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CatalogueEntry {
    pub name: Name,
    pub version: String,
    pub tree: Digest,
    pub source: PipelineSource,
    pub spec: Spec,
    pub is_default: bool,
    pub retired: bool,
    pub added_ms: i64,
    pub added_by: Actor,
}

/// Whether adding a version changed the catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    Added,
    /// The same name, version and files were already there.
    Unchanged,
}

/// What adding a version did: whether it changed the catalogue, and the
/// code of the pipeline if the version brought it into the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedVersion {
    pub added: Added,
    pub new_pipeline: Option<PipelineCode>,
}

/// A pipeline in the catalogue, with its code (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineEntry {
    pub name: Name,
    pub code: PipelineCode,
}

/// The catalogue's tables, on the event log's connection.
#[derive(Debug, Clone)]
pub struct Catalogue {
    client: Db,
}

fn json<T: Serialize>(v: &T) -> Result<serde_json::Value> {
    serde_json::to_value(v).map_err(|e| CatalogueError::Database(e.to_string()))
}

fn entry(row: &tokio_postgres::Row) -> Result<CatalogueEntry> {
    let bad = |e: String| CatalogueError::Database(format!("bad catalogue row: {e}"));
    let name: String = row.get("name");
    let tree: String = row.get("tree");
    Ok(CatalogueEntry {
        name: name.parse().map_err(|e| bad(format!("{e}")))?,
        version: row.get("version"),
        tree: tree.parse().map_err(|_| bad(format!("tree {tree}")))?,
        source: serde_json::from_value(row.get("source")).map_err(|e| bad(e.to_string()))?,
        spec: serde_json::from_value(row.get("spec")).map_err(|e| bad(e.to_string()))?,
        is_default: row.get("is_default"),
        retired: row.get("retired"),
        added_ms: row.get("added_ms"),
        added_by: serde_json::from_value(row.get("added_by")).map_err(|e| bad(e.to_string()))?,
    })
}

impl Catalogue {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// Every version, by name and then in the order they were added.
    pub async fn list(&self) -> Result<Vec<CatalogueEntry>> {
        let rows = self
            .client
            .query(
                "SELECT c.name, c.version, c.tree, c.source, c.spec, c.is_default, c.retired,
                        c.added_ms, e.payload->'by' AS added_by
                 FROM elrio_catalogue c JOIN elrio_catalogue_events e ON e.seq = c.seq
                 ORDER BY c.name, c.seq",
                &[],
            )
            .await?;
        rows.iter().map(entry).collect()
    }

    /// Every pipeline, by name, with its code; some may have no versions.
    pub async fn pipelines(&self) -> Result<Vec<PipelineEntry>> {
        let rows = self
            .client
            .query("SELECT name, code FROM elrio_pipelines ORDER BY name", &[])
            .await?;
        rows.iter()
            .map(|r| {
                let (name, code): (String, String) = (r.get(0), r.get(1));
                let bad = |what: &str| CatalogueError::Database(format!("bad pipeline {what}"));
                Ok(PipelineEntry {
                    name: name.parse().map_err(|_| bad("name"))?,
                    code: code.parse().map_err(|_| bad("code"))?,
                })
            })
            .collect()
    }

    /// A pipeline's code, if it is in the catalogue.
    pub async fn code_of(&self, name: &Name) -> Result<Option<PipelineCode>> {
        let row = self
            .client
            .query_opt(
                "SELECT code FROM elrio_pipelines WHERE name = $1",
                &[&name.as_str()],
            )
            .await?;
        row.map(|r| {
            let code: String = r.get(0);
            code.parse()
                .map_err(|_| CatalogueError::Database(format!("bad pipeline code {code}")))
        })
        .transpose()
    }

    /// Adds a pipeline, with no versions, and gives it a code: `code`, or
    /// one suggested from its name with a number added if taken. A name
    /// joins once, and a code is never given twice.
    pub async fn add_pipeline(
        &self,
        name: &Name,
        code: Option<PipelineCode>,
        by: Actor,
    ) -> Result<PipelineCode> {
        if let Some(there) = self.code_of(name).await? {
            return Err(CatalogueError::PipelineExists {
                name: name.to_string(),
                code: there.to_string(),
            });
        }
        let asked = code.is_some();
        let base = code.unwrap_or_else(|| PipelineCode::suggest(name.as_str()));
        for n in 1..1000u32 {
            let code = if n == 1 {
                base.clone()
            } else {
                base.with_suffix(n)
            };
            let event = CatalogueEvent::PipelineAdded {
                name: name.clone(),
                code: code.clone(),
                by: by.clone(),
            };
            let added = self
                .client
                .execute_unrepeated(
                    "WITH e AS (
                       INSERT INTO elrio_catalogue_events (ts_ms, payload)
                       SELECT $1, $2 WHERE NOT EXISTS (SELECT 1 FROM elrio_pipelines WHERE code = $4)
                       RETURNING seq, ts_ms)
                     INSERT INTO elrio_pipelines (name, code, added_ms, seq)
                     SELECT $3, $4, ts_ms, seq FROM e",
                    &[
                        &crate::live::now_ms(),
                        &json(&event)?,
                        &name.as_str(),
                        &code.as_str(),
                    ],
                )
                .await;
            let taken = match added {
                Ok(1) => return Ok(code),
                Ok(_) => true,
                Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {
                    // The name joined at the same moment, or the code was taken.
                    if let Some(there) = self.code_of(name).await? {
                        return Err(CatalogueError::PipelineExists {
                            name: name.to_string(),
                            code: there.to_string(),
                        });
                    }
                    true
                }
                Err(e) => return Err(e.into()),
            };
            if taken && asked {
                return Err(CatalogueError::CodeTaken(code.to_string()));
            }
        }
        Err(CatalogueError::CodeTaken(base.to_string()))
    }

    /// The version to run: `version`, or the pipeline's default.
    pub async fn find(&self, name: &str, version: Option<&str>) -> Result<CatalogueEntry> {
        let all = self.list().await?;
        let versions: Vec<&CatalogueEntry> =
            all.iter().filter(|e| e.name.as_str() == name).collect();
        if versions.is_empty() {
            let pipelines = self.pipelines().await?;
            if pipelines.iter().any(|p| p.name.as_str() == name) {
                return Err(CatalogueError::NoVersions {
                    name: name.to_owned(),
                });
            }
            let names: Vec<&str> = pipelines.iter().map(|p| p.name.as_str()).collect();
            return Err(CatalogueError::NoPipeline {
                name: name.to_owned(),
                available: if names.is_empty() {
                    "nothing yet; add one with `elrio pipelines add`".to_owned()
                } else {
                    names.join(", ")
                },
            });
        }
        let default = versions
            .iter()
            .find(|e| e.is_default)
            .map(|e| e.version.clone())
            .unwrap_or_default();
        let found = match version {
            None => versions.iter().find(|e| e.is_default),
            Some(v) => versions.iter().find(|e| e.version == v),
        };
        let Some(found) = found else {
            return Err(CatalogueError::NoVersion {
                name: name.to_owned(),
                version: version.unwrap_or("(default)").to_owned(),
                versions: versions
                    .iter()
                    .map(|e| e.version.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        };
        if found.retired {
            return Err(CatalogueError::Retired {
                name: name.to_owned(),
                version: found.version.clone(),
                default,
            });
        }
        Ok((*found).clone())
    }

    /// Adds a version whose snapshot is already in the store. The first
    /// version of a pipeline becomes its default. A pipeline the catalogue
    /// does not have joins first, with `code` or a suggested one. A spec
    /// that names another pipeline is refused.
    #[allow(clippy::too_many_arguments)]
    pub async fn add(
        &self,
        name: &Name,
        version: &str,
        tree: Digest,
        source: &PipelineSource,
        spec: &Spec,
        code: Option<PipelineCode>,
        by: Actor,
    ) -> Result<AddedVersion> {
        if !core_types::catalogue::valid_version(version) {
            return Err(CatalogueError::BadVersion(version.to_owned()));
        }
        if let Some(named) = spec.pipeline.as_ref().filter(|n| *n != name) {
            return Err(CatalogueError::WrongPipeline {
                name: name.to_string(),
                named: named.to_string(),
            });
        }
        let new_pipeline = match self.code_of(name).await? {
            Some(_) => None,
            None => Some(self.add_pipeline(name, code, by.clone()).await?),
        };
        let added = self
            .add_version(name, version, tree, source, spec, by)
            .await?;
        Ok(AddedVersion {
            added,
            new_pipeline,
        })
    }

    async fn add_version(
        &self,
        name: &Name,
        version: &str,
        tree: Digest,
        source: &PipelineSource,
        spec: &Spec,
        by: Actor,
    ) -> Result<Added> {
        if let Some(row) = self
            .client
            .query_opt(
                "SELECT tree FROM elrio_catalogue WHERE name = $1 AND version = $2",
                &[&name.as_str(), &version],
            )
            .await?
        {
            let there: String = row.get(0);
            return if there == tree.to_hex() {
                Ok(Added::Unchanged)
            } else {
                Err(CatalogueError::VersionExists {
                    name: name.to_string(),
                    version: version.to_owned(),
                })
            };
        }
        let event = CatalogueEvent::VersionAdded {
            name: name.clone(),
            version: version.to_owned(),
            tree,
            source: source.clone(),
            spec: Box::new(spec.clone()),
            by,
        };
        // One statement: the event and its projection, or neither. A second
        // add of the same version at once fails on the primary key.
        self.client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_catalogue_events (ts_ms, payload) VALUES ($1, $2) RETURNING seq)
                 INSERT INTO elrio_catalogue
                   (name, version, tree, source, spec, is_default, retired, added_ms, seq)
                 SELECT $3, $4, $5, $6, $7,
                        NOT EXISTS (SELECT 1 FROM elrio_catalogue WHERE name = $3),
                        FALSE, $1, e.seq
                 FROM e",
                &[
                    &crate::live::now_ms(),
                    &json(&event)?,
                    &name.as_str(),
                    &version,
                    &tree.to_hex(),
                    &json(source)?,
                    &json(spec)?,
                ],
            )
            .await?;
        Ok(Added::Added)
    }

    /// The exact image recorded for each image a version names.
    pub async fn images(&self, name: &str, version: &str) -> Result<BTreeMap<String, PinnedImage>> {
        let rows = self
            .client
            .query(
                "SELECT image, id, platform, pull_ref FROM elrio_version_images
                 WHERE name = $1 AND version = $2",
                &[&name, &version],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let pin = PinnedImage {
                    digest: r.get(1),
                    platform: r.get(2),
                    pull_ref: r.get(3),
                };
                (r.get(0), pin)
            })
            .collect())
    }

    /// A name for each of these exact images that some version names, by the
    /// image's ID. An ID never changes what it means, so any version's name
    /// for it will do; the first in the alphabet is taken.
    pub async fn image_names(&self, ids: &[String]) -> Result<BTreeMap<String, String>> {
        let rows = self
            .client
            .query(
                "SELECT id, min(image) FROM elrio_version_images WHERE id = ANY($1) GROUP BY id",
                &[&ids],
            )
            .await?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// Records the exact image for each name the version has no record of,
    /// and returns every record. The first record of a name stays.
    pub async fn pin_images(
        &self,
        name: &Name,
        version: &str,
        images: &BTreeMap<String, PinnedImage>,
        by: &Actor,
    ) -> Result<BTreeMap<String, PinnedImage>> {
        let there = self.images(name.as_str(), version).await?;
        for (image, pin) in images.iter().filter(|(i, _)| !there.contains_key(*i)) {
            let event = CatalogueEvent::ImagePinned {
                name: name.clone(),
                version: version.to_owned(),
                image: image.clone(),
                id: pin.digest.clone(),
                platform: pin.platform.clone(),
                pull_ref: pin.pull_ref.clone(),
                by: by.clone(),
            };
            // One statement: the event and its projection, or neither. If
            // another launch recorded it first, the primary key refuses this,
            // so it is also safe to repeat after losing the connection.
            let added = self
                .client
                .execute(
                    "WITH e AS (
                       INSERT INTO elrio_catalogue_events (ts_ms, payload) VALUES ($1, $2) RETURNING seq)
                     INSERT INTO elrio_version_images
                       (name, version, image, id, platform, pull_ref, seq)
                     SELECT $3, $4, $5, $6, $7, $8, e.seq FROM e",
                    &[
                        &crate::live::now_ms(),
                        &json(&event)?,
                        &name.as_str(),
                        &version,
                        &image,
                        &pin.digest,
                        &pin.platform,
                        &pin.pull_ref,
                    ],
                )
                .await;
            match added {
                Err(e) if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) => {}
                other => {
                    other?;
                }
            }
        }
        self.images(name.as_str(), version).await
    }

    /// Makes `version` the pipeline's default.
    pub async fn set_default(&self, name: &str, version: &str, by: Actor) -> Result<()> {
        let e = self.find(name, Some(version)).await?;
        let event = CatalogueEvent::DefaultChanged {
            name: e.name.clone(),
            version: version.to_owned(),
            by,
        };
        self.client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_catalogue_events (ts_ms, payload) VALUES ($1, $2) RETURNING seq)
                 UPDATE elrio_catalogue SET is_default = (version = $4)
                 FROM e WHERE name = $3",
                &[&crate::live::now_ms(), &json(&event)?, &name, &version],
            )
            .await?;
        Ok(())
    }

    /// Stops `version` being launched. It stays in the catalogue and store.
    pub async fn retire(&self, name: &str, version: &str, by: Actor) -> Result<()> {
        let e = self.find(name, Some(version)).await?;
        if e.is_default {
            return Err(CatalogueError::RetiringDefault {
                name: name.to_owned(),
                version: version.to_owned(),
            });
        }
        let event = CatalogueEvent::VersionRetired {
            name: e.name.clone(),
            version: version.to_owned(),
            by,
        };
        self.client
            .execute_unrepeated(
                "WITH e AS (
                   INSERT INTO elrio_catalogue_events (ts_ms, payload) VALUES ($1, $2) RETURNING seq)
                 UPDATE elrio_catalogue SET retired = TRUE
                 FROM e WHERE name = $3 AND version = $4",
                &[&crate::live::now_ms(), &json(&event)?, &name, &version],
            )
            .await?;
        Ok(())
    }

    /// Every change to a pipeline's versions, oldest first, with its time.
    pub async fn history(&self, name: &str) -> Result<Vec<(i64, CatalogueEvent)>> {
        let rows = self
            .client
            .query(
                "SELECT ts_ms, payload FROM elrio_catalogue_events
                 WHERE payload->>'name' = $1 ORDER BY seq",
                &[&name],
            )
            .await?;
        rows.iter()
            .map(|r| {
                let event: CatalogueEvent = serde_json::from_value(r.get(1))
                    .map_err(|e| CatalogueError::Database(e.to_string()))?;
                Ok((r.get(0), event))
            })
            .collect()
    }
}

/// A git address: `<repository>//<folder>@<revision>`, such as
/// `github.com/your-lab/pipelines//rnaseq@rnaseq-v1.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitAddress {
    /// As written, such as `github.com/your-lab/pipelines`.
    pub repository: String,
    /// What `git fetch` is given.
    pub url: String,
    pub folder: String,
    pub revision: String,
}

/// Whether a target names a git source rather than a folder or name.
pub fn is_git(target: &str) -> bool {
    let rest = ["https://", "http://", "ssh://", "file://"]
        .iter()
        .find_map(|s| target.strip_prefix(s))
        .unwrap_or(target);
    rest.contains("//")
}

impl GitAddress {
    pub fn parse(s: &str) -> Result<Self> {
        let bad = |why: &str| {
            CatalogueError::Source(format!(
                "{s} is not a git address ({why}); write <repository>//<folder>@<tag, branch or commit>, such as github.com/your-lab/pipelines//rnaseq@rnaseq-v1.0"
            ))
        };
        let (scheme, rest) = ["https://", "http://", "ssh://", "file://"]
            .iter()
            .find_map(|p| s.strip_prefix(p).map(|r| (*p, r)))
            .unwrap_or(("", s));
        let (repo, tail) = rest.split_once("//").ok_or_else(|| bad("no //"))?;
        let (folder, revision) = tail
            .rsplit_once('@')
            .ok_or_else(|| bad("no @ before the revision"))?;
        if repo.is_empty() || revision.is_empty() {
            return Err(bad("an empty part"));
        }
        // git would take it for one of its options.
        for part in [repo, revision] {
            if part.starts_with('-') {
                return Err(bad(&format!("{part} starts with `-`")));
            }
        }
        if folder.split('/').any(|p| p == "..") {
            return Err(bad("`..` in the folder"));
        }
        let url = if !scheme.is_empty() {
            format!("{scheme}{repo}")
        } else if repo.starts_with('/') || repo.starts_with('.') || repo.contains(':') {
            // A local repository, or `git@host:owner/repo`.
            repo.to_owned()
        } else {
            format!("https://{repo}")
        };
        Ok(Self {
            repository: format!("{scheme}{repo}"),
            url,
            folder: folder.trim_matches('/').to_owned(),
            revision: revision.to_owned(),
        })
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| CatalogueError::Source(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(CatalogueError::Source(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The real path of `folder` in the checkout `root`, once it holds no
/// symbolic links: each is replaced by a copy of the file it leads to.
/// A link that doesn't lead to a file in the checkout is refused, because
/// opening it would read this machine's own files as if they were the
/// pipeline's. Nothing follows a link after this, so what was checked is
/// what is read.
fn without_links(root: &Path, folder: &Path) -> Result<PathBuf> {
    let io = |at: &Path, e: std::io::Error| {
        CatalogueError::Source(format!("read {}: {e}", at.display()))
    };
    let real_root = root.canonicalize().map_err(|e| io(root, e))?;
    let own_git = real_root.join(".git");
    // Where a path leads, if that is in the checkout and not git's own files.
    let leads_to = |path: &Path| {
        let real = path.canonicalize().ok()?;
        (real.starts_with(&real_root) && !real.starts_with(&own_git)).then_some(real)
    };
    let refused = |link: &Path| {
        CatalogueError::Source(format!(
            "{} is a symbolic link that doesn't lead to a file in its own repository, so elrio can't use it; put the file itself there",
            link.display()
        ))
    };
    if folder.symlink_metadata().is_err() {
        // Not in the repository; the caller says so.
        return Ok(folder.to_owned());
    }
    // The folder may be a link, or be reached through one.
    let real_folder =
        leads_to(folder).ok_or_else(|| refused(folder.strip_prefix(root).unwrap_or(folder)))?;
    if !real_folder.is_dir() {
        return Ok(real_folder);
    }
    let mut todo = vec![real_folder.clone()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let (path, kind) = (entry.path(), entry.file_type().map_err(|e| io(&dir, e))?);
            if kind.is_symlink() {
                let file = leads_to(&path)
                    .filter(|real| real.is_file())
                    .ok_or_else(|| refused(path.strip_prefix(&real_root).unwrap_or(&path)))?;
                std::fs::remove_file(&path).map_err(|e| io(&path, e))?;
                std::fs::copy(&file, &path).map_err(|e| io(&path, e))?;
            } else if kind.is_dir() && path != own_git {
                todo.push(path);
            }
        }
    }
    Ok(real_folder)
}

/// Fetches one commit of a repository into `work` (an empty folder) with
/// the machine's own `git`, and returns the pipeline's folder in it and its
/// source. Whoever wrote the repository may not be trusted with this
/// machine's files, so no link is left in the folder when it is read. Blocking.
pub fn fetch_git(address: &GitAddress, work: &Path) -> Result<(PathBuf, PipelineSource)> {
    git(work, &["init", "-q"])?;
    git(
        work,
        &[
            "fetch",
            "-q",
            "--depth",
            "1",
            "--",
            &address.url,
            &address.revision,
        ],
    )?;
    let commit = git(work, &["rev-parse", "FETCH_HEAD^{commit}"])?;
    git(
        work,
        &[
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "-q",
            "FETCH_HEAD",
        ],
    )?;
    let folder = without_links(work, &work.join(&address.folder))?;
    if !folder.join(PIPELINE_FILE).is_file() {
        return Err(CatalogueError::Source(format!(
            "{}//{} at {} has no {PIPELINE_FILE}",
            address.repository, address.folder, address.revision
        )));
    }
    Ok((
        folder,
        PipelineSource::Git {
            repository: address.repository.clone(),
            folder: address.folder.clone(),
            commit,
            asked_for: address.revision.clone(),
        },
    ))
}

/// Copies a folder without `.git` or any elrio store in it, so a snapshot
/// holds only the pipeline. A store may be the very one being copied into.
fn copy_without_git(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() == ".git" || cas::is_store(&entry.path()) {
            continue;
        }
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_without_git(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

/// Stores a pipeline folder (without `.git` or elrio's own store) as a tree, and returns its
/// fingerprint and its spec. Fails if it has no loadable `pipeline.json`.
/// `scratch` holds a clean copy while it is stored.
pub async fn snapshot(
    store: &dyn BlobStore,
    folder: &Path,
    scratch: &Path,
) -> Result<(Digest, Spec)> {
    let spec = crate::pipelines::load_spec(&folder.join(PIPELINE_FILE))
        .map_err(|e| CatalogueError::Source(e.to_string()))?;
    let clean = scratch.join(format!("snapshot-{}", ulid::Ulid::generate()));
    copy_without_git(folder, &clean)
        .map_err(|e| CatalogueError::Source(format!("copy {}: {e}", folder.display())))?;
    let stored = cas::tree::put_dir(store, &clean).await;
    let _ = std::fs::remove_dir_all(&clean);
    Ok((stored?.digest, spec))
}

/// The folder of a snapshot on this machine: `<root>/pipelines/<tree>`,
/// written from the store the first time it is needed.
pub async fn materialise(store: &dyn BlobStore, tree: &Digest, root: &Path) -> Result<PathBuf> {
    let dir = root.join("pipelines");
    let dest = dir.join(tree.to_hex());
    if dest.is_dir() {
        return Ok(dest);
    }
    std::fs::create_dir_all(&dir).map_err(|e| CatalogueError::Source(e.to_string()))?;
    let tmp = dir.join(format!(".tmp-{}", ulid::Ulid::generate()));
    cas::tree::materialise_dir(store, tree, &tmp).await?;
    if std::fs::rename(&tmp, &dest).is_err() {
        // Another process wrote it first; theirs is the same files.
        let _ = std::fs::remove_dir_all(&tmp);
    }
    Ok(dest)
}
