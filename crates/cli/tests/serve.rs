//! `elrio serve` and its read-only API, driven through the binary
//! (ARCHITECTURE.md §15).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
    /// Where blobs live, when not the local store.
    cas: Option<String>,
}

/// With `ELRIO_TEST_S3`, a fresh S3 prefix for a sandbox's blobs.
fn test_s3() -> Option<String> {
    // With ELRIO_TEST_S3 only.
    let base = testkit::s3_base()?;
    Some(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        ulid::Ulid::generate()
    ))
}

fn copy_dir(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), dest.join(e.file_name())).unwrap();
        }
    }
}

impl Sandbox {
    /// A fresh database and store, with a copy of `tests/fixtures/<fixture>`
    /// and the pipeline its spec names (the fixture's own name) in the
    /// catalogue.
    fn new(fixture: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(fixture);
        copy_dir(&src, dir.path());
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
            cas: None,
        };
        let out = sb.elrio(&["pipelines", "new", fixture]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        sb
    }

    /// Like [`Self::new`], with blobs in S3; `None` without `ELRIO_TEST_S3`.
    fn new_s3(fixture: &str) -> Option<Self> {
        let cas = test_s3()?;
        let mut sb = Self::new(fixture);
        sb.cas = Some(cas);
        Some(sb)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.path("store").to_str().unwrap(),
            "--db",
            &self.db,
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

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// Runs the pipeline and returns its run id.
    fn run(&self) -> String {
        self.run_with(&[])
    }

    /// Runs the spec with extra `elrio run` options, such as `--reuse-from`.
    fn run_with(&self, extra: &[&str]) -> String {
        let mut args = vec!["--json", "run", "spec.json"];
        args.extend_from_slice(extra);
        let out = self.elrio(&args);
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        report["run_id"].as_str().unwrap().to_owned()
    }

    /// Like [`Self::new`], with `edit` applied to the spec.
    fn with(fixture: &str, edit: impl FnOnce(&mut Value)) -> Self {
        let sb = Self::new(fixture);
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(sb.path("spec.json")).unwrap()).unwrap();
        edit(&mut spec);
        std::fs::write(sb.path("spec.json"), spec.to_string()).unwrap();
        sb
    }

    /// The toy pipeline with `repeat` running `script`, which must write
    /// `{outputs.out}`.
    fn set_repeat(&self, script: &str) {
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(self.path("spec.json")).unwrap()).unwrap();
        spec["steps"]["repeat"]["command"] = serde_json::json!({ "script": script });
        spec["steps"]["repeat"]["params"] = serde_json::json!({});
        std::fs::write(
            self.path("spec.json"),
            serde_json::to_vec_pretty(&spec).unwrap(),
        )
        .unwrap();
    }

    /// Starts `elrio run` and waits until its run is in the history.
    fn spawn_run(&self) -> (Child, String) {
        let child = self
            .cmd(&["run", "spec.json"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut out = self.elrio(&["--json", "status"]);
        while !out.status.success() {
            assert!(Instant::now() < deadline, "the run never started");
            std::thread::sleep(Duration::from_millis(50));
            out = self.elrio(&["--json", "status"]);
        }
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        (child, v["run_id"].as_str().unwrap().to_owned())
    }

    /// Starts `elrio serve` on a free port of this machine.
    fn serve(&self) -> Server {
        self.serve_with(&["serve", "--listen", "127.0.0.1:0"])
    }

    fn serve_with(&self, args: &[&str]) -> Server {
        Server::start(&mut self.cmd(args))
    }
}

/// A running `elrio serve`, stopped when dropped.
struct Server {
    child: Child,
    addr: String,
}

impl Server {
    /// Starts `command`, an `elrio serve`, and waits until it listens.
    fn start(command: &mut Command) -> Self {
        let mut child = command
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
        Self { child, addr }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An HTTP answer.
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&self.body)))
    }
}

impl Server {
    fn request(&self, method: &str, path: &str) -> Answer {
        self.request_with(method, path, &[])
    }

    fn get_with(&self, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.request_with("GET", path, headers)
    }

    fn request_with(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        let more: String = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect();
        let mut s = TcpStream::connect(&self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\nConnection: close\r\n{more}\r\n",
            self.addr
        )
        .unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        parse_answer(&raw)
    }

    fn get(&self, path: &str) -> Answer {
        self.request("GET", path)
    }
}

fn parse_answer(raw: &[u8]) -> Answer {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("an HTTP answer");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    let mut body = raw[split + 4..].to_vec();
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v == "chunked");
    if chunked {
        body = dechunk(&body);
    }
    Answer {
        status,
        headers,
        body,
    }
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = raw.windows(2).position(|w| w == b"\r\n") else {
            return out;
        };
        let size = usize::from_str_radix(String::from_utf8_lossy(&raw[..eol]).trim(), 16).unwrap();
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&raw[eol + 2..eol + 2 + size]);
        raw = &raw[eol + 2 + size + 2..];
    }
}

/// One Server-Sent Events message, with when it arrived.
#[derive(Debug, Clone)]
struct Message {
    at: Instant,
    event: String,
    id: Option<String>,
    data: String,
}

impl Server {
    /// Sends a GET and passes on each line of the answer's body as it
    /// arrives, with when. The channel closes when the answer ends.
    fn lines(&self, path: &str, extra: &str) -> mpsc::Receiver<(Instant, String)> {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{extra}Connection: close\r\n\r\n",
            self.addr
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(s);
            let mut chunked = false;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line
                    .to_ascii_lowercase()
                    .starts_with("transfer-encoding: chunked")
                {
                    chunked = true;
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut text = String::new();
            loop {
                let mut piece = Vec::new();
                if chunked {
                    let mut size = String::new();
                    if r.read_line(&mut size).unwrap_or(0) == 0 {
                        return;
                    }
                    let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    piece.resize(n + 2, 0);
                    if r.read_exact(&mut piece).is_err() {
                        return;
                    }
                    piece.truncate(n);
                } else if r.read_until(b'\n', &mut piece).unwrap_or(0) == 0 {
                    return;
                }
                text.push_str(&String::from_utf8_lossy(&piece));
                while let Some(eol) = text.find('\n') {
                    let line = text[..eol].trim_end_matches('\r').to_owned();
                    text.drain(..=eol);
                    if tx.send((Instant::now(), line)).is_err() {
                        return;
                    }
                }
            }
        });
        rx
    }

    /// Opens a stream and passes on each message as it arrives. The
    /// channel closes when the server ends the stream.
    fn stream(&self, path: &str, last_event_id: Option<&str>) -> mpsc::Receiver<Message> {
        let extra = format!(
            "Accept: text/event-stream\r\n{}",
            last_event_id.map_or(String::new(), |id| format!("Last-Event-ID: {id}\r\n"))
        );
        let lines = self.lines(path, &extra);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut frame: Vec<String> = Vec::new();
            for (at, line) in lines {
                if !line.is_empty() {
                    frame.push(line);
                    continue;
                }
                let mut m = Message {
                    at,
                    event: "message".into(),
                    id: None,
                    data: String::new(),
                };
                for f in frame.drain(..) {
                    if let Some(v) = f.strip_prefix("event:") {
                        m.event = v.trim().to_owned();
                    } else if let Some(v) = f.strip_prefix("id:") {
                        m.id = Some(v.trim().to_owned());
                    } else if let Some(v) = f.strip_prefix("data:") {
                        m.data.push_str(v.trim_start());
                    }
                }
                if !m.data.is_empty() && tx.send(m).is_err() {
                    return;
                }
            }
        });
        rx
    }
}

