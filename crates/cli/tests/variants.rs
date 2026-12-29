//! Pipeline B, shaped like sarek but tiny (examples/variants): lanes aligned one by one and merged, each tumour
//! called against its patient's normal once per chromosome, the calls
//! merged and converted to MAF, each step a Python script in a container
//! built from its pixi lock. Run with `ELRIO_TEST_DOCKER=1`.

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
fn pipeline_b_finds_each_tumours_somatic_variants_and_not_the_inherited_ones() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    copy_dir(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/variants"),
        &dir.path().join("variants"),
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
    elrio(&[
        "pipelines",
        "add",
        "variants",
        "./variants",
        "--version",
        "1.0",
    ]);
    let r: Value = serde_json::from_slice(&elrio(&["run", "variants", "--json"])).unwrap();
    assert_eq!(r["status"], "succeeded", "{r}");

    // Its shape: every lane aligned on its own, each sample's lanes merged,
    // only tumours called, once per chromosome.
    let mut steps: Vec<&str> = r["steps"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    steps.sort_unstable();
    assert_eq!(
        steps,
        [
            "align[N1,L001]",
            "align[N2,L001]",
            "align[T1,L001]",
            "align[T1,L002]",
            "align[T2,L001]",
            "align[T2,L002]",
            "call[T1,chr1]",
            "call[T1,chr2]",
            "call[T1,chr3]",
            "call[T2,chr1]",
            "call[T2,chr2]",
            "call[T2,chr3]",
            "merge_calls[T1]",
            "merge_calls[T2]",
            "merge_lanes[N1]",
            "merge_lanes[N2]",
            "merge_lanes[T1]",
            "merge_lanes[T2]",
            "to_maf",
        ]
    );

    let run = r["run_id"].as_str().unwrap();
    let store = cas::LocalStore::open(dir.path().join("store"))
        .unwrap()
        .with_scope(cas::Scope::Run(run.parse().unwrap()));
    let maf = std::fs::read_to_string(
        store.blob_path(
            &r["steps"]["to_maf"]["outputs"]["maf"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        ),
    )
    .unwrap();
    // The known answer (examples/variants/make_data.py): three somatic
    // variants, each named with its gene, its tumour and that patient's
    // normal. The inherited ones, chr1:800 and chr2:1500, are not there.
    let found: Vec<Vec<&str>> = maf
        .lines()
        .skip(1)
        .map(|l| l.split('\t').take(9).collect())
        .collect();
    assert_eq!(
        found,
        [
            ["GENE_A", "chr1", "500", "500", "SNP", "G", "C", "T1", "N1"],
            [
                "GENE_B", "chr2", "1200", "1200", "SNP", "T", "A", "T1", "N1"
            ],
            ["GENE_C", "chr3", "300", "300", "SNP", "A", "T", "T2", "N2"],
        ],
        "{maf}"
    );
}
