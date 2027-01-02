//! Driving elrio from an agent: who started a run, launching through the
//! API, and the MCP server (ARCHITECTURE.md §15).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// A copy of the toy fixture, with its `pipelines/` folder, and its own
/// database and store.
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        sb.add("count");
        sb
    }

    /// Adds `pipelines/<name>` to the catalogue as version 1.0.
    fn add(&self, name: &str) {
        let out = self.elrio(&[
            "pipelines",
            "add",
            name,
            &format!("./pipelines/{name}"),
            "--version",
            "1.0",
        ]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// An absolute path, as an agent gives it.
    fn abs(&self, rel: &str) -> String {
        self.path(rel).to_str().unwrap().to_owned()
    }

    fn write_pipeline(&self, name: &str, spec: &Value) {
        let dir = self.path(&format!("pipelines/{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pipeline.json"),
            serde_json::to_vec_pretty(spec).unwrap(),
        )
        .unwrap();
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.path("store").to_str().unwrap(),
            "--db",
            &self.db,
        ])
        .args(args)
        .current_dir(self.dir.path())
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.elrio(args);
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Runs the toy pipeline `count` and returns its report.
    fn launch(&self, extra: &[&str]) -> Value {
        let mut args = vec![
            "run",
            "count",
            "--samplesheet",
            "data/samples.csv",
            "--header",
            "data/words.txt",
            "--json",
        ];
        args.extend_from_slice(extra);
        self.json(&args)
    }

    /// Starts `elrio serve` on a free port of this machine.
    fn serve(&self, extra: &[&str]) -> Server {
        self.serve_on(extra, "run-dir")
    }

    /// `elrio serve` on the server machine whose own files (`ELRIO_RUN_DIR`)
    /// are in `machine`.
    fn serve_on(&self, extra: &[&str], machine: &str) -> Server {
        let mut args = vec!["serve", "--listen", "127.0.0.1:0"];
        args.extend_from_slice(extra);
        Server::start(self.cmd(&args).env("ELRIO_RUN_DIR", self.path(machine)))
    }

    /// A pipeline whose one step holds for `ms` milliseconds.
    fn slow_pipeline(&self, ms: u32) {
        self.write_pipeline(
            "slow",
            &json!({
                "scheme": 1,
                "inputs": { "words": {} },
                "steps": {
                    "hold": {
                        "env": { "process": {} },
                        "command": { "script": format!("toytool use --hold-ms {ms} {{outputs.out}}") },
                        "inputs": { "src": { "from": "inputs.words" } },
                        "outputs": { "out": { "path": "out.txt" } }
                    }
                }
            }),
        );
        self.add("slow");
    }
}

/// A running `elrio serve`, stopped when dropped.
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

struct Answer {
    status: u16,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&self.body)))
    }

    fn error(&self) -> String {
        self.json()["error"].as_str().unwrap_or_default().to_owned()
    }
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

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Sends one request with the given extra headers and body.
    fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Answer {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
            head.push_str(&format!("Host: {}\r\n", self.addr));
        }
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        parse_answer(&raw)
    }

    fn get(&self, path: &str) -> Answer {
        self.send("GET", path, &[], "")
    }

    fn post(&self, path: &str, body: &Value) -> Answer {
        self.send(
            "POST",
            path,
            &[("Content-Type", "application/json")],
            &body.to_string(),
        )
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
    let chunked = lines.any(|l| l.eq_ignore_ascii_case("transfer-encoding: chunked"));
    let mut body = raw[split + 4..].to_vec();
    if chunked {
        let mut out = Vec::new();
        let mut rest = body.as_slice();
        while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
            let size =
                usize::from_str_radix(String::from_utf8_lossy(&rest[..eol]).trim(), 16).unwrap();
            if size == 0 {
                break;
            }
            out.extend_from_slice(&rest[eol + 2..eol + 2 + size]);
            rest = &rest[eol + 2 + size + 2..];
        }
        body = out;
    }
    Answer { status, body }
}

/// Waits until `elrio runs` shows the run ended, and returns its row.
fn wait_for_end(sb: &Sandbox, run: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let runs = sb.json(&["runs", "--json"]);
        if let Some(r) = runs.as_array().unwrap().iter().find(|r| r["run_id"] == run)
            && r["state"] != "running"
        {
            return r.clone();
        }
        assert!(Instant::now() < deadline, "run {run} did not end: {runs:#}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn preview_body(sb: &Sandbox) -> Value {
    json!({
        "pipeline": "count",
        "options": {
            "samplesheet": sb.abs("data/samples.csv"),
            "header": sb.abs("data/words.txt")
        }
    })
}

/// A launch of `count` with an empty header and a samplesheet naming a
/// file that is not there.
fn bad_preview_body(sb: &Sandbox) -> Value {
    std::fs::write(sb.path("data/empty.txt"), "").unwrap();
    std::fs::write(
        sb.path("data/bad.csv"),
        "sample,text\nfirst,words.txt\nsecond,gone.txt\n",
    )
    .unwrap();
    json!({
        "pipeline": "count",
        "options": {
            "samplesheet": sb.abs("data/bad.csv"),
            "header": sb.abs("data/empty.txt")
        }
    })
}

#[test]
fn a_preview_lists_every_problem_with_its_input() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let a = server.post("/api/v1/launches/preview", &bad_preview_body(&sb));
    assert_eq!(a.status, 422, "{}", String::from_utf8_lossy(&a.body));
    let v = a.json();
    assert!(v["error"].as_str().unwrap().contains("2 problems"), "{v:#}");
    assert_eq!(
        v["problems"],
        json!([
            { "input": "header", "message": format!("{} is empty", sb.abs("data/empty.txt")) },
            {
                "samplesheet": "samples",
                "key": "second",
                "message": format!("second's text file {} cannot be found", sb.abs("data/gone.txt"))
            }
        ])
    );
    // Nothing was kept to start.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn an_agents_preview_reports_the_same_problems() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let body = bad_preview_body(&sb);
    let api = server.post("/api/v1/launches/preview", &body).json();
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let r = mcp.call("preview_launch", body);
    assert_eq!(r["problems"], api["problems"], "{r:#}");
    assert!(r.get("preview").is_none(), "{r:#}");
}

#[test]
fn a_built_samplesheet_is_kept_with_the_run() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let csv = format!(
        "sample,text\nfirst,{}\nsecond,{}\n",
        sb.abs("data/words.txt"),
        sb.abs("data/more.txt")
    );
    let p = server.post(
        "/api/v1/launches/preview",
        &json!({
            "pipeline": "count",
            "options": { "header": sb.abs("data/words.txt") },
            "tables": { "samplesheet": csv }
        }),
    );
    assert_eq!(p.status, 200, "{}", String::from_utf8_lossy(&p.body));
    assert_eq!(p.json()["keys"]["samples"], json!(["first", "second"]));
    let a = server.post("/api/v1/runs", &json!({ "preview": p.json()["preview"] }));
    assert_eq!(a.status, 201, "{}", String::from_utf8_lossy(&a.body));
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    // The run names where the samplesheet was kept, by its fingerprint, and
    // the store holds exactly that text.
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    let kept = view["samplesheets"]["samples"]
        .as_str()
        .unwrap_or_else(|| panic!("{view:#}"));
    let digest = kept
        .rsplit('/')
        .next()
        .unwrap()
        .strip_suffix(".csv")
        .unwrap();
    assert_eq!(
        String::from_utf8(sb.elrio(&["cat", digest]).stdout).unwrap(),
        csv
    );
    // A samplesheet given both ways is refused.
    let both = server.post(
        "/api/v1/launches/preview",
        &json!({
            "pipeline": "count",
            "options": { "header": sb.abs("data/words.txt"), "samplesheet": sb.abs("data/samples.csv") },
            "tables": { "samplesheet": csv }
        }),
    );
    assert_eq!(both.status, 400);
}

/// A pipeline whose table can be built from a folder of FASTQ files.
fn reads_pipeline(sb: &Sandbox) {
    sb.write_pipeline(
        "reads",
        &json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "files": ["fastq"], "from_folder": "fastq" } },
            "steps": {
                "count": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"] },
                    "inputs": { "src": { "from": "row.fastq" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    sb.add("reads");
}

#[test]
fn an_agent_builds_a_table_from_a_folder() {
    let Some(folder) = s3_folder() else { return };
    let sb = Sandbox::new();
    reads_pipeline(&sb);
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let built = mcp.call(
        "table_from_folder",
        json!({ "pipeline": "reads", "location": format!("{folder}reads/") }),
    );
    assert_eq!(built["table"], "samples", "{built:#}");
    assert_eq!(built["columns"][0]["name"], "sample");
    assert_eq!(
        built["rows"],
        json!([{ "key": "S1", "files": [format!("{folder}reads/S1_1.fastq.gz")] }])
    );
    let api = server
        .get(&format!(
            "/api/v1/tables/from-folder?pipeline=reads&option=samplesheet&location={folder}reads/"
        ))
        .json();
    assert_eq!(api, built);
}

#[test]
fn a_table_built_from_a_folder_of_over_1000_files_has_every_one() {
    let names: Vec<String> = (0..1003).map(|n| format!("P{n:04}_1.fastq.gz")).collect();
    let objects: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"@r"[..])).collect();
    let Some(folder) = s3_folder_of(&objects) else {
        return;
    };
    let sb = Sandbox::new();
    reads_pipeline(&sb);
    let server = sb.serve(&[]);
    let a = server.get(&format!(
        "/api/v1/tables/from-folder?pipeline=reads&location={folder}"
    ));
    assert_eq!(a.status, 200, "{}", a.error());
    let rows = a.json()["rows"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1003);
    assert_eq!(rows[1002]["key"], "P1002");
    // Browsing still shows 1,000, and says how many it left out.
    let v = server
        .get(&format!("/api/v1/folders?location={folder}"))
        .json();
    assert_eq!(v["files"].as_array().unwrap().len(), 1000);
    assert_eq!(v["not_listed"], 3);
}

#[test]
fn a_table_is_built_from_a_folder_only_where_its_pipeline_allows() {
    let sb = Sandbox::new();
    reads_pipeline(&sb);
    let server = sb.serve(&[]);
    // count's table does not say from_folder.
    let a = server.get("/api/v1/tables/from-folder?pipeline=count&location=s3://lab/batch/");
    assert_eq!(a.status, 400);
    assert!(a.error().contains("from_folder"), "{}", a.error());
    // The listing says which tables allow it.
    let listed = server.get("/api/v1/pipelines").json();
    let option = |name: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()["versions"][0]["options"][0]
            .clone()
    };
    assert_eq!(option("reads")["from_folder"], "fastq");
    assert!(option("count").get("from_folder").is_none());
}

#[test]
fn a_run_started_from_the_web_page_says_so_and_names_no_person() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let p = server.post("/api/v1/launches/preview", &preview_body(&sb));
    assert_eq!(p.status, 200, "{}", String::from_utf8_lossy(&p.body));
    assert_eq!(p.json()["can_start"], true);
    let a = server.post(
        "/api/v1/runs",
        &json!({ "preview": p.json()["preview"], "started_by": { "type": "web_page" } }),
    );
    assert_eq!(a.status, 201, "{}", String::from_utf8_lossy(&a.body));
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(
        view["started_by"],
        json!({ "type": "web_page" }),
        "{view:#}"
    );
    assert!(view["approved_by"].is_null(), "{view:#}");
    // No request was made of a person: this was a person's own start.
    assert_eq!(server.get("/api/v1/requests").json(), json!([]));
}

// ---- Who started a run, and run ids chosen in advance ----

#[test]
fn a_run_from_the_command_line_is_started_by_the_operator() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs[0]["started_by"], json!({ "type": "operator" }));
}

#[test]
fn a_history_from_before_started_by_still_reads() {
    let old = json!({
        "type": "run_started",
        "plan_hash": "0".repeat(64),
        "engine_version": "0.1.0",
        "executor": "local",
        "bindings": {}
    });
    let e: core_types::event::Event = serde_json::from_value(old.clone()).unwrap();
    let core_types::event::Event::RunStarted { started_by, .. } = &e else {
        panic!("{e:?}")
    };
    assert_eq!(*started_by, None);
    assert_eq!(serde_json::to_value(&e).unwrap(), old);
}

#[test]
fn a_run_can_be_given_its_id() {
    let sb = Sandbox::new();
    let id = core_types::ids::RunId::new().to_string();
    let report = sb.launch(&["--run-id", &id, "--started-by-agent", "tester"]);
    assert_eq!(report["run_id"], id);
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(
        runs[0]["started_by"],
        json!({ "type": "agent", "name": "tester" })
    );
}