/// Every message of a stream, until the server ends it.
fn all(rx: &mpsc::Receiver<Message>, limit: Duration) -> Vec<Message> {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(m) => out.push(m),
            Err(mpsc::RecvTimeoutError::Disconnected) => return out,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("the stream did not end within {limit:?}")
            }
        }
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[test]
fn elrio_serve_listens_only_on_this_machine_by_default() {
    let sb = Sandbox::new("toy");
    let server = sb.serve_with(&["serve"]);
    assert_eq!(
        server.addr, "127.0.0.1:8080",
        "the default address is this machine's own, on port 8080"
    );
    assert_eq!(server.get("/api/v1/runs").status, 200);
}

#[test]
fn an_unknown_run_is_not_found() {
    let sb = Sandbox::new("toy");
    let server = sb.serve();
    let id = "01JAAAAAAAAAAAAAAAAAAAAAAA";
    let a = server.get(&format!("/api/v1/runs/{id}"));
    assert_eq!(a.status, 404);
    assert!(
        a.json()["error"].as_str().unwrap().contains(id),
        "{}",
        a.json()
    );
    let bad = server.get("/api/v1/runs/not-a-run");
    assert_eq!(bad.status, 400);
    assert!(bad.json()["error"].as_str().unwrap().contains("not-a-run"));
    assert_eq!(server.get("/api/v1/nothing-here").status, 404);
}

#[test]
fn nothing_can_be_changed_through_the_api() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let before = sb.elrio(&["--json", "status", "--run", &run]).stdout;
    assert!(!before.is_empty(), "status reports the run");
    let server = sb.serve();
    let launch_paths = ["/api/v1/runs"];
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        for path in [
            "/api/v1/runs",
            "/api/v1/launches/preview",
            &format!("/api/v1/runs/{run}"),
            "/api/v1/pipelines",
            "/anything",
        ] {
            let a = server.request(method, path);
            if method == "POST" && path == "/api/v1/launches/preview" {
                // A preview changes nothing, so it needs no --allow-launch;
                // without a JSON body it is still refused.
                assert_eq!(a.status, 415, "{method} {path}");
                continue;
            }
            if method == "POST" && launch_paths.contains(&path) {
                // Starting runs is the one change, and it is off by default.
                assert_eq!(a.status, 403, "{method} {path}");
                assert!(
                    a.json()["error"]
                        .as_str()
                        .unwrap()
                        .contains("launching is off")
                );
                continue;
            }
            if method == "POST" && path == "/api/v1/pipelines" {
                // Adding a pipeline version is the other change, also off by
                // default.
                assert_eq!(a.status, 403, "{method} {path}");
                assert!(
                    a.json()["error"]
                        .as_str()
                        .unwrap()
                        .contains("adding pipelines is off")
                );
                continue;
            }
            assert_eq!(a.status, 405, "{method} {path}");
            assert_eq!(a.header("allow"), Some("GET, HEAD"));
            assert!(a.json()["error"].as_str().unwrap().contains("only reads"));
        }
    }
    assert_eq!(
        sb.elrio(&["--json", "status", "--run", &run]).stdout,
        before
    );
}

#[test]
fn a_build_without_the_interface_says_so() {
    let sb = Sandbox::new("toy");
    let empty = tempfile::tempdir().unwrap();
    let server = sb.serve_with(&[
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--ui",
        empty.path().to_str().unwrap(),
    ]);
    for path in ["/", "/runs/01JAAAAAAAAAAAAAAAAAAAAAAA"] {
        let page = server.get(path);
        assert_eq!(page.status, 200);
        let html = String::from_utf8_lossy(&page.body);
        assert!(
            html.contains("The interface was not built"),
            "{path}: {html}"
        );
        assert!(html.contains("pnpm --filter ui build"));
    }
    assert_eq!(
        server.get("/api/v1/runs").status,
        200,
        "the API still answers"
    );
}

#[test]
fn the_interface_is_served_for_its_own_addresses() {
    let sb = Sandbox::new("toy");
    let ui = tempfile::tempdir().unwrap();
    std::fs::create_dir(ui.path().join("assets")).unwrap();
    std::fs::write(
        ui.path().join("index.html"),
        "<!doctype html><title>pages</title>",
    )
    .unwrap();
    std::fs::write(ui.path().join("assets/app-1a2b.js"), "console.log(1)").unwrap();
    std::fs::write(sb.path("secret.txt"), "secret").unwrap();
    let server = sb.serve_with(&[
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--ui",
        ui.path().to_str().unwrap(),
    ]);
    for path in ["/", "/runs/01JAAAAAAAAAAAAAAAAAAAAAAA", "/files/abc"] {
        let page = server.get(path);
        assert_eq!(
            String::from_utf8_lossy(&page.body),
            "<!doctype html><title>pages</title>"
        );
        assert_eq!(page.header("cache-control"), Some("no-cache"));
    }
    let js = server.get("/assets/app-1a2b.js");
    assert_eq!(
        js.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert!(js.header("cache-control").unwrap().contains("immutable"));
    assert_eq!(js.body, b"console.log(1)");
    let escape = server.get("/../secret.txt");
    assert!(!String::from_utf8_lossy(&escape.body).contains("secret"));
}

#[test]
fn the_api_lists_runs_newest_first() {
    let sb = Sandbox::new("toy");
    let first = sb.run();
    let second = sb.run_with(&["--reuse-from", &first]);
    let server = sb.serve();
    let a = server.get("/api/v1/runs");
    assert_eq!(a.status, 200);
    let runs = a.json();
    let ids: Vec<&str> = runs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [second.as_str(), first.as_str()]);
    assert_eq!(runs[0]["state"], "succeeded");
    assert_eq!(runs[0]["steps"]["total"], 3);
    assert_eq!(
        runs[0]["steps"]["reused"], 3,
        "the second run reuses every step"
    );
    assert_eq!(runs[0]["reuse_from"], first.as_str());
    assert_eq!(runs[1]["reuse_from"], Value::Null);
    assert_eq!(runs[1]["steps"]["done"], 3);
    let page = server
        .get(&format!("/api/v1/runs?before={second}&limit=10"))
        .json();
    assert_eq!(page.as_array().unwrap().len(), 1);
    assert_eq!(page[0]["run_id"], first.as_str());
    // How many there are, which a page cannot say, and those at one state.
    let counts = server.get("/api/v1/runs/counts").json();
    assert_eq!(counts["total"], 2);
    assert_eq!(counts["succeeded"], 2);
    assert_eq!(counts["failed"], 0);
    let failed = server.get("/api/v1/runs?state=failed").json();
    assert_eq!(failed, serde_json::json!([]));
    let ended = server
        .get("/api/v1/runs?state=succeeded&limit=1&before=TOY-DRAFT-2")
        .json();
    assert_eq!(ended[0]["run_id"], first.as_str());
    let wrong = server.get("/api/v1/runs?state=fine");
    assert_eq!(wrong.status, 400);
    let why = wrong.json()["error"].to_string();
    assert!(why.contains("running, succeeded, failed"), "{why}");
}

