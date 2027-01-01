//! Launching a pipeline by name, with an option per input (ARCHITECTURE.md §17).
//! The toy pipeline `count` is added to each test's catalogue from the
//! fixture's `pipelines/count` folder.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use core_types::event::Event;
use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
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

/// A copy of the toy fixture, with its `pipelines/` folder, and its own
/// database and store.
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.elrio(&[
            "pipelines",
            "add",
            "count",
            "./pipelines/count",
            "--version",
            "1.0",
        ]);
        assert!(out.status.success(), "{}", stderr(&out));
        sb
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// Writes `pipelines/<name>`, naming the pipeline `name`, and adds that
    /// pipeline (with no versions) to the catalogue, so the folder can be
    /// run directly as a draft.
    fn write_pipeline(&self, name: &str, spec: &Value) {
        let mut spec = spec.clone();
        spec["pipeline"] = json!(name);
        let dir = self.path(&format!("pipelines/{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pipeline.json"),
            serde_json::to_vec_pretty(&spec).unwrap(),
        )
        .unwrap();
        let out = self.elrio(&["pipelines", "new", name]);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    fn elrio(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args([
                "--store",
                self.path("store").to_str().unwrap(),
                "--db",
                &self.db,
            ])
            .args(args)
            .current_dir(self.dir.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.elrio(args);
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const LAUNCH: &[&str] = &[
    "run",
    "count",
    "--samplesheet",
    "data/samples.csv",
    "--header",
    "data/words.txt",
];

fn launch_json(sb: &Sandbox, extra: &[&str]) -> Value {
    let mut args = LAUNCH.to_vec();
    args.push("--json");
    args.extend_from_slice(extra);
    sb.json(&args)
}

fn step_names(report: &Value) -> Vec<String> {
    report["steps"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

#[test]
fn a_pipeline_runs_by_name_with_its_inputs_given_at_launch() {
    let sb = Sandbox::new();
    let report = launch_json(&sb, &[]);
    assert_eq!(report["status"], "succeeded", "{report:#}");
    assert_eq!(
        step_names(&report),
        ["count[first]", "count[second]", "report"]
    );
    // The report starts with the header given at launch.
    let digest = report["steps"]["report"]["outputs"]["out"]
        .as_str()
        .unwrap();
    let out = sb.elrio(&["cat", digest]);
    assert!(
        stdout(&out).starts_with("alpha beta\ngamma\n"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn a_missing_launch_input_stops_the_run_before_anything_runs() {
    let sb = Sandbox::new();
    let out = sb.elrio(&["run", "count", "--samplesheet", "data/samples.csv"]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("--header must be given"), "{err}");
    assert!(err.contains("--samplesheet"), "lists every option: {err}");
    // Nothing was added to the history.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn a_run_from_a_terminal_checks_its_inputs_first_and_lists_every_problem() {
    let sb = Sandbox::new();
    std::fs::write(sb.path("data/empty.txt"), "").unwrap();
    std::fs::write(
        sb.path("data/bad.csv"),
        "sample,text\nfirst,words.txt\nfirst,\nsecond,empty.txt\nthird,gone.txt\n",
    )
    .unwrap();
    for command in ["run", "plan"] {
        let out = sb.elrio(&[
            command,
            "count",
            "--samplesheet",
            "data/bad.csv",
            "--header",
            "data/words.txt",
        ]);
        assert_eq!(out.status.code(), Some(2), "{command}: {}", stdout(&out));
        let err = stderr(&out);
        for want in [
            "3 problems, so nothing was run",
            "first has no text file on line 3 of the samplesheet, but it has one on line 2",
            "empty.txt is empty",
            "gone.txt cannot be found",
        ] {
            assert!(err.contains(want), "{command}: no {want:?} in {err}");
        }
    }
    // Nothing was added to the history.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn an_input_the_pipeline_does_not_have_is_refused() {
    let sb = Sandbox::new();
    let mut args = LAUNCH.to_vec();
    args.extend(["--heder", "data/words.txt"]);
    let out = sb.elrio(&args);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(err.contains("--heder"), "{err}");
    assert!(
        err.contains("--header") && err.contains("--samplesheet"),
        "{err}"
    );
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}

#[test]
fn an_unknown_pipeline_name_lists_the_pipelines_there_are() {
    let sb = Sandbox::new();
    let out = sb.elrio(&["run", "cuont", "--samplesheet", "data/samples.csv"]);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(err.contains("no pipeline cuont in the catalogue"), "{err}");
    assert!(err.contains("holds: count"), "{err}");
}

#[test]
fn a_pipelines_help_lists_its_inputs() {
    let sb = Sandbox::new();
    let out = sb.elrio(&["run", "count", "--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let help = stdout(&out);
    for want in [
        "--samplesheet",
        "--header",
        "must be given",
        "--jobs",
        "--resume",
    ] {
        assert!(help.contains(want), "{want} missing from:\n{help}");
    }
}

#[test]
fn a_spec_file_takes_launch_inputs() {
    let sb = Sandbox::new();
    let report = sb.json(&[
        "run",
        "./pipelines/count",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--json",
    ]);
    assert_eq!(report["status"], "succeeded", "{report:#}");
    // The toy spec's own input can be replaced too.
    assert!(sb.elrio(&["pipelines", "new", "toy"]).status.success());
    let report = sb.json(&["run", "spec.json", "--words", "data/more.txt", "--json"]);
    assert_eq!(report["status"], "succeeded", "{report:#}");
}

#[test]
fn a_spec_with_two_samplesheets_takes_one_option_each() {
    let sb = Sandbox::new();
    let per_sample = |table: &str| {
        json!({
            "for_each": table,
            "env": { "process": {} },
            "command": { "script": "toytool concat {outputs.out} {inputs.src}" },
            "inputs": { "src": { "from": "row.text" } },
            "outputs": { "out": { "path": "out.txt" } }
        })
    };
    sb.write_pipeline(
        "pair",
        &json!({
            "scheme": 1,
            "tables": {
                "tumour": { "key": "sample", "files": ["text"] },
                "normal": { "key": "sample", "files": ["text"] }
            },
            "steps": { "t": per_sample("tumour"), "n": per_sample("normal") }
        }),
    );
    let help = stdout(&sb.elrio(&["run", "./pipelines/pair", "--help"]));
    assert!(
        help.contains("--tumour") && help.contains("--normal"),
        "{help}"
    );
    assert!(!help.contains("--samplesheet <LOCATION>"), "{help}");
    let report = sb.json(&[
        "run",
        "./pipelines/pair",
        "--tumour",
        "data/samples.csv",
        "--normal",
        "data/samples.csv",
        "--json",
    ]);
    assert_eq!(report["status"], "succeeded", "{report:#}");
}

/// A pipeline in the shape of a comparison: `size` counts each sample, and
/// `compare` takes the drug samples' lines from the control samples', with
/// the groups read from `sheet`, an input of `compare`.
fn comparison(sheet: &str, inputs: &Value) -> Value {
    let script = "while IFS=, read -r sample text group; do \
                    [ $sample != sample ] || continue; \
                    read -r lines rest < in/sizes/$sample.txt; \
                    if [ $group = drug ]; then d=$((d + lines)); else d=$((d - lines)); fi; \
                  done < {inputs.sheet}; echo $d > {outputs.out}";
    json!({
        "scheme": 1,
        "inputs": inputs,
        "tables": {
            "samples": { "path": "samples.csv", "key": "sample", "files": ["text"] }
        },
        "steps": {
            "size": {
                "for_each": "samples",
                "env": { "process": {} },
                "command": { "script": "toytool count {inputs.src} {outputs.out}" },
                "inputs": { "src": { "from": "row.text", "stage_as": "{key}/{i}.txt" } },
                "outputs": { "out": { "path": "size.txt" } }
            },
            "compare": {
                "env": { "process": {} },
                "command": { "script": format!("d=0; {script}") },
                "inputs": {
                    "sheet": { "from": sheet },
                    "sizes": { "from": "steps.size[*].outputs.out", "stage_as": "sizes/{key}.txt" }
                },
                "outputs": { "out": { "path": "difference.txt" } }
            }
        }
    })
}

/// Adds `comparison` to the catalogue as `screen` 1.0, whose own samplesheet
/// has `a` (3 lines) on the drug and `b` (1 line) as control, and writes
/// `swapped.csv`, with the two groups the other way round.
fn add_screen(sb: &Sandbox, spec: &Value) {
    sb.write_pipeline("screen", spec);
    for dir in ["pipelines/screen", "."] {
        std::fs::write(sb.path(dir).join("a.txt"), "1\n2\n3\n").unwrap();
        std::fs::write(sb.path(dir).join("b.txt"), "1\n").unwrap();
    }
    std::fs::write(
        sb.path("pipelines/screen/samples.csv"),
        "sample,text,group\na,a.txt,drug\nb,b.txt,control\n",
    )
    .unwrap();
    std::fs::write(
        sb.path("swapped.csv"),
        "sample,text,group\na,a.txt,control\nb,b.txt,drug\n",
    )
    .unwrap();
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "screen",
        "./pipelines/screen",
        "--version",
        "1.0",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
}

/// What `compare` wrote in the run that `args` start.
fn difference(sb: &Sandbox, args: &[&str]) -> String {
    let report = sb.json(&[&["run", "screen", "--json"], args].concat());
    assert_eq!(report["status"], "succeeded", "{report:#}");
    let digest = report["steps"]["compare"]["outputs"]["out"]
        .as_str()
        .unwrap();
    stdout(&sb.elrio(&["cat", digest])).trim().to_owned()
}

#[test]
fn a_comparison_follows_the_groups_in_the_samplesheet_given_at_the_start() {
    let sb = Sandbox::new();
    add_screen(&sb, &comparison("tables.samples", &json!({})));
    assert_eq!(difference(&sb, &[]), "2");
    // The same samples and files, with the groups swapped.
    assert_eq!(difference(&sb, &["--samplesheet", "swapped.csv"]), "-2");
}

#[test]
fn a_pipeline_that_lists_its_samplesheet_twice_does_not_compare_the_old_groups() {
    let sb = Sandbox::new();
    let groups = json!({ "groups": { "path": "samples.csv" } });
    add_screen(&sb, &comparison("inputs.groups", &groups));
    assert_eq!(difference(&sb, &[]), "2");
    let out = sb.elrio(&["run", "screen", "--samplesheet", "swapped.csv"]);
    assert!(!out.status.success(), "{}", stdout(&out));
    let m = stderr(&out);
    assert!(m.contains("input groups is the same file"), "{m}");
    let both = ["--samplesheet", "swapped.csv", "--groups", "swapped.csv"];
    assert_eq!(difference(&sb, &both), "-2");
}

#[test]
fn an_input_named_like_an_elrio_option_is_refused() {
    let sb = Sandbox::new();
    sb.write_pipeline(
        "bad",
        &json!({
            "scheme": 1,
            "inputs": { "jobs": {} },
            "steps": {
                "s": {
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "count", "{inputs.src}", "{outputs.out}"] },
                    "inputs": { "src": { "from": "inputs.jobs" } },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }),
    );
    let out = sb.elrio(&["run", "./pipelines/bad", "--jobs", "data/words.txt"]);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(err.contains("--jobs") && err.contains("clashes"), "{err}");
    // Nor can it be added to the catalogue.
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "bad",
        "./pipelines/bad",
        "--version",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--jobs"), "{}", stderr(&out));
}

#[test]
fn the_rnaseq_pipeline_can_be_added_to_the_catalogue() {
    let sb = Sandbox::new();
    let rnaseq = repo_root().join("tests/fixtures/rnaseq");
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "rnaseq",
        rnaseq.to_str().unwrap(),
        "--version",
        "1.0",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let listed = sb.json(&["pipelines", "--json"]);
    let rnaseq = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "rnaseq")
        .unwrap();
    assert!(rnaseq["versions"][0]["error"].is_null(), "{rnaseq:#}");
}

#[test]
fn elrio_pipelines_lists_each_pipeline_and_its_inputs() {
    let sb = Sandbox::new();
    let listed = sb.json(&["pipelines", "--json"]);
    assert_eq!(listed[0]["name"], "count");
    assert_eq!(listed[0]["code"], "COUNT");
    let v = &listed[0]["versions"][0];
    assert_eq!(v["version"], "1.0");
    assert_eq!(v["default"], true);
    assert_eq!(
        v["options"],
        json!([
            { "option": "--samplesheet", "samplesheet": "samples", "must_be_given": true,
              "columns": [{ "name": "sample", "kind": "key" }, { "name": "text", "kind": "file" }] },
            { "option": "--header", "input": "header", "must_be_given": true }
        ])
    );
    assert!(v["error"].is_null());
    let out = sb.elrio(&["pipelines"]);
    let text = stdout(&out);
    assert!(text.contains("count (COUNT) 1.0 (default)"), "{text}");
    assert!(
        text.contains("--samplesheet") && text.contains("--header"),
        "{text}"
    );
    assert!(text.contains("must be given"), "{text}");
}

#[tokio::test]
async fn the_history_records_the_pipeline_and_samplesheet() {
    let sb = Sandbox::new();
    let report = launch_json(&sb, &[]);
    let run: core_types::ids::RunId = report["run_id"].as_str().unwrap().parse().unwrap();
    let log = engine::eventlog::EventLog::connect(&sb.db).await.unwrap();
    let events = log.run_events(run).await.unwrap();
    let Event::RunStarted {
        pipeline,
        samplesheets,
        bindings,
        ..
    } = &events[0].event
    else {
        panic!("{:?}", events[0])
    };
    assert_eq!(pipeline.as_ref().map(|p| p.as_str()), Some("count"));
    let sheet = &samplesheets[&"samples".parse().unwrap()];
    assert_eq!(
        Path::new(sheet),
        std::fs::canonicalize(sb.path("data/samples.csv")).unwrap()
    );
    assert!(bindings[&"header".parse().unwrap()].ends_with("data/words.txt"));

    // `elrio runs` shows it.
    let runs = sb.json(&["runs", "--json"]);
    assert_eq!(runs[0]["pipeline"], "count");
}

#[test]
fn a_resumed_launch_reuses_the_named_run() {
    let sb = Sandbox::new();
    // A pipeline whose second sample fails until its file is fixed.
    sb.write_pipeline(
        "flaky",
        &json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "files": ["text"] } },
            "steps": {
                "count": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "script": "toytool concat tmp/all {inputs.src} && if grep -q fail tmp/all; then toytool fail 3; fi; toytool count tmp/all {outputs.out}" },
                    "inputs": { "src": { "from": "row.text" } },
                    "outputs": { "out": { "path": "count.txt" } }
                }
            }
        }),
    );
    std::fs::write(sb.path("data/b.txt"), "fail\n").unwrap();
    std::fs::write(
        sb.path("data/flaky.csv"),
        "sample,text\na,words.txt\nb,b.txt\n",
    )
    .unwrap();
    let first = sb.json(&[
        "run",
        "./pipelines/flaky",
        "--samplesheet",
        "data/flaky.csv",
        "--json",
    ]);
    assert_eq!(first["status"], "failed", "{first:#}");
    std::fs::write(sb.path("data/b.txt"), "fixed\n").unwrap();
    let run = first["run_id"].as_str().unwrap();
    let second = sb.json(&[
        "run",
        "./pipelines/flaky",
        "--samplesheet",
        "data/flaky.csv",
        "--resume",
        run,
        "--json",
    ]);
    assert_eq!(second["status"], "succeeded", "{second:#}");
    assert_eq!(second["steps"]["count[a]"]["reused_from"], run);
    assert!(second["steps"]["count[b]"]["reused_from"].is_null());
}

#[test]
fn a_pipeline_is_planned_with_its_inputs_given_at_launch() {
    let sb = Sandbox::new();
    let mut plan = LAUNCH.to_vec();
    plan[0] = "plan";
    let planned = sb.json(&[plan.as_slice(), &["--json"]].concat());
    assert_eq!(
        planned["steps"],
        json!(["count[first]", "count[second]", "report"])
    );
    // It is the plan that runs, and planning ran nothing.
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
    let report = launch_json(&sb, &[]);
    assert_eq!(report["plan_hash"], planned["plan_hash"]);

    // `--help` lists its options, and leaving one out stops it.
    let help = stdout(&sb.elrio(&["plan", "count", "--help"]));
    assert!(
        help.contains("--header") && help.contains("must be given"),
        "{help}"
    );
    let out = sb.elrio(&["plan", "count", "--samplesheet", "data/samples.csv"]);
    assert_eq!(out.status.code(), Some(2), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("--header must be given"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_resume_is_previewed_with_inputs_given_at_launch() {
    let sb = Sandbox::new();
    // A pipeline whose second sample fails until its file is fixed.
    sb.write_pipeline(
        "flaky",
        &json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "files": ["text"] } },
            "steps": {
                "count": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "script": "toytool concat tmp/all {inputs.src} && if grep -q fail tmp/all; then toytool fail 3; fi; toytool count tmp/all {outputs.out}" },
                    "inputs": { "src": { "from": "row.text" } },
                    "outputs": { "out": { "path": "count.txt" } }
                }
            }
        }),
    );
    std::fs::write(sb.path("data/b.txt"), "fail\n").unwrap();
    std::fs::write(
        sb.path("data/flaky.csv"),
        "sample,text\na,words.txt\nb,b.txt\n",
    )
    .unwrap();
    let launch = ["./pipelines/flaky", "--samplesheet", "data/flaky.csv"];
    let first = sb.json(&[&["run"], launch.as_slice(), &["--json"]].concat());
    assert_eq!(first["status"], "failed", "{first:#}");
    std::fs::write(sb.path("data/b.txt"), "fixed\n").unwrap();
    let run = first["run_id"].as_str().unwrap();

    let preview = sb.json(&[&["plan"], launch.as_slice(), &["--resume", run, "--json"]].concat());
    assert_eq!(preview["from_run"], run);
    let reused = |name: &str| {
        preview["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"] == name)
            .unwrap_or_else(|| panic!("{name} in {preview:#}"))["reused"]
            .clone()
    };
    assert_eq!(reused("count[a]"), true);
    assert_eq!(reused("count[b]"), false, "its file changed");
    assert_eq!(preview["to_run"], 1);
    // Previewing ran nothing.
    assert_eq!(sb.json(&["runs", "--json"]).as_array().unwrap().len(), 1);
}

