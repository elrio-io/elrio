//! Building container images, as a process of its own
//! (ARCHITECTURE.md §6.7). A run never builds: its plan pins images already
//! built. Each build is recorded in the build history, an append-only table
//! of its own, with who asked, where it ran, its whole log and the image it
//! made, and the image is kept in the store (§6.6).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use cas::Scope;
use core_types::build::BuildEvent;
use core_types::exec::{ImageRecipe, ImageResolveError, ImageResolver, PinnedImage};
use core_types::ids::BuildId;
use core_types::reuse::Actor;
use core_types::{Digest, Name, StepId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::EventLogError;
use core_types::event::FailureReason;
use core_types::exec::CancellationToken;

use crate::run::{AttemptOutcome, Engine, EngineError, Job, Result};
use crate::session::{Db, DbError, Params};

/// One image to build: a pixi folder's recipe, and where it is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub recipe: ImageRecipe,
    /// The pixi folder, relative to the pipeline's.
    pub folder: String,
    /// The steps that use it.
    pub steps: Vec<StepId>,
    pub pipeline: Option<Name>,
}

/// Where a build stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    /// Asked for, not yet started.
    Waiting,
    Building,
    Succeeded,
    Failed,
    /// Its process ended without saying how it went.
    Lost,
}

/// One build, folded from its history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BuildView {
    pub build: BuildId,
    pub state: BuildState,
    pub tag: String,
    pub platform: String,
    pub folder: String,
    pub toml: Digest,
    pub lock: Digest,
    pub pipeline: Option<Name>,
    pub steps: Vec<StepId>,
    pub asked_by: Actor,
    /// Milliseconds since the Unix epoch.
    pub requested_ms: i64,
    /// The machine that built it.
    pub host: Option<String>,
    pub started_ms: Option<i64>,
    pub finished_ms: Option<i64>,
    /// The image's exact ID, once built.
    pub image: Option<String>,
    /// The platform the runtime gives the built image, such as
    /// `linux/arm64`.
    pub image_platform: Option<String>,
    /// Its size as kept in the store, in bytes.
    pub size: Option<u64>,
    /// Why it failed.
    pub message: Option<String>,
    /// Its whole log, gzip, among imported data.
    #[serde(skip)]
    pub log: Option<Digest>,
    /// Keys its log while it is written.
    #[serde(skip)]
    pub attempt: Option<core_types::ids::AttemptId>,
}

/// One build with its log: the whole log once it ended, or what it has
/// written so far while it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BuildDetail {
    pub build: BuildView,
    pub log: String,
}

type HistoryResult<T> = std::result::Result<T, EventLogError>;

fn db(e: DbError) -> EventLogError {
    EventLogError::Database(e.to_string())
}

/// Handle to the build history.
#[derive(Debug, Clone)]
pub struct Builds {
    client: Db,
}

impl Builds {
    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    pub async fn append(&self, event: &BuildEvent) -> HistoryResult<()> {
        let payload = serde_json::to_value(event).map_err(|e| EventLogError::Corrupt {
            seq: -1,
            message: e.to_string(),
        })?;
        let build = event.build().to_string();
        let ts_ms = crate::live::now_ms();
        let params: Params<'_> = &[&build, &ts_ms, &payload];
        self.client
            .once(
                (
                    "INSERT INTO elrio_build_events (build_id, ts_ms, payload) VALUES ($1, $2, $3)
                     RETURNING seq",
                    params,
                ),
                (
                    "SELECT seq FROM elrio_build_events
                     WHERE build_id = $1 AND ts_ms = $2 AND payload = $3",
                    params,
                ),
            )
            .await
            .map_err(db)?;
        Ok(())
    }

    /// Every build, newest first.
    pub async fn list(&self) -> HistoryResult<Vec<BuildView>> {
        self.fold(
            "SELECT seq, ts_ms, payload FROM elrio_build_events ORDER BY seq",
            &[],
        )
        .await
    }

