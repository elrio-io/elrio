//! Launch inputs: locations given when a run starts (ARCHITECTURE.md §17).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use core_types::event::Event;
use core_types::exec::{NoImages, NoRemote, RemoteObject, RemoteSources};
use core_types::plan::{Lockfile, SourcePin};
use core_types::spec::Spec;
use engine::resolve::{Launch, ResolveError, ResolveOptions, resolve, resolve_launch};
use serde_json::{Value, json};

fn toy_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy")
}

/// A spec whose `words` input and `samples` samplesheet are left to the
/// launch, and whose `extra` input has its own location.
fn launch_spec() -> Value {
    json!({
        "scheme": 1,
        "inputs": { "words": {}, "extra": { "path": "extra.txt" } },
        "tables": { "samples": { "key": "sample", "files": ["text"] } },
        "steps": {
            "count": {
                "for_each": "samples",
                "env": { "process": {} },
                "command": { "script": "toytool concat {outputs.out} {inputs.words} {inputs.extra} {inputs.src}" },
                "inputs": {
                    "src": { "from": "row.text" },
                    "words": { "from": "inputs.words" },
                    "extra": { "from": "inputs.extra" }
                },
                "outputs": { "out": { "path": "count.txt" } }
            }
        }
    })
}

/// Writes the spec's own files and a launch folder holding the launch's.
fn write_files(dir: &Path) {
    std::fs::create_dir_all(dir.join("pipeline")).unwrap();
    std::fs::create_dir_all(dir.join("batch/reads")).unwrap();
    std::fs::write(dir.join("pipeline/extra.txt"), "extra\n").unwrap();
    std::fs::write(dir.join("pipeline/other.txt"), "other\n").unwrap();
    std::fs::write(dir.join("batch/words.txt"), "alpha beta\n").unwrap();
    std::fs::write(dir.join("batch/reads/a.txt"), "a\n").unwrap();
    std::fs::write(dir.join("batch/reads/b.txt"), "b\n").unwrap();
    std::fs::write(
        dir.join("batch/samples.csv"),
        "sample,text\nA,reads/a.txt\nB,reads/b.txt\n",
    )
    .unwrap();
}

fn launch(base: &Path, inputs: &[(&str, &str)], tables: &[(&str, &str)]) -> Launch {
    let map = |kv: &[(&str, &str)]| -> BTreeMap<_, _> {
        kv.iter()
            .map(|(k, v)| (k.parse().unwrap(), (*v).to_owned()))
            .collect()
    };
    Launch {
        inputs: map(inputs),
        tables: map(tables),
        base: base.to_owned(),
        ..Launch::default()
    }
}

fn resolve_with(
    spec: &Value,
    spec_dir: &Path,
    launch: &Launch,
    remote: &dyn RemoteSources,
) -> Result<Lockfile, ResolveError> {
    let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
    resolve_launch(
        &spec,
        ResolveOptions {
            spec_dir,
            images: &NoImages,
            normalisers: &[],
            remote,
        },
        launch,
    )
}

/// Fails the test if any S3 lookup is made.
#[derive(Debug)]
struct NoLookups;

impl RemoteSources for NoLookups {
    fn head(&self, url: &str) -> Result<RemoteObject, String> {
        panic!("looked up {url} before the launch was checked")
    }
}

#[test]
fn existing_specs_plan_the_same() {
    // The toy spec gives every location: it still reads, writes and plans
    // exactly as before launch inputs existed.
    let text = std::fs::read_to_string(toy_dir().join("spec.json")).unwrap();
    let spec: Spec = serde_json::from_str(&text).unwrap();
    let original: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        serde_json::to_value(&spec).unwrap()["inputs"],
        original["inputs"]
    );

    let toy = toy_dir();
    let opts = || ResolveOptions {
        spec_dir: &toy,
        images: &NoImages,
        normalisers: &[],
        remote: &NoRemote,
    };
    let plain = resolve(&spec, opts()).unwrap();
    let golden = std::fs::read_to_string(toy_dir().join("plan_hash.txt")).unwrap();
    assert_eq!(plain.plan_hash.to_string(), golden.trim());
    let launched = resolve_launch(&spec, opts(), &Launch::default()).unwrap();
    assert_eq!(launched.plan_hash, plain.plan_hash);
    // The spec names its pipeline, which is not part of the plan.
    assert_eq!(launched.pipeline, Some("toy".parse().unwrap()));

    let fanout = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fanout");
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(fanout.join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: &fanout,
            ..opts()
        },
    )
    .unwrap();
    let golden = std::fs::read_to_string(fanout.join("plan_hash.txt")).unwrap();
    assert_eq!(lock.plan_hash.to_string(), golden.trim());
}

