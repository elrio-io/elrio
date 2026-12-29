//! A local Postgres in Docker for the event log and queue: `elrio db
//! up|down`, and starting it when a command needs it (ARCHITECTURE.md §10).

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use executor_local::NoAnswer;

use crate::DbAction;

const IMAGE: &str = "postgres:17";
/// The container, and its data volume, unless `ELRIO_DB_CONTAINER` names
/// another.
pub const CONTAINER: &str = "elrio-db";
pub const HANGS: &str = "Docker isn't answering; restart it, then try again";

/// Gets the database ready for a command: starts elrio's own if it isn't
/// running, and updates it for this version. A database someone else runs is
/// updated only by the commands that set up a server (`sets_up_a_server`) and
/// by `elrio db migrate`; any other command says that it needs it.
pub async fn prepare(db: &str, sets_up_a_server: bool) -> Result<()> {
    ensure(db)?;
    if own_port(db).is_some() || sets_up_a_server {
        let done = engine::db::migrate(db).await?;
        // The first change makes the tables of a new database.
        if done.first().is_some_and(|m| m.number > 1) {
            eprintln!("Updated the database for elrio {}.", core_types::VERSION);
        }
    }
    Ok(())
}

/// Starts elrio's own local database if `db` is its URL and nothing listens
/// there, as on first use or after restarting the laptop. Any other URL is a
/// database someone else runs, and is left alone.
fn ensure(db: &str) -> Result<()> {
    let Some(port) = own_port(db) else {
        return Ok(());
    };
    if listening(port) {
        return Ok(());
    }
    match executor_local::answers("docker") {
        Ok(()) => {}
        Err(NoAnswer::NotInstalled) => bail!(
            "elrio keeps its history in a database it runs in Docker, and Docker isn't installed. \
             Install it, then try again: https://docs.docker.com/get-started/get-docker/"
        ),
        Err(NoAnswer::NotRunning) => bail!(
            "elrio keeps its history in a database it runs in Docker. \
             Docker is installed but isn't running; start it, then try again"
        ),
        Err(NoAnswer::Hangs) => bail!(HANGS),
    }
    let name = std::env::var("ELRIO_DB_CONTAINER").unwrap_or_else(|_| CONTAINER.to_owned());
    eprintln!("Starting elrio's database in Docker.");
    if docker(&["image", "inspect", IMAGE]).is_err() {
        eprintln!("The first time, Docker downloads Postgres, which can take a few minutes.");
    }
    let started = start(port, &name)?;
    if started != port {
        bail!(
            "the container {name} is on port {started}, not {port}; use: export ELRIO_DB={}",
            url(started)
        );
    }
    wait_for(port);
    Ok(())
}

