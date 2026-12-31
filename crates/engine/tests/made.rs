//! Steps planned while a run goes on, from a table that one of its steps
//! makes (ARCHITECTURE.md §4.5).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use core_types::event::{Event, FailureReason, RunStatus, SkipReason};
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::plan::Lockfile;
use core_types::reuse::{Actor, ReusePlan, Selection, StepSelector};
use core_types::spec::Spec;
use engine::made::{HowMany, waiting_steps};
use engine::resolve::{ResolveError, ResolveOptions, resolve};
use engine::run::{Engine, RunReport};
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

struct Env {
    dir: tempfile::TempDir,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        let path = format!("{}:/bin:/usr/bin", testkit::toytool_path_var());
        let ex = Arc::new(ProcessExecutor::new(path));
        let engine = common::open_local(&dir.path().join("store"), &db, ex, 4)
            .await
            .unwrap();
        let env = Self { dir, engine };
        env.write("a.txt", "one two\n");
        env.write("b.txt", "three\n");
        env.write(
            "found.csv",
            "cluster,label,cells\nc1,big,cells/c1.txt\nc2,small,cells/c2.txt\n",
        );
        env
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.dir.path().join(name), content).unwrap();
    }

    fn lock(&self, spec: &Value) -> Result<Lockfile, ResolveError> {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        let options = ResolveOptions {
            spec_dir: self.dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        };
        resolve(&spec, options).map(common::named)
    }

    fn refused(&self, spec: &Value) -> String {
        self.lock(spec).unwrap_err().to_string()
    }

    async fn run(&self, spec: &Value) -> RunReport {
        self.reuse(spec, None).await
    }

    async fn reuse(&self, spec: &Value, reuse: Option<ReusePlan>) -> RunReport {
        let lock = self.lock(spec).unwrap();
        let cancel = CancellationToken::new();
        self.engine.run_reusing(&lock, reuse, cancel).await.unwrap()
    }

    async fn events(&self, r: &RunReport) -> Vec<Event> {
        let events = self.engine.log().run_events(r.run_id).await.unwrap();
        events.into_iter().map(|e| e.event).collect()
    }

    fn output(&self, r: &RunReport, step: &str) -> String {
        let d = r.steps[&step.parse().unwrap()].outputs[&"out".parse().unwrap()];
        let store = cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(r.run_id));
        std::fs::read_to_string(store.blob_path(&d)).unwrap()
    }
}

fn from(run: &RunReport, select: Selection) -> Option<ReusePlan> {
    Some(ReusePlan {
        from_run: run.run_id,
        resume: false,
        select,
        proposed_by: Actor::Operator,
        approved_by: Some(Actor::Operator),
    })
}

fn states(r: &RunReport) -> BTreeMap<String, &str> {
    let steps = r.steps.iter();
    steps.map(|(n, s)| (n.to_string(), s.state)).collect()
}

/// The step that fails its run, and why.
fn failure<'a>(r: &'a RunReport, step: &str) -> &'a FailureReason {
    assert_eq!(r.status, RunStatus::Failed, "{r:#?}");
    let step = &r.steps[&step.parse().unwrap()];
    assert_eq!(step.manifest, None, "a failed step has no result");
    &step.failure.as_ref().unwrap().reason
}

fn step(argv: &[&str], inputs: Value) -> Value {
    json!({
        "env": { "process": {} },
        "command": { "script": argv.join(" ") },
        "inputs": inputs,
        "outputs": { "out": { "path": "out.txt" } }
    })
}

/// `cluster` finds clusters, which `found.csv` lists, and writes each one's
/// cells to a file. `test` runs once for each, and `all` gathers them.
fn clusters() -> Value {
    json!({
        "scheme": 1,
        "inputs": {
            "found": { "path": "found.csv" },
            "a": { "path": "a.txt" },
            "b": { "path": "b.txt" }
        },
        "steps": {
            "all": step(
                &["toytool", "concat", "{outputs.out}", "{inputs.counts}"],
                json!({ "counts": { "from": "steps.test[*].outputs.out" } })
            ),
            "cluster": {
                "env": { "process": {} },
                "command": { "script": "mkdir {outputs.cells}\ntoytool concat {outputs.clusters} {inputs.found}\ntoytool concat {outputs.cells}/c1.txt {inputs.a}\ntoytool concat {outputs.cells}/c2.txt {inputs.b}" },
                "inputs": {
                    "found": { "from": "inputs.found" },
                    "a": { "from": "inputs.a" },
                    "b": { "from": "inputs.b" }
                },
                "outputs": {
                    "clusters": {
                        "path": "clusters.csv",
                        "table": { "key": "cluster", "files": ["cells"], "values": ["label"], "max_rows": 3 }
                    },
                    "cells": { "path": "cells", "kind": "dir" }
                }
            },
            "test": {
                "for_each": "steps.cluster.outputs.clusters",
                "env": { "process": {} },
                "command": { "script": "toytool count {inputs.cells} {outputs.out}\ntoytool say stdout {params.label}" },
                "inputs": { "cells": { "from": "row.cells" } },
                "params": { "label": "{row.label}" },
                "outputs": { "out": { "path": "out.txt" } }
            }
        }
    })
}