#[test]
fn a_missing_launch_input_is_refused_before_any_file_is_looked_at() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let mut spec = launch_spec();
    // An S3 input that must not be looked up when the launch is incomplete.
    spec["inputs"]["extra"]["path"] = json!("s3://bucket/extra.txt");
    let l = launch(tmp.path(), &[], &[("samples", "batch/samples.csv")]);
    let err = resolve_with(&spec, &tmp.path().join("pipeline"), &l, &NoLookups).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, ResolveError::Launch { .. }), "{msg}");
    assert!(msg.contains("words must be given"), "{msg}");
    assert!(msg.contains("extra"), "lists every input: {msg}");
}

#[test]
fn an_input_the_pipeline_does_not_have_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt"), ("wrods", "batch/words.txt")],
        &[("samples", "batch/samples.csv"), ("sample", "x.csv")],
    );
    let err =
        resolve_with(&launch_spec(), &tmp.path().join("pipeline"), &l, &NoLookups).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("no input wrods"), "{msg}");
    assert!(msg.contains("no samplesheet sample"), "{msg}");
    assert!(msg.contains("words") && msg.contains("extra"), "{msg}");
}

#[test]
fn a_launch_input_replaces_the_specs_own_location() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let spec_dir = tmp.path().join("pipeline");
    let own = resolve_with(
        &launch_spec(),
        &spec_dir,
        &launch(
            tmp.path(),
            &[("words", "batch/words.txt")],
            &[("samples", "batch/samples.csv")],
        ),
        &NoRemote,
    )
    .unwrap();
    let replaced = resolve_with(
        &launch_spec(),
        &spec_dir,
        &launch(
            tmp.path(),
            &[
                ("words", "batch/words.txt"),
                ("extra", "pipeline/other.txt"),
            ],
            &[("samples", "batch/samples.csv")],
        ),
        &NoRemote,
    )
    .unwrap();
    let extra = "extra".parse().unwrap();
    assert!(own.bindings[&extra].ends_with("pipeline/extra.txt"));
    assert!(replaced.bindings[&extra].ends_with("pipeline/other.txt"));
    assert_ne!(own.plan.sources[&extra], replaced.plan.sources[&extra]);
}

#[test]
fn the_same_files_at_another_location_make_the_same_plan() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("elsewhere/b");
    write_files(&a);
    write_files(&b);
    let lock_at = |root: &Path, cwd: &Path, prefix: &str| {
        resolve_with(
            &launch_spec(),
            &root.join("pipeline"),
            &launch(
                cwd,
                &[("words", &format!("{prefix}batch/words.txt"))],
                &[("samples", &format!("{prefix}batch/samples.csv"))],
            ),
            &NoRemote,
        )
        .unwrap()
    };
    let la = lock_at(&a, &a, "");
    // Launched from another folder, with the paths written differently.
    let lb = lock_at(&b, tmp.path(), "elsewhere/b/");
    assert_eq!(la.plan_hash, lb.plan_hash);
    assert_ne!(la.bindings, lb.bindings);
    // Relative launch locations are taken from where the launch was made,
    // and the samplesheet's files from beside the samplesheet.
    let sheets = &la.samplesheets[&"samples".parse().unwrap()];
    assert_eq!(
        Path::new(sheets),
        std::fs::canonicalize(a.join("batch/samples.csv")).unwrap()
    );
}

/// `launch_spec`, with a step that takes the whole samplesheet.
fn whole_sheet_spec() -> Value {
    let mut spec = launch_spec();
    spec["steps"]["compare"] = json!({
        "env": { "process": {} },
        "command": { "script": "toytool concat {outputs.out} {inputs.sheet}" },
        "inputs": { "sheet": { "from": "tables.samples" } },
        "outputs": { "out": { "path": "out.txt" } }
    });
    spec
}

