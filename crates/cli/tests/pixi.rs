//! A step whose software comes from a pixi folder, built and run in Docker
//! (ARCHITECTURE.md §6.5). Run with `ELRIO_TEST_DOCKER=1`; it
//! downloads jq from conda-forge.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn enabled() -> bool {
    std::env::var_os("ELRIO_TEST_DOCKER").is_some()
}

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Drop for Sandbox {
    /// Takes this test's image off the machine, so the images of many tests
    /// do not fill its disk.
    fn drop(&mut self) {
        if enabled() {
            let _ = Command::new("docker")
                .args(["image", "rm", "-f", &self.tag()])
                .output();
        }
    }
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pixi");
        for f in [
            "spec.json",
            "count.jq",
            "data/words.txt",
            "env/pixi.toml",
            "env/pixi.lock",
        ] {
            std::fs::create_dir_all(dir.path().join(f).parent().unwrap()).unwrap();
            std::fs::copy(root.join(f), dir.path().join(f)).unwrap();
        }
        // An image of this test's own: the comment changes the image's tag,
        // so tests running at once, each in a process of its own, never
        // remove or build each other's image.
        let mut toml = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("env/pixi.toml"))
            .unwrap();
        std::io::Write::write_all(
            &mut toml,
            format!("# test {}\n", ulid::Ulid::generate()).as_bytes(),
        )
        .unwrap();
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.elrio(&["pipelines", "new", "count"]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        sb
    }

    /// This test's image, as built from its `env` folder.
    fn tag(&self) -> String {
        engine::pixi::recipe(self.dir.path(), "env").unwrap().tag
    }

    fn elrio(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(["--store", "store", "--db", &self.db])
            .args(args)
            .current_dir(self.dir.path());
        c
    }

    fn path(&self, f: &str) -> PathBuf {
        self.dir.path().join(f)
    }

    fn run(&self) -> (Option<Value>, String) {
        let out = self
            .elrio(&["run", "spec.json", "--json"])
            .output()
            .unwrap();
        (
            serde_json::from_slice(&out.stdout).ok(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// A result's file, from its run's own area of the store.
    fn blob(&self, r: &Value, d: &Value) -> String {
        let store = cas::LocalStore::open(self.path("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(
                r["run_id"].as_str().unwrap().parse().unwrap(),
            ));
        std::fs::read_to_string(store.blob_path(&d.as_str().unwrap().parse().unwrap())).unwrap()
    }
}

impl Sandbox {
    /// `elrio builds --json`.
    fn builds(&self) -> Vec<Value> {
        let out = self.elrio(&["builds", "--json"]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }
}

fn append(path: &Path, text: &str) {
    let mut s = std::fs::read_to_string(path).unwrap();
    s.push_str(text);
    std::fs::write(path, s).unwrap();
}

#[test]
fn a_steps_packages_are_built_into_a_container_and_the_step_runs_in_it() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    // A real build, even where an earlier test left the image behind.
    let tag = engine::pixi::recipe(sb.dir.path(), "env").unwrap().tag;
    let _ = Command::new("docker").args(["image", "rm", &tag]).output();
    let (r, stderr) = sb.run();
    let r = r.unwrap_or_else(|| panic!("no result: {stderr}"));
    assert_eq!(r["status"], "succeeded", "{r} {stderr}");
    // jq, from the step's pixi.lock, counted the two lines of words.txt.
    assert_eq!(sb.blob(&r, &r["steps"]["count"]["outputs"]["out"]), "2\n");
    // The image was made by a build of its own, recorded with its log.
    let builds = sb.builds();
    assert_eq!(builds.len(), 1, "{builds:?}");
    let b = &builds[0];
    assert_eq!(b["state"], "succeeded", "{b}");
    assert_eq!(b["steps"], serde_json::json!(["count"]));
    assert_eq!(b["asked_by"]["type"], "operator", "{b}");
    assert!(
        stderr.contains(&format!("(build {})", b["build"].as_str().unwrap())),
        "{stderr}"
    );
    let show = sb
        .elrio(&["builds", "show", b["build"].as_str().unwrap()])
        .output()
        .unwrap();
    let show = String::from_utf8_lossy(&show.stdout);
    assert!(show.contains("pixi install --locked"), "{show}");

    // A new script runs in the same container: nothing is built again.
    std::fs::write(sb.path("count.jq"), "length\n").unwrap();
    let (r, stderr) = sb.run();
    let r = r.unwrap_or_else(|| panic!("no result: {stderr}"));
    assert_eq!(r["status"], "succeeded", "{r} {stderr}");
    // The characters in "alpha beta\ngamma\n".
    assert_eq!(sb.blob(&r, &r["steps"]["count"]["outputs"]["out"]), "17\n");
    assert_eq!(sb.builds().len(), 1, "built once");
}

#[test]
fn a_lock_that_does_not_match_pixi_toml_says_to_run_pixi_lock() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    // A package added to pixi.toml, but the lock not made again.
    append(&sb.path("env/pixi.toml"), "yq = \"*\"\n");
    let (r, stderr) = sb.run();
    assert!(r.is_none(), "{r:?}");
    assert!(
        stderr.contains("pixi.lock does not match pixi.toml")
            && stderr.contains("run `pixi lock` in the step's pixi folder"),
        "{stderr}"
    );
    // The failed build is kept, with its log, and nothing ran.
    let builds = sb.builds();
    assert_eq!(builds[0]["state"], "failed", "{builds:?}");
    assert!(
        stderr.contains(builds[0]["build"].as_str().unwrap()),
        "{stderr}"
    );
}

/// `elrio serve --allow-launch` over the sandbox, until dropped.
struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(sb: &Sandbox) -> Self {
        let mut child = sb
            .elrio(&["serve", "--listen", "127.0.0.1:0", "--allow-launch"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        stderr.read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("elrio serve: listening on http://")
            .unwrap_or_else(|| panic!("unexpected first line: {line:?}"))
            .to_owned();
        // Keep reading its log, so that it never blocks on a full pipe.
        std::thread::spawn(move || for _ in stderr.lines() {});
        Self { child, addr }
    }

    /// One request; the status and the JSON answer.
    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        let body = body.map(Value::to_string).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.addr,
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        assert!(
            !head
                .to_ascii_lowercase()
                .contains("transfer-encoding: chunked"),
            "{head}"
        );
        let json = serde_json::from_slice(&raw[split + 4..]).unwrap_or(Value::Null);
        (status, json)
    }
}

impl Sandbox {
    /// `count` 1.0 in the catalogue, from a folder holding the fixture, with
    /// its image not on this machine and not built, so that launching it
    /// needs a build.
    fn version_needing_a_build(&self) {
        self.add_version(&["--no-build"]);
    }

    /// Adds `count` 1.0 from a folder holding the fixture, first taking its
    /// image off this machine; the output of `elrio pipelines add`.
    fn add_version(&self, extra: &[&str]) -> String {
        let dir = self.path("pipelines/count");
        for f in [
            "count.jq",
            "data/words.txt",
            "env/pixi.toml",
            "env/pixi.lock",
        ] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::copy(self.path(f), dir.join(f)).unwrap();
        }
        std::fs::copy(self.path("spec.json"), dir.join("pipeline.json")).unwrap();
        let tag = engine::pixi::recipe(&dir, "env").unwrap().tag;
        let _ = Command::new("docker").args(["image", "rm", &tag]).output();
        let out = self
            .elrio(&[
                "pipelines",
                "add",
                "count",
                "./pipelines/count",
                "--version",
                "1.0",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

/// Previews and starts `count` on the server; the run id and the images
/// the launch waits for.
fn launch(server: &Server) -> (String, Value) {
    let (status, preview) = server.send(
        "POST",
        "/api/v1/launches/preview",
        Some(&serde_json::json!({ "pipeline": "count" })),
    );
    assert_eq!(status, 200, "{preview}");
    assert_eq!(
        preview["waiting_for"][0]["steps"],
        serde_json::json!(["count"]),
        "{preview}"
    );
    let (status, started) = server.send(
        "POST",
        "/api/v1/runs",
        Some(&serde_json::json!({ "preview": preview["preview"] })),
    );
    assert_eq!(status, 201, "{started}");
    (
        started["run_id"].as_str().unwrap().to_owned(),
        started["waiting_for"].clone(),
    )
}

/// Polls the waiting launch until it is no longer waiting.
fn until_not_waiting(server: &Server, run: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let (status, v) = server.send("GET", &format!("/api/v1/launches/{run}"), None);
        assert_eq!(status, 200, "{v}");
        if v["state"] != "waiting" {
            return v;
        }
        assert!(Instant::now() < deadline, "still waiting: {v}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Polls the run until it ends.
fn until_ended(server: &Server, run: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let (status, v) = server.send("GET", &format!("/api/v1/runs/{run}"), None);
        if status == 200 && v["state"] != "running" {
            return v;
        }
        assert!(Instant::now() < deadline, "not ended: {status} {v}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn a_launch_waits_for_its_build_and_then_starts_the_run() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    sb.version_needing_a_build();
    let server = Server::start(&sb);
    let (run, waiting_for) = launch(&server);
    // It answers at once: the run starts once the image is built.
    assert_eq!(waiting_for[0]["steps"], serde_json::json!(["count"]));
    let (status, _) = server.send("GET", &format!("/api/v1/runs/{run}"), None);
    assert_eq!(status, 404, "no run before its image is built");
    let launch = until_not_waiting(&server, &run);
    assert_eq!(launch["state"], "started", "{launch}");
    let r = until_ended(&server, &run);
    assert_eq!(r["state"], "succeeded", "{r}");
    // Built once, by the build the preview started.
    assert_eq!(sb.builds().len(), 1);
}

#[test]
fn a_waiting_launch_survives_a_restart() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    sb.version_needing_a_build();
    let server = Server::start(&sb);
    let (run, _) = launch(&server);
    // elrio serve stops while the build runs, and starts again.
    drop(server);
    let server = Server::start(&sb);
    let launch = until_not_waiting(&server, &run);
    assert_eq!(launch["state"], "started", "{launch}");
    let r = until_ended(&server, &run);
    assert_eq!(r["state"], "succeeded", "{r}");
}

/// Nobody waits for an answer, so the launch waits for the database.
#[test]
fn a_waiting_launch_survives_a_database_that_is_away() {
    if !enabled() {
        return;
    }
    let mut sb = Sandbox::new();
    sb.version_needing_a_build();
    let relay = testkit::outage::Relay::new(&sb.db);
    sb.db = relay.url().to_owned();
    let server = Server::start(&sb);
    relay.cut_before("run_started");
    let (run, _) = launch(&server);
    let deadline = Instant::now() + Duration::from_secs(300);
    while !relay.has_cut() {
        assert!(Instant::now() < deadline, "the run never got that far");
        std::thread::sleep(Duration::from_millis(1));
    }
    relay.down();
    // Longer than a run normally takes to start.
    std::thread::sleep(Duration::from_secs(35));
    relay.up();
    let launch = until_not_waiting(&server, &run);
    assert_eq!(launch["state"], "started", "{launch}");
    let r = until_ended(&server, &run);
    assert_eq!(r["state"], "succeeded", "{r}");
}

#[test]
fn adding_a_version_to_the_catalogue_builds_its_images() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    let out = sb.add_version(&[]);
    assert!(out.contains("image for count: sha256:"), "{out}");
    let builds = sb.builds();
    assert_eq!(builds.len(), 1, "{builds:?}");
    assert_eq!(builds[0]["state"], "succeeded");
    assert_eq!(builds[0]["pipeline"], "count");
    // So a launch of it starts at once.
    let server = Server::start(&sb);
    let (status, preview) = server.send(
        "POST",
        "/api/v1/launches/preview",
        Some(&serde_json::json!({ "pipeline": "count" })),
    );
    assert_eq!(status, 200, "{preview}");
    assert!(preview.get("waiting_for").is_none(), "{preview}");
}

#[test]
fn asking_for_a_versions_images_builds_those_not_built() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    sb.version_needing_a_build();
    let server = Server::start(&sb);
    // Looking builds nothing.
    for _ in 0..2 {
        let (status, v) = server.send("GET", "/api/v1/pipelines/count/1.0/builds", None);
        assert_eq!(status, 200, "{v}");
        assert_eq!(
            v["missing"][0]["steps"],
            serde_json::json!(["count"]),
            "{v}"
        );
        assert_eq!(v["built"], serde_json::json!([]), "{v}");
    }
    let (status, v) = server.send("POST", "/api/v1/pipelines/count/1.0/builds", None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["building"][0]["steps"],
        serde_json::json!(["count"]),
        "{v}"
    );
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let (_, builds) = server.send("GET", "/api/v1/builds", None);
        if builds[0]["state"] == "succeeded" {
            break;
        }
        assert!(builds[0]["state"] != "failed", "{builds}");
        assert!(Instant::now() < deadline, "{builds}");
        std::thread::sleep(Duration::from_millis(500));
    }
    let (_, v) = server.send("GET", "/api/v1/pipelines/count/1.0/builds", None);
    assert_eq!(v["missing"], serde_json::json!([]), "{v}");
    assert_eq!(v["built"][0]["steps"], serde_json::json!(["count"]), "{v}");
    // Asked again, it is built already.
    let (_, v) = server.send("POST", "/api/v1/pipelines/count/1.0/builds", None);
    assert_eq!(v["building"], serde_json::json!([]), "{v}");
    assert_eq!(v["built"][0]["steps"], serde_json::json!(["count"]), "{v}");
}