#[test]
fn a_used_run_id_is_refused() {
    let sb = Sandbox::new();
    let id = core_types::ids::RunId::new().to_string();
    sb.launch(&["--run-id", &id]);
    let out = sb.elrio(&[
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--run-id",
        &id,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already in the history"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---- The API ----

#[test]
fn the_api_lists_pipelines_as_elrio_pipelines_does() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let a = server.get("/api/v1/pipelines");
    assert_eq!(a.status, 200);
    assert_eq!(a.json(), sb.json(&["pipelines", "--json"]));
}

/// A folder on this machine with a batch in it, as a person might have.
fn batch_on_disk(sb: &Sandbox) -> String {
    let batch = sb.path("batch one");
    std::fs::create_dir_all(batch.join("reads")).unwrap();
    std::fs::create_dir_all(batch.join(".cache")).unwrap();
    std::fs::write(batch.join("samples.csv"), "sample,text\n").unwrap();
    std::fs::write(batch.join(".DS_Store"), "x").unwrap();
    std::fs::write(batch.join("reads/S1_1.fastq.gz"), "@r").unwrap();
    std::os::unix::fs::symlink(batch.join("reads"), batch.join("linked")).unwrap();
    std::os::unix::fs::symlink(batch.join("nowhere"), batch.join("broken")).unwrap();
    batch.display().to_string()
}

/// `location` as a query parameter.
fn asked(location: &str) -> String {
    location.replace(' ', "%20")
}

#[test]
fn a_folder_on_this_machine_is_listed_when_programs_may_start_runs() {
    let sb = Sandbox::new();
    let batch = batch_on_disk(&sb);
    let server = sb.serve(&["--allow-launch"]);
    assert_eq!(
        server.get("/api/v1/permissions").json()["local_files"],
        true
    );
    let want = json!({
        "location": format!("{batch}/"),
        "folders": [format!("{batch}/linked/"), format!("{batch}/reads/")],
        "files": [{ "name": "samples.csv", "location": format!("{batch}/samples.csv"), "size": 12 }],
        // The link that leads nowhere.
        "not_listed": 1,
    });
    // With and without the slash at the end.
    for location in [batch.clone(), format!("{batch}/")] {
        let a = server.get(&format!("/api/v1/folders?location={}", asked(&location)));
        assert_eq!(a.status, 200, "{}", a.error());
        assert_eq!(a.json(), want);
    }
    for (location, why) in [
        (format!("{batch}/samples.csv"), "is a file"),
        (format!("{batch}/gone/"), "No such file"),
        ("batch/".into(), "whole path"),
    ] {
        let a = server.get(&format!("/api/v1/folders?location={}", asked(&location)));
        assert_eq!(a.status, 400, "{location}");
        assert!(a.error().contains(why), "{location}: {}", a.error());
    }
}

#[test]
fn a_path_may_start_at_the_home_folder() {
    let sb = Sandbox::new();
    batch_on_disk(&sb);
    let home = sb.path("batch one");
    let mut command = sb.cmd(&["serve", "--listen", "127.0.0.1:0", "--allow-launch"]);
    let server = Server::start(
        command
            .env("ELRIO_RUN_DIR", sb.path("run-dir"))
            .env("HOME", &home),
    );
    for location in ["~", "~/"] {
        let a = server.get(&format!("/api/v1/folders?location={location}"));
        assert_eq!(a.status, 200, "{}", a.error());
        assert_eq!(a.json()["location"], format!("{}/", home.display()));
    }
    std::fs::write(home.join("header.txt"), "a header of mine\n").unwrap();
    let mut body = preview_body(&sb);
    body["options"]["header"] = json!("~/header.txt");
    let p = server.post("/api/v1/launches/preview", &body);
    assert_eq!(p.status, 200, "{}", p.error());
    let files = p.json()["files"].clone();
    let header = files
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["input"] == "header")
        .unwrap()
        .clone();
    assert!(
        header["location"]
            .as_str()
            .unwrap()
            .ends_with("batch one/header.txt"),
        "{header}"
    );
}

#[test]
fn a_table_is_built_from_a_folder_on_this_machine() {
    let sb = Sandbox::new();
    let batch = batch_on_disk(&sb);
    reads_pipeline(&sb);
    let server = sb.serve(&["--allow-launch"]);
    let a = server.get(&format!(
        "/api/v1/tables/from-folder?pipeline=reads&location={}/reads",
        asked(&batch)
    ));
    assert_eq!(a.status, 200, "{}", a.error());
    let built = a.json();
    assert_eq!(built["location"], format!("{batch}/reads/"));
    let read = format!("{batch}/reads/S1_1.fastq.gz");
    assert_eq!(built["rows"], json!([{ "key": "S1", "files": [read] }]));
    // Its rows are ones a run accepts.
    let p = server.post(
        "/api/v1/launches/preview",
        &json!({ "pipeline": "reads", "tables": { "samplesheet": format!("sample,fastq\nS1,{read}\n") } }),
    );
    assert_eq!(p.status, 200, "{}", p.error());
    assert_eq!(p.json()["files"][0]["size"], 2);
}

#[test]
fn a_table_built_from_a_folder_says_which_value_a_column_starts_with() {
    let sb = Sandbox::new();
    let batch = batch_on_disk(&sb);
    sb.write_pipeline(
        "stranded",
        &json!({
            "scheme": 1,
            "tables": { "samples": {
                "key": "sample",
                "files": ["fastq"],
                "from_folder": "fastq",
                "accepts": { "strandedness": ["auto", "reverse"] },
                "prefill": { "strandedness": "auto" }
            } },
            "steps": {
                "count": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"] },
                    "inputs": { "src": { "from": "row.fastq" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    sb.add("stranded");
    let server = sb.serve(&["--allow-launch"]);
    let a = server.get(&format!(
        "/api/v1/tables/from-folder?pipeline=stranded&location={}/reads",
        asked(&batch)
    ));
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(
        a.json()["columns"][2],
        json!({ "name": "strandedness", "kind": "value", "choices": ["auto", "reverse"], "prefill": "auto" })
    );
}

#[test]
fn a_table_is_not_built_without_a_file_that_cannot_be_read() {
    let sb = Sandbox::new();
    let batch = batch_on_disk(&sb);
    reads_pipeline(&sb);
    let server = sb.serve(&["--allow-launch"]);
    let reads = PathBuf::from(&batch).join("reads");
    let build = || {
        server.get(&format!(
            "/api/v1/tables/from-folder?pipeline=reads&location={}/reads",
            asked(&batch)
        ))
    };
    // What holds no reads makes no row anyway.
    std::os::unix::fs::symlink("/mnt/away/notes.txt", reads.join("notes.txt")).unwrap();
    assert_eq!(build().status, 200);
    // A sample on a disk that isn't connected.
    let link = reads.join("S3_1.fastq.gz");
    std::os::unix::fs::symlink("/mnt/away/S3_1.fastq.gz", &link).unwrap();
    let a = build();
    assert_eq!(a.status, 400);
    assert!(a.error().contains("S3_1.fastq.gz"), "{}", a.error());
    std::fs::remove_file(link).unwrap();
    assert_eq!(build().status, 200);
    // A name that JSON can't carry. macOS refuses to make one.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"S4\xff_1.fastq.gz");
        std::fs::write(reads.join(name), "@r").unwrap();
        let a = build();
        assert_eq!(a.status, 400);
        assert!(a.error().contains("S4"), "{}", a.error());
    }
}

#[test]
fn this_machines_folders_are_closed_to_other_sites_and_without_launching() {
    let sb = Sandbox::new();
    let batch = asked(&batch_on_disk(&sb));
    reads_pipeline(&sb);
    let paths = [
        format!("/api/v1/folders?location={batch}"),
        format!("/api/v1/tables/from-folder?pipeline=reads&location={batch}/reads"),
    ];
    let server = sb.serve(&["--allow-launch"]);
    for path in &paths {
        // A website can point its own name at this machine, and then its
        // pages may read the answers. The Host header still has that name.
        for header in [
            ("Host", "evil.example.com:8080"),
            ("Origin", "https://evil.example.com"),
            // A link or an embedded object on another site's page sends no
            // Origin, and tells that page whether the folder exists.
            ("Sec-Fetch-Site", "cross-site"),
            ("Sec-Fetch-Site", "same-site"),
        ] {
            let a = server.send("GET", path, &[header], "");
            assert_eq!(a.status, 403, "{path} {header:?}");
            assert!(!String::from_utf8_lossy(&a.body).contains("S1_1"));
        }
        assert_eq!(server.get(path).status, 200, "{path}");
        let own = server.send("GET", path, &[("Sec-Fetch-Site", "same-origin")], "");
        assert_eq!(own.status, 200, "{path}");
    }
    let server = sb.serve(&[]);
    assert_eq!(
        server.get("/api/v1/permissions").json()["local_files"],
        false
    );
    for path in &paths {
        let a = server.get(path);
        assert_eq!(a.status, 400, "{path}");
        assert!(a.error().contains("--allow-launch"), "{}", a.error());
    }
}

#[test]
fn an_agent_lists_only_s3_folders() {
    let sb = Sandbox::new();
    let batch = batch_on_disk(&sb);
    reads_pipeline(&sb);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    for (tool, args) in [
        ("list_folder", json!({ "location": batch })),
        (
            "table_from_folder",
            json!({ "pipeline": "reads", "location": format!("{batch}/reads/") }),
        ),
    ] {
        let r = mcp.call_raw(tool, args);
        assert_eq!(r["isError"], true, "{tool}: {r:#}");
        let said = text_of(&r);
        assert!(said.contains("only s3:// folders"), "{tool}: {said}");
    }
}

#[test]
fn a_launch_is_refused_unless_serve_allows_it() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    // A preview still works, so that the launch form can check inputs, and
    // says starting is off.
    let p = server.post("/api/v1/launches/preview", &preview_body(&sb));
    assert_eq!(p.status, 200, "{}", String::from_utf8_lossy(&p.body));
    assert_eq!(p.json()["can_start"], false);
    let a = server.post("/api/v1/runs", &json!({ "preview": p.json()["preview"] }));
    assert_eq!(a.status, 403);
    assert!(a.error().contains("launching is off"), "{}", a.error());
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn a_launch_from_another_site_is_refused() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let body = preview_body(&sb).to_string();
    let json_type = ("Content-Type", "application/json");
    for (what, headers) in [
        (
            "another site",
            vec![json_type, ("Origin", "https://example.com")],
        ),
        (
            "a name that is not this machine",
            vec![json_type, ("Host", "evil.example.com")],
        ),
        ("a form", vec![("Content-Type", "text/plain")]),
    ] {
        let a = server.send("POST", "/api/v1/launches/preview", &headers, &body);
        assert!(
            a.status == 403 || a.status == 415,
            "{what}: {} {}",
            a.status,
            a.error()
        );
    }
    // Its own origin is fine.
    let own = format!("http://{}", server.addr);
    let a = server.send(
        "POST",
        "/api/v1/launches/preview",
        &[json_type, ("Origin", &own)],
        &body,
    );
    assert_eq!(a.status, 200, "{}", a.error());
}

#[test]
fn a_preview_shows_the_keys_files_and_steps() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let a = server.post("/api/v1/launches/preview", &preview_body(&sb));
    assert_eq!(a.status, 200, "{}", a.error());
    let p = a.json();
    assert!(p["preview"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(p["pipeline"], "count");
    assert_eq!(p["keys"], json!({ "samples": ["first", "second"] }));
    let files: Vec<(&str, u64)> = p["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["input"].as_str().unwrap(), f["size"].as_u64().unwrap()))
        .collect();
    assert_eq!(files.len(), 3, "{p:#}");
    assert!(files.contains(&("header", 17)), "{files:?}");
    let steps = p["steps"].as_array().unwrap();
    assert!(
        steps.contains(&json!({ "step": "count", "count": 2 })),
        "{p:#}"
    );
    assert!(steps.contains(&json!({ "step": "report", "count": 1 })));
    // Nothing was started or recorded.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn a_preview_with_reuse_shows_what_would_be_reused() {
    let sb = Sandbox::new();
    let first = sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let mut body = preview_body(&sb);
    body["reuse"] = json!({ "reuse_from": first["run_id"] });
    let a = server.post("/api/v1/launches/preview", &body);
    assert_eq!(a.status, 200, "{}", a.error());
    let reuse = &a.json()["reuse"];
    assert_eq!(reuse["from_run"], first["run_id"]);
    assert_eq!(reuse["reused"], 3, "{reuse:#}");
}

#[test]
fn only_supported_pipelines_can_be_launched() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut body = preview_body(&sb);
    body["pipeline"] = json!("pipelines/count/pipeline.json");
    let a = server.post("/api/v1/launches/preview", &body);
    assert_eq!(a.status, 400, "{}", a.error());
    let mut body = preview_body(&sb);
    body["spec"] = json!({ "scheme": 1, "steps": {} });
    let a = server.post("/api/v1/launches/preview", &body);
    assert!(a.status == 400 || a.status == 422, "{}", a.status);
    let mut body = preview_body(&sb);
    body["pipeline"] = json!("nope");
    let a = server.post("/api/v1/launches/preview", &body);
    assert_eq!(a.status, 400);
    assert!(a.error().contains("no pipeline nope"), "{}", a.error());
    // A local folder is not in the catalogue, so it cannot be launched.
    body["pipeline"] = json!("./pipelines/count");
    let a = server.post("/api/v1/launches/preview", &body);
    assert_eq!(a.status, 400);
}

#[test]
fn an_agent_lists_projects_and_files_a_run_in_one() {
    let sb = Sandbox::new();
    let added = sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
    assert!(added.status.success());
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let mut mcp = Mcp::connect_answering(&url, "test-agent", Some("accept"));
    let projects = mcp.call("list_projects", json!({}));
    let keys: Vec<&str> = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["ATLAS"]);
    let p = mcp.call(
        "preview_launch",
        json!({
            "pipeline": "count",
            "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") },
            "project": "ATLAS",
            "title": "Batch 3"
        }),
    );
    assert_eq!(p["project"], "ATLAS", "{p:#}");
    assert_eq!(p["title"], "Batch 3");
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let run = started["run_id"].as_str().unwrap().to_owned();
    wait_for_end(&sb, &run);
    let runs = mcp.call("list_runs", json!({ "project": "ATLAS" }));
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["number"], "COUNT-1");
    assert_eq!(runs[0]["title"], "Batch 3");
    assert_eq!(runs[0]["page"], format!("{url}/runs/count-1"));
    let view = mcp.call("get_run", json!({ "run": "COUNT-1" }));
    assert_eq!(view["run_id"], run.as_str());
    assert_eq!(view["page"], format!("{url}/runs/count-1"));
    assert_eq!(
        view["steps"]["report"]["page"],
        format!("{url}/runs/count-1/steps/report")
    );
}

#[test]
fn a_launch_into_a_project_that_does_not_exist_is_refused_at_preview() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut body = preview_body(&sb);
    body["project"] = json!("NOPE");
    let a = server.post("/api/v1/launches/preview", &body);
    assert_eq!(a.status, 400, "{}", a.error());
    assert!(a.error().contains("no project NOPE"), "{}", a.error());
}

#[test]
fn an_agent_adds_a_project_and_titles_a_run_without_asking() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    // An app that cannot show a prompt: nothing here may need one.
    let mut mcp = Mcp::connect(&server.url(), "claude-desktop");
    let added = mcp.call(
        "add_project",
        json!({ "name": "Tumour atlas", "key": "ATLAS" }),
    );
    assert_eq!(added["key"], "ATLAS", "{added:#}");
    let titled = mcp.call("title_run", json!({ "run": "COUNT-1", "title": "Batch 3" }));
    assert_eq!(titled["title"], "Batch 3", "{titled:#}");
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs[0]["title"], "Batch 3");
    let projects = sb.json(&["projects", "--json"]);
    assert_eq!(projects[0]["key"], "ATLAS");
    // Each is recorded as the agent's, allowed by the rules.
    let requests = server.get("/api/v1/requests").json();
    let allowed: Vec<(&str, &str)> = requests
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["actions"][0].as_str().unwrap(),
                r["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(
        allowed.contains(&("add-project", "allowed")),
        "{requests:#}"
    );
    assert!(allowed.contains(&("title-run", "allowed")), "{requests:#}");
    let history = sb.json(&["status", "--run", "COUNT-1", "--json"]);
    assert_eq!(history["title"], "Batch 3");
}

#[test]
fn a_person_adds_a_project_and_titles_a_run_through_the_api() {
    let sb = Sandbox::new();
    let run = sb.launch(&[])["run_id"].as_str().unwrap().to_owned();
    let body = json!({ "name": "Tumour atlas", "key": "ATLAS" });
    // Off without --allow-launch, like starting runs.
    let off = sb.serve(&[]);
    assert_eq!(off.post("/api/v1/projects", &body).status, 403);
    drop(off);
    let server = sb.serve(&["--allow-launch"]);
    let added = server.post("/api/v1/projects", &body);
    assert_eq!(added.status, 201, "{}", added.error());
    assert_eq!(added.json()["key"], "ATLAS");
    let titled = server.post(
        "/api/v1/runs/COUNT-1/title",
        &json!({ "title": "Batch 3", "by": { "type": "web_page" } }),
    );
    assert_eq!(titled.status, 200, "{}", titled.error());
    assert_eq!(titled.json()["title"], "Batch 3");
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["number"], "COUNT-1");
    assert_eq!(view["title"], "Batch 3");
    // Who did it is in the run's history.
    let events = server.get(&format!("/api/v1/runs/{run}/events"));
    let raw = String::from_utf8_lossy(&events.body).into_owned();
    assert!(
        raw.contains(r#""type":"run_titled""#) && raw.contains(r#""by":{"type":"web_page"}"#),
        "{raw}"
    );
}