#[test]
fn the_api_narrows_the_list_of_runs_and_orders_it() {
    let sb = Sandbox::new("toy");
    let added = sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    assert!(added.status.success());
    let first = sb.run_with(&["--project", "ATLAS", "--title", "Batch 3 & more"]);
    let second = sb.run();
    let server = sb.serve();
    let started = server.get("/api/v1/runs").json()[0]["started_ms"].clone();
    for (asked, want) in [
        ("", vec![&second, &first]),
        ("order=started", vec![&first, &second]),
        ("order=-name", vec![&second, &first]),
        ("order=project", vec![&first, &second]),
        ("project=-&project=ATLAS", vec![&second, &first]),
        (
            "state=failed&state=succeeded&pipeline=toy&pipeline=other",
            vec![&second, &first],
        ),
        ("project=ATLAS", vec![&first]),
        (&format!("run={first}"), vec![&first]),
        (&format!("run={first}&run={second}"), vec![&second, &first]),
        (
            &format!("run={first}&run={second}&project=-"),
            vec![&second],
        ),
        (&format!("run={first}&sign_off=accepted"), vec![]),
        ("project=-", vec![&second]),
        ("pipeline=toy", vec![&second, &first]),
        (
            "pipeline=toy&version=draft&search=batch%203%20%26",
            vec![&first],
        ),
        ("pipeline=toy&version=1.0", vec![]),
        ("search=toy-draft-2", vec![&second]),
        ("sign_off=none&state=succeeded", vec![&second, &first]),
        ("sign_off=accepted", vec![]),
        ("started_by=operator", vec![&second, &first]),
        ("started_by=web_page", vec![]),
        (&format!("started_from={started}"), vec![&second]),
        (&format!("started_until={started}"), vec![&first]),
    ] {
        let runs = server.get(&format!("/api/v1/runs?{asked}")).json();
        let runs = runs.as_array().unwrap();
        let ids: Vec<&str> = runs.iter().map(|r| r["run_id"].as_str().unwrap()).collect();
        assert_eq!(ids, want, "{asked}");
        // The counts are of the same runs.
        let counts = server.get(&format!("/api/v1/runs/counts?{asked}")).json();
        assert_eq!(counts["total"], want.len(), "{asked}");
    }
    let later = server.get("/api/v1/runs?skip=1&limit=1").json();
    assert_eq!(later[0]["run_id"], first.as_str());
    let counts = server.get("/api/v1/runs/counts?project=ATLAS").json();
    assert_eq!(
        counts["projects"],
        serde_json::json!({ "-": 1, "ATLAS": 1 })
    );
    let choices = server.get("/api/v1/runs/choices").json();
    assert_eq!(choices["pipelines"][0]["name"], "toy");
    assert_eq!(choices["started_by"][0]["key"], "operator");
    for (wrong, why) in [
        ("order=best", "name, title"),
        ("order=newest", "name, title"),
        ("order=took&order=name", "only once"),
        ("limit=many", "whole number"),
        ("run=TOY-1", "not a run id"),
        ("sign_off=maybe", "accepted, rejected"),
        ("version=1.0", "give the pipeline too"),
    ] {
        let answer = server.get(&format!("/api/v1/runs?{wrong}"));
        assert_eq!(answer.status, 400, "{wrong}");
        let said = answer.json()["error"].to_string();
        assert!(said.contains(why), "{wrong}: {said}");
    }
}

#[test]
fn the_api_lists_projects_and_finds_a_run_by_its_number() {
    let sb = Sandbox::new("toy");
    assert!(
        sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"])
            .status
            .success()
    );
    let first = sb.run();
    let second = sb.run_with(&["--project", "ATLAS", "--title", "Batch 3"]);
    let server = sb.serve();
    let view = server.get("/api/v1/runs/TOY-DRAFT-2").json();
    assert_eq!(view["run_id"], second.as_str());
    assert_eq!(view["number"], "TOY-DRAFT-2");
    assert_eq!(view["project"], "ATLAS");
    assert_eq!(view["title"], "Batch 3");
    let unfiled = server.get("/api/v1/runs/TOY-DRAFT-1").json();
    assert_eq!(unfiled["run_id"], first.as_str());
    assert!(unfiled["project"].is_null(), "{unfiled:#}");
    let atlas = server.get("/api/v1/runs?project=ATLAS").json();
    assert_eq!(atlas.as_array().unwrap().len(), 1);
    assert_eq!(atlas[0]["number"], "TOY-DRAFT-2");
    let projects = server.get("/api/v1/projects").json();
    assert_eq!(projects.as_array().unwrap().len(), 1, "{projects:#}");
    assert_eq!(projects[0]["key"], "ATLAS");
    assert_eq!(projects[0]["name"], "Tumour atlas");
    assert_eq!(projects[0]["runs"], 1);
    let missing = server.get("/api/v1/runs/TOY-DRAFT-9");
    assert_eq!(missing.status, 404);
    assert!(
        missing.json()["error"]
            .as_str()
            .unwrap()
            .contains("TOY-DRAFT-9")
    );
}

