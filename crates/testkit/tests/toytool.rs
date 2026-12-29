//! Checks toytool's outputs are the exact bytes the golden tests rely on.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

fn run(args: &[&str]) -> std::process::ExitStatus {
    Command::new(env!("CARGO_BIN_EXE_toytool"))
        .args(args)
        .status()
        .unwrap()
}

#[test]
fn subcommands_produce_exact_bytes() {
    let d = tempfile::tempdir().unwrap();
    let p = |n: &str| d.path().join(n).display().to_string();
    std::fs::write(p("in"), "ab c\nd\n").unwrap();

    assert!(run(&["repeat", &p("in"), "2", &p("rep")]).success());
    assert_eq!(std::fs::read(p("rep")).unwrap(), b"ab c\nd\nab c\nd\n");

    assert!(run(&["case", "upper", &p("in"), &p("up")]).success());
    assert_eq!(std::fs::read(p("up")).unwrap(), b"AB C\nD\n");

    assert!(run(&["count", &p("in"), &p("cnt")]).success());
    assert_eq!(std::fs::read(p("cnt")).unwrap(), b"2 3 7\n");

    assert!(run(&["decide", &p("in"), "3", &p("dec")]).success());
    assert_eq!(std::fs::read(p("dec")).unwrap(), br#"{"value":"big"}"#);

    assert!(run(&["concat", &p("cat"), &p("in"), &p("up")]).success());
    assert_eq!(std::fs::read(p("cat")).unwrap(), b"ab c\nd\nAB C\nD\n");

    assert_eq!(run(&["fail", "3"]).code(), Some(3));
    assert_eq!(run(&["bogus"]).code(), Some(2));
}

#[test]
fn use_holds_memory_and_scratch_then_cleans_up() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("out");
    let status = Command::new(env!("CARGO_BIN_EXE_toytool"))
        .env("TMPDIR", d.path())
        .args([
            "use",
            "--cpu-ms",
            "50",
            "--memory-mb",
            "8",
            "--scratch-mb",
            "2",
        ])
        .args(["--hold-ms", "10", out.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(&out).unwrap(), b"ok\n");
    // The scratch file is gone once it has been held.
    assert!(!d.path().join("toytool-use.scratch").exists());
    assert_eq!(run(&["use", "--bogus", "1", "x"]).code(), Some(2));
}

#[test]
fn say_and_spew_write_to_the_chosen_stream() {
    let out = Command::new(env!("CARGO_BIN_EXE_toytool"))
        .args(["say", "--every-ms", "1", "stderr", "one", "two"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stderr, b"one\ntwo\n");
    assert!(out.stdout.is_empty());

    let out = Command::new(env!("CARGO_BIN_EXE_toytool"))
        .args(["say", "--stamp", "stdout", "now"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let (nanos, rest) = text.split_once(' ').unwrap();
    assert!(nanos.parse::<u128>().unwrap() > 0);
    assert_eq!(rest, "now\n");

    let out = Command::new(env!("CARGO_BIN_EXE_toytool"))
        .args(["spew", "stdout", "1000"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout.len(), 1000);
    assert!(out.stdout.starts_with(b"first\n"));
    assert!(out.stdout.ends_with(b"last\n"));
}
