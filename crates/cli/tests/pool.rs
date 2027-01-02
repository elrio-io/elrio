//! The worker pool, `elrio pool`, as real processes against a stand-in for
//! EC2 that answers in EC2's own XML.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use engine::queue::PgQueue;
use serde_json::{Value, json};

#[derive(Clone)]
struct Machine {
    id: String,
    launched: SystemTime,
    tags: BTreeMap<String, String>,
    /// AWS takes a moment to list a machine.
    listed: Instant,
    running: bool,
}

#[derive(Default)]
struct Account {
    machines: Vec<Machine>,
    /// Each call's `Authorization` header and parameters.
    calls: Vec<(String, BTreeMap<String, String>)>,
    /// Answer this many calls with 503 first.
    busy: u32,
    listed_after: Duration,
    /// Go on listing machines that were ended, as AWS may for a moment.
    lists_ended: bool,
    /// A type of machine of which AWS has none to spare.
    has_no: Option<&'static str>,
}

/// A stand-in for EC2.
struct Ec2 {
    url: String,
    account: Arc<Mutex<Account>>,
}

fn at(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let t = aws_sdk_ssm::primitives::DateTime::from_secs(i64::try_from(secs).unwrap());
    t.to_string().replace('Z', ".000Z")
}

fn answer(a: &mut Account, auth: String, p: BTreeMap<String, String>) -> (u16, String) {
    let action = p["Action"].clone();
    a.calls.push((auth, p.clone()));
    if a.busy > 0 {
        a.busy -= 1;
        return (503, "<html>busy</html>".into());
    }
    let xml = match action.as_str() {
        "DescribeInstances" => {
            let pool = &p["Filter.1.Value.1"];
            let items: String = a
                .machines
                .iter()
                .filter(|m| (m.running || a.lists_ended) && m.listed <= Instant::now() && m.tags["elrio-pool"] == *pool)
                .map(|m| {
                    let tags: String = m
                        .tags
                        .iter()
                        .map(|(k, v)| format!("<item><key>{k}</key><value>{v}</value></item>"))
                        .collect();
                    format!(
                        "<item><reservationId>r-1</reservationId><groupSet/><instancesSet><item>\
                         <instanceId>{}</instanceId><instanceState><code>16</code><name>running</name></instanceState>\
                         <launchTime>{}</launchTime><tagSet>{tags}</tagSet></item></instancesSet></item>",
                        m.id,
                        at(m.launched)
                    )
                })
                .collect();
            format!("<reservationSet>{items}</reservationSet>")
        }
        "CreateFleet" if a.has_no.is_some_and(|t| p["LaunchTemplateConfigs.1.Overrides.1.InstanceType"] == t) => {
            "<fleetId>fleet-1</fleetId><errorSet><item><errorCode>InsufficientInstanceCapacity</errorCode>\
             <errorMessage>none</errorMessage></item></errorSet><fleetInstanceSet/>".to_owned()
        }
        "CreateFleet" => {
            let n: usize = p["TargetCapacitySpecification.TotalTargetCapacity"]
                .parse()
                .unwrap();
            let tag = |i: usize| {
                let key = p.get(&format!("TagSpecification.1.Tag.{i}.Key"))?;
                Some((
                    key.clone(),
                    p[&format!("TagSpecification.1.Tag.{i}.Value")].clone(),
                ))
            };
            let tags: BTreeMap<_, _> = (1..).map_while(tag).collect();
            let mut items = String::new();
            for _ in 0..n {
                let id = format!("i-{}", a.machines.len());
                items += &format!("<item>{id}</item>");
                a.machines.push(Machine {
                    id,
                    launched: SystemTime::now(),
                    tags: tags.clone(),
                    listed: Instant::now() + a.listed_after,
                    running: true,
                });
            }
            format!(
                "<fleetId>fleet-1</fleetId><errorSet/><fleetInstanceSet><item><instanceIds>{items}</instanceIds>\
                 <instanceType>m6i.2xlarge</instanceType><lifecycle>spot</lifecycle></item></fleetInstanceSet>"
            )
        }
        "TerminateInstances" => {
            for (k, id) in &p {
                if k.starts_with("InstanceId.") {
                    let found = a.machines.iter_mut().find(|m| m.id == *id);
                    found.expect("a machine it launched").running = false;
                }
            }
            "<instancesSet/>".to_owned()
        }
        other => panic!("unexpected call {other}"),
    };
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<{action}Response \
         xmlns=\"http://ec2.amazonaws.com/doc/2016-11-15/\"><requestId>1</requestId>{xml}</{action}Response>"
    );
    (200, xml)
}

