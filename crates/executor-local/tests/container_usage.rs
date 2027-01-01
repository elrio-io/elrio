//! What a container attempt used (ARCHITECTURE.md §6.4). Run with
//! `ELRIO_TEST_DOCKER=1`, like `container.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use core_types::exec::{
    CancellationToken, ExecOutcome, ExecRequest, Executor, ImageResolver, PinnedImage,
};
use core_types::ids::AttemptId;
use core_types::plan::ResolvedEnv;
use core_types::spec::Resources;
use core_types::template::Rendered;
use core_types::usage::{Accuracy, Reading};
use executor_local::{ContainerExecutor, ContainerRuntime};

const MIB: u64 = 1 << 20;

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
    d
}

fn req(root: &Path, pinned: &PinnedImage, script: &str, memory_mb: u64) -> ExecRequest {
    ExecRequest {
        workdir: root.join("work"),
        command: Rendered::Script(script.into()),
        env: ResolvedEnv::Container {
            image_digest: pinned.digest.clone(),
            platform: pinned.platform.clone(),
        },
        extra_env: BTreeMap::new(),
        resources: Resources { cpus: 1, memory_mb },
        stdout: root.join("stdout"),
        stderr: root.join("stderr"),
        timeout: None,
        attempt: AttemptId::new(),
        image_ref: None,
        usage: tokio::sync::watch::Sender::new(Reading::default()),
        reading_interval: Duration::from_millis(500),
    }
}

async fn run(ex: &ContainerExecutor, req: ExecRequest) -> (ExecOutcome, Reading) {
    let usage = req.usage.clone();
    let outcome = ex.execute(req, CancellationToken::new()).await.unwrap();
    let last = usage.borrow().clone();
    (outcome, last)
}

/// Shell that waits until `/work/tmp/go` exists, for at most a minute.
const WAIT_FOR_GO: &str =
    "i=0; while [ ! -e /work/tmp/go ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done";

/// Runs the request, creating `work/tmp/go` under `root` once a reading
/// satisfies `wanted`. The step waits for it with [`WAIT_FOR_GO`], so a
/// reading lands while the step holds what it measures, however slowly a
/// busy machine samples.
async fn run_until(
    ex: &ContainerExecutor,
    req: ExecRequest,
    root: &Path,
    wanted: impl Fn(&Reading) -> bool + Send + 'static,
) -> (ExecOutcome, Reading) {
    let mut rx = req.usage.subscribe();
    let go = root.join("work/tmp/go");
    let watcher = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            if wanted(&rx.borrow_and_update()) {
                std::fs::write(&go, b"").unwrap();
                return;
            }
        }
    });
    let out = run(ex, req).await;
    watcher.abort();
    out
}

#[tokio::test]
async fn a_step_that_exceeds_its_memory_fails_as_out_of_memory() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    // dd fills a 1 GiB buffer, in a 256 MiB allowance.
    let r = req(
        d.path(),
        &pinned,
        "dd if=/dev/zero of=/dev/null bs=1G count=1",
        256,
    );
    let (outcome, last) = run(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::OutOfMemory { limit_mb: 256 });
    let peak = last.memory_peak_bytes.expect("peak memory is measured");
    if peak.accuracy == Accuracy::Exact {
        assert!(peak.value >= 200 * MIB, "{last:?}");
    }
}

#[tokio::test]
async fn a_step_that_carries_on_after_a_tool_runs_out_of_memory_fails() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    // The kernel kills dd, and the script hides it and exits with 0.
    let r = req(
        d.path(),
        &pinned,
        "dd if=/dev/zero of=/dev/null bs=1G count=1 || true; echo done",
        256,
    );
    let (outcome, _) = run(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::OutOfMemory { limit_mb: 256 });
}

/// Runs `script` with 256 MiB, and stops it if it is still running after a
/// minute, which gives `Cancelled`.
async fn run_for_a_minute(ex: &ContainerExecutor, req: ExecRequest) -> (ExecOutcome, Reading) {
    let usage = req.usage.clone();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let timer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        stop.cancel();
    });
    let outcome = ex.execute(req, cancel).await.unwrap();
    timer.abort();
    let last = usage.borrow().clone();
    (outcome, last)
}