#[test]
fn a_step_that_takes_a_table_gets_the_samplesheet_as_it_was_given() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    // A comment column, stray spaces and Windows line endings are kept.
    let bytes = b"sample, text,note\r\nA,reads/a.txt,x y\r\nB,reads/b.txt,\r\n";
    std::fs::write(tmp.path().join("batch/samples.csv"), bytes).unwrap();
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt")],
        &[("samples", "batch/samples.csv")],
    );
    let lock =
        |spec: &Value| resolve_with(spec, &tmp.path().join("pipeline"), &l, &NoRemote).unwrap();
    let with = lock(&whole_sheet_spec());
    let id = "tables/samples".parse().unwrap();
    assert_eq!(
        with.plan.sources[&id],
        SourcePin::Content {
            digest: core_types::Digest::from(blake3::hash(bytes)),
            size: bytes.len() as u64
        }
    );
    assert!(with.bindings[&id].ends_with("batch/samples.csv"));
    let input = &with.plan.steps[&"compare".parse().unwrap()].inputs[&"sheet".parse().unwrap()];
    assert!(!input.list);
    assert_eq!(input.items[0].from.to_string(), "inputs.tables/samples");
    assert_eq!(input.items[0].stage_as.to_string(), "sheet");
    // A plan in which no step takes it does not list it, so the plans of
    // older pipelines stay as they were.
    assert!(!lock(&launch_spec()).plan.sources.contains_key(&id));
}

#[test]
fn a_table_that_only_a_variant_takes_is_part_of_the_plan() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let mut spec = launch_spec();
    spec["steps"]["count"]["variants"] = json!({
        "by": "row.sample",
        "cases": {
            "A": { "inputs": { "sheet": { "from": "tables.samples" } } },
            "B": {}
        }
    });
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt")],
        &[("samples", "batch/samples.csv")],
    );
    let lock = resolve_with(&spec, &tmp.path().join("pipeline"), &l, &NoRemote).unwrap();
    let step = &lock.plan.steps[&"count[A]".parse().unwrap()];
    let from = &step.inputs[&"sheet".parse().unwrap()].items[0].from;
    assert_eq!(from.to_string(), "inputs.tables/samples");
    let id = "tables/samples".parse().unwrap();
    assert!(lock.plan.sources.contains_key(&id) && lock.bindings.contains_key(&id));
}

#[test]
fn a_table_and_an_input_may_have_the_same_name() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let mut spec = whole_sheet_spec();
    spec["inputs"]["samples"] = json!({ "path": "extra.txt" });
    spec["steps"]["compare"]["inputs"]["other"] = json!({ "from": "inputs.samples" });
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt")],
        &[("samples", "batch/samples.csv")],
    );
    let lock = resolve_with(&spec, &tmp.path().join("pipeline"), &l, &NoRemote).unwrap();
    let bound = |id: &str| &lock.bindings[&id.parse().unwrap()];
    assert!(bound("samples").ends_with("pipeline/extra.txt"));
    assert!(bound("tables/samples").ends_with("batch/samples.csv"));
}

#[test]
fn a_whole_table_cannot_be_filtered_and_must_exist() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt")],
        &[("samples", "batch/samples.csv")],
    );
    let refused = |input: Value| {
        let mut spec = whole_sheet_spec();
        spec["steps"]["compare"]["inputs"]["sheet"] = input;
        resolve_with(&spec, &tmp.path().join("pipeline"), &l, &NoRemote)
            .unwrap_err()
            .to_string()
    };
    // Left alone, `where` would do nothing, and the script would read rows
    // that its author thought were gone.
    for input in [
        json!({ "from": "tables.samples", "where": { "sample": "A" } }),
        json!({ "from": "tables.samples", "match": ["sample"] }),
    ] {
        let m = refused(input);
        assert!(m.contains("gives the whole table"), "{m}");
    }
    let m = refused(json!({ "from": "tables.smaples" }));
    assert!(m.contains("tables.smaples"), "{m}");
}