#[test]
fn a_person_files_a_run_through_the_api() {
    let sb = Sandbox::new();
    let run = sb.launch(&[])["run_id"].as_str().unwrap().to_owned();
    assert!(
        sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"])
            .status
            .success()
    );
    let body = json!({ "project": "ATLAS", "by": { "type": "web_page" } });
    // Off without --allow-launch, like starting runs.
    let off = sb.serve(&[]);
    assert_eq!(off.post("/api/v1/runs/COUNT-1/project", &body).status, 403);
    drop(off);
    let server = sb.serve(&["--allow-launch"]);
    let filed = server.post("/api/v1/runs/COUNT-1/project", &body);
    assert_eq!(filed.status, 200, "{}", filed.error());
    assert_eq!(filed.json()["project"], "ATLAS");
    assert_eq!(filed.json()["number"], "COUNT-1");
    let unknown = server.post(
        "/api/v1/runs/COUNT-1/project",
        &json!({ "project": "NOPE" }),
    );
    assert_eq!(unknown.status, 400, "{}", unknown.error());
    assert!(
        unknown.error().contains("no project NOPE"),
        "{}",
        unknown.error()
    );
    let out = server.post(
        "/api/v1/runs/COUNT-1/project",
        &json!({ "by": { "type": "web_page" } }),
    );
    assert_eq!(out.status, 200, "{}", out.error());
    assert_eq!(out.json()["project"], Value::Null);
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["number"], "COUNT-1");
    assert_eq!(view["project"], Value::Null);
    // Who did it is in the run's history.
    let events = server.get(&format!("/api/v1/runs/{run}/events"));
    let raw = String::from_utf8_lossy(&events.body).into_owned();
    assert!(
        raw.contains(r#""type":"run_filed""#) && raw.contains(r#""by":{"type":"web_page"}"#),
        "{raw}"
    );
}

#[test]
fn an_agents_filing_waits_for_a_persons_yes() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    assert!(
        sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"])
            .status
            .success()
    );
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let mut no = Mcp::connect_answering(&url, "claude-code", Some("decline"));
    let r = no.call_raw("file_run", json!({ "run": "COUNT-1", "project": "ATLAS" }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("nothing was filed"), "{r:#}");
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], Value::Null);
    let mut yes = Mcp::connect_answering(&url, "claude-code", Some("accept"));
    let r = yes.call_raw("file_run", json!({ "run": "COUNT-1", "project": "ATLAS" }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(
        text_of(&r).contains("COUNT-1 is now in project ATLAS"),
        "{r:#}"
    );
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs[0]["project"], "ATLAS");
    assert_eq!(runs[0]["number"], "COUNT-1");
    // Filing it where it already is asks nobody.
    let mut quiet = Mcp::connect(&url, "claude-desktop");
    let r = quiet.call_raw("file_run", json!({ "run": "COUNT-1", "project": "ATLAS" }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("already in project ATLAS"), "{r:#}");
    // Taking it out asks too.
    let r = yes.call_raw("file_run", json!({ "run": "COUNT-1" }));
    assert!(
        text_of(&r).contains("COUNT-1 is now in no project"),
        "{r:#}"
    );
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], Value::Null);
    let all = requests(&server);
    let states: Vec<(&str, &str)> = all
        .as_slice()
        .iter()
        .map(|r| {
            (
                r["actions"][0].as_str().unwrap(),
                r["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            ("file-run", "approved"),
            ("file-run", "approved"),
            ("file-run", "declined")
        ]
    );
    // The run's history names the agent, and the request who agreed.
    assert_eq!(
        all[1]["answered_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
    let run = sb.json(&["runs", "--json"])[0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let events = server.get(&format!("/api/v1/runs/{run}/events"));
    let raw = String::from_utf8_lossy(&events.body).into_owned();
    assert!(
        raw.contains(r#""by":{"type":"agent","name":"claude-code"}"#),
        "{raw}"
    );
}

#[test]
fn a_waiting_filing_is_approved_at_the_command_line() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    assert!(
        sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"])
            .status
            .success()
    );
    let server = sb.serve(&["--allow-launch"]);
    let api = server.url();
    let mut mcp = Mcp::connect(&api, "claude-desktop");
    let r = mcp.call_raw("file_run", json!({ "run": "COUNT-1", "project": "ATLAS" }));
    assert!(text_of(&r).contains("elrio approve"), "{r:#}");
    let request = r["structuredContent"]["request"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], Value::Null);
    let out = sb.elrio(&["approve", "--api", &api]);
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(
        listing.contains(&format!(
            "{request}  claude-desktop asks to file COUNT-1 in ATLAS"
        )),
        "{listing}"
    );
    let out = sb.elrio(&["approve", &request, "--api", &api]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Approved. COUNT-1 is now in project ATLAS.\n"
    );
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], "ATLAS");
}

#[test]
fn an_agent_adds_an_analysis_and_files_runs_in_it() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    // An app that cannot show a prompt: nothing here may need one.
    let mut mcp = Mcp::connect(&server.url(), "claude-desktop");
    let added = mcp.call("add_analysis", json!({ "name": "Batch 3 quantification" }));
    assert_eq!(added["number"], 1, "{added:#}");
    let filed = mcp.call(
        "file_run_in_analysis",
        json!({ "run": "COUNT-1", "analysis": 1 }),
    );
    assert_eq!(filed["analysis"], 1, "{filed:#}");
    let renamed = mcp.call(
        "rename_analysis",
        json!({ "analysis": 1, "name": "Batch 3, GENCODE 46" }),
    );
    assert_eq!(renamed["name"], "Batch 3, GENCODE 46", "{renamed:#}");
    let listed = mcp.call("list_analyses", json!({}));
    assert_eq!(listed["analyses"][0]["runs"], 1, "{listed:#}");
    let one = mcp.call("get_analysis", json!({ "analysis": 1 }));
    assert_eq!(one["runs"][0]["number"], "COUNT-1", "{one:#}");
    assert!(
        one["page"].as_str().unwrap().ends_with("/analyses/1"),
        "{one:#}"
    );
    let left = mcp.call("file_run_in_analysis", json!({ "run": "COUNT-1" }));
    assert_eq!(left["analysis"], Value::Null, "{left:#}");
    let actions: Vec<(String, String)> = requests(&server)
        .iter()
        .map(|r| {
            (
                r["actions"][0].as_str().unwrap().to_owned(),
                r["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    for a in ["add-analysis", "file-run-in-analysis", "rename-analysis"] {
        assert!(
            actions.contains(&(a.to_owned(), "allowed".to_owned())),
            "{a} in {actions:?}"
        );
    }
}

#[test]
fn an_agent_asks_before_an_analysis_changes_a_runs_project() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    for args in [
        &["projects", "add", "Tumour atlas", "--key", "ATLAS"][..],
        &[
            "analyses",
            "add",
            "Batch 3 quantification",
            "--project",
            "ATLAS",
        ][..],
    ] {
        assert!(sb.elrio(args).status.success(), "{args:?}");
    }
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let mut no = Mcp::connect_answering(&url, "claude-code", Some("decline"));
    let r = no.call_raw(
        "file_run_in_analysis",
        json!({ "run": "COUNT-1", "analysis": 1 }),
    );
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("nothing was filed"), "{r:#}");
    assert_eq!(sb.json(&["runs", "--json"])[0]["analysis"], Value::Null);
    let mut yes = Mcp::connect_answering(&url, "claude-code", Some("accept"));
    let r = yes.call_raw(
        "file_run_in_analysis",
        json!({ "run": "COUNT-1", "analysis": 1 }),
    );
    assert!(
        text_of(&r).contains("COUNT-1 is now in analysis 1, and so in project ATLAS"),
        "{r:#}"
    );
    let run = &sb.json(&["runs", "--json"])[0];
    assert_eq!(run["analysis"], 1);
    assert_eq!(run["project"], "ATLAS");
    // Moving the analysis out of its project asks too, and moves the run.
    let r = yes.call_raw("file_analysis", json!({ "analysis": 1 }));
    assert!(
        text_of(&r).contains("Analysis 1 is now in no project"),
        "{r:#}"
    );
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], Value::Null);
    let asked: Vec<Vec<String>> = requests(&server)
        .iter()
        .map(|r| {
            r["actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_owned())
                .collect()
        })
        .collect();
    assert_eq!(
        asked,
        [
            vec!["file-analysis".to_owned()],
            vec!["file-run-in-analysis".to_owned(), "file-run".to_owned()],
            vec!["file-run-in-analysis".to_owned(), "file-run".to_owned()],
        ]
    );
}

#[test]
fn a_launch_starts_the_previewed_run() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let p = server
        .post("/api/v1/launches/preview", &preview_body(&sb))
        .json();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 201, "{}", a.error());
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    let row = wait_for_end(&sb, &run);
    assert_eq!(row["state"], "succeeded", "{row:#}");
    assert_eq!(row["plan_hash"], p["plan_hash"]);
    assert_eq!(row["pipeline"], "count");
    assert_eq!(row["started_by"], json!({ "type": "operator" }));
}

/// Someone who is told that a run did not start will start it again, so it
/// must not start later by itself.
#[test]
fn a_launch_that_did_not_start_never_starts_later() {
    let mut sb = Sandbox::new();
    let relay = testkit::outage::Relay::new(&sb.db);
    let direct = std::mem::replace(&mut sb.db, relay.url().to_owned());
    let server = sb.serve(&["--allow-launch"]);
    let p = server
        .post("/api/v1/launches/preview", &preview_body(&sb))
        .json();
    // The database goes away just as the run is about to record its start.
    relay.cut_before("run_started");
    let a = std::thread::scope(|s| {
        let asked = s.spawn(|| server.post("/api/v1/runs", &json!({ "preview": p["preview"] })));
        let deadline = Instant::now() + Duration::from_secs(40);
        while !relay.has_cut() {
            assert!(Instant::now() < deadline, "the run never got that far");
            std::thread::sleep(Duration::from_millis(1));
        }
        relay.down();
        asked.join().unwrap()
    });
    assert_eq!(a.status, 503, "{}", a.error());
    assert!(a.error().contains("so it was stopped"), "{}", a.error());
    relay.up();
    // Longer than the longest pause before a run would connect again.
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(
        testkit::sql(&direct, "SELECT count(*) FROM elrio_events"),
        ["0"]
    );
}

/// Whoever hears nothing for a minute takes the launch for a failed one, and
/// starts it again.
#[test]
fn a_launch_that_is_slow_to_start_says_so_until_it_has() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&sb.db);
    let asked = Instant::now();
    let started = start_slow(&sb, &server);
    assert!(asked.elapsed() < Duration::from_secs(20), "it was slow");
    assert_eq!(started["starting"], true, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    let launch = || server.get(&format!("/api/v1/launches/{run}")).json();
    assert_eq!(launch()["state"], "starting", "{}", launch());
    assert_eq!(launch()["pipeline"], "slow");
    assert_eq!(launch()["message"], Value::Null);
    assert_eq!(server.get(&format!("/api/v1/runs/{run}")).status, 404);
    slow.end();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    assert_eq!(launch()["state"], "started", "{}", launch());
}

/// The server lost the database just as the run started, so it could not see
/// that it had.
#[test]
fn a_run_that_started_unseen_is_not_said_to_have_failed() {
    let mut sb = Sandbox::new();
    sb.slow_pipeline(10);
    let direct = sb.db.clone();
    let relay = testkit::outage::Relay::new(&direct);
    sb.db = relay.url().to_owned();
    let server = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&direct);
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    slow.end();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    // What the server records when it cannot tell for a minute.
    let failed = json!({ "type": "failed", "run_id": run, "message": "the run did not start" });
    testkit::sql(
        &direct,
        &format!(
            "INSERT INTO elrio_launch_events (run_id, ts_ms, payload)
             VALUES ('{run}', 1, '{failed}')"
        ),
    );
    let launch = server.get(&format!("/api/v1/launches/{run}")).json();
    assert_eq!(launch["state"], "started", "{launch}");
    assert_eq!(launch["message"], Value::Null, "{launch}");
}

/// The process ID of the `elrio run` that `serve` started as `run`.
fn process_of(run: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let out = Command::new("pgrep")
            .args(["-f", &format!("run-id {run}")])
            .output()
            .unwrap();
        let ids = String::from_utf8(out.stdout).unwrap();
        if let Some(id) = ids.lines().next() {
            return id.to_owned();
        }
        assert!(Instant::now() < deadline, "no process runs {run}");
    }
}

#[test]
fn a_launch_that_fails_after_a_slow_start_says_so_on_its_page() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&sb.db);
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // As when its machine runs out of memory.
    let killed = Command::new("kill")
        .args(["-9", &process_of(&run)])
        .status();
    assert!(killed.unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(20);
    let launch = loop {
        let l = server.get(&format!("/api/v1/launches/{run}")).json();
        if l["state"] != "starting" {
            break l;
        }
        assert!(Instant::now() < deadline, "still said to be starting: {l}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(launch["state"], "failed", "{launch}");
    let why = launch["message"].as_str().unwrap();
    assert!(why.contains("the run did not start"), "{why}");
    slow.end();
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

/// The run is a process of its own, so it may start after all.
#[test]
fn a_run_still_starting_when_serve_restarts_is_never_said_to_have_failed() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let first = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&sb.db);
    let run = start_slow(&sb, &first)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(first);
    let second = sb.serve(&["--allow-launch"]);
    let launch = || second.get(&format!("/api/v1/launches/{run}")).json();
    assert_eq!(launch()["state"], "starting", "{}", launch());
    let message = launch()["message"].as_str().unwrap().to_owned();
    assert!(message.contains("before you start it again"), "{message}");
    slow.end();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    assert_eq!(launch()["state"], "started", "{}", launch());
}

/// An agent told that its run "started" looks for it, finds none, and starts
/// it again.
#[test]
fn an_agent_is_told_that_its_run_is_still_starting() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&sb.db);
    // Its app asks the person, who says yes.
    let mut asked = Mcp::connect_answering(&server.url(), "claude-code", Some("accept"));
    let p = preview_through(&mut asked, &sb, None);
    let r = asked.call_raw("start_launch", json!({ "preview": p["preview"] }));
    assert_eq!(r["structuredContent"]["starting"], true, "{r:#}");
    assert!(text_of(&r).contains("starting"), "{r:#}");
    assert!(text_of(&r).contains("again"), "{r:#}");
    let first = r["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // A person approves it on the Requests page.
    let mut waits = Mcp::connect(&server.url(), "claude-desktop");
    let p = preview_through(&mut waits, &sb, None);
    let w = waits.call("start_launch", json!({ "preview": p["preview"] }));
    let request = w["request"].as_str().unwrap();
    let a = server.post(
        &format!("/api/v1/requests/{request}/answer"),
        &json!({ "approved": true, "by": { "type": "web_page" } }),
    );
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(a.json()["starting"], true, "{}", a.json());
    slow.end();
    assert_eq!(wait_for_end(&sb, &first)["state"], "succeeded");
}

