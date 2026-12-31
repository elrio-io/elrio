//! elrio starts its own database the first time a command needs one, and says
//! plainly what is wrong when Docker can't (ARCHITECTURE.md §14.3). A stand-in `docker` keeps these quick; the last test uses the
//! real one, with `ELRIO_TEST_DOCKER`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// A folder with a stand-in `docker` that logs what it is asked.
struct Laptop {
    dir: tempfile::TempDir,
    port: u16,
}

impl Laptop {
    /// `docker` is the body of a `case "$*" in` of the stand-in, where PORT
    /// is this laptop's port.
    fn new(docker: &str) -> Self {
        let laptop = Self::without_docker();
        let docker = docker.replace("PORT", &laptop.port.to_string());
        let path = laptop.dir.path().join("bin/docker");
        let log = laptop.log_path();
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in\n{docker}\n\
                 *) echo \"the stand-in docker cannot $*\" >&2; exit 1 ;;\nesac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // macOS checks a program the first time it runs, which on a busy
        // machine takes longer than elrio waits for Docker (2026-12-22).
        for program in [path.as_path(), Path::new(env!("CARGO_BIN_EXE_elrio"))] {
            // Another test that starts a program just now may hold the new
            // file open for a moment, and Linux runs no file that is open
            // for writing.
            while let Err(e) = Command::new(program).arg("--version").output() {
                assert_eq!(e.kind(), std::io::ErrorKind::ExecutableFileBusy, "{e}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        std::fs::remove_file(laptop.log_path()).unwrap();
        laptop
    }

    fn without_docker() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        // A port nothing listens on, once this listener is dropped.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self { dir, port }
    }

    fn log_path(&self) -> PathBuf {
        self.dir.path().join("docker.log")
    }

    fn asked(&self) -> String {
        std::fs::read_to_string(self.log_path()).unwrap_or_default()
    }

    fn url(&self) -> String {
        format!("postgres://elrio:elrio@localhost:{}/elrio", self.port)
    }

    fn elrio(&self, db: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--db", db])
            .args(args)
            .current_dir(self.dir.path())
            .env(
                "PATH",
                // Nothing else, so that a real docker is never found.
                self.dir.path().join("bin"),
            )
            .env("HOME", self.dir.path())
            .env_remove("ELRIO_DB_CONTAINER")
            .output()
            .unwrap()
    }
}

/// Where Docker keeps which Docker to talk to, whatever `HOME` says.
fn docker_config() -> PathBuf {
    std::env::var_os("DOCKER_CONFIG").map_or_else(
        || std::env::home_dir().unwrap().join(".docker"),
        PathBuf::from,
    )
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn the_first_command_starts_a_database_when_none_is_running() {
    let laptop = Laptop::new(
        r#"version*) echo 27.0 ;;
"inspect"*) echo "No such object: elrio-db" >&2; exit 1 ;;
"image inspect"*) echo "No such image" >&2; exit 1 ;;
"run -d"*) echo abc ;;
"exec"*) ;;
"port"*) echo "0.0.0.0:PORT" ;;"#,
    );
    // Docker opens the port only some time after Postgres says it is ready.
    let (port, log) = (laptop.port, laptop.log_path());
    std::thread::spawn(move || {
        while !std::fs::read_to_string(&log).is_ok_and(|l| l.contains("port elrio-db")) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(500));
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        // The wait's connection, answered as Postgres does, then the
        // database client's.
        let (mut waiting, _) = listener.accept().unwrap();
        waiting.read_exact(&mut [0; 8]).unwrap();
        waiting.write_all(b"N").unwrap();
        drop(listener.accept().unwrap());
    });
    let out = laptop.elrio(&laptop.url(), &["runs"]);
    let asked = laptop.asked();
    assert!(
        !stderr(&out).contains("Connection refused"),
        "it waits for the port: {}",
        stderr(&out)
    );
    assert!(
        asked.contains(&format!(
            "run -d --name elrio-db -p 127.0.0.1:{}:5432",
            laptop.port
        )),
        "{asked}\n{}",
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("Starting elrio's database in Docker"),
        "{}",
        stderr(&out)
    );
    assert!(out.stdout.is_empty(), "nothing extra for a program to read");
}

