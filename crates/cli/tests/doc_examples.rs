//! The terminal examples in the docs are real (CLAUDE.md, "Checks of
//! the docs"). Every ```console block in README.md and docs/ is run: each page
//! gets a fresh copy of the toy pipeline (tests/fixtures/toy), its own
//! database schema and store, and runs its blocks' `$ ` commands in order.
//! What the command prints (stdout and stderr) must match the lines after
//! it. In the expected text, a line that is just `…` matches any number of
//! lines, and `…` inside a line matches any text.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// One `$ command` and the output shown after it.
#[derive(Debug, PartialEq)]
struct Example {
    line: usize,
    command: String,
    expected: Vec<String>,
}

/// The examples in a page's ```console blocks, in order.
fn examples(markdown: &str) -> Vec<Example> {
    let mut out: Vec<Example> = Vec::new();
    let mut in_console = false;
    let mut in_other = false;
    for (i, line) in markdown.lines().enumerate() {
        let fence = line.trim_start();
        if in_console || in_other {
            if fence.starts_with("```") {
                in_console = false;
                in_other = false;
            } else if in_console {
                if let Some(command) = line.strip_prefix("$ ") {
                    out.push(Example {
                        line: i + 1,
                        command: command.to_owned(),
                        expected: Vec::new(),
                    });
                } else if let Some(last) = out.last_mut() {
                    last.expected.push(line.to_owned());
                }
            }
        } else if fence == "```console" {
            in_console = true;
        } else if fence.starts_with("```") {
            in_other = true;
        }
    }
    for e in &mut out {
        while e.expected.last().is_some_and(|l| l.trim().is_empty()) {
            e.expected.pop();
        }
    }
    out
}

/// Whether one output line matches one expected line, where `…` matches any
/// text.
fn line_matches(expected: &str, actual: &str) -> bool {
    let parts: Vec<&str> = expected.trim_end().split('…').collect();
    let actual = actual.trim_end();
    let (first, rest) = parts.split_first().unwrap();
    let Some(mut tail) = actual.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return tail.is_empty();
    };
    for part in middle {
        match tail.find(part) {
            Some(at) => tail = &tail[at + part.len()..],
            None => return false,
        }
    }
    tail.len() >= last.len() && tail.ends_with(last)
}

/// Whether `actual` matches `expected`, where a line that is just `…` stands
/// for any number of lines.
fn matches(expected: &[String], actual: &[&str]) -> bool {
    match expected.split_first() {
        None => actual.is_empty(),
        Some((e, rest)) if e.trim() == "…" => {
            (0..=actual.len()).any(|skip| matches(rest, &actual[skip..]))
        }
        Some((e, rest)) => actual
            .split_first()
            .is_some_and(|(a, more)| line_matches(e, a) && matches(rest, more)),
    }
}

/// A copy of the toy pipeline with its own database and store.
fn sandbox() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
    (dir, testkit::fresh_db())
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn run(dir: &Path, db: &str, command: &str) -> String {
    let elrio = Path::new(env!("CARGO_BIN_EXE_elrio")).parent().unwrap();
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("{command} 2>&1"))
        .current_dir(dir)
        .env(
            "PATH",
            format!(
                "{}:{}:/bin:/usr/bin",
                elrio.display(),
                testkit::toytool_path_var()
            ),
        )
        .env("HOME", dir)
        .env("ELRIO_DB", db)
        .env("ELRIO_RUNTIME", "none")
        .env_remove("ELRIO_STORE")
        .env_remove("ELRIO_CAS")
        .env_remove("ELRIO_PIPELINES")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn pages() -> Vec<PathBuf> {
    let root = repo_root();
    let mut out = vec![PathBuf::from("README.md")];
    let mut dirs = vec![root.join("docs")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "md") {
                out.push(path.strip_prefix(&root).unwrap().to_path_buf());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn terminal_examples_in_the_docs_print_what_they_show() {
    let root = repo_root();
    let mut problems = Vec::new();
    let mut checked = 0;
    for page in pages() {
        let text = std::fs::read_to_string(root.join(&page)).unwrap();
        let examples = examples(&text);
        if examples.is_empty() {
            continue;
        }
        let (dir, db) = sandbox();
        for e in &examples {
            checked += 1;
            let output = run(dir.path(), &db, &e.command);
            let actual: Vec<&str> = output.lines().collect();
            if !matches(&e.expected, &actual) {
                problems.push(format!(
                    "{}:{}: `{}` printed:\n{}\n  but the docs show:\n{}",
                    page.display(),
                    e.line,
                    e.command,
                    indent(&actual),
                    indent(&e.expected.iter().map(String::as_str).collect::<Vec<_>>()),
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "terminal examples that no longer match the tool (update the docs, or fix the tool):\n\n{}",
        problems.join("\n\n")
    );
    assert!(checked > 0, "no ```console examples found in the docs");
}

fn indent(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|l| format!("    | {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_runner_reads_and_matches_examples() {
    let md = "text\n```console\n$ a\none\n\n$ b\n```\n```sh\n$ not run\n```\n";
    assert_eq!(
        examples(md),
        vec![
            Example {
                line: 3,
                command: "a".into(),
                expected: vec!["one".into()]
            },
            Example {
                line: 6,
                command: "b".into(),
                expected: vec![]
            },
        ]
    );
    assert!(line_matches(
        "run …  plan 9e9b…",
        "run 01ABC  plan 9e9b882c"
    ));
    assert!(line_matches("count   cache_hit", "count   cache_hit  "));
    assert!(!line_matches("plan 9e9b…", "plan 5663"));
    assert!(!line_matches("a…b…b", "ab"));
    let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(matches(&lines(&["x", "…", "z"]), &["x", "1", "2", "z"]));
    assert!(matches(&lines(&["x", "…"]), &["x"]));
    assert!(!matches(&lines(&["x", "z"]), &["x", "y", "z"]));
}