/// `slow` with a quick step before the one that holds and one after it, all
/// started on `server`: the run's ID, once the long step is running.
fn start_chain(sb: &Sandbox, server: &Server) -> String {
    sb.write_pipeline(
        "slow",
        &json!({
            "scheme": 1,
            "inputs": { "words": {} },
            "steps": {
                "first": {
                    "env": { "process": {} },
                    "command": { "script": "toytool use --hold-ms 1 {outputs.out}" },
                    "inputs": { "src": { "from": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                },
                "hold": {
                    "env": { "process": {} },
                    "command": { "script": "echo aligning; toytool use --hold-ms 120000 {outputs.out}" },
                    "inputs": { "src": { "from": "steps.first.outputs.out" } },
                    "outputs": { "out": { "path": "out.txt" } }
                },
                "last": {
                    "env": { "process": {} },
                    "command": { "script": "toytool use --hold-ms 1 {outputs.out}" },
                    "inputs": { "src": { "from": "steps.hold.outputs.out" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    sb.add("slow");
    let run = start_slow(sb, server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/api/v1/runs/{run}/steps/hold/log");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !String::from_utf8_lossy(&server.get(&path).body).contains("aligning") {
        assert!(Instant::now() < deadline, "the long step never ran");
        std::thread::sleep(Duration::from_millis(200));
    }
    run
}

fn from_the_page() -> Value {
    json!({ "by": { "type": "web_page" } })
}

/// Someone started RNA-seq on the wrong samplesheet, and presses Stop.
#[test]
fn a_run_is_stopped_from_its_page() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let run = start_chain(&sb, &server);
    let asked = Instant::now();
    let a = server.post("/api/v1/runs/SLOW-1/stop", &from_the_page());
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(wait_for_end(&sb, &run)["state"], "cancelled");
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(20), "it took {took:?}");
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["stop"]["by"], json!({ "type": "web_page" }), "{view}");
    let history = server.get("/api/v1/runs/SLOW-1/history").json();
    let last = &history["deeds"][0];
    assert_eq!(last["type"], "stop_asked", "{history}");
    assert_eq!(last["by"], json!({ "type": "web_page" }), "{history}");
    // What had finished is kept, the running step ended, the next never ran.
    assert_eq!(view["steps"]["first"]["state"], "committed");
    assert_eq!(view["steps"]["hold"]["state"], "cancelled");
    assert_eq!(view["steps"].get("last"), None);
    let attempt = &view["steps"]["hold"]["attempts"][0];
    assert!(attempt["usage"].is_object(), "{attempt}");
    let log = server.get(&format!("/api/v1/runs/{run}/steps/hold/log"));
    let log = String::from_utf8_lossy(&log.body).into_owned();
    assert!(log.contains("aligning"), "{log}");
    // The terminal says who stopped it too.
    let out = sb.elrio(&["status", "--run", "SLOW-1"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("stopped by someone in the web UI"), "{said}");
}

#[test]
fn a_run_on_workers_is_stopped_from_its_page() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch", "--launch-workers"]);
    let mut worker = sb
        .cmd(&["worker", "--id", "w"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let run = start_chain(&sb, &server);
    let a = server.post("/api/v1/runs/SLOW-1/stop", &from_the_page());
    let ended = (a.status == 200).then(|| wait_for_end(&sb, &run));
    let held = testkit::sql(
        &sb.db,
        "SELECT count(*) FROM elrio_tasks WHERE state <> 'done'",
    );
    worker.kill().unwrap();
    worker.wait().unwrap();
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(ended.unwrap()["state"], "cancelled");
    assert_eq!(held, ["0"], "the worker is free for other runs");
}

#[test]
fn only_a_run_that_is_going_can_be_stopped() {
    let sb = Sandbox::new();
    let run = sb.launch(&[])["run_id"].as_str().unwrap().to_owned();
    let path = "/api/v1/runs/COUNT-1/stop";
    // Off without --allow-launch, like starting runs.
    let off = sb.serve(&[]);
    assert_eq!(off.post(path, &from_the_page()).status, 403);
    drop(off);
    let server = sb.serve(&["--allow-launch"]);
    let a = server.post(path, &from_the_page());
    assert_eq!(a.status, 400, "{}", a.error());
    assert!(
        a.error().contains("COUNT-1 has already ended"),
        "{}",
        a.error()
    );
    let nobody = format!("/api/v1/runs/{}/stop", core_types::ids::RunId::new());
    assert_eq!(server.post(&nobody, &from_the_page()).status, 404);
    // Neither is in the history.
    let events = server.get(&format!("/api/v1/runs/{run}/events"));
    let raw = String::from_utf8_lossy(&events.body).into_owned();
    assert!(!raw.contains("run_stop_asked"), "{raw}");
}

/// Two people see the same mistake, and both press Stop.
#[test]
fn a_run_asked_twice_to_stop_records_the_first() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let run = start_chain(&sb, &server);
    let first = server.post("/api/v1/runs/SLOW-1/stop", &from_the_page());
    assert_eq!(first.status, 200, "{}", first.error());
    let second = server.post("/api/v1/runs/SLOW-1/stop", &json!({}));
    // It may have ended in between.
    assert!([200, 400].contains(&second.status), "{}", second.error());
    wait_for_end(&sb, &run);
    let events = server.get(&format!("/api/v1/runs/{run}/events"));
    let raw = String::from_utf8_lossy(&events.body).into_owned();
    assert_eq!(raw.matches("run_stop_asked").count(), 1, "{raw}");
}

#[test]
fn a_launch_stopped_while_it_waits_never_starts() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve_on(&["--allow-launch"], "here");
    std::fs::create_dir_all(sb.path("here")).unwrap();
    std::fs::write(sb.path("here/launches-held"), "").unwrap();
    let run = |started: Value| started["run_id"].as_str().unwrap().to_owned();
    let stopped = run(start_slow(&sb, &server));
    let kept = run(start_slow(&sb, &server));
    let a = server.post(&format!("/api/v1/runs/{stopped}/stop"), &from_the_page());
    assert_eq!(a.status, 200, "{}", a.error());
    let launch = || server.get(&format!("/api/v1/launches/{stopped}")).json();
    assert_eq!(launch()["state"], "stopped", "{}", launch());
    assert_eq!(launch()["stopped_by"], json!({ "type": "web_page" }));
    std::fs::remove_file(sb.path("here/launches-held")).unwrap();
    assert_eq!(wait_for_end(&sb, &kept)["state"], "succeeded");
    // Longer than between two looks for waiting launches.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(sb.json(&["runs", "--json"]).as_array().unwrap().len(), 1);
    assert_eq!(launch()["state"], "stopped", "{}", launch());
}

/// Its last step ended in the second before its orchestrator saw the stop.
#[tokio::test]
async fn a_run_that_ended_before_the_stop_was_seen_is_not_said_to_be_stopped() {
    let sb = Sandbox::new();
    let run = sb.launch(&[])["run_id"].as_str().unwrap().to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    let log = engine::eventlog::EventLog::connect(&sb.db).await.unwrap();
    let asked = core_types::event::Event::RunStopAsked {
        by: core_types::reuse::Actor::WebPage,
        approved_by: None,
    };
    log.append(run.parse().unwrap(), asked).await.unwrap();
    for command in [&["status", "--run", "COUNT-1"][..], &["watch", "COUNT-1"]] {
        let out = sb.elrio(command);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("Succeeded"), "{out:?}");
        assert!(
            said.contains("asked to stop by someone in the web UI"),
            "{said}"
        );
        assert!(!said.contains("stopped by"), "{said}");
    }
}

/// Its images are being copied: there is no run yet, but one is on its way.
#[test]
fn a_run_stopped_while_it_starts_runs_nothing() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve(&["--allow-launch"]);
    let slow = testkit::SlowStart::new(&sb.db);
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = server.post(&format!("/api/v1/runs/{run}/stop"), &from_the_page());
    assert_eq!(a.status, 200, "{}", a.error());
    let process = process_of(&run);
    slow.end();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Path::new(&format!("/proc/{process}/exe")).exists() {
        assert!(Instant::now() < deadline, "it still runs");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    let launch = server.get(&format!("/api/v1/launches/{run}")).json();
    assert_eq!(launch["state"], "stopped", "{launch}");
}

/// The stop was recorded for a launch that had just become a run.
#[test]
fn a_stop_that_crossed_with_the_runs_start_still_stops_it() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let run = start_chain(&sb, &server);
    let stopped = json!({ "type": "stopped", "run_id": run, "by": { "type": "web_page" } });
    testkit::sql(
        &sb.db,
        &format!(
            "INSERT INTO elrio_launch_events (run_id, ts_ms, payload)
             VALUES ('{run}', 1, '{stopped}')"
        ),
    );
    assert_eq!(wait_for_end(&sb, &run)["state"], "cancelled");
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["stop"]["by"], json!({ "type": "web_page" }), "{view}");
}

#[test]
fn a_lost_run_is_not_said_to_be_stopping() {
    // While the database has just started, silence may only mean that a run
    // could not reach it.
    testkit::long_running_pg();
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let run = start_chain(&sb, &server);
    let killed = Command::new("kill")
        .args(["-9", &process_of(&run)])
        .status();
    assert!(killed.unwrap().success());
    testkit::sql(
        &sb.db,
        "UPDATE elrio_runs SET last_seen = now() - interval '2 minutes'",
    );
    let a = server.post("/api/v1/runs/SLOW-1/stop", &from_the_page());
    assert_eq!(a.status, 400, "{}", a.error());
    assert!(a.error().contains("SLOW-1 was lost"), "{}", a.error());
}

#[test]
fn an_agent_stops_a_run_only_after_a_persons_yes() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let run = start_chain(&sb, &server);
    let mut no = Mcp::connect_answering(&url, "claude-code", Some("decline"));
    let r = no.call_raw("stop_run", json!({ "run": "SLOW-1" }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("nothing was stopped"), "{r:#}");
    std::thread::sleep(Duration::from_secs(3));
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["state"], "running", "{view}");
    assert_eq!(view["stop"], Value::Null, "{view}");
    let mut yes = Mcp::connect_answering(&url, "claude-code", Some("accept"));
    let r = yes.call_raw("stop_run", json!({ "run": "SLOW-1" }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("SLOW-1 is stopping"), "{r:#}");
    assert_eq!(wait_for_end(&sb, &run)["state"], "cancelled");
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(
        view["stop"]["by"],
        json!({ "type": "agent", "name": "claude-code" })
    );
    assert_eq!(
        view["stop"]["approved_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
}

#[test]
fn a_waiting_stop_is_approved_at_the_command_line() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let api = server.url();
    let run = start_chain(&sb, &server);
    let mut mcp = Mcp::connect(&api, "claude-desktop");
    let r = mcp.call_raw("stop_run", json!({ "run": "SLOW-1" }));
    assert!(text_of(&r).contains("elrio approve"), "{r:#}");
    let request = r["structuredContent"]["request"].as_str().unwrap();
    let out = sb.elrio(&["approve", "--api", &api]);
    let listing = String::from_utf8_lossy(&out.stdout);
    let line = format!("{request}  claude-desktop asks to stop SLOW-1");
    assert!(listing.contains(&line), "{listing}");
    let out = sb.elrio(&["approve", request, "--api", &api]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(said, "Approved. SLOW-1 is stopping.\n", "{out:?}");
    assert_eq!(wait_for_end(&sb, &run)["state"], "cancelled");
}

/// A run copies its images before it records its start, and a large one takes
/// minutes.
#[test]
fn a_launch_with_a_large_image_is_given_time_to_start() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        eprintln!("skipped: set ELRIO_TEST_DOCKER=1");
        return;
    }
    let sb = Sandbox::new();
    sb.write_pipeline(
        "large",
        &json!({
            "scheme": 1,
            "inputs": { "words": {} },
            "steps": {
                "count": {
                    "env": { "container": { "image": "busybox:1.37" } },
                    "command": { "script": "wc -l < {inputs.src} > {outputs.out}" },
                    "inputs": { "src": { "from": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    // Added without a container runtime, so that the store does not have the
    // image yet and the launch must copy it.
    let add = ["pipelines", "add", "large", "./pipelines/large"];
    let added = sb
        .cmd(&add)
        .args(["--version", "1.0"])
        .env("ELRIO_RUNTIME", "none")
        .output()
        .unwrap();
    assert!(added.status.success(), "{added:?}");
    // A docker that takes as long to copy a small image as a large one.
    let docker = sb.path("bin/docker");
    std::fs::create_dir_all(docker.parent().unwrap()).unwrap();
    std::fs::write(
        &docker,
        "#!/bin/sh\n[ \"$1\" = save ] && sleep 35\nPATH=/usr/local/bin:/usr/bin:/bin exec docker \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}:/bin:/usr/bin",
        docker.parent().unwrap().display(),
        testkit::toytool_path_var()
    );
    let args = ["--runtime", "docker", "serve", "--listen", "127.0.0.1:0"];
    let mut serve = sb.cmd(&args);
    let server = Server::start(serve.arg("--allow-launch").env("PATH", path));
    let previewed = server.post(
        "/api/v1/launches/preview",
        &json!({ "pipeline": "large", "options": { "words": sb.abs("data/words.txt") } }),
    );
    // It asks Docker Hub for the image, which can refuse.
    assert_eq!(previewed.status, 200, "{}", previewed.error());
    let p = previewed.json();
    let asked = Instant::now();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 201, "{}", a.error());
    assert!(asked.elapsed() < Duration::from_secs(30), "it was slow");
    assert_eq!(a.json()["starting"], true, "{}", a.json());
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

#[test]
fn a_launch_is_refused_when_a_file_changed_since_its_preview() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let p = server
        .post("/api/v1/launches/preview", &preview_body(&sb))
        .json();
    std::fs::write(sb.path("data/more.txt"), "changed\n").unwrap();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 409, "{}", a.error());
    assert!(a.error().contains("samples/second/text"), "{}", a.error());
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn a_preview_is_used_once() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let p = server
        .post("/api/v1/launches/preview", &preview_body(&sb))
        .json();
    let body = json!({ "preview": p["preview"] });
    assert_eq!(server.post("/api/v1/runs", &body).status, 201);
    let again = server.post("/api/v1/runs", &body);
    assert_eq!(again.status, 404, "{}", again.error());
}

#[test]
fn stopping_serve_does_not_stop_a_launched_run() {
    let sb = Sandbox::new();
    sb.slow_pipeline(3000);
    let server = sb.serve(&["--allow-launch"]);
    let p = server
        .post(
            "/api/v1/launches/preview",
            &json!({ "pipeline": "slow", "options": { "words": sb.abs("data/words.txt") } }),
        )
        .json();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 201, "{}", a.error());
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    drop(server);
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

/// Starts the pipeline `slow` through the API; what the server answered.
fn start_slow(sb: &Sandbox, server: &Server) -> Value {
    let p = server
        .post(
            "/api/v1/launches/preview",
            &json!({ "pipeline": "slow", "options": { "words": sb.abs("data/words.txt") } }),
        )
        .json();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 201, "{}", a.error());
    a.json()
}

#[test]
fn a_run_started_while_the_server_machine_is_replaced_waits_for_the_new_one() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let old = sb.serve_on(&["--allow-launch"], "old");
    // `elrio cloud upgrade` holds launches on the old machine.
    std::fs::create_dir_all(sb.path("old")).unwrap();
    std::fs::write(sb.path("old/launches-held"), "").unwrap();
    let started = start_slow(&sb, &old);
    assert_eq!(started["waiting_for_upgrade"], true, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(old.get(&format!("/api/v1/runs/{run}")).status, 404);
    let launch = old.get(&format!("/api/v1/launches/{run}")).json();
    assert_eq!(launch["state"], "waiting", "{launch}");
    // Nor does one start on the machine itself.
    let out = sb
        .cmd(&["run", "slow", "--words", "data/words.txt"])
        .env("ELRIO_RUN_DIR", sb.path("old"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("elrio is being upgraded"), "{said}");
    // The new machine is up before the old one goes, and starts it, once.
    let _new = sb.serve_on(&["--allow-launch"], "new");
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    std::fs::remove_file(sb.path("old/launches-held")).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
}

#[test]
fn a_run_started_on_the_old_machine_after_the_new_one_is_up_starts_there_too() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let old = sb.serve_on(&["--allow-launch"], "old");
    std::fs::create_dir_all(sb.path("old")).unwrap();
    std::fs::write(sb.path("old/launches-held"), "").unwrap();
    // The new machine answers, and has looked for waiting launches, while the
    // web address still leads to the old one.
    let new = sb.serve_on(&["--allow-launch"], "new");
    std::thread::sleep(Duration::from_secs(3));
    let started = start_slow(&sb, &old);
    assert_eq!(started["waiting_for_upgrade"], true, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    drop(old); // AWS removes the old machine
    let deadline = Instant::now() + Duration::from_secs(30);
    while new.get(&format!("/api/v1/runs/{run}")).status != 200 {
        assert!(Instant::now() < deadline, "never started");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

#[test]
fn a_waiting_run_is_started_once_by_several_servers() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    std::fs::create_dir_all(sb.path("all")).unwrap();
    std::fs::write(sb.path("all/launches-held"), "").unwrap();
    // Started together, so that they look for waiting launches together.
    let servers: Vec<Server> = std::thread::scope(|s| {
        let up: Vec<_> = (0..4)
            .map(|_| s.spawn(|| sb.serve_on(&["--allow-launch"], "all")))
            .collect();
        up.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let first = &servers[0];
    let runs: Vec<String> = (0..3)
        .map(|_| {
            let started = start_slow(&sb, first);
            started["run_id"].as_str().unwrap().to_owned()
        })
        .collect();
    std::fs::remove_file(sb.path("all/launches-held")).unwrap();
    for run in &runs {
        assert_eq!(wait_for_end(&sb, run)["state"], "succeeded");
    }
    // Time for a second start, which would be in the run's history.
    std::thread::sleep(Duration::from_secs(5));
    for run in &runs {
        let events = first.get(&format!("/api/v1/runs/{run}/events"));
        let history = String::from_utf8_lossy(&events.body);
        let starts = history.matches("\"run_started\"").count();
        assert_eq!(starts, 1, "{history}");
    }
    assert_eq!(sb.json(&["runs", "--json"]).as_array().unwrap().len(), 3);
}

#[test]
fn a_held_run_starts_by_itself_when_the_upgrade_stops_half_way() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve_on(&["--allow-launch"], "here");
    std::fs::create_dir_all(sb.path("here")).unwrap();
    let held = std::fs::File::create(sb.path("here/launches-held")).unwrap();
    let started = start_slow(&sb, &server);
    assert_eq!(started["waiting_for_upgrade"], true, "{started}");
    let run = started["run_id"].as_str().unwrap().to_owned();
    // The laptop running the upgrade went away: nothing renews the hold.
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(16 * 60);
    held.set_modified(long_ago).unwrap();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

#[test]
fn a_run_does_not_show_the_database_password_in_the_list_of_processes() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve_on(&["--allow-launch", "--launch-workers"], "here");
    // It goes on until it is ended here: no worker takes its step.
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Every process on the machine, with its whole command.
    let out = Command::new("ps").args(["-axww", "-o", "args="]).output();
    let ended = Command::new("pkill").args(["-f", &run]).status().unwrap();
    assert!(ended.success());
    let all = String::from_utf8_lossy(&out.unwrap().stdout).into_owned();
    let runs: Vec<&str> = all.lines().filter(|l| l.contains(&run)).collect();
    assert!(!runs.is_empty(), "the run is not in the list");
    for command in runs {
        assert!(!command.contains("postgres://"), "{command}");
    }
}

#[test]
fn a_run_says_when_the_program_that_starts_workers_fails() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let serve = [
        "serve",
        "--listen",
        "127.0.0.1:0",
        "--allow-launch",
        "--launch-workers",
    ];
    // It crashes before it can say anything itself, as happened on AWS.
    let server = Server::start(
        sb.cmd(&serve)
            .env("ELRIO_RUN_DIR", sb.path("here"))
            .env("ELRIO_SCALE_CMD", "exit 3"),
    );
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let said = loop {
        let page = server.get(&format!("/api/v1/runs/{run}")).json();
        if let Some(said) = page.get("no_workers") {
            break said.as_str().unwrap().to_owned();
        }
        if std::time::Instant::now() > deadline {
            break String::new();
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Ends the run, which would wait for a worker for ever.
    let ended = Command::new("pkill").args(["-f", &run]).status().unwrap();
    assert!(ended.success());
    assert!(said.contains("exit status: 3"), "{said:?}");
    assert!(said.contains("the run's log"), "{said:?}");
}

/// A pipeline `big` whose one step asks for this much memory.
fn big_pipeline(sb: &Sandbox, memory_mb: u32) {
    sb.write_pipeline(
        "big",
        &json!({
            "scheme": 1,
            "inputs": { "words": {} },
            "steps": { "align": {
                "env": { "process": {} },
                "command": { "script": "toytool use {outputs.out}" },
                "inputs": { "src": { "from": "inputs.words" } },
                "outputs": { "out": { "path": "out.txt" } },
                "resources": { "cpus": 4, "memory_mb": memory_mb }
            } }
        }),
    );
    sb.add("big");
}

/// The settings of a pool whose machines may have 64 GB, of 128.
fn write_pool(sb: &Sandbox) -> String {
    let size = |gb: u64, cpus: u32| json!({ "memory_gb": gb, "cpus": cpus, "steps_memory_mb": gb / 32 * 29_000, "machine_types": [] });
    let pool = json!({
        "pool": "elrio", "region": "eu-west-1", "launch_template_id": "lt-1", "subnets": [],
        "sizes": [size(32, 8), size(64, 8), size(128, 16)], "largest_worker_gb": 64,
        "max_workers": 4, "max_age_hours": 24, "max_busy_hours": 72,
    });
    std::fs::write(sb.path("pool.json"), pool.to_string()).unwrap();
    sb.abs("pool.json")
}

#[test]
fn a_step_that_fits_no_worker_machine_allowed_is_refused_before_the_run() {
    let sb = Sandbox::new();
    big_pipeline(&sb, 100_000);
    let pool = write_pool(&sb);
    let preview = |workers: &[&str]| {
        let args = [
            &["serve", "--listen", "127.0.0.1:0", "--allow-launch"],
            workers,
        ]
        .concat();
        let server = Server::start(sb.cmd(&args).env("ELRIO_POOL_CONFIG", &pool));
        let words = json!({ "words": sb.abs("data/words.txt") });
        let body = json!({ "pipeline": "big", "options": words });
        server.post("/api/v1/launches/preview", &body)
    };
    let refused = preview(&["--launch-workers"]);
    assert_eq!(refused.status, 400);
    let said = refused.error();
    for part in [
        "align asks for 100 GB of memory",
        "has 64 GB, of which steps get 58",
        "elrio cloud upgrade --largest-worker-gb 128",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    // A run on the server itself has nothing to do with them.
    assert_eq!(preview(&[]).status, 200);

    // `elrio run`, which the server starts, checks too.
    let words = sb.abs("data/words.txt");
    let run = [
        "run",
        "big",
        "--words",
        &words,
        "--workers",
        "--scale-cmd",
        "true",
    ];
    let mut child = sb
        .cmd(&run)
        .env("ELRIO_POOL_CONFIG", &pool)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Without the check it would wait for a worker forever.
    let until = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the run started, though no machine can run its step");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("align asks for 100 GB"),
        "{err}"
    );
    assert!(sb.json(&["runs", "--json"]).as_array().unwrap().is_empty());
}

#[test]
fn a_step_waits_for_a_worker_that_is_large_enough() {
    let sb = Sandbox::new();
    big_pipeline(&sb, 40_000);
    let pool = write_pool(&sb);
    let words = sb.abs("data/words.txt");
    let run = [
        "run",
        "big",
        "--words",
        &words,
        "--workers",
        "--scale-cmd",
        "true",
    ];
    let mut run = sb
        .cmd(&run)
        .env("ELRIO_POOL_CONFIG", &pool)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let queued = "SELECT step FROM elrio_tasks WHERE step = 'align'";
    // The workers' start-up script passes these (deploy/aws).
    let worker = |id: &str, size: &[&str]| {
        let args = [
            "worker",
            "--id",
            id,
            "--only-what-fits",
            "--cpus",
            "8",
            "--idle-exit",
            "2",
        ];
        let out = sb.elrio(&[&args, size].concat());
        assert!(out.status.success());
        testkit::sql(
            &sb.db,
            "SELECT worker FROM elrio_tasks WHERE step = 'align' AND state = 'done'",
        )
    };
    // It copies the input, and the step waits.
    assert!(worker("small", &["--memory-gb", "29"]).is_empty());
    assert_eq!(testkit::sql(&sb.db, queued), ["align"]);
    let large = worker("large", &["--memory-gb", "58", "--smaller-size", "8:29000"]);
    assert_eq!(large, ["large"]);
    assert!(run.wait().unwrap().success());
}

#[test]
fn a_run_says_when_no_worker_machine_can_start() {
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve_on(&["--allow-launch", "--launch-workers"], "here");
    // No worker takes its step.
    let run = start_slow(&sb, &server)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let page = || server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(page()["state"], "running");
    assert!(page().get("no_workers").is_none());
    // What the worker pool wrote (`elrio pool`).
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let says = |at: u64, problem: Value| {
        std::fs::create_dir_all(sb.path("here")).unwrap();
        let status = json!({ "at": at, "problem": problem });
        std::fs::write(sb.path("here/pool-status.json"), status.to_string()).unwrap();
    };
    says(
        now,
        json!("this AWS account is not allowed enough processors"),
    );
    assert_eq!(
        page()["no_workers"],
        "this AWS account is not allowed enough processors"
    );
    // A worker started, or nobody has asked for one for a while.
    says(now, Value::Null);
    assert!(page().get("no_workers").is_none());
    says(now - 600, json!("old news"));
    assert!(page().get("no_workers").is_none());
    // What the pool says for the run's own version comes first.
    says(now, json!("another version's news"));
    let version = core_types::VERSION;
    let own = json!({ "at": now, "problem": null }).to_string();
    std::fs::write(sb.path(&format!("here/pool-status-{version}.json")), own).unwrap();
    assert!(page().get("no_workers").is_none());
    // Ends the run, which would wait for a worker for ever.
    let ended = Command::new("pkill").args(["-f", &run]).status().unwrap();
    assert!(ended.success());
}

// ---- The MCP server ----

/// An MCP client speaking to `elrio mcp` over its standard input and output.
struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
    /// How this client's app answers a prompt from elrio (`accept` or
    /// `decline`), if it can show one.
    answer: Option<&'static str>,
    /// The prompts elrio asked the app to show.
    prompts: Vec<Value>,
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Mcp {
    /// Starts `elrio mcp` with no database, store or AWS settings, and
    /// introduces itself as `client`, an app that cannot show prompts.
    fn connect(api: &str, client: &str) -> Self {
        Self::connect_answering(api, client, None)
    }

    /// As `connect`, for an app that shows elrio's prompts and answers each
    /// with `answer`.
    fn connect_answering(api: &str, client: &str, answer: Option<&'static str>) -> Self {
        let mut mcp = Self::spawn(api);
        mcp.answer = answer;
        let capabilities = match answer {
            Some(_) => json!({ "elicitation": { "form": {} } }),
            None => json!({}),
        };
        let init = mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "clientInfo": { "name": client, "version": "1.0" }
            }),
        );
        assert_eq!(init["serverInfo"]["name"], "elrio", "{init:#}");
        mcp.notify("notifications/initialized");
        mcp
    }

    /// Starts `elrio mcp` without introducing itself, as clients on MCP
    /// 2026-07-28 do.
    fn spawn(api: &str) -> Self {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(["mcp", "--api", api])
            .env_clear()
            .env("PATH", "/bin:/usr/bin");
        Self::spawn_command(c)
    }

    fn spawn_command(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next: 1,
            answer: None,
            prompts: Vec::new(),
        }
    }

    fn notify(&mut self, method: &str) {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        writeln!(self.stdin, "{msg}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{msg}").unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "elrio mcp closed"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["method"] == "elicitation/create" {
                // The app shows the prompt, and the person answers.
                self.prompts.push(v["params"].clone());
                let action = self
                    .answer
                    .expect("a prompt to an app that cannot show one");
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": v["id"],
                    "result": { "action": action, "content": {} }
                });
                writeln!(self.stdin, "{reply}").unwrap();
                continue;
            }
            if v["id"] == id && v.get("method").is_none() {
                assert!(v.get("error").is_none(), "{v:#}");
                return v["result"].clone();
            }
        }
    }

    /// Calls a tool and returns its structured result, failing on an error.
    fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self.call_raw(tool, args);
        assert_ne!(r["isError"], true, "{tool}: {r:#}");
        r["structuredContent"].clone()
    }

    fn call_raw(&mut self, tool: &str, args: Value) -> Value {
        self.request("tools/call", json!({ "name": tool, "arguments": args }))
    }
}

fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn every_tool_is_listed_with_its_schema() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let tools = mcp.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "add_analysis",
            "add_project",
            "clean_up_run",
            "file_analysis",
            "file_run",
            "file_run_in_analysis",
            "get_analysis",
            "get_pipeline",
            "get_run",
            "list_analyses",
            "list_buckets",
            "list_builds",
            "list_folder",
            "list_pipelines",
            "list_projects",
            "list_runs",
            "preview_launch",
            "read_build",
            "read_file",
            "read_step_log",
            "read_step_usage",
            "rename_analysis",
            "start_launch",
            "stop_run",
            "table_from_folder",
            "title_run",
            "trace_file"
        ]
    );
    for t in tools["tools"].as_array().unwrap() {
        assert!(
            t["description"].as_str().is_some_and(|d| d.len() > 20),
            "{t:#}"
        );
        assert_eq!(t["inputSchema"]["type"], "object", "{t:#}");
    }
}