/// `up` runs once per sample, `check` lists the samples that passed, and
/// `count` runs for those, on what `up` made for each.
fn samples() -> Value {
    let mut check = step(
        &["toytool", "concat", "{outputs.passed}", "{inputs.found}"],
        json!({ "found": { "from": "inputs.found" }, "ups": { "from": "steps.up[*].outputs.out" } }),
    );
    check["outputs"] = json!({ "passed": { "path": "passed.csv", "table": { "key": "sample" } } });
    let mut up = step(
        &[
            "toytool",
            "case",
            "upper",
            "{inputs.reads}",
            "{outputs.out}",
        ],
        json!({ "reads": { "from": "row.reads", "stage_as": "reads/{i}" } }),
    );
    up["for_each"] = json!("samples");
    let mut count = step(
        &["toytool", "concat", "{outputs.out}", "{inputs.up}"],
        json!({ "up": { "from": "steps.up.outputs.out" } }),
    );
    count["for_each"] = json!("steps.check.outputs.passed");
    json!({
        "scheme": 1,
        "inputs": { "found": { "path": "found.csv" } },
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } },
        "steps": { "check": check, "up": up, "count": count }
    })
}

#[tokio::test]
async fn a_step_runs_once_for_each_row_of_a_table_that_another_step_made() {
    let env = Env::new().await;
    let r = env.run(&clusters()).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let all = ["all", "cluster", "test[c1]", "test[c2]"];
    let committed = all.map(|s| (s.to_owned(), "committed")).into();
    assert_eq!(states(&r), committed);
    // Each got the file that its own row names, and `all` got both.
    assert_eq!(env.output(&r, "test[c1]"), "1 2 8\n");
    assert_eq!(env.output(&r, "test[c2]"), "1 1 6\n");
    assert_eq!(env.output(&r, "all"), "1 2 8\n1 1 6\n");
    let manifest = r.steps[&"test[c2]".parse().unwrap()].manifest.unwrap();
    let manifest = env.engine.manifest_in(r.run_id, &manifest).await.unwrap();
    let label = &manifest.identity.params[&"label".parse().unwrap()];
    assert_eq!(label.render(), "small");

    // The history says what was planned, from which table, right after the
    // table itself.
    let events = env.events(&r).await;
    let at = events
        .iter()
        .position(|e| matches!(e, Event::StepsPlanned { .. }))
        .unwrap();
    let Event::StepsPlanned {
        step,
        tables,
        tasks,
    } = &events[at]
    else {
        unreachable!()
    };
    assert_eq!(step.as_str(), "cluster");
    let table = &tables[&"clusters".parse().unwrap()];
    assert_eq!(table.rows, 2);
    let made = &r.steps[&"cluster".parse().unwrap()].outputs[&"clusters".parse().unwrap()];
    assert_eq!(table.digest, *made);
    assert_eq!(
        json!(tasks),
        json!({ "all": ["all"], "test": ["test[c1]", "test[c2]"] })
    );
    assert!(
        matches!(&events[at - 1], Event::OutputsCommitted { step, .. } if step.as_str() == "cluster")
    );
}

