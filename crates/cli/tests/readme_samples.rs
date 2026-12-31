//! The server behind the README's pictures (ui/readme): not a test of its
//! own, so it is ignored unless asked for. `pnpm --filter ui readme:pictures`
//! starts it with
//!
//!     cargo test -p cli --test readme_samples -- --ignored --exact serve_the_readme_samples
//!
//! It makes a fresh database and store, adds pipelines with the names and
//! shapes of a lab's, writes `ui/test-results/readme.json`, and then runs
//! `elrio serve` with logins until it is stopped. ui/readme/pictures.spec.ts
//! starts the runs. The samples and accounts are made up, and `toytool`
//! stands in for the real tools, but every run goes through elrio as any other does.
//!
//! The browser tests have a server of their own (ui_fixture.rs), whose runs
//! suit tests and mean nothing to a reader.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const TISSUES: [&str; 4] = ["liver", "heart", "brain", "kidney"];

/// Eight samples, two of each tissue.
fn samples() -> Vec<String> {
    (0..8)
        .map(|i| format!("{}_{}", TISSUES[i / 2], i % 2 + 1))
        .collect()
}

/// A step whose tool holds `memory_mb` for `ms`, then writes `out`.
fn step(ms: u64, memory_mb: u64, asks_mb: u64, inputs: Value, out: &str) -> Value {
    json!({
        "env": { "process": {} },
        "command": { "script": format!(
            "toytool use --cpu-ms {} --memory-mb {memory_mb} --hold-ms {ms} {{outputs.out}}", ms / 4
        ) },
        "inputs": inputs,
        "resources": { "cpus": 1, "memory_mb": asks_mb },
        "outputs": { "out": { "path": out } }
    })
}

fn per_sample(mut step: Value) -> Value {
    step["for_each"] = json!("samples");
    step
}