/// An agent can explain a failed build from its record
/// (ARCHITECTURE.md §6.7).
#[test]
fn an_agent_reads_why_a_build_failed() {
    use core_types::build::BuildEvent;
    let sb = Sandbox::new();
    let build = core_types::ids::BuildId::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let builds = engine::eventlog::EventLog::connect(&sb.db)
            .await
            .unwrap()
            .builds();
        for e in [
            BuildEvent::Requested {
                build,
                tag: "elrio-pixi:abc".into(),
                platform: "linux/amd64".into(),
                folder: "env".into(),
                toml: core_types::Digest::of_blob(b"toml"),
                lock: core_types::Digest::of_blob(b"lock"),
                pipeline: Some("toy".parse().unwrap()),
                steps: vec!["count".parse().unwrap()],
                asked_by: core_types::reuse::Actor::Operator,
            },
            BuildEvent::Started {
                build,
                host: "worker-1".into(),
                attempt: None,
            },
            BuildEvent::Failed {
                build,
                message: "pixi.lock does not match pixi.toml: run `pixi lock`".into(),
                log: None,
            },
        ] {
            builds.append(&e).await.unwrap();
        }
    });
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let list = mcp.call("list_builds", json!({}));
    let b = &list["builds"][0];
    assert_eq!(b["build"], build.to_string());
    assert_eq!(b["state"], "failed");
    assert!(
        b["page"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/builds/{build}"))
    );
    let one = mcp.call("read_build", json!({ "build": build.to_string() }));
    assert_eq!(one["build"]["host"], "worker-1");
    assert!(
        one["build"]["message"]
            .as_str()
            .unwrap()
            .contains("run `pixi lock`"),
        "{one:#}"
    );
}