    pub async fn get(&self, build: BuildId) -> HistoryResult<Option<BuildView>> {
        Ok(self
            .fold(
                "SELECT seq, ts_ms, payload FROM elrio_build_events WHERE build_id = $1 ORDER BY seq",
                &[&build.to_string()],
            )
            .await?
            .pop())
    }

    /// The builds of one recipe for one platform, newest first.
    pub async fn of_recipe(&self, tag: &str, platform: &str) -> HistoryResult<Vec<BuildView>> {
        self.fold(
            "SELECT seq, ts_ms, payload FROM elrio_build_events WHERE build_id IN (
               SELECT build_id FROM elrio_build_events
               WHERE payload->>'type' = 'requested' AND payload->>'tag' = $1
                 AND payload->>'platform' = $2)
             ORDER BY seq",
            &[&tag, &platform],
        )
        .await
    }

    async fn fold(
        &self,
        sql: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> HistoryResult<Vec<BuildView>> {
        let rows = self.client.query(sql, params).await.map_err(db)?;
        let mut views: Vec<BuildView> = Vec::new();
        let mut at: HashMap<BuildId, usize> = HashMap::new();
        for row in rows {
            let seq: i64 = row.get(0);
            let ts: i64 = row.get(1);
            let payload: serde_json::Value = row.get(2);
            let event: BuildEvent =
                serde_json::from_value(payload).map_err(|e| EventLogError::Corrupt {
                    seq,
                    message: e.to_string(),
                })?;
            if let BuildEvent::Requested {
                build,
                tag,
                platform,
                folder,
                toml,
                lock,
                pipeline,
                steps,
                asked_by,
            } = event
            {
                at.insert(build, views.len());
                views.push(BuildView {
                    build,
                    state: BuildState::Waiting,
                    tag,
                    platform,
                    folder,
                    toml,
                    lock,
                    pipeline,
                    steps,
                    asked_by,
                    requested_ms: ts,
                    host: None,
                    started_ms: None,
                    finished_ms: None,
                    image: None,
                    image_platform: None,
                    size: None,
                    message: None,
                    log: None,
                    attempt: None,
                });
                continue;
            }
            let Some(v) = at.get(&event.build()).map(|&i| &mut views[i]) else {
                return Err(EventLogError::Corrupt {
                    seq,
                    message: format!("build {} was never requested", event.build()),
                });
            };
            match event {
                BuildEvent::Requested { .. } => {}
                BuildEvent::Started { host, attempt, .. } => {
                    v.state = BuildState::Building;
                    v.host = Some(host);
                    v.attempt = attempt;
                    v.started_ms = Some(ts);
                }
                BuildEvent::Succeeded {
                    image,
                    image_platform,
                    size,
                    log,
                    ..
                } => {
                    v.state = BuildState::Succeeded;
                    v.image = Some(image);
                    v.image_platform = Some(image_platform);
                    v.size = Some(size);
                    v.log = Some(log);
                    v.finished_ms = Some(ts);
                }
                BuildEvent::Failed { message, log, .. } => {
                    v.state = BuildState::Failed;
                    v.message = Some(message);
                    v.log = log;
                    v.finished_ms = Some(ts);
                }
                BuildEvent::Lost { .. } => {
                    v.state = BuildState::Lost;
                    v.finished_ms = Some(ts);
                }
            }
        }
        views.reverse();
        Ok(views)
    }

    /// Takes this database's lock on building `key`, unless another process
    /// holds it. A process that ends lets go of it.
    async fn try_lock(&self, key: &str) -> HistoryResult<bool> {
        self.client.try_lock(key).await.map_err(db)
    }

    async fn unlock(&self, key: &str) -> HistoryResult<()> {
        self.client.unlock(key).await.map_err(db)
    }
}

/// One build at a time per image within this process; the database lock
/// covers other processes.
static GATES: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

fn gate(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut gates = GATES.lock().unwrap_or_else(|p| p.into_inner());
    gates.entry(key.to_owned()).or_default().clone()
}