/// `count`, with a description of itself and of what it takes.
fn described_pipeline(sb: &Sandbox) {
    let file = sb.path("pipelines/count/pipeline.json");
    let mut spec: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    spec["description"] = json!("Counts the words\n  of each sample.");
    spec["inputs"]["header"]["description"] = json!("The first line of \u{1b}[31mthe report.");
    spec["tables"]["samples"]["description"] = json!("One row per text.");
    std::fs::write(&file, spec.to_string()).unwrap();
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "count",
        "./pipelines/count",
        "--version",
        "2.0",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn a_pipelines_descriptions_are_shown_to_whoever_starts_it() {
    let sb = Sandbox::new();
    described_pipeline(&sb);
    let versions = sb.json(&["pipelines", "--json"])[0]["versions"].clone();
    // A version without any says nothing.
    assert!(versions[0].get("description").is_none(), "{versions:#}");
    assert!(versions[0]["options"][1].get("description").is_none());
    // On one line, and without the codes that would colour a terminal.
    let v = &versions[1];
    assert_eq!(v["description"], "Counts the words of each sample.");
    assert_eq!(v["options"][0]["description"], "One row per text.");
    assert_eq!(
        v["options"][1]["description"],
        "The first line of [31mthe report."
    );
    let text = stdout(&sb.elrio(&["pipelines"]));
    let help = stdout(&sb.elrio(&["run", "count@2.0", "--help"]));
    assert!(
        text.contains("  Counts the words of each sample.\n"),
        "{text}"
    );
    for shown in [&text, &help] {
        assert!(shown.contains("One row per text."), "{shown}");
        assert!(!shown.contains("\u{1b}[31mthe"), "{shown:?}");
    }
}

#[test]
fn a_description_changes_no_fingerprint() {
    let sb = Sandbox::new();
    described_pipeline(&sb);
    let inputs = [
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
        "--json",
    ];
    let hash = |version: &str| {
        sb.json(&[&["plan", version][..], &inputs[..]].concat())["plan_hash"].clone()
    };
    let before = hash("count@1.0");
    assert!(before.is_string());
    assert_eq!(before, hash("count@2.0"));
}

#[test]
fn a_plan_says_how_many_times_a_step_may_run_for_a_table_made_during_the_run() {
    let sb = Sandbox::new();
    let mut spec = json!({
        "scheme": 1,
        "steps": {
            "list": {
                "env": { "process": {} },
                "command": { "script": "printf 'part\\np1\\np2\\n' > {outputs.parts}" },
                "outputs": { "parts": { "path": "parts.csv", "table": { "key": "part", "max_rows": 50 } } }
            },
            "part": {
                "for_each": "steps.list.outputs.parts",
                "env": { "process": {} },
                "command": { "script": "echo done > {outputs.out}" },
                "outputs": { "out": { "path": "out.txt" } }
            }
        }
    });
    sb.write_pipeline("parts", &spec);
    let planned = sb.json(&["plan", "./pipelines/parts", "--json"]);
    assert_eq!(planned["steps"], json!(["list"]));
    let later = json!([{ "step": "part", "up_to": 50, "made_by": "list" }]);
    assert_eq!(planned["later"], later);
    let words = stdout(&sb.elrio(&["plan", "./pipelines/parts"]));
    let said = "part                 to run up to 50 times, after list makes its table";
    assert!(words.contains(said), "{words}");

    let run = sb.json(&["run", "./pipelines/parts", "--json"]);
    assert_eq!(run["status"], "succeeded", "{run}");
    let rerun = ["plan", "./pipelines/parts", "--reuse-from"];
    let id = run["run_id"].as_str().unwrap();
    let words = stdout(&sb.elrio(&[&rerun[..], &[id, "--rerun", "list"]].concat()));
    assert!(words.contains("0 reused, 2 or more to run"), "{words}");

    let table = &mut spec["steps"]["list"]["outputs"]["parts"]["table"];
    table.as_object_mut().unwrap().remove("max_rows");
    let file = sb.path("pipelines/parts/pipeline.json");
    std::fs::write(file, spec.to_string()).unwrap();
    let words = stdout(&sb.elrio(&["plan", "./pipelines/parts"]));
    assert!(
        words.contains("to run once per row, after list makes its table"),
        "{words}"
    );
}