#[test]
fn the_mcp_server_needs_no_database_or_aws_credentials() {
    let sb = Sandbox::new();
    let report = sb.launch(&[]);
    let server = sb.serve(&[]);
    // `Mcp::connect` clears the environment: no ELRIO_DB, store or AWS keys.
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let runs = mcp.call("list_runs", json!({}));
    assert_eq!(runs["runs"][0]["run_id"], report["run_id"], "{runs:#}");
    assert_eq!(
        mcp.call("list_pipelines", json!({}))["pipelines"][0]["name"],
        "count"
    );
}

#[test]
fn an_agent_lists_the_pipelines_and_their_options() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let r = mcp.call("list_pipelines", json!({}));
    assert_eq!(json!({ "pipelines": sb.json(&["pipelines", "--json"]) }), r);
}

#[test]
fn an_agent_reads_a_pipelines_graph_of_steps() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let r = mcp.call("get_pipeline", json!({ "pipeline": "count" }));
    let answer = server.get("/api/v1/pipelines/count/default");
    assert_eq!(answer.status, 200);
    let mut view = answer.json();
    view["page"] = json!(format!("{}/pipelines/count/1.0", server.url()));
    assert_eq!(r, view);
    let gather = r["graph"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["to"] == "steps.report" && e["from"] == "steps.count")
        .unwrap_or_else(|| panic!("{r:#}"));
    assert_eq!(gather["kind"], "all_rows");
    let r = mcp.call(
        "get_pipeline",
        json!({ "pipeline": "count", "version": "1.0" }),
    );
    assert_eq!(r, view);
}

#[test]
fn an_agents_answers_link_to_their_pages() {
    let sb = Sandbox::new();
    let report = sb.json(&[
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--json",
    ]);
    let run = report["run_id"].as_str().unwrap().to_owned();
    let server = sb.serve(&[]);
    let url = server.url();
    let mut mcp = Mcp::connect(&url, "tester");
    // Pages are at the run's number (ARCHITECTURE.md §18).
    let view = mcp.call("get_run", json!({ "run": run }));
    assert_eq!(view["page"], format!("{url}/runs/count-1"));
    assert_eq!(
        view["steps"]["count[first]"]["page"],
        format!("{url}/runs/count-1/steps/count/first")
    );
    assert_eq!(
        view["steps"]["report"]["page"],
        format!("{url}/runs/count-1/steps/report")
    );
    let runs = mcp.call("list_runs", json!({}));
    assert_eq!(runs["runs"][0]["page"], format!("{url}/runs/count-1"));
    let log = mcp.call(
        "read_step_log",
        json!({ "run": run, "step": "count", "key": "first" }),
    );
    assert_eq!(log["page"], format!("{url}/runs/{run}/steps/count/first"));
    let usage = mcp.call("read_step_usage", json!({ "run": run, "step": "report" }));
    assert_eq!(usage["page"], format!("{url}/runs/{run}/steps/report"));
    let file = view["steps"]["report"]["outputs"][0]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    for tool in ["read_file", "trace_file"] {
        let r = mcp.call(tool, json!({ "file": file }));
        assert_eq!(r["page"], format!("{url}/files/{file}"), "{tool}");
    }
    let pipeline = mcp.call("get_pipeline", json!({ "pipeline": "count" }));
    assert_eq!(pipeline["page"], format!("{url}/pipelines/count/1.0"));
    // Each page is one the interface serves.
    for page in [&view["page"], &pipeline["page"]] {
        let path = page.as_str().unwrap().strip_prefix(&url).unwrap();
        assert_eq!(server.get(path).status, 200, "{path}");
    }
}

#[test]
fn a_started_run_links_to_its_page() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let mut mcp = Mcp::connect_answering(&url, "test-agent", Some("accept"));
    let p = mcp.call(
        "preview_launch",
        json!({
            "pipeline": "count",
            "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") }
        }),
    );
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let run = started["run_id"].as_str().unwrap().to_owned();
    assert_eq!(started["page"], format!("{url}/runs/{run}"));
    wait_for_end(&sb, &run);
}

