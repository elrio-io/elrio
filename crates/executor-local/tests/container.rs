//! Container-mode tests. Run with `ELRIO_TEST_DOCKER=1` (needs docker or
//! podman); the image defaults to `alpine:3.20` and can be overridden with
//! `ELRIO_TEST_IMAGE`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use core_types::exec::{
    CancellationToken, ExecOutcome, ExecRequest, Executor, ImageResolver, PinnedImage,
};
use core_types::ids::AttemptId;
use core_types::plan::ResolvedEnv;
use core_types::spec::Resources;
use core_types::template::Rendered;
use executor_local::{ContainerExecutor, ContainerRuntime};

fn runtime() -> Option<(ContainerRuntime, PinnedImage)> {
    std::env::var_os("ELRIO_TEST_DOCKER")?;
    let rt = ContainerRuntime::detect()
        .expect("ELRIO_TEST_DOCKER is set but no docker/podman daemon answers");
    let image = std::env::var("ELRIO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
    let pinned = rt.resolve(&image).unwrap();
    Some((rt, pinned))
}

fn workdir() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for sub in ["work/in", "work/out", "work/tmp"] {
        std::fs::create_dir_all(d.path().join(sub)).unwrap();
    }
    let input = d.path().join("work/in/a");
    std::fs::write(&input, "input-bytes\n").unwrap();
    std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o444)).unwrap();
    d
}

fn req(root: &Path, pinned: &PinnedImage, command: Rendered) -> ExecRequest {
    ExecRequest {
        workdir: root.join("work"),
        command,
        env: ResolvedEnv::Container {
            image_digest: pinned.digest.clone(),
            platform: pinned.platform.clone(),
        },
        extra_env: BTreeMap::from([("TASK_SEED".into(), "0123456789abcdef".into())]),
        resources: Resources::default(),
        stdout: root.join("stdout"),
        stderr: root.join("stderr"),
        timeout: None,
        attempt: AttemptId::new(),
        image_ref: None,
        usage: tokio::sync::watch::Sender::new(Default::default()),
        reading_interval: core_types::exec::READING_INTERVAL,
    }
}

fn read(root: &Path, f: &str) -> String {
    std::fs::read_to_string(root.join("work/out").join(f)).unwrap()
}

#[test]
fn resolve_pins_a_sha256_id_and_platform() {
    let Some((_, pinned)) = runtime() else { return };
    assert!(
        pinned.digest.starts_with("sha256:") && pinned.digest.len() == 71,
        "{pinned:?}"
    );
    assert!(pinned.platform.starts_with("linux/"), "{pinned:?}");
}

#[tokio::test]
async fn sandbox_is_hermetic() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let script = "tail -n +2 /proc/net/route | wc -l > out/routes; \
        (wget -q -T 3 -O /dev/null http://1.1.1.1) 2>/dev/null && echo reachable > out/net || echo unreachable > out/net; \
        env | sort > out/env; \
        (touch /probe) 2>/dev/null && echo writable > out/rootfs || echo readonly > out/rootfs; \
        (echo x >> in/a) 2>/dev/null && echo writable > out/inputs || echo readonly > out/inputs; \
        cat in/a > out/copy; id -u > out/uid; pwd > out/pwd; hostname > out/hostname";
    let ex = ContainerExecutor::new(rt);
    let out = ex
        .execute(
            req(d.path(), &pinned, Rendered::Script(script.into())),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        ExecOutcome::Exited { code: 0 },
        "{}",
        std::fs::read_to_string(d.path().join("stderr")).unwrap()
    );
    // Kernels may create inert tunnel devices in every namespace; what matters
    // is that there is no route out and connections fail.
    assert_eq!(
        read(d.path(), "routes").trim(),
        "0",
        "--network none leaves no routes"
    );
    assert_eq!(read(d.path(), "net"), "unreachable\n");
    assert_eq!(read(d.path(), "rootfs"), "readonly\n");
    assert_eq!(read(d.path(), "inputs"), "readonly\n");
    assert_eq!(read(d.path(), "copy"), "input-bytes\n");
    assert_eq!(read(d.path(), "pwd"), "/work\n");
    assert_eq!(read(d.path(), "hostname"), "sandbox\n");
    assert_eq!(
        read(d.path(), "uid").trim(),
        nix::unistd::getuid().to_string()
    );
    let env = read(d.path(), "env");
    for kv in [
        "TZ=UTC",
        "LC_ALL=C",
        "LANG=C",
        "SOURCE_DATE_EPOCH=0",
        "HOME=/work/tmp",
        "TMPDIR=/work/tmp",
        "TASK_SEED=0123456789abcdef",
    ] {
        assert!(env.lines().any(|l| l == kv), "missing {kv} in\n{env}");
    }
}