/// Docker opens the port on this computer a moment after Postgres is ready
/// in its container. If it never does, connecting says why.
fn wait_for(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !listening(port) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn url(port: u16) -> String {
    format!("postgres://elrio:elrio@localhost:{port}/elrio")
}

/// The port of a URL that `elrio db up` prints.
fn own_port(db: &str) -> Option<u16> {
    let port = db
        .strip_prefix("postgres://elrio:elrio@localhost:")?
        .strip_suffix("/elrio")?;
    port.parse().ok()
}

fn listening(port: u16) -> bool {
    ("localhost", port)
        .to_socket_addrs()
        .is_ok_and(|mut all| all.any(|a| answers(&a)))
}

/// Docker accepts connections on a container's port a little before and
/// after the container can take them, and then closes them at once. So ask,
/// as every Postgres client may, whether TLS is offered: only a closed
/// connection means nobody is there, not a slow answer.
fn answers(at: &std::net::SocketAddr) -> bool {
    const TLS_OFFERED: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];
    let wait = Duration::from_secs(1);
    let Ok(mut c) = TcpStream::connect_timeout(at, wait) else {
        return false;
    };
    if c.set_read_timeout(Some(wait)).is_err() || c.write_all(&TLS_OFFERED).is_err() {
        return false;
    }
    match c.read(&mut [0]) {
        Ok(n) => n > 0,
        Err(e) => matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}

pub async fn run(cli: &crate::Cli, action: &DbAction) -> Result<ExitCode> {
    match action {
        DbAction::Ping => {
            let client = engine::db::connect(&cli.db).await?;
            let row = client
                .query_one(
                    "SELECT ssl, version FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
                    &[],
                )
                .await?;
            let (tls, version): (bool, Option<String>) = (row.get(0), row.get(1));
            let tls = if tls {
                format!("TLS {}", version.unwrap_or_default())
            } else {
                "no TLS".into()
            };
            outln!("ok: {} ({tls})", engine::db::redact(&cli.db))?;
            Ok(ExitCode::SUCCESS)
        }
        DbAction::Migrate => {
            let done = engine::db::migrate(&cli.db).await?;
            if done.is_empty() {
                outln!("already up to date")?;
            }
            for m in done {
                outln!("applied {}: {}", m.number, m.name)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        DbAction::Up { port, name } => up(*port, name),
        DbAction::Down { name } => {
            docker(&["stop", name]).with_context(|| format!("stop container {name}"))?;
            eprintln!("stopped {name} (data kept in volume {name}; `elrio db up` restarts it)");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn docker(args: &[&str]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .stderr(Stdio::piped())
        .output()
        .context("run docker")?;
    if !out.status.success() {
        bail!(
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn up(port: u16, name: &str) -> Result<ExitCode> {
    let port = start(port, name)?;
    wait_for(port);
    let url = url(port);
    outln!("{url}")?;
    if url != crate::DEFAULT_DB {
        eprintln!("not the default URL; use: export ELRIO_DB={url}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Starts (or reuses) the container and waits until it accepts connections.
/// Returns its host port, which an existing container may have chosen before.
fn start(port: u16, name: &str) -> Result<u16> {
    match docker(&["inspect", "-f", "{{.State.Running}}", name])
        .ok()
        .as_deref()
    {
        Some("true") => {}
        Some(_) => {
            docker(&["start", name])?;
        }
        None => create(port, name)?,
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    // Over TCP: while Postgres sets itself up the first time, a temporary
    // server answers on the container's socket only, and then stops.
    let ready = [
        "exec",
        name,
        "pg_isready",
        "-h",
        "127.0.0.1",
        "-U",
        "elrio",
        "-d",
        "elrio",
    ];
    while docker(&ready).is_err() {
        if Instant::now() > deadline {
            bail!("{name} did not become ready within 60 s");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let mapped = docker(&["port", name, "5432/tcp"]).with_context(|| {
        format!("{name} publishes no port; remove it with `docker rm -f {name}` and retry")
    })?;
    mapped
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next())
        .and_then(|p| p.parse().ok())
        .with_context(|| format!("cannot read {name}'s port from {mapped:?}"))
}

fn create(port: u16, name: &str) -> Result<()> {
    let created = docker(&[
        "run",
        "-d",
        "--name",
        name,
        // This computer only: the password is the same for everyone.
        "-p",
        &format!("127.0.0.1:{port}:5432"),
        "-e",
        "POSTGRES_USER=elrio",
        "-e",
        "POSTGRES_PASSWORD=elrio",
        "-e",
        "POSTGRES_DB=elrio",
        "-v",
        &format!("{name}:/var/lib/postgresql/data"),
        IMAGE,
    ]);
    let Err(e) = created else { return Ok(()) };
    let said = e.to_string();
    // Another command is starting it at this moment: the container is not
    // ours to remove, and is ready when theirs is.
    if said.contains("is already in use by container") {
        return Ok(());
    }
    // Docker creates the container before failing to start it (e.g. port
    // taken); don't leave a broken one behind.
    let _ = docker(&["rm", "-f", name]);
    let hint = if said.contains("port is already allocated") {
        format!("\nport {port} is in use; pass --port <other> or stop whatever holds it")
    } else {
        String::new()
    };
    Err(e.context(format!("start Postgres container {name}{hint}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_that_docker_holds_for_a_stopped_database_is_not_a_running_one() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = held.local_addr().unwrap();
        std::thread::spawn(move || held.incoming().for_each(drop));
        assert!(!answers(&at));

        let running = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = running.local_addr().unwrap();
        std::thread::spawn(move || {
            for c in running.incoming() {
                let mut c = c.unwrap();
                c.read_exact(&mut [0; 8]).unwrap();
                c.write_all(b"N").unwrap();
            }
        });
        assert!(answers(&at));
    }

    #[test]
    fn only_a_url_that_db_up_prints_is_elrios_own() {
        assert_eq!(own_port(crate::DEFAULT_DB), Some(5433));
        assert_eq!(own_port(&url(5500)), Some(5500));
        for other in [
            "postgres://elrio:elrio@db.example.com:5433/elrio",
            "postgres://elrio:secret@localhost:5433/elrio",
            "postgres://elrio:elrio@localhost:5433/elrio?sslmode=disable",
        ] {
            assert_eq!(own_port(other), None, "{other}");
        }
    }
}