impl Engine {
    /// Makes sure each image is built for this machine's platform, building
    /// those that are not, all at the same time, and joining builds of the
    /// same image that are already running. `progress` hears what happens,
    /// including each build's log lines as they come.
    pub async fn ensure_built(
        &self,
        wanted: &[Wanted],
        asked_by: &Actor,
        progress: &(dyn Fn(&str) + Sync),
    ) -> Result<BTreeMap<String, PinnedImage>> {
        if wanted.is_empty() {
            return Ok(BTreeMap::new());
        }
        let platform =
            self.inner()
                .executor
                .build_platform()
                .await
                .map_err(|e| EngineError::Image {
                    id: wanted[0].recipe.tag.clone(),
                    message: e.to_string(),
                })?;
        let results = futures::future::join_all(
            wanted
                .iter()
                .map(|w| self.ensure_one(w, &platform, asked_by, progress)),
        )
        .await;
        let mut out = BTreeMap::new();
        for (w, r) in wanted.iter().zip(results) {
            out.insert(w.recipe.tag.clone(), r?);
        }
        Ok(out)
    }

    /// The platform this machine builds images for.
    pub async fn build_platform(&self) -> Result<String> {
        self.inner()
            .executor
            .build_platform()
            .await
            .map_err(|e| EngineError::Image {
                id: String::new(),
                message: e.to_string(),
            })
    }

    /// Which images are built already for this machine's platform, and
    /// which are not, without building anything.
    pub async fn built_already(
        &self,
        wanted: &[Wanted],
    ) -> Result<(BTreeMap<String, PinnedImage>, Vec<Wanted>)> {
        let mut built = BTreeMap::new();
        let mut missing = Vec::new();
        if wanted.is_empty() {
            return Ok((built, missing));
        }
        let platform =
            self.inner()
                .executor
                .build_platform()
                .await
                .map_err(|e| EngineError::Image {
                    id: wanted[0].recipe.tag.clone(),
                    message: e.to_string(),
                })?;
        for w in wanted {
            match self.built(&w.recipe.tag, &platform).await? {
                Some(p) => {
                    built.insert(w.recipe.tag.clone(), p);
                }
                None => missing.push(w.clone()),
            }
        }
        Ok((built, missing))
    }

