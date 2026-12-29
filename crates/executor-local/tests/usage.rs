//! What an attempt used (ARCHITECTURE.md §6.4), in process mode. Container
//! figures are tested in `container.rs`, behind `ELRIO_TEST_DOCKER`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_types::exec::{CancellationToken, ExecOutcome, ExecRequest, Executor};
use core_types::ids::AttemptId;
use core_types::plan::ResolvedEnv;
use core_types::spec::Resources;
use core_types::template::Rendered;
use core_types::usage::{Accuracy, Figure, Reading};
use executor_local::ProcessExecutor;

const MIB: u64 = 1 << 20;

fn setup() -> (tempfile::TempDir, ProcessExecutor) {
    let d = tempfile::tempdir().unwrap();
    for sub in ["work/in", "work/out", "work/tmp"] {
        std::fs::create_dir_all(d.path().join(sub)).unwrap();
    }
    (
        d,
        ProcessExecutor::new(format!("{}:/bin:/usr/bin", testkit::toytool_path_var())),
    )
}

/// A request that reads every 50 ms, so tests stay short.
fn req(root: &Path, command: Rendered) -> ExecRequest {
    ExecRequest {
        workdir: root.join("work"),
        command,
        env: ResolvedEnv::Process {},
        extra_env: BTreeMap::new(),
        resources: Resources::default(),
        stdout: root.join("stdout"),
        stderr: root.join("stderr"),
        timeout: None,
        attempt: AttemptId::new(),
        image_ref: None,
        usage: tokio::sync::watch::Sender::new(Reading::default()),
        reading_interval: Duration::from_millis(50),
    }
}

fn toytool_use(args: &[&str]) -> Rendered {
    let mut argv = vec!["toytool".to_owned(), "use".to_owned()];
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    argv.push("out/done".to_owned());
    Rendered::Argv(argv)
}

/// Runs the request and returns its outcome, every reading seen while it
/// ran, and the final reading.
async fn run(ex: &ProcessExecutor, req: ExecRequest) -> (ExecOutcome, Vec<Reading>, Reading) {
    run_with(ex, req, CancellationToken::new()).await
}

async fn run_with(
    ex: &ProcessExecutor,
    req: ExecRequest,
    cancel: CancellationToken,
) -> (ExecOutcome, Vec<Reading>, Reading) {
    let mut rx = req.usage.subscribe();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let watcher = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            log.lock().unwrap().push(rx.borrow_and_update().clone());
        }
    });
    let usage = req.usage.clone();
    let outcome = ex.execute(req, cancel).await.unwrap();
    let last = usage.borrow().clone();
    drop(usage);
    watcher.abort();
    let seen = seen.lock().unwrap().clone();
    (outcome, seen, last)
}

/// Runs the request, opening `gate` once a reading satisfies `wanted`. The
/// step holds on the gate, so a reading lands while it holds what it
/// measures, however slowly a busy machine samples.
async fn run_until(
    ex: &ProcessExecutor,
    req: ExecRequest,
    gate: &testkit::Gate,
    wanted: impl Fn(&Reading) -> bool + Send + 'static,
) -> (ExecOutcome, Vec<Reading>, Reading) {
    let mut rx = req.usage.subscribe();
    let path = gate.path();
    let opener = tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            if wanted(&rx.borrow_and_update()) {
                std::fs::write(&path, b"").unwrap();
                return;
            }
        }
    });
    let out = run(ex, req).await;
    opener.abort();
    out
}

fn scratch_peak(r: &Reading) -> u64 {
    r.scratch_peak_bytes
        .expect("scratch peak is measured")
        .value
}

#[tokio::test]
async fn a_temporary_file_counts_towards_peak_scratch_disk() {
    let (d, ex) = setup();
    let gate = testkit::Gate::new(d.path());
    let cmd = toytool_use(&["--scratch-mb", "64", "--hold-until", &gate.path()]);
    let (outcome, _, last) = run_until(&ex, req(d.path(), cmd), &gate, |r| {
        r.scratch_bytes.is_some_and(|f| f.value >= 64 * MIB)
    })
    .await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    assert!(scratch_peak(&last) >= 64 * MIB, "{last:?}");
    // The file was deleted before the end, so the final size is small.
    let now = last.scratch_bytes.expect("scratch is measured").value;
    assert!(now < MIB, "{last:?}");
}

#[tokio::test]
async fn staged_inputs_do_not_count_as_scratch_disk() {
    let (d, ex) = setup();
    std::fs::write(d.path().join("work/in/big"), vec![7u8; 32 << 20]).unwrap();
    let cmd = toytool_use(&["--hold-ms", "300"]);
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    assert!(scratch_peak(&last) < MIB, "{last:?}");
}

#[tokio::test]
async fn readings_are_taken_while_the_step_runs() {
    let (d, ex) = setup();
    let gate = testkit::Gate::new(d.path());
    let cmd = toytool_use(&[
        "--scratch-mb",
        "16",
        "--hold-ms",
        "600",
        "--hold-until",
        &gate.path(),
    ]);
    let (outcome, seen, last) = run_until(&ex, req(d.path(), cmd), &gate, |r| {
        r.scratch_bytes.is_some_and(|f| f.value >= 16 * MIB)
    })
    .await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    // The file exists only while the step runs, so a reading that saw it
    // was taken during the run.
    let during = seen
        .iter()
        .filter(|r| r.scratch_bytes.is_some_and(|f| f.value >= 16 * MIB))
        .count();
    assert!(during >= 1, "{seen:?}");
    assert!(last.elapsed_ms >= 600, "{last:?}");
}