impl Ec2 {
    fn start() -> Self {
        let account = Arc::new(Mutex::new(Account::default()));
        let shared = account.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap()).unwrap();
                let post = axum::routing::post(
                    move |headers: axum::http::HeaderMap,
                          axum::Form(p): axum::Form<BTreeMap<String, String>>| {
                        let shared = shared.clone();
                        async move {
                            let auth = headers["authorization"].to_str().unwrap().to_owned();
                            let (status, xml) = answer(&mut shared.lock().unwrap(), auth, p);
                            (axum::http::StatusCode::from_u16(status).unwrap(), xml)
                        }
                    },
                );
                let app = axum::Router::new().route("/", post);
                axum::serve(listener, app).await.unwrap();
            });
        });
        Self {
            url: format!("http://{}", rx.recv().unwrap()),
            account,
        }
    }

    fn running(&self) -> Vec<String> {
        let a = self.account.lock().unwrap();
        let running = a.machines.iter().filter(|m| m.running);
        running.map(|m| m.id.clone()).collect()
    }

    /// Makes a machine older by this many minutes.
    fn age(&self, id: &str, minutes: u64) {
        let mut a = self.account.lock().unwrap();
        let m = a.machines.iter_mut().find(|m| m.id == id).unwrap();
        m.launched -= Duration::from_secs(minutes * 60);
    }

    fn calls(&self, action: &str) -> Vec<BTreeMap<String, String>> {
        let a = self.account.lock().unwrap();
        let calls = a.calls.iter().filter(|(_, p)| p["Action"] == action);
        calls.map(|(_, p)| p.clone()).collect()
    }
}

/// The server machine of an install.
struct Install {
    dir: tempfile::TempDir,
    db: String,
    ec2: Ec2,
}

