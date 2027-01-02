//! Container mode (ARCHITECTURE.md §6.3) via the docker or podman CLI.
//!
//! Tasks run with `--network none`, a read-only root filesystem, read-only
//! inputs and only `out/` and `tmp/` writable, as the invoking user, with the
//! fixed sandbox environment. Images are referenced by ID only and never
//! pulled at run time.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, ImageRecipe,
    ImageResolveError, ImageResolver, PinnedImage, SANDBOX_ENV, env_lock_for, script_argv,
};
use core_types::identity::EnvLock;
use core_types::plan::ResolvedEnv;
use core_types::template::Rendered;
use tokio::process::Command;

use core_types::usage::Figure;

use crate::cgroup::{Mode, Slice};
use crate::meter::{Live, Meter, Probe};

/// Exit code the docker/podman CLI uses for its own failures.
const RUNTIME_ERROR: i32 = 125;

/// What Docker and Podman say to a request that they would refuse on any
/// machine: a step's settings they don't accept, or an image that is not in
/// its registry (any more).
const REFUSALS: [&str; 5] = [
    "minimum memory limit",
    "invalid reference format",
    "manifest unknown",
    "no matching manifest",
    "manifest for ",
];

/// The runtime's own failure, from its error output.
fn runtime_error(message: String) -> ExecError {
    let said = message.to_lowercase();
    match REFUSALS.iter().any(|r| said.contains(r)) {
        true => ExecError::Refused(message),
        false => ExecError::Runtime(message),
    }
}

/// How long a container runtime has to answer. A working one takes well under
/// a second; Docker Desktop can hang for 30 s and more on every command.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How long a step may carry on after the kernel killed one of its tools for
/// memory. It fails either way; this lets it log its own error first, unless
/// the kernel kills the step's own shell too, as it sometimes does on a busy
/// machine that is slow to free the first one's memory.
const LAST_WORDS: Duration = Duration::from_secs(10);

/// Why a container runtime cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAnswer {
    NotInstalled,
    /// Its command works, but its daemon is not running.
    NotRunning,
    /// It said nothing within [`ANSWER_WITHIN`].
    Hangs,
}

/// Whether `program`'s daemon answers.
pub fn answers(program: &str) -> Result<(), NoAnswer> {
    let mut child = std::process::Command::new(program)
        .args(["version", "--format", "{{.Server.Version}}"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| NoAnswer::NotInstalled)?;
    let deadline = Instant::now() + ANSWER_WITHIN;
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(_)) | Err(_) => return Err(NoAnswer::NotRunning),
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(NoAnswer::Hangs);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ContainerRuntime {
    program: PathBuf,
}

impl ContainerRuntime {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// The first of `docker`, `podman` on `PATH` whose daemon answers; if
    /// neither does, how `docker` failed to.
    pub fn detect() -> Result<Self, NoAnswer> {
        let docker = match answers("docker") {
            Ok(()) => return Ok(Self::new("docker")),
            Err(e) => e,
        };
        match answers("podman") {
            Ok(()) => Ok(Self::new("podman")),
            Err(_) => Err(docker),
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    fn command(&self) -> std::process::Command {
        std::process::Command::new(&self.program)
    }

    /// `Ok(None)` if the image is not present locally.
    fn inspect(&self, image: &str) -> Result<Option<PinnedImage>, String> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Inspect {
            id: String,
            os: String,
            architecture: String,
            #[serde(default)]
            variant: Option<String>,
            #[serde(default)]
            repo_digests: Option<Vec<String>>,
        }
        let out = self
            .command()
            .args(["image", "inspect", image])
            .output()
            .map_err(|e| format!("cannot run {}: {e}", self.program.display()))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.to_lowercase().contains("no such image") {
                return Ok(None);
            }
            return Err(format!("`image inspect` failed: {}", stderr.trim()));
        }
        let parsed: Vec<Inspect> = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("cannot parse `image inspect` output: {e}"))?;
        let first = parsed
            .into_iter()
            .next()
            .ok_or("`image inspect` returned no images")?;
        if !first.id.starts_with("sha256:") {
            return Err(format!("image ID {:?} is not a sha256 digest", first.id));
        }
        let mut platform = format!("{}/{}", first.os, first.architecture);
        if let Some(v) = first.variant.filter(|v| !v.is_empty()) {
            platform = format!("{platform}/{v}");
        }
        // Prefer a repo digest from the repository that was asked for.
        let wanted_repo = repository(image);
        let digests = first.repo_digests.unwrap_or_default();
        let pull_ref = digests
            .iter()
            .find(|d| d.split('@').next() == Some(wanted_repo))
            .or_else(|| digests.first())
            .cloned();
        Ok(Some(PinnedImage {
            digest: first.id,
            platform,
            pull_ref,
        }))
    }
}