fn script(s: &str) -> Rendered {
    Rendered::Script(s.to_owned())
}

fn cpu(r: &Reading) -> Figure {
    r.cpu_usec.expect("cpu time is measured")
}

fn memory_peak(r: &Reading) -> Figure {
    r.memory_peak_bytes.expect("peak memory is measured")
}

#[tokio::test]
async fn a_process_step_records_its_cpu_time_and_peak_memory() {
    let (d, ex) = setup();
    let cmd = toytool_use(&["--cpu-ms", "300", "--memory-mb", "64", "--hold-ms", "100"]);
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    assert_eq!(cpu(&last).accuracy, Accuracy::Exact);
    assert!(cpu(&last).value >= 250_000, "{last:?}");
    assert_eq!(memory_peak(&last).accuracy, Accuracy::LargestProcess);
    assert!(memory_peak(&last).value >= 64 * MIB, "{last:?}");
    // A program's resident memory holds no file cache: it is all in use.
    assert_eq!(last.memory_in_use_peak_bytes, last.memory_peak_bytes);
    assert!(last.elapsed_ms >= 400, "{last:?}");
}

#[tokio::test]
async fn a_process_step_reports_peak_memory_as_its_largest_program() {
    let (d, ex) = setup();
    // Two programs of 48 MiB each, running at the same time.
    let cmd = script(
        "toytool use --memory-mb 48 --hold-ms 400 out/a | toytool use --memory-mb 48 --hold-ms 400 out/b",
    );
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    let peak = memory_peak(&last);
    assert_eq!(peak.accuracy, Accuracy::LargestProcess);
    assert!(peak.value >= 48 * MIB, "{last:?}");
    assert!(peak.value < 90 * MIB, "the peak is not the sum: {last:?}");
}

#[tokio::test]
async fn a_failed_process_step_still_records_its_usage() {
    let (d, ex) = setup();
    let cmd = script("toytool use --cpu-ms 100 out/x; exit 3");
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 3 });
    assert!(cpu(&last).value >= 80_000, "{last:?}");
    assert!(last.memory_peak_bytes.is_some(), "{last:?}");
}

#[tokio::test]
async fn a_step_killed_by_a_signal_records_its_usage() {
    let (d, ex) = setup();
    let cmd = script("toytool use --cpu-ms 100 out/x; kill -KILL $$");
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Signalled { signal: 9 });
    assert!(cpu(&last).value >= 80_000, "{last:?}");
}

#[tokio::test]
async fn a_force_killed_step_still_records_its_usage() {
    let (d, ex) = setup();
    // Ignores SIGTERM, so cancelling has to fall back to SIGKILL.
    let cmd = script("trap '' TERM; toytool use --cpu-ms 200 out/x; sleep 300");
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    // Cancelled once toytool has burnt its CPU time and written its output,
    // however long a busy machine takes to get there.
    let written = d.path().join("work/out/x");
    tokio::spawn(async move {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !written.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        trigger.cancel();
    });
    let (outcome, _, last) = run_with(&ex, req(d.path(), cmd), cancel).await;
    assert_eq!(outcome, ExecOutcome::Cancelled);
    assert!(cpu(&last).value >= 150_000, "{last:?}");
    assert!(
        last.elapsed_ms < 60_000,
        "it was killed, not waited for: {last:?}"
    );
}

#[tokio::test]
async fn a_signal_to_elrio_during_the_wait_does_not_lose_the_step() {
    use tokio::signal::unix::{SignalKind, signal};
    let (d, ex) = setup();
    // A handler, so the signal interrupts system calls instead of ending the test.
    let mut usr1 = signal(SignalKind::user_defined1()).unwrap();
    tokio::spawn(async move {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGUSR1)
                .unwrap();
        }
    });
    let cmd = toytool_use(&["--cpu-ms", "200", "--hold-ms", "500"]);
    let (outcome, _, last) = run(&ex, req(d.path(), cmd)).await;
    assert_eq!(outcome, ExecOutcome::Exited { code: 0 });
    assert!(cpu(&last).value >= 150_000, "{last:?}");
    assert!(std::fs::read(d.path().join("work/out/done")).is_ok());
    usr1.recv().await;
}

#[tokio::test]
async fn parallel_process_steps_each_get_only_their_own_usage() {
    let (busy_dir, ex) = setup();
    let (idle_dir, _) = setup();
    let busy = run(&ex, req(busy_dir.path(), toytool_use(&["--cpu-ms", "600"])));
    let idle = run(
        &ex,
        req(idle_dir.path(), toytool_use(&["--hold-ms", "600"])),
    );
    let ((_, _, busy), (_, _, idle)) = tokio::join!(busy, idle);
    assert!(cpu(&busy).value >= 500_000, "{busy:?}");
    assert!(cpu(&idle).value < 200_000, "{idle:?}");
}