impl Install {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // As lib/elrio-stack.ts writes it.
        let pool = json!({
            "pool": "elrio", "region": "eu-west-1", "launch_template_id": "lt-123",
            "subnets": ["subnet-a", "subnet-b"], "largest_worker_gb": 128,
            "sizes": [
                { "memory_gb": 32, "cpus": 8, "steps_memory_mb": 29000, "machine_types": ["m6i.2xlarge", "m6a.2xlarge"] },
                { "memory_gb": 64, "cpus": 8, "steps_memory_mb": 58000, "machine_types": ["r6i.2xlarge"] },
                { "memory_gb": 128, "cpus": 16, "steps_memory_mb": 116000, "machine_types": ["r6i.4xlarge"] },
                { "memory_gb": 256, "cpus": 32, "steps_memory_mb": 232000, "machine_types": ["r6i.8xlarge"] },
            ],
            "max_age_hours": 24, "max_busy_hours": 72, "max_workers": 4,
            // The tests' database may only just have started.
            "database_settled_seconds": 0,
        });
        std::fs::write(dir.path().join("pool.json"), pool.to_string()).unwrap();
        Self {
            dir,
            db: testkit::fresh_db(),
            ec2: Ec2::start(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(args)
            .current_dir(self.dir.path())
            .env("ELRIO_STORE", self.path("store"))
            .env("ELRIO_DB", &self.db)
            .env("ELRIO_POOL_CONFIG", self.path("pool.json"))
            .env("ELRIO_RUN_DIR", self.path("run"))
            .env("AWS_ENDPOINT_URL_EC2", &self.ec2.url)
            .env("AWS_ACCESS_KEY_ID", "test")
            .env("AWS_SECRET_ACCESS_KEY", "test");
        c
    }

    /// The scale hook, as a run calls it.
    fn hook(&self, cpus: u32) -> Command {
        let mut c = self.cmd(&["pool", "scale"]);
        c.env("ELRIO_OUTSTANDING_CPUS", cpus.to_string())
            .env("ELRIO_VERSION", "0.1.12");
        c
    }

    /// Runs the hook and returns what the run's page then says.
    fn scale(&self, cpus: u32) -> Value {
        self.scale_for("0.1.12", cpus)
    }

    fn scale_for(&self, version: &str, cpus: u32) -> Value {
        ok(&self
            .hook(cpus)
            .env("ELRIO_VERSION", version)
            .output()
            .unwrap());
        self.status(version)
    }

    fn status(&self, version: &str) -> Value {
        let said = self.path(&format!("run/pool-status-{version}.json"));
        let said = std::fs::read(said).unwrap();
        serde_json::from_slice::<Value>(&said).unwrap()["problem"].clone()
    }

    /// The machine never has elrio, and is ended for it.
    fn fails(&self, id: &str, cpus: u32) -> Value {
        self.ec2.age(id, 25);
        self.scale(cpus);
        self.wait(3);
        let said = self.scale(cpus);
        assert!(!self.ec2.running().contains(&id.to_owned()));
        said
    }

    /// Lets this many minutes pass for the machines the pool has missed.
    fn wait(&self, minutes: i64) {
        self.passes("missing", minutes);
    }

    fn passes(&self, of: &str, minutes: i64) {
        let path = self.path("run/pool-starts.json");
        let mut starts: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for since in starts[of].as_object_mut().unwrap().values_mut() {
            *since = json!(since.as_i64().unwrap() - minutes * 60);
        }
        std::fs::write(path, starts.to_string()).unwrap();
    }
}

async fn a_run_starts(db: &str) {
    let log = engine::eventlog::EventLog::connect(db).await.unwrap();
    let started = core_types::event::Event::RunStarted {
        plan_hash: core_types::Digest::of_blob(b"plan"),
        engine_version: "0.1.12".into(),
        executor: "process".into(),
        bindings: BTreeMap::default(),
        reuse: None,
        pipeline: None,
        samplesheets: BTreeMap::default(),
        started_by: None,
        approved_by: None,
        pipeline_version: None,
        results: Default::default(),
        settings: Default::default(),
        left_out: Default::default(),
    };
    let run = core_types::ids::RunId::new();
    log.append(run, started).await.unwrap();
}

fn ok(out: &Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn elrio_starts_the_workers_that_the_steps_need_and_ends_them() {
    let on = Install::new();
    assert_eq!(on.scale(9), Value::Null);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
    let asked = on.ec2.calls("CreateFleet");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["Type"], "instant");
    assert_eq!(
        asked[0]["TargetCapacitySpecification.DefaultTargetCapacityType"],
        "spot"
    );
    let auth = on.ec2.account.lock().unwrap().calls[0].0.clone();
    assert!(auth.starts_with("AWS4-HMAC-SHA256 "), "signed: {auth}");
    assert!(auth.contains("/eu-west-1/ec2/aws4_request"), "{auth}");
    // They are enough, and the limit is 4.
    on.scale(16);
    assert_eq!(on.ec2.running().len(), 2);
    on.scale(800);
    assert_eq!(on.ec2.running().len(), 4);
    let list = ok(&on.cmd(&["pool", "list"]).output().unwrap());
    assert_eq!(list.lines().count(), 4, "{list}");
    assert!(list.contains(" 0.1.12"), "{list}");
    // One that is a day old ends whatever the database says of it.
    on.ec2.age("i-0", 26 * 60);
    ok(&on.cmd(&["pool", "sweep"]).output().unwrap());
    assert_eq!(on.ec2.running(), ["i-1", "i-2", "i-3"]);
    ok(&on.cmd(&["pool", "set", "0"]).output().unwrap());
    assert!(on.ec2.running().is_empty());
}

#[test]
fn runs_that_ask_at_once_do_not_each_launch_what_all_need() {
    let on = Install::new();
    on.ec2.account.lock().unwrap().listed_after = Duration::from_millis(500);
    let runs: Vec<_> = (0..3).map(|_| on.hook(24).spawn().unwrap()).collect();
    for mut run in runs {
        assert!(run.wait().unwrap().success());
    }
    assert_eq!(on.ec2.running().len(), 3);
}

#[test]
fn a_launch_that_aws_does_not_answer_is_asked_again_as_the_same_one() {
    let on = Install::new();
    // So that AWS launches once, even if it had taken the first.
    ok(&on.cmd(&["pool", "list"]).output().unwrap());
    let account = on.ec2.account.clone();
    let busy = std::thread::spawn(move || {
        // The hook lists the machines first.
        let until = Instant::now() + Duration::from_secs(60);
        while Instant::now() < until {
            let mut a = account.lock().unwrap();
            if a.calls.len() >= 2 {
                a.busy = 1;
                return;
            }
            drop(a);
            std::thread::sleep(Duration::from_micros(100));
        }
    });
    assert_eq!(on.scale(8), Value::Null);
    busy.join().unwrap();
    assert_eq!(on.ec2.running(), ["i-0"]);
    let tokens: std::collections::BTreeSet<String> = on
        .ec2
        .calls("CreateFleet")
        .iter()
        .map(|p| p["ClientToken"].clone())
        .collect();
    assert_eq!(tokens.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_on_which_elrio_never_runs_is_ended_and_replaced_once() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(16);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
    // elrio runs on one of them, and nothing on the other.
    queue.touch_worker("i-0").await.unwrap();
    on.ec2.age("i-0", 25);
    on.ec2.age("i-1", 25);
    assert_eq!(on.scale(16), Value::Null);
    on.wait(3);
    let said = on.scale(16);
    assert_eq!(on.ec2.running(), ["i-0", "i-2"]);
    let said = said.as_str().unwrap();
    assert!(said.contains("(i-1)") && said.contains("once"), "{said}");

    // Nor on the one in its place: no more are started for nothing.
    on.ec2.age("i-2", 25);
    on.scale(16);
    on.wait(3);
    let said = on.scale(16);
    assert_eq!(on.ec2.running(), ["i-0"]);
    let said = said.as_str().unwrap();
    assert!(said.contains("(i-1, i-2)"), "{said}");
    assert!(said.contains("only one an hour"), "{said}");
    on.scale(32);
    assert_eq!(on.ec2.running(), ["i-0"]);

    // A run started since is worth another try.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    a_run_starts(&on.db).await;
    assert_eq!(on.scale(16), Value::Null);
    assert_eq!(on.ec2.running(), ["i-0", "i-3"]);
}

#[test]
fn no_machine_is_ended_for_want_of_elrio_while_the_database_is_away() {
    let on = Install::new();
    on.scale(8);
    on.ec2.age("i-0", 60);
    on.scale(8);
    on.wait(10);
    // Its worker cannot reach the database either.
    let mut hook = on.hook(8);
    ok(&hook
        .env("ELRIO_DB", "postgres://elrio:elrio@127.0.0.1:1/elrio")
        .output()
        .unwrap());
    assert_eq!(on.ec2.running(), ["i-0"]);
    // Nor as soon as it is back, before the worker has said that it is there.
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
}

#[test]
fn elrio_serve_ends_a_machine_that_never_started_working_when_no_run_is_left() {
    let on = Install::new();
    on.scale(8);
    on.ec2.age("i-0", 25);
    on.scale(8);
    on.wait(3);
    let mut serve = on
        .cmd(&["serve", "--listen", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while !on.ec2.running().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    serve.kill().unwrap();
    serve.wait().unwrap();
    assert!(on.ec2.running().is_empty(), "{:?}", on.ec2.running());
    assert_eq!(on.ec2.calls("CreateFleet").len(), 1, "serve starts none");
}

/// The machine's worker has a step in hand that asks for this many CPUs.
async fn works_on(on: &Install, id: &str, cpus: i32) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&on.db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let step = "INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state, worker, cpus, version, lease_expires)
                VALUES ('default', 'r', 'a', 'h', 's', '{}', 'claimed', $1, $2, '0.1.12', now() + interval '1 hour')";
    client.execute(step, &[&id, &cpus]).await.unwrap();
    client
}

/// One that meets faults leaves so, and may finish a day-long step first.
#[tokio::test(flavor = "multi_thread")]
async fn steps_that_wait_get_a_machine_while_a_leaving_one_finishes_its_last() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 4).await;
    // Of the 8 CPUs, 4 are in hand there and 4 wait, for which it has room.
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
    queue.sign_off("i-0").await.unwrap();
    // A machine for its own step alone would have nothing to do.
    on.scale(4);
    assert_eq!(on.ec2.running(), ["i-0"]);
    assert_eq!(on.scale(8), Value::Null);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
    // Its run is lost, so the 8 CPUs that the hook is told of are others'.
    let lost = "INSERT INTO elrio_runs (run_id, host, last_seen) VALUES ('r', 'h', now() - interval '1 hour')";
    client.execute(lost, &[]).await.unwrap();
    on.scale(12);
    assert_eq!(on.ec2.running(), ["i-0", "i-1", "i-2"]);
}

/// The database was away when it left, so that it could not say so.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_is_silent_for_long_is_counted_as_leaving() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 4).await;
    let silent = "UPDATE elrio_workers SET last_seen = now() - make_interval(mins => $1)";
    client.execute(silent, &[&5]).await.unwrap();
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
    client.execute(silent, &[&7]).await.unwrap();
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
}