impl ContainerRuntime {
    /// Builds `recipe`, writing the build's output to `log`.
    fn build_logged(&self, recipe: &ImageRecipe, log: &Path) -> Result<PinnedImage, String> {
        use std::io::Write;
        let mut out =
            std::fs::File::create(log).map_err(|e| format!("cannot write the log: {e}"))?;
        if let Some(p) = self.inspect(&recipe.tag)? {
            let _ = writeln!(
                out,
                "{} is already on this machine; nothing to build.",
                recipe.tag
            );
            return Ok(p);
        }
        // A folder of this build's own: the process and the moment name it.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("elrio-build-{}-{nanos}", std::process::id()));
        let built = (|| {
            std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {dir:?}: {e}"))?;
            for (name, bytes) in &recipe.files {
                std::fs::write(dir.join(name), bytes)
                    .map_err(|e| format!("cannot write {name}: {e}"))?;
            }
            let err = out
                .try_clone()
                .map_err(|e| format!("cannot write the log: {e}"))?;
            let status = self
                .command()
                .args(["build", "--progress=plain", "-t", &recipe.tag])
                .arg(&dir)
                .stdin(Stdio::null())
                .stdout(Stdio::from(
                    out.try_clone()
                        .map_err(|e| format!("cannot write the log: {e}"))?,
                ))
                .stderr(Stdio::from(err))
                .status()
                .map_err(|e| format!("cannot run {}: {e}", self.program.display()))?;
            if status.success() {
                return Ok(());
            }
            let text = std::fs::read_to_string(log).unwrap_or_default();
            if text.contains("lock file not up-to-date") {
                return Err(
                    "pixi.lock does not match pixi.toml: run `pixi lock` in the step's \
                     pixi folder, and keep both files"
                        .to_owned(),
                );
            }
            // The last lines of the build's output say what failed.
            let tail: Vec<&str> = text.lines().rev().take(30).collect();
            Err(format!(
                "building it failed:\n{}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            ))
        })();
        let _ = std::fs::remove_dir_all(&dir);
        built?;
        self.inspect(&recipe.tag)?
            .ok_or_else(|| "built, but `image inspect` cannot find it".into())
    }
}

/// The repository part of an image reference (no tag or digest).
fn repository(image: &str) -> &str {
    let no_digest = image.split('@').next().unwrap_or(image);
    match no_digest.rfind(':') {
        // A ':' after the last '/' is a tag; before it, a registry port.
        Some(i) if !no_digest[i..].contains('/') => &no_digest[..i],
        _ => no_digest,
    }
}

/// Resolution may pull: it happens at plan time, so runs can stay offline.
///
/// The digest is the runtime's image ID. With the classic docker store that
/// is the platform-specific config digest; with the containerd store it is
/// the index digest. Both are content addresses and, together with the
/// recorded platform, pin exactly one image, but the two stores give
/// different identities for the same image, so their caches do not mix.
impl ImageResolver for ContainerRuntime {
    fn resolve(&self, image: &str) -> Result<PinnedImage, ImageResolveError> {
        let err = |message: String| ImageResolveError {
            image: image.to_owned(),
            message,
        };
        if let Some(p) = self.inspect(image).map_err(err)? {
            return Ok(p);
        }
        let out = self
            .command()
            .args(["pull", "-q", image])
            .output()
            .map_err(|e| err(format!("cannot run {}: {e}", self.program.display())))?;
        if !out.status.success() {
            return Err(err(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
        }
        self.inspect(image)
            .map_err(err)?
            .ok_or_else(|| err("pulled, but `image inspect` cannot find it".into()))
    }
}

#[derive(Debug, Clone)]
pub struct ContainerExecutor {
    runtime: ContainerRuntime,
    /// CPUs available to containers, queried once from the runtime.
    ncpu: std::sync::Arc<std::sync::OnceLock<Option<u32>>>,
    /// The runtime's memory in MB, queried once.
    mem_mb: std::sync::Arc<std::sync::OnceLock<Option<u64>>>,
    /// The runtime's own `os/arch`, such as `linux/aarch64` under Docker
    /// Desktop on an Apple Silicon Mac, queried once.
    platform: std::sync::Arc<std::sync::OnceLock<Option<String>>>,
    /// How usage is measured here (ARCHITECTURE.md §6.4).
    usage: Mode,
    /// Labels every container, so that a crashed worker's are found.
    host: String,
}

impl ContainerExecutor {
    /// Also removes stopped containers left by elrio processes on this
    /// machine that no longer exist.
    pub fn new(runtime: ContainerRuntime) -> Self {
        let host = nix::unistd::gethostname()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ex = Self {
            usage: crate::cgroup::detect(runtime.program()),
            runtime,
            ncpu: Default::default(),
            platform: Default::default(),
            mem_mb: Default::default(),
            host,
        };
        ex.remove_leftovers();
        ex
    }

    /// Measures by sampling `docker stats`, even where the cgroup slice
    /// could give exact figures.
    pub fn with_sampled_usage(mut self) -> Self {
        self.usage = Mode::Sampled;
        self
    }

    /// Containers are not started with `--rm`, so that their out-of-memory
    /// flag can be read; one whose worker died before removing it is
    /// removed here.
    fn remove_leftovers(&self) {
        let out = self
            .runtime
            .command()
            .args(["ps", "-a", "--filter"])
            .arg(format!("label=elrio.host={}", self.host))
            .args(["--filter", "status=exited", "--filter", "status=created"])
            .args(["--format", "{{.ID}} {{.Label \"elrio.pid\"}}"])
            .stderr(Stdio::null())
            .output();
        let Ok(out) = out else { return };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let Some((id, pid)) = line.split_once(' ') else {
                continue;
            };
            let gone = pid.parse::<i32>().is_ok_and(|p| {
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(p), None)
                    == Err(nix::errno::Errno::ESRCH)
            });
            if gone {
                tracing::info!(
                    container = id,
                    "removing a container left by a stopped worker"
                );
                let _ = self
                    .runtime
                    .command()
                    .args(["rm", "-f", id])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    /// True if the kernel killed anything in the container, running or
    /// stopped, for using too much memory.
    async fn oom_killed(&self, name: &str, slice: Option<&Slice>) -> bool {
        slice.is_some_and(Slice::oom_killed)
            || Command::new(self.runtime.program())
                .args(["inspect", "--format", "{{.State.OOMKilled}}", name])
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
    }

    /// Whether the container's command was ever started.
    async fn started(&self, name: &str) -> bool {
        Command::new(self.runtime.program())
            .args(["inspect", "--format", "{{.State.StartedAt}}", name])
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .is_ok_and(|o| {
                let at = String::from_utf8_lossy(&o.stdout).trim().to_owned();
                // The zero time stands for never.
                o.status.success() && !at.is_empty() && !at.starts_with("0001-")
            })
    }

    /// Returns once a tool in the running container was killed for memory
    /// and the step has had [`LAST_WORDS`] to end by itself. Without this, a
    /// step that waits for the killed tool would run for ever.
    async fn left_waiting(&self, name: &str, slice: Option<&Slice>, every: Duration) {
        loop {
            tokio::time::sleep(every).await;
            if self.oom_killed(name, slice).await {
                tokio::time::sleep(LAST_WORDS).await;
                return;
            }
        }
    }

    fn runtime_mem_mb(&self) -> Option<u64> {
        *self.mem_mb.get_or_init(|| {
            let out = self
                .runtime
                .command()
                .args(["info", "--format", "{{.MemTotal}}"])
                .output()
                .ok()?;
            let bytes: u64 = String::from_utf8(out.stdout).ok()?.trim().parse().ok()?;
            Some(bytes / (1024 * 1024))
        })
    }

    fn runtime_platform(&self) -> Option<String> {
        self.platform
            .get_or_init(|| {
                let out = self
                    .runtime
                    .command()
                    .args(["info", "--format", "{{.OSType}}/{{.Architecture}}"])
                    .output()
                    .ok()?;
                let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
                (out.status.success() && text.contains('/')).then_some(text)
            })
            .clone()
    }

    fn available_cpus(&self) -> Option<u32> {
        *self.ncpu.get_or_init(|| {
            let out = self
                .runtime
                .command()
                .args(["info", "--format", "{{.NCPU}}"])
                .output()
                .ok()?;
            String::from_utf8(out.stdout).ok()?.trim().parse().ok()
        })
    }

    /// Resources are not part of task identity, so capping a request at what
    /// the machine has cannot change what a task computes.
    fn cpus_for(&self, requested: u32) -> u32 {
        match self.available_cpus() {
            Some(n) if n > 0 && requested > n => {
                tracing::warn!(
                    requested,
                    available = n,
                    "capping container CPUs at what the runtime has"
                );
                n
            }
            _ => requested,
        }
    }

    fn run_args(
        &self,
        req: &ExecRequest,
        name: &str,
        slice: Option<&Slice>,
        image: &str,
        platform: &str,
    ) -> Result<Vec<String>, ExecError> {
        let mount = |sub: &str, mode: &str| -> Result<String, ExecError> {
            // Docker 28 rejects relative bind-mount sources.
            let host =
                std::path::absolute(req.workdir.join(sub)).map_err(|source| ExecError::Io {
                    op: "resolve scratch path",
                    source,
                })?;
            let host = host
                .to_str()
                .ok_or(ExecError::Unsupported("non-UTF-8 scratch paths"))?;
            Ok(format!("type=bind,source={host},target=/work/{sub}{mode}"))
        };
        let uid = nix::unistd::getuid();
        let gid = nix::unistd::getgid();
        // No `--rm`: the out-of-memory flag is read after exit, and the
        // container is removed then.
        let mut args: Vec<String> = [
            "run",
            "--init",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--workdir=/work",
            // The default hostname is random and visible to the task.
            "--hostname=sandbox",
        ]
        .map(String::from)
        .into();
        args.push(format!("--name={name}"));
        args.push(format!("--platform={platform}"));
        args.push(format!("--user={uid}:{gid}"));
        args.push(format!("--cpus={}", self.cpus_for(req.resources.cpus)));
        args.push(format!("--memory={}m", req.resources.memory_mb));
        // No swap: a step gets the memory it asked for, and running out is a
        // clear failure rather than a slow crawl.
        args.push(format!("--memory-swap={}m", req.resources.memory_mb));
        args.push(format!("--label=elrio.attempt={}", req.attempt));
        args.push(format!("--label=elrio.host={}", self.host));
        args.push(format!("--label=elrio.pid={}", std::process::id()));
        if let Some(slice) = slice {
            args.push(format!("--cgroup-parent={}", slice.name));
        }
        for m in [
            mount("in", ",readonly")?,
            mount("out", "")?,
            mount("tmp", "")?,
        ] {
            args.push("--mount".into());
            args.push(m);
        }
        let env = SANDBOX_ENV
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .chain([
                ("HOME".into(), "/work/tmp".into()),
                ("TMPDIR".into(), "/work/tmp".into()),
            ])
            .chain(req.extra_env.clone());
        for (k, v) in env {
            args.push("--env".into());
            args.push(format!("{k}={v}"));
        }
        // The image's ENTRYPOINT is honoured, as Nextflow does: images built
        // for it (e.g. Wave/pixi) activate their environment there. It is part
        // of the image, which is pinned by ID, so it is already in the task
        // identity. Our command is passed as the image's CMD.
        args.push(image.to_owned());
        match &req.command {
            Rendered::Argv(argv) => {
                if argv.is_empty() {
                    return Err(ExecError::Unsupported("an empty argv"));
                }
                args.extend(argv.iter().cloned());
            }
            Rendered::Script { values, script } => {
                args.extend(script_argv(values, script));
            }
        }
        Ok(args)
    }

    /// Makes sure the pinned image is present, pulling it by its immutable
    /// reference if needed (a fresh worker), and refusing anything whose ID
    /// differs from the pinned one.
    async fn ensure_image(
        &self,
        id: &str,
        platform: &str,
        pull_ref: Option<&str>,
    ) -> Result<(), ExecError> {
        let present = |rt: &ContainerRuntime| rt.inspect(id).ok().flatten().is_some();
        if present(&self.runtime) {
            return Ok(());
        }
        let Some(pull_ref) = pull_ref else {
            return Err(ExecError::Runtime(format!(
                "image {id} is not on this machine and no pull reference was given"
            )));
        };
        let out = Command::new(self.runtime.program())
            .args(["pull", "-q", "--platform", platform, pull_ref])
            .output()
            .await
            .map_err(|source| ExecError::Io {
                op: "pull image",
                source,
            })?;
        if !out.status.success() {
            return Err(runtime_error(format!(
                "pull {pull_ref}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        if present(&self.runtime) {
            Ok(())
        } else {
            Err(ExecError::Runtime(format!(
                "pulled {pull_ref}, but it is not image {id}"
            )))
        }
    }

    /// Runs the runtime with `args`, naming `op` and its error output if it
    /// fails.
    async fn image_command(&self, op: &'static str, args: &[&str]) -> Result<(), ExecError> {
        let out = Command::new(self.runtime.program())
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|source| ExecError::Io { op, source })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(ExecError::Runtime(format!(
                "{op}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }

    /// Kills and removes the container, in whatever state it is (`kill`
    /// fails on one that is created but not yet running).
    async fn kill(&self, name: &str) {
        let _ = Command::new(self.runtime.program())
            .args(["rm", "-f", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

/// Removes a step's container if `execute` is dropped before it ends, as when
/// a run is stopped at once. The removal outlives elrio.
struct RemoveOnDrop {
    runtime: std::path::PathBuf,
    name: String,
    armed: bool,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        use std::os::unix::process::CommandExt;
        if self.armed {
            let _ = std::process::Command::new(&self.runtime)
                .args(["rm", "-f", &self.name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                // Not reached by another Ctrl-C.
                .process_group(0)
                .spawn();
        }
    }
}

#[async_trait]
impl Executor for ContainerExecutor {
    fn name(&self) -> &str {
        "container"
    }

    fn memory_mb(&self, env: &ResolvedEnv) -> Option<u64> {
        matches!(env, ResolvedEnv::Container { .. })
            .then(|| self.runtime_mem_mb())
            .flatten()
    }

    fn machine(&self, env: &ResolvedEnv) -> Option<core_types::usage::Machine> {
        let ResolvedEnv::Container { platform, .. } = env else {
            return None;
        };
        let runtime = self.runtime_platform()?;
        Some(core_types::usage::Machine::for_container(
            std::env::consts::OS,
            &runtime,
            platform,
        ))
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        match env {
            ResolvedEnv::Container { .. } => Ok(env_lock_for(env)),
            ResolvedEnv::Process {} => Err(ExecError::Unsupported("process steps")),
        }
    }

    async fn build_platform(&self) -> Result<String, ExecError> {
        let out = Command::new(self.runtime.program())
            .args(["version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"])
            .output()
            .await
            .map_err(|source| ExecError::Io {
                op: "ask the runtime its platform",
                source,
            })?;
        let platform = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !out.status.success() || !platform.contains('/') {
            return Err(ExecError::Runtime(format!(
                "cannot tell which platform this machine builds for: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(platform)
    }

    /// `docker build`, with its whole output in `log`, unless an image with
    /// the recipe's tag is already here: the tag names the recipe's
    /// contents.
    async fn build_image(
        &self,
        recipe: &ImageRecipe,
        log: &Path,
    ) -> Result<PinnedImage, ExecError> {
        let rt = self.runtime.clone();
        let recipe = recipe.clone();
        let log = log.to_owned();
        tokio::task::spawn_blocking(move || rt.build_logged(&recipe, &log))
            .await
            .map_err(|e| ExecError::Runtime(format!("build: {e}")))?
            .map_err(ExecError::Runtime)
    }

    async fn has_image(&self, id: &str) -> Result<bool, ExecError> {
        let rt = self.runtime.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || rt.inspect(&id))
            .await
            .map_err(|e| ExecError::Runtime(format!("image inspect: {e}")))?
            .map(|p| p.is_some())
            .map_err(ExecError::Runtime)
    }

    /// `docker save`, by ID: the archive holds the image's config, so
    /// loading it gives the same ID.
    async fn save_image(&self, id: &str, dest: &Path) -> Result<(), ExecError> {
        self.image_command("save", &["save", "-o", &dest.to_string_lossy(), id])
            .await
    }

    async fn load_image(&self, src: &Path) -> Result<(), ExecError> {
        self.image_command("load", &["load", "-q", "-i", &src.to_string_lossy()])
            .await
    }

    async fn execute(
        &self,
        req: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        let ResolvedEnv::Container {
            image_digest,
            platform,
        } = &req.env
        else {
            return Err(ExecError::Unsupported("process steps"));
        };
        self.ensure_image(image_digest, platform, req.image_ref.as_deref())
            .await?;
        // Unique per execution, so a reclaimed attempt never collides with an
        // orphaned container from an earlier try. Prefixed by the attempt for
        // diagnosis. The id has no dashes, as a slice name needs.
        let id = ulid::Ulid::generate().to_string().to_lowercase();
        let name = format!("elrio-{}-{id}", req.attempt).to_lowercase();
        let slice = (self.usage == Mode::Slice).then(|| Slice::new(&id));
        let args = self.run_args(&req, &name, slice.as_ref(), image_digest, platform)?;
        let stderr_path = req.stderr.clone();
        let probe: Probe = match &slice {
            Some(s) => {
                let s = s.clone();
                std::sync::Arc::new(move || s.read())
            }
            None => crate::cgroup::stats_probe(self.runtime.program().to_owned(), name.clone()),
        };
        let meter = Meter::start(&req, probe);
        let mut child = Command::new(self.runtime.program())
            .args(&args)
            .stdin(Stdio::null())
            .stdout(
                std::fs::File::create(&req.stdout).map_err(|source| ExecError::Io {
                    op: "create stdout log",
                    source,
                })?,
            )
            .stderr(
                std::fs::File::create(&req.stderr).map_err(|source| ExecError::Io {
                    op: "create stderr log",
                    source,
                })?,
            )
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| ExecError::Io {
                op: "spawn container runtime",
                source,
            })?;
        let mut guard = RemoveOnDrop {
            runtime: self.runtime.program().to_owned(),
            name: name.clone(),
            armed: true,
        };

        let timeout = async {
            match req.timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        let out_of_memory = ExecOutcome::OutOfMemory {
            limit_mb: req.resources.memory_mb,
        };
        let stopped = tokio::select! {
            status = child.wait() => {
                let status = status.map_err(|source| ExecError::Io { op: "wait for container", source });
                let mut result = match status.map(|s| s.code()) {
                    Err(e) => Err(e),
                    // The runtime's own failure, unless the tool ran and
                    // ended with the same code.
                    Ok(Some(RUNTIME_ERROR)) if !self.started(&name).await => {
                        let msg = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                        Err(runtime_error(msg.trim().to_owned()))
                    }
                    Ok(Some(code)) => Ok(ExecOutcome::Exited { code }),
                    Ok(None) => Ok(ExecOutcome::Signalled { signal: 0 }),
                };
                // A tool may survive the kill of a helper and exit with its
                // own code, even 0 with part of its data missing; the
                // container's flag still says so.
                if matches!(result, Ok(ExecOutcome::Exited { .. }))
                    && self.oom_killed(&name, slice.as_ref()).await
                {
                    result = Ok(out_of_memory);
                }
                self.kill(&name).await;
                guard.armed = false;
                let last = finish_slice(slice).await;
                meter.finish(match &result {
                    Ok(outcome) => with_memory_limit(last, outcome),
                    Err(_) => last,
                }).await;
                return result;
            }
            () = cancel.cancelled() => ExecOutcome::Cancelled,
            () = self.left_waiting(&name, slice.as_ref(), req.reading_interval) => out_of_memory,
            () = timeout => {
                // Waiting for a killed tool may be what used up the time.
                if self.oom_killed(&name, slice.as_ref()).await {
                    out_of_memory
                } else {
                    ExecOutcome::TimedOut
                }
            }
        };
        // Killing the CLI client does not stop the container; kill it by name.
        // Retry until the client exits: a container still being created when
        // we first try does not exist yet, and would otherwise run on.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            self.kill(&name).await;
            match tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
                Ok(_) => break,
                Err(_) if tokio::time::Instant::now() < deadline => {}
                Err(_) => {
                    tracing::warn!(container = %name, "container did not stop when told to");
                    break;
                }
            }
        }
        guard.armed = false;
        let last = finish_slice(slice).await;
        meter.finish(with_memory_limit(last, &stopped)).await;
        Ok(stopped)
    }
}

/// The final figures of a step that ended with `outcome`. The kernel kills
/// for memory only at the allowance (there is no swap), so that is an
/// out-of-memory step's peak, even if no reading saw it.
fn with_memory_limit(mut last: Live, outcome: &ExecOutcome) -> Live {
    if let ExecOutcome::OutOfMemory { limit_mb } = outcome {
        let limit = Figure::exact(limit_mb << 20);
        if last.memory_peak_bytes.is_none_or(|p| p.value < limit.value) {
            last.memory_peak_bytes = Some(limit);
        }
        // Cache is freed before a kill, so all of it was in use.
        last.memory_in_use_peak_bytes = Some(limit);
    }
    last
}

/// The slice's final figures, then the slice removed. Without a slice, the
/// meter keeps what `docker stats` last showed.
async fn finish_slice(slice: Option<Slice>) -> Live {
    let Some(slice) = slice else {
        return Live::default();
    };
    tokio::task::spawn_blocking(move || {
        let live = slice.read();
        slice.stop();
        live
    })
    .await
    .unwrap_or_default()
}

/// Runs process steps with a [`crate::ProcessExecutor`] and container steps
/// with a [`ContainerExecutor`], so one spec can mix both.
#[derive(Debug, Clone)]
pub struct LocalExecutor {
    process: crate::ProcessExecutor,
    container: Option<ContainerExecutor>,
}

impl LocalExecutor {
    pub fn new(process: crate::ProcessExecutor, container: Option<ContainerExecutor>) -> Self {
        Self { process, container }
    }

    fn pick(&self, env: &ResolvedEnv) -> Result<&dyn Executor, ExecError> {
        match env {
            ResolvedEnv::Process {} => Ok(&self.process),
            ResolvedEnv::Container { .. } => self
                .container
                .as_ref()
                .map(|c| c as &dyn Executor)
                .ok_or(ExecError::Unsupported(
                    "container steps: no docker or podman found",
                )),
        }
    }

    fn containers(&self) -> Result<&ContainerExecutor, ExecError> {
        self.container.as_ref().ok_or(ExecError::Unsupported(
            "container images: no docker or podman found",
        ))
    }
}

#[async_trait]
impl Executor for LocalExecutor {
    fn name(&self) -> &str {
        if self.container.is_some() {
            "local+container"
        } else {
            "local"
        }
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        self.pick(env)?.env_lock(env)
    }

    fn machine(&self, env: &ResolvedEnv) -> Option<core_types::usage::Machine> {
        self.pick(env).ok()?.machine(env)
    }

    fn memory_mb(&self, env: &ResolvedEnv) -> Option<u64> {
        self.pick(env).ok()?.memory_mb(env)
    }

    async fn execute(
        &self,
        req: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        self.pick(&req.env)?.execute(req, cancel).await
    }

    async fn has_image(&self, id: &str) -> Result<bool, ExecError> {
        self.containers()?.has_image(id).await
    }

    async fn save_image(&self, id: &str, dest: &Path) -> Result<(), ExecError> {
        self.containers()?.save_image(id, dest).await
    }

    async fn load_image(&self, src: &Path) -> Result<(), ExecError> {
        self.containers()?.load_image(src).await
    }

    async fn build_platform(&self) -> Result<String, ExecError> {
        self.containers()?.build_platform().await
    }

    async fn build_image(
        &self,
        recipe: &ImageRecipe,
        log: &Path,
    ) -> Result<PinnedImage, ExecError> {
        self.containers()?.build_image(recipe, log).await
    }
}