/// A pipeline that lists its own samplesheet twice: as the table, and as the
/// input `groups` of the step that compares.
fn sheet_listed_twice(dir: &Path) -> Value {
    write_files(dir);
    std::fs::copy(
        dir.join("batch/samples.csv"),
        dir.join("pipeline/samples.csv"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("pipeline/reads")).unwrap();
    for f in ["a.txt", "b.txt"] {
        let reads = dir.join("batch/reads").join(f);
        std::fs::copy(reads, dir.join("pipeline/reads").join(f)).unwrap();
    }
    std::fs::write(
        dir.join("batch/new.csv"),
        "sample,text\nA,reads/b.txt\nB,reads/a.txt\n",
    )
    .unwrap();
    let mut spec = whole_sheet_spec();
    spec["tables"]["samples"]["path"] = json!("samples.csv");
    spec["inputs"]["groups"] = json!({ "path": "./samples.csv" });
    spec["steps"]["compare"]["inputs"]["sheet"]["from"] = json!("inputs.groups");
    spec
}

#[test]
fn a_second_copy_of_the_samplesheet_that_would_stay_old_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = sheet_listed_twice(tmp.path());
    let start = |spec: &Value, inputs: &[(&str, &str)], tables: &[(&str, &str)]| {
        let inputs = [&[("words", "batch/words.txt")], inputs].concat();
        let l = launch(tmp.path(), &inputs, tables);
        resolve_with(spec, &tmp.path().join("pipeline"), &l, &NoRemote).map_err(|e| e.to_string())
    };
    let new = "batch/new.csv";
    for m in [
        start(&spec, &[], &[("samples", new)]).unwrap_err(),
        start(&spec, &[("groups", new)], &[]).unwrap_err(),
    ] {
        assert!(m.contains("input groups is the same file"), "{m}");
        assert!(m.contains("tables.samples"), "says what to do: {m}");
    }
    // Neither is old: nothing was replaced, both were, or by the same rows.
    start(&spec, &[], &[]).unwrap();
    start(&spec, &[("groups", new)], &[("samples", new)]).unwrap();
    start(&spec, &[], &[("samples", "batch/samples.csv")]).unwrap();
    // Nor does it matter for an input that no step reads, or another file.
    let mut unread = spec.clone();
    unread["steps"]["compare"]["inputs"]["sheet"]["from"] = json!("tables.samples");
    start(&unread, &[], &[("samples", new)]).unwrap();
    let mut other = spec.clone();
    other["inputs"]["groups"]["path"] = json!("other.txt");
    start(&other, &[], &[("samples", new)]).unwrap();
}

/// One samplesheet in S3, replaced after it has been read `reads` times.
#[derive(Debug)]
struct ReplacedSheet {
    replace_after: usize,
    reads: std::sync::atomic::AtomicUsize,
}

impl ReplacedSheet {
    fn after(replace_after: usize) -> Self {
        Self {
            replace_after,
            reads: 0.into(),
        }
    }

    fn now(&self) -> (&'static str, Vec<u8>) {
        if self.reads.load(std::sync::atomic::Ordering::SeqCst) < self.replace_after {
            ("old", b"sample,text\nA,s3://lab/a.txt\n".to_vec())
        } else {
            ("new", b"sample,text\nB,s3://lab/a.txt\n".to_vec())
        }
    }
}

impl RemoteSources for ReplacedSheet {
    fn head(&self, _: &str) -> Result<RemoteObject, String> {
        let (etag, bytes) = self.now();
        Ok(RemoteObject {
            etag: etag.into(),
            size: bytes.len() as u64,
            version: None,
        })
    }

    fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
        let (_, bytes) = self.now();
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(bytes)
    }
}

#[test]
fn a_samplesheet_replaced_in_s3_while_it_is_read_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let l = launch(
        tmp.path(),
        &[("words", "batch/words.txt")],
        &[("samples", "s3://lab/samples.csv")],
    );
    let resolved = |s3: &ReplacedSheet| {
        resolve_with(&whole_sheet_spec(), &tmp.path().join("pipeline"), &l, s3)
    };
    let lock = resolved(&ReplacedSheet::after(2)).unwrap();
    let id = "tables/samples".parse().unwrap();
    assert_eq!(lock.bindings[&id], "s3://lab/samples.csv");
    assert!(matches!(&lock.plan.sources[&id], SourcePin::Remote { etag, .. } if etag == "old"));
    // The steps were planned from the old rows, so a step must not be given
    // the new ones.
    let m = resolved(&ReplacedSheet::after(1)).unwrap_err().to_string();
    assert!(m.contains("changed while elrio was reading it"), "{m}");
}