/// The machine's worker says nothing any more, neither that it is alive nor
/// that it still has its step.
async fn freezes(client: &tokio_postgres::Client) {
    for silent in [
        "UPDATE elrio_workers SET last_seen = now() - interval '7 min'",
        "UPDATE elrio_tasks SET lease_expires = now() - interval '5 min', updated_at = now() - interval '7 min'",
    ] {
        client.execute(silent, &[]).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_freezes_on_a_runs_last_step_is_replaced_within_minutes() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    on.scale(8);
    freezes(&client).await;
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"], "not at the first look");
    on.wait(3);
    assert_eq!(on.scale(8), Value::Null, "elrio did run on it");
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// Its step went to another machine, so nothing but its silence shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_machine_without_a_step_does_not_count_for_the_next_run() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    on.scale(8);
    freezes(&client).await;
    let done = "UPDATE elrio_tasks SET state = 'done', lease_expires = NULL";
    client.execute(done, &[]).await.unwrap();
    on.scale(8);
    on.wait(3);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// It was told to stop, so it has signed off, and freezes on its last step.
#[tokio::test(flavor = "multi_thread")]
async fn a_leaving_machine_that_freezes_is_replaced_too() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    queue.sign_off("i-0").await.unwrap();
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
    freezes(&client).await;
    on.scale(8);
    on.wait(3);
    assert_eq!(on.scale(8), Value::Null, "elrio did run on it");
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// What the pool remembers is in /run, which a restart empties.
#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_machine_is_no_failed_start_after_the_server_restarts() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    on.scale(8);
    freezes(&client).await;
    std::fs::remove_file(on.path("run/pool-starts.json")).unwrap();
    on.scale(8);
    on.wait(3);
    assert_eq!(on.scale(8), Value::Null, "elrio did run on it");
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// The 20 minutes are for machines on which elrio has yet to start.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_machine_that_freezes_is_replaced_as_soon_as_an_old_one() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 10);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 4).await;
    on.scale(8);
    freezes(&client).await;
    // The 4 CPUs that wait do not wait for it, though it has room for them.
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
    on.wait(3);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// A day old, it was told to stop, and freezes on its last step.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_tagged_as_finishing_that_freezes_is_replaced_too() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 30 * 60);
    let tag = ("elrio-finishing".to_owned(), "true".to_owned());
    on.ec2.account.lock().unwrap().machines[0]
        .tags
        .extend([tag]);
    let client = works_on(&on, "i-0", 8).await;
    queue.sign_off("i-0").await.unwrap();
    on.scale(8);
    on.wait(60);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"], "it works on its step");
    freezes(&client).await;
    on.scale(8);
    on.wait(3);
    assert_eq!(on.scale(8), Value::Null);
    assert_eq!(on.ec2.running(), ["i-1"]);
}

/// Only its step shows that it lives, and that has a lease of 2 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn a_leaving_machine_may_be_silent_for_as_long_as_any_other() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    queue.sign_off("i-0").await.unwrap();
    on.scale(8);
    let silent = "UPDATE elrio_tasks SET lease_expires = now() - interval '3 min', updated_at = now() - interval '5 min'";
    client.execute(silent, &[]).await.unwrap();
    on.scale(8);
    on.wait(3);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
}

