//! `toytool use --cpu-ms N` burns N ms of CPU time, even on a busy machine.
//! Its own test binary, so that the CPU time of this process's children is
//! toytool's alone.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nix::sys::resource::{UsageWho, getrusage};

fn children_cpu() -> Duration {
    let u = getrusage(UsageWho::RUSAGE_CHILDREN).unwrap();
    let us = |t: nix::sys::time::TimeVal| {
        Duration::from_secs(u64::try_from(t.tv_sec()).unwrap())
            + Duration::from_micros(u64::try_from(t.tv_usec()).unwrap())
    };
    us(u.user_time()) + us(u.system_time())
}

#[test]
fn use_burns_the_cpu_time_it_is_asked_for_on_a_busy_machine() {
    // More busy threads than CPUs, so toytool gets only a share of one.
    let stop = Arc::new(AtomicBool::new(false));
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let busy: Vec<_> = (0..cpus * 3)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x: u64 = 1;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                }
            })
        })
        .collect();

    let d = tempfile::tempdir().unwrap();
    let before = children_cpu();
    let status = Command::new(env!("CARGO_BIN_EXE_toytool"))
        .env("TMPDIR", d.path())
        .args(["use", "--cpu-ms", "300"])
        .arg(d.path().join("out"))
        .status()
        .unwrap();
    let used = children_cpu() - before;
    stop.store(true, Ordering::Relaxed);
    for t in busy {
        t.join().unwrap();
    }
    assert!(status.success());
    assert!(
        used >= Duration::from_millis(290),
        "asked for 300 ms of CPU, got {used:?}"
    );
}
