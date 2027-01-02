//! The browser tests' server (ui/tests): not a test of its own, so it is
//! ignored unless asked for. Playwright starts it with
//!
//!     cargo test -p cli --test ui_fixture -- --ignored --exact serve_the_ui_fixture
//!
//! It makes a fresh database and store, runs toy pipelines that must have
//! finished before the tests start, prepares folders for the runs the
//! tests start themselves, puts a good and a bad batch in S3 for the
//! launch form (LocalStack at `AWS_ENDPOINT_URL`, by default the one in
//! CLAUDE.md), writes `ui/test-results/fixture.json`, and then runs
//! `elrio serve` over the built interface until it is stopped: one that
//! may start runs, and one on the next port that may not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn copy_dir(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest).unwrap();
    for e in std::fs::read_dir(src).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), dest.join(e.file_name())).unwrap();
        }
    }
}

/// A copy of a fixture pipeline, with `edit` applied to its spec.
fn pipeline(root: &Path, name: &str, fixture: &str, edit: impl FnOnce(&mut Value)) -> PathBuf {
    let dir = root.join(name);
    copy_dir(&repo().join("tests/fixtures").join(fixture), &dir);
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
    edit(&mut spec);
    std::fs::write(
        dir.join("spec.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    dir
}

/// The toy pipeline with `repeat` running `script`.
fn repeat(script: &str) -> impl FnOnce(&mut Value) + '_ {
    move |spec| {
        spec["steps"]["repeat"]["command"] = json!({ "script": script });
        spec["steps"]["repeat"]["params"] = json!({});
    }
}

/// The 96 samples of the real-size runs: long names like a real batch's,
/// the first 8 sequenced on two lanes.
fn wide_samples() -> Vec<(String, usize)> {
    let tissues = ["liver", "heart", "brain", "kidney"];
    (0..96)
        .map(|i| {
            let name = format!("SRX16034{:02}_{}_rep{}", i, tissues[i % 4], i / 4 % 3 + 1);
            (name, if i < 8 { 2 } else { 1 })
        })
        .collect()
}

/// A toy RNA-seq at real size: paired reads trimmed and counted once per
/// sample, then merged. Samples marked `unstranded` fail their count.
fn wide_pipeline(root: &Path, name: &str, failing: &[usize]) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    let mut csv = String::from("sample,fastq_1,fastq_2,strandedness\n");
    for (i, (sample, lanes)) in wide_samples().iter().enumerate() {
        let strand = if failing.contains(&i) {
            "unstranded"
        } else if i % 2 == 0 {
            "reverse"
        } else {
            "forward"
        };
        for lane in 1..=*lanes {
            for read in [1, 2] {
                std::fs::write(
                    dir.join(format!("data/{sample}_L{lane}_R{read}.fq")),
                    format!("@{sample} lane {lane} read {read}\nACGT\n"),
                )
                .unwrap();
            }
            csv.push_str(&format!(
                "{sample},data/{sample}_L{lane}_R1.fq,data/{sample}_L{lane}_R2.fq,{strand}\n"
            ));
        }
    }
    std::fs::write(dir.join("samples.csv"), csv).unwrap();
    let count = json!({ "command": { "script": "toytool count {inputs.r1} {outputs.counts}" } });
    let spec = json!({
        "scheme": 1,
        "tables": {
            "samples": {
                "path": "samples.csv",
                "key": "sample",
                "files": ["fastq_1", "fastq_2"],
                "from_folder": "fastq",
                "columns": {
                    "libtype": { "lookup": { "columns": ["strandedness"], "map": { "reverse": "ISR", "forward": "ISF", "unstranded": "IU" } } }
                }
            }
        },
        "steps": {
            "trim": {
                "for_each": "samples",
                "env": { "process": {} },
                "command": { "script": "toytool concat {outputs.r1} {inputs.r1} && toytool concat {outputs.r2} {inputs.r2}" },
                "inputs": {
                    "r1": { "from": "row.fastq_1", "stage_as": "r1/{i}.fq" },
                    "r2": { "from": "row.fastq_2", "stage_as": "r2/{i}.fq" }
                },
                "outputs": { "r1": { "path": "r1.fq" }, "r2": { "path": "r2.fq" } }
            },
            "quant": {
                "for_each": "samples",
                "env": { "process": {} },
                "variants": {
                    "by": "row.strandedness",
                    "cases": {
                        "reverse": count,
                        "forward": count,
                        "unstranded": { "command": { "script": "toytool say stderr \"ERROR: library type IU is not supported\" && toytool fail 3" } }
                    }
                },
                "inputs": {
                    "r1": { "from": "steps.trim.outputs.r1" },
                    "r2": { "from": "steps.trim.outputs.r2" }
                },
                "params": { "lib": "{row.libtype}" },
                "outputs": { "counts": { "path": "counts.txt" } }
            },
            "merge": {
                "env": { "process": {} },
                "command": { "script": "toytool concat {outputs.table} {inputs.counts}" },
                "inputs": { "counts": { "from": "steps.quant[*].outputs.counts", "stage_as": "counts/{key}.txt" } },
                "outputs": { "table": { "path": "table.txt" } }
            }
        }
    });
    std::fs::write(
        dir.join("spec.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("pipeline.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    dir
}

/// A pipeline whose results are of every kind that a page shows: a picture,
/// a table, an HTML report, a folder, and bytes. The report's own code
/// draws, and then tries everything that a page must not let it do.
fn plots_pipeline(root: &Path) -> PathBuf {
    let dir = root.join("plots");
    std::fs::create_dir_all(dir.join("data")).unwrap();
    // 2 by 1 pixels, red and blue.
    let png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x7b,
        0x40, 0xe8, 0xdd, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0x00, 0x04, 0xff, 0x01, 0x07, 0x00, 0x01, 0xff, 0xe2, 0x23, 0x9e, 0x59, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let mut genes = String::from("gene,description,log2fc,padj\n");
    genes.push_str("Pla1,\"lipase, \"\"PLA1\"\" family\",2.5,0.001\n");
    for i in 2..=1_500 {
        genes.push_str(&format!("Gene{i},,{}.5,NA\n", i % 7));
    }
    for (name, bytes) in [
        ("volcano.png", png.to_vec()),
        ("genes.csv", genes.into_bytes()),
        ("report.html", REPORT.as_bytes().to_vec()),
        (
            "heatmap.svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"40\" height=\"20\"><rect width=\"40\" height=\"20\" fill=\"teal\"/></svg>".to_vec(),
        ),
        ("model.rds", b"\x1f\x8b\x00\x00\x00model".to_vec()),
    ] {
        std::fs::write(dir.join("data").join(name), bytes).unwrap();
    }
    let input = |name: &str| json!({ "path": format!("data/{name}") });
    let from = |name: &str| json!({ "from": format!("inputs.{name}") });
    std::fs::write(
        dir.join("pipeline.json"),
        serde_json::to_vec_pretty(&json!({
            "scheme": 1,
            "inputs": {
                "volcano": input("volcano.png"), "genes": input("genes.csv"),
                "report": input("report.html"), "heatmap": input("heatmap.svg"),
                "model": input("model.rds")
            },
            "steps": {
                "fit": {
                    "env": { "process": {} },
                    "command": { "script": "toytool concat {outputs.model} {inputs.model} {inputs.genes} && toytool concat {outputs.genes} {inputs.genes}" },
                    "inputs": { "model": from("model"), "genes": from("genes") },
                    "params": { "padj": "0.05", "contrast": "treated-control" },
                    "outputs": { "model": { "path": "model.rds" }, "genes": { "path": "genes.csv" } }
                },
                "draw": {
                    "env": { "process": {} },
                    "command": { "script": "mkdir -p out/plots && toytool concat {outputs.volcano} {inputs.volcano} && toytool concat {outputs.report} {inputs.report} && mkdir -p {outputs.plots}/by_group && toytool concat {outputs.plots}/by_group/heatmap.svg {inputs.heatmap}" },
                    "inputs": {
                        "volcano": from("volcano"), "report": from("report"), "heatmap": from("heatmap"),
                        "model": { "from": "steps.fit.outputs.model" }
                    },
                    "outputs": {
                        "volcano": { "path": "plots/volcano.png" },
                        "report": { "path": "report.html" },
                        "plots": { "path": "more", "kind": "dir" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    dir
}

/// Draws a chart with code, then writes what each thing it must not do
/// came to. `ui/tests/results.spec.ts` reads that.
const REPORT: &str = r#"<!DOCTYPE html>
<html><head><title>QC</title></head><body>
<h1>Quality report</h1><div id="chart"></div><ul id="tried"></ul>
<script>
// MultiQC starts so, and draws nothing if this fails.
const theme = localStorage.getItem("theme") ?? "light";
localStorage.setItem("theme", theme);
document.getElementById("chart").textContent = "chart drawn by code";
const say = (what, how) => {
  const li = document.createElement("li");
  li.id = what;
  li.textContent = how;
  document.getElementById("tried").append(li);
};
const attempt = async (what, act) => {
  try { await act(); say(what, "did it"); } catch (e) { say(what, "refused"); }
};
(async () => {
  say("cookie", `[${document.cookie}]`);
  say("storage", `${localStorage.length} ${localStorage.getItem("secret")}`);
  await attempt("page", () => parent.document.title);
  await attempt("elrio", () => fetch(location.origin === "null" ? new URL("/api/v1/runs", location.href) : "/api/v1/runs", { mode: "no-cors" }));
  await attempt("elsewhere", () => fetch("https://example.com/", { mode: "no-cors" }));
  await attempt("picture", () => new Promise((yes, no) => {
    const i = new Image(); i.onload = yes; i.onerror = no; i.src = "/api/v1/runs?picture"; }));
  await attempt("window", () => { if (!open("https://example.com/")) throw new Error(); });
  await attempt("top", () => { top.location.href = "https://example.com/?top"; });
  say("done", "done");
})();
</script></body></html>
"#;

/// The team's own bucket on the server with logins: closed until an admin
/// connects it to a project.
const TEAM_BUCKET: &str = "elrio-test-team";

/// The S3 settings for LocalStack: the environment's, or CLAUDE.md's.
fn s3_env() -> Vec<(String, String)> {
    [
        ("AWS_ENDPOINT_URL", "http://localhost:4566"),
        ("AWS_ALLOW_HTTP", "true"),
        ("AWS_ACCESS_KEY_ID", "test"),
        ("AWS_SECRET_ACCESS_KEY", "test"),
        ("AWS_REGION", "us-east-1"),
    ]
    .into_iter()
    .map(|(k, v)| {
        (
            k.to_owned(),
            std::env::var(k).unwrap_or_else(|_| v.to_owned()),
        )
    })
    .collect()
}

/// Puts the launch form's batches under a fresh prefix of the test bucket:
/// `good/` (the fan-out samples, with relative paths) and `bad/` (a
/// samplesheet naming a missing file, and an empty prefix). Returns the
/// prefix's URL, ending in `/`.
fn s3_batches(fanout: &Path, bucket: &str) -> String {
    use object_store::{ObjectStoreExt, PutPayload, path::Path as ObjPath};
    let env: std::collections::BTreeMap<String, String> = s3_env().into_iter().collect();
    let endpoint = &env["AWS_ENDPOINT_URL"];
    let rt = tokio::runtime::Runtime::new().unwrap();
    // LocalStack makes a bucket on an unsigned PUT; one that exists stays.
    rt.block_on(
        reqwest::Client::new()
            .put(format!("{endpoint}/{bucket}"))
            .send(),
    )
    .unwrap_or_else(|e| panic!("cannot reach LocalStack at {endpoint} (see CLAUDE.md): {e}"));
    let store = object_store::aws::AmazonS3Builder::new()
        .with_endpoint(endpoint)
        .with_allow_http(true)
        .with_access_key_id(&env["AWS_ACCESS_KEY_ID"])
        .with_secret_access_key(&env["AWS_SECRET_ACCESS_KEY"])
        .with_region(&env["AWS_REGION"])
        .with_bucket_name(bucket)
        .build()
        .unwrap();
    let prefix = format!("ui/{}", ulid::Ulid::generate());
    let mut objects: Vec<(String, Vec<u8>)> = vec![
        (
            "good/samples.csv".into(),
            std::fs::read(fanout.join("samples.csv")).unwrap(),
        ),
        (
            "bad/samples.csv".into(),
            b"sample,reads,mode\nalpha,data/alpha_1.txt,upper\ngamma,data/gone.txt,upper\n"
                .to_vec(),
        ),
        (
            "bad/data/alpha_1.txt".into(),
            std::fs::read(fanout.join("data/alpha_1.txt")).unwrap(),
        ),
        ("bad/prefix.txt".into(), Vec::new()),
        ("good/prefix.txt".into(), b"GIVEN:\n".to_vec()),
        // For building a samplesheet: one file per sample, and a stray file.
        ("fastq/alpha.fastq.gz".into(), b"alpha reads".to_vec()),
        ("fastq/beta.fastq.gz".into(), b"beta reads".to_vec()),
        ("fastq/notes.txt".into(), b"not reads".to_vec()),
    ];
    for (n, (sample, lanes)) in wide_samples().iter().enumerate() {
        for lane in 1..=*lanes {
            for read in [1, 2] {
                objects.push((
                    format!(
                        "wide-batch/{sample}_S{}_L00{lane}_R{read}_001.fastq.gz",
                        n + 1
                    ),
                    format!("@{sample}\nACGT\n").into_bytes(),
                ));
            }
        }
    }
    objects.push((
        "wide-batch/SRX1609999_liver_rep1_S97_L001_R1_001.fastq.gz".into(),
        b"@lost\n".to_vec(),
    ));
    for e in std::fs::read_dir(fanout.join("data")).unwrap() {
        let e = e.unwrap();
        objects.push((
            format!("good/data/{}", e.file_name().to_str().unwrap()),
            std::fs::read(e.path()).unwrap(),
        ));
    }
    for (name, bytes) in objects {
        rt.block_on(store.put(
            &ObjPath::from(format!("{prefix}/{name}").as_str()),
            PutPayload::from(bytes),
        ))
        .unwrap();
    }
    format!("s3://{bucket}/{prefix}/")
}

/// The first entry of a run that only its history knows.
fn started(plan: &str) -> core_types::event::Event {
    core_types::event::Event::RunStarted {
        plan_hash: core_types::Digest::of_blob(plan.as_bytes()),
        engine_version: "fixture".into(),
        executor: "process".into(),
        bindings: Default::default(),
        reuse: None,
        pipeline: None,
        samplesheets: Default::default(),
        started_by: None,
        approved_by: None,
        pipeline_version: None,
        results: Default::default(),
        settings: Default::default(),
        left_out: Default::default(),
    }
}

/// A run that was taken over once, and whose second orchestrator went silent
/// two minutes ago. It waits for a day, and for an elrio that is not here,
/// so it stays interrupted for as long as the tests take.
fn interrupted_run(db: &str) -> String {
    use core_types::event::Event;
    testkit::long_running_pg();
    let run = core_types::ids::RunId::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let log = engine::eventlog::EventLog::connect(db).await.unwrap();
        log.append(run, started("an interrupted plan"))
            .await
            .unwrap();
        let taken = Event::RunTakenOver {
            host: "orchestrator-2".into(),
            from_host: "orchestrator-1".into(),
            last_seen_ms: 1_792_800_000_000,
            token: 2,
        };
        log.append(run, taken).await.unwrap();
    });
    testkit::sql(
        db,
        &format!(
            "INSERT INTO elrio_runs (run_id, host, last_seen, token, queue, engine_version, held_for_s)
             VALUES ('{run}', 'orchestrator-2', now() - interval '2 minutes', 2, 'elsewhere', 'fixture', 86400)"
        ),
    );
    run.to_string()
}

/// A run whose orchestrator stopped without finishing it, as the next
/// orchestrator records it.
fn lost_run(db: &str) -> String {
    use core_types::event::Event;
    let run = core_types::ids::RunId::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let log = engine::eventlog::EventLog::connect(db).await.unwrap();
        log.append(run, started("a lost plan")).await.unwrap();
        log.append(
            run,
            Event::RunLost {
                host: "orchestrator-1".into(),
                last_seen_ms: 1_792_800_000_000,
            },
        )
        .await
        .unwrap();
    });
    run.to_string()
}

/// Two image builds, as the build history records them: one that made an
/// image on a worker, and one whose lock no longer matched, each with its
/// log in the store.
fn builds(db: &str, store: &Path) -> Value {
    use cas::BlobStore;
    use core_types::build::BuildEvent;
    let (ok, failed) = (
        core_types::ids::BuildId::new(),
        core_types::ids::BuildId::new(),
    );
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let imports = cas::LocalStore::open(store)
            .unwrap()
            .with_scope(cas::Scope::Imports);
        let log = |text: &str| {
            let gz = cas::gz::compress(text.as_bytes());
            let imports = imports.clone();
            async move { imports.put_bytes(gz).await.unwrap().digest }
        };
        let builds = engine::eventlog::EventLog::connect(db).await.unwrap().builds();
        for (build, lock, end) in [
            (
                ok,
                "lock-ok",
                BuildEvent::Succeeded {
                    build: ok,
                    image: format!("sha256:{}", "a1".repeat(32)),
                    image_platform: "linux/amd64".into(),
                    size: 1_400_000_000,
                    log: log("#7 [3/4] RUN pixi install --locked\n#7 ✔ The default environment has been installed.\n#9 naming to elrio-pixi:abc done\n").await,
                },
            ),
            (
                failed,
                "lock-failed",
                BuildEvent::Failed {
                    build: failed,
                    message: "pixi.lock does not match pixi.toml: run `pixi lock` in the step's pixi folder, and keep both files".into(),
                    log: Some(log("#7 [3/4] RUN pixi install --locked\n#7 Error: lock file not up-to-date with the workspace\n").await),
                },
            ),
        ] {
            for e in [
                BuildEvent::Requested {
                    build,
                    tag: format!("elrio-pixi:{lock}"),
                    platform: "linux/amd64".into(),
                    folder: "env".into(),
                    toml: core_types::Digest::of_blob(b"pixi.toml"),
                    lock: core_types::Digest::of_blob(lock.as_bytes()),
                    pipeline: Some("toy".parse().unwrap()),
                    steps: vec!["repeat".parse().unwrap()],
                    asked_by: core_types::reuse::Actor::Operator,
                },
                BuildEvent::Started {
                    build,
                    host: "worker-1".into(),
                    attempt: None,
                },
                end,
            ] {
                builds.append(&e).await.unwrap();
            }
        }
    });
    json!({ "ok": ok.to_string(), "failed": failed.to_string() })
}

/// A launch from the web that waited for an image whose build failed, so
/// it never started a run (ARCHITECTURE.md §6.7): `before`
/// is the plan its preview showed.
fn launch_whose_build_failed(db: &str, before: core_types::plan::Lockfile) -> String {
    use engine::waiting::LaunchEvent;
    let run = core_types::ids::RunId::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let launches = engine::eventlog::EventLog::connect(db)
            .await
            .unwrap()
            .waiting_launches();
        for e in [
            LaunchEvent::Waiting {
                run_id: run,
                request: serde_json::from_value(json!({ "pipeline": "toy" })).unwrap(),
                before: Box::new(before),
                started_by: Some(core_types::reuse::Actor::WebPage),
                approved_by: None,
                waiting_for: vec![engine::launch::ImageWait {
                    steps: vec!["repeat".into()],
                    tag: "elrio-pixi:lock-failed".into(),
                }],
            },
            LaunchEvent::Failed {
                run_id: run,
                message: "building the image for repeat failed: pixi.lock does not match pixi.toml: run `pixi lock` in the step's pixi folder, and keep both files".into(),
            },
        ] {
            launches.append(&e).await.unwrap();
        }
    });
    run.to_string()
}

/// A run whose one task lost its machine to AWS 3 times, as the history
/// records it (ARCHITECTURE.md §14.3).
fn reclaimed_run(db: &str) -> String {
    use core_types::event::{Cloud, Event, FailureReason, ReclaimNotice, RunFailure, RunStatus};
    let run = core_types::ids::RunId::new();
    let step: core_types::StepId = "star[SRX1603400_liver_rep1]".parse().unwrap();
    let task_hash = core_types::Digest::of_blob(b"a reclaimed task");
    let attempt = core_types::ids::AttemptId::new();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let log = engine::eventlog::EventLog::connect(db).await.unwrap();
        let mut events = vec![
            Event::RunStarted {
                plan_hash: core_types::Digest::of_blob(b"a reclaimed plan"),
                engine_version: "fixture".into(),
                executor: "process".into(),
                bindings: Default::default(),
                reuse: None,
                pipeline: None,
                samplesheets: Default::default(),
                started_by: None,
                approved_by: None,
                pipeline_version: None,
                results: Default::default(),
                settings: Default::default(),
                left_out: Default::default(),
            },
            Event::TaskReady {
                step: step.clone(),
                task_hash,
            },
            Event::TaskStarted {
                step: step.clone(),
                task_hash,
                attempt,
            },
        ];
        for (i, minutes) in [52u64, 17, 3].into_iter().enumerate() {
            events.push(Event::TaskHandedBack {
                step: step.clone(),
                task_hash,
                attempt,
                worker: format!("worker-{}", i + 1),
                notice: Some(ReclaimNotice {
                    cloud: Cloud::Aws,
                    action: "terminate".into(),
                    time: format!("2026-11-12T1{i}:02:00Z"),
                }),
                usage: Some(core_types::usage::Usage {
                    requested: Default::default(),
                    wall_ms: minutes * 60_000,
                    cpu_usec: None,
                    memory_peak_bytes: None,
                    memory_in_use_peak_bytes: None,
                    scratch_peak_bytes: None,
                    complete: false,
                    machine: None,
                }),
                fault: None,
            });
        }
        events.push(Event::TaskFailed {
            step: step.clone(),
            task_hash,
            attempt: Some(attempt),
            reason: FailureReason::MachineReclaimed { times: 3 },
        });
        events.push(Event::RunFinished {
            status: RunStatus::Failed,
            reason: Some(RunFailure::Steps { failed: vec![step] }),
        });
        for e in events {
            log.append(run, e).await.unwrap();
        }
    });
    run.to_string()
}

