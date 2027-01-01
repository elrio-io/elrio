//! Distributed runs with real `elrio worker` processes. With `ELRIO_TEST_S3`,
//! each worker gets its own store root with blobs in S3: separate machines,
//! in effect.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use engine::queue::PgQueue;
use serde_json::{Value, json};

struct Cluster {
    dir: tempfile::TempDir,
    url: String,
    queue: String,
    cas: Option<String>,
    workers: Vec<Child>,
}

impl Cluster {
    fn new() -> Self {
        let url = testkit::fresh_db();
        let dir = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        for f in ["spec.json", "data/words.txt"] {
            std::fs::copy(fixture.join(f), dir.path().join(f)).unwrap();
        }
        // With ELRIO_TEST_S3 only.
        let cas = testkit::s3_base()
            .map(|base| format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate()));
        let cluster = Self {
            dir,
            url,
            queue: format!("cli-{}", ulid::Ulid::generate()),
            cas,
            workers: Vec::new(),
        };
        let out = cluster
            .cmd("store", &["pipelines", "new", "toy"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        cluster
    }

    fn cmd(&self, store: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.dir.path().join(store).to_str().unwrap(),
            "--db",
            &self.url,
            "--queue-name",
            &self.queue,
        ]);
        if let Some(cas) = &self.cas {
            c.args(["--cas", cas]);
        }
        c.args(args).current_dir(self.dir.path()).env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    /// Workers share the orchestrator's store root unless blobs live in S3.
    fn worker_store(&self, id: &str) -> String {
        if self.cas.is_some() {
            format!("worker-{id}")
        } else {
            "store".into()
        }
    }

