//! Acceptance criteria 1-3 in container mode. Run with `ELRIO_TEST_DOCKER=1`.
//! The fixture pins its tools by image, so busybox's `wc`/`tr` are fine here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn enabled() -> bool {
    std::env::var_os("ELRIO_TEST_DOCKER").is_some()
}

struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        std::fs::copy(
            root.join("toy-container/spec.json"),
            dir.path().join("spec.json"),
        )
        .unwrap();
        std::fs::copy(
            root.join("toy/data/words.txt"),
            dir.path().join("data/words.txt"),
        )
        .unwrap();
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.cmd(&["pipelines", "new", "toy"]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        sb
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        // Relative on purpose: bind mounts must still get absolute paths
        // (Docker 28 rejects relative ones).
        c.args(["--store", "store", "--db", &self.db])
            .args(args)
            .current_dir(self.dir.path());
        c
    }

    fn run(&self) -> Value {
        self.run_with(&[])
    }

    /// Runs the spec with extra options, such as `--resume`.
    fn run_with(&self, extra: &[&str]) -> Value {
        let mut args = vec!["run", "spec.json", "--json"];
        args.extend_from_slice(extra);
        let out: Output = self.cmd(&args).output().unwrap();
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn edit(&self, f: impl FnOnce(&mut Value)) {
        let p = self.dir.path().join("spec.json");
        let mut v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        f(&mut v);
        std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
    }

    /// A result's file, from its run's own area of the store.
    fn blob(&self, r: &Value, d: &Value) -> String {
        let store = cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(
                r["run_id"].as_str().unwrap().parse().unwrap(),
            ));
        std::fs::read_to_string(store.blob_path(&d.as_str().unwrap().parse().unwrap())).unwrap()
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
fn container_mode_criteria_1_to_3() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();

    // 1. Fresh run, then a second run that runs every step again.
    let r = sb.run();
    assert_eq!(r["status"], "succeeded", "{r}");
    assert_eq!(executed(&r), ["count", "repeat", "transform"]);
    assert_eq!(sb.blob(&r, &r["steps"]["count"]["outputs"]["out"]), "6\n");
    assert_eq!(
        sb.blob(&r, &r["steps"]["transform"]["outputs"]["out"]),
        "ALPHA BETA\nGAMMA\n".repeat(3)
    );
    assert_eq!(executed(&sb.run()), ["count", "repeat", "transform"]);

    // 2. A param change, reusing from the first run, reruns only that step
    // and its downstream.
    sb.edit(|v| v["steps"]["transform"]["params"]["to"] = json!("a-z"));
    let r = sb.run_with(&["--reuse-from", r["run_id"].as_str().unwrap()]);
    assert_eq!(executed(&r), ["count", "transform"]);

    // 3. Killing the engine mid-task commits nothing; resuming succeeds.
    // `transform` waits for a file in its own scratch folder, which the test
    // writes only after the kill, so the kill always lands mid-task however
    // slow the machine is.
    sb.edit(|v| {
        v["steps"]["transform"]["command"]["script"] = json!(
            "[ {params.hold} = no ] || until [ -e /work/tmp/go ]; do sleep 0.1; done; \
             tr {params.from} {params.to} < {inputs.src} > {outputs.out}"
        );
        v["steps"]["transform"]["params"]["hold"] = json!("yes");
    });
    let mut child = sb
        .cmd(&["run", "spec.json", "--json"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Wait for transform itself: repeat runs first and also uses scratch, and
    // a slow container start can keep it running for seconds.
    let status = || -> Value {
        serde_json::from_slice(&sb.cmd(&["status", "--json"]).output().unwrap().stdout)
            .unwrap_or(Value::Null)
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while status()["steps"]["transform"] != "running" {
        assert!(Instant::now() < deadline, "transform never started");
        std::thread::sleep(Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let status = status();
    assert_eq!(status["status"], Value::Null);
    assert_eq!(status["steps"]["transform"], "running");
    // Let the orphaned container finish, so it does not wait for ever.
    for attempt in std::fs::read_dir(sb.dir.path().join("store/scratch"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let tmp = attempt.path().join("work/tmp");
        if tmp.is_dir() {
            std::fs::write(tmp.join("go"), b"").unwrap();
        }
    }

    let killed = status["run_id"].as_str().unwrap().to_owned();
    sb.edit(|v| v["steps"]["transform"]["params"]["hold"] = json!("no"));
    let r = sb.run_with(&["--resume", &killed]);
    assert_eq!(r["status"], "succeeded", "{r}");
    assert_eq!(r["steps"]["repeat"]["reused_from"], killed.as_str());
    assert_eq!(executed(&r), ["count", "transform"]);
}

/// A container step's exact image is part of its fingerprint, so it is
/// reused even from a run made on workers on another machine (ARCHITECTURE.md
/// §16.5), unlike a process-mode step.
#[tokio::test]
async fn a_container_step_from_a_worker_is_reused_elsewhere() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    let first = sb.run();
    let run = first["run_id"].as_str().unwrap().to_owned();
    // As if that run had been made on workers on another machine.
    let client = engine::db::connect(&sb.db).await.unwrap();
    client
        .execute(
            "UPDATE elrio_runs SET host = 'elsewhere' WHERE run_id = $1",
            &[&run],
        )
        .await
        .unwrap();
    client
        .execute(
            "INSERT INTO elrio_tasks (queue, run_id, attempt, task_hash, step, spec, state)
             VALUES ('default', $1, 'a', 'h', 'repeat', '{}', 'done')",
            &[&run],
        )
        .await
        .unwrap();
    let r = sb.run_with(&["--reuse-from", &run]);
    assert_eq!(r["status"], "succeeded", "{r}");
    assert!(executed(&r).is_empty(), "{r}");
    assert_eq!(r["steps"]["count"]["reused_from"], run.as_str());
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A run keeps its images in the store, so a machine without one loads it
/// from there: here the image is gone from Docker and its pull reference
/// leads nowhere, as if no registry could be reached
/// (ARCHITECTURE.md §6.5).
#[test]
fn a_step_loads_its_image_from_the_store_without_a_registry() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    // An image of this test's own, so removing it touches no other test.
    let unique = ulid::Ulid::generate().to_string().to_lowercase();
    let ctx = sb.dir.path().join("image");
    std::fs::create_dir_all(&ctx).unwrap();
    let base = std::env::var("ELRIO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
    std::fs::write(
        ctx.join("Dockerfile"),
        format!("FROM {base}\nLABEL elrio.test=\"{unique}\"\n"),
    )
    .unwrap();
    let tag = format!("elrio-test-image:{unique}");
    docker(&["build", "-q", "-t", &tag, ctx.to_str().unwrap()]);
    let id = docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    sb.edit(|v| {
        for step in v["steps"].as_object_mut().unwrap().values_mut() {
            step["env"]["container"]["image"] = json!(tag);
        }
    });
    let plan = sb
        .cmd(&["plan", "spec.json", "--out", "lock.json"])
        .output()
        .unwrap();
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let run_lock = || -> Value {
        let out = sb
            .cmd(&["run", "lock.json", "--lockfile", "--json"])
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
    };
    let r = run_lock();
    assert_eq!(r["status"], "succeeded", "{r}");

    // The image leaves this machine, and no registry has it.
    let p = sb.dir.path().join("lock.json");
    let mut lock: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    for r in lock["image_refs"].as_object_mut().unwrap().values_mut() {
        *r = json!(format!("127.0.0.1:1/nowhere@sha256:{}", "0".repeat(64)));
    }
    std::fs::write(&p, serde_json::to_vec(&lock).unwrap()).unwrap();
    // Its only tag goes, so the image goes too.
    docker(&["image", "rm", &tag]);

    let r = run_lock();
    assert_eq!(r["status"], "succeeded", "{r}");
    assert_eq!(sb.blob(&r, &r["steps"]["count"]["outputs"]["out"]), "6\n");
    docker(&["image", "rm", &id]);
}

/// An image of a test's own, which says `says` when run.
fn build_image(dir: &std::path::Path, tag: &str, says: &str) {
    let ctx = dir.join(format!("image-{says}"));
    std::fs::create_dir_all(&ctx).unwrap();
    let base = std::env::var("ELRIO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
    std::fs::write(
        ctx.join("Dockerfile"),
        format!("FROM {base}\nRUN echo {says} > /says\n"),
    )
    .unwrap();
    docker(&["build", "-q", "-t", tag, ctx.to_str().unwrap()]);
}

/// A sandbox with the pipeline `toy` 1.0 in its catalogue, whose one step
/// prints what the image `tag` says.
fn published(tag: &str, runtime: &str) -> Sandbox {
    let sb = Sandbox::new();
    let folder = sb.dir.path().join("toy");
    std::fs::create_dir_all(&folder).unwrap();
    let spec = json!({
        "scheme": 1,
        "pipeline": "toy",
        "steps": {"ask": {
            "env": {"container": {"image": tag}},
            "command": {"script": "cat /says > {outputs.out}"},
            "outputs": {"out": {"path": "said.txt"}}
        }}
    });
    std::fs::write(folder.join("pipeline.json"), spec.to_string()).unwrap();
    let out = sb
        .cmd(&["pipelines", "add", "toy", "./toy", "--version", "1.0"])
        .env("ELRIO_RUNTIME", runtime)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    sb
}

/// What `toy` 1.0 says when launched by name.
fn said(sb: &Sandbox) -> String {
    let out = sb.cmd(&["run", "toy", "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    sb.blob(&r, &r["steps"]["ask"]["outputs"]["out"])
        .trim()
        .to_owned()
}

fn image_history(sb: &Sandbox) -> Vec<String> {
    let out = sb.cmd(&["pipelines", "history", "toy"]).output().unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| l.contains("1.0 runs "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_published_version_runs_the_same_image_after_its_tag_is_moved() {
    if !enabled() {
        return;
    }
    let tag = unique("elrio-test-moved");
    let dir = tempfile::tempdir().unwrap();
    build_image(dir.path(), &tag, "first");
    let id = docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    let sb = published(&tag, "auto");
    let history = image_history(&sb);
    assert_eq!(history.len(), 1, "{history:?}");
    assert!(
        history[0].contains(&format!("{tag} as {id}")),
        "{history:?}"
    );

    // Moved between publishing and the first launch, and again after it.
    build_image(dir.path(), &tag, "second");
    assert_eq!(said(&sb), "first");
    build_image(dir.path(), &tag, "third");
    assert_eq!(said(&sb), "first");
    assert_eq!(image_history(&sb), history);
    let _ = Command::new("docker").args(["rmi", "-f", &tag]).output();
}

#[test]
fn a_version_published_without_its_images_records_them_when_launched() {
    if !enabled() {
        return;
    }
    let tag = unique("elrio-test-later");
    let dir = tempfile::tempdir().unwrap();
    build_image(dir.path(), &tag, "first");
    // As versions published before images were recorded.
    let sb = published(&tag, "none");
    assert!(image_history(&sb).is_empty());
    // A plan alone starts nothing, and records nothing.
    assert!(sb.cmd(&["plan", "toy"]).output().unwrap().status.success());
    assert!(image_history(&sb).is_empty());

    assert_eq!(said(&sb), "first");
    let history = image_history(&sb);
    assert_eq!(history.len(), 1, "{history:?}");
    build_image(dir.path(), &tag, "second");
    assert_eq!(said(&sb), "first");
    assert_eq!(image_history(&sb), history);
    let _ = Command::new("docker").args(["rmi", "-f", &tag]).output();
}

fn unique(name: &str) -> String {
    let id = ulid::Ulid::generate().to_string().to_lowercase();
    format!("{name}:{id}")
}

#[test]
fn a_lockfile_from_another_install_never_sets_a_versions_images() {
    if !enabled() {
        return;
    }
    let (ours, theirs) = (unique("elrio-test-ours"), unique("elrio-test-theirs"));
    let dir = tempfile::tempdir().unwrap();
    build_image(dir.path(), &ours, "ours");
    build_image(dir.path(), &theirs, "theirs");
    // Two installs whose `toy` 1.0 are different pipelines.
    let (sb, other) = (published(&ours, "none"), published(&theirs, "auto"));
    let lock = dir.path().join("their.lock");
    let lock = lock.to_str().unwrap();
    let out = other.cmd(&["plan", "toy", "--out", lock]).output().unwrap();
    assert!(out.status.success());

    let out = sb.cmd(&["run", lock, "--lockfile"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(image_history(&sb).is_empty(), "{:?}", image_history(&sb));
    assert_eq!(said(&sb), "ours");
    let _ = Command::new("docker")
        .args(["rmi", "-f", &ours, &theirs])
        .output();
}

#[test]
fn an_image_the_store_could_not_keep_is_never_recorded_for_a_version() {
    if !enabled() {
        return;
    }
    let tag = unique("elrio-test-gone");
    let dir = tempfile::tempdir().unwrap();
    build_image(dir.path(), &tag, "first");
    let sb = published(&tag, "none");
    let lock = dir.path().join("old.lock");
    let lock = lock.to_str().unwrap();
    assert!(
        sb.cmd(&["plan", "toy", "--out", lock])
            .output()
            .unwrap()
            .status
            .success()
    );
    // The planned image is gone by the time the lockfile is run.
    docker(&["rmi", "-f", &tag]);
    build_image(dir.path(), &tag, "second");
    let out = sb.cmd(&["run", lock, "--lockfile"]).output().unwrap();
    assert!(!out.status.success(), "its image is nowhere");
    assert!(image_history(&sb).is_empty(), "{:?}", image_history(&sb));

    // So the version still runs, and records an image it can always run.
    assert_eq!(said(&sb), "second");
    assert_eq!(image_history(&sb).len(), 1);
    let _ = Command::new("docker").args(["rmi", "-f", &tag]).output();
}

/// Killing Docker's own command does not stop the container it started. Here
/// Docker never answers the first Ctrl-C's request to remove it, so that only
/// what the second one does can.
#[test]
fn a_run_stopped_at_once_leaves_no_container() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    // Told apart from other tests' containers by how long it sleeps.
    let nap = format!("sleep 10{}", std::process::id());
    sb.edit(|v| {
        v["steps"] = json!({ "nap": {
            "env": { "container": { "image": "alpine:3.20" } },
            "command": { "script": nap },
            "outputs": { "out": { "path": "out.txt" } }
        } });
    });
    let here = || {
        let out = Command::new("docker")
            .args(["ps", "--no-trunc", "--format", "{{.Command}}"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&nap)
    };
    let until = |wanted: bool| {
        let start = Instant::now();
        while here() != wanted {
            assert!(start.elapsed() < Duration::from_secs(60), "never {wanted}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let bin = sb.dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let asked = sb.dir.path().join("asked");
    let path = std::env::var("PATH").unwrap();
    let docker = format!(
        "#!/bin/sh\nPATH='{path}'\n\
         if [ \"$1\" = rm ] && mkdir '{}' 2>/dev/null; then exec sleep 60; fi\n\
         exec docker \"$@\"\n",
        asked.display()
    );
    std::fs::write(bin.join("docker"), docker).unwrap();
    std::fs::set_permissions(
        bin.join("docker"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let mut run = sb
        .cmd(&["run", "spec.json"])
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("ELRIO_RUNTIME", "docker")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until(true);
    let pid = nix::unistd::Pid::from_raw(i32::try_from(run.id()).unwrap());
    let ctrl_c = || nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGINT).unwrap();
    ctrl_c();
    let start = Instant::now();
    while !asked.exists() {
        assert!(start.elapsed() < Duration::from_secs(60), "never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    ctrl_c();
    assert_eq!(run.wait().unwrap().code(), Some(130));
    until(false);
}