    async fn ensure_one(
        &self,
        w: &Wanted,
        platform: &str,
        asked_by: &Actor,
        progress: &(dyn Fn(&str) + Sync),
    ) -> Result<PinnedImage> {
        let key = format!("{}|{platform}", w.recipe.tag);
        let gate = gate(&key);
        let _here = gate.lock().await;
        let builds = self.inner().log.builds();
        let mut said = false;
        loop {
            if let Some(p) = self.built(&w.recipe.tag, platform).await? {
                return Ok(p);
            }
            if builds.try_lock(&key).await? {
                break;
            }
            if !said {
                progress(&format!(
                    "Waiting for another build of the image for {}",
                    steps_of(w)
                ));
                said = true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let result = async {
            if let Some(p) = self.built(&w.recipe.tag, platform).await? {
                return Ok(p);
            }
            self.build(w, platform, asked_by, progress).await
        }
        .await;
        builds.unlock(&key).await?;
        result
    }

    /// The image of the newest successful build of the recipe, if the
    /// store holds it.
    async fn built(&self, tag: &str, platform: &str) -> Result<Option<PinnedImage>> {
        let inner = self.inner();
        for b in inner.log.builds().of_recipe(tag, platform).await? {
            if let (BuildState::Succeeded, Some(image), Some(image_platform)) =
                (b.state, &b.image, &b.image_platform)
                && inner.images.get_image(image, platform).await?.is_some()
            {
                return Ok(Some(PinnedImage {
                    digest: image.clone(),
                    platform: image_platform.clone(),
                    pull_ref: None,
                }));
            }
        }
        Ok(None)
    }

    /// Builds the image, holding the lock on it, and records how it went:
    /// on a worker when there is a dispatcher, otherwise here.
    async fn build(
        &self,
        w: &Wanted,
        platform: &str,
        asked_by: &Actor,
        progress: &(dyn Fn(&str) + Sync),
    ) -> Result<PinnedImage> {
        let inner = self.inner();
        let builds = inner.log.builds();
        // Holding the lock, no other process builds it: an earlier build
        // still open was left by a process that ended.
        for b in builds.of_recipe(&w.recipe.tag, platform).await? {
            if matches!(b.state, BuildState::Waiting | BuildState::Building) {
                builds.append(&BuildEvent::Lost { build: b.build }).await?;
            }
        }
        let build = BuildId::new();
        let file = |name: &str| {
            Digest::of_blob(w.recipe.files.get(name).map_or(&[][..], |v| v.as_slice()))
        };
        builds
            .append(&BuildEvent::Requested {
                build,
                tag: w.recipe.tag.clone(),
                platform: platform.to_owned(),
                folder: w.folder.clone(),
                toml: file("pixi.toml"),
                lock: file("pixi.lock"),
                pipeline: w.pipeline.clone(),
                steps: w.steps.clone(),
                asked_by: asked_by.clone(),
            })
            .await?;
        // The recipe's files go into the store, for whichever machine builds.
        let imports = inner.blobs.scoped(Scope::Imports);
        let mut files = BTreeMap::new();
        for (name, bytes) in &w.recipe.files {
            files.insert(name.clone(), imports.put_bytes(bytes.clone()).await?.digest);
        }
        let spec = crate::run::BuildSpec {
            run_id: core_types::ids::RunId::new(),
            attempt: core_types::ids::AttemptId::new(),
            build,
            tag: w.recipe.tag.clone(),
            files,
            platform: platform.to_owned(),
            steps: w.steps.clone(),
        };
        let spec_attempt = spec.attempt;
        let outcome = match &inner.dispatcher {
            Some(dispatcher) => {
                progress(&format!(
                    "Building the image for {} on a worker (build {build})",
                    steps_of(w)
                ));
                // Not cancellable: a half-built image is useless, and others
                // may be waiting for it.
                match dispatcher
                    .dispatch(Job::Build(spec), CancellationToken::new())
                    .await
                {
                    Ok(a) => a.outcome,
                    Err(e) => AttemptOutcome::BuildFailed {
                        message: format!("the queue: {e}"),
                        log: None,
                    },
                }
            }
            None => {
                progress(&format!(
                    "Building the image for {} (build {build})",
                    steps_of(w)
                ));
                self.run_build(&spec, 1, &this_process(), progress).await
            }
        };
        let (message, log) = match outcome {
            AttemptOutcome::Built {
                image,
                image_platform,
                size,
                log,
            } => {
                builds
                    .append(&BuildEvent::Succeeded {
                        build,
                        image: image.clone(),
                        image_platform: image_platform.clone(),
                        size,
                        log,
                    })
                    .await?;
                self.forget_live_log(spec_attempt).await;
                progress(&format!("Built {image} (build {build})"));
                return Ok(PinnedImage {
                    digest: image,
                    platform: image_platform,
                    pull_ref: None,
                });
            }
            AttemptOutcome::BuildFailed { message, log } => (message, log),
            AttemptOutcome::Failed {
                reason: FailureReason::WorkerLost { claims },
                ..
            } => (
                format!("the workers building it were lost {claims} times"),
                None,
            ),
            AttemptOutcome::Failed {
                reason: FailureReason::Engine { message },
                ..
            } => (message, None),
            other => (format!("the worker returned {other:?}"), None),
        };
        builds
            .append(&BuildEvent::Failed {
                build,
                message: message.clone(),
                log,
            })
            .await?;
        self.forget_live_log(spec_attempt).await;
        Err(EngineError::Build {
            build,
            steps: steps_of(w),
            message,
        })
    }

    /// Deletes a build's log as it was shipped while it ran, once the whole
    /// log is saved.
    async fn forget_live_log(&self, attempt: core_types::ids::AttemptId) {
        if let Err(e) = self.inner().live.prune(attempt).await {
            tracing::warn!(error = %e, "could not delete a build's shipped log");
        }
    }

    /// Runs one build here, as a worker does for a build job: records that
    /// it started on `host`, builds, saves the log, and keeps the image in
    /// the store. The caller records how it ended. `n` counts the workers
    /// that have tried it, from 1.
    pub async fn run_build(
        &self,
        spec: &crate::run::BuildSpec,
        n: u32,
        host: &str,
        progress: &(dyn Fn(&str) + Sync),
    ) -> AttemptOutcome {
        match self.run_build_inner(spec, n, host, progress).await {
            Ok(outcome) => outcome,
            Err(e) => AttemptOutcome::BuildFailed {
                message: e.to_string(),
                log: None,
            },
        }
    }

    async fn run_build_inner(
        &self,
        spec: &crate::run::BuildSpec,
        n: u32,
        host: &str,
        progress: &(dyn Fn(&str) + Sync),
    ) -> Result<AttemptOutcome> {
        let inner = self.inner();
        let mine = inner
            .executor
            .build_platform()
            .await
            .map_err(|e| EngineError::Image {
                id: spec.tag.clone(),
                message: e.to_string(),
            })?;
        if mine != spec.platform {
            return Ok(AttemptOutcome::BuildFailed {
                message: format!(
                    "the build is for {}, and {host} builds for {mine}",
                    spec.platform
                ),
                log: None,
            });
        }
        inner
            .log
            .builds()
            .append(&BuildEvent::Started {
                build: spec.build,
                host: host.to_owned(),
                attempt: Some(spec.attempt),
            })
            .await?;
        let imports = inner.blobs.scoped(Scope::Imports);
        let mut files = BTreeMap::new();
        for (name, digest) in &spec.files {
            files.insert(name.clone(), imports.read_verified(digest).await?);
        }
        let recipe = ImageRecipe {
            tag: spec.tag.clone(),
            files,
        };
        let log_path = inner.scratch.join(format!("build-{}.log", spec.build));
        // After the build tool ends, saving the image and copying it into
        // the store can take minutes for a large image, so the log says so
        // as it goes.
        let note = |line: &str| {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&log_path)
            {
                let _ = writeln!(f, "elrio: {line}");
            }
        };
        let made = follow(
            async {
                let pinned = inner
                    .executor
                    .build_image(&recipe, &log_path)
                    .await
                    .map_err(|e| e.to_string().replace("container runtime: ", ""))?;
                let kept = self
                    .keep_image_noting(&pinned.digest, &spec.platform, &note)
                    .await
                    .map_err(|e| format!("built, but not kept in the store: {e}"))?;
                Ok::<_, String>((pinned, kept))
            },
            &log_path,
            progress,
            Some((&inner.live, spec.run_id, spec.attempt, n)),
        )
        .await;
        let text = std::fs::read(&log_path).unwrap_or_default();
        let _ = std::fs::remove_file(&log_path);
        let log = imports.put_bytes(cas::gz::compress(&text)).await?.digest;
        let (pinned, kept) = match made {
            Ok(made) => made,
            Err(message) => {
                return Ok(AttemptOutcome::BuildFailed {
                    message,
                    log: Some(log),
                });
            }
        };
        Ok(AttemptOutcome::Built {
            image: pinned.digest,
            image_platform: pinned.platform,
            size: kept.archive.size(),
            log,
        })
    }

    /// One build with its log, saved or so far.
    pub async fn build_detail(&self, build: BuildId) -> Result<Option<BuildDetail>> {
        let Some(view) = self.inner().log.builds().get(build).await? else {
            return Ok(None);
        };
        let log = match (&view.log, view.attempt) {
            (Some(_), _) => self.build_log(build).await?.unwrap_or_default(),
            (None, Some(attempt)) => self.inner().live.text_of(attempt).await?,
            (None, None) => String::new(),
        };
        Ok(Some(BuildDetail { build: view, log }))
    }

    /// A build's whole log, if it was saved.
    pub async fn build_log(&self, build: BuildId) -> Result<Option<String>> {
        let Some(view) = self.inner().log.builds().get(build).await? else {
            return Ok(None);
        };
        let Some(log) = view.log else {
            return Ok(None);
        };
        let gz = self
            .inner()
            .blobs
            .scoped(Scope::Imports)
            .read_verified(&log)
            .await?;
        let bytes = cas::gz::decompress(&gz)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Runs `build`, passing each new line of its log to `progress`, and
/// shipping what is new to `live` for anyone following the build, as it is
/// written.
async fn follow<T>(
    build: impl std::future::Future<Output = T>,
    log: &Path,
    progress: &(dyn Fn(&str) + Sync),
    live: Option<(
        &crate::live::Live,
        core_types::ids::RunId,
        core_types::ids::AttemptId,
        u32,
    )>,
) -> T {
    let mut build = std::pin::pin!(build);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut read = 0usize;
    let mut seq = 0i32;
    let mut partial = String::new();
    loop {
        let (out, last) = tokio::select! {
            out = &mut build => (Some(out), true),
            _ = tick.tick() => (None, false),
        };
        let bytes = std::fs::read(log).unwrap_or_default();
        if bytes.len() > read {
            let new = bytes[read..].to_vec();
            partial.push_str(&String::from_utf8_lossy(&new));
            if let Some((live, run, attempt, n)) = live {
                seq += 1;
                if let Err(e) = live
                    .ship_build_log(run, attempt, n, seq, read as u64, new)
                    .await
                {
                    tracing::warn!(error = %e, "could not ship a build's log");
                }
            }
            read = bytes.len();
        }
        while let Some(i) = partial.find('\n') {
            progress(partial[..i].trim_end());
            partial.drain(..=i);
        }
        if last && !partial.is_empty() {
            progress(partial.trim_end());
            partial.clear();
        }
        if let Some(out) = out {
            return out;
        }
    }
}

/// This machine and process, as a build's record names them.
fn this_process() -> String {
    let host = nix::unistd::gethostname()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{host} (process {})", std::process::id())
}

fn steps_of(w: &Wanted) -> String {
    let names: Vec<&str> = w.steps.iter().map(|s| s.as_str()).collect();
    names.join(", ")
}

/// Stands for an image not built yet, in a plan that only previews a
/// launch. A plan holding it never runs.
pub const NOT_BUILT_YET: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// Pins pixi steps to images already built, and other images as `inner`
/// does. A run never builds: a recipe missing here is refused, or, for a
/// preview, pinned to [`NOT_BUILT_YET`] on `preview_platform`.
#[derive(Debug)]
pub struct Prebuilt<'a> {
    pub built: BTreeMap<String, PinnedImage>,
    pub inner: &'a dyn ImageResolver,
    pub preview_platform: Option<String>,
}

/// Whether a plan pins an image not built yet.
pub fn waits_for_images(lock: &core_types::plan::Lockfile) -> bool {
    lock.plan.steps.values().any(|s| {
        matches!(&s.env, core_types::plan::ResolvedEnv::Container { image_digest, .. } if image_digest == NOT_BUILT_YET)
    })
}

impl ImageResolver for Prebuilt<'_> {
    fn resolve(&self, image: &str) -> std::result::Result<PinnedImage, ImageResolveError> {
        self.inner.resolve(image)
    }

    fn build(&self, recipe: &ImageRecipe) -> std::result::Result<PinnedImage, ImageResolveError> {
        if let Some(p) = self.built.get(&recipe.tag) {
            return Ok(p.clone());
        }
        match &self.preview_platform {
            Some(platform) => Ok(PinnedImage {
                digest: NOT_BUILT_YET.into(),
                platform: platform.clone(),
                pull_ref: None,
            }),
            None => Err(ImageResolveError {
                image: recipe.tag.clone(),
                message: "this image is not built yet".into(),
            }),
        }
    }
}