#[tokio::test]
async fn a_step_left_waiting_for_a_helper_that_ran_out_of_memory_fails() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    // The kernel kills the helper, and the main tool waits for it for ever.
    let script = "dd if=/dev/zero of=/dev/null bs=1G count=1 & sleep 100000";
    let measured = ContainerExecutor::new(rt.clone());
    let sampled = ContainerExecutor::new(rt).with_sampled_usage();
    let (a, b) = (workdir(), workdir());
    let ((exact, last), (polled, _)) = tokio::join!(
        run_for_a_minute(&measured, req(a.path(), &pinned, script, 256)),
        run_for_a_minute(&sampled, req(b.path(), &pinned, script, 256)),
    );
    assert_eq!(exact, ExecOutcome::OutOfMemory { limit_mb: 256 });
    assert_eq!(polled, ExecOutcome::OutOfMemory { limit_mb: 256 });
    let peak = last.memory_peak_bytes.expect("peak memory is measured");
    assert!(peak.value >= 256 * MIB, "{last:?}");
}

#[tokio::test]
async fn a_tool_whose_helper_ran_out_of_memory_has_time_to_say_so() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    // dd is killed at once, and the shell hears of it 3 s later. It starts
    // nothing in between: on a busy machine Linux can take a moment to free a
    // killed program's memory, and if the shell asks for some before that, as
    // it does to start a program, Linux kills the shell too.
    let r = req(
        d.path(),
        &pinned,
        "sleep 3 & pause=$!; dd if=/dev/zero of=/dev/null bs=1G count=1 & helper=$!; \
         wait $pause; wait $helper || { echo 'sorting chr1 failed' >&2; exit 2; }",
        256,
    );
    let (outcome, _) = run_for_a_minute(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::OutOfMemory { limit_mb: 256 });
    let log = std::fs::read_to_string(d.path().join("stderr")).unwrap();
    assert!(log.contains("sorting chr1 failed"), "{log}");
}

#[tokio::test]
async fn a_step_out_of_memory_and_then_out_of_time_fails_as_out_of_memory() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let mut r = req(
        d.path(),
        &pinned,
        "dd if=/dev/zero of=/dev/null bs=1G count=1 & sleep 100000",
        256,
    );
    // Out of time before the next check for a memory kill.
    r.timeout = Some(Duration::from_secs(8));
    r.reading_interval = Duration::from_secs(30);
    let (outcome, _) = run_for_a_minute(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::OutOfMemory { limit_mb: 256 });
}

#[tokio::test]
async fn a_container_step_that_exits_137_by_itself_is_not_out_of_memory() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    let r = req(d.path(), &pinned, "exit 137", 256);
    let (outcome, _) = run(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 137 });
}

#[tokio::test]
async fn a_container_on_linux_catches_a_short_memory_spike() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: exact container figures need a Linux host");
        return;
    }
    let d = workdir();
    // About 300 MiB for well under a second, then little, with readings
    // every 5 s: only the kernel's peak can see it.
    let mut r = req(
        d.path(),
        &pinned,
        "dd if=/dev/zero of=/dev/null bs=300M count=1; sleep 1",
        1024,
    );
    r.reading_interval = Duration::from_secs(5);
    let (outcome, last) = run(&ContainerExecutor::new(rt), r).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    let peak = last.memory_peak_bytes.expect("peak memory is measured");
    assert_eq!(peak.accuracy, Accuracy::Exact, "{last:?}");
    assert!(peak.value >= 300 * MIB, "{last:?}");
    let cpu = last.cpu_usec.expect("cpu time is measured");
    assert_eq!(cpu.accuracy, Accuracy::Exact, "{last:?}");
    assert!(cpu.value > 0, "{last:?}");
}