/// Workers can say that they are alive only once it answers again, so the
/// time that the pool itself waited for it must not count against them.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_is_missed_only_from_when_a_database_that_hung_answers() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let mut client = works_on(&on, "i-0", 8).await;
    on.scale(8);
    freezes(&client).await;
    // The pool's question waits, as on a database whose disk stalls.
    let hung = client.transaction().await.unwrap();
    hung.execute("LOCK TABLE elrio_workers", &[]).await.unwrap();
    let mut hook = on.hook(8).spawn().unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(hook.try_wait().unwrap().is_none(), "it waits");
    let back = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    hung.rollback().await.unwrap();
    assert!(hook.wait().unwrap().success());
    let starts = std::fs::read(on.path("run/pool-starts.json")).unwrap();
    let starts: Value = serde_json::from_slice(&starts).unwrap();
    let since = starts["missing"]["i-0"].as_u64().unwrap();
    assert!(since >= back.as_secs(), "{since} is before {back:?}");
}

/// Its worker lives, and takes the step again itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_only_lost_hold_of_a_step_is_kept() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 60);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    freezes(&client).await;
    queue.touch_worker("i-0").await.unwrap();
    on.scale(8);
    on.wait(60);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_whose_worker_takes_no_more_steps_is_left_to_finish_those_it_has() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 300);
    queue.touch_worker("i-0").await.unwrap();
    let client = works_on(&on, "i-0", 8).await;
    queue.sign_off("i-0").await.unwrap();
    on.scale(8);
    // Had it been missed at all, it would have been for long enough.
    on.wait(60);
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
    // The step is done, and the machine still there.
    let done = "UPDATE elrio_tasks SET state = 'done'";
    client.execute(done, &[]).await.unwrap();
    on.scale(8);
    on.wait(3);
    assert_eq!(on.scale(8), Value::Null, "elrio did run on it");
    assert_eq!(on.ec2.running(), ["i-1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_starts_while_the_pool_waits_its_turn_keeps_its_machine() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(8);
    on.ec2.age("i-0", 25);
    on.scale(8);
    on.wait(3);
    let lock = std::fs::File::open(on.path("run/pool.lock")).unwrap();
    let held = nix::fcntl::Flock::lock(lock, nix::fcntl::FlockArg::LockExclusive).unwrap();
    let mut hook = on.hook(8).spawn().unwrap();
    // Time enough to ask the database, if it did so before its turn.
    tokio::time::sleep(Duration::from_secs(2)).await;
    queue.touch_worker("i-0").await.unwrap();
    drop(held);
    assert!(hook.wait().unwrap().success());
    assert_eq!(on.ec2.running(), ["i-0"]);
}

#[test]
fn no_machine_is_judged_until_the_database_has_been_back_for_a_while() {
    let on = Install::new();
    let settings = on.path("pool.json");
    let mut pool: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    // Longer than any database here has been up.
    pool["database_settled_seconds"] = json!(1_000_000_000);
    on.scale(8);
    on.ec2.age("i-0", 25);
    on.scale(8);
    on.wait(3);
    std::fs::write(&settings, pool.to_string()).unwrap();
    on.scale(8);
    assert_eq!(on.ec2.running(), ["i-0"]);
}

#[test]
fn starting_a_worker_by_hand_lifts_the_stop() {
    let on = Install::new();
    on.scale(8);
    on.fails("i-0", 8);
    let said = on.fails("i-1", 8);
    assert!(
        said.as_str().unwrap().contains("only one an hour"),
        "{said}"
    );
    assert!(on.ec2.running().is_empty());
    let mut set = on.cmd(&["pool", "set", "1"]);
    ok(&set.env("ELRIO_VERSION", "0.1.12").output().unwrap());
    assert_eq!(on.ec2.running(), ["i-2"]);
    assert_eq!(on.scale(8), Value::Null);
}

#[test]
fn an_ended_machine_that_aws_still_lists_is_no_worker() {
    let on = Install::new();
    on.ec2.account.lock().unwrap().lists_ended = true;
    on.scale(8);
    // Its replacement starts at once, and it is ended once.
    on.fails("i-0", 8);
    assert_eq!(on.ec2.running(), ["i-1"]);
    // Two are needed now, and it is not one of them.
    on.scale(16);
    assert_eq!(on.ec2.running(), ["i-1", "i-2"]);
    assert_eq!(on.ec2.calls("TerminateInstances").len(), 1);
}

#[test]
fn a_runs_page_says_only_what_holds_for_its_own_version() {
    let on = Install::new();
    on.scale(8);
    let old = on.fails("i-0", 8);
    assert!(old.as_str().unwrap().contains("(i-0)"), "{old}");
    assert_eq!(on.scale_for("0.1.13", 8), Value::Null);
    assert_eq!(on.status("0.1.12"), old);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_last_machine_leaves_after_failed_starts_gets_one_within_the_hour() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale(16);
    queue.touch_worker("i-0").await.unwrap();
    on.fails("i-1", 16);
    on.fails("i-2", 16);
    // AWS takes back the one that works, and steps still wait.
    queue.sign_off("i-0").await.unwrap();
    on.ec2.account.lock().unwrap().machines[0].running = false;
    on.scale(16);
    assert!(on.ec2.running().is_empty(), "not at once");
    let hour_ago = |on: &Install| {
        let path = on.path("run/pool-starts.json");
        let mut starts: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for f in starts["failed"].as_array_mut().unwrap() {
            f["ended"] = json!(f["ended"].as_i64().unwrap() - 3600);
        }
        for (_, at) in starts["tried"].as_object_mut().into_iter().flatten() {
            *at = json!(at.as_i64().unwrap() - 3600);
        }
        std::fs::write(path, starts.to_string()).unwrap();
    };
    hour_ago(&on);
    on.scale(16);
    on.scale(16);
    assert_eq!(on.ec2.running(), ["i-3"], "one, not two");
    // It goes away by itself, which is no reason for another at once.
    on.ec2.account.lock().unwrap().machines[3].running = false;
    on.scale(16);
    assert!(on.ec2.running().is_empty(), "still one an hour");
    hour_ago(&on);
    on.scale(16);
    // It fails as well: the next is an hour later.
    assert_eq!(on.ec2.running(), ["i-4"]);
    on.fails("i-4", 16);
    assert!(on.ec2.running().is_empty());
    hour_ago(&on);
    on.scale(16);
    assert_eq!(on.ec2.running(), ["i-5"]);
    // The cause is gone, so the run gets all it needs.
    queue.touch_worker("i-5").await.unwrap();
    assert_eq!(on.scale(16), Value::Null);
    assert_eq!(on.ec2.running(), ["i-5", "i-6"]);
}

/// Server machines set up before call the pool by its old name.
#[test]
fn the_pools_old_name_still_works() {
    let on = Install::new();
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/aws/scripts/elrio-pool"
    );
    let script = std::fs::read_to_string(script).unwrap();
    // elrio-env adds the machine's settings, which are here already.
    let script = script.replace("/usr/local/bin/elrio-env ", "").replace(
        "/usr/local/bin/elrio ",
        concat!(env!("CARGO_BIN_EXE_elrio"), " "),
    );
    std::fs::write(on.path("elrio-pool"), script).unwrap();
    let run = |args: &[&str]| {
        let mut c = Command::new("sh");
        let like = on.hook(8);
        c.arg(on.path("elrio-pool")).args(args);
        c.envs(like.get_envs().filter_map(|(k, v)| Some((k, v?))));
        ok(&c.output().unwrap())
    };
    run(&["scale"]);
    assert_eq!(on.ec2.running(), ["i-0"]);
    assert!(run(&["list"]).starts_with("i-0 "));
    run(&["set", "0"]);
    assert!(on.ec2.running().is_empty());
}