/// Writes a pipeline's folder: its steps, a genome, and a samplesheet with
/// paired reads. The second read file of the sample `cut` ends early.
fn pipeline(root: &Path, folder: &str, cut: Option<&str>, about: &str, steps: Value) -> PathBuf {
    let dir = root.join(folder);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::write(dir.join("genome.fa"), ">chr1\nACGTACGT\n").unwrap();
    let mut csv = String::from("sample,fastq_1,fastq_2\n");
    for sample in samples() {
        for read in [1, 2] {
            let reads = if read == 2 && cut == Some(&*sample) {
                3
            } else {
                4
            };
            let text: String = (1..=reads)
                .map(|n| format!("@{folder}:{sample}:{n}/{read}\nACGT\n+\nIIII\n"))
                .collect();
            std::fs::write(dir.join(format!("data/{sample}_R{read}.fastq")), text).unwrap();
        }
        csv.push_str(&format!(
            "{sample},data/{sample}_R1.fastq,data/{sample}_R2.fastq\n"
        ));
    }
    std::fs::write(dir.join("samples.csv"), csv).unwrap();
    let spec = json!({
        "scheme": 1,
        "description": about,
        "inputs": { "genome": { "path": "genome.fa" } },
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["fastq_1", "fastq_2"] } },
        "steps": steps
    });
    std::fs::write(
        dir.join("pipeline.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    dir
}

/// Trims, or stops at a pair whose files hold different numbers of reads.
fn trim() -> Value {
    json!({
        "for_each": "samples",
        "env": { "process": {} },
        "command": { "script": concat!(
            "toytool say stdout \"Trimming {params.sample}\" && ",
            "toytool use --cpu-ms 300 --memory-mb 180 --hold-ms 1200 \"$TMPDIR/used\" && ",
            "r1=$(($(wc -l < {inputs.r1}) / 4)) && r2=$(($(wc -l < {inputs.r2}) / 4)) && ",
            "if [ $r1 != $r2 ]; then ",
            "toytool say stderr \"ERROR: {params.sample}_R1.fastq has $r1 reads, but {params.sample}_R2.fastq has $r2.\" ",
            "\"The second file may have been cut short when it was copied.\"; exit 1; fi && ",
            "toytool concat {outputs.r1} {inputs.r1} && toytool concat {outputs.r2} {inputs.r2}"
        ) },
        "params": { "sample": "{key}" },
        "inputs": {
            "r1": { "from": "row.fastq_1", "stage_as": "reads/{i}_R1.fastq" },
            "r2": { "from": "row.fastq_2", "stage_as": "reads/{i}_R2.fastq" }
        },
        "resources": { "cpus": 1, "memory_mb": 500 },
        "outputs": { "r1": { "path": "trimmed_R1.fastq" }, "r2": { "path": "trimmed_R2.fastq" } }
    })
}

fn rnaseq(root: &Path, folder: &str, cut: Option<&str>) -> PathBuf {
    let genome = json!({ "genome": { "from": "inputs.genome" } });
    let each = |s: &str| json!({ "from": format!("steps.{s}[*].outputs.out"), "stage_as": format!("{s}/{{key}}.txt") });
    pipeline(
        root,
        folder,
        cut,
        "Counts the reads of each gene, and finds genes that differ between tissues.",
        json!({
            "salmon_index": step(1500, 420, 1000, genome, "index.bin"),
            "trim": trim(),
            "salmon": per_sample(step(2500, 640, 1000, json!({
                "index": { "from": "steps.salmon_index.outputs.out" },
                "r1": { "from": "steps.trim.outputs.r1" },
                "r2": { "from": "steps.trim.outputs.r2" }
            }), "quant.sf")),
            "fastqc": per_sample(step(900, 150, 500, json!({
                "r1": { "from": "steps.trim.outputs.r1" },
                "r2": { "from": "steps.trim.outputs.r2" }
            }), "fastqc.txt")),
            "deseq2": step(1800, 380, 1000, json!({ "counts": each("salmon") }), "differential_expression.csv"),
            "multiqc": step(800, 120, 500, json!({
                "salmon": each("salmon"), "fastqc": each("fastqc")
            }), "quality.txt")
        }),
    )
}

/// `gate`: a file that its last step waits for, so that a run can be shown
/// while it is running.
fn variants(root: &Path, folder: &str, gate: Option<&Path>) -> PathBuf {
    let genome = || json!({ "from": "inputs.genome" });
    let mut call = per_sample(step(
        1000,
        300,
        1000,
        json!({ "bam": { "from": "steps.align.outputs.out" }, "genome": genome() }),
        "variants.vcf",
    ));
    if let Some(gate) = gate {
        call["command"]["script"] = json!(format!(
            "toytool use --memory-mb 100 --hold-until {} {{outputs.out}}",
            gate.display()
        ));
    }
    pipeline(
        root,
        folder,
        None,
        "Finds variants in each sample, and the gene each is in.",
        json!({
            "align": per_sample(step(1200, 350, 1000, json!({
                "genome": genome(),
                "r1": { "from": "row.fastq_1" }, "r2": { "from": "row.fastq_2" }
            }), "aligned.bam")),
            "call_variants": call,
            "annotate": step(700, 200, 500, json!({
                "vcf": { "from": "steps.call_variants[*].outputs.out", "stage_as": "vcf/{key}.vcf" }
            }), "variants.tsv")
        }),
    )
}

fn atacseq(root: &Path) -> PathBuf {
    pipeline(
        root,
        "atacseq",
        None,
        "Finds open chromatin in each sample.",
        json!({
            "align": per_sample(step(1300, 350, 1000, json!({
                "genome": { "from": "inputs.genome" },
                "r1": { "from": "row.fastq_1" }, "r2": { "from": "row.fastq_2" }
            }), "aligned.bam")),
            "call_peaks": per_sample(step(900, 250, 500, json!({
                "bam": { "from": "steps.align.outputs.out" }
            }), "peaks.bed"))
        }),
    )
}

#[test]
#[ignore = "the server behind the README's pictures; run by ui/playwright.readme.config.ts"]
fn serve_the_readme_samples() {
    let port: u16 = std::env::var("README_PORT")
        .unwrap_or_else(|_| "4340".into())
        .parse()
        .unwrap();
    let root = std::env::temp_dir().join(format!("elrio-readme-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&root).unwrap();
    let db = testkit::fresh_db();
    let store = root.join("store");
    let elrio = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(args);
        c
    };
    let done = |args: &[&str]| {
        let out = elrio(args).output().unwrap();
        assert!(
            out.status.success(),
            "elrio {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let gate = root.join("gate");
    for (name, version, dir) in [
        // Batch 1 of version 1.0 has a file that was cut short.
        (
            "rnaseq",
            "1.0",
            rnaseq(&root, "rnaseq-1.0", Some("kidney_2")),
        ),
        ("rnaseq", "1.1", rnaseq(&root, "rnaseq-1.1", None)),
        ("variants", "2.0", variants(&root, "variants-2.0", None)),
        (
            "variants",
            "2.1",
            variants(&root, "variants-2.1", Some(&gate)),
        ),
        ("atacseq", "1.0", atacseq(&root)),
    ] {
        done(&[
            "pipelines",
            "add",
            name,
            dir.to_str().unwrap(),
            "--version",
            version,
        ]);
    }
    done(&["projects", "add", "Tissue atlas", "--key", "ATLAS"]);
    // A run is signed off within an analysis.
    done(&[
        "analyses",
        "add",
        "Expression by tissue",
        "--project",
        "ATLAS",
    ]);
    done(&["projects", "add", "Liver regeneration", "--key", "LIVER"]);
    for (email, name, role) in [
        ("jordan@example.com", "Jordan Speizer", "admin"),
        ("sam@example.com", "Sam Okafor", "launch"),
    ] {
        done(&["accounts", "add", email, "--name", name, "--role", role]);
    }
    for project in ["ATLAS", "LIVER"] {
        done(&["projects", "members", project, "add", "sam@example.com"]);
    }

    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let out = repo.join("ui/test-results");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("readme.json"), json!({ "gate": gate }).to_string()).unwrap();

    let sign_in = testkit::sign_in::start_on_thread(port + 1);
    let address = format!("127.0.0.1:{port}");
    let status = elrio(&["serve", "--listen", &address, "--ui"])
        .arg(repo.join("ui/dist"))
        // The stand-in tools run without a container.
        .args(["--allow-launch", "--allow-process-steps"])
        .args(["--sign-in", &sign_in.issuer])
        .args(["--sign-in-client", testkit::sign_in::CLIENT_ID])
        .args(["--address", &format!("http://{address}")])
        .env("ELRIO_SIGN_IN_SECRET", testkit::sign_in::CLIENT_SECRET)
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        )
        .status()
        .unwrap();
    eprintln!("elrio serve ended: {status}");
}