#[tokio::test]
async fn a_table_of_the_samples_that_passed_leaves_out_the_others() {
    let env = Env::new().await;
    env.write(
        "samples.csv",
        "sample,reads\nS1,a.txt\nS2,b.txt\nS3,a.txt\n",
    );
    env.write("found.csv", "sample\nS2\nS3\n");
    let r = env.run(&samples()).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let counted: Vec<&str> = r
        .executed()
        .into_iter()
        .filter(|s| s.starts_with("count"))
        .collect();
    assert_eq!(counted, ["count[S2]", "count[S3]"]);
    // On its own sample's file.
    assert_eq!(env.output(&r, "count[S2]"), "THREE\n");
    assert_eq!(env.output(&r, "count[S3]"), "ONE TWO\n");

    // A sample that the run does not have can't have a file.
    env.write("found.csv", "sample\nS2\nS9\n");
    let r = env.run(&samples()).await;
    assert_eq!(
        failure(&r, "check").to_string(),
        "made a table that can't be used, passed: step count[S9]: input up: no task of up matches sample = S9"
    );

    // No sample passed: there is nothing to count, and nothing is wrong.
    env.write("found.csv", "sample\n");
    let r = env.run(&samples()).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert!(!states(&r).keys().any(|s| s.starts_with("count")));
    let events = env.events(&r).await;
    let planned = events.iter().find_map(|e| match e {
        Event::StepsPlanned { tasks, .. } => Some(json!(tasks)),
        _ => None,
    });
    assert_eq!(planned, Some(json!({ "count": [] })));
}

