//! Steps planned while a run goes on, from a table that one of its steps
//! makes (ARCHITECTURE.md §4.5).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use core_types::event::{Event, FailureReason, RunStatus, SkipReason};
use core_types::exec::{
    CancellationToken, ExecError, ExecOutcome, ExecRequest, Executor, ImageResolveError,
    ImageResolver, NoImages, NoRemote, PinnedImage, env_lock_for,
};
use core_types::identity::EnvLock;
use core_types::plan::{Lockfile, ResolvedEnv};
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
        over,
    } = &events[at]
    else {
        unreachable!()
    };
    assert_eq!(step.as_str(), "cluster");
    let table = &tables[&"clusters".parse().unwrap()];
    assert_eq!(table.rows, 2);
    let made = &r.steps[&"cluster".parse().unwrap()].outputs[&"clusters".parse().unwrap()];
    assert_eq!(table.digest, *made);
    // `all` only takes something from a step that runs over it.
    assert_eq!(
        json!(over),
        json!({ "test": [{ "step": "cluster", "output": "clusters", "digest": made }] })
    );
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
        // Either file could be the right one.
        (
            "cluster,label,cells\nc1,a,cells/c1.txt\nc2,a,\nc1,a,cells/c2.txt\n",
            "it names c1 twice, on lines 2 and 4. Each row needs its own name in column cluster",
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
            Event::TaskSkipped { step, reason: SkipReason::UpstreamFailed { upstream }, unplanned: true }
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

/// `split` waits for the table of `cluster` and makes another, `part` runs
/// over that one and takes nothing from any step.
fn chain() -> Value {
    let mut spec = clusters();
    spec["steps"]["split"] = step(
        &["toytool", "concat", "{outputs.parts}", "{inputs.after}"],
        json!({ "after": { "from": "steps.all.outputs.out" } }),
    );
    spec["steps"]["split"]["outputs"] =
        json!({ "parts": { "path": "parts.csv", "table": { "key": "part" } } });
    spec["steps"]["part"] = step(&["toytool", "say", "stdout", "{key}"], json!({}));
    spec["steps"]["part"]["for_each"] = json!("steps.split.outputs.parts");
    spec
}

#[tokio::test]
async fn a_step_that_waits_for_a_second_table_is_skipped_when_the_first_is_never_made() {
    let env = Env::new().await;
    let mut spec = chain();
    spec["steps"]["choose"] = json!({
        "kind": "decision",
        "env": { "process": {} },
        "command": { "argv": ["toytool", "decide", "{inputs.a}", "1000", "{outputs.decision}"] },
        "inputs": { "a": { "from": "inputs.a" } },
        "outputs": { "decision": { "path": "decision.json" } }
    });
    spec["steps"]["cluster"]["when"] = json!({ "decision": "choose", "equals": "big" });
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    let skipped = ["all", "cluster", "part", "split", "test"];
    let mut expected: BTreeMap<String, &str> = skipped.map(|s| (s.into(), "skipped")).into();
    expected.insert("choose".into(), "committed");
    assert_eq!(states(&r), expected);

    let mut spec = chain();
    spec["steps"]["cluster"]["command"] = json!({ "argv": ["toytool", "fail", "3"] });
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Failed);
    let mut expected: BTreeMap<String, &str> = skipped.map(|s| (s.into(), "skipped")).into();
    expected.insert("cluster".into(), "failed");
    assert_eq!(states(&r), expected);
}