    fn start_worker(&mut self, id: &str, extra: &[&str]) -> usize {
        let store = self.worker_store(id);
        // Long enough that a busy machine's heartbeats always keep it: a
        // test that kills a worker ends its lease itself.
        let mut args = vec!["worker", "--id", id, "--lease", "30"];
        args.extend_from_slice(extra);
        let child = self
            .cmd(&store, &args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.workers.push(child);
        self.workers.len() - 1
    }

    /// Holds `transform` open until `gate` opens, then runs it as before.
    fn hold_transform(&self, gate: &testkit::Gate) {
        let p = self.dir.path().join("spec.json");
        let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        v["steps"]["transform"]["command"] = json!({"script": format!(
            "toytool use --hold-until '{}' /dev/null && \
             toytool case --delay-ms {{params.delay_ms}} {{params.mode}} {{inputs.src}} {{outputs.out}}",
            gate.path()
        )});
        std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
    }

    fn run(&self) -> Value {
        let out = self
            .cmd("store", &["run", "spec.json", "--workers", "--json"])
            .output()
            .unwrap();
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn spawn_run(&self) -> Child {
        self.cmd("store", &["run", "spec.json", "--workers", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn cat(&self, digest: &Value) -> String {
        let out = self
            .cmd("store", &["cat", digest.as_str().unwrap()])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    async fn pg(&self) -> PgQueue {
        PgQueue::connect(&self.url, &self.queue).await.unwrap()
    }

    /// Waits until `step` of the latest run is claimed by `worker`; returns its attempt.
    async fn wait_claimed(&self, step: &str, worker: &str) -> core_types::ids::AttemptId {
        let q = self.pg().await;
        let log = engine::eventlog::EventLog::connect(&self.url)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(
                Instant::now() < deadline,
                "{step} never claimed by {worker}"
            );
            if let Some(run) = log.latest_run().await.unwrap()
                && let Some(att) = q.attempts_for(run, step).await.unwrap().first().copied()
                && let Some((state, _, Some(w))) = q.attempt_state(att).await.unwrap()
                && state == "claimed"
                && w == worker
            {
                return att;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        for w in &mut self.workers {
            let _ = w.kill();
            let _ = w.wait();
        }
    }
}

fn executed(r: &Value) -> Vec<String> {
    r["steps"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, s)| s["executed"] == json!(true))
        .map(|(n, _)| n.clone())
        .collect()
}

#[test]
fn two_worker_processes_serve_a_run() {
    let mut c = Cluster::new();
    c.start_worker("w1", &[]);
    c.start_worker("w2", &[]);
    let r = c.run();
    assert_eq!(r["status"], "succeeded", "{r}");
    assert_eq!(executed(&r), ["count", "repeat", "transform"]);
    assert_eq!(c.cat(&r["steps"]["count"]["outputs"]["out"]), "6 9 51\n");
    assert_eq!(
        executed(&c.run()),
        ["count", "repeat", "transform"],
        "a second run runs every step again"
    );
}

#[tokio::test]
async fn a_sigkilled_worker_is_replaced() {
    let mut c = Cluster::new();
    // `transform` runs until worker A is gone.
    let gate = testkit::Gate::new(c.dir.path());
    c.hold_transform(&gate);
    let a = c.start_worker("wa", &[]);
    let run = c.spawn_run();
    let attempt = c.wait_claimed("transform", "wa").await;
    c.workers[a].kill().unwrap(); // SIGKILL: no heartbeat, no completion
    c.workers[a].wait().unwrap();
    testkit::expire_lease(&c.url, &attempt.to_string());
    gate.open();

    c.start_worker("wb", &[]);
    let out = run.wait_with_output().unwrap();
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["status"], "succeeded", "{r}");
    let (state, claims, worker) = c.pg().await.attempt_state(attempt).await.unwrap().unwrap();
    assert_eq!(
        (state.as_str(), claims, worker.as_deref()),
        ("done", 2, Some("wb"))
    );
    assert_eq!(c.cat(&r["steps"]["count"]["outputs"]["out"]), "6 9 51\n");
}

#[tokio::test]
async fn sigterm_finishes_the_current_task_then_exits() {
    let mut c = Cluster::new();
    // `transform` is still running when the worker is told to stop.
    let gate = testkit::Gate::new(c.dir.path());
    c.hold_transform(&gate);
    let a = c.start_worker("wa", &[]);
    let run = c.spawn_run();
    let attempt = c.wait_claimed("transform", "wa").await;

    let pid = nix::unistd::Pid::from_raw(i32::try_from(c.workers[a].id()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    gate.open();
    let status = c.workers[a].wait().unwrap();
    assert!(status.success(), "worker exits cleanly after SIGTERM");
    let (state, claims, _) = c.pg().await.attempt_state(attempt).await.unwrap().unwrap();
    assert_eq!(
        (state.as_str(), claims),
        ("done", 1),
        "the running task was finished, not abandoned"
    );

    c.start_worker("wb", &[]); // picks up `count`, which wa never claimed
    let r: Value = serde_json::from_slice(&run.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(r["status"], "succeeded", "{r}");
}

/// Starts a run whose orchestrator is killed (SIGKILL) while a worker holds
/// `transform`, and makes its silence two minutes long. Returns its id.
async fn kill_an_orchestrator(c: &Cluster) -> String {
    testkit::long_running_pg();
    let mut run = c.spawn_run();
    c.wait_claimed("transform", "w1").await;
    run.kill().unwrap();
    run.wait().unwrap();
    let aged = testkit::sql(
        &c.url,
        "UPDATE elrio_runs SET last_seen = now() - interval '2 minutes' RETURNING run_id",
    );
    assert_eq!(aged.len(), 1);
    aged[0].clone()
}

fn said(out: &std::process::Output) -> String {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    text(&out.stdout) + &text(&out.stderr)
}

/// The run's status as `elrio status --json` has it, checked against a
/// history in which every step ended once.
fn finished_once(c: &Cluster, run: &str) {
    let out = c
        .cmd("store", &["status", "--run", run, "--json"])
        .output()
        .unwrap();
    let s: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(s["status"], "succeeded", "{s}");
    assert_eq!(s["taken_over"].as_array().unwrap().len(), 1, "{s}");
    let once = testkit::sql(
        &c.url,
        "SELECT payload->>'step' || ' ' || count(*) FROM elrio_events
         WHERE kind = 'outputs_committed' GROUP BY payload->>'step' ORDER BY 1",
    );
    assert_eq!(once, ["count 1", "repeat 1", "transform 1"]);
    let runs = testkit::sql(&c.url, "SELECT run_id FROM elrio_runs");
    assert_eq!(runs, [run], "no second run");
}

#[tokio::test]
async fn serve_takes_over_an_interrupted_run_on_its_queue() {
    let mut c = Cluster::new();
    c.start_worker("w1", &[]);
    let gate = testkit::Gate::new(c.dir.path());
    c.hold_transform(&gate);
    let run = kill_an_orchestrator(&c).await;
    gate.open();
    // The server machine is back.
    let args = [
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--allow-launch",
        "--launch-workers",
    ];
    let mut server = c.cmd("store", &args);
    let server = server.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    c.workers.push(server.unwrap());
    let deadline = Instant::now() + Duration::from_secs(90);
    let ended = "SELECT payload->>'status' FROM elrio_events WHERE kind = 'run_finished'";
    while testkit::sql(&c.url, ended) != ["succeeded"] {
        assert!(Instant::now() < deadline, "nobody carried the run on");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    finished_once(&c, &run);
}

#[tokio::test]
async fn status_and_watch_say_interrupted_until_a_person_takes_the_run_over() {
    let mut c = Cluster::new();
    c.start_worker("w1", &[]);
    let gate = testkit::Gate::new(c.dir.path());
    c.hold_transform(&gate);
    let run = kill_an_orchestrator(&c).await;
    let status = said(&c.cmd("store", &["status", "--run", &run]).output().unwrap());
    assert!(
        status.contains("  interrupted: its orchestrator on "),
        "{status}"
    );
    assert!(
        status.contains("was last seen 2m ago; waiting 57m more"),
        "{status}"
    );
    assert!(status.contains("`elrio runs take-over TOY-D"), "{status}");
    let listed = said(&c.cmd("store", &["runs"]).output().unwrap());
    assert!(listed.contains("interrupted"), "{listed}");

    let mut watch = c.cmd("store", &["watch", &run]);
    let mut watch = watch.stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
    let mut until = |what: &str| {
        let found = lines.find(|l| l.as_ref().unwrap().starts_with(what));
        assert!(found.is_some(), "watch never said {what}");
    };
    until("interrupted: its orchestrator went silent");
    let taker = ["runs", "take-over", &run, "--json"];
    let taker = c.cmd("store", &taker).stdout(Stdio::piped()).spawn();
    until("running again");
    // Someone else who tries now is told why not.
    let second = c.cmd("store", &["runs", "take-over", &run]).output();
    let second = second.unwrap();
    assert_eq!(second.status.code(), Some(2), "{}", said(&second));
    assert!(said(&second).contains("still has an orchestrator"));
    gate.open();
    until("Succeeded");
    assert!(watch.wait().unwrap().success());
    let out = taker.unwrap().wait_with_output().unwrap();
    assert!(out.status.success());
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&r["run_id"], &r["status"]),
        (&json!(run), &json!("succeeded"))
    );
    assert_eq!(executed(&r), ["count", "repeat", "transform"]);
    assert_eq!(c.cat(&r["steps"]["count"]["outputs"]["out"]), "6 9 51\n");
    finished_once(&c, &run);
}

#[test]
fn idle_workers_exit_on_their_own() {
    let mut c = Cluster::new();
    let w = c.start_worker("idle", &["--idle-exit", "1"]);
    let started = Instant::now();
    let status = c.workers[w].wait().unwrap();
    assert!(status.success());
    // Generous, since it includes starting the process on a busy machine:
    // it proves the worker leaves by itself rather than running forever.
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "took {:?}",
        started.elapsed()
    );
}