#[test]
fn an_agent_reads_a_runs_steps_and_failure() {
    let sb = Sandbox::new();
    assert!(sb.elrio(&["pipelines", "new", "breaks"]).status.success());
    sb.write_pipeline(
        "breaks",
        &json!({
            "scheme": 1,
            "pipeline": "breaks",
            "inputs": { "words": {} },
            "steps": {
                "count": {
                    "env": { "process": {} },
                    "command": { "script": "toytool say stderr out of patience && toytool fail 3" },
                    "inputs": { "src": { "from": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    let report = sb.json(&[
        "run",
        "./pipelines/breaks",
        "--words",
        "data/words.txt",
        "--json",
    ]);
    assert_eq!(report["status"], "failed");
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let run = mcp.call("get_run", json!({ "run": report["run_id"] }));
    assert_eq!(run["status"], "failed", "{run:#}");
    let step = &run["steps"]["count"];
    assert_eq!(step["state"], "failed", "{step:#}");
    assert!(!step["failure"].is_null(), "{step:#}");
}

#[test]
fn an_agent_reads_the_end_of_a_steps_log() {
    let sb = Sandbox::new();
    assert!(sb.elrio(&["pipelines", "new", "chatty"]).status.success());
    sb.write_pipeline(
        "chatty",
        &json!({
            "scheme": 1,
            "pipeline": "chatty",
            "inputs": { "words": {} },
            "steps": {
                "talk": {
                    "env": { "process": {} },
                    "command": { "script": "i=1; while [ $i -le 300 ]; do echo line$i; i=$((i+1)); done; toytool count {inputs.src} {outputs.out}" },
                    "inputs": { "src": { "from": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    let report = sb.json(&[
        "run",
        "./pipelines/chatty",
        "--words",
        "data/words.txt",
        "--json",
    ]);
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let log = mcp.call(
        "read_step_log",
        json!({ "run": report["run_id"], "step": "talk" }),
    );
    let lines: Vec<&str> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    assert_eq!(lines.len(), 200, "{log:#}");
    assert_eq!(lines[0], "line101");
    assert_eq!(lines[199], "line300");
    assert_eq!(log["total_lines"], 300);
    let few = mcp.call(
        "read_step_log",
        json!({ "run": report["run_id"], "step": "talk", "lines": 5, "stream": "stdout" }),
    );
    assert_eq!(few["lines"].as_array().unwrap().len(), 5);
    let usage = mcp.call(
        "read_step_usage",
        json!({ "run": report["run_id"], "step": "talk" }),
    );
    assert!(usage.get("readings").is_some(), "{usage:#}");
}

#[test]
fn an_agent_reads_a_result_and_where_it_came_from() {
    let sb = Sandbox::new();
    let report = sb.launch(&[]);
    let digest = report["steps"]["report"]["outputs"]["out"]
        .as_str()
        .unwrap()
        .to_owned();
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let file = mcp.call("read_file", json!({ "file": digest }));
    assert!(
        file["text"].as_str().unwrap().starts_with("alpha beta\n"),
        "{file:#}"
    );
    let trace = mcp.call("trace_file", json!({ "file": digest, "recursive": true }));
    assert_eq!(trace["producers"][0]["step"], "report", "{trace:#}");
}

#[test]
fn an_agent_starts_a_previewed_run() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "test-agent", Some("accept"));
    let p = mcp.call(
        "preview_launch",
        json!({
            "pipeline": "count",
            "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") }
        }),
    );
    assert_eq!(p["keys"]["samples"], json!(["first", "second"]));
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let run = started["run_id"].as_str().unwrap().to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

#[test]
fn the_history_records_the_agent_that_started_a_run() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "claude-desktop", Some("accept"));
    let p = mcp.call(
        "preview_launch",
        json!({
            "pipeline": "count",
            "options": { "--samplesheet": sb.abs("data/samples.csv"), "--header": sb.abs("data/words.txt") }
        }),
    );
    let run = mcp.call("start_launch", json!({ "preview": p["preview"] }))["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row = wait_for_end(&sb, &run);
    assert_eq!(
        row["started_by"],
        json!({ "type": "agent", "name": "claude-desktop" })
    );
}

#[test]
fn an_agent_named_on_each_request_is_recorded_by_that_name() {
    // Newer clients (MCP 2026-07-28) send their name with each request
    // rather than only when they connect.
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "", Some("accept"));
    let p = mcp.call(
        "preview_launch",
        json!({
            "pipeline": "count",
            "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") }
        }),
    );
    let r = mcp.request(
        "tools/call",
        json!({
            "name": "start_launch",
            "arguments": { "preview": p["preview"] },
            "_meta": { "io.modelcontextprotocol/clientInfo": { "name": "claude-code", "version": "2.1" } }
        }),
    );
    assert_ne!(r["isError"], true, "{r:#}");
    let run = r["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        wait_for_end(&sb, &run)["started_by"],
        json!({ "type": "agent", "name": "claude-code" })
    );
}

// ---- What an agent may do, and who says yes ----

/// Previews `count` through MCP, reusing from `from` when given.
fn preview_through(mcp: &mut Mcp, sb: &Sandbox, from: Option<&Value>) -> Value {
    let mut args = json!({
        "pipeline": "count",
        "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") }
    });
    if let Some(run) = from {
        args["reuse"] = json!({ "reuse_from": run });
    }
    mcp.call("preview_launch", args)
}

fn requests(server: &Server) -> Vec<Value> {
    let a = server.get("/api/v1/requests");
    assert_eq!(a.status, 200, "{}", a.error());
    a.json().as_array().unwrap().clone()
}

#[test]
fn the_api_shows_the_rules_and_changes_none() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let a = server.get("/api/v1/permissions");
    assert_eq!(a.status, 200, "{}", a.error());
    let rules: Vec<(String, String)> = a.json()["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["action"].as_str().unwrap().to_owned(),
                r["rule"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let rule = |name: &str| {
        rules
            .iter()
            .find(|(a, _)| a == name)
            .map(|(_, r)| r.as_str())
            .unwrap_or_else(|| panic!("{name} missing from {rules:?}"))
    };
    assert_eq!(rules.len(), 20, "{rules:?}");
    assert_eq!(rule("connect-data"), "never");
    assert_eq!(rule("manage-project"), "never");
    assert_eq!(rule("sign-off"), "never");
    assert_eq!(rule("start-run"), "ask");
    assert_eq!(rule("stop-run"), "ask");
    assert_eq!(rule("clean-up-run"), "ask");
    assert_eq!(rule("file-run"), "ask");
    assert_eq!(rule("add-analysis"), "allowed");
    assert_eq!(rule("rename-analysis"), "allowed");
    assert_eq!(rule("file-run-in-analysis"), "allowed");
    assert_eq!(rule("file-analysis"), "ask");
    assert_eq!(rule("add-project"), "allowed");
    assert_eq!(rule("title-run"), "allowed");
    assert_eq!(rule("reuse-earlier-work"), "ask");
    assert_eq!(rule("run-draft-on-real-samples"), "never");
    assert_eq!(rule("rerun-with-more-memory"), "allowed");
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let a = server.send(
            method,
            "/api/v1/permissions",
            &[("Content-Type", "application/json")],
            r#"{"start-run":"allowed"}"#,
        );
        assert_eq!(a.status, 405, "{method}");
    }
    assert_eq!(server.get("/api/v1/permissions").json(), a.json());
}

#[test]
fn a_start_through_mcp_waits_for_a_person_by_default() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = preview_through(&mut mcp, &sb, None);
    let r = mcp.call_raw("start_launch", json!({ "preview": p["preview"] }));
    assert_ne!(r["isError"], true, "{r:#}");
    let waiting = &r["structuredContent"];
    let request = waiting["request"].as_str().unwrap();
    assert_eq!(waiting["waiting_for"], "a person", "{waiting:#}");
    assert_eq!(waiting["actions"], json!(["start-run"]));
    assert_eq!(
        waiting["approve_with"],
        format!("elrio approve {request}").as_str()
    );
    assert!(
        text_of(&r).contains(&format!("elrio approve {request}")),
        "{r:#}"
    );
    // Nothing started.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    let all = requests(&server);
    assert_eq!(all.len(), 1, "{all:#?}");
    assert_eq!(all[0]["request"], request);
    assert_eq!(all[0]["state"], "waiting");
    assert_eq!(
        all[0]["by"],
        json!({ "type": "agent", "name": "claude-code" })
    );
    assert_eq!(all[0]["pipeline"], "count");
}

#[test]
fn reuse_through_mcp_waits_for_a_person_by_default() {
    let sb = Sandbox::new();
    let first = sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = preview_through(&mut mcp, &sb, Some(&first["run_id"]));
    let waiting = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    assert_eq!(
        waiting["actions"],
        json!(["start-run", "reuse-earlier-work"]),
        "{waiting:#}"
    );
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs:#}");
    assert_eq!(requests(&server)[0]["state"], "waiting");
}

#[test]
fn a_yes_in_the_apps_prompt_starts_the_run() {
    let sb = Sandbox::new();
    let first = sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "claude-code", Some("accept"));
    let p = preview_through(&mut mcp, &sb, Some(&first["run_id"]));
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let run = started["run_id"].as_str().unwrap().to_owned();
    // The prompt says what the person is agreeing to.
    assert_eq!(mcp.prompts.len(), 1);
    let message = mcp.prompts[0]["message"].as_str().unwrap();
    for part in [
        "claude-code",
        "count",
        "2 samples",
        "3 files",
        "reusing",
        "from COUNT-1",
    ] {
        assert!(message.contains(part), "{part:?} not in {message:?}");
    }
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    let all = requests(&server);
    assert_eq!(all[0]["state"], "approved", "{all:#?}");
    assert_eq!(all[0]["run_id"], run.as_str());
    assert_eq!(
        all[0]["answered_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
}

#[test]
fn the_apps_prompt_works_on_the_newest_mcp_version() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::spawn(&server.url());
    // On MCP 2026-07-28 every request says who the client is.
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "claude-code", "version": "3.0" },
        "io.modelcontextprotocol/clientCapabilities": { "elicitation": { "form": {} } }
    });
    let p = mcp.request(
        "tools/call",
        json!({
            "name": "preview_launch",
            "arguments": {
                "pipeline": "count",
                "options": { "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt") }
            },
            "_meta": meta
        }),
    );
    let preview = p["structuredContent"]["preview"].clone();
    let args = json!({ "preview": preview });
    let first = mcp.request(
        "tools/call",
        json!({ "name": "start_launch", "arguments": args, "_meta": meta }),
    );
    assert_eq!(first["resultType"], "input_required", "{first:#}");
    let asks = first["inputRequests"].as_object().unwrap();
    assert_eq!(asks.len(), 1, "{first:#}");
    let (key, ask) = asks.iter().next().unwrap();
    assert_eq!(ask["method"], "elicitation/create", "{ask:#}");
    assert!(
        ask["params"]["message"].as_str().unwrap().contains("count"),
        "{ask:#}"
    );
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    let retry = mcp.request(
        "tools/call",
        json!({
            "name": "start_launch",
            "arguments": args,
            "_meta": meta,
            "inputResponses": { key.clone(): { "action": "accept", "content": {} } },
            "requestState": first["requestState"]
        }),
    );
    assert_ne!(retry["isError"], true, "{retry:#}");
    let run = retry["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
}

#[test]
fn a_no_in_the_apps_prompt_starts_nothing_and_is_recorded() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "claude-code", Some("decline"));
    let p = preview_through(&mut mcp, &sb, None);
    let r = mcp.call_raw("start_launch", json!({ "preview": p["preview"] }));
    assert_ne!(r["isError"], true, "{r:#}");
    assert_eq!(r["structuredContent"]["approved"], false, "{r:#}");
    assert!(text_of(&r).contains("said no"), "{r:#}");
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    let all = requests(&server);
    assert_eq!(all[0]["state"], "declined", "{all:#?}");
    assert_eq!(
        all[0]["answered_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
}

#[test]
fn the_history_never_says_a_person_approved_when_elrio_cannot_know() {
    let sb = Sandbox::new();
    let first = sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "claude-code", Some("accept"));
    let p = preview_through(&mut mcp, &sb, Some(&first["run_id"]));
    let run = mcp.call("start_launch", json!({ "preview": p["preview"] }))["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let row = wait_for_end(&sb, &run);
    assert_eq!(
        row["started_by"],
        json!({ "type": "agent", "name": "claude-code" })
    );
    assert_eq!(
        row["approved_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
    assert_eq!(row["reuse_from"], first["run_id"]);
    // Nothing in the run's record names the operator.
    let view = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(view["approved_by"], row["approved_by"]);
    assert!(!view.to_string().contains("operator"), "{view:#}");
}

#[test]
fn a_waiting_request_is_approved_at_the_command_line() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let api = server.url();
    let mut mcp = Mcp::connect(&api, "claude-desktop");
    let ask = |mcp: &mut Mcp| {
        let p = preview_through(mcp, &sb, None);
        let w = mcp.call("start_launch", json!({ "preview": p["preview"] }));
        w["request"].as_str().unwrap().to_owned()
    };
    let yes = ask(&mut mcp);
    let no = ask(&mut mcp);

    let out = sb.elrio(&["approve", "--api", &api]);
    assert!(out.status.success());
    let listing = String::from_utf8_lossy(&out.stdout);
    for part in [yes.as_str(), no.as_str(), "claude-desktop", "count"] {
        assert!(listing.contains(part), "{part:?} not in {listing}");
    }

    let out = sb.elrio(&["approve", &no, "--no", "--api", &api]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Declined"));

    let out = sb.elrio(&["approve", &yes, "--api", &api]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let run = said
        .split_whitespace()
        .find(|w| w.len() == 26)
        .unwrap_or_else(|| panic!("no run id in {said:?}"))
        .to_owned();
    let row = wait_for_end(&sb, &run);
    assert_eq!(row["state"], "succeeded");
    assert_eq!(row["approved_by"], json!({ "type": "operator" }));

    // Each answer is final, and nothing waits any more.
    let again = sb.elrio(&["approve", &yes, "--api", &api]);
    assert!(!again.status.success());
    let out = sb.elrio(&["approve", "--api", &api]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Nothing is waiting"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let states: Vec<Value> = requests(&server)
        .iter()
        .map(|r| r["state"].clone())
        .collect();
    assert_eq!(states, [json!("declined"), json!("approved")]);
}

#[test]
fn a_waiting_request_survives_a_restart_of_elrio_serve() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    assert!(
        sb.elrio(&["projects", "add", "Tumour atlas", "--key", "ATLAS"])
            .status
            .success()
    );
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = preview_through(&mut mcp, &sb, None);
    let start = mcp.call("start_launch", json!({ "preview": p["preview"] }))["request"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = mcp.call_raw("file_run", json!({ "run": "COUNT-1", "project": "ATLAS" }));
    let file = r["structuredContent"]["request"]
        .as_str()
        .unwrap_or_else(|| panic!("{r:#}"))
        .to_owned();
    drop(mcp);
    // A deploy restarts elrio serve.
    drop(server);
    let server = sb.serve(&["--allow-launch"]);
    let api = server.url();
    let all = requests(&server);
    let states: Vec<(&str, &str)> = all
        .iter()
        .map(|r| (r["request"].as_str().unwrap(), r["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        states,
        [(file.as_str(), "waiting"), (start.as_str(), "waiting")]
    );
    assert!(
        all[0]["summary"]
            .as_str()
            .unwrap()
            .contains("claude-code asks to file COUNT-1 in ATLAS"),
        "{all:#?}"
    );
    assert!(
        all[1]["summary"]
            .as_str()
            .unwrap()
            .contains("claude-code asks to start count"),
        "{all:#?}"
    );
    let out = sb.elrio(&["approve", &file, "--api", &api]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(sb.json(&["runs", "--json"])[0]["project"], "ATLAS");
    let out = sb.elrio(&["approve", &start, "--api", &api]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let run = said
        .split_whitespace()
        .find(|w| w.len() == 26)
        .unwrap_or_else(|| panic!("no run id in {said:?}"))
        .to_owned();
    assert_eq!(wait_for_end(&sb, &run)["state"], "succeeded");
    // Each answer is still final.
    let again = sb.elrio(&["approve", &start, "--api", &api]);
    assert!(!again.status.success());
}

#[test]
fn a_request_to_reuse_names_the_run_by_its_number() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = preview_through(&mut mcp, &sb, Some(&json!("COUNT-1")));
    let w = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let summary = w["summary"].as_str().unwrap();
    assert!(summary.contains("from COUNT-1"), "{summary}");
}

#[test]
fn an_agent_cannot_answer_its_own_request() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = preview_through(&mut mcp, &sb, None);
    let w = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let request = w["request"].as_str().unwrap();
    let a = server.post(
        &format!("/api/v1/requests/{request}/answer"),
        &json!({ "approved": true, "by": { "type": "agent", "name": "claude-code" } }),
    );
    assert_eq!(a.status, 403, "{}", a.error());
    assert!(a.error().contains("agent cannot answer"), "{}", a.error());
    assert_eq!(requests(&server)[0]["state"], "waiting");
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    // No tool answers a request or changes a rule.
    let tools = mcp.request("tools/list", json!({}));
    for t in tools["tools"].as_array().unwrap() {
        let name = t["name"].as_str().unwrap();
        assert!(
            !["approve", "answer", "permission", "rule"]
                .iter()
                .any(|w| name.contains(w)),
            "{name}"
        );
    }
}

#[test]
fn an_agents_reuse_without_an_approval_is_refused_by_the_engine_too() {
    let sb = Sandbox::new();
    let first = sb.launch(&[]);
    let from = first["run_id"].as_str().unwrap();
    let base = [
        "run",
        "count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--json",
        "--started-by-agent",
        "claude-code",
        "--reuse-from",
        from,
    ];
    let out = sb.elrio(&base);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("needs a person's approval"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut args = base.to_vec();
    args.extend(["--approved-by", "prompt:claude-code"]);
    let report = sb.json(&args);
    assert_eq!(report["status"], "succeeded", "{report:#}");
    let row = wait_for_end(&sb, report["run_id"].as_str().unwrap());
    assert_eq!(
        row["approved_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
}

#[test]
fn an_unreachable_serve_is_named() {
    let mut mcp = Mcp::connect("http://127.0.0.1:9", "tester");
    for (tool, args) in [
        ("list_runs", json!({})),
        ("list_pipelines", json!({})),
        (
            "get_run",
            json!({ "run": core_types::ids::RunId::new().to_string() }),
        ),
    ] {
        let r = mcp.call_raw(tool, args);
        assert_eq!(r["isError"], true, "{tool}: {r:#}");
        let text = text_of(&r);
        assert!(text.contains("127.0.0.1:9"), "{tool}: {text}");
        assert!(text.contains("scripts/ui.sh"), "{tool}: {text}");
    }
}

// ---- The web server elrio starts by itself on a laptop ----

/// A person's laptop: a home folder and a port of its own, so that the server
/// elrio starts there is no other test's.
struct Laptop<'a> {
    sb: &'a Sandbox,
    home: tempfile::TempDir,
    port: u16,
}

impl Drop for Laptop<'_> {
    fn drop(&mut self) {
        let _ = self.cmd(&["serve", "--stop"]).output();
    }
}

impl<'a> Laptop<'a> {
    fn new(sb: &'a Sandbox) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Self {
            sb,
            home: tempfile::tempdir().unwrap(),
            port,
        }
    }

    /// elrio in the home folder, told of no store, as an agent's app
    /// starts it.
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(args)
            .current_dir(self.home.path())
            .env_clear()
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .env("HOME", self.home.path())
            .env("ELRIO_KEY_STORE", "file")
            .env("ELRIO_RUNTIME", "none")
            .env("ELRIO_PORT", self.port.to_string())
            .env("ELRIO_DB", &self.sb.db);
        c
    }

    /// An agent connected as `claude mcp add elrio -- elrio mcp` does it.
    fn agent(&self) -> Mcp {
        self.agent_from(self.cmd(&["mcp"]))
    }

    fn agent_from(&self, command: Command) -> Mcp {
        let mut mcp = Mcp::spawn_command(command);
        mcp.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "tester", "version": "1.0" }
            }),
        );
        mcp.notify("notifications/initialized");
        mcp
    }

    fn answers(&self) -> bool {
        TcpStream::connect(("127.0.0.1", self.port)).is_ok()
    }

    fn state_file(&self) -> PathBuf {
        self.home
            .path()
            .join(format!(".config/elrio/server-{}.json", self.port))
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.state_file()).unwrap()).unwrap()
    }
}

#[test]
fn the_mcp_server_starts_a_local_server_when_none_is_running() {
    let sb = Sandbox::new();
    let report = sb.launch(&[]);
    let laptop = Laptop::new(&sb);
    let mut mcp = laptop.agent();
    assert!(!laptop.answers(), "none until the agent uses elrio");
    let runs = mcp.call("list_runs", json!({}));
    assert!(runs.to_string().contains("COUNT-1"), "{runs}");
    // It uses the store the person's runs are in, from any folder.
    let out = report["steps"]["report"]["outputs"]["out"]
        .as_str()
        .unwrap();
    let file = mcp.call("read_file", json!({ "file": out }));
    assert!(file["text"].is_string(), "{file}");

    // It stays when the agent's app closes, and the next agent uses it too.
    let pid = laptop.state()["pid"].clone();
    // The list of processes does not show the database's password.
    let ps = Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let command = String::from_utf8_lossy(&ps.stdout).into_owned();
    assert!(command.contains("--background"), "{command}");
    assert!(!command.contains("postgres://"), "{command}");
    drop(mcp);
    assert!(laptop.answers(), "the pages stay open");
    laptop.agent().call("list_runs", json!({}));
    assert_eq!(laptop.state()["pid"], pid);

    // Starting one by hand says so, and there is a way to stop it.
    let by_hand = laptop.cmd(&["serve"]).output().unwrap();
    assert!(!by_hand.status.success());
    let said = String::from_utf8_lossy(&by_hand.stderr).into_owned();
    assert!(said.contains("elrio serve --stop"), "{said}");
    assert!(laptop.cmd(&["serve", "--stop"]).status().unwrap().success());
    assert!(!laptop.answers());
    let again = laptop.cmd(&["serve", "--stop"]).output().unwrap();
    assert!(String::from_utf8_lossy(&again.stdout).contains("not running"));
}

#[test]
fn an_agent_can_start_a_run_on_a_laptop_only_after_a_persons_yes() {
    let sb = Sandbox::new();
    let laptop = Laptop::new(&sb);
    let mut mcp = laptop.agent();
    let p = mcp.call(
        "preview_launch",
        json!({ "pipeline": "count", "options": {
            "samplesheet": sb.abs("data/samples.csv"), "header": sb.abs("data/words.txt")
        } }),
    );
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let text = started.to_string();
    assert!(text.contains("elrio approve"), "a person is asked: {text}");
    let runs = mcp.call("list_runs", json!({}));
    assert!(!runs.to_string().contains("COUNT-1"), "{runs}");
}

/// The tunnel to a team's install uses the same address, so an agent that was
/// given an address or a key must never get this laptop's runs instead.
#[test]
fn an_agent_given_an_address_or_a_key_never_starts_a_local_server() {
    let sb = Sandbox::new();
    let laptop = Laptop::new(&sb);
    let address = format!("http://127.0.0.1:{}", laptop.port);
    let mut keyed = laptop.cmd(&["mcp"]);
    keyed.env("ELRIO_KEY", "elrio_key_x");
    for command in [laptop.cmd(&["mcp", "--api", &address]), keyed] {
        let r = laptop.agent_from(command).call_raw("list_runs", json!({}));
        assert_eq!(r["isError"], true, "{r:#}");
        assert!(text_of(&r).contains("cannot reach"), "{r:#}");
        assert!(!laptop.state_file().exists());
    }
}

#[test]
fn an_agent_is_told_why_the_local_server_cannot_start() {
    let sb = Sandbox::new();
    let laptop = Laptop::new(&sb);
    let mut c = laptop.cmd(&["mcp"]);
    c.env("ELRIO_DB", "postgres://nobody:x@127.0.0.1:9/elrio");
    let r = laptop.agent_from(c).call_raw("list_runs", json!({}));
    assert_eq!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("cannot connect to"), "{r:#}");
}

#[test]
fn an_agent_is_told_when_another_program_has_the_port() {
    let sb = Sandbox::new();
    let laptop = Laptop::new(&sb);
    let other = std::net::TcpListener::bind(("127.0.0.1", laptop.port)).unwrap();
    std::thread::spawn(move || {
        for stream in other.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi",
            );
        }
    });
    let r = laptop.agent().call_raw("list_runs", json!({}));
    assert_eq!(r["isError"], true, "{r:#}");
    assert!(text_of(&r).contains("ELRIO_PORT"), "{r:#}");
}