#[test]
fn a_history_from_before_launches_still_reads() {
    let old = json!({
        "type": "run_started",
        "plan_hash": "0".repeat(64),
        "engine_version": "0.1.0",
        "executor": "local",
        "bindings": { "words": "/data/words.txt" }
    });
    let e: Event = serde_json::from_value(old.clone()).unwrap();
    let Event::RunStarted {
        pipeline,
        samplesheets,
        ..
    } = &e
    else {
        panic!("{e:?}")
    };
    assert_eq!(*pipeline, None);
    assert!(samplesheets.is_empty());
    // Written back without the new fields, as before.
    assert_eq!(serde_json::to_value(&e).unwrap(), old);

    // An older lockfile reads too.
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(toy_dir().join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: &toy_dir(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .unwrap();
    // One written before plans named their pipeline.
    let mut lock = lock;
    lock.pipeline = None;
    let mut v = serde_json::to_value(&lock).unwrap();
    assert!(v.get("pipeline").is_none() && v.get("samplesheets").is_none());
    v.as_object_mut().unwrap().remove("samplesheets");
    let back: Lockfile = serde_json::from_value(v).unwrap();
    assert_eq!(back.plan_hash, lock.plan_hash);
}

/// Pins every image to one made-up digest, so container pipelines plan
/// without a container runtime.
#[derive(Debug)]
struct FakeImages;

impl core_types::exec::ImageResolver for FakeImages {
    fn resolve(
        &self,
        _image: &str,
    ) -> Result<core_types::exec::PinnedImage, core_types::exec::ImageResolveError> {
        Ok(core_types::exec::PinnedImage {
            digest: format!("sha256:{}", "1".repeat(64)),
            platform: "linux/amd64".into(),
            pull_ref: None,
        })
    }
}

/// Small stand-ins for a reference and two paired-end samples.
fn write_rnaseq_batch(dir: &Path) {
    std::fs::create_dir_all(dir.join("reads")).unwrap();
    std::fs::write(dir.join("genome.fa"), ">1\nACGT\n").unwrap();
    std::fs::write(
        dir.join("genes.gtf"),
        "1\tx\tgene\t1\t4\t.\t+\t.\tgene_id \"g\";\n",
    )
    .unwrap();
    for f in ["S1_1", "S1_2", "S2_1", "S2_2"] {
        std::fs::write(dir.join(format!("reads/{f}.fastq.gz")), f).unwrap();
    }
    std::fs::write(
        dir.join("samplesheet.csv"),
        "sample,fastq_1,fastq_2,strandedness\n\
         S1,reads/S1_1.fastq.gz,reads/S1_2.fastq.gz,reverse\n\
         S2,reads/S2_1.fastq.gz,reads/S2_2.fastq.gz,unstranded\n",
    )
    .unwrap();
}

/// A copy of the RNA-seq pipeline (version 1.0, as it ran on AWS) and its spec.
fn rnaseq() -> (PathBuf, Spec) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/rnaseq");
    let spec = engine::pipelines::load_spec(&dir.join("pipeline.json")).unwrap();
    (dir, spec)
}

fn rnaseq_launch(batch: &Path) -> Launch {
    launch(
        batch,
        &[("genome", "genome.fa"), ("gtf", "genes.gtf")],
        &[("samples", "samplesheet.csv")],
    )
}

#[test]
fn the_rnaseq_pipeline_plans_with_its_launch_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    write_rnaseq_batch(tmp.path());
    let (dir, spec) = rnaseq();
    let lock = resolve_launch(
        &spec,
        ResolveOptions {
            spec_dir: &dir,
            images: &FakeImages,
            normalisers: &engine::determinism::known(),
            remote: &NoLookups,
        },
        &rnaseq_launch(tmp.path()),
    )
    .unwrap();
    let steps: Vec<String> = lock.plan.steps.keys().map(|s| s.to_string()).collect();
    for want in [
        "salmon[S1]",
        "salmon[S2]",
        "trimgalore[S1]",
        "salmon_index",
        "merge_counts",
    ] {
        assert!(steps.contains(&want.to_owned()), "{want} not in {steps:?}");
    }
    // The samplesheet's strandedness chose each sample's library type.
    let table = &lock.plan.tables[&"samples".parse().unwrap()];
    let libtype = |s: &str| table.groups[&s.parse().unwrap()][&"libtype".parse().unwrap()].clone();
    assert_eq!(libtype("S1"), core_types::plan::Cell::Value("ISR".into()));
    assert_eq!(libtype("S2"), core_types::plan::Cell::Value("IU".into()));
}

