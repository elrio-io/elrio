//! elrio carries on when its database restarts (ARCHITECTURE.md §10): the
//! web server, runs and workers, as real processes. The database is reached
//! through a relay that goes down on cue; one test restarts a real one, with
//! `ELRIO_TEST_DOCKER`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use testkit::Gate;
use testkit::outage::{OwnPostgres, Relay};

/// A toy pipeline whose `transform` waits for `gate`, with one database.
struct Sandbox {
    dir: tempfile::TempDir,
    /// The database itself, always up.
    direct: String,
    queue: String,
    gate: Gate,
}

/// A process, killed when dropped, with what it printed.
struct Running {
    child: Child,
    out: PathBuf,
    err: PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    fn said(&self) -> String {
        std::fs::read_to_string(&self.err).unwrap()
    }

    /// Waits until its messages contain `text`.
    fn wait_to_say(&self, text: &str) {
        wait_for(text, Duration::from_secs(30), || self.said().contains(text));
    }

    fn wait(&mut self, limit: Duration) -> ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "still going after {limit:?}; it said: {}",
                self.said()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The run's report, once it ends.
    fn report(&mut self) -> Value {
        self.wait(Duration::from_secs(60));
        serde_json::from_slice(&std::fs::read(&self.out).unwrap())
            .unwrap_or_else(|_| panic!("no report; it said: {}", self.said()))
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "waited {limit:?} for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Sandbox {
    fn new() -> Self {
        Self::on(testkit::fresh_db())
    }

    fn on(direct: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::copy(
            fixture.join("data/words.txt"),
            dir.path().join("data/words.txt"),
        )
        .unwrap();
        let gate = Gate::new(dir.path());
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(fixture.join("spec.json")).unwrap()).unwrap();
        spec["steps"]["transform"]["command"] = json!({"script": format!(
            "toytool use --hold-until '{}' /dev/null && \
             toytool case --delay-ms {{params.delay_ms}} {{params.mode}} {{inputs.src}} {{outputs.out}}",
            gate.path()
        )});
        std::fs::write(
            dir.path().join("spec.json"),
            serde_json::to_vec(&spec).unwrap(),
        )
        .unwrap();
        let sb = Self {
            dir,
            direct,
            queue: format!("restart-{}", ulid::Ulid::generate()),
            gate,
        };
        let mut new = sb.start(&sb.direct, "new", &["pipelines", "new", "toy"]);
        assert!(
            new.wait(Duration::from_secs(60)).success(),
            "{}",
            new.said()
        );
        sb
    }

    /// Starts `elrio` with the database at `db`.
    fn start(&self, db: &str, name: &str, args: &[&str]) -> Running {
        let (out, err) = (
            self.dir.path().join(format!("{name}.out")),
            self.dir.path().join(format!("{name}.err")),
        );
        let child = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--store", self.dir.path().join("store").to_str().unwrap()])
            .args(["--db", db, "--queue-name", &self.queue])
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("ELRIO_LOG")
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .stdout(std::fs::File::create(&out).unwrap())
            .stderr(std::fs::File::create(&err).unwrap())
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        Running { child, out, err }
    }

    fn sql(&self, statement: &str) -> Vec<String> {
        testkit::sql(&self.direct, statement)
    }

    /// Waits until `transform` has started and waits at the gate.
    fn wait_for_transform(&self) {
        wait_for("transform to start", Duration::from_secs(30), || {
            self.has_happened("task_started", "transform")
        });
    }

    fn has_happened(&self, kind: &str, step: &str) -> bool {
        self.count(&format!(
            "kind = '{kind}' AND payload::text LIKE '%\"{step}\"%'"
        )) > 0
    }

    fn count(&self, which: &str) -> usize {
        self.sql(&format!("SELECT count(*) FROM elrio_events WHERE {which}"))[0]
            .parse()
            .unwrap()
    }

    /// The run ended well, and nothing in its history is there twice.
    fn assert_recorded_once(&self) {
        assert_eq!(self.count("kind = 'run_finished'"), 1);
        assert_eq!(self.count("kind = 'outputs_committed'"), 3);
        assert_eq!(self.count("kind = 'task_started'"), 3, "no step ran twice");
        assert_eq!(
            self.count("kind IN ('run_lost', 'task_failed', 'task_cancelled')"),
            0
        );
    }
}

/// The step finishes while the database is away, so its result has to wait.
fn finish_a_step_while_down(sb: &Sandbox, relay: &Relay) {
    relay.down();
    std::thread::sleep(Duration::from_secs(1));
    sb.gate.open();
    std::thread::sleep(Duration::from_secs(2));
    relay.up();
}

#[test]
fn a_run_carries_on_after_a_database_restart() {
    let sb = Sandbox::new();
    let relay = Relay::new(&sb.direct);
    let mut run = sb.start(relay.url(), "run", &["--json", "run", "spec.json"]);
    sb.wait_for_transform();
    finish_a_step_while_down(&sb, &relay);
    assert_eq!(run.report()["status"], "succeeded", "{}", run.said());
    sb.assert_recorded_once();
    assert!(
        run.said().contains("lost the connection to the database"),
        "it says what happened: {:?}",
        run.said()
    );
}