/// Runs from before all the others, written straight into the history: 50,
/// a whole page of the runs list, of which only the oldest failed.
fn old_runs(db: &str) -> String {
    use core_types::event::{Event, RunStatus};
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let log = engine::eventlog::EventLog::connect(db).await.unwrap();
        let mut oldest = None;
        for _ in 0..50 {
            let run = core_types::ids::RunId::new();
            let oldest = *oldest.get_or_insert(run);
            for e in [
                Event::RunStarted {
                    plan_hash: core_types::Digest::of_blob(b"an old plan"),
                    engine_version: "fixture".into(),
                    executor: "process".into(),
                    bindings: Default::default(),
                    reuse: None,
                    pipeline: None,
                    samplesheets: Default::default(),
                    started_by: None,
                    approved_by: None,
                    pipeline_version: None,
                    results: Default::default(),
                    settings: Default::default(),
                    left_out: Default::default(),
                },
                Event::RunFinished {
                    status: if run == oldest {
                        RunStatus::Failed
                    } else {
                        RunStatus::Succeeded
                    },
                    reason: None,
                },
            ] {
                log.append(run, e).await.unwrap();
            }
        }
        oldest.unwrap().to_string()
    })
}

#[test]
#[ignore = "the browser tests' server; run by ui/playwright.config.ts"]
fn serve_the_ui_fixture() {
    let port = std::env::var("UI_TEST_PORT").unwrap_or_else(|_| "4319".into());
    let root = std::env::temp_dir().join(format!("elrio-ui-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&root).unwrap();
    let db = testkit::fresh_db();
    let store = root.join("store");
    let elrio = PathBuf::from(env!("CARGO_BIN_EXE_elrio"));
    let path = format!("{}:/bin:/usr/bin", testkit::toytool_path_var());
    let run_with = |dir: &Path, extra: &[&str]| -> String {
        let out = Command::new(&elrio)
            .args([
                "--store",
                store.to_str().unwrap(),
                "--db",
                &db,
                "--json",
                "run",
                "spec.json",
            ])
            .args(extra)
            .current_dir(dir)
            .env("PATH", &path)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
            panic!(
                "{}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        report["run_id"].as_str().unwrap().to_owned()
    };
    let run = |dir: &Path| run_with(dir, &[]);
    // Every run is of a pipeline in the catalogue (ARCHITECTURE.md §18):
    // the toy and fan-out specs name theirs, so add them before running
    // those specs directly, as drafts. Versions of fanout come later.
    for name in ["toy", "fanout"] {
        let out = Command::new(&elrio)
            .args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(["pipelines", "new", name])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "adding {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Finished before the tests start, oldest first.
    let oldest = old_runs(&db);
    let big = pipeline(
        &root,
        "big",
        "toy",
        repeat("toytool spew stdout 67108864 && toytool repeat in/words.txt 2 {outputs.out}"),
    );
    let failed = pipeline(&root, "failed", "toy", |spec| {
        spec["steps"]["count"]["command"] = json!({
            "script": "toytool say stderr counting words && toytool say stderr could not read the counts && toytool fail 3"
        });
    });
    let fanout = pipeline(&root, "fanout", "fanout", |_| {});
    let ok = pipeline(
        &root,
        "ok",
        "toy",
        repeat(
            "toytool say stdout hello && toytool say stderr warn && toytool repeat in/words.txt 2 {outputs.out}",
        ),
    );
    let ok_run = run(&ok);
    // At real size: 96 samples, all succeeding, and with 3 failing, run by
    // name from the catalogue as real runs are.
    let wide_ok = wide_pipeline(&root, "wide-ok", &[]);
    let wide_failed = wide_pipeline(&root, "wide-failed", &[5, 41, 77]);
    let out = Command::new(&elrio)
        .args(["--store", store.to_str().unwrap(), "--db", &db])
        .args(["pipelines", "add", "wide"])
        .arg(&wide_ok)
        .args(["--version", "1.0"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "adding wide: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `elrio run <name>`: the catalogue's version, with its own samplesheet
    // or the one given.
    let run_named = |args: &[&str]| -> String {
        let out = Command::new(&elrio)
            .args([
                "--store",
                store.to_str().unwrap(),
                "--db",
                &db,
                "--json",
                "run",
            ])
            .args(args)
            .current_dir(&root)
            .env("PATH", &path)
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("run {args:?}: {}", String::from_utf8_lossy(&out.stderr)));
        report["run_id"].as_str().unwrap().to_owned()
    };
    let plots = plots_pipeline(&root);
    let out = Command::new(&elrio)
        .args(["--store", store.to_str().unwrap(), "--db", &db])
        .args(["pipelines", "add", "plots"])
        .arg(&plots)
        .args(["--version", "1.0"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "adding plots: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let samplesheet = wide_failed.join("samples.csv");
    let wide_runs = [
        run_named(&["wide"]),
        run_named(&["wide", "--samplesheet", samplesheet.to_str().unwrap()]),
    ];
    // One run in analysis 1, in its own project, with a title
    // (ARCHITECTURE.md §18).
    for args in [
        &["projects", "add", "Tumour atlas", "--key", "ATLAS"][..],
        &[
            "analyses",
            "add",
            "Batch 3 quantification",
            "--project",
            "ATLAS",
        ][..],
    ] {
        let out = Command::new(&elrio)
            .args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let runs = json!({
        "oldest": oldest,
        "lost": lost_run(&db),
        "interrupted": interrupted_run(&db),
        "reclaimed": reclaimed_run(&db),
        "big": run(&big),
        "failed": run(&failed),
        "fanout": run_with(&fanout, &["--analysis", "1", "--title", "Batch 3"]),
        "wide_ok": wide_runs[0],
        "wide_failed": wide_runs[1],
        "reused": run_with(&ok, &["--reuse-from", &ok_run]),
        "ok": ok_run,
        "plots": run_named(&["plots"]),
    });
    // Each run's number, where it has one.
    let out = Command::new(&elrio)
        .args(["--store", store.to_str().unwrap(), "--db", &db])
        .args(["--json", "runs", "--limit", "200"])
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let mut numbers = serde_json::Map::new();
    for (name, id) in runs.as_object().unwrap() {
        if let Some(n) = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["run_id"] == *id)
            .and_then(|r| r["number"].as_str())
        {
            numbers.insert(name.clone(), json!(n));
        }
    }
    // Started by the tests: a step that prints a line a second for 20 s,
    // and holds 40 MiB of the 100 MB it asks for.
    let slow = pipeline(&root, "slow", "toy", |spec| {
        let lines: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
        spec["steps"]["repeat"]["command"] = json!({ "script": format!(
            "toytool use --memory-mb 40 --hold-ms 20000 \"$TMPDIR/use.out\" & toytool say --every-ms 1000 stdout {} && wait && toytool repeat in/words.txt 2 {{outputs.out}}",
            lines.join(" ")
        ) });
        spec["steps"]["repeat"]["params"] = json!({});
        spec["steps"]["repeat"]["resources"] = json!({ "cpus": 1, "memory_mb": 100 });
    });
    // Started by the tests that need a step running, then finished: it
    // holds 40 MiB of the 100 MB it asks for until the test opens its gate
    // (`startRun` in ui/tests/fixture.ts gives each run a gate of its own).
    let gates = root.join("gates");
    std::fs::create_dir_all(&gates).unwrap();
    let held = pipeline(&root, "held", "toy", |spec| {
        let gate = gates.join("gate");
        spec["steps"]["repeat"]["command"] = json!({ "script": format!(
            "toytool use --memory-mb 40 --hold-until {} \"$TMPDIR/use.out\" && toytool repeat in/words.txt 2 {{outputs.out}}",
            gate.display()
        ) });
        spec["steps"]["repeat"]["params"] = json!({});
        spec["steps"]["repeat"]["resources"] = json!({ "cpus": 1, "memory_mb": 100 });
    });

    // Held too. Then `list` makes a table of two parts, and `each` runs for
    // each of them.
    let parts = pipeline(&root, "parts", "toy", |spec| {
        let gate = gates.join("gate");
        spec["pipeline"] = json!("parts");
        spec["steps"]["repeat"]["command"] = json!({ "script": format!(
            "toytool use --memory-mb 1 --hold-until {} \"$TMPDIR/use.out\" && toytool repeat in/words.txt 2 {{outputs.out}}",
            gate.display()
        ) });
        spec["steps"]["repeat"]["params"] = json!({});
        spec["steps"] = json!({
            "repeat": spec["steps"]["repeat"],
            "list": {
                "env": { "process": {} },
                "command": { "script": "printf 'part\\np1\\np2\\n' > {outputs.parts}" },
                "inputs": { "text": { "from": "steps.repeat.outputs.out" } },
                "outputs": { "parts": { "path": "parts.csv", "table": { "key": "part", "max_rows": 50 } } }
            },
            "each": {
                "for_each": "steps.list.outputs.parts",
                "env": { "process": {} },
                "command": { "script": "echo {params.part} > {outputs.out}" },
                "params": { "part": "{row.part}" },
                "outputs": { "out": { "path": "out.txt" } }
            }
        });
    });
    std::fs::copy(parts.join("spec.json"), parts.join("pipeline.json")).unwrap();

    // The catalogue: the fan-out pipeline, and one with a decision gate.
    let catalogue = root.join("catalogue");
    copy_dir(
        &repo().join("tests/fixtures/fanout"),
        &catalogue.join("fanout"),
    );
    // Its table can be built from a folder of FASTQ files.
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(catalogue.join("fanout/spec.json")).unwrap())
            .unwrap();
    spec["tables"]["samples"]["from_folder"] = json!("fastq");
    std::fs::write(
        catalogue.join("fanout/pipeline.json"),
        serde_json::to_vec_pretty(&spec).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(catalogue.join("fanout/spec.json")).unwrap();
    std::fs::create_dir_all(catalogue.join("gated")).unwrap();
    let step = |inputs: Value| {
        json!({
            "env": { "process": {} },
            "command": { "argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"] },
            "inputs": inputs,
            "outputs": { "out": { "path": "out.txt" } }
        })
    };
    let mut big = step(json!({ "src": { "from": "inputs.data" } }));
    big["when"] = json!({ "decision": "choose", "equals": "upper" });
    let mut choose = step(json!({ "src": { "from": "inputs.data" } }));
    choose["kind"] = json!("decision");
    std::fs::write(
        catalogue.join("gated/pipeline.json"),
        serde_json::to_vec_pretty(&json!({
            "scheme": 1,
            "description": "Counts a text, if it is written in capitals.",
            "inputs": { "data": { "description": "The text to count." } },
            "steps": { "choose": choose, "big": big }
        }))
        .unwrap(),
    )
    .unwrap();
    // shout 1.0: settings of each type, and an optional input (§4.6).
    std::fs::create_dir_all(catalogue.join("shout")).unwrap();
    std::fs::write(
        catalogue.join("shout/pipeline.json"),
        serde_json::to_vec_pretty(&json!({
            "scheme": 1,
            "description": "Repeats a text, in capitals if you like.",
            "inputs": {
                "words": { "path": "words.txt" },
                "note": { "optional": true, "description": "What to add at the end." }
            },
            "settings": {
                "loud": { "type": "yes_no", "default": true, "description": "Use capitals." },
                "times": { "type": "number", "default": 1, "min": 1, "max": 9 },
                "style": { "type": "choice", "choices": ["plain", "fancy"], "default": "plain" },
                "group": { "type": "text", "description": "Who it is for." },
                "extra": { "type": "options", "default": "" }
            },
            "steps": {
                "upper": {
                    "env": { "process": {} },
                    "when": { "setting": "loud", "equals": true },
                    "command": { "argv": ["toytool", "case", "upper", "{inputs.w}", "{outputs.out}"] },
                    "inputs": { "w": { "from": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                },
                "repeat": {
                    "env": { "process": {} },
                    "command": { "script": "toytool repeat {inputs.w} {settings.times} {outputs.out}; echo {settings.style} {settings.group} {settings.extra} >> {outputs.out}" },
                    "inputs": { "w": { "from": "steps.upper.outputs.out", "otherwise": "inputs.words" } },
                    "outputs": { "out": { "path": "out.txt" } }
                },
                "signed": {
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "concat", "{outputs.out}", "{inputs.r}", "{inputs.note}"] },
                    "inputs": { "r": { "from": "steps.repeat.outputs.out" }, "note": { "from": "inputs.note" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(catalogue.join("shout/words.txt"), "hello\n").unwrap();
    // fanout 2.0: the same pipeline, without the folder helper, and with a
    // report that takes the whole samplesheet.
    copy_dir(
        &repo().join("tests/fixtures/fanout"),
        &catalogue.join("fanout-csv"),
    );
    std::fs::rename(
        catalogue.join("fanout-csv/spec.json"),
        catalogue.join("fanout-csv/pipeline.json"),
    )
    .unwrap();
    let file = catalogue.join("fanout-csv/pipeline.json");
    let mut spec: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    spec["steps"]["report"]["inputs"]["sheet"] = json!({ "from": "tables.samples" });
    std::fs::write(&file, serde_json::to_vec_pretty(&spec).unwrap()).unwrap();
    // count 1.0: a step whose image is built from a pixi lock, not built
    // yet (ARCHITECTURE.md §6.7).
    copy_dir(
        &repo().join("tests/fixtures/pixi"),
        &catalogue.join("count"),
    );
    std::fs::rename(
        catalogue.join("count/spec.json"),
        catalogue.join("count/pipeline.json"),
    )
    .unwrap();
    for (name, folder, version, extra) in [
        ("parts", "../parts", "1.0", None),
        ("fanout", "fanout", "1.0", None),
        ("fanout", "fanout-csv", "2.0", None),
        ("gated", "gated", "1.0", None),
        ("shout", "shout", "1.0", None),
        ("count", "count", "1.0", Some("--no-build")),
    ] {
        let out = Command::new(&elrio)
            .args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(["pipelines", "add", name])
            .arg(catalogue.join(folder))
            .args(["--version", version])
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "adding {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // A git repository the server with logins may add versions from: the
    // `gated` pipeline in its folder `greeting/`, tagged `greeting-v1`.
    let git_repo = root.join("git");
    copy_dir(&catalogue.join("gated"), &git_repo.join("greeting"));
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &["commit", "-q", "-m", "greeting"],
        &["tag", "-a", "greeting-v1", "-m", "greeting 1"],
    ] {
        let out = Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(&git_repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let git_source = format!("{}//greeting@greeting-v1", git_repo.display());

    let s3 = s3_batches(&repo().join("tests/fixtures/fanout"), "elrio-test");
    let team_s3 = s3_batches(&repo().join("tests/fixtures/fanout"), TEAM_BUCKET);
    let no_launch_port = port.parse::<u16>().unwrap() + 1;
    // A third server with logins (ARCHITECTURE.md §19), through the
    // stand-in sign-in service, and three people to log in as.
    let logins_port = port.parse::<u16>().unwrap() + 2;
    let sign_in = testkit::sign_in::start_on_thread(port.parse::<u16>().unwrap() + 3);
    for (email, name, role) in [
        ("priya@example.com", "Priya Shah", "admin"),
        ("sam@example.com", "Sam Okafor", "launch"),
        ("lee@example.com", "Lee Park", "member"),
    ] {
        let out = Command::new(&elrio)
            .args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(["accounts", "add", email, "--name", name, "--role", role])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "adding {email}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // Sam and Lee are members of ATLAS, so the tests that log in as them
    // see its runs; the project-membership tests use projects of their own.
    for email in ["sam@example.com", "lee@example.com"] {
        let out = Command::new(&elrio)
            .args(["--store", store.to_str().unwrap(), "--db", &db])
            .args(["projects", "members", "ATLAS", "add", email])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "making {email} a member: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let fixture = json!({
        "url": format!("http://127.0.0.1:{port}"),
        "url_no_launch": format!("http://127.0.0.1:{no_launch_port}"),
        "url_logins": format!("http://127.0.0.1:{logins_port}"),
        "s3": s3,
        "team_s3": team_s3,
        "git_source": git_source,
        "db": db,
        "store": store,
        "elrio": elrio,
        "path": path,
        "pipelines": { "big": big, "failed": failed, "fanout": fanout, "held": held, "ok": ok, "parts": parts, "slow": slow },
        "gates": gates,
        "runs": runs,
        "numbers": numbers,
        "builds": builds(&db, &store),
        "launch_whose_build_failed": launch_whose_build_failed(&db, {
            let out = Command::new(&elrio)
                .args(["--store", store.to_str().unwrap(), "--db", &db])
                .args(["plan", "spec.json", "--out", "waited.lock.json"])
                .current_dir(&ok)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            serde_json::from_slice(&std::fs::read(ok.join("waited.lock.json")).unwrap()).unwrap()
        }),
    });
    let out = repo().join("ui/test-results");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(
        out.join("fixture.json"),
        serde_json::to_vec_pretty(&fixture).unwrap(),
    )
    .unwrap();

    let serve = |port: String, launch: bool| {
        let mut c = Command::new(&elrio);
        c.args([
            "--store",
            store.to_str().unwrap(),
            "--db",
            &db,
            "serve",
            "--listen",
            &format!("127.0.0.1:{port}"),
            "--ui",
            repo().join("ui/dist").to_str().unwrap(),
        ])
        .env("PATH", &path)
        .envs(s3_env());
        if launch {
            // The toy pipelines' steps run without a container.
            c.args(["--allow-launch", "--allow-process-steps"]);
        }
        c
    };
    let mut no_launch = serve(no_launch_port.to_string(), false).spawn().unwrap();
    let mut logins = serve(logins_port.to_string(), true)
        .args(["--sign-in", &sign_in.issuer])
        .args(["--sign-in-client", testkit::sign_in::CLIENT_ID])
        .args(["--address", &format!("http://127.0.0.1:{logins_port}")])
        .arg("--allow-catalogue")
        .args(["--data-buckets", TEAM_BUCKET])
        .env("ELRIO_SIGN_IN_SECRET", testkit::sign_in::CLIENT_SECRET)
        .spawn()
        .unwrap();
    let status = serve(port, true).status().unwrap();
    for child in [&mut no_launch, &mut logins] {
        let _ = child.kill();
        let _ = child.wait();
    }
    eprintln!("elrio serve ended: {status}");
}