#[test]
fn the_api_shows_a_run_as_elrio_status_does() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let status: Value =
        serde_json::from_slice(&sb.elrio(&["--json", "status", "--run", &run]).stdout).unwrap();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["run_id"], status["run_id"]);
    assert_eq!(view["status"], status["status"]);
    assert_eq!(view["reason"], status["reason"]);
    let steps = status["steps"].as_object().unwrap();
    assert_eq!(view["steps"].as_object().unwrap().len(), steps.len());
    for (name, state) in steps {
        assert_eq!(&view["steps"][name]["state"], state, "{name}");
    }
    assert_eq!(view["inputs"]["total"], status["sources"]["total"]);
    let count = &view["steps"]["count"];
    assert_eq!(count["group"], "count");
    assert!(count["key"].is_null());
    assert_eq!(count["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(count["attempts"][0]["outcome"], "succeeded");
}

#[test]
fn each_attempt_records_the_machine_it_ran_on() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let machine = &view["steps"]["count"]["attempts"][0]["usage"]["machine"];
    assert_eq!(machine["os"], std::env::consts::OS, "{machine}");
    assert_eq!(machine["emulated"], false, "{machine}");
    assert!(
        machine["platform"].as_str().unwrap().contains('/'),
        "{machine}"
    );
}

/// A page that follows a run hears that a step waits for a machine, and that
/// it no longer does: neither is in the run's history.
#[test]
fn a_step_waiting_for_a_machine_reaches_an_open_stream() {
    let sb = Sandbox::new("toy");
    let mut run = sb
        .cmd(&["run", "spec.json", "--workers"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let id = loop {
        let out = sb.elrio(&["runs", "--json"]).stdout;
        let runs: Value = serde_json::from_slice(&out).unwrap_or_default();
        if let Some(id) = runs[0]["run_id"].as_str() {
            break id.to_owned();
        }
        assert!(Instant::now() < deadline, "the run never started");
        std::thread::sleep(Duration::from_millis(50));
    };
    let server = sb.serve();
    let rx = server.stream(&format!("/api/v1/runs/{id}/events"), None);
    let next = || -> Vec<String> {
        loop {
            let m = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("the stream says who waits");
            if m.event == "waiting" {
                let w: Value = serde_json::from_str(&m.data).unwrap();
                return serde_json::from_value(w["steps"].clone()).unwrap();
            }
        }
    };
    // `repeat` and `transform` can be queued one after the other.
    while next().is_empty() {}
    let mut worker = sb
        .cmd(&["worker"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    while !next().is_empty() {}
    run.wait().unwrap();
    let _ = worker.kill();
    worker.wait().unwrap();
}

#[test]
fn a_step_finishing_reaches_an_open_stream() {
    let sb = Sandbox::new("toy");
    // `repeat` waits until the stream has shown it started, so it finishes
    // while the stream is open however slow the machine is.
    let gate = testkit::Gate::new(sb.dir.path());
    sb.set_repeat(&format!(
        "toytool use --hold-until {} {{outputs.out}} && toytool repeat in/words.txt 1 {{outputs.out}}",
        gate.path()
    ));
    let (mut run, id) = sb.spawn_run();
    let server = sb.serve();
    let rx = server.stream(&format!("/api/v1/runs/{id}/events"), None);
    let deadline = Instant::now() + Duration::from_secs(60);
    let next_entry = |what: &str| -> (Message, Value) {
        loop {
            let m = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("{what}"));
            if m.event != "entry" {
                continue;
            }
            let e: Value = serde_json::from_str(&m.data).unwrap();
            if e["event"]["step"] == "repeat" {
                return (m, e);
            }
        }
    };
    while next_entry("the stream shows repeat starting").1["event"]["type"] != "task_started" {}
    gate.open();
    let (m, e) = loop {
        let (m, e) = next_entry("repeat succeeds while the stream is open");
        if e["event"]["type"] == "task_succeeded" {
            break (m, e);
        }
    };
    // Recorded after the gate opened, so it can only have come live; the
    // bound only rules out an answer that waits for something else first.
    let late_ms = now_ms() - e["ts_ms"].as_i64().unwrap() - m.at.elapsed().as_millis() as i64;
    assert!(
        late_ms < 15_000,
        "arrived {late_ms} ms after it was recorded"
    );
    assert_eq!(m.id.as_deref(), Some(e["seq"].to_string().as_str()));
    run.wait().unwrap();
    let rest = all(&rx, Duration::from_secs(30));
    assert!(
        rest.iter().any(|m| m.data.contains("\"run_finished\"")),
        "the stream ends with the run"
    );
}

#[test]
fn reconnecting_misses_nothing() {
    let sb = Sandbox::new("toy");
    let id = sb.run();
    let server = sb.serve();
    let path = format!("/api/v1/runs/{id}/events");
    let whole: Vec<String> = all(&server.stream(&path, None), Duration::from_secs(30))
        .into_iter()
        .filter(|m| m.event == "entry")
        .map(|m| m.id.unwrap())
        .collect();
    assert!(whole.len() > 5, "{whole:?}");
    let k = whole.len() / 2;
    let after: Vec<String> = all(
        &server.stream(&path, Some(&whole[k])),
        Duration::from_secs(30),
    )
    .into_iter()
    .filter(|m| m.event == "entry")
    .map(|m| m.id.unwrap())
    .collect();
    assert_eq!(after, whole[k + 1..]);
    assert_eq!(
        server
            .get(&format!(
                "/api/v1/runs/{}/events",
                "01JAAAAAAAAAAAAAAAAAAAAAAA"
            ))
            .status,
        404
    );
}

/// The JSON lines of a finished answer.
fn json_lines(server: &Server, path: &str) -> Vec<Value> {
    let a = server.get(path);
    assert_eq!(a.status, 200, "{}", String::from_utf8_lossy(&a.body));
    String::from_utf8_lossy(&a.body)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn a_fanned_out_steps_address_has_its_sample() {
    let sb = Sandbox::new("fanout");
    let run = sb.run();
    let server = sb.serve();
    let api = json_lines(
        &server,
        &format!("/api/v1/runs/{run}/steps/count/alpha/log"),
    );
    let cli: Vec<Value> = String::from_utf8_lossy(
        &sb.elrio(&["--json", "logs", "count[alpha]", "--run", &run])
            .stdout,
    )
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .collect();
    assert_eq!(api, cli, "the same lines as elrio logs --json");
    assert_eq!(api.last().unwrap()["type"], "end");
    let readings = server
        .get(&format!("/api/v1/runs/{run}/steps/count/alpha/readings"))
        .json();
    assert_eq!(readings["step"], "count[alpha]");
    assert_eq!(
        server
            .get(&format!("/api/v1/runs/{run}/steps/count/omega/log"))
            .status,
        404
    );
}

#[test]
fn an_ended_steps_saved_log_is_served_whole() {
    let sb = Sandbox::new("toy");
    sb.set_repeat(
        "toytool say stdout hello && toytool say stderr warn && toytool repeat in/words.txt 1 {outputs.out}",
    );
    let run = sb.run();
    let server = sb.serve();
    let lines = json_lines(&server, &format!("/api/v1/runs/{run}/steps/repeat/log"));
    let text = |stream: &str| -> String {
        lines
            .iter()
            .filter(|l| l["type"] == "output" && l["stream"] == stream)
            .map(|l| l["text"].as_str().unwrap())
            .collect()
    };
    assert_eq!(text("stdout"), "hello\n");
    assert_eq!(text("stderr"), "warn\n");
    assert_eq!(lines.last().unwrap()["type"], "end");
    assert_eq!(lines.last().unwrap()["complete"], true);
    let only = json_lines(
        &server,
        &format!("/api/v1/runs/{run}/steps/repeat/log?stream=stderr"),
    );
    assert!(
        only.iter()
            .all(|l| l["type"] != "output" || l["stream"] == "stderr")
    );
}

#[test]
fn a_running_steps_log_is_followed() {
    let sb = Sandbox::new("toy");
    // `repeat` prints its first line, then waits until the follower has
    // shown it, so the rest can only arrive by following.
    let gate = testkit::Gate::new(sb.dir.path());
    sb.set_repeat(&format!(
        "toytool say stdout one && toytool use --hold-until {} {{outputs.out}} && \
         toytool say --every-ms 1000 stdout two three four && toytool repeat in/words.txt 1 {{outputs.out}}",
        gate.path()
    ));
    let (mut run, id) = sb.spawn_run();
    let server = sb.serve();
    let rx = server.lines(
        &format!("/api/v1/runs/{id}/steps/repeat/log?follow=true"),
        "",
    );
    let mut words = Vec::new();
    let mut ended = false;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (at, line) = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(got) => got,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the log never ended: {words:?}"),
        };
        let l: Value = serde_json::from_str(&line).unwrap();
        if l["type"] == "output" {
            if let Some(ts) = l["ts_ms"].as_i64() {
                // Generous: what matters is that lines come while the step
                // runs, which the gate already ensures.
                let late = now_ms() - ts - at.elapsed().as_millis() as i64;
                assert!(
                    late < 15_000,
                    "{line} arrived {late} ms after it left the machine"
                );
            }
            let text = l["text"].as_str().unwrap();
            words.extend(text.split_whitespace().map(str::to_owned));
            if words == ["one"] {
                gate.open();
            }
        }
        if l["type"] == "end" {
            ended = true;
        }
    }
    run.wait().unwrap();
    assert!(ended, "the answer ends with the attempt");
    assert_eq!(words, ["one", "two", "three", "four"]);
}

#[test]
fn a_steps_readings_are_served_over_time() {
    let sb = Sandbox::new("toy");
    sb.set_repeat("toytool use --memory-mb 20 --hold-ms 12000 {outputs.out}");
    let run = sb.run();
    let server = sb.serve();
    let r = server
        .get(&format!("/api/v1/runs/{run}/steps/repeat/readings"))
        .json();
    let readings = r["readings"].as_array().unwrap();
    assert!(readings.len() >= 2, "a reading about every 5 seconds: {r}");
    let ts: Vec<i64> = readings
        .iter()
        .map(|x| x["ts_ms"].as_i64().unwrap())
        .collect();
    assert!(ts.windows(2).all(|w| w[0] < w[1]), "in order: {ts:?}");
    assert!(readings.iter().all(|x| x["reading"].is_object()));
    assert!(r["requested"].is_object(), "what it asked for: {r}");
}

fn count_output(view: &Value) -> String {
    let outputs = view["steps"]["count"]["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 1, "{outputs:?}");
    assert_eq!(outputs[0]["name"], "out");
    outputs[0]["digest"].as_str().unwrap().to_owned()
}

/// Someone overwrote a result in the bucket with as many other bytes.
#[test]
fn a_result_changed_in_s3_is_not_served() {
    let Some(sb) = Sandbox::new_s3("toy") else {
        eprintln!("skipped: set ELRIO_TEST_S3=1");
        return;
    };
    let run = sb.run();
    // A server on another machine, which has no copy of its own.
    let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
    c.args(["--store", sb.path("server").to_str().unwrap()])
        .args(["--db", &sb.db, "--cas", sb.cas.as_deref().unwrap()])
        .args(["serve", "--listen", "127.0.0.1:0"])
        .current_dir(sb.dir.path());
    let server = Server::start(&mut c);
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let good = server.get(&format!("/api/v1/files/{d}"));
    assert_eq!(good.status, 200);
    let hex = d.rsplit(':').next().unwrap();
    testkit::overwrite_s3(
        sb.cas.as_deref().unwrap(),
        hex,
        &"9".repeat(good.body.len()),
    );
    let bad = server.get(&format!("/api/v1/files/{d}"));
    assert_eq!(bad.status, 500, "{}", String::from_utf8_lossy(&bad.body));
}

#[test]
fn a_result_is_served_byte_for_byte() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let d = count_output(&view);
    let file = server.get(&format!("/api/v1/files/{d}"));
    assert_eq!(file.status, 200);
    let stored = sb.elrio(&["cat", &d]).stdout;
    assert_eq!(file.body, stored, "exactly the stored bytes");
    assert_eq!(
        file.header("content-length")
            .map(|l| l.parse::<usize>().unwrap()),
        Some(stored.len()),
        "with their size"
    );
    assert_eq!(view["steps"]["count"]["outputs"][0]["size"], stored.len());
    assert_eq!(
        server
            .get(&format!("/api/v1/files/{}", "0".repeat(64)))
            .status,
        404
    );
    assert_eq!(server.get("/api/v1/files/not-a-fingerprint").status, 400);
}

#[test]
fn a_folder_output_is_listed() {
    let sb = Sandbox::new("toy");
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(sb.path("spec.json")).unwrap()).unwrap();
    spec["steps"]["folder"] = serde_json::json!({
        "env": { "process": {} },
        "command": { "script": "mkdir -p {outputs.out} && toytool say stdout a > {outputs.out}/a.txt && toytool say stdout b > {outputs.out}/b.txt" },
        "outputs": { "out": { "path": "both", "kind": "dir" } }
    });
    std::fs::write(
        sb.path("spec.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    let run = sb.run();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let out = &view["steps"]["folder"]["outputs"][0];
    assert_eq!(out["kind"], "dir");
    let listing = server
        .get(&format!(
            "/api/v1/files/{}",
            out["digest"].as_str().unwrap()
        ))
        .json();
    let names: Vec<&str> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a.txt", "b.txt"]);
    let a = server.get(&format!(
        "/api/v1/files/{}",
        listing["entries"][0]["digest"].as_str().unwrap()
    ));
    assert_eq!(a.body, b"a\n", "an entry can be opened");
}

#[test]
fn a_result_is_traced_back_to_its_source() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let p = server
        .get(&format!("/api/v1/files/{d}/provenance?recursive=true"))
        .json();
    let cli: Value = serde_json::from_slice(
        &sb.elrio(&["--json", "provenance", &d, "--recursive"])
            .stdout,
    )
    .unwrap();
    assert_eq!(p, cli, "as elrio provenance --json");
    let mut chain = Vec::new();
    let mut at = &p;
    loop {
        let producers = at["producers"].as_array().unwrap();
        if producers.is_empty() {
            chain.push("source".to_owned());
            break;
        }
        chain.push(producers[0]["step"].as_str().unwrap().to_owned());
        let inputs = producers[0]["inputs"].as_object().unwrap();
        at = &inputs.values().next().unwrap()["items"][0]["provenance"];
    }
    assert_eq!(chain, ["count", "transform", "repeat", "source"]);
}

#[test]
fn a_download_from_a_local_store() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let a = server.get(&format!("/api/v1/files/{d}/download"));
    assert_eq!(a.status, 200);
    assert_eq!(
        a.body,
        sb.elrio(&["cat", &d]).stdout,
        "exactly the stored bytes"
    );
    assert_eq!(
        a.header("content-disposition"),
        Some(format!("attachment; filename=\"{d}\"").as_str()),
        "saved under its fingerprint"
    );
}

/// Fetches an `http://host:port/path?query` URL.
fn fetch(url: &str) -> Answer {
    let rest = url
        .strip_prefix("http://")
        .expect("a plain http URL (LocalStack)");
    let (host, path) = rest.split_at(rest.find('/').unwrap());
    let mut s = TcpStream::connect(host).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    parse_answer(&raw)
}

#[test]
fn a_download_from_an_s3_store() {
    let Some(sb) = Sandbox::new_s3("toy") else {
        return; // needs ELRIO_TEST_S3 (LocalStack); CI sets it
    };
    let run = sb.run();
    let server = sb.serve();
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let a = server.get(&format!("/api/v1/files/{d}/download"));
    assert_eq!(a.status, 307, "a redirect to S3");
    let link = a.header("location").unwrap().to_owned();
    assert!(
        link.contains(&d.to_string()),
        "a link for that one file: {link}"
    );
    assert!(
        link.contains("X-Amz-Expires=900"),
        "valid for 15 minutes: {link}"
    );
    let file = fetch(&link);
    assert_eq!(file.status, 200, "{}", String::from_utf8_lossy(&file.body));
    assert_eq!(
        file.body,
        sb.elrio(&["cat", &d]).stdout,
        "exactly the stored bytes"
    );
    // S3 is told the name to save it under, within what the link signs.
    let named = server.get(&format!("/api/v1/files/{d}/download?name=my%20counts.txt"));
    let file = fetch(named.header("location").unwrap());
    assert_eq!(file.status, 200, "{}", String::from_utf8_lossy(&file.body));
    assert_eq!(
        file.header("content-disposition"),
        Some("attachment; filename=\"my counts.txt\"")
    );
}

#[test]
fn looking_at_a_result_in_s3_does_not_copy_it_to_the_server() {
    let Some(sb) = Sandbox::new_s3("toy") else {
        return; // needs ELRIO_TEST_S3 (LocalStack); CI sets it
    };
    let run = sb.run();
    // The server machine has a disk of its own, as on AWS.
    let store = sb.path("server");
    let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
    c.args(["--store", store.to_str().unwrap(), "--db", &sb.db])
        .args(["--cas", sb.cas.as_deref().unwrap()])
        .args(["serve", "--listen", "127.0.0.1:0"])
        .current_dir(sb.dir.path());
    let server = Server::start(&mut c);
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let a = server.get(&format!("/api/v1/files/{d}"));
    assert_eq!(a.status, 200);
    assert_eq!(a.body, sb.elrio(&["cat", &d]).stdout, "the stored bytes");
    let hex = d.rsplit(':').next().unwrap();
    let here = Command::new("find")
        .args([store.to_str().unwrap(), "-name", hex])
        .output()
        .unwrap();
    let here = String::from_utf8_lossy(&here.stdout);
    assert_eq!(here, "", "a copy was left on the server's disk");
}

/// A page asks for the list every 2 seconds for as long as it is open.
#[test]
fn asking_for_the_runs_again_does_not_read_their_histories_again() {
    let mut sb = Sandbox::new("toy");
    let run = sb.run();
    // As long a history as a run of some 500 samples has.
    testkit::sql(
        &sb.db,
        &format!(
            "INSERT INTO elrio_events (run_id, ts_ms, kind, payload)
             SELECT '{run}', n, 'task_ready', jsonb_build_object(
               'type', 'task_ready', 'step', 'more[s' || n || ']', 'task_hash',
               (SELECT payload->>'task_hash' FROM elrio_events WHERE kind = 'task_ready' LIMIT 1))
             FROM generate_series(1, 2000) n"
        ),
    );
    let relay = testkit::outage::Relay::new(&sb.db);
    let direct = std::mem::replace(&mut sb.db, relay.url().to_owned());
    let server = sb.serve();
    let read = || {
        let before = relay.answered();
        let runs = server.get("/api/v1/runs").json();
        (runs, relay.answered() - before)
    };
    let (runs, _) = read();
    assert_eq!(runs[0]["steps"]["pending"], 2000, "{runs}");
    let deadline = Instant::now() + Duration::from_secs(60);
    // Until no entry can still appear among those it has read.
    let quiet = loop {
        let (again, bytes) = read();
        assert_eq!(again, runs);
        if bytes < 5_000 {
            break bytes;
        }
        assert!(Instant::now() < deadline, "each answer read {bytes} bytes");
        std::thread::sleep(Duration::from_secs(1));
    };
    // What is new shows at once, for as little.
    testkit::sql(
        &direct,
        &format!(
            "INSERT INTO elrio_events (run_id, ts_ms, kind, payload) VALUES
             ('{run}', 1, 'run_titled', '{{\"type\": \"run_titled\", \"title\": \"Batch 3\"}}')"
        ),
    );
    let (runs, bytes) = read();
    assert_eq!(runs[0]["title"], "Batch 3");
    assert!(bytes < quiet + 5_000, "{bytes}");
}

#[test]
fn every_endpoint_is_in_the_openapi_document() {
    let sb = Sandbox::new("fanout");
    let run = sb.run();
    // A catalogue version, for the pipeline's own address.
    let pipeline = sb.path("catalogue/fanout");
    copy_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fanout"),
        &pipeline,
    );
    std::fs::rename(pipeline.join("spec.json"), pipeline.join("pipeline.json")).unwrap();
    let added = sb.elrio(&[
        "pipelines",
        "add",
        "fanout",
        pipeline.to_str().unwrap(),
        "--version",
        "1.0",
    ]);
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let analysis = sb.elrio(&["analyses", "add", "Batch 3 quantification"]);
    assert!(
        analysis.status.success(),
        "{}",
        String::from_utf8_lossy(&analysis.stderr)
    );
    let project = sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    assert!(
        project.status.success(),
        "{}",
        String::from_utf8_lossy(&project.stderr)
    );
    let server = sb.serve();
    let doc = server.get("/api/v1/openapi.json").json();
    let checked_in: Value = serde_json::from_slice(
        &std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/openapi.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        doc, checked_in,
        "the served document is schema/openapi.json"
    );
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let digest = view["steps"]["count[alpha]"]["outputs"][0]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let paths = doc["paths"].as_object().unwrap();
    assert!(paths.len() >= 10, "{:?}", paths.keys());
    for (path, item) in paths {
        if item.get("get").is_none() {
            // Only the launch endpoints are not GETs; their tests are in agent.rs.
            assert!(item.get("post").is_some(), "{path} is a GET or a POST");
            continue;
        }
        if path == "/api/v1/folders" || path == "/api/v1/tables/from-folder" {
            // Each needs an S3 folder (agent.rs); without one it says so.
            let a = server.get(path);
            assert_eq!(a.status, 400, "{path}");
            continue;
        }
        if path.ends_with("/view") {
            // This result is a table: neither a picture nor a report.
            let a = server.get(&path.replace("{digest}", &digest));
            assert_eq!(a.status, 415, "{path}");
            assert!(item["get"]["responses"]["415"].is_object(), "{path}");
            continue;
        }
        if path.contains("{build}") || path.contains("{run_id}") {
            // A build, and a launch that waited for its images, have their
            // own tests (pixi.rs, agent.rs); here there is none, and the
            // answer says so.
            let a = server.get(
                &path
                    .replace("{build}", "01KCZ3M9Q8T0V7Y4W2N6R5P1HX")
                    .replace("{run_id}", &run),
            );
            assert_eq!(a.status, 404, "{path}");
            assert!(String::from_utf8_lossy(&a.body).contains("no "), "{path}");
            continue;
        }
        let step = if path.contains("{sample}") {
            "count"
        } else {
            "report"
        };
        let real = path
            .replace("{run}", &run)
            .replace("{step}", step)
            .replace("{sample}", "alpha")
            .replace("{digest}", &digest)
            .replace("{name}", "fanout")
            .replace("{version}", "1.0")
            .replace("{analysis}", "1")
            .replace("{key}", "ATLAS")
            .replace("{other}", &run);
        let a = server.get(&real);
        assert!(
            matches!(a.status, 200 | 307),
            "{path} answers: {} {}",
            a.status,
            String::from_utf8_lossy(&a.body)
        );
    }
    let missing = server.get("/api/v1/undocumented");
    assert_eq!(missing.status, 404);
    assert!(
        missing.json()["error"]
            .as_str()
            .unwrap()
            .contains("no API address")
    );
}

