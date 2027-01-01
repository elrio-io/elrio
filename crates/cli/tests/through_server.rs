//! Commands that look at an `elrio serve` with `--api` (ARCHITECTURE.md §19):
//! they say what the same command says on the server's machine, and need no
//! database. Logins are in `sign_in.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Nothing listens there, so a command that opens the database fails.
const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none";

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

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Sandbox {
    dir: tempfile::TempDir,
    /// A person's own computer: no store, no history.
    laptop: tempfile::TempDir,
    db: String,
    /// `ELRIO_CAS`: empty for files kept in the store's folder.
    cas: String,
}

impl Sandbox {
    /// The toy fixture, with `count` in the catalogue and project ATLAS.
    fn new() -> Self {
        Self::with_files_in(String::new())
    }

    fn with_files_in(cas: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let toy = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        copy_dir(&toy, dir.path());
        let sb = Self {
            dir,
            laptop: tempfile::tempdir().unwrap(),
            db: testkit::fresh_db(),
            cas,
        };
        let count = ["pipelines", "add", "count", "./pipelines/count"];
        sb.ok(&[&count[..], &["--version", "1.0"]].concat());
        sb.ok(&["projects", "add", "Tumour atlas", "--key", "ATLAS"]);
        sb
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.arg("--store")
            .arg(self.dir.path().join("store"))
            .args(["--db", &self.db])
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("ELRIO_API")
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            );
        if !self.cas.is_empty() {
            c.env("ELRIO_CAS", &self.cas);
        }
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    }

    fn count(&self, more: &[&str]) {
        let run = ["run", "count", "--samplesheet", "data/samples.csv"];
        let header = ["--header", "data/words.txt"];
        self.ok(&[&run[..], &header, more].concat());
    }

    fn serve(&self, listen: &str) -> Server {
        let mut child = self
            .cmd(&["serve", "--listen", listen])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        said.read_line(&mut line).unwrap();
        let Some(at) = line.trim().strip_prefix("elrio serve: listening on ") else {
            said.read_to_string(&mut line).unwrap();
            panic!("{line}");
        };
        Server {
            child,
            api: at.to_owned(),
        }
    }

    /// The command as typed on a laptop that has no database.
    fn laptop(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(["--db", NO_DATABASE])
            .args(args)
            .current_dir(self.laptop.path())
            .env("HOME", self.laptop.path())
            .env("XDG_CONFIG_HOME", self.laptop.path().join("config"))
            .env("ELRIO_KEY_STORE", "file")
            .env_remove("ELRIO_API")
            .env_remove("ELRIO_STORE");
        c
    }

    /// Fails unless `args` say the same through the server as beside it.
    fn same(&self, server: &Server, args: &[&str]) -> Output {
        let here = self.cmd(args).output().unwrap();
        let there = self
            .laptop(&[args, &["--api", &server.api]].concat())
            .output()
            .unwrap();
        assert_eq!(
            text(&there.stdout),
            text(&here.stdout),
            "{args:?}: {}",
            text(&there.stderr)
        );
        assert_eq!(text(&there.stderr), text(&here.stderr), "{args:?}");
        assert_eq!(there.status.code(), here.status.code(), "{args:?}");
        there
    }
}

