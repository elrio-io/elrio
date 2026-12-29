//! A laptop's Docker has a fixed share of memory: a step that asks for more is
//! warned about before anything runs (ARCHITECTURE.md §6.4). A
//! stand-in `docker` reports the memory, so no Docker is needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// A stand-in for `docker` that has `mem_mb` of memory and one image.
fn fake_docker(dir: &Path, mem_mb: u64) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
case "$*" in
  "version"*) echo 27.0 ;;
  "info --format {{{{.MemTotal}}}}") echo {bytes} ;;
  "info --format {{{{.OSType}}}}/{{{{.Architecture}}}}") echo linux/x86_64 ;;
  "info"*) echo "cgroupfs 2" ;;
  "image inspect"*) echo '[{{"Id":"sha256:{id}","Os":"linux","Architecture":"amd64","RepoDigests":["alpine@sha256:{id}"]}}]' ;;
  "ps"*) ;;
  *) echo "the stand-in docker cannot $*" >&2; exit 1 ;;
esac
"#,
        bytes = mem_mb * 1024 * 1024,
        id = "a".repeat(64),
    );
    let path = bin.join("docker");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
    bin: PathBuf,
}

impl Sandbox {
    /// The container fixture, with `repeat` asking for `repeat_mb`, on a
    /// Docker with `docker_mb`.
    fn new(repeat_mb: u64, docker_mb: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        let mut spec: Value =
            serde_json::from_slice(&std::fs::read(root.join("toy-container/spec.json")).unwrap())
                .unwrap();
        spec["steps"]["repeat"]["resources"] =
            serde_json::json!({ "cpus": 1, "memory_mb": repeat_mb });
        std::fs::write(
            dir.path().join("spec.json"),
            serde_json::to_vec(&spec).unwrap(),
        )
        .unwrap();
        std::fs::copy(
            root.join("toy/data/words.txt"),
            dir.path().join("data/words.txt"),
        )
        .unwrap();
        let bin = fake_docker(dir.path(), docker_mb);
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
            bin,
        };
        let out = sb.elrio(&["pipelines", "new", "toy"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        sb
    }

    fn elrio(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--store", "store", "--db", &self.db, "--runtime", "docker"])
            .args(args)
            .env("PATH", path)
            .current_dir(self.dir.path())
            .output()
            .unwrap()
    }
}

#[test]
fn a_step_that_asks_for_more_memory_than_docker_has_is_warned_about() {
    let sb = Sandbox::new(16_000, 7_839);
    let out = sb.elrio(&["plan", "spec.json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("warning: repeat asks for 16,000 MB of memory, but Docker has 7,839 MB"),
        "{said}"
    );
    assert!(said.contains("Settings, under Resources"), "{said}");
    // Only the step that does not fit.
    assert!(!said.contains("transform"), "{said}");
    // The same warning before a run starts.
    let out = sb.elrio(&["run", "spec.json"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("warning: repeat asks for 16,000 MB"),
        "{said}"
    );
}

#[test]
fn steps_that_fit_in_dockers_memory_are_not_warned_about() {
    let sb = Sandbox::new(2_000, 7_839);
    let out = sb.elrio(&["plan", "spec.json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!said.contains("warning"), "{said}");
}

#[test]
fn a_preview_on_the_web_warns_too() {
    use std::io::{BufRead, BufReader};
    let sb = Sandbox::new(16_000, 7_839);
    // Version 1.0 of toy, from the folder toy/ (the same spec).
    let toy = sb.dir.path().join("toy");
    std::fs::create_dir_all(toy.join("data")).unwrap();
    std::fs::copy(sb.dir.path().join("spec.json"), toy.join("pipeline.json")).unwrap();
    std::fs::copy(
        sb.dir.path().join("data/words.txt"),
        toy.join("data/words.txt"),
    )
    .unwrap();
    let out = sb.elrio(&["pipelines", "add", "toy", "./toy", "--version", "1.0"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let path = format!(
        "{}:{}",
        sb.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["--store", "store", "--db", &sb.db, "--runtime", "docker"])
        .args(["serve", "--listen", "127.0.0.1:0", "--allow-launch"])
        .env("PATH", path)
        .current_dir(sb.dir.path())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line.trim().rsplit("http://").next().unwrap().to_owned();
    let preview: Value = tokio::runtime::Runtime::new().unwrap().block_on(async {
        reqwest::Client::new()
            .post(format!("http://{addr}/api/v1/launches/preview"))
            .json(&serde_json::json!({ "pipeline": "toy" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    });
    let _ = child.kill();
    let _ = child.wait();
    let warnings = preview["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("{preview:#}"));
    assert_eq!(warnings.len(), 1, "{preview:#}");
    assert!(
        warnings[0]
            .as_str()
            .unwrap()
            .starts_with("repeat asks for 16,000 MB of memory, but Docker has 7,839 MB"),
        "{preview:#}"
    );
}