/// Steps that ask for `cpus` and `memory_mb`: so many wait, and so many run.
fn steps(asked: &[(u32, u64, u64, u64)]) -> String {
    let all: Vec<Value> = asked
        .iter()
        .map(|(cpus, memory_mb, queued, running)| {
            json!({ "cpus": cpus, "memory_mb": memory_mb, "queued": queued, "running": running })
        })
        .collect();
    json!(all).to_string()
}

impl Install {
    fn scale_steps(&self, asked: &[(u32, u64, u64, u64)]) -> Value {
        ok(&self
            .hook(0)
            .env("ELRIO_OUTSTANDING_STEPS", steps(asked))
            .output()
            .unwrap());
        self.status("0.1.12")
    }

    /// The types of machine in each launch so far.
    fn types(&self) -> Vec<String> {
        let first = "LaunchTemplateConfigs.1.Overrides.1.InstanceType";
        let calls = self.ec2.calls("CreateFleet");
        calls.iter().map(|c| c[first].clone()).collect()
    }
}

#[test]
fn a_step_that_needs_more_memory_gets_a_larger_machine_and_small_ones_do_not() {
    let on = Install::new();
    let said = on.scale_steps(&[(2, 4_000, 4, 0), (4, 40_000, 1, 0)]);
    assert_eq!(said, Value::Null);
    assert_eq!(on.types(), ["r6i.2xlarge", "m6i.2xlarge"]);
    // What their workers read when they start.
    let launched = on.ec2.account.lock().unwrap().machines.clone();
    assert_eq!(launched[0].tags["elrio-steps-memory-mb"], "58000");
    assert_eq!(launched[0].tags["elrio-smaller-size"], "8:29000");
    assert_eq!(launched[1].tags["elrio-steps-memory-mb"], "29000");
    assert!(!launched[1].tags.contains_key("elrio-smaller-size"));
    // They are enough.
    on.scale_steps(&[(2, 4_000, 3, 1), (4, 40_000, 0, 1)]);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
}

