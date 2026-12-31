//! The pipeline that the docs build step by step (docs/write-a-pipeline.md,
//! examples/reads), run as the page says to.
//! Run with `ELRIO_TEST_DOCKER=1`; it pulls a Python image of about 45 MB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::process::Command;

#[test]
fn the_tutorials_pipeline_gives_the_table_that_the_page_shows() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = tempfile::tempdir().unwrap();
    let db = testkit::fresh_db();
    let elrio = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .arg("--store")
            .arg(dir.path())
            .args(["--db", &db])
            .args(args)
            .current_dir(root.join("examples/reads"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "elrio {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    elrio(&["pipelines", "new", "reads"]);
    let run: serde_json::Value = serde_json::from_str(&elrio(&["run", ".", "--json"])).unwrap();
    assert_eq!(run["status"], "succeeded", "{run}");
    let table = run["steps"]["combine"]["outputs"]["table"]
        .as_str()
        .unwrap();
    let table = elrio(&["cat", table]);

    let page = std::fs::read_to_string(root.join("docs/write-a-pipeline.md")).unwrap();
    let shown: String = page
        .lines()
        .skip_while(|l| *l != "| sample | reads |")
        .take_while(|l| l.starts_with('|'))
        .filter(|l| !l.starts_with("|---"))
        .map(|l| l.trim_matches(['|', ' ']).replace(" | ", "\t") + "\n")
        .collect();
    assert_eq!(table, shown);
}