struct Server {
    child: Child,
    api: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stopped with its test, also when that fails.
struct Stopped(Child);

impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn every_command_that_looks_says_the_same_through_a_server_without_a_database() {
    let sb = Sandbox::new();
    sb.count(&["--project", "ATLAS", "--title", "First try"]);
    sb.count(&["--reuse-from", "COUNT-1", "--rerun", "report"]);
    // One that fails, and names no pipeline in the catalogue.
    let spec = std::fs::read_to_string(sb.dir.path().join("pipelines/count/pipeline.json"));
    let mut spec: Value = serde_json::from_str(&spec.unwrap()).unwrap();
    spec["steps"]["report"]["command"] =
        json!({ "script": "toytool say stderr broken && toytool no-such-command" });
    let folder = sb.dir.path().join("pipelines/count");
    std::fs::write(folder.join("pipeline.json"), spec.to_string()).unwrap();
    let failed = sb
        .cmd(&["run", "./pipelines/count", "--samplesheet"])
        .args(["data/samples.csv", "--header", "data/words.txt"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1), "{}", text(&failed.stderr));
    sb.ok(&["analyses", "add", "Batch 3", "--project", "ATLAS"]);
    sb.ok(&["runs", "file", "COUNT-1", "--analysis", "1"]);
    sb.ok(&["runs", "sign-off", "COUNT-1", "--accept"]);
    let add = ["accounts", "add", "priya@example.com", "--name"];
    sb.ok(&[&add[..], &["Priya Shah", "--role", "admin"]].concat());
    sb.ok(&["projects", "members", "ATLAS", "add", "1"]);
    let folders = ["projects", "folders", "ATLAS"];
    sb.ok(&[&folders[..], &["add", "s3://lab-data/atlas/"]].concat());

    let view: Value = serde_json::from_str(&sb.ok(&["runs", "--json"])).unwrap();
    let first = view[2]["run_id"].as_str().unwrap();
    let server = sb.serve("127.0.0.1:0");
    let status = sb.same(&server, &["status"]);
    assert!(text(&status.stdout).contains("Failed"));
    // What the report step of COUNT-1 made, by its fingerprint.
    let made = sb.ok(&["watch", "COUNT-1", "--json"]);
    let made = made
        .lines()
        .filter_map(|l| l.split("\"manifest\":\"").nth(1))
        .filter_map(|l| l.split('"').next())
        .next_back()
        .unwrap()
        .to_owned();
    let traced = sb.same(&server, &["provenance", &made, "--recursive"]);
    assert!(text(&traced.stdout).contains("<- step"));
    assert!(!sb.same(&server, &["cat", &made]).stdout.is_empty());

    for args in [
        &["status", "--run", "COUNT-1"][..],
        &["status", "--run", first, "--json"],
        &["status", "--run", "COUNT-2"],
        &["runs"],
        &["runs", "--json"],
        &["runs", "--limit", "1"],
        &["runs", "--project", "ATLAS"],
        &["runs", "--analysis", "1"],
        &["runs", "--project", "NONE"],
        &["runs", "--analysis", "9"],
        &["logs", "count[first]", "--run", "COUNT-1"],
        &["logs", "report"],
        &["logs", "report", "--json"],
        &["logs", "report", "--stderr"],
        &["logs", "report", "--stdout"],
        &["logs", "report", "--follow"],
        &["watch", "COUNT-1"],
        &["watch", "COUNT-1", "--json"],
        &["watch"],
        &["compare", "COUNT-1", "COUNT-2"],
        &["compare", "COUNT-1", "COUNT-2", "--json"],
        &["compare", "COUNT-1", "COUNT-DRAFT-1"],
        &["provenance", &made, "--json"],
        &["analyses"],
        &["analyses", "--json"],
        &["projects"],
        &["projects", "--json"],
        &["projects", "members", "ATLAS"],
        &["projects", "folders", "ATLAS"],
        &["accounts"],
        &["accounts", "--json"],
        &["pipelines"],
        &["pipelines", "--json"],
        &["builds"],
        &["builds", "--json"],
    ] {
        sb.same(&server, args);
    }
}

#[test]
fn a_result_is_traced_back_through_a_table_made_during_the_run() {
    let sb = Sandbox::new();
    sb.ok(&["pipelines", "new", "toy"]);
    let spec = std::fs::read_to_string(sb.dir.path().join("spec.json")).unwrap();
    let mut spec: Value = serde_json::from_str(&spec).unwrap();
    let step = |command: &str| {
        json!({
            "env": { "process": {} },
            "command": { "script": command },
            "outputs": { "out": { "path": "out.csv" } }
        })
    };
    let mut list = step("printf 'part\\np1\\n' > {outputs.out}");
    list["outputs"]["out"]["table"] = json!({ "key": "part" });
    let mut part = step("echo {key} > {outputs.out}");
    part["for_each"] = json!("steps.list.outputs.out");
    spec["steps"] = json!({ "list": list, "part": part });
    std::fs::write(sb.dir.path().join("spec.json"), spec.to_string()).unwrap();
    let report: Value = serde_json::from_str(&sb.ok(&["--json", "run", "spec.json"])).unwrap();
    let made = report["steps"]["part[p1]"]["outputs"]["out"].as_str();
    let args = ["provenance", made.unwrap(), "--recursive"];

    let server = sb.serve("127.0.0.1:0");
    let traced = text(&sb.same(&server, &args).stdout);
    assert!(
        traced.contains("runs over the table out of step list = "),
        "{traced}"
    );
    assert!(traced.contains("<- step list (outputs: out)"), "{traced}");
    sb.same(&server, &[&args[..], &["--json"]].concat());
    sb.same(&server, &["status", "--json"]);
}

#[test]
fn a_list_longer_than_a_page_of_the_api_comes_whole() {
    let sb = Sandbox::new();
    sb.count(&[]);
    // 204 more runs, each with only its start, as copies of the first's.
    testkit::sql(
        &sb.db,
        "INSERT INTO elrio_events (run_id, ts_ms, kind, payload)
         SELECT '01KCZ3M9Q8T0V7Y4W2N6R5' || lpad(n::text, 4, '0'), e.ts_ms + n, e.kind, e.payload
         FROM generate_series(1, 204) n, elrio_events e WHERE e.kind = 'run_started'",
    );
    let server = sb.serve("127.0.0.1:0");
    let args = ["runs", "--limit", "203", "--json", "--api", &server.api];
    let out = sb.laptop(&args).output().unwrap();
    let runs: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(runs.len(), 203);
    let ids: std::collections::BTreeSet<_> = runs.iter().map(|r| r["run_id"].as_str()).collect();
    assert_eq!(ids.len(), 203, "each run once");
}

#[test]
fn the_setting_sends_every_command_that_looks_to_the_server() {
    let sb = Sandbox::new();
    sb.count(&[]);
    let server = sb.serve("127.0.0.1:0");
    let runs = |c: &mut Command| text(&c.output().unwrap().stdout);
    let out = runs(sb.laptop(&["runs"]).env("ELRIO_API", &server.api));
    assert!(out.starts_with("COUNT-1 "), "{out}");
    // `--api` wins, before or after the command.
    let away = "http://127.0.0.1:1";
    for args in [
        ["--api", &server.api, "runs"],
        ["runs", "--api", &server.api],
    ] {
        let out = runs(sb.laptop(&args).env("ELRIO_API", away));
        assert!(out.starts_with("COUNT-1 "), "{args:?}: {out}");
    }
    let out = sb.laptop(&["runs", "--api", away]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let said = text(&out.stderr);
    assert!(
        said.contains("cannot reach elrio serve at http://127.0.0.1:1"),
        "{said}"
    );
}

#[test]
fn a_runs_results_are_saved_from_a_server_as_beside_it() {
    results_are_saved_from_a_server(&Sandbox::new());
}

/// The server then answers with links straight to S3.
#[test]
fn a_runs_results_are_saved_from_a_server_with_its_files_in_s3() {
    let Some(base) = testkit::s3_base() else {
        return; // run by CI, which sets ELRIO_TEST_S3
    };
    let folder = tempfile::tempdir().unwrap();
    let prefix = folder.path().file_name().unwrap().to_str().unwrap();
    let cas = format!("{base}/{}", prefix.trim_start_matches('.'));
    results_are_saved_from_a_server(&Sandbox::with_files_in(cas));
}

fn results_are_saved_from_a_server(sb: &Sandbox) {
    let spec = json!({
        "scheme": 1,
        "pipeline": "count",
        "steps": {
            "text": {
                "env": { "process": {} },
                "command": { "script": "echo words > {outputs.out}" },
                "outputs": { "out": { "path": "text.txt" } }
            },
            "site": {
                "env": { "process": {} },
                "command": { "script": "mkdir -p {outputs.out}/a/b && cat {inputs.src} > {outputs.out}/a/b/go && chmod +x {outputs.out}/a/b/go && echo page > {outputs.out}/index.html" },
                "inputs": { "src": { "from": "steps.text.outputs.out" } },
                "outputs": { "out": { "path": "site", "kind": "dir" } }
            }
        }
    });
    std::fs::write(sb.dir.path().join("site.json"), spec.to_string()).unwrap();
    sb.ok(&["run", "site.json"]);
    let server = sb.serve("127.0.0.1:0");
    let find = |dir: &Path| {
        let mut c = Command::new("find");
        let out = c.args([".", "-type", "f"]).current_dir(dir).output();
        let mut found: Vec<(String, Vec<u8>, bool)> = text(&out.unwrap().stdout)
            .lines()
            .map(|l| {
                use std::os::unix::fs::PermissionsExt;
                let path = dir.join(l);
                let mode = path.metadata().unwrap().permissions().mode();
                (
                    l.to_owned(),
                    std::fs::read(&path).unwrap(),
                    mode & 0o100 != 0,
                )
            })
            .collect();
        found.sort();
        found
    };
    for more in [&[][..], &["--all"]] {
        let folder = format!("results{}", more.len());
        let args = [&["export", "COUNT-DRAFT-1", &folder], more].concat();
        sb.ok(&args);
        let out = sb
            .laptop(&[&args[..], &["--api", &server.api]].concat())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        let there = find(&sb.laptop.path().join(&folder));
        assert_eq!(there, find(&sb.dir.path().join(&folder)));
        assert_eq!(there.len(), 2 + more.len());
    }
    let out = sb
        .laptop(&["export", "COUNT-DRAFT-9", "--api", &server.api])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!sb.laptop.path().join("COUNT-DRAFT-9").exists());
}

/// Running it on the laptop instead would put the work in another history.
#[test]
fn a_command_that_changes_something_is_refused_and_not_done_on_this_computer() {
    let sb = Sandbox::new();
    sb.count(&[]);
    let server = sb.serve("127.0.0.1:0");
    let before = sb.ok(&["runs", "--json"]);
    for args in [
        &["run", "count", "--samplesheet", "data/samples.csv"][..],
        &["plan", "spec.json"],
        &["runs", "title", "COUNT-1", "Mine"],
        &["runs", "sign-off", "COUNT-1", "--accept"],
        &["projects", "add", "Other", "--key", "OTHER"],
        &["accounts", "add", "eve@example.com", "--name", "Eve"],
        &["pipelines", "retire", "count", "1.0"],
    ] {
        // Beside the database, so that only the refusal can stop it.
        for by_setting in [false, true] {
            let mut c = sb.cmd(args);
            if by_setting {
                c.env("ELRIO_API", &server.api);
            } else {
                c.args(["--api", &server.api]);
            }
            let out = c.output().unwrap();
            let said = text(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {said}");
            assert!(said.contains("you can only look"), "{args:?}: {said}");
            assert!(said.contains(&server.api), "{args:?}: {said}");
        }
    }
    assert_eq!(sb.ok(&["runs", "--json"]), before);
    assert!(!sb.ok(&["projects"]).contains("OTHER"));
    assert!(!sb.ok(&["accounts"]).contains("eve"));
    assert!(!sb.ok(&["pipelines"]).contains("retired"));
    // What works on this machine takes no server, and ignores the setting.
    let out = sb.cmd(&["db", "ping", "--api", &server.api]).output();
    let said = text(&out.unwrap().stderr);
    assert!(said.contains("works on this computer"), "{said}");
    let ping = sb
        .cmd(&["db", "ping"])
        .env("ELRIO_API", &server.api)
        .output();
    assert!(ping.unwrap().status.success());
}

#[test]
fn approve_asks_the_server_that_the_setting_names() {
    let sb = Sandbox::new();
    let server = sb.serve("127.0.0.1:0");
    let out = sb
        .laptop(&["approve"])
        .env("ELRIO_API", &server.api)
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "Nothing is waiting for a person.\n");
}

#[test]
fn watch_and_a_followed_log_go_on_while_the_run_does_and_after_the_server_restarts() {
    let sb = Sandbox::new();
    let gate = testkit::Gate::new(sb.dir.path());
    let file = sb.dir.path().join("pipelines/count/pipeline.json");
    let mut spec: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    spec["steps"]["report"]["command"] = json!({ "script": format!(
        "toytool say stdout started && toytool use --hold-until {} /dev/null && toytool say stdout finished && toytool concat {{outputs.out}} {{inputs.header}} {{inputs.counts}}",
        gate.path()
    ) });
    std::fs::write(&file, spec.to_string()).unwrap();
    let mut run = sb
        .cmd(&["run", "./pipelines/count", "--samplesheet"])
        .args(["data/samples.csv", "--header", "data/words.txt"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut server = sb.serve("127.0.0.1:0");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !text(&sb.cmd(&["logs", "report"]).output().unwrap().stdout).contains("started") {
        assert!(Instant::now() < deadline, "the step never started");
        std::thread::sleep(Duration::from_millis(100));
    }
    let piped = |args: &[&str]| {
        sb.laptop(&[args, &["--api", &server.api]].concat())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut watch = piped(&["watch"]);
    let mut lines = BufReader::new(watch.stdout.take().unwrap());
    let mut seen = String::new();
    while !seen.contains("report") {
        assert!(lines.read_line(&mut seen).unwrap() > 0, "{seen}");
    }
    assert!(seen.contains("running"), "{seen}");

    // The server goes, and comes back at the same address.
    let listen = server.api.trim_start_matches("http://").to_owned();
    server.child.kill().unwrap();
    server.child.wait().unwrap();
    let mut said = BufReader::new(watch.stderr.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert!(line.contains("trying again until it answers"), "{line}");
    server = sb.serve(&listen);
    let log = sb
        .laptop(&["logs", "report", "--follow", "--api", &server.api])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    gate.open();
    let log = log.wait_with_output().unwrap();
    assert_eq!(text(&log.stdout), "started\nfinished\n");
    lines.read_to_string(&mut seen).unwrap();
    assert!(watch.wait().unwrap().success(), "{seen}");
    assert!(seen.ends_with("Succeeded\n"), "{seen}");
    assert_eq!(seen.matches("run COUNT-DRAFT-1").count(), 1, "{seen}");
    assert!(run.wait().unwrap().success());
}

/// A new stream says who waits only if somebody does.
#[test]
fn watch_stops_saying_that_a_step_waits_once_it_runs_though_the_server_was_away() {
    let sb = Sandbox::new();
    let gate = testkit::Gate::new(sb.dir.path());
    let file = sb.dir.path().join("pipelines/count/pipeline.json");
    let mut spec: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let script = spec["steps"]["count"]["command"]["script"]
        .as_str()
        .unwrap();
    spec["steps"]["count"]["command"]["script"] = json!(format!(
        "toytool use --hold-until {} /dev/null && {script}",
        gate.path()
    ));
    std::fs::write(&file, spec.to_string()).unwrap();
    // No worker is running yet, so its steps wait for one.
    let run = sb
        .cmd(&["run", "./pipelines/count", "--workers", "--samplesheet"])
        .args(["data/samples.csv", "--header", "data/words.txt"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut run = Stopped(run);
    let status_line = |state: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let out = text(&sb.cmd(&["status"]).output().unwrap().stdout);
            let line = out
                .lines()
                .find(|l| l.contains("count[") && l.contains(state));
            if let Some(l) = line {
                return l.split_whitespace().next().unwrap().to_owned();
            }
            assert!(Instant::now() < deadline, "no step is {state}: {out}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    status_line("queued");
    let mut server = sb.serve("127.0.0.1:0");
    let watch = sb
        .laptop(&["watch", "--api", &server.api])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut watch = Stopped(watch);
    let lines = BufReader::new(watch.0.stdout.take().unwrap()).lines();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || lines.map_while(Result::ok).try_for_each(|l| tx.send(l)));
    let shows = |step: &str, state: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        while !seen
            .last()
            .is_some_and(|l: &String| l.contains(step) && l.contains(state))
        {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(l) => seen.push(l),
                Err(_) => panic!("watch never showed {step} {state}: {seen:#?}"),
            }
        }
    };
    shows("count[", "queued");

    // While the server is away, a worker takes them.
    let listen = server.api.trim_start_matches("http://").to_owned();
    server.child.kill().unwrap();
    server.child.wait().unwrap();
    let mut said = BufReader::new(watch.0.stderr.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert!(line.contains("trying again until it answers"), "{line}");
    let _worker = Stopped(sb.cmd(&["worker", "--id", "w"]).spawn().unwrap());
    let step = status_line("running");
    let _server = sb.serve(&listen);
    shows(&step, "running");

    gate.open();
    assert!(watch.0.wait().unwrap().success());
    assert!(run.0.wait().unwrap().success());
}

#[test]
fn watch_through_a_server_ends_when_the_run_is_lost() {
    let sb = Sandbox::new();
    let mut run = sb
        .cmd(&["run", "./pipelines/count", "--workers", "--samplesheet"])
        .args(["data/samples.csv", "--header", "data/words.txt"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !sb.cmd(&["status"]).output().unwrap().status.success() {
        assert!(Instant::now() < deadline, "the run never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Its process dies without a word, and nobody took the run over in time.
    run.kill().unwrap();
    run.wait().unwrap();
    testkit::sql(
        &sb.db,
        "UPDATE elrio_runs SET last_seen = now() - interval '2 hours'",
    );
    let server = sb.serve("127.0.0.1:0");
    let mut watch = sb
        .laptop(&["watch", "--api", &server.api])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Long, because a database that has only just started makes no run lost
    // for its first minute.
    let deadline = Instant::now() + Duration::from_secs(90);
    while watch.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            watch.kill().unwrap();
            panic!("watch goes on after the run is lost");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = watch.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stdout).contains("lost"), "{}", text(&out.stdout));
}

/// As when the person may no longer see the run: the answer ends, but not
/// with the line that ends a log.
#[test]
fn a_log_that_the_server_cuts_short_is_an_error() {
    let sb = Sandbox::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut [0; 4096]).unwrap();
        let line = json!({"type": "output", "stream": "stdout", "ts_ms": null, "text": "half\n"});
        let body = format!("{line}\n");
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all((head + &body).as_bytes()).unwrap();
    });
    let args = ["logs", "report", "--run", "COUNT-1", "--api", &api];
    let out = sb.laptop(&args).output().unwrap();
    assert_eq!(text(&out.stdout), "half\n");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let said = text(&out.stderr);
    assert!(said.contains("before its end"), "{said}");
}

#[test]
fn adding_a_pipeline_without_a_browser_asks_the_server_that_the_setting_names() {
    let sb = Sandbox::new();
    let server = sb.serve("127.0.0.1:0");
    let add = ["pipelines", "add", "count", "./x", "--version", "2.0"];
    let add = [&add[..], &["--no-browser"]].concat();
    let said = |c: &mut Command| {
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        text(&out.stderr)
    };
    // This server adds none, and says so itself.
    let by_setting = said(sb.laptop(&add).env("ELRIO_API", &server.api));
    let by_name = said(&mut sb.laptop(&[&add[..], &["--api", &server.api]].concat()));
    assert_eq!(by_setting, by_name);
    let alone = said(&mut sb.laptop(&add));
    assert!(alone.contains("--no-browser needs --api"), "{alone}");
}

/// From S3 a file comes by a signed link, straight from the bucket.
#[test]
fn a_file_in_s3_is_printed_and_one_changed_there_is_said_to_be_wrong() {
    let Some(base) = testkit::s3_base() else {
        eprintln!("skipped: set ELRIO_TEST_S3=1");
        return;
    };
    let cas = format!("{base}/through-{}", std::process::id());
    let sb = Sandbox::with_files_in(cas.clone());
    sb.count(&[]);
    let server = sb.serve("127.0.0.1:0");
    let history = sb.ok(&["watch", "COUNT-1", "--json"]);
    let manifest = history.rsplit("\"manifest\":\"").next().unwrap();
    let made = manifest.split('"').next().unwrap();
    let cat = || {
        sb.laptop(&["cat", made, "--api", &server.api])
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .output()
            .unwrap()
    };
    let out = cat();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), sb.ok(&["cat", made]));
    let hex = made.rsplit(':').next().unwrap();
    testkit::overwrite_s3(&cas, hex, "changed");
    let out = cat();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("do not use it"));
}
