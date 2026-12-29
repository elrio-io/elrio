//! Distributed runs with real `elrio worker` processes. With `ELRIO_TEST_S3`,
//! each worker gets its own store root with blobs in S3: separate machines,
//! in effect.

#![allow(clippy::unwrap_used, clippy::expect_used)]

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
        let cas = std::env::var_os("ELRIO_TEST_S3").map(|_| {
            let base =
                std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
            format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate())
        });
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