#[test]
fn a_database_elsewhere_is_never_started() {
    let laptop = Laptop::new("version*) echo 27.0 ;;");
    for db in [
        format!("postgres://ada:secret@localhost:{}/elrio", laptop.port),
        format!("{}?sslmode=disable", laptop.url()),
    ] {
        let out = laptop.elrio(&db, &["--runtime", "none", "runs"]);
        assert!(!out.status.success());
        assert_eq!(
            laptop.asked(),
            "",
            "{db}: Docker was not asked for anything"
        );
    }
}

#[test]
fn a_command_that_needs_no_database_starts_none() {
    let laptop = Laptop::new("version*) echo 27.0 ;;");
    laptop.elrio(&laptop.url(), &["schema", "--out", "schema"]);
    assert_eq!(laptop.asked(), "");
}

/// Two first commands at once: the one that loses the race waits for the
/// other's database, and must not remove its container.
#[test]
fn a_database_another_command_is_starting_is_left_alone() {
    let laptop = Laptop::new(
        r#"version*) echo 27.0 ;;
"inspect"*) echo "No such object: elrio-db" >&2; exit 1 ;;
"image inspect"*) ;;
"run -d"*) echo 'Conflict. The container name "/elrio-db" is already in use by container "abc".' >&2; exit 125 ;;
"start"*) ;;
"exec"*) ;;
"port"*) echo "0.0.0.0:1" ;;
"rm"*) ;;"#,
    );
    laptop.elrio(&laptop.url(), &["runs"]);
    let asked = laptop.asked();
    assert!(asked.contains("exec elrio-db"), "it waits: {asked}");
    assert!(!asked.contains("rm -f"), "{asked}");
}

#[test]
fn without_docker_the_first_command_says_how_to_get_it() {
    let laptop = Laptop::without_docker();
    let out = laptop.elrio(&laptop.url(), &["runs"]);
    assert_eq!(out.status.code(), Some(2));
    let said = stderr(&out);
    assert!(said.contains("Docker isn't installed"), "{said}");
    assert!(said.contains("https://docs.docker.com/get-started/get-docker/"));
}

#[test]
fn when_docker_is_not_running_the_first_command_says_to_start_it() {
    let laptop = Laptop::new("version*) echo 'Cannot connect to the Docker daemon' >&2; exit 1 ;;");
    let out = laptop.elrio(&laptop.url(), &["runs"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("Docker is installed but isn't running"),
        "{}",
        stderr(&out)
    );
}

/// Docker Desktop can hang: its command then answers nothing for 30 seconds
/// or more (seen 2026-12-22).
#[test]
fn when_docker_hangs_elrio_soon_says_to_restart_it() {
    let laptop = Laptop::new("version*) exec /bin/sleep 300 ;;");
    let started = Instant::now();
    let out = laptop.elrio(&laptop.url(), &["runs"]);
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("Docker isn't answering"),
        "{}",
        stderr(&out)
    );

    // With a database, a command still works, and says what it can't do.
    let started = Instant::now();
    let out = laptop.elrio(&testkit::fresh_db(), &["runs"]);
    assert!(started.elapsed() < Duration::from_secs(60));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("Docker isn't answering"),
        "{}",
        stderr(&out)
    );
}

/// The whole first use, with the real Docker and a container of its own.
#[test]
fn a_fresh_laptop_goes_from_nothing_to_a_working_database() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        eprintln!("skipped: set ELRIO_TEST_DOCKER=1");
        return;
    }
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            for args in [["rm", "-f"], ["volume", "rm"]] {
                let _ = Command::new("docker").args(args).arg(&self.0).output();
            }
        }
    }
    let laptop = Laptop::without_docker();
    let name = Remove(format!("elrio-test-{}", ulid::Ulid::generate()).to_lowercase());
    let elrio = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--db", &laptop.url()])
            .args(args)
            .current_dir(laptop.dir.path())
            .env("HOME", laptop.dir.path())
            .env("DOCKER_CONFIG", docker_config())
            .env("ELRIO_DB_CONTAINER", &name.0)
            .output()
            .unwrap()
    };
    let out = elrio(&["runs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    // Stopped, as after restarting the laptop: the next command starts it.
    assert!(elrio(&["db", "down"]).status.success());
    let out = elrio(&["runs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    // As an elrio from before numbered migrations left it: elrio's own
    // database is updated without being asked.
    testkit::sql(
        &laptop.url(),
        "DROP TABLE elrio_schema_changes, elrio_version_images",
    );
    let out = elrio(&["runs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = elrio(&["db", "migrate"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "already up to date"
    );
}
