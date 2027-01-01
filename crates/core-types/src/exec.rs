//! Interfaces implemented by executors (ARCHITECTURE.md §6).

/// A container image pinned for identity: a platform-specific manifest digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedImage {
    /// e.g. `sha256:…`.
    pub digest: String,
    /// e.g. `linux/amd64`.
    pub platform: String,
    /// An immutable reference to pull the image from (`repo@sha256:…`), so a
    /// machine without the image can fetch exactly this one. Not part of
    /// identity.
    pub pull_ref: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot resolve image {image:?}: {message}")]
pub struct ImageResolveError {
    pub image: String,
    pub message: String,
}

/// An image to build: a Dockerfile and the files beside it, under a tag that
/// names their contents, so the same files are built once
/// (ARCHITECTURE.md §6.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRecipe {
    /// Such as `elrio-pixi:<digest of the Dockerfile>`. The Dockerfile names
    /// the digest of every other file, so the tag covers them all.
    pub tag: String,
    /// File name to contents; always holds a `Dockerfile`.
    pub files: std::collections::BTreeMap<String, Vec<u8>>,
}

/// Pins an image reference (which may be a tag) to a platform-specific digest,
/// pulling it if necessary so that the run phase can stay offline.
pub trait ImageResolver: Send + Sync + std::fmt::Debug {
    fn resolve(&self, image: &str) -> Result<PinnedImage, ImageResolveError>;

    /// Builds an image, unless one with the recipe's tag is already here,
    /// and pins it.
    fn build(&self, recipe: &ImageRecipe) -> Result<PinnedImage, ImageResolveError> {
        Err(ImageResolveError {
            image: recipe.tag.clone(),
            message: "this machine cannot build images".into(),
        })
    }
}

/// Refuses every image. For pipelines that use only process mode.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoImages;

impl ImageResolver for NoImages {
    fn resolve(&self, image: &str) -> Result<PinnedImage, ImageResolveError> {
        Err(ImageResolveError {
            image: image.to_owned(),
            message: "no container runtime configured".into(),
        })
    }
}

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

use crate::identity::{EnvLock, ExecutorLock, SANDBOX_PROFILE};
use crate::plan::ResolvedEnv;
use crate::spec::Resources;
use crate::template::Rendered;
use crate::usage::Reading;

/// Environment variables of the sandbox profile that do not depend on the host.
/// The executor adds `HOME`, `TMPDIR` and `PATH`; the engine adds `TASK_SEED`.
pub const SANDBOX_ENV: &[(&str, &str)] = &[
    ("TZ", "UTC"),
    ("LC_ALL", "C"),
    ("LANG", "C"),
    ("SOURCE_DATE_EPOCH", "0"),
];

/// Runs its argument, a script, in a shell where a pipe fails if any of its
/// tools does. That is the image's own sh if it can, or else its bash, made
/// to read the script as sh would: `--posix` also stops the script when a
/// command inside `$(...)` fails, and `xpg_echo` keeps echo's backslashes.
const PIPE_SHELL: &str = r#"if (set -o pipefail) 2>/dev/null; then exec /bin/sh -eu -o pipefail -c "$1"; fi
if command -v bash >/dev/null 2>&1; then exec bash --posix -O xpg_echo -eu -o pipefail -c "$1"; fi
echo "elrio: cannot run this script: it has a pipe, and the image has no shell that notices when a tool in a pipe fails. Use an image with bash." >&2
exit 126"#;

/// The command line that runs a script step (ARCHITECTURE.md §6.3). Any
/// single `|` counts as a pipe, even in quotes, where the rule does no harm.
/// `values` assigns the variables that the script names, and one in a value is
/// no pipe.
/// Changing what this returns needs a new `SANDBOX_PROFILE`.
pub fn script_argv(values: &str, script: &str) -> Vec<String> {
    let all = format!("{values}{script}");
    let argv: &[&str] = if script.replace("||", "").contains('|') {
        &["/bin/sh", "-c", PIPE_SHELL, "elrio", &all]
    } else {
        &["/bin/sh", "-eu", "-c", &all]
    };
    argv.iter().map(|&s| s.to_owned()).collect()
}

/// One attempt to run a task. The engine has already created
/// `workdir/{in,out,tmp}` and staged the inputs read-only under `in/`.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub workdir: PathBuf,
    pub command: Rendered,
    pub env: ResolvedEnv,
    /// Engine-supplied variables (e.g. `TASK_SEED`), added to the sandbox profile.
    pub extra_env: BTreeMap<String, String>,
    pub resources: Resources,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    pub timeout: Option<Duration>,
    /// Used to name containers so they can be killed.
    pub attempt: crate::ids::AttemptId,
    /// Where to pull the image from if this machine lacks it (container steps).
    pub image_ref: Option<String>,
    /// Where the executor sends a reading every `reading_interval`, and a
    /// last one before `execute` returns (ARCHITECTURE.md §6.4).
    pub usage: tokio::sync::watch::Sender<Reading>,
    pub reading_interval: Duration,
}