#[tokio::test]
async fn a_table_can_be_combined_with_a_samplesheet_and_filtered() {
    let env = Env::new().await;
    env.write("samples.csv", "sample,reads\nS1,a.txt\nS2,b.txt\n");
    let mut spec = clusters();
    spec["tables"] =
        json!({ "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } });
    spec["steps"]["test"] = step(
        &[
            "toytool",
            "concat",
            "{outputs.out}",
            "{inputs.reads}",
            "{inputs.cells}",
        ],
        json!({ "cells": { "from": "row.cells" }, "reads": { "from": "row.reads", "stage_as": "reads/{i}" } }),
    );
    spec["steps"]["test"]["for_each"] = json!([
        "samples",
        { "table": "steps.cluster.outputs.clusters", "where": { "label": "small" } }
    ]);
    let waiting = waiting_steps(&env.lock(&spec).unwrap().plan);
    let how: Vec<_> = waiting
        .iter()
        .map(|w| (w.name.as_str(), w.waits_for.as_str(), w.tasks.clone()))
        .collect();
    assert_eq!(
        how,
        [
            ("all", "cluster", HowMany::Exactly(1)),
            ("test", "cluster", HowMany::UpTo(6)),
        ]
    );
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert_eq!(env.output(&r, "all"), "one two\nthree\nthree\nthree\n");
    assert!(r.steps.contains_key(&"test[S1,c2]".parse().unwrap()));

    spec["steps"]["cluster"]["outputs"]["clusters"]["table"]
        .as_object_mut()
        .unwrap()
        .remove("max_rows");
    let waiting = waiting_steps(&env.lock(&spec).unwrap().plan);
    assert_eq!(waiting[1].tasks, HowMany::Unknown);
}

#[tokio::test]
async fn a_table_with_one_row_chooses_how_a_later_step_runs() {
    let env = Env::new().await;
    let mut spec = clusters();
    spec["steps"]["all"]["command"] =
        json!({ "script": "toytool concat {outputs.out} {inputs.counts}" });
    let test = &mut spec["steps"]["test"];
    test.as_object_mut().unwrap().remove("command");
    test["variants"] = json!({ "by": "row.label", "cases": {
        "human": { "command": { "argv": ["toytool", "case", "upper", "{inputs.cells}", "{outputs.out}"] } },
        "mouse": { "command": { "argv": ["toytool", "count", "{inputs.cells}", "{outputs.out}"] } }
    } });
    env.write("found.csv", "cluster,label,cells\nc1,human,cells/c1.txt\n");
    let r = env.run(&spec).await;
    assert_eq!(env.output(&r, "all"), "ONE TWO\n");
    env.write("found.csv", "cluster,label,cells\nc1,mouse,cells/c1.txt\n");
    let r = env.run(&spec).await;
    assert_eq!(env.output(&r, "all"), "1 2 8\n");
    env.write("found.csv", "cluster,label,cells\nc1,yeast,cells/c1.txt\n");
    let r = env.run(&spec).await;
    assert_eq!(
        failure(&r, "cluster").to_string(),
        "made a table that can't be used, clusters: step test[c1]: no variant for row.label = \"yeast\" (cases: [\"human\", \"mouse\"])"
    );
}

#[tokio::test]
async fn a_table_can_lead_to_a_step_that_makes_another() {
    let env = Env::new().await;
    env.write("more.csv", "part\np1\np2\n");
    let mut spec = clusters();
    spec["inputs"]["more"] = json!({ "path": "more.csv" });
    spec["steps"]["split"] = step(
        &["toytool", "concat", "{outputs.parts}", "{inputs.more}"],
        json!({ "more": { "from": "inputs.more" }, "after": { "from": "steps.all.outputs.out" } }),
    );
    spec["steps"]["split"]["outputs"] =
        json!({ "parts": { "path": "parts.csv", "table": { "key": "part" } } });
    spec["steps"]["part"] = step(
        &["toytool", "concat", "{outputs.out}", "{inputs.all}"],
        json!({ "all": { "from": "steps.all.outputs.out", "stage_as": "{key}.txt" } }),
    );
    spec["steps"]["part"]["for_each"] = json!("steps.split.outputs.parts");
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert_eq!(env.output(&r, "part[p2]"), "1 2 8\n1 1 6\n");
    // A plan that was saved and read again leads to the same run.
    let lock = env.lock(&spec).unwrap();
    let read: Lockfile = serde_json::from_str(&serde_json::to_string(&lock).unwrap()).unwrap();
    assert_eq!(read.plan.hash().unwrap(), lock.plan_hash);
    let again = env
        .engine
        .run(&read, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(states(&again), states(&r));
}

#[tokio::test]
async fn a_table_that_cannot_be_used_fails_the_step_that_made_it() {
    let env = Env::new().await;
    for (table, why) in [
        (
            "cluster,label,cells\nc1,a,\nc2,a,\nc3,a,\nc4,a,\n",
            "it has 4 rows, and its max_rows is 3",
        ),
        (
            "cluster,cells\nc1,cells/c1.txt\n",
            "it has no column label; its columns are cluster, cells",
        ),
        (
            "cluster,label,cells\nc 1,a,cells/c1.txt\n",
            "\"c 1\" in column cluster on line 2 can't name a task: may contain only ASCII letters, digits, '_', '.' and '-'",
        ),
        (
            "cluster,label,cells\nc1,a,cells/c9.txt\n",
            "c1 names \"cells/c9.txt\" in column cells on line 2, and cluster made no such file in its outputs. Name files relative to the folder that the table is in",
        ),
        (
            "cluster,label,cells\nc1,a,../../../../../etc/passwd\n",
            "c1 names \"../../../../../etc/passwd\" in column cells on line 2, and cluster made no such file in its outputs. Name files relative to the folder that the table is in",
        ),
        (
            "cluster,label,cells\nc1,a,/etc/passwd\n",
            "c1 names \"/etc/passwd\" in column cells on line 2, and cluster made no such file in its outputs. Name files relative to the folder that the table is in",
        ),
        // `all` has nothing to gather.
        (
            "cluster,label,cells\n",
            "step all: input counts: no task of test matches",
        ),
    ] {
        env.write("found.csv", table);
        let r = env.run(&clusters()).await;
        match failure(&r, "cluster") {
            FailureReason::BadTable { output, message } => {
                assert_eq!((output.as_str(), message.as_str()), ("clusters", why));
            }
            other => panic!("{other:?}"),
        }
        // The steps that waited are in the history, by name.
        let stopped = json!({ "all": "skipped", "cluster": "failed", "test": "skipped" });
        assert_eq!(json!(states(&r)), stopped);
        let events = env.events(&r).await;
        assert!(events.iter().any(|e| matches!(
            e,
            Event::TaskSkipped { step, reason: SkipReason::UpstreamFailed { upstream } }
                if step.as_str() == "test" && upstream.as_str() == "cluster"
        )));
        let recorded = |e: &Event| {
            matches!(
                e,
                Event::StepsPlanned { .. } | Event::OutputsCommitted { .. }
            )
        };
        assert!(!events.iter().any(recorded), "{events:#?}");
    }
}

#[tokio::test]
async fn steps_that_wait_for_a_table_are_skipped_with_the_step_that_would_make_it() {
    let env = Env::new().await;
    let mut spec = clusters();
    spec["steps"]["choose"] = json!({
        "kind": "decision",
        "env": { "process": {} },
        "command": { "argv": ["toytool", "decide", "{inputs.a}", "1000", "{outputs.decision}"] },
        "inputs": { "a": { "from": "inputs.a" } },
        "outputs": { "decision": { "path": "decision.json" } }
    });
    spec["steps"]["cluster"]["when"] = json!({ "decision": "choose", "equals": "big" });
    let r = env.run(&spec).await;
    // A choice is no failure.
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let expected =
        json!({ "all": "skipped", "choose": "committed", "cluster": "skipped", "test": "skipped" });
    assert_eq!(json!(states(&r)), expected);
}

#[tokio::test]
async fn a_rerun_reuses_the_table_and_everything_planned_from_it() {
    let env = Env::new().await;
    let first = env.run(&clusters()).await;
    let again = env.reuse(&clusters(), from(&first, Selection::All)).await;
    assert_eq!(again.status, RunStatus::Succeeded);
    assert_eq!(again.executed(), Vec::<&str>::new());
    assert_eq!(states(&again).len(), 4);

    // A limit is not something the step can see.
    let mut spec = clusters();
    spec["steps"]["cluster"]["outputs"]["clusters"]["table"]["max_rows"] = json!(2);
    let more = env.reuse(&spec, from(&first, Selection::All)).await;
    assert_eq!(more.executed(), Vec::<&str>::new());

    // It still holds for a table made before it was there.
    spec["steps"]["cluster"]["outputs"]["clusters"]["table"]["max_rows"] = json!(1);
    let less = env.reuse(&spec, from(&first, Selection::All)).await;
    assert!(matches!(
        failure(&less, "cluster"),
        FailureReason::BadTable { .. }
    ));
    let refused = env.events(&less).await.into_iter().find_map(|e| match e {
        Event::ReuseRefused { reason, .. } => Some(reason),
        _ => None,
    });
    assert_eq!(
        refused.as_deref(),
        Some("made a table that can't be used, clusters: it has 2 rows, and its max_rows is 1")
    );

    // One task that was planned from the table can be run again by name.
    let one = Selection::Rerun(vec![StepSelector("test[c2]".into())]);
    let one = env.reuse(&clusters(), from(&first, one)).await;
    assert_eq!(one.executed(), ["test[c2]"]);
}

#[tokio::test]
async fn a_preview_of_a_rerun_names_the_tasks_when_the_table_is_reused() {
    let env = Env::new().await;
    let first = env.run(&clusters()).await;
    let preview = async |spec: &Value, select: Selection| {
        let lock = env.lock(spec).unwrap();
        let p = env.engine.preview(&lock, from(&first, select).unwrap());
        let p = p.await.unwrap();
        let steps: Vec<(String, Option<String>)> = p
            .steps
            .iter()
            .map(|s| (s.step.to_string(), s.reason.clone()))
            .collect();
        (p.reused, p.to_run, p.at_least, steps)
    };
    let (reused, to_run, at_least, steps) = preview(&clusters(), Selection::All).await;
    assert_eq!((reused, to_run, at_least), (4, 0, false));
    let names: Vec<&str> = steps.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["cluster", "test[c1]", "test[c2]", "all"]);

    let again = Selection::Rerun(vec![StepSelector("cluster".into())]);
    let (reused, to_run, at_least, steps) = preview(&clusters(), again).await;
    assert_eq!((reused, to_run, at_least), (0, 3, true));
    let s = |a: &str, b: &str| (a.to_owned(), Some(b.to_owned()));
    assert_eq!(
        steps,
        [
            s("cluster", "named by --rerun"),
            s("all", "to run once, after cluster makes its table"),
            s(
                "test",
                "to run up to 3 times, after cluster makes its table"
            ),
        ]
    );
}

#[tokio::test]
async fn a_plan_covers_the_steps_that_wait_and_nothing_about_this_computer() {
    let (one, other) = (Env::new().await, Env::new().await);
    let hash = |env: &Env, spec: &Value| env.lock(spec).unwrap().plan_hash;
    let base = hash(&one, &clusters());
    assert_eq!(hash(&other, &clusters()), base);
    // Its scheme must change if this does (CLAUDE.md, "Hashed types").
    assert_eq!(
        base.to_string(),
        "00231e56612244312a6449ca9686de1d8178d5d844d505b5701d2bca9159b448"
    );

    let changed = |at: &str, to: Value| {
        let mut spec = clusters();
        *spec.pointer_mut(at).unwrap() = to;
        hash(&one, &spec)
    };
    let mut asks = clusters();
    asks["steps"]["test"]["resources"] = json!({ "cpus": 4, "memory_mb": 2048 });
    asks["steps"]["cluster"]["resources"] = json!({ "cpus": 2, "memory_mb": 2048 });
    asks["description"] = json!("Tests clusters.");
    assert_eq!(hash(&one, &asks), base);
    let lock = one.lock(&asks).unwrap();
    assert_eq!(lock.resources[&"test".parse().unwrap()].cpus, 4);
    assert_ne!(changed("/steps/test/params/label", json!("same")), base);
    let max = "/steps/cluster/outputs/clusters/table/max_rows";
    assert_ne!(changed(max, json!(4)), base);
}

#[tokio::test]
async fn a_mistake_in_a_step_that_waits_is_found_before_the_run() {
    let env = Env::new().await;
    env.write("samples.csv", "sample,reads\nS1,a.txt\n");
    let table = "/steps/cluster/outputs/clusters/table";
    let test = "/steps/test";
    for (at, value, why) in [
        (
            "/steps/test/for_each",
            json!("steps.cluster.outputs.cells"),
            "step test: for_each: steps.cluster.outputs.cells is not a table; give that output a `table`",
        ),
        (
            "/steps/test/for_each",
            json!({ "table": "steps.cluster.outputs.clusters", "where": { "lable": "big" } }),
            "step test: where: steps.cluster.outputs.clusters has no column lable",
        ),
        (
            "/steps/test/params/label",
            json!("{row.lable}"),
            "step test: unknown column row.lable",
        ),
        (
            "/steps/test/inputs/cells/from",
            json!("row.label"),
            "step test: input cells: row.label is not a file column",
        ),
        (
            "/steps/test/inputs/cells/from",
            json!("steps.missing.outputs.out"),
            "step test: input cells refers to unknown steps.missing.outputs.out",
        ),
        (
            "/steps/test/command/script",
            json!("cat {inputs.cell}"),
            "step test: `{inputs.cell}` is not declared by this step",
        ),
        (
            "/steps/all/inputs/counts/from",
            json!("steps.test.outputs.out"),
            "step all: input counts: step test runs once per cluster, and this step does not; use steps.test[*] or steps.test[<key>]",
        ),
        (
            "/steps/all/inputs/counts/from",
            json!("steps.test[*].outputs.missing"),
            "step all: input counts refers to unknown steps.test[*].outputs.missing",
        ),
        (
            "/steps/cluster/inputs/a/from",
            json!("steps.all.outputs.out"),
            "steps form a cycle: [\"all\", \"cluster\", \"test\"]",
        ),
        (
            table,
            json!({ "key": "cluster", "files": ["cells"], "values": ["label", "cells"] }),
            "step cluster: output clusters: its table names column cells twice",
        ),
        (
            table,
            json!({ "key": "cluster", "files": ["cells"], "values": ["label"], "max_rows": 0 }),
            "step cluster: output clusters: max_rows must be at least 1",
        ),
        (
            "/steps/cluster/outputs/clusters/kind",
            json!("dir"),
            "step cluster: output clusters: a table is a file, not a folder",
        ),
        (
            "/steps/cluster/for_each",
            json!("samples"),
            "step cluster: output clusters: a table comes from a step that runs once, and this one has a for_each. Add a step that joins the tables into one",
        ),
        (
            test,
            json!({
                "for_each": "steps.cluster.outputs.clusters",
                "env": { "process": {} },
                "variants": { "by": "row.label", "cases": {
                    "big": { "command": { "script": "echo {inputs.cells} > {outputs.out}" } },
                    "small": { "command": { "script": "echo {inputs.cell} > {outputs.out}" } }
                } },
                "inputs": { "cells": { "from": "row.cells" } },
                "outputs": { "out": { "path": "out.txt" } }
            }),
            "step test: `{inputs.cell}` is not declared by this step",
        ),
    ] {
        let mut spec = clusters();
        spec["tables"] =
            json!({ "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } });
        spec["steps"]["cluster"]["for_each"] = Value::Null;
        spec["steps"]["cluster"]["outputs"]["clusters"]["kind"] = json!("file");
        assert!(env.lock(&spec).is_ok());
        *spec.pointer_mut(at).unwrap() = value;
        assert_eq!(env.refused(&spec), why, "{at}");
    }
}
