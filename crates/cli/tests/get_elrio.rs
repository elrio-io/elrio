//! `install.sh`, which installs elrio on a laptop, run against a release in a
//! folder (curl reads `file://`), with stand-ins for `uname`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

struct Release {
    dir: tempfile::TempDir,
}

fn program(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Release {
    /// Each platform's "program" says which one it is.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let latest = dir.path().join("releases/latest/download");
        std::fs::create_dir_all(&latest).unwrap();
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        let mut sums = String::new();
        for name in [
            "elrio-aarch64-apple-darwin",
            "elrio-x86_64-apple-darwin",
            "elrio-x86_64-linux-musl",
        ] {
            program(&latest.join(name), &format!("echo {name}"));
            let bytes = std::fs::read(latest.join(name)).unwrap();
            let hash: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            sums.push_str(&format!("{hash}  {name}\n"));
        }
        std::fs::write(latest.join("SHA256SUMS"), sums).unwrap();
        Self { dir }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn install(&self, system: &str, machine: &str) -> Output {
        program(
            &self.path("bin/uname"),
            &format!("case \"$1\" in -s) echo {system} ;; -m) echo {machine} ;; esac"),
        );
        // Not translated by Rosetta, whatever this Mac says.
        program(&self.path("bin/sysctl"), "echo 0");
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../install.sh");
        Command::new("sh")
            .arg(script)
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.path("home"))
            .env(
                "ELRIO_RELEASES",
                format!("file://{}", self.path("releases").display()),
            )
            .output()
            .unwrap()
    }
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn one_command_installs_the_program_for_this_computer() {
    for (system, machine, name) in [
        ("Darwin", "arm64", "elrio-aarch64-apple-darwin"),
        ("Darwin", "x86_64", "elrio-x86_64-apple-darwin"),
        ("Linux", "x86_64", "elrio-x86_64-linux-musl"),
    ] {
        let release = Release::new();
        let out = release.install(system, machine);
        assert!(out.status.success(), "{}", said(&out));
        let ran = Command::new(release.path("home/.local/bin/elrio"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), name);
        assert!(said(&out).contains("PATH"), "says how: {}", said(&out));
    }
}

#[test]
fn a_program_that_does_not_match_its_checksum_is_not_installed() {
    let release = Release::new();
    let installed = release.path("home/.local/bin/elrio");
    assert!(release.install("Linux", "x86_64").status.success());
    let before = std::fs::read(&installed).unwrap();
    program(
        &release.path("releases/latest/download/elrio-x86_64-linux-musl"),
        "echo tampered",
    );
    let out = release.install("Linux", "x86_64");
    assert!(!out.status.success());
    assert!(said(&out).contains("checksum"), "{}", said(&out));
    assert_eq!(
        std::fs::read(&installed).unwrap(),
        before,
        "the old one stays"
    );
}

#[test]
fn a_computer_elrio_is_not_built_for_is_told_so() {
    for (system, machine) in [("Linux", "aarch64"), ("FreeBSD", "amd64")] {
        let release = Release::new();
        let out = release.install(system, machine);
        assert!(!out.status.success());
        assert!(said(&out).contains("no ready-made elrio"), "{}", said(&out));
        assert!(!release.path("home/.local/bin/elrio").exists());
    }
}

#[test]
fn a_release_carries_the_installer_and_every_program_it_downloads() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let installer = std::fs::read_to_string(root.join("install.sh")).unwrap();
    let release = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
    assert!(release.contains("install.sh release/"));
    for target in [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-linux-musl",
    ] {
        assert!(installer.contains(&format!("echo elrio-{target}")));
        assert!(release.contains(target), "{target}");
    }
    assert!(release.contains("\"release/elrio-$target\""));
}

/// There is no changelog file, so a release's notes are where people see what
/// changed.
#[test]
fn a_release_lists_the_pull_requests_in_it() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let release = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
    let create = release
        .split_once("gh release create")
        .expect("the workflow makes a release")
        .1;
    assert!(create.contains("--generate-notes"));
}