#[test]
fn a_run_on_workers_carries_on_after_a_database_restart() {
    let sb = Sandbox::new();
    let relay = Relay::new(&sb.direct);
    let mut worker = sb.start(relay.url(), "worker", &["worker", "--id", "w"]);
    let args = ["--json", "run", "spec.json", "--workers"];
    let mut run = sb.start(relay.url(), "run", &args);
    sb.wait_for_transform();
    wait_for("the worker to take it", Duration::from_secs(30), || {
        sb.sql("SELECT 1 FROM elrio_tasks WHERE step = 'transform' AND state = 'claimed'")
            .len()
            == 1
    });
    finish_a_step_while_down(&sb, &relay);
    assert_eq!(run.report()["status"], "succeeded", "{}", run.said());
    sb.assert_recorded_once();
    assert!(worker.is_running(), "it said: {}", worker.said());
    assert_eq!(
        sb.sql("SELECT max(claims) FROM elrio_tasks"),
        ["1"],
        "no job was handed out twice"
    );
}

#[test]
fn an_idle_worker_leaves_while_the_database_is_away() {
    let sb = Sandbox::new();
    let relay = Relay::new(&sb.direct);
    let args = ["worker", "--id", "w", "--idle-exit", "3"];
    let mut worker = sb.start(relay.url(), "worker", &args);
    worker.wait_to_say("serving queue");
    relay.down();
    let status = worker.wait(Duration::from_secs(40));
    assert!(status.success(), "{}", worker.said());
}

/// Asks a run that has lost its database to stop; it must end within the
/// 10 seconds the docs promise, and a moment.
fn stop_while_down(workers: bool) {
    let sb = Sandbox::new();
    let relay = Relay::new(&sb.direct);
    let _worker = workers.then(|| sb.start(relay.url(), "worker", &["worker", "--id", "w"]));
    let mut args = vec!["run", "spec.json"];
    if workers {
        args.push("--workers");
    }
    let mut run = sb.start(relay.url(), "run", &args);
    sb.wait_for_transform();
    relay.down();
    std::thread::sleep(Duration::from_secs(1));
    let pid = nix::unistd::Pid::from_raw(i32::try_from(run.child.id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGINT).unwrap();
    let status = run.wait(Duration::from_secs(14));
    assert_eq!(status.code(), Some(2), "{}", run.said());
    assert!(
        run.said().contains("cannot reach the database"),
        "{}",
        run.said()
    );
}

#[test]
fn stopping_a_run_while_the_database_is_away_ends_it() {
    stop_while_down(false);
}

#[test]
fn stopping_a_run_on_workers_while_the_database_is_away_ends_it() {
    stop_while_down(true);
}

fn get(addr: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
    (status, raw)
}

/// Starts `elrio serve` and returns its address.
fn serve(sb: &Sandbox, db: &str) -> (Running, String) {
    let server = sb.start(db, "serve", &["serve", "--listen", "127.0.0.1:0"]);
    server.wait_to_say("listening on http://");
    let said = server.said();
    let addr = said.split("listening on http://").nth(1).unwrap();
    let addr = addr.split_whitespace().next().unwrap().to_owned();
    (server, addr)
}

#[test]
fn the_web_server_carries_on_after_a_database_restart() {
    let sb = Sandbox::new();
    let relay = Relay::new(&sb.direct);
    let (_server, addr) = serve(&sb, relay.url());
    assert_eq!(get(&addr, "/api/v1/runs").0, 200);

    // A page asked for during a short restart waits for it.
    relay.down();
    std::thread::scope(|s| {
        let page = s.spawn(|| get(&addr, "/api/v1/runs"));
        std::thread::sleep(Duration::from_secs(2));
        relay.up();
        let (status, body) = page.join().unwrap();
        assert_eq!(status, 200, "{body}");
    });

    // In a longer one it says what is wrong, and then works again.
    relay.down();
    let (status, body) = get(&addr, "/api/v1/runs");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("cannot reach the database"), "{body}");
    relay.up();
    let (status, body) = get(&addr, "/api/v1/runs");
    assert_eq!(status, 200, "{body}");
}

#[test]
fn everything_carries_on_when_a_real_database_restarts() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        eprintln!("skipped: set ELRIO_TEST_DOCKER=1");
        return;
    }
    let pg = OwnPostgres::new();
    let sb = Sandbox::on(pg.url());
    let (_server, addr) = serve(&sb, &pg.url());
    let mut worker = sb.start(&pg.url(), "worker", &["worker", "--id", "w"]);
    let args = ["--json", "run", "spec.json", "--workers"];
    let mut run = sb.start(&pg.url(), "run", &args);
    sb.wait_for_transform();
    pg.restart();
    sb.gate.open();
    assert_eq!(run.report()["status"], "succeeded", "{}", run.said());
    sb.assert_recorded_once();
    assert!(worker.is_running(), "it said: {}", worker.said());
    let (status, body) = get(&addr, "/api/v1/runs");
    assert_eq!(status, 200, "{body}");
}

/// The machine is gone, so it doesn't even close the connection.
#[test]
#[cfg(target_os = "linux")] // Docker's own addresses are not reachable on macOS
fn a_page_says_so_soon_when_the_database_vanishes_without_a_word() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        eprintln!("skipped: set ELRIO_TEST_DOCKER=1");
        return;
    }
    let pg = OwnPostgres::new();
    let sb = Sandbox::on(pg.url_without_proxy());
    let (_server, addr) = serve(&sb, &sb.direct);
    assert_eq!(get(&addr, "/api/v1/runs").0, 200);
    pg.vanish();
    let asked = Instant::now();
    let (status, body) = get(&addr, "/api/v1/runs");
    assert_eq!(status, 503, "{body}");
    assert!(
        asked.elapsed() < Duration::from_secs(15),
        "it took {:?}",
        asked.elapsed()
    );
}