#[tokio::test]
async fn a_rerun_reuses_the_table_and_everything_planned_from_it() {
    let env = Env::new().await;
    let first = env.run(&clusters()).await;
    let again = env.reuse(&clusters(), from(&first, Selection::All)).await;
    assert_eq!(again.status, RunStatus::Succeeded);
    assert_eq!(again.executed(), Vec::<&str>::new());
    assert_eq!(states(&again).len(), 4);
    // Its own history says what was planned, too.
    let planned = |events: Vec<Event>| {
        let mut events = events.into_iter();
        events.find(|e| matches!(e, Event::StepsPlanned { .. }))
    };
    let expected = planned(env.events(&first).await);
    assert!(expected.is_some());
    assert_eq!(planned(env.events(&again).await), expected);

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

    // A row that the table doesn't have is refused, as for a samplesheet.
    let refused = async |select: fn(Vec<StepSelector>) -> Selection| {
        let lock = env.lock(&clusters()).unwrap();
        let select = select(vec![StepSelector("test[c9]".into())]);
        let p = env.engine.preview(&lock, from(&first, select).unwrap());
        p.await.map(|p| p.to_run).map_err(|e| e.to_string())
    };
    let message = refused(Selection::Rerun).await.unwrap_err();
    let why = format!(
        "--rerun names test[c9], but the table that cluster made in run {} has no such row",
        first.run_id
    );
    assert!(message.contains(&why), "{message}");
    // There, `cluster` runs again, and may find it.
    assert!(refused(Selection::Only).await.is_ok());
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
    // What only the form and the check of a samplesheet use.
    one.write("samples.csv", "sample,strand\nS1,auto\n");
    let mut sheet = clusters();
    sheet["tables"] = json!({ "samples": { "path": "samples.csv", "key": "sample" } });
    let plain = hash(&one, &sheet);
    let samples = &mut sheet["tables"]["samples"];
    samples["accepts"] = json!({ "strand": ["auto", "reverse"] });
    assert_eq!(hash(&one, &sheet), plain);
    sheet["tables"]["samples"]["from_folder"] = json!("fastq");
    sheet["tables"]["samples"]["prefill"] = json!({ "strand": "auto" });
    assert_eq!(hash(&one, &sheet), plain);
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

/// `clusters`, with a `report` for each sample that also waits for `all`.
fn reports(env: &Env) -> Value {
    env.write(
        "samples.csv",
        "sample,mode,pair,reads\nS1,fast,S2,a.txt\nS2,slow,S1,b.txt\nS3,slow,S1,a.txt\n",
    );
    let mut spec = clusters();
    spec["tables"] =
        json!({ "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } });
    let concat = ["toytool", "concat", "{outputs.out}", "{inputs.reads}"];
    spec["steps"]["report"] = step(
        &concat,
        json!({
            "reads": { "from": "row.reads", "stage_as": "reads/{i}" },
            "all": { "from": "steps.all.outputs.out" }
        }),
    );
    spec["steps"]["report"]["for_each"] = json!("samples");
    spec
}

#[tokio::test]
async fn a_mistake_in_any_row_of_a_samplesheet_is_found_before_the_run() {
    let env = Env::new().await;
    let spec = reports(&env);
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");

    // Not in the last row, which is as good as any other.
    let no_reads = "sample,mode,pair,reads\nS1,fast,S2,\nS2,slow,S1,b.txt\nS3,slow,S1,a.txt\n";
    let why = "input reads: row.reads names no files for this group (mark it optional?)";
    env.write("samples.csv", no_reads);
    assert_eq!(env.refused(&spec), format!("step report[S1]: {why}"));
    let mut optional = spec.clone();
    optional["steps"]["report"]["inputs"]["reads"]["optional"] = json!(true);
    optional["steps"]["report"]["command"] = json!({ "script": "echo > {outputs.out}" });
    assert!(env.lock(&optional).is_ok());

    // The same for one that also runs once per row of the table.
    let mut both = spec.clone();
    both["steps"]["report"]["for_each"] = json!(["samples", "steps.cluster.outputs.clusters"]);
    assert_eq!(env.refused(&both), format!("step report[S1]: {why}"));

    // A variant that one sample needs, and nobody wrote.
    let spec = reports(&env);
    for for_each in [
        json!("samples"),
        json!(["samples", "steps.cluster.outputs.clusters"]),
    ] {
        let mut spec = spec.clone();
        spec["steps"]["report"]["for_each"] = for_each;
        spec["steps"]["report"]["variants"] = json!({ "by": "row.mode", "cases": { "slow": {} } });
        assert_eq!(
            env.refused(&spec),
            "step report[S1]: no variant for row.mode = \"fast\" (cases: [\"slow\"])"
        );
    }

    // What it takes from steps that don't wait is known as well.
    let mut spec = spec;
    let mut up = step(
        &["toytool", "concat", "{outputs.out}", "{inputs.reads}"],
        json!({ "reads": { "from": "row.reads", "stage_as": "reads/{i}" } }),
    );
    up["for_each"] = json!({ "table": "samples", "where": { "mode": "slow" } });
    spec["steps"]["up"] = up;
    let up = "/steps/report/inputs/up";
    spec["steps"]["report"]["inputs"]["up"] = json!({ "from": "steps.up.outputs.out" });
    for for_each in [
        json!("samples"),
        json!(["samples", "steps.cluster.outputs.clusters"]),
    ] {
        spec["steps"]["report"]["for_each"] = for_each;
        *spec.pointer_mut(up).unwrap() = json!({ "from": "steps.up.outputs.out" });
        assert_eq!(
            env.refused(&spec),
            "step report[S1]: input up: no task of up matches sample = S1"
        );
        *spec.pointer_mut(up).unwrap() = json!({ "from": "steps.up[S9].outputs.out" });
        assert_eq!(
            env.refused(&spec),
            "step report[S1]: input up refers to unknown steps.up[S9].outputs.out"
        );
        *spec.pointer_mut(up).unwrap() = json!({ "from": "steps.up[S2].outputs.out" });
        assert!(env.lock(&spec).is_ok());
        *spec.pointer_mut(up).unwrap() =
            json!({ "from": "steps.up[S2].outputs.out", "stage_as": "reads" });
        assert_eq!(
            env.refused(&spec),
            "step report[S1]: paths \"reads\" and \"reads/0\" overlap"
        );
    }
}

#[tokio::test]
async fn a_step_whose_file_names_come_from_two_columns_is_not_refused() {
    let env = Env::new().await;
    let mut spec = clusters();
    spec["steps"]["test"]["outputs"]["out"]["path"] = json!("{key}.txt");
    spec["steps"]["test"]["outputs"]["label"] = json!({ "path": "{row.label}.txt" });
    spec["steps"]["test"]["command"] = json!({ "script": "toytool count {inputs.cells} {outputs.out}\ntoytool count {inputs.cells} {outputs.label}" });
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    // Here they are the same in every row.
    spec["steps"]["test"]["outputs"]["label"] = json!({ "path": "{row.cluster}.txt" });
    let why = env.refused(&spec);
    assert!(why.contains("overlap"), "{why}");
}

#[tokio::test]
async fn columns_that_nobody_declared_may_be_called_anything() {
    let env = Env::new().await;
    // As R's write.csv writes it.
    env.write(
        "found.csv",
        "\"\",\"cluster\",\"mean size\",\"label\",\"cells\"\n\"1\",\"c1\",2,\"big\",\"cells/c1.txt\"\n",
    );
    let r = env.run(&clusters()).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert!(states(&r).contains_key("test[c1]"));
}

#[tokio::test]
async fn files_that_rows_name_together_come_in_the_order_of_the_rows_names() {
    let env = Env::new().await;
    let mut spec = clusters();
    spec["steps"]["test"]["for_each"] =
        json!({ "table": "steps.cluster.outputs.clusters", "per": ["label"] });
    spec["steps"]["test"]["command"] =
        json!({ "script": "toytool concat {outputs.out} {inputs.cells}" });
    env.write(
        "found.csv",
        "cluster,label,cells\nc2,big,cells/c2.txt\nc1,big,cells/c1.txt\n",
    );
    let r = env.run(&spec).await;
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert_eq!(env.output(&r, "test[big]"), "one two\nthree\n");
}

#[tokio::test]
async fn a_result_can_be_traced_back_through_the_table_it_was_planned_from() {
    let env = Env::new().await;
    let mut spec = clusters();
    // It uses only a value of its row, so it takes no file from any step.
    spec["steps"]["test"]["inputs"] = json!({});
    spec["steps"]["test"]["command"] = json!({ "script": "echo {params.label} > {outputs.out}" });
    env.write("settings.txt", "resolution 0.5\n");
    spec["inputs"]["settings"] = json!({ "path": "settings.txt" });
    spec["steps"]["cluster"]["inputs"]["settings"] = json!({ "from": "inputs.settings" });
    let first = env.run(&spec).await;
    assert_eq!(first.status, RunStatus::Succeeded, "{first:#?}");
    let again = env.reuse(&spec, from(&first, Selection::All)).await;
    assert_eq!(again.executed(), Vec::<&str>::new());
    let digest = |step: &str, output: &str| {
        first.steps[&step.parse().unwrap()].outputs[&output.parse().unwrap()]
    };
    let found = env.engine.provenance(digest("test[c1]", "out"), true).await;
    let found = json!(found.unwrap());
    let made = &found["producers"][0];
    assert_eq!(made["reused_by"], json!([again.run_id]));
    let table = &made["tables"][0];
    assert_eq!(
        [&table["step"], &table["output"], &table["digest"]],
        [
            &json!("cluster"),
            &json!("clusters"),
            &json!(digest("cluster", "clusters"))
        ]
    );
    // On to the files that `cluster` read.
    let cluster = &table["provenance"]["producers"][0];
    assert_eq!(cluster["step"], "cluster");
    let source = &cluster["inputs"]["settings"]["items"][0]["provenance"];
    assert_eq!(source["producers"], json!([]));

    // One step back, it is named and not followed.
    let found = env
        .engine
        .provenance(digest("test[c1]", "out"), false)
        .await;
    let found = json!(found.unwrap());
    assert_eq!(
        found["producers"][0]["tables"][0]["provenance"],
        Value::Null
    );
}

/// The address of an image, CPUs and memory.
type Asked = (Option<String>, u32, u64);

/// Keeps what each task was started with, by the image's id, and makes a
/// table for all of them.
#[derive(Debug, Default)]
struct Watching(std::sync::Mutex<BTreeMap<String, Asked>>);

#[async_trait::async_trait]
impl Executor for Watching {
    fn name(&self) -> &str {
        "watching"
    }

    fn env_lock(&self, env: &ResolvedEnv) -> Result<EnvLock, ExecError> {
        Ok(env_lock_for(env))
    }

    async fn execute(
        &self,
        req: ExecRequest,
        _cancel: CancellationToken,
    ) -> Result<ExecOutcome, ExecError> {
        let asked = (req.image_ref, req.resources.cpus, req.resources.memory_mb);
        let ResolvedEnv::Container { image_digest, .. } = req.env else {
            panic!("not in a container");
        };
        self.0.lock().unwrap().insert(image_digest, asked);
        std::fs::write(&req.stdout, "").unwrap();
        std::fs::write(&req.stderr, "").unwrap();
        std::fs::write(req.workdir.join("out/table.csv"), "part\np1\n").unwrap();
        Ok(ExecOutcome::Exited { code: 0 })
    }
}

fn image_id(image: &str) -> String {
    format!(
        "sha256:{}",
        if image == "lists" { "1" } else { "2" }.repeat(64)
    )
}

#[derive(Debug)]
struct Registry;

impl ImageResolver for Registry {
    fn resolve(&self, image: &str) -> Result<PinnedImage, ImageResolveError> {
        Ok(PinnedImage {
            digest: image_id(image),
            platform: "linux/amd64".into(),
            pull_ref: Some(format!("registry.example.com/{image}")),
        })
    }
}

#[tokio::test]
async fn a_task_planned_from_a_table_gets_the_image_and_the_memory_its_step_asks_for() {
    let dir = tempfile::tempdir().unwrap();
    let step = |image: &str, cpus: u32, table: Value| {
        json!({
            "env": { "container": { "image": image } },
            "command": { "argv": ["tool"] },
            "outputs": { "out": { "path": "table.csv", "table": table } },
            "resources": { "cpus": cpus, "memory_mb": 512 * cpus }
        })
    };
    let mut part = step("tests", 3, Value::Null);
    part["for_each"] = json!("steps.list.outputs.out");
    let spec = json!({
        "scheme": 1,
        "steps": { "list": step("lists", 2, json!({ "key": "part" })), "part": part }
    });
    let spec: Spec = serde_json::from_value(spec).unwrap();
    let options = ResolveOptions {
        spec_dir: dir.path(),
        images: &Registry,
        normalisers: &[],
        remote: &NoRemote,
    };
    let lock = common::named(resolve(&spec, options).unwrap());
    let ran = Arc::new(Watching::default());
    let (store, db) = (dir.path().join("store"), testkit::fresh_db());
    let engine = common::open_local(&store, &db, ran.clone(), 2).await;
    let r = engine.unwrap().run(&lock, CancellationToken::new()).await;
    let r = r.unwrap();
    assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
    assert!(states(&r).contains_key("part[p1]"));
    let asked = |image: &str, cpus: u32| {
        let address = format!("registry.example.com/{image}");
        let asked = (Some(address), cpus, 512 * u64::from(cpus));
        (image_id(image), asked)
    };
    let expected = [asked("lists", 2), asked("tests", 3)].into();
    assert_eq!(*ran.0.lock().unwrap(), expected);
}