#[tokio::test]
async fn file_cache_is_not_counted_as_memory_in_use() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    if !cfg!(target_os = "linux") {
        eprintln!("skipped: memory in use needs a Linux host");
        return;
    }
    let d = workdir();
    // dd writes 200 MiB and reads it back through a 1 MiB buffer: the file
    // stays in memory as cache, counted against the container, while the
    // program itself needs about 1 MiB. Kept small, as CI's disks can be
    // nearly full. The step then waits until a reading has seen the cache.
    let mut r = req(
        d.path(),
        &pinned,
        &format!(
            "dd if=/dev/zero of=/work/tmp/f bs=1M count=200 2>/dev/null; \
             dd if=/work/tmp/f of=/dev/null bs=1M 2>/dev/null; {WAIT_FOR_GO}"
        ),
        1024,
    );
    r.reading_interval = Duration::from_millis(250);
    let (outcome, last) = run_until(&ContainerExecutor::new(rt), r, d.path(), |r| {
        // Linux refreshes memory.stat, where memory in use comes from, later
        // than the total: at first it can still say 0.
        r.memory_bytes.is_some_and(|m| m.value >= 150 * MIB)
            && r.memory_in_use_bytes.is_some_and(|m| m.value > 0)
    })
    .await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    let with_cache = last.memory_peak_bytes.expect("peak memory is measured");
    assert!(with_cache.value >= 150 * MIB, "{last:?}");
    let in_use = last
        .memory_in_use_peak_bytes
        .expect("peak memory in use is measured");
    assert_eq!(in_use.accuracy, Accuracy::Sampled, "{last:?}");
    assert!(in_use.value > 0, "{last:?}");
    assert!(in_use.value < 100 * MIB, "{last:?}");
}

#[tokio::test]
async fn a_container_without_a_cgroup_slice_reports_sampled_figures() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let d = workdir();
    // dd holds its 100 MiB buffer while blocked writing to a pipe that the
    // waiting loop never reads, until a sample has seen it. The loop then
    // ends and cuts dd short, which is fine here.
    let r = req(
        d.path(),
        &pinned,
        &format!("{{ dd if=/dev/zero bs=100M count=1 2>/dev/null || true; }} | ({WAIT_FOR_GO})"),
        1024,
    );
    let (outcome, last) = run_until(
        &ContainerExecutor::new(rt).with_sampled_usage(),
        r,
        d.path(),
        |r| r.memory_peak_bytes.is_some_and(|m| m.value >= 50 * MIB),
    )
    .await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    let peak = last.memory_peak_bytes.expect("peak memory is measured");
    assert_eq!(peak.accuracy, Accuracy::Sampled, "{last:?}");
    assert!((50 * MIB..1024 * MIB).contains(&peak.value), "{last:?}");
    // Docker leaves out file cache already, so it is memory in use too.
    assert_eq!(last.memory_in_use_peak_bytes, Some(peak), "{last:?}");
    let cpu = last.cpu_usec.expect("cpu time is estimated");
    assert_eq!(cpu.accuracy, Accuracy::Sampled, "{last:?}");
}

fn docker(rt: &ContainerRuntime, args: &[&str]) -> std::process::Output {
    Command::new(rt.program()).args(args).output().unwrap()
}

#[test]
fn a_crashed_workers_containers_are_removed_at_start() {
    let Some((rt, pinned)) = runtime() else {
        return;
    };
    let host = nix::unistd::gethostname()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // A process number above any system's limit (Linux allows at most
    // 4,194,304), so it is never alive. The number of a process that just
    // ended could be given to a new one while other tests run.
    let dead = "999999999".to_owned();
    let alive = std::process::id().to_string();
    let create = |pid: &str| {
        let out = docker(
            &rt,
            &[
                "create",
                "--label",
                "elrio.attempt=leftover",
                "--label",
                &format!("elrio.host={host}"),
                "--label",
                &format!("elrio.pid={pid}"),
                &pinned.digest,
                "true",
            ],
        );
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let leftover = create(&dead);
    let in_use = create(&alive);

    let _ex = ContainerExecutor::new(rt.clone());

    let exists = |id: &str| docker(&rt, &["inspect", id]).status.success();
    // Another test's executor may be removing it already. Docker then refuses
    // this one's request at once, while the container is still going.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while exists(&leftover) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!exists(&leftover), "a dead worker's container is removed");
    assert!(exists(&in_use), "a live process's container is kept");
    docker(&rt, &["rm", "-f", &in_use]);
}
