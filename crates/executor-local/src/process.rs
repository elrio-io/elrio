//! Process mode: runs the command as a host process. Not hermetic (no
//! network or filesystem isolation, host tools on `PATH`), so its identities
//! carry `hermetic: false`. Intended for tests.

use std::fs::File;
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, SANDBOX_ENV, SPAWN_TASK,
    env_lock_for, script_argv,
};
use core_types::identity::EnvLock;
use core_types::plan::ResolvedEnv;
use core_types::template::Rendered;
use core_types::usage::{Accuracy, Figure};
use nix::libc;
use nix::sys::signal::Signal;
use nix::sys::wait::WaitStatus;
use nix::unistd::Pid;
use tokio::task::JoinHandle;

use crate::meter::{Live, Meter};
use crate::signal::signal_group;

/// Time between SIGTERM and SIGKILL when cancelling.
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct ProcessExecutor {
    /// `PATH` for tasks. Host-specific, so never part of identity.
    path: String,
}

impl ProcessExecutor {
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

fn io(op: &'static str) -> impl FnOnce(std::io::Error) -> ExecError {
    move |source| ExecError::Io { op, source }
}

#[async_trait]
impl Executor for ProcessExecutor {
    fn name(&self) -> &str {
        "process"
    }

    fn machine(&self, env: &ResolvedEnv) -> Option<core_types::usage::Machine> {
        matches!(env, ResolvedEnv::Process {}).then(core_types::usage::Machine::here)
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        match env {
            ResolvedEnv::Process {} => Ok(env_lock_for(env)),
            ResolvedEnv::Container { .. } => Err(ExecError::Unsupported("container steps")),
        }
    }

    async fn execute(
        &self,
        req: ExecRequest,
        cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        if !matches!(req.env, ResolvedEnv::Process {}) {
            return Err(ExecError::Unsupported("container steps"));
        }
        let argv = match &req.command {
            Rendered::Argv(argv) => argv.clone(),
            Rendered::Script { values, script } => script_argv(values, script),
        };
        let (prog, args) = argv
            .split_first()
            .ok_or(ExecError::Unsupported("an empty argv"))?;
        let mut std_cmd = std::process::Command::new(prog);
        std_cmd.args(args);
        let tmp = req.workdir.join("tmp");
        std_cmd
            .current_dir(&req.workdir)
            .env_clear()
            .envs(SANDBOX_ENV.iter().copied())
            .env("HOME", &tmp)
            .env("TMPDIR", &tmp)
            .env("PATH", &self.path)
            .envs(&req.extra_env)
            .stdin(Stdio::null())
            .stdout(File::create(&req.stdout).map_err(io("create stdout log"))?)
            .stderr(File::create(&req.stderr).map_err(io("create stderr log"))?)
            // Own process group, so the whole tree can be signalled.
            .process_group(0);

        // Spawned without tokio, so that tokio never reaps it: `wait4` below
        // must, to get the kernel's figures for it and its descendants.
        let child = std_cmd.spawn().map_err(io(SPAWN_TASK))?;
        let pgid = child.id();
        let guard = KillOnDrop(pgid);
        let meter = Meter::start(&req, std::sync::Arc::new(Live::default));
        let pid = Pid::from_raw(
            i32::try_from(pgid).map_err(|_| ExecError::Unsupported("a pid above i32"))?,
        );
        let mut waiter = tokio::task::spawn_blocking(move || wait_for_usage(pid));

        let timeout = async {
            match req.timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        let (outcome, waited) = tokio::select! {
            waited = &mut waiter => (None, waited),
            () = cancel.cancelled() => (Some(ExecOutcome::Cancelled), terminate(&mut waiter, pgid).await),
            () = timeout => (Some(ExecOutcome::TimedOut), terminate(&mut waiter, pgid).await),
        };
        // Reap anything the task left running in its group, so nothing can
        // write to the workdir after we return.
        signal_group(pgid, Signal::SIGKILL);
        std::mem::forget(guard);
        let (status, usage) = waited
            .map_err(|e| ExecError::Io {
                op: "wait for task",
                source: std::io::Error::other(e),
            })?
            .map_err(io("wait for task"))?;
        meter.finish(live(&usage)).await;
        Ok(outcome.unwrap_or(match status {
            WaitStatus::Exited(_, code) => ExecOutcome::Exited { code },
            WaitStatus::Signaled(_, signal, _) => ExecOutcome::Signalled {
                signal: signal as i32,
            },
            _ => ExecOutcome::Signalled { signal: 0 },
        }))
    }
}

type Waited = Result<std::io::Result<(WaitStatus, libc::rusage)>, tokio::task::JoinError>;

/// Kills the task's process group if `execute` is dropped before it ends.
struct KillOnDrop(u32);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        signal_group(self.0, Signal::SIGKILL);
    }
}

/// Waits for `pid` to exit, and returns how it ended and what it used,
/// including every descendant it waited for. The workspace's only unsafe
/// code (ARCHITECTURE.md §6.4); `only_the_process_wait_may_use_unsafe_code`
/// keeps it so.
#[allow(unsafe_code)]
fn wait_for_usage(pid: Pid) -> std::io::Result<(WaitStatus, libc::rusage)> {
    let mut status: libc::c_int = 0;
    // SAFETY: `rusage` is a plain C struct of integers, for which all-zero
    // bytes are a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: both pointers are to locals of the types `wait4` expects,
        // and they outlive the call, which does not keep them.
        let r = unsafe { libc::wait4(pid.as_raw(), &mut status, 0, &mut usage) };
        if r == pid.as_raw() {
            let status = WaitStatus::from_raw(pid, status).map_err(std::io::Error::from)?;
            return Ok((status, usage));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// CPU time and peak memory from the kernel's figures.
fn live(usage: &libc::rusage) -> Live {
    let usec = |t: libc::timeval| {
        u64::try_from(t.tv_sec).unwrap_or(0) * 1_000_000 + u64::try_from(t.tv_usec).unwrap_or(0)
    };
    // `ru_maxrss` is in bytes on macOS and in KiB on Linux.
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let peak = Figure {
        value: u64::try_from(usage.ru_maxrss).unwrap_or(0) * unit,
        accuracy: Accuracy::LargestProcess,
    };
    Live {
        memory_bytes: None,
        memory_peak_bytes: Some(peak),
        memory_in_use_bytes: None,
        // Resident memory holds no file cache.
        memory_in_use_peak_bytes: Some(peak),
        cpu_usec: Some(Figure::exact(usec(usage.ru_utime) + usec(usage.ru_stime))),
    }
}

async fn terminate(
    waiter: &mut JoinHandle<std::io::Result<(WaitStatus, libc::rusage)>>,
    pgid: u32,
) -> Waited {
    signal_group(pgid, Signal::SIGTERM);
    match tokio::time::timeout(GRACE, &mut *waiter).await {
        Ok(waited) => waited,
        Err(_) => {
            signal_group(pgid, Signal::SIGKILL);
            waiter.await
        }
    }
}
