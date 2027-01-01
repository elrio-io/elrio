//! The web server elrio starts by itself on a laptop, so that connecting an
//! agent is one command (ARCHITECTURE.md §15). `elrio mcp` starts it in the
//! background the first time an agent uses it, if the agent was given no
//! address and no key: either means a server somewhere else.
//!
//! The server holds a lock on its state file for as long as it lives. So one
//! runs per port, and the process ID in the file is only believed, and
//! stopped, while the lock is held.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Cli;

/// How long an agent's tool call waits for a server to start. Longer than
/// starting the database's container takes, and shorter than agents' apps
/// wait for a tool.
const STARTS_WITHIN: Duration = Duration::from_secs(45);

#[derive(Debug, Serialize, Deserialize)]
struct State {
    pid: u32,
    version: String,
}

/// The port of this computer's server: `ELRIO_PORT`, or 8080.
fn port() -> u16 {
    std::env::var("ELRIO_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080)
}

/// Where this computer's server listens, for `elrio serve`.
pub fn listen() -> String {
    format!("127.0.0.1:{}", port())
}

/// Its address, for `elrio mcp` and `elrio approve`.
pub fn address() -> String {
    format!("http://{}", listen())
}

fn file(extension: &str) -> Result<PathBuf> {
    let dir = crate::login::config_dir().context("elrio needs a home folder: set HOME")?;
    std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
    Ok(dir.join(format!("server-{}.{extension}", port())))
}

fn state_file() -> Result<File> {
    let path = file("json")?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))
}

/// Takes the lock, unless a server holds it.
fn lock() -> Result<Option<File>> {
    let f = state_file()?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e).context("lock the server's state file"),
    }
}

/// The server elrio started that is running or starting now, if any. `None`
/// in the state when it has not written it yet.
fn running() -> Result<Option<Option<State>>> {
    if lock()?.is_some() {
        return Ok(None);
    }
    let mut text = String::new();
    state_file()?.read_to_string(&mut text)?;
    Ok(Some(serde_json::from_str(&text).ok()))
}

/// In the background server: takes the lock for its whole life. `None` if
/// another took it first.
pub fn hold() -> Result<Option<File>> {
    let Some(mut f) = lock()? else {
        return Ok(None);
    };
    f.set_len(0)?;
    f.rewind()?;
    let state = State {
        pid: std::process::id(),
        version: core_types::VERSION.to_owned(),
    };
    f.write_all(&serde_json::to_vec(&state)?)?;
    f.flush()?;
    Ok(Some(f))
}

/// Why `elrio serve` cannot listen, if elrio's own server is the reason.
pub fn already_running(listen_on: &str) -> Option<String> {
    (listen_on == listen() && running().ok()?.is_some()).then(|| {
        format!(
            "elrio already runs its web server at {}, which it started for an agent; stop it with `elrio serve --stop`",
            address()
        )
    })
}

/// `elrio serve --stop`.
pub fn stop_command() -> Result<ExitCode> {
    if stop()? {
        outln!("Stopped elrio's web server. Runs it started carry on.")?;
    } else {
        outln!(
            "The web server elrio starts by itself is not running. One started with `elrio serve` stops with Ctrl-C."
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Stops the server elrio started, and waits until it has gone.
fn stop() -> Result<bool> {
    let Some(state) = running()? else {
        return Ok(false);
    };
    let state = state.context("the web server is just starting; try again in a moment")?;
    let pid = i32::try_from(state.pid).context("bad process ID in the server's state file")?;
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .context("stop elrio's web server")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while running()?.is_some() {
        if Instant::now() > deadline {
            bail!("elrio's web server (process {pid}) did not stop within 10 s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(true)
}

/// Who answers at this computer's address.
enum Answers {
    Elrio,
    Nobody,
    SomeoneElse,
}

async fn who() -> Answers {
    let asked = reqwest::Client::new()
        .get(format!("{}/api/v1/pipelines", address()))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    match asked {
        Ok(r) => {
            let json = r
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("application/json"));
            if json {
                Answers::Elrio
            } else {
                Answers::SomeoneElse
            }
        }
        Err(e) if e.is_connect() => Answers::Nobody,
        Err(_) => Answers::SomeoneElse,
    }
}

/// Makes sure this computer's server answers, starting it if nothing does,
/// and replacing one that elrio started before it was upgraded.
pub async fn ensure(cli: &Cli) -> Result<()> {
    if let Some(Some(state)) = running()?
        && state.version != core_types::VERSION
    {
        tokio::task::spawn_blocking(stop).await??;
    }
    let deadline = Instant::now() + STARTS_WITHIN;
    let mut ours: Option<tokio::process::Child> = None;
    loop {
        match who().await {
            Answers::Elrio => return Ok(()),
            Answers::SomeoneElse => bail!(
                "another program answers at {}, where elrio's web server should be; choose another port by setting ELRIO_PORT, such as 8090, where the agent's app starts elrio",
                address()
            ),
            Answers::Nobody => {}
        }
        match &mut ours {
            Some(child) => {
                if let Some(status) = child.try_wait()? {
                    // Another agent's server won the race: wait for that.
                    if status.success() {
                        ours = None;
                    } else {
                        bail!("elrio's web server could not start: {}", last_error());
                    }
                }
            }
            None if running()?.is_none() => ours = Some(start(cli)?),
            None => {}
        }
        if Instant::now() > deadline {
            bail!(
                "elrio's web server is still starting. The first time, Docker downloads elrio's database, which can take a few minutes. Try again in a minute"
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn last_error() -> String {
    let log = file("log")
        .and_then(|f| Ok(std::fs::read_to_string(f)?))
        .unwrap_or_default();
    log.lines()
        .rev()
        .find_map(|l| l.strip_prefix("error: "))
        .unwrap_or("its log says nothing")
        .to_owned()
}

fn start(cli: &Cli) -> Result<tokio::process::Child> {
    let log = File::create(file("log")?)?;
    let mut c = tokio::process::Command::new(std::env::current_exe()?);
    // The database's address is not an argument: it can hold a password, and
    // anyone on the machine can list what each process was started with.
    c.env("ELRIO_DB", &cli.db)
        .env_remove(crate::through::ADDRESS)
        .args(["--queue-name", &cli.queue_name])
        .args(["--runtime", &cli.runtime])
        .arg("--store")
        .arg(&cli.store);
    if let Some(cas) = &cli.cas {
        c.args(["--cas", cas]);
    }
    if let Some(gb) = cli.cache_max_gb {
        c.args(["--cache-max-gb", &gb.to_string()]);
    }
    // The agent may ask for runs; a person still approves each one.
    c.args(["serve", "--background", "--allow-launch"])
        .env("PATH", path_with_docker())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        // It outlives the agent's app, and its Ctrl-C.
        .process_group(0)
        .kill_on_drop(false);
    c.spawn().context("start elrio's web server")
}

/// Apps opened from the Dock get a short `PATH`, without the folders Docker
/// puts its command in.
fn path_with_docker() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut all: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".docker/bin"));
    for dir in ["/usr/local/bin".into(), "/opt/homebrew/bin".into()]
        .into_iter()
        .chain(home)
    {
        if !all.contains(&dir) {
            all.push(dir);
        }
    }
    std::env::join_paths(all).unwrap_or(path)
}