/// How often executors take a reading.
pub const READING_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecOutcome {
    Exited {
        code: i32,
    },
    Signalled {
        signal: i32,
    },
    Cancelled,
    TimedOut,
    /// The container went over its memory allowance and was killed for it.
    OutOfMemory {
        limit_mb: u64,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("executor does not support {0}")]
    Unsupported(&'static str),
    #[error("failed to {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("container runtime: {0}")]
    Runtime(String),
    /// The container runtime works, but no machine could do this.
    #[error("container runtime: {0}")]
    Refused(String),
}

/// The `op` of an [`ExecError::Io`] for a command that could not be started.
pub const SPAWN_TASK: &str = "spawn task";

impl ExecError {
    /// Whether another machine might run the step: the container runtime or
    /// the disk failed here. Not a request this executor never supports, nor
    /// a command that does not exist.
    pub fn is_machines(&self) -> bool {
        match self {
            Self::Unsupported(_) | Self::Refused(_) => false,
            Self::Io { op, .. } => *op != SPAWN_TASK,
            Self::Runtime(_) => true,
        }
    }
}

#[async_trait]
pub trait Executor: Send + Sync + std::fmt::Debug {
    /// A short name recorded in `RunStarted`, e.g. `process` or `docker`.
    fn name(&self) -> &str;

    /// The environment lock for tasks run with `env` by this executor.
    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError>;

    /// Runs one attempt to completion, cancellation or timeout. Must not
    /// return while any process it started can still write to `workdir`.
    async fn execute(
        &self,
        req: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError>;

    /// The memory, in MB, that tasks run with `env` can have on this
    /// machine, where something smaller than the machine limits it (Docker
    /// Desktop's Linux machine); `None` otherwise.
    fn memory_mb(&self, env: &ResolvedEnv) -> Option<u64> {
        let _ = env;
        None
    }

    /// The machine tasks run with `env` run on, recorded with each attempt;
    /// `None` when this executor cannot say.
    fn machine(&self, env: &ResolvedEnv) -> Option<crate::usage::Machine> {
        let _ = env;
        None
    }

    /// Whether the container image with this ID is on this machine
    /// (ARCHITECTURE.md §6.6).
    async fn has_image(&self, id: &str) -> Result<bool, ExecError> {
        let _ = id;
        Err(ExecError::Unsupported("container images"))
    }

    /// Writes the image with this ID to `dest` as an archive that
    /// [`Self::load_image`] reads back under the same ID.
    async fn save_image(&self, id: &str, dest: &std::path::Path) -> Result<(), ExecError> {
        let _ = (id, dest);
        Err(ExecError::Unsupported("container images"))
    }

    /// The platform this machine builds images for, such as `linux/amd64`.
    async fn build_platform(&self) -> Result<String, ExecError> {
        Err(ExecError::Unsupported("building images"))
    }

    /// Builds `recipe` into an image, writing the build's whole output to
    /// `log`, and pins it. A failure's message says what went wrong; the
    /// log has the rest.
    async fn build_image(
        &self,
        recipe: &ImageRecipe,
        log: &std::path::Path,
    ) -> Result<PinnedImage, ExecError> {
        let _ = (recipe, log);
        Err(ExecError::Unsupported("building images"))
    }

    /// Loads an archive written by [`Self::save_image`].
    async fn load_image(&self, src: &std::path::Path) -> Result<(), ExecError> {
        let _ = src;
        Err(ExecError::Unsupported("container images"))
    }
}

/// The `EnvLock` implied by a resolved environment.
pub fn env_lock_for(env: &ResolvedEnv) -> EnvLock {
    match env {
        ResolvedEnv::Process {} => EnvLock {
            executor: ExecutorLock::Process {},
            sandbox_profile: SANDBOX_PROFILE,
            hermetic: false,
        },
        ResolvedEnv::Container {
            image_digest,
            platform,
        } => EnvLock {
            executor: ExecutorLock::Container {
                image_digest: image_digest.clone(),
                platform: platform.clone(),
            },
            sandbox_profile: SANDBOX_PROFILE,
            hermetic: true,
        },
    }
}

/// Metadata of a remote (S3) source object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteObject {
    pub etag: String,
    pub size: u64,
    /// Present when the bucket is versioned.
    pub version: Option<String>,
}

/// Looks up remote source objects at plan time, without downloading them.
pub trait RemoteSources: Send + Sync + std::fmt::Debug {
    fn head(&self, url: &str) -> Result<RemoteObject, String>;

    /// Reads a small object whole, such as a samplesheet, refusing one
    /// larger than `max` bytes.
    fn get(&self, url: &str, max: u64) -> Result<Vec<u8>, String> {
        let _ = max;
        Err(format!(
            "remote sources are not configured (cannot read {url})"
        ))
    }
}

/// Refuses every remote source.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRemote;

impl RemoteSources for NoRemote {
    fn head(&self, url: &str) -> Result<RemoteObject, String> {
        Err(format!(
            "remote sources are not configured (cannot pin {url})"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_script_with_a_pipe_needs_a_shell_that_checks_pipes() {
        let plain =
            |s: &str| script_argv("v='|'; ", s) == ["/bin/sh", "-eu", "-c", &format!("v='|'; {s}")];
        assert!(plain("cat a > b"));
        assert!(plain("grep x a || true"));
        assert!(!plain("cat a | wc -l"));
        assert!(!plain("cat a|wc -l || true"));
    }
}