#[tokio::test]
async fn oversized_cpu_requests_are_capped() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let mut r = req(
        d.path(),
        &pinned,
        Rendered::Script("echo ok > out/x".into()),
    );
    r.resources.cpus = 4096;
    let out = ContainerExecutor::new(rt)
        .execute(r, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out, ExecOutcome::Exited { code: 0 });
}

#[tokio::test]
async fn argv_runs_and_reports_exit_codes() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let ex = ContainerExecutor::new(rt);
    let argv = |a: &[&str]| Rendered::Argv(a.iter().map(|s| (*s).to_owned()).collect());
    let ok = ex
        .execute(
            req(d.path(), &pinned, argv(&["sh", "-c", "echo hi > out/x"])),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(ok.unwrap(), ExecOutcome::Exited { code: 0 });
    assert_eq!(read(d.path(), "x"), "hi\n");
    let fail = ex
        .execute(
            req(d.path(), &pinned, argv(&["sh", "-c", "exit 3"])),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(fail.unwrap(), ExecOutcome::Exited { code: 3 });
}

/// `docker run` also exits 125 when it cannot start a container, which is
/// the machine's fault. A tool that exits 125 is the step's.
#[tokio::test]
async fn a_tool_that_exits_125_is_not_taken_for_a_docker_failure() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let ex = ContainerExecutor::new(rt);
    let argv = |a: &[&str]| Rendered::Argv(a.iter().map(|s| (*s).to_owned()).collect());
    let d = workdir();
    let tool = ex
        .execute(
            req(d.path(), &pinned, argv(&["sh", "-c", "exit 125"])),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(tool.unwrap(), ExecOutcome::Exited { code: 125 });
    let mut gone = pinned.clone();
    gone.digest = format!("sha256:{}", "0".repeat(64));
    let d = workdir();
    let never_started = ex
        .execute(
            req(d.path(), &gone, argv(&["sh", "-c", "exit 125"])),
            CancellationToken::new(),
        )
        .await;
    assert!(never_started.is_err(), "{never_started:?}");
}

#[tokio::test]
async fn settings_that_docker_refuses_anywhere_are_not_the_machines_fault() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let ex = ContainerExecutor::new(rt);
    let d = workdir();
    let mut r = req(d.path(), &pinned, Rendered::Argv(vec!["true".into()]));
    r.resources.memory_mb = 4;
    let e = ex.execute(r, CancellationToken::new()).await.unwrap_err();
    assert!(e.to_string().contains("6MB"), "{e}");
    assert!(!e.is_machines(), "{e:?}");
}

/// Builds a small local image and returns its pinned form.
fn build_image(rt: &ContainerRuntime, platform: &str, tag: &str, dockerfile: &str) -> PinnedImage {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("Dockerfile"), dockerfile).unwrap();
    let status = std::process::Command::new(rt.program())
        .args(["build", "-q", "--platform", platform, "-t", tag, "."])
        .current_dir(d.path())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "docker build failed");
    rt.resolve(tag).unwrap()
}

