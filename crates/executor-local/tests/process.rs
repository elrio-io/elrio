#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use core_types::exec::{CancellationToken, ExecOutcome, ExecRequest, Executor};
use core_types::ids::AttemptId;
use core_types::plan::ResolvedEnv;
use core_types::spec::Resources;
use core_types::template::Rendered;
use executor_local::ProcessExecutor;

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

fn req(root: &Path, command: Rendered) -> ExecRequest {
    ExecRequest {
        workdir: root.join("work"),
        command,
        env: ResolvedEnv::Process {},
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

fn argv(a: &[&str]) -> Rendered {
    Rendered::Argv(a.iter().map(|s| (*s).to_owned()).collect())
}

#[tokio::test]
async fn runs_in_workdir_with_exact_sandbox_env() {
    let (d, ex) = setup();
    let out = ex
        .execute(
            req(d.path(), argv(&["toytool", "env", "out/env.txt"])),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(out, ExecOutcome::Exited { code: 0 });
    let env = std::fs::read_to_string(d.path().join("work/out/env.txt")).unwrap();
    let keys: Vec<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    assert_eq!(
        keys,
        [
            "HOME",
            "LANG",
            "LC_ALL",
            "PATH",
            "SOURCE_DATE_EPOCH",
            "TASK_SEED",
            "TMPDIR",
            "TZ"
        ]
    );
    assert!(
        env.contains("TZ=UTC\n")
            && env.contains("LC_ALL=C\n")
            && env.contains("TASK_SEED=0123456789abcdef\n")
    );
}

#[tokio::test]
async fn reports_exit_codes_and_runs_scripts() {
    let (d, ex) = setup();
    let out = ex
        .execute(
            req(d.path(), argv(&["toytool", "fail", "7"])),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(out, ExecOutcome::Exited { code: 7 });

    let script = Rendered::Script("echo hi > out/x; test \"$TZ\" = UTC".into());
    let out = ex
        .execute(req(d.path(), script), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out, ExecOutcome::Exited { code: 0 });
    assert_eq!(
        std::fs::read_to_string(d.path().join("work/out/x")).unwrap(),
        "hi\n"
    );

    // `sh -eu`: an unset variable is an error.
    let out = ex
        .execute(
            req(d.path(), Rendered::Script("echo $UNSET".into())),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(out, ExecOutcome::Exited { code } if code != 0));
}

#[tokio::test]
async fn a_failing_tool_in_a_pipe_fails_the_step() {
    let (d, ex) = setup();
    for (script, code) in [
        // The first tool fails, and the last one succeeds.
        ("toytool fail 7 | cat > out/x", 7),
        // Also when the pipe fills a variable.
        ("n=$(toytool fail 7 | wc -l); echo $n > out/x", 7),
        ("echo hi | cat > out/x", 0),
        // A script can say that a failure is fine.
        ("{ toytool fail 7 || true; } | cat > out/x", 0),
    ] {
        let out = ex
            .execute(
                req(d.path(), Rendered::Script(script.into())),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(out, ExecOutcome::Exited { code }, "{script}");
    }
}

fn alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test]
async fn cancel_kills_the_whole_process_group() {
    let (d, ex) = setup();
    // A background grandchild that would outlive a naive kill of the shell.
    let script = Rendered::Script("sleep 300 & echo $! > out/pid; wait".into());
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        let r = req(d.path(), script);
        async move { ex.execute(r, cancel).await }
    });
    let pid_file = d.path().join("work/out/pid");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pid_file.exists()
        || std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .is_empty()
    {
        assert!(Instant::now() < deadline, "task never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(pid));

    let started = Instant::now();
    cancel.cancel();
    assert_eq!(task.await.unwrap().unwrap(), ExecOutcome::Cancelled);
    // Well under the grandchild's 300 s: it was killed, not waited for.
    assert!(started.elapsed() < Duration::from_secs(20));
    // The killed grandchild is gone once the system has reaped it, which a
    // busy machine may take a while to do.
    let deadline = Instant::now() + Duration::from_secs(20);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "grandchild survived cancellation"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn times_out() {
    let (d, ex) = setup();
    let mut r = req(d.path(), Rendered::Script("sleep 30".into()));
    r.timeout = Some(Duration::from_millis(200));
    assert_eq!(
        ex.execute(r, CancellationToken::new()).await.unwrap(),
        ExecOutcome::TimedOut
    );
}

#[tokio::test]
async fn refuses_container_steps() {
    let (d, ex) = setup();
    let mut r = req(d.path(), argv(&["true"]));
    r.env = ResolvedEnv::Container {
        image_digest: "sha256:00".into(),
        platform: "linux/arm64".into(),
    };
    assert!(ex.execute(r, CancellationToken::new()).await.is_err());
}

#[test]
fn a_process_attempt_records_the_machine_it_ran_on() {
    let (_d, ex) = setup();
    let m = ex.machine(&ResolvedEnv::Process {}).unwrap();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    assert!(m.platform.ends_with(&format!("/{arch}")), "{m:?}");
    assert_eq!(m.os, std::env::consts::OS);
    assert_eq!(m.image_platform, None);
    assert!(!m.emulated);
}