#[test]
fn the_rnaseq_pipeline_plans_as_its_record_did() {
    // The pipeline is the recorded spec of 2026-10-21 with its reference and
    // samplesheet taken out: given the same files, both make the same plan.
    let tmp = tempfile::tempdir().unwrap();
    write_rnaseq_batch(tmp.path());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let normalisers = engine::determinism::known();

    let (dir, spec) = rnaseq();
    let launched = resolve_launch(
        &spec,
        ResolveOptions {
            spec_dir: &dir,
            images: &FakeImages,
            normalisers: &normalisers,
            remote: &NoLookups,
        },
        &rnaseq_launch(tmp.path()),
    )
    .unwrap();

    let record = root.join("deploy/aws/runs/rnaseq-nfcore");
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(record.join("spec.json")).unwrap()).unwrap();
    let at = |f: &str| json!(tmp.path().join(f).to_str().unwrap());
    spec["inputs"]["genome"]["path"] = at("genome.fa");
    spec["inputs"]["gtf"]["path"] = at("genes.gtf");
    spec["tables"]["samples"]["path"] = at("samplesheet.csv");
    let spec: Spec = serde_json::from_value(spec).unwrap();
    let recorded = resolve(
        &spec,
        ResolveOptions {
            spec_dir: &record,
            images: &FakeImages,
            normalisers: &normalisers,
            remote: &NoLookups,
        },
    )
    .unwrap();
    assert_eq!(launched.plan_hash, recorded.plan_hash);
}

#[test]
fn a_launch_limited_to_s3_names_no_file_on_this_machine() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let pipeline = tmp.path().join("pipeline");
    let mut own_words = launch_spec();
    own_words["inputs"]["words"]["path"] = json!("other.txt");
    let sheet = [("samples", "batch/samples.csv")];
    // As an input; and in a samplesheet, with only the pipeline's own inputs.
    for (spec, l) in [
        (
            launch_spec(),
            launch(tmp.path(), &[("words", "batch/words.txt")], &sheet),
        ),
        (own_words, launch(tmp.path(), &[], &sheet)),
    ] {
        resolve_with(&spec, &pipeline, &l, &NoLookups).unwrap();
        let limited = Launch { s3_only: true, ..l };
        let err = resolve_with(&spec, &pipeline, &limited, &NoLookups).unwrap_err();
        assert!(err.to_string().contains("only s3:// files"), "{err}");
    }
}

/// Resolving is what reads the files, whatever was checked before it.
#[test]
fn a_pipelines_own_samplesheet_names_only_files_in_its_folder_on_a_shared_server() {
    let tmp = tempfile::tempdir().unwrap();
    write_files(tmp.path());
    let pipeline = tmp.path().join("pipeline");
    std::fs::create_dir(pipeline.join("data")).unwrap();
    let mut spec = launch_spec();
    spec["inputs"]["words"]["path"] = json!("other.txt");
    spec["tables"]["samples"]["path"] = json!("data/samples.csv");
    let shared = Launch {
        s3_only: true,
        ..launch(tmp.path(), &[], &[])
    };
    let on_laptop = launch(tmp.path(), &[], &[]);
    let full = tmp.path().join("batch/words.txt").display().to_string();
    for (file, inside) in [
        ("../other.txt", true),
        ("../../batch/words.txt", false),
        (full.as_str(), false),
    ] {
        let sheet = format!("sample,text\nA,{file}\n");
        std::fs::write(pipeline.join("data/samples.csv"), sheet).unwrap();
        resolve_with(&spec, &pipeline, &on_laptop, &NoLookups).unwrap();
        let got = resolve_with(&spec, &pipeline, &shared, &NoLookups);
        match got {
            Ok(_) => assert!(inside, "{file} was read"),
            Err(e) => {
                assert!(!inside, "{file}: {e}");
                assert!(
                    e.to_string().contains("outside the pipeline's folder"),
                    "{e}"
                );
            }
        }
    }
}