/// The toy pipeline with a last step that keeps its input as it is, a side
/// file that no step reads, and a folder of which one file is read.
fn toy_with_side_results() -> Sandbox {
    Sandbox::with("toy", |spec| {
        spec["steps"]["repeat"]["outputs"]["notes"] = json!({ "path": "logs/notes.html" });
        spec["steps"]["repeat"]["outputs"]["parts"] = json!({ "path": "parts", "kind": "dir" });
        spec["steps"]["repeat"]["command"] = json!({ "script":
            "toytool repeat {inputs.src} {params.times} {outputs.out} && \
             mkdir -p {outputs.parts}/deep out/logs && \
             echo notes > {outputs.notes} && \
             echo one > {outputs.parts}/deep/one.txt" });
        spec["steps"]["same"] = json!({
            "env": { "process": {} },
            "command": { "script": "toytool concat {outputs.kept} {inputs.src} && toytool concat {outputs.one} {inputs.one}" },
            "inputs": {
                "src": { "from": "steps.count.outputs.out" },
                "one": { "from": "steps.repeat.outputs.parts/deep/one.txt" }
            },
            "outputs": { "kept": { "path": "kept.csv" }, "one": { "path": "one.txt" } }
        });
    })
}

#[test]
fn a_runs_outputs_have_their_file_names_and_say_which_no_other_step_read() {
    let sb = toy_with_side_results();
    let run = sb.run();
    let view = sb.serve().get(&format!("/api/v1/runs/{run}")).json();
    let outputs = |step: &str| -> Vec<(String, String, bool)> {
        view["steps"][step]["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["name"].as_str().unwrap().to_owned(),
                    o["file_name"].as_str().unwrap().to_owned(),
                    o["read_by_a_step"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    let o = |name: &str, file: &str, read| (name.to_owned(), file.to_owned(), read);
    assert_eq!(
        outputs("repeat"),
        [
            o("notes", "notes.html", false),
            o("out", "repeated.txt", true),
            // A step read one file inside it, two folders down.
            o("parts", "parts", true),
        ]
    );
    // `same` gives back the very bytes it read, and is still an end result.
    assert_eq!(outputs("count"), [o("out", "counts.txt", true)]);
    assert_eq!(
        outputs("same"),
        [o("kept", "kept.csv", false), o("one", "one.txt", false)]
    );
}

#[test]
fn a_folder_inside_a_folder_output_is_listed_too() {
    let sb = toy_with_side_results();
    let run = sb.run();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let parts = view["steps"]["repeat"]["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "parts")
        .unwrap();
    // Down to the file, whose own size is known at any depth.
    let mut entry = parts.clone();
    let mut depth = 0;
    while entry["kind"] == "dir" {
        let listing = server
            .get(&format!(
                "/api/v1/files/{}",
                entry["digest"].as_str().unwrap()
            ))
            .json();
        entry = listing["entries"][0].clone();
        depth += 1;
    }
    assert!(depth > 1, "the fixture has a folder in its folder");
    let file = server.get(&format!(
        "/api/v1/files/{}",
        entry["digest"].as_str().unwrap()
    ));
    assert_eq!(
        file.header("content-length"),
        Some(entry["size"].to_string().as_str())
    );
}

#[test]
fn a_run_of_a_file_alone_has_no_graph() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let graph = server.get(&format!("/api/v1/runs/{run}/graph"));
    assert_eq!(graph.json(), json!({ "nodes": [], "edges": [] }));
    let unknown = "/api/v1/runs/01ARZ3NDEKTSV4RRFFQ69G5FAV/graph";
    assert_eq!(server.get(unknown).status, 404);
}

#[test]
fn a_run_says_what_went_into_it() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let view = sb.serve().get(&format!("/api/v1/runs/{run}")).json();
    let inputs = view["sources"].as_array().unwrap();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert_eq!(inputs[0]["name"], "words");
    assert!(
        inputs[0]["location"]
            .as_str()
            .unwrap()
            .ends_with("data/words.txt"),
        "{inputs:?}"
    );
    assert_eq!(inputs[0]["digest"].as_str().unwrap().len(), 64);
    assert!(inputs[0]["size"].as_u64().unwrap() > 0);
    // The settings its steps ran with, and the software: none here, as the
    // toy runs programs of this machine.
    assert_eq!(
        view["settings"]["repeat"],
        json!({ "times": 3 }),
        "{view:#}"
    );
    assert_eq!(view["settings"]["count"], json!({}));
    assert_eq!(
        view["steps"]["repeat"]["program"],
        json!({ "type": "process" })
    );
    // One that differs from row to row has no one value.
    let sb = Sandbox::new("fanout");
    let run = sb.run();
    let view = sb.serve().get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["settings"]["transform"], json!({ "runs": null }));
}

#[test]
fn a_files_history_says_what_the_file_was_called() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    let p = server.get(&format!("/api/v1/files/{d}/provenance")).json();
    assert_eq!(p["producers"][0]["file_name"], "counts.txt", "{p:#}");
}

