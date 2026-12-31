//! The RNA-seq pipeline (pipelines/rnaseq), run on reads made from known amounts of each gene
//! (test-data/rnaseq), with the real tools.
//! Run with `ELRIO_TEST_DOCKER=1`; the first run builds two images of about 1.7 GB each.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn repo(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// A tab-separated table's rows, by their first column and then by column name.
fn table(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut lines = text.lines().map(|l| l.split('\t').collect::<Vec<_>>());
    let head = lines.next().unwrap();
    lines
        .map(|row| {
            let named = head.iter().zip(&row);
            (
                row[0].to_owned(),
                named
                    .map(|(h, v)| ((*h).to_owned(), (*v).to_owned()))
                    .collect(),
            )
        })
        .collect()
}

/// A samplesheet that gives the reads in every way that the pipeline takes them. Files are
/// copied, because a samplesheet may not name one twice.
fn samplesheet(dir: &Path) -> PathBuf {
    let data = repo("test-data/rnaseq");
    let mut rows = vec!["sample,fastq_1,fastq_2,strandedness".to_owned()];
    let mut row = |sample: &str, source: &str, mates: &[u8], strandedness: &str| {
        let mut files: Vec<String> = mates
            .iter()
            .map(|mate| {
                let name = format!("{sample}_{source}_{mate}.fastq.gz");
                std::fs::copy(
                    data.join(format!("{source}_{mate}.fastq.gz")),
                    dir.join(&name),
                )
                .unwrap();
                name
            })
            .collect();
        files.resize(2, String::new());
        rows.push(format!("{sample},{},{strandedness}", files.join(",")));
    };
    row("control_1", "control_1", &[1, 2], "auto");
    row("control_2", "control_2", &[1, 2], "reverse");
    row("treated_1", "treated_1", &[1, 2], "auto");
    row("treated_2", "treated_2", &[1, 2], "auto");
    row("two_lanes", "control_1", &[1, 2], "auto");
    row("two_lanes", "control_2", &[1, 2], "auto");
    row("single_end", "treated_1", &[1], "auto");
    row("swapped", "treated_2", &[2, 1], "auto");
    let sheet = dir.join("samples.csv");
    std::fs::write(&sheet, rows.join("\n") + "\n").unwrap();
    sheet
}

#[test]
fn the_rnaseq_pipeline_counts_the_reads_that_each_gene_was_given() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let sheet = samplesheet(dir.path());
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
            "elrio {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let at = |p: PathBuf| p.to_str().unwrap().to_owned();
    elrio(&[
        "pipelines",
        "add",
        "rnaseq",
        &at(repo("pipelines/rnaseq")),
        "--version",
        "1.0",
    ]);
    let r: Value = serde_json::from_slice(&elrio(&[
        "run",
        "rnaseq",
        "--json",
        "--samplesheet",
        &at(sheet),
        "--genome",
        &at(repo("test-data/rnaseq/genome.fa.gz")),
        "--gtf",
        &at(repo("test-data/rnaseq/genes.gtf.gz")),
    ]))
    .unwrap();
    assert_eq!(r["status"], "succeeded", "{r}");
    let output = |step: &str, name: &str| {
        let digest = r["steps"][step]["outputs"][name].as_str().unwrap();
        String::from_utf8(elrio(&["cat", digest])).unwrap()
    };

    let counts = table(&output("merge_counts", "counts"));
    let truth = table(&std::fs::read_to_string(repo("test-data/rnaseq/truth.tsv")).unwrap());
    let number = |t: &BTreeMap<String, BTreeMap<String, String>>, gene: &str, column: &str| {
        t[gene][column].parse::<f64>().unwrap()
    };
    // Of the genes with at least 50 pairs, how many in 100 are within 5% of the number that was
    // made. A few can't be told apart: one gene's sequence lies inside another's.
    for (sample, made_from, at_least) in [
        ("control_1", &["control_1"][..], 95.0),
        ("control_2", &["control_2"], 95.0),
        ("treated_1", &["treated_1"], 95.0),
        ("treated_2", &["treated_2"], 95.0),
        ("two_lanes", &["control_1", "control_2"], 95.0),
        ("swapped", &["treated_2"], 95.0),
        // One read of each pair says less about where it came from.
        ("single_end", &["treated_1"], 90.0),
    ] {
        let made = |gene: &str| -> f64 { made_from.iter().map(|s| number(&truth, gene, s)).sum() };
        let total: f64 = counts.keys().map(|g| number(&counts, g, sample)).sum();
        let expected = 75_000.0 * made_from.len() as f64;
        assert!(
            (total / expected - 1.0).abs() < 0.001,
            "{sample} has {total} of {expected} pairs"
        );
        let genes: Vec<&String> = truth.keys().filter(|g| made(g) >= 50.0).collect();
        let close = genes
            .iter()
            .filter(|g| (number(&counts, g, sample) / made(g) - 1.0).abs() <= 0.05)
            .count();
        let percent = 100.0 * close as f64 / genes.len() as f64;
        assert!(genes.len() > 200, "{sample}: only {} genes", genes.len());
        assert!(
            percent >= at_least,
            "{sample}: only {percent:.1}% of {} genes are within 5%",
            genes.len()
        );
    }

    // The 20 genes that were made to change do, by about four times.
    let changed = std::fs::read_to_string(repo("test-data/rnaseq/changed_genes.tsv")).unwrap();
    let changed = table(&changed);
    assert_eq!(changed.len(), 20);
    for (gene, row) in &changed {
        let sum = |a, b| number(&counts, gene, a) + number(&counts, gene, b);
        let found = sum("treated_1", "treated_2") / sum("control_1", "control_2");
        let made = number(&changed, gene, "treated_over_control");
        assert!(
            (0.5..2.0).contains(&(found / made)),
            "{row:?}: found {found}"
        );
    }
    assert_eq!(counts["ENSG00000015475"]["gene_name"], "BID");

    // Which strand the reads are from is worked out, and shown for each sample.
    let samples = table(&output("merge_counts", "samples"));
    for (sample, row) in &samples {
        let expected = if sample == "swapped" {
            "forward"
        } else {
            "reverse"
        };
        assert_eq!(row["strandedness"], expected, "{sample}");
    }
    assert_eq!(samples.len(), 7);

    // The report has every tool's checks.
    let report = output("multiqc", "report");
    for tool in ["FastQC", "Trim Galore", "Salmon"] {
        assert!(report.contains(tool), "the report has nothing from {tool}");
    }
}
