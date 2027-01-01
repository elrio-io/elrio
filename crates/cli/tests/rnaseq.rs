//! The RNA-seq pipeline (pipelines/rnaseq), run on reads made from known amounts of each gene
//! (test-data/rnaseq), with the real tools.
//! Run with `ELRIO_TEST_DOCKER=1`; the first run builds two images of about 1.7 GB each.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Write;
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

/// The lines of one of the test data's read files: four for each read.
fn reads(source: &str, mate: u8) -> Vec<String> {
    let path = repo("test-data/rnaseq").join(format!("{source}_{mate}.fastq.gz"));
    let file = flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap());
    std::io::read_to_string(file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn write_reads(path: &Path, lines: &[String]) {
    let file = std::fs::File::create(path).unwrap();
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    gz.write_all((lines.join("\n") + "\n").as_bytes()).unwrap();
    gz.finish().unwrap();
}

/// The same reads, with names that say which sample they are from, as a sequencer's do, and
/// which read of the pair they are, as some programs write.
fn named(source: &str, mate: u8) -> Vec<String> {
    let mut lines = reads(source, mate);
    for name in lines.iter_mut().step_by(4) {
        *name = format!("@{source}:{}/{mate}", &name[1..]);
    }
    lines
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
    row("swapped", "treated_2", &[2, 1], "auto");
    // The reads are reverse-stranded, so the other way round they are forward, and half of
    // each is unstranded.
    row("forward", "treated_1", &[2, 1], "forward");
    row("unstranded", "control_1", &[1, 2], "unstranded");
    row("unstranded", "control_2", &[2, 1], "unstranded");
    row("single_auto", "treated_1", &[1], "auto");
    row("single_reverse", "treated_1", &[1], "reverse");
    row("single_forward", "treated_1", &[2], "forward");
    row("single_unstranded", "control_1", &[1], "unstranded");
    row("single_unstranded", "control_2", &[2], "unstranded");
    for mate in [1, 2] {
        write_reads(
            &dir.join(format!("control_1_control_1_{mate}.fastq.gz")),
            &named("control_1", mate),
        );
    }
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
        ("forward", &["treated_1"], 95.0),
        ("unstranded", &["control_1", "control_2"], 90.0),
        // One read of each pair says less about where it came from.
        ("single_auto", &["treated_1"], 90.0),
        ("single_reverse", &["treated_1"], 90.0),
        ("single_forward", &["treated_1"], 90.0),
        ("single_unstranded", &["control_1", "control_2"], 85.0),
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
    assert_eq!(samples.len(), 12);
    let tpm = table(&output("merge_counts", "tpm"));
    for (sample, row) in &samples {
        let expected = match sample.as_str() {
            "swapped" | "forward" | "single_forward" => "forward",
            "unstranded" | "single_unstranded" => "unstranded",
            _ => "reverse",
        };
        assert_eq!(row["strandedness"], expected, "{sample}");
        let percent: f64 = row["counted_percent"].parse().unwrap();
        assert!((99.5..=100.0).contains(&percent), "{sample}: {percent}%");
        // TPM is how many of each million transcripts are the gene's.
        let total: f64 = tpm.keys().map(|g| number(&tpm, g, sample)).sum();
        assert!(
            (total - 1e6).abs() < 100.0,
            "{sample}: TPM adds up to {total}"
        );
    }

    // The report has every tool's checks.
    let report = output("multiqc", "report");
    for tool in ["FastQC", "Trim Galore", "Salmon"] {
        assert!(report.contains(tool), "the report has nothing from {tool}");
    }

    // Two files that don't belong together stop their sample. Their reads would be counted
    // as pairs, and nothing else would show that the counts are wrong.
    let mut rows = vec!["sample,fastq_1,fastq_2,strandedness".to_owned()];
    let mut bad = |sample: &str, first: &[String], second: &[String]| {
        write_reads(&dir.path().join(format!("{sample}_1.fastq.gz")), first);
        write_reads(&dir.path().join(format!("{sample}_2.fastq.gz")), second);
        rows.push(format!(
            "{sample},{sample}_1.fastq.gz,{sample}_2.fastq.gz,auto"
        ));
    };
    let (first, second) = (named("control_1", 1), named("control_1", 2));
    bad("other_sample", &first, &named("control_2", 2));
    bad("read_lost", &first[..first.len() - 4], &second[4..]);
    bad("shorter", &first, &second[..second.len() - 4]);
    let sheet = dir.path().join("bad.csv");
    std::fs::write(&sheet, rows.join("\n") + "\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .args(["--store", "store", "--db", &db, "run", "rnaseq", "--json"])
        .args(["--reuse-from", r["number"].as_str().unwrap()])
        .args(["--samplesheet", &at(sheet)])
        .args(["--genome", &at(repo("test-data/rnaseq/genome.fa.gz"))])
        .args(["--gtf", &at(repo("test-data/rnaseq/genes.gtf.gz"))])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    for sample in ["other_sample", "read_lost", "shorter"] {
        let failure = &r["steps"][format!("trim[{sample}]")]["failure"];
        let said = failure["reason"]["last_error"].as_str().unwrap_or_default();
        assert!(
            said.contains("don't belong together"),
            "{sample}: {failure}"
        );
    }
}