/// After an upgrade, the server of the old version would go on answering.
#[test]
fn a_local_server_of_another_version_is_replaced() {
    let sb = Sandbox::new();
    let laptop = Laptop::new(&sb);
    laptop.agent().call("list_runs", json!({}));
    let mut state = laptop.state();
    let old = state["pid"].clone();
    state["version"] = json!("0.0.1");
    std::fs::write(laptop.state_file(), state.to_string()).unwrap();
    laptop.agent().call("list_runs", json!({}));
    assert_ne!(laptop.state()["pid"], old);
}

/// Its input is in S3, and no worker machine is up yet to copy it.
#[test]
fn a_run_that_waits_for_a_machine_to_copy_its_input_is_stopped() {
    let Some(folder) = s3_folder_of(&[("words.txt", b"one two\n")]) else {
        eprintln!("skipped: set ELRIO_TEST_S3=1");
        return;
    };
    let sb = Sandbox::new();
    sb.slow_pipeline(10);
    let server = sb.serve(&["--allow-launch", "--launch-workers"]);
    let words = format!("{}/words.txt", folder.trim_end_matches('/'));
    let asked = json!({ "pipeline": "slow", "options": { "words": words } });
    let p = server.post("/api/v1/launches/preview", &asked).json();
    let a = server.post("/api/v1/runs", &json!({ "preview": p["preview"] }));
    assert_eq!(a.status, 201, "{} {p}", a.error());
    let run = a.json()["run_id"].as_str().unwrap().to_owned();
    let waiting = "SELECT count(*) FROM elrio_tasks WHERE state = 'queued'";
    let deadline = Instant::now() + Duration::from_secs(30);
    while testkit::sql(&sb.db, waiting) != ["1"] {
        assert!(Instant::now() < deadline, "its copy was never queued");
        std::thread::sleep(Duration::from_millis(100));
    }
    let a = server.post(&format!("/api/v1/runs/{run}/stop"), &from_the_page());
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(wait_for_end(&sb, &run)["state"], "cancelled");
    // No machine is started for it any more.
    assert_eq!(testkit::sql(&sb.db, waiting), ["0"]);
}

// ---- S3 folders (with ELRIO_TEST_S3) ----

/// Puts two files in a fresh S3 folder and returns its `s3://` address.
fn s3_folder() -> Option<String> {
    s3_folder_of(&[
        ("samplesheet.csv", &b"sample,fastq_1\n"[..]),
        ("reads/S1_1.fastq.gz", b"ACGT"),
    ])
}

/// Puts `objects` in a fresh S3 folder and returns its `s3://` address.
fn s3_folder_of(objects: &[(&str, &[u8])]) -> Option<String> {
    use futures::{StreamExt, TryStreamExt};
    use object_store::{ObjectStoreExt, PutPayload, path::Path as ObjPath};
    // With ELRIO_TEST_S3 only.
    let base = testkit::s3_base()?;
    let bucket = base
        .trim_start_matches("s3://")
        .split('/')
        .next()
        .unwrap()
        .to_owned();
    let store = object_store::aws::AmazonS3Builder::from_env()
        .with_bucket_name(&bucket)
        .build()
        .unwrap();
    let prefix = format!("folders/{}", ulid::Ulid::generate());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(
        futures::stream::iter(objects)
            .map(|(name, bytes)| {
                let key = ObjPath::from(format!("{prefix}/{name}").as_str());
                let store = &store;
                async move { store.put(&key, PutPayload::from(bytes.to_vec())).await }
            })
            .buffer_unordered(16)
            .try_collect::<Vec<_>>(),
    )
    .unwrap();
    Some(format!("s3://{bucket}/{prefix}/"))
}

#[test]
fn the_api_lists_an_s3_folder() {
    let Some(folder) = s3_folder() else { return };
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let a = server.get(&format!("/api/v1/folders?location={folder}"));
    assert_eq!(a.status, 200, "{}", a.error());
    let v = a.json();
    assert_eq!(
        v["files"],
        json!([{ "name": "samplesheet.csv", "location": format!("{folder}samplesheet.csv"), "size": 15 }])
    );
    assert_eq!(v["folders"], json!([format!("{folder}reads/")]));
}

#[test]
fn an_agent_lists_an_s3_folder() {
    let Some(folder) = s3_folder() else { return };
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let mut mcp = Mcp::connect(&server.url(), "tester");
    let v = mcp.call("list_folder", json!({ "location": folder }));
    assert_eq!(v["files"][0]["name"], "samplesheet.csv", "{v:#}");
}

#[test]
fn an_agents_launch_says_which_steps_the_run_decides_how_often_to_run() {
    let sb = Sandbox::new();
    let spec = json!({
        "scheme": 1,
        "steps": {
            "list": {
                "env": { "process": {} },
                "command": { "script": "printf 'part\\np1\\n' > {outputs.parts}" },
                "outputs": { "parts": { "path": "parts.csv", "table": { "key": "part", "max_rows": 50 } } }
            },
            "part": {
                "for_each": "steps.list.outputs.parts",
                "env": { "process": {} },
                "command": { "script": "echo done > {outputs.out}" },
                "outputs": { "out": { "path": "out.txt" } }
            }
        }
    });
    let dir = sb.path("parts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pipeline.json"), spec.to_string()).unwrap();
    let out = sb.elrio(&["pipelines", "add", "parts", "./parts", "--version", "1.0"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect(&server.url(), "claude-code");
    let p = mcp.call(
        "preview_launch",
        json!({ "pipeline": "parts", "options": {} }),
    );
    let steps = json!([
        { "step": "list", "count": 1 },
        { "step": "part", "up_to": 50, "made_by": "list" }
    ]);
    assert_eq!(p["steps"], steps, "{p:#}");
    mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let summary = requests(&server)[0]["summary"].as_str().unwrap().to_owned();
    let said = "part running up to 50 times, after list makes its table";
    assert!(summary.contains(said), "{summary}");
}

/// Waits until every file of a cleanup is gone; returns the run's view.
fn wait_for_cleanup(server: &Server, run: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let view = server.get(&format!("/api/v1/runs/{run}")).json();
        if view["cleanup"]["done"] == true {
            return view;
        }
        assert!(Instant::now() < deadline, "not cleaned up: {view}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// An output of a finished run that only its next steps needed, and an end
/// result.
fn between_and_result(view: &Value) -> (Value, Value) {
    let outputs: Vec<&Value> = view["steps"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|s| s["outputs"].as_array().unwrap())
        .collect();
    let of = |result: bool| {
        let found = outputs.iter().find(|o| o["result"] == result);
        (*found.unwrap()).clone()
    };
    (of(false), of(true))
}

#[test]
fn a_run_is_cleaned_up_from_its_page() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let path = "/api/v1/runs/COUNT-1/clean-up";
    // Off without --allow-launch, like starting runs.
    let off = sb.serve(&[]);
    assert_eq!(off.post(path, &from_the_page()).status, 403);
    drop(off);
    let server = sb.serve(&["--allow-launch"]);
    let preview = server.get(path).json();
    assert!(preview["files"].as_u64().unwrap() > 0, "{preview}");
    assert_eq!(preview["in_s3"], false, "{preview}");
    let (between, result) = between_and_result(&server.get("/api/v1/runs/COUNT-1").json());
    let a = server.post(path, &from_the_page());
    assert_eq!(a.status, 200, "{}", a.error());
    assert_eq!(a.json()["files"], preview["files"]);
    let view = wait_for_cleanup(&server, "COUNT-1");
    assert_eq!(view["cleanup"]["by"], json!({ "type": "web_page" }));
    // The file says why it is gone, and where it came from.
    let digest = between["digest"].as_str().unwrap();
    for ask in ["", "/download"] {
        let gone = server.get(&format!("/api/v1/files/{digest}{ask}"));
        assert_eq!(gone.status, 404);
        assert!(
            gone.error().contains("deleted when COUNT-1 was cleaned up"),
            "{}",
            gone.error()
        );
    }
    let from = server.get(&format!("/api/v1/files/{digest}/provenance"));
    assert_eq!(from.status, 200, "{}", from.error());
    let digest = result["digest"].as_str().unwrap();
    assert_eq!(server.get(&format!("/api/v1/files/{digest}")).status, 200);
    let history = server.get("/api/v1/runs/COUNT-1/history").json();
    assert_eq!(history["deeds"][0]["type"], "cleaned_up", "{history}");
    let again = server.post(path, &from_the_page());
    assert_eq!(again.status, 400);
    assert!(again.error().contains("cleaned up already"));
    assert_eq!(server.get(path).status, 400);
}

#[test]
fn an_agent_cleans_up_a_run_only_after_a_persons_yes() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let url = server.url();
    let mut no = Mcp::connect_answering(&url, "claude-code", Some("decline"));
    let r = no.call_raw("clean_up_run", json!({ "run": "COUNT-1" }));
    assert!(text_of(&r).contains("nothing was deleted"), "{r:#}");
    let view = server.get("/api/v1/runs/COUNT-1").json();
    assert_eq!(view["cleanup"], Value::Null, "{view}");
    let mut yes = Mcp::connect_answering(&url, "claude-code", Some("accept"));
    let r = yes.call_raw("clean_up_run", json!({ "run": "COUNT-1" }));
    assert!(text_of(&r).contains("COUNT-1 is being cleaned up"), "{r:#}");
    let view = wait_for_cleanup(&server, "COUNT-1");
    assert_eq!(
        view["cleanup"]["by"],
        json!({ "type": "agent", "name": "claude-code" })
    );
    assert_eq!(
        view["cleanup"]["approved_by"],
        json!({ "type": "prompt", "app": "claude-code" })
    );
}

#[test]
fn a_waiting_cleanup_is_approved_at_the_command_line() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    let server = sb.serve(&["--allow-launch"]);
    let api = server.url();
    let mut mcp = Mcp::connect(&api, "claude-desktop");
    let r = mcp.call_raw("clean_up_run", json!({ "run": "COUNT-1" }));
    assert!(text_of(&r).contains("elrio approve"), "{r:#}");
    let request = r["structuredContent"]["request"].as_str().unwrap();
    let out = sb.elrio(&["approve", "--api", &api]);
    let listing = String::from_utf8_lossy(&out.stdout);
    let line = format!("{request}  claude-desktop asks to clean up COUNT-1");
    assert!(listing.contains(&line), "{listing}");
    let out = sb.elrio(&["approve", request, "--api", &api]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(said, "Approved. COUNT-1 is being cleaned up.\n", "{out:?}");
    wait_for_cleanup(&server, "COUNT-1");
}

/// A cleanup that a crash interrupted, here one whose files never went.
#[test]
fn elrio_serve_finishes_an_interrupted_cleanup() {
    let sb = Sandbox::new();
    sb.launch(&[]);
    sb.elrio(&["runs", "clean-up", "COUNT-1", "--yes"]);
    testkit::sql(
        &sb.db,
        "ALTER TABLE elrio_events DISABLE TRIGGER USER; DELETE FROM elrio_events WHERE kind = 'run_cleaned_up'",
    );
    let server = sb.serve(&["--allow-launch"]);
    wait_for_cleanup(&server, "COUNT-1");
}

/// Two steps, the first of which `loud` leaves out.
fn loud_pipeline(sb: &Sandbox) {
    let step = |argv: Value, input: Value| {
        json!({
            "env": { "process": {} },
            "command": { "argv": argv },
            "inputs": { "w": input },
            "outputs": { "out": { "path": "out.txt" } }
        })
    };
    let mut upper = step(
        json!(["toytool", "case", "upper", "{inputs.w}", "{outputs.out}"]),
        json!({ "from": "inputs.words" }),
    );
    upper["when"] = json!({ "setting": "loud", "equals": true });
    let mut spec = json!({
        "scheme": 1,
        "inputs": { "words": {} },
        "settings": {
            "loud": { "type": "yes_no", "default": true, "description": "Use capitals." },
            "group": { "type": "text" }
        },
        "steps": {
            "upper": upper,
            "repeat": step(
                json!([]),
                json!({ "from": "steps.upper.outputs.out", "otherwise": "inputs.words" }),
            )
        }
    });
    spec["steps"]["repeat"]["command"] = json!({ "script": "echo {settings.group} > {outputs.out}; cat {inputs.w} >> {outputs.out}" });
    sb.write_pipeline("loud", &spec);
    sb.add("loud");
}

#[test]
fn an_agent_chooses_settings_and_the_person_sees_them_before_saying_yes() {
    let sb = Sandbox::new();
    loud_pipeline(&sb);
    let server = sb.serve(&["--allow-launch"]);
    let mut mcp = Mcp::connect_answering(&server.url(), "claude-code", Some("accept"));
    let listed = mcp.call("list_pipelines", json!({}));
    assert!(listed.to_string().contains("Use capitals."), "{listed:#}");
    let launch = |settings: Value| json!({ "pipeline": "loud", "options": { "words": sb.abs("data/words.txt") }, "settings": settings });
    // What is wrong is an answer for the person, and nothing starts.
    let wrong = mcp.call("preview_launch", launch(json!({ "loud": "loudly" })));
    let problems = wrong["problems"].as_array().unwrap();
    let said: Vec<(&str, &str)> = problems
        .iter()
        .map(|p| {
            (
                p["setting"].as_str().unwrap(),
                p["message"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            ("group", "group must be chosen"),
            ("loud", "loud must be yes or no, not \"loudly\"")
        ]
    );
    let p = mcp.call(
        "preview_launch",
        launch(json!({ "loud": false, "group": "ctrl" })),
    );
    assert_eq!(p["left_out"], json!({ "upper": "loud is no" }));
    assert_eq!(
        p["settings"]["loud"],
        json!({ "value": false, "default": true })
    );
    assert_eq!(p["steps"], json!([{ "step": "repeat", "count": 1 }]));
    let started = mcp.call("start_launch", json!({ "preview": p["preview"] }));
    let message = mcp.prompts[0]["message"].as_str().unwrap();
    assert!(message.contains(", with group ctrl, loud no"), "{message}");
    let run = started["run_id"].as_str().unwrap();
    let chosen = server.get(&format!("/api/v1/runs/{run}")).json();
    assert_eq!(chosen["chosen"]["group"], json!({ "value": "ctrl" }));
    assert_eq!(chosen["left_out"], json!({ "upper": "loud is no" }));
}

#[test]
fn a_setting_that_the_pipeline_does_not_have_is_refused_by_the_api() {
    let sb = Sandbox::new();
    loud_pipeline(&sb);
    let server = sb.serve(&["--allow-launch"]);
    let words = sb.abs("data/words.txt");
    let a = server.post(
        "/api/v1/launches/preview",
        &json!({ "pipeline": "loud", "options": { "words": words }, "settings": { "lowd": true } }),
    );
    assert_eq!(a.status, 400);
    assert!(
        a.error().contains("loud has no setting lowd"),
        "{}",
        a.error()
    );
}