#[test]
fn a_step_larger_than_an_admin_allows_waits_and_says_so() {
    let on = Install::new();
    let said = on.scale_steps(&[(4, 200_000, 1, 0), (1, 1_000, 1, 0)]);
    let said = said.as_str().unwrap();
    for part in ["200 GB of memory", "128 GB", "--largest-worker-gb 256"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(on.types(), ["m6i.2xlarge"], "the other steps go on");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_machine_makes_room_for_a_larger_one_when_all_places_are_taken() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    let small = (2, 4_000, 100, 0);
    on.scale_steps(&[small]);
    assert_eq!(on.ec2.running().len(), 4);
    for i in 0..4 {
        let worker = format!("i-{i}");
        assert!(!queue.touch_sized(&worker, Some((8, 29_000))).await.unwrap());
    }
    let client = works_on(&on, "i-0", 4).await;
    for id in ["i-1", "i-3"] {
        let more = "INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state, worker, cpus, version, lease_expires)
                    VALUES ('default', 'r', $1, 'h', 's', '{}', 'claimed', $1, 6, '0.1.12', now() + interval '1 hour')";
        client.execute(more, &[&id]).await.unwrap();
    }
    let asked = [small, (4, 40_000, 1, 0)];
    on.scale_steps(&asked);
    on.scale_steps(&asked);
    // The idle one, and only that.
    for i in 0..4 {
        let worker = format!("i-{i}");
        let leaves = queue.touch_sized(&worker, Some((8, 29_000))).await.unwrap();
        assert_eq!(leaves, i == 2, "{worker}");
    }
    assert_eq!(on.ec2.running().len(), 4, "never more than the limit");
    // It signs off, and its machine is still there for a moment.
    queue.sign_off("i-2").await.unwrap();
    on.scale_steps(&asked);
    assert_eq!(on.types().len(), 1);
    on.ec2.account.lock().unwrap().machines[2].running = false;
    on.scale_steps(&asked);
    assert_eq!(on.types(), ["m6i.2xlarge", "r6i.2xlarge"]);
    assert!(!queue.touch_sized("i-0", Some((8, 29_000))).await.unwrap());
}

/// Puts `n` running steps that ask for this on the machine.
async fn runs(client: &tokio_postgres::Client, id: &str, n: i32, asks: (i32, i64)) {
    let step = "INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state, worker, cpus, memory_mb, version, lease_expires)
                SELECT 'default', 'r', $1 || '-' || i, 'h', 's', '{}', 'claimed', $1, $2, $3, '0.1.12', now() + interval '1 hour'
                FROM generate_series(1, $4) i";
    client
        .execute(step, &[&id, &asks.0, &asks.1, &n])
        .await
        .unwrap();
}

async fn client(on: &Install) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&on.db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_step_gets_a_machine_while_small_ones_fill_the_only_large_one() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale_steps(&[(4, 40_000, 1, 0)]);
    queue.touch_sized("i-0", Some((8, 58_000))).await.unwrap();
    // Its large step is done, and small ones took its place.
    runs(&client(&on).await, "i-0", 4, (2, 4_000)).await;
    on.scale_steps(&[(2, 4_000, 0, 4)]);
    assert_eq!(on.types(), ["r6i.2xlarge"], "they need no other machine");
    on.scale_steps(&[(2, 4_000, 0, 4), (4, 40_000, 1, 0)]);
    assert_eq!(on.types(), ["r6i.2xlarge", "r6i.2xlarge"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_small_machine_makes_room_while_small_steps_fill_the_only_large_one() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale_steps(&[(4, 40_000, 1, 0)]);
    on.scale_steps(&[(2, 4_000, 100, 0), (4, 40_000, 1, 0)]);
    assert_eq!(on.ec2.running().len(), 4);
    let size = |i| (8, if i == 0 { 58_000 } else { 29_000 });
    let client = client(&on).await;
    for i in 0..4 {
        let id = format!("i-{i}");
        queue.touch_sized(&id, Some(size(i))).await.unwrap();
        runs(&client, &id, 4, (2, 4_000)).await;
    }
    on.scale_steps(&[(2, 4_000, 84, 16), (4, 40_000, 1, 0)]);
    let mut asked = 0;
    for i in 0..4 {
        let id = format!("i-{i}");
        asked += u8::from(queue.touch_sized(&id, Some(size(i))).await.unwrap());
    }
    assert_eq!(asked, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_step_does_not_wait_for_a_machine_that_may_take_days_to_finish() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    let steps = [(2, 4_000, 88, 12), (4, 40_000, 1, 0)];
    on.scale_steps(&[(2, 4_000, 100, 0)]);
    let client = client(&on).await;
    for i in 0..4 {
        let id = format!("i-{i}");
        queue.touch_sized(&id, Some((8, 29_000))).await.unwrap();
        runs(&client, &id, if i == 1 { 2 } else { 4 }, (2, 4_000)).await;
    }
    // It is past its day.
    let finishing = ("elrio-finishing".to_owned(), "true".to_owned());
    on.ec2.account.lock().unwrap().machines[0]
        .tags
        .extend([finishing]);
    let asked = async || {
        let mut asked = Vec::new();
        for i in 1..4 {
            let id = format!("i-{i}");
            // One that was asked has signed off.
            let gone = "SELECT 1 FROM elrio_workers WHERE worker = $1";
            if client.query_opt(gone, &[&id]).await.unwrap().is_none()
                || queue.touch_sized(&id, Some((8, 29_000))).await.unwrap()
            {
                asked.push(id);
            }
        }
        asked
    };
    on.scale_steps(&steps);
    assert_eq!(asked().await, ["i-1"]);
    on.scale_steps(&steps);
    queue.sign_off("i-1").await.unwrap();
    on.scale_steps(&steps);
    on.scale_steps(&steps);
    assert_eq!(asked().await, ["i-1"], "its place is waited for");
    // Its steps take long too.
    on.passes("making_room", 61);
    on.scale_steps(&steps);
    on.scale_steps(&steps);
    assert_eq!(asked().await.len(), 2);
}

/// The run counts its steps, and the pool looks at the machines a moment later.
#[tokio::test(flavor = "multi_thread")]
async fn steps_that_a_machine_took_since_the_run_counted_need_no_other() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale_steps(&[(1, 4_000, 1, 0)]);
    queue.touch_sized("i-0", Some((8, 29_000))).await.unwrap();
    runs(&client(&on).await, "i-0", 4, (2, 4_000)).await;
    on.scale_steps(&[(2, 4_000, 4, 0)]);
    assert_eq!(on.ec2.running(), ["i-0"]);
    // The step before them has ended since, and they weren't queued yet.
    on.scale_steps(&[(1, 4_000, 0, 1)]);
    assert_eq!(on.ec2.running(), ["i-0"]);
    // One more waits.
    on.scale_steps(&[(2, 4_000, 5, 0)]);
    assert_eq!(on.ec2.running(), ["i-0", "i-1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_128_gb_machine_serves_a_step_that_needs_64_gb() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    on.scale_steps(&[(4, 100_000, 1, 0)]);
    queue.touch_sized("i-0", Some((16, 116_000))).await.unwrap();
    on.scale_steps(&[(2, 40_000, 2, 0)]);
    assert_eq!(on.types(), ["r6i.4xlarge"]);
    // It has memory for no third.
    on.scale_steps(&[(2, 40_000, 3, 0)]);
    assert_eq!(on.types(), ["r6i.4xlarge", "r6i.2xlarge"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn small_steps_do_not_wait_for_memory_that_a_large_one_holds() {
    let on = Install::new();
    let queue = PgQueue::connect(&on.db, "default").await.unwrap();
    let large = (12, 110_000, 0, 1);
    on.scale_steps(&[(12, 110_000, 1, 0)]);
    queue.touch_sized("i-0", Some((16, 116_000))).await.unwrap();
    let client = client(&on).await;
    runs(&client, "i-0", 1, (12, 110_000)).await;
    // It leaves 4 processors, but only 6 GB.
    on.scale_steps(&[large, (1, 3_000, 2, 0)]);
    assert_eq!(on.types(), ["r6i.4xlarge"], "both fit");
    on.scale_steps(&[large, (2, 8_000, 2, 0)]);
    assert_eq!(on.types(), ["r6i.4xlarge", "m6i.2xlarge"]);
    // What runs on the small machine has no use for that room.
    queue.touch_sized("i-1", Some((8, 29_000))).await.unwrap();
    runs(&client, "i-1", 1, (8, 16_000)).await;
    on.scale_steps(&[large, (8, 16_000, 0, 1), (2, 8_000, 1, 0)]);
    assert_eq!(on.types().len(), 3);
}

#[test]
fn steps_that_need_a_machine_that_aws_does_not_have_say_so_while_others_run() {
    let on = Install::new();
    on.scale_steps(&[(2, 4_000, 1, 0)]);
    on.ec2.account.lock().unwrap().has_no = Some("r6i.2xlarge");
    let said = on.scale_steps(&[(2, 4_000, 1, 0), (4, 40_000, 1, 0)]);
    let said = said.as_str().unwrap();
    assert!(said.contains("no spare machine with 64 GB"), "{said}");
    assert_eq!(on.ec2.running(), ["i-0"]);
}
