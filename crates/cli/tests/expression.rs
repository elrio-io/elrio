//! Pipeline A, made from scripts (examples/expression): a Python step per sample, DESeq2 in R over all of
//! them, and an HTML report, each in a container built from its pixi lock.
//! Run with `ELRIO_TEST_DOCKER=1`; the first run builds an R image of
//! about 1.4 GB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn enabled() -> bool {
    std::env::var_os("ELRIO_TEST_DOCKER").is_some()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

#[test]
fn pipeline_a_finds_the_two_genes_that_changed_and_writes_its_report() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let example = dir.path().join("expression");
    copy_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/expression"),
        &example,
    );
    let db = testkit::fresh_db();
    let elrio = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args(["--store", "store", "--db", &db])
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "elrio {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    // Added to the catalogue as a person publishes it, which builds its
    // images; then run by name, as a colleague would.
    let added = String::from_utf8(elrio(&[
        "pipelines",
        "add",
        "expression",
        "./expression",
        "--version",
        "1.0",
    ]))
    .unwrap();
    assert!(
        added.contains("image for compare_groups: sha256:"),
        "{added}"
    );
    let r: Value = serde_json::from_slice(&elrio(&["run", "expression", "--json"])).unwrap();
    assert_eq!(r["status"], "succeeded", "{r}");
    let run = r["run_id"].as_str().unwrap();
    let blob = |d: &Value| {
        let store = cas::LocalStore::open(dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(run.parse().unwrap()));
        std::fs::read_to_string(store.blob_path(&d.as_str().unwrap().parse().unwrap())).unwrap()
    };

    // The known answers: GENE003 is 4 times higher in the treated samples
    // and GENE007 4 times lower (log2 fold changes of 2 and -2); no other
    // gene changed (examples/expression/make_data.py).
    let de = blob(&r["steps"]["compare_groups"]["outputs"]["de"]);
    let mut changed = Vec::new();
    for line in de.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        let (gene, lfc, padj) = (f[0], f[2].parse::<f64>().unwrap(), f[3]);
        if padj != "NA" && padj.parse::<f64>().unwrap() < 0.05 {
            changed.push((gene.to_owned(), lfc));
        }
    }
    changed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(changed.len(), 2, "{de}");
    assert_eq!(changed[0].0, "GENE003");
    assert!((1.5..2.5).contains(&changed[0].1), "{de}");
    assert_eq!(changed[1].0, "GENE007");
    assert!((-2.5..-1.5).contains(&changed[1].1), "{de}");

    // Each sample's reads were checked, and all were assigned to a gene.
    let qc: Value =
        serde_json::from_str(&blob(&r["steps"]["check_reads[treat_1]"]["outputs"]["qc"])).unwrap();
    assert_eq!(qc["reads"], 21027, "{qc}");
    assert_eq!(qc["assigned_percent"], 100.0, "{qc}");

    // The report a person opens names both genes and holds the plot.
    let report = blob(&r["steps"]["report"]["outputs"]["report"]);
    assert!(report.contains("2 genes changed"), "{report}");
    assert!(report.contains("GENE003") && report.contains("GENE007"));
    assert!(report.contains("data:image/png;base64,"));
}
