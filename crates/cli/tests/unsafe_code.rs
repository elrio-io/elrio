//! The workspace denies `unsafe_code`. Its one exception is process mode's
//! `wait4` (ARCHITECTURE.md §6.4); this test keeps it the only one.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

/// Built from parts, so this file never matches its own checks.
const ALLOW: &str = concat!("#[allow(", "unsafe_code", ")]");
const WAIT_FN: &str = concat!("wait_for", "_usage");
const THE_FILE: &str = "crates/executor-local/src/process.rs";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !matches!(name.as_ref(), "target" | "node_modules" | ".git") {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// True if the line uses the `unsafe` keyword in code, outside a comment.
fn uses_unsafe(line: &str) -> bool {
    let code = line.split("//").next().unwrap_or("");
    let keyword = concat!("un", "safe");
    code.match_indices(keyword).any(|(i, _)| {
        let before = code[..i].chars().last();
        let after = code[i + keyword.len()..].trim_start();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '"')
            && ["{", "fn", "impl", "extern", "trait"]
                .iter()
                .any(|k| after.starts_with(k))
    })
}

#[test]
fn only_the_process_wait_may_use_unsafe_code() {
    let root = repo();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(
        files.len() > 20,
        "found too few Rust files: {}",
        files.len()
    );

    let mut allows = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&root).unwrap().display().to_string();
        let text = std::fs::read_to_string(f).unwrap();
        for (n, line) in text.lines().enumerate() {
            if line.contains(ALLOW) {
                allows.push(format!("{rel}:{}", n + 1));
            }
            if rel != THE_FILE {
                assert!(!uses_unsafe(line), "unsafe code at {rel}:{}", n + 1);
                assert!(
                    !line.contains(WAIT_FN),
                    "{WAIT_FN} is named at {rel}:{}",
                    n + 1
                );
            }
        }
    }
    assert_eq!(
        allows.len(),
        1,
        "exactly one unsafe exception, found {allows:?}"
    );
    assert!(allows[0].starts_with(THE_FILE), "{allows:?}");

    // In that file, unsafe code appears only inside the private wait function,
    // which directly follows the exception.
    let text = std::fs::read_to_string(root.join(THE_FILE)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let allow = lines.iter().position(|l| l.contains(ALLOW)).unwrap();
    let signature = lines[allow + 1];
    assert!(
        signature.starts_with(&format!("fn {WAIT_FN}(")),
        "the exception must sit on a private `fn {WAIT_FN}`, found {signature:?}"
    );
    let end = allow
        + lines[allow..]
            .iter()
            .position(|l| *l == "}")
            .expect("the function ends with a `}` line");
    for (n, line) in lines.iter().enumerate() {
        if uses_unsafe(line) {
            assert!(
                n > allow && n < end,
                "unsafe code outside {WAIT_FN} at {THE_FILE}:{}",
                n + 1
            );
        }
    }
    assert!(
        lines[allow..end].iter().any(|l| uses_unsafe(l)),
        "the exception is there, but the function has no unsafe code"
    );

    let cargo = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("unsafe_code = \"deny\""),
        "the workspace must still deny unsafe_code"
    );
}

#[test]
fn the_unsafe_check_recognises_unsafe_code() {
    let u = concat!("un", "safe");
    assert!(uses_unsafe(&format!("    let x = {u} {{ f() }};")));
    assert!(uses_unsafe(&format!("{u} fn f() {{}}")));
    assert!(!uses_unsafe(&format!("// {u} {{ in a comment }}")));
    assert!(!uses_unsafe(&format!("let s = \"{u} {{\";")));
    assert!(!uses_unsafe(&format!("deny({u}_code)")));
}