/// An image whose ENTRYPOINT sets up the environment, as Wave/pixi images
/// do.
fn entrypoint_image(rt: &ContainerRuntime, base: &PinnedImage) -> PinnedImage {
    let from = std::env::var("ELRIO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
    build_image(
        rt,
        &base.platform,
        "elrio-test-entrypoint:latest",
        &format!(
            "FROM {from}\nENTRYPOINT [\"/bin/sh\", \"-c\", \"export HOOK=activated; exec \\\"$@\\\"\", \"--\"]\n"
        ),
    )
}

/// Runs a script and returns how it ended, with its error output.
async fn run_script(
    ex: &ContainerExecutor,
    image: &PinnedImage,
    script: &str,
) -> (tempfile::TempDir, ExecOutcome, String) {
    let d = workdir();
    let out = ex
        .execute(
            req(d.path(), image, Rendered::Script(script.into())),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let stderr = std::fs::read_to_string(d.path().join("stderr")).unwrap();
    (d, out, stderr)
}

#[tokio::test]
async fn a_failing_tool_in_a_pipe_fails_a_container_step() {
    let Some((rt, alpine)) = runtime() else {
        return;
    };
    // Alpine's sh can tell when any tool in a pipe fails. Ubuntu 24.04's
    // cannot, but its bash can.
    let ubuntu = rt.resolve("ubuntu:24.04").unwrap();
    let ex = ContainerExecutor::new(rt);
    for image in [&alpine, &ubuntu] {
        let (_d, out, err) = run_script(&ex, image, "(exit 7) | cat > out/x").await;
        assert_eq!(out, ExecOutcome::Exited { code: 7 }, "{err}");
        // A failure inside $(...) stops the script too.
        let (_d, out, err) = run_script(&ex, image, "n=$( (exit 7) | wc -l); echo $n").await;
        assert_eq!(out, ExecOutcome::Exited { code: 7 }, "{err}");
    }
    // Moving to bash must not change what a script means: Ubuntu's sh writes
    // a tab here, and bash by itself would not.
    let (d, out, err) = run_script(&ex, &ubuntu, "echo 'a\\tb' | cat > out/x").await;
    assert_eq!(out, ExecOutcome::Exited { code: 0 }, "{err}");
    assert_eq!(read(d.path(), "x"), "a\tb\n");
}

#[tokio::test]
async fn a_pipe_that_no_shell_in_the_image_can_check_is_refused() {
    let Some((rt, _)) = runtime() else {
        return;
    };
    let ubuntu = rt.resolve("ubuntu:24.04").unwrap();
    let image = build_image(
        &rt,
        &ubuntu.platform,
        "elrio-test-no-bash:latest",
        "FROM ubuntu:24.04\nRUN rm -f /usr/bin/bash /bin/bash\n",
    );
    let ex = ContainerExecutor::new(rt);
    let (_d, out, err) = run_script(&ex, &image, "echo hi | cat").await;
    assert_eq!(out, ExecOutcome::Exited { code: 126 });
    assert!(err.contains("has no shell that notices"), "{err}");
    // A script without a pipe still runs.
    let (_d, out, err) = run_script(&ex, &image, "false || echo hi").await;
    assert_eq!(out, ExecOutcome::Exited { code: 0 }, "{err}");
}

#[tokio::test]
async fn image_entrypoint_is_honoured() {
    let Some((rt, base)) = runtime() else { return };
    let pinned = entrypoint_image(&rt, &base);
    let d = workdir();
    let ex = ContainerExecutor::new(rt);
    let script = Rendered::Script("echo \"$HOOK\" > out/hook".into());
    let out = ex
        .execute(req(d.path(), &pinned, script), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        out,
        ExecOutcome::Exited { code: 0 },
        "{}",
        std::fs::read_to_string(d.path().join("stderr")).unwrap()
    );
    assert_eq!(read(d.path(), "hook"), "activated\n");
}

fn container_exists(rt: &ContainerRuntime, name: &str) -> bool {
    let out = std::process::Command::new(rt.program())
        .args(["ps", "-aq", "--filter", &format!("name=^{name}")])
        .output()
        .unwrap();
    !out.stdout.is_empty()
}

#[tokio::test]
async fn cancel_kills_and_removes_the_container() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let r = req(d.path(), &pinned, Rendered::Script("sleep 600".into()));
    let name = format!("elrio-{}-", r.attempt.to_string().to_lowercase());
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let (ex, cancel) = (ContainerExecutor::new(rt.clone()), cancel.clone());
        async move { ex.execute(r, cancel).await }
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while !container_exists(&rt, &name) {
        assert!(Instant::now() < deadline, "container never started");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let started = Instant::now();
    cancel.cancel();
    assert_eq!(task.await.unwrap().unwrap(), ExecOutcome::Cancelled);
    // Well under the step's 600 s: it was killed, not waited for, however
    // slowly a busy machine's container runtime answers.
    assert!(started.elapsed() < Duration::from_secs(60));
    let deadline = Instant::now() + Duration::from_secs(60);
    while container_exists(&rt, &name) {
        assert!(
            Instant::now() < deadline,
            "container {name} was not removed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A worker without the image pulls it by the immutable reference recorded
/// at plan time, and refuses anything that is not the pinned image.
#[tokio::test]
async fn missing_images_are_pulled_by_immutable_reference_and_verified() {
    let Some((rt, alpine)) = runtime() else {
        return;
    };
    let busybox = rt.resolve("busybox:1.37").unwrap();
    let pull_ref = busybox
        .pull_ref
        .clone()
        .expect("registry images have a repo digest");
    assert!(pull_ref.starts_with("busybox@sha256:"), "{pull_ref}");

    // Remove it, as on a fresh worker.
    let status = std::process::Command::new(rt.program())
        .args(["rmi", "-f", &busybox.digest])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let d = workdir();
    let ex = ContainerExecutor::new(rt.clone());
    let mut r = req(
        d.path(),
        &busybox,
        Rendered::Script("echo pulled > out/x".into()),
    );
    r.image_ref = Some(pull_ref);
    let out = ex.execute(r, CancellationToken::new()).await.unwrap();
    assert_eq!(
        out,
        ExecOutcome::Exited { code: 0 },
        "{}",
        std::fs::read_to_string(d.path().join("stderr")).unwrap()
    );
    assert_eq!(read(d.path(), "x"), "pulled\n");

    // A reference to a different image is refused rather than run.
    let mut wrong = req(
        d.path(),
        &PinnedImage {
            digest: format!("sha256:{}", "0".repeat(64)),
            ..busybox
        },
        Rendered::Script("true".into()),
    );
    wrong.image_ref = alpine.pull_ref.clone();
    let err = ex
        .execute(wrong, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("is not image"), "{err}");
}

#[test]
fn a_container_attempt_records_the_machine_and_the_images_platform() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let ex = ContainerExecutor::new(rt);
    let env = ResolvedEnv::Container {
        image_digest: pinned.digest.clone(),
        platform: pinned.platform.clone(),
    };
    let m = ex.machine(&env).unwrap();
    assert!(m.platform.starts_with("linux/"), "{m:?}");
    assert_eq!(m.image_platform.as_deref(), Some(pinned.platform.as_str()));
    // Emulated exactly when the image is for another processor (an Intel
    // image on an Apple Silicon Mac, say).
    let arch = |p: &str| {
        p.split('/')
            .nth(1)
            .map(core_types::usage::image_arch)
            .map(str::to_owned)
    };
    assert_eq!(
        m.emulated,
        arch(&m.platform) != arch(&pinned.platform),
        "{m:?}"
    );
    // An image for the other processor would be emulated.
    let other = if m.platform.ends_with("/amd64") {
        "linux/arm64"
    } else {
        "linux/amd64"
    };
    let foreign = ResolvedEnv::Container {
        image_digest: pinned.digest.clone(),
        platform: other.to_owned(),
    };
    assert!(ex.machine(&foreign).unwrap().emulated);
}