/// A picture and a report are sent as what they are, and sealed off from
/// elrio; anything else is not sent this way at all.
#[test]
fn a_report_is_sent_as_a_page_that_has_no_login_and_no_way_out() {
    let sb = Sandbox::with("toy", |spec| {
        spec["steps"]["count"]["command"] = json!({ "script":
            "toytool count {inputs.src} {outputs.out} && \
             echo '<!-- made by toy --> <!DOCTYPE html><script>1</script>' > {outputs.report} && \
             echo '<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>' > {outputs.plot} && \
             echo 'a table, <html> and all' > {outputs.words}" });
        for (name, path) in [
            ("report", "report.txt"),
            ("plot", "plot.svg"),
            ("words", "words.html"),
        ] {
            spec["steps"]["count"]["outputs"][name] = json!({ "path": path });
        }
    });
    let run = sb.run();
    let server = sb.serve();
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let file = |name: &str| {
        let outputs = view["steps"]["count"]["outputs"].as_array().unwrap();
        let o = outputs.iter().find(|o| o["name"] == name).unwrap();
        o["digest"].as_str().unwrap().to_owned()
    };
    for (name, kind) in [
        // By what it holds: this one is called report.txt.
        ("report", "text/html; charset=utf-8"),
        ("plot", "image/svg+xml"),
    ] {
        let a = server.get(&format!("/api/v1/files/{}/view", file(name)));
        assert_eq!(a.status, 200, "{name}");
        assert_eq!(a.header("content-type"), Some(kind));
        assert_eq!(a.header("x-content-type-options"), Some("nosniff"));
        let policy = a.header("content-security-policy").unwrap();
        let rules: Vec<&str> = policy.split(';').map(str::trim).collect();
        // `allow-same-origin` would give it the login.
        assert!(rules.contains(&"sandbox allow-scripts"), "{policy}");
        assert!(rules.contains(&"default-src 'none'"), "{policy}");
        assert!(!policy.contains("http"), "no other site: {policy}");
        // The page asks for the bytes first, and learns that it may show them.
        let plain = server.get(&format!("/api/v1/files/{}", file(name)));
        assert_eq!(
            plain.header("content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(plain.header("elrio-shown-as"), Some(kind));
        if name == "plot" {
            assert_eq!(plain.body, a.body);
        } else {
            // With a stand-in for the browser's storage before its own code,
            // and after its doctype, which has to come first.
            let (file, shown) = (
                String::from_utf8(plain.body).unwrap(),
                String::from_utf8(a.body.clone()).unwrap(),
            );
            let (before, after) = file.split_once("html>").unwrap();
            assert!(shown.starts_with(&format!("{before}html><script>for(")));
            assert!(shown.ends_with(&format!("</script>{after}")), "{shown}");
        }
        assert_eq!(a.header("connection-allowlist"), Some("()"));
        // Opened as a whole page, it could pose as elrio.
        assert_eq!(a.header("vary"), Some("sec-fetch-dest"));
        let path = format!("/api/v1/files/{}/view", file(name));
        for (to, status) in [("iframe", 200), ("image", 200), ("document", 400)] {
            let a = server.get_with(&path, &[("sec-fetch-dest", to)]);
            assert_eq!(a.status, status, "{name} for {to}");
        }
    }
    let words = file("words");
    assert_eq!(
        server.get(&format!("/api/v1/files/{words}/view")).status,
        415,
        "its name ends in .html, and it is not a page"
    );
    let plain = server.get(&format!("/api/v1/files/{words}"));
    assert_eq!(plain.header("elrio-shown-as"), None);
}

#[test]
fn a_download_is_saved_under_the_name_it_is_asked_for_by() {
    let sb = Sandbox::new("toy");
    let run = sb.run();
    let server = sb.serve();
    let d = count_output(&server.get(&format!("/api/v1/runs/{run}")).json());
    for (asked, saved) in [
        ("counts.txt", "counts.txt"),
        // Nothing that could end the header's quotes or leave the folder.
        ("a%22%3B%20b.txt", "a__ b.txt"),
        ("..%2F..%2Fx.sh", "_.._x.sh"),
        ("t%C3%A9l%0D%0Ax", "t_l__x"),
    ] {
        let a = server.get(&format!("/api/v1/files/{d}/download?name={asked}"));
        assert_eq!(a.status, 200);
        assert_eq!(
            a.header("content-disposition"),
            Some(format!("attachment; filename=\"{saved}\"").as_str())
        );
    }
}

#[test]
fn the_api_names_a_reused_steps_source_run() {
    let sb = Sandbox::new("toy");
    let first = sb.run();
    let second = sb.run_with(&["--reuse-from", &first]);
    let server = sb.serve();
    let run = server.get(&format!("/api/v1/runs/{second}")).json();
    assert_eq!(run["reuse_from"], first.as_str());
    assert_eq!(run["steps"]["repeat"]["state"], "reused");
    assert_eq!(run["steps"]["repeat"]["reused_from"], first.as_str());
    // With the name that people know it by, and in the order they ran.
    assert_eq!(run["numbers"][&first], "TOY-DRAFT-1");
    assert_eq!(
        run["order"],
        serde_json::json!(["repeat", "transform", "count"])
    );
    let own = server.get(&format!("/api/v1/runs/{first}")).json();
    assert_eq!(own["steps"]["repeat"]["reused_from"], Value::Null);
}
