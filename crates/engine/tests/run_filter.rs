//! Narrowing and ordering the list of runs (ARCHITECTURE.md §15).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use core_types::Digest;
use core_types::event::Verdict;
use core_types::ids::RunId;
use core_types::project::RunKind;
use engine::eventlog::Filing;
use engine::run::Engine;
use engine::run_filter::RunColumn::{
    Analysis, Ended, Name, Pipeline, Project, Started, StartedBy, State, Title, Took,
};
use engine::run_filter::{RunColumn, RunFilter, RunOrder, SignOff};
use engine::view::RunState;
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

struct Runs {
    engine: Engine,
    db: tokio_postgres::Client,
    ids: Vec<RunId>,
    _dir: tempfile::TempDir,
}

impl Runs {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let url = testkit::fresh_db();
        let ex = Arc::new(ProcessExecutor::new("/bin"));
        let engine = common::open_local(&dir.path().join("store"), &url, ex, 1)
            .await
            .unwrap();
        let (db, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(conn);
        Self {
            engine,
            db,
            ids: Vec::new(),
            _dir: dir,
        }
    }

    /// Writes an entry as if at `ts_ms`.
    async fn write(&self, run: RunId, ts_ms: i64, kind: &str, mut payload: Value) {
        payload["type"] = json!(kind);
        self.db
            .execute(
                "INSERT INTO elrio_events (run_id, ts_ms, kind, payload) VALUES ($1, $2, $3, $4)",
                &[&run.to_string(), &ts_ms, &kind, &payload],
            )
            .await
            .unwrap();
    }

    /// A run that started at `start` with `more` in its first entry, and
    /// ended at `end`; without an end, it is under way.
    async fn run(&mut self, start: i64, end: Option<i64>, more: Value) -> RunId {
        let run = RunId::new();
        let mut first = json!({
            "plan_hash": Digest::of_blob(b"plan"), "engine_version": "test",
            "executor": "process", "bindings": {},
        });
        for (k, v) in more.as_object().unwrap() {
            first[k] = v.clone();
        }
        self.write(run, start, "run_started", first).await;
        match end {
            Some(end) => {
                let ended = json!({"status": "succeeded", "reason": null});
                self.write(run, end, "run_finished", ended).await;
            }
            None => self.engine.log().run_alive(run, "here").await.unwrap(),
        }
        self.ids.push(run);
        run
    }

    /// Which runs the filter names, by their place in `ids`, asked for two
    /// at a time. Their count and what each row says must agree.
    async fn listed(&self, filter: &RunFilter) -> Vec<usize> {
        let mut found: Vec<RunId> = Vec::new();
        loop {
            let page = engine::view::list_runs(&self.engine, found.last().copied(), 2, filter)
                .await
                .unwrap();
            found.extend(page.iter().map(|r| r.run_id));
            assert!(found.len() <= self.ids.len(), "a run is listed twice");
            if page.len() < 2 {
                break;
            }
        }
        let counts = engine::view::count_runs(&self.engine, filter)
            .await
            .unwrap();
        if filter.states.is_empty() {
            assert_eq!(counts.total, found.len() as i64);
        }
        let place = |r: &RunId| self.ids.iter().position(|x| x == r).unwrap();
        found.iter().map(place).collect()
    }
}

fn version(v: &str) -> Value {
    json!({"name": "rnaseq", "version": v, "tree": Digest::of_blob(b"tree"),
           "source": {"type": "local", "path": "/p"}})
}

fn texts(s: &str) -> Vec<String> {
    vec![s.to_owned()]
}

fn up(by: RunColumn) -> RunOrder {
    RunOrder { by, down: false }
}

fn down(by: RunColumn) -> RunOrder {
    RunOrder { by, down: true }
}

fn text(s: &str) -> Option<String> {
    Some(s.to_owned())
}

#[tokio::test]
async fn runs_are_found_by_pipeline_version_starter_and_date_together() {
    let mut runs = Runs::new().await;
    let account = json!({"type": "account", "account": 2});
    let agent = |n: u32| json!({"type": "agent", "name": "helper", "for_account": n});
    let page = json!({"type": "web_page"});
    for (start, more) in [
        (
            100,
            json!({"pipeline": "rnaseq", "pipeline_version": version("1.0"), "started_by": account}),
        ),
        (
            200,
            json!({"pipeline": "rnaseq", "pipeline_version": version("1.1"), "started_by": agent(2)}),
        ),
        (300, json!({"pipeline": "rnaseq", "started_by": account})),
        (400, json!({"pipeline": "variants", "started_by": agent(3)})),
        (500, json!({"started_by": page})),
        (
            600,
            json!({"pipeline": "rnaseq", "pipeline_version": version("1.0")}),
        ),
    ] {
        runs.run(start, Some(start + 10), more).await;
    }
    let of = |pipeline: &str| RunFilter {
        pipelines: texts(pipeline),
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&RunFilter::default()).await, [5, 4, 3, 2, 1, 0]);
    assert_eq!(runs.listed(&of("rnaseq")).await, [5, 2, 1, 0]);
    assert_eq!(runs.listed(&of("rna")).await, [0; 0]);
    for (v, want) in [("1.0", vec![5, 0]), ("1.1", vec![1]), ("draft", vec![2])] {
        let filter = RunFilter {
            versions: texts(v),
            ..of("rnaseq")
        };
        assert_eq!(runs.listed(&filter).await, want, "{v}");
    }
    for (by, want) in [
        ("account:2", vec![2, 0]),
        ("agent:helper", vec![3, 1]),
        ("web_page", vec![4]),
        ("account:3", vec![]),
    ] {
        let filter = RunFilter {
            started_by: texts(by),
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{by}");
    }
    // From a time, that moment too; until one, not that moment.
    let dates = RunFilter {
        started_from: Some(200),
        started_until: Some(500),
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&dates).await, [3, 2, 1]);
    let all_at_once = RunFilter {
        started_by: texts("account:2"),
        pipelines: texts("rnaseq"),
        ..dates
    };
    assert_eq!(runs.listed(&all_at_once).await, [2]);

    let choices = runs
        .engine
        .log()
        .run_choices(&RunFilter::default())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&choices).unwrap(),
        json!({
            // The version that was run last comes first.
            "pipelines": [
                {"name": "rnaseq", "versions": [
                    {"version": "1.0", "runs": 2, "last_ms": 600},
                    {"version": "draft", "runs": 1, "last_ms": 300},
                    {"version": "1.1", "runs": 1, "last_ms": 200},
                ]},
                {"name": "variants", "versions": [
                    {"version": "draft", "runs": 1, "last_ms": 400},
                ]},
            ],
            // An agent is one, whoever it acted for.
            "started_by": [
                {"key": "account:2", "actor": {"type": "account", "account": 2}},
                {"key": "agent:helper", "actor": {"type": "agent", "name": "helper"}},
                {"key": "web_page", "actor": {"type": "web_page"}},
            ],
        })
    );
}

#[tokio::test]
async fn runs_are_found_by_name_title_sign_off_and_project() {
    let mut runs = Runs::new().await;
    let log = runs.engine.log().clone();
    for start in 0..4 {
        runs.run(start, Some(start + 1), json!({})).await;
    }
    let ids = runs.ids.clone();
    let code = "RNASEQ".parse().unwrap();
    log.number_run(ids[0], &code, RunKind::Run).await.unwrap();
    log.number_run(ids[1], &code, RunKind::Draft).await.unwrap();
    for (run, title) in [(1, "Batch 3, 100%"), (2, "Batch 3"), (2, "sample_7")] {
        log.title_run(ids[run], Some(title), None).await.unwrap();
    }
    for (search, want) in [
        ("rnaseq-1", vec![0]),
        ("RNASEQ-DRAFT-1", vec![1]),
        ("rnaseq", vec![1, 0]),
        // The title it has now, and not one it had.
        ("batch 3", vec![1]),
        // Signs that a pattern would give a meaning are only signs.
        ("0%", vec![1]),
        ("e_7", vec![2]),
        ("%", vec![1]),
        ("  sample ", vec![2]),
        (" ", vec![3, 2, 1, 0]),
        (&ids[3].to_string(), vec![3]),
    ] {
        let filter = RunFilter {
            search: text(search),
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{search}");
    }

    let project: core_types::project::ProjectKey = "ATLAS".parse().unwrap();
    log.projects()
        .create("Atlas", Some(project.clone()), None)
        .await
        .unwrap();
    let analysis = log
        .analyses()
        .create("Batch 3", Some(&project), None)
        .await
        .unwrap();
    for run in &ids[..3] {
        log.file_run(*run, Filing::Analysis(Some(analysis)), None)
            .await
            .unwrap();
    }
    let no_project = RunFilter {
        no_project: true,
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&no_project).await, [3]);
    let rejected = Verdict::Rejected {
        reason: Some("swapped".into()),
    };
    for (run, verdict) in [
        (0, Verdict::Accepted),
        (1, rejected),
        (2, Verdict::Accepted),
        (2, Verdict::Cleared),
    ] {
        log.sign_off(ids[run], verdict, None).await.unwrap();
    }
    for (said, want) in [
        (SignOff::Accepted, vec![0]),
        (SignOff::Rejected, vec![1]),
        (SignOff::Superseded, vec![]),
        (SignOff::None, vec![3, 2]),
    ] {
        let filter = RunFilter {
            sign_offs: vec![said],
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{said:?}");
    }

    // Where they are filed, with a fifth that is under way in the project
    // and in no analysis.
    let fifth = runs.run(9, None, json!({})).await;
    log.file_run(fifth, Filing::Project(Some(project.clone())), None)
        .await
        .unwrap();
    log.run_alive(fifth, "here").await.unwrap();
    let all = RunFilter::default();
    let places = serde_json::to_value(log.run_filings(&all).await.unwrap()).unwrap();
    let accepted = json!([{"run_id": ids[0].to_string(), "number": "RNASEQ-1"}]);
    assert_eq!(
        places["places"],
        json!([
            {"project": "ATLAS", "runs": 1, "running": 1, "last_ms": 9},
            {"runs": 1, "running": 0, "last_ms": 3},
            {"project": "ATLAS", "analysis": analysis, "runs": 3, "running": 0, "last_ms": 2, "accepted": accepted},
        ])
    );
}

#[tokio::test]
async fn runs_are_ordered_by_start_and_by_how_long_they_took() {
    let mut runs = Runs::new().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let hour = 3_600_000;
    let day = now - 24 * hour;
    // Two took as long as each other, and one is under way for two hours.
    for (start, end) in [
        (day, Some(day + 3 * hour)),
        (day + 1, Some(day + 1 + hour)),
        (day + 2, Some(day + 2 + hour)),
        (now - 2 * hour, None),
        (now - 1, Some(now)),
    ] {
        runs.run(start, end, json!({})).await;
    }
    // One was lost: nobody knows how long it took.
    let lost = runs.run(now, None, json!({})).await;
    let gone = json!({"host": "here", "last_seen_ms": now});
    runs.write(lost, now, "run_lost", gone).await;
    for (order, want) in [
        (down(Started), [5, 4, 3, 2, 1, 0]),
        (up(Started), [0, 1, 2, 3, 4, 5]),
        (down(Took), [0, 3, 2, 1, 4, 5]),
        (up(Took), [4, 2, 1, 3, 0, 5]),
    ] {
        let filter = RunFilter {
            order,
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{order:?}");
    }
    let done = RunFilter {
        order: down(Took),
        states: vec![RunState::Succeeded],
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&done).await, [0, 2, 1, 4]);
}

#[tokio::test]
async fn a_filter_takes_several_values_and_each_choice_says_how_many_runs_it_gives() {
    let mut runs = Runs::new().await;
    let log = runs.engine.log().clone();
    let of = |p: &str, v: &str| {
        let mut version = version(v);
        version["name"] = json!(p);
        json!({"pipeline": p, "pipeline_version": version, "started_by": {"type": "agent", "name": "helper", "for_account": 1}})
    };
    let mut ids = Vec::new();
    for (start, more) in [
        (100, of("rnaseq", "1.0")),
        (200, of("rnaseq", "1.1")),
        (300, of("variants", "1.0")),
        (400, of("plots", "1.0")),
        (500, json!({})),
    ] {
        ids.push(runs.run(start, Some(start + 10), more).await);
    }
    let atlas: core_types::project::ProjectKey = "ATLAS".parse().unwrap();
    let rare: core_types::project::ProjectKey = "RARE".parse().unwrap();
    for key in [&atlas, &rare] {
        log.projects()
            .create(key.as_str(), Some(key.clone()), None)
            .await
            .unwrap();
    }
    for (run, key) in [(0, &atlas), (1, &rare), (2, &rare)] {
        log.file_run(ids[run], Filing::Project(Some(key.clone())), None)
            .await
            .unwrap();
    }
    // Only a run in an analysis is signed off.
    let analysis = log
        .analyses()
        .create("A", Some(&atlas), None)
        .await
        .unwrap();
    log.file_run(ids[0], Filing::Analysis(Some(analysis)), None)
        .await
        .unwrap();
    log.sign_off(ids[0], Verdict::Accepted, None).await.unwrap();
    let gone = runs.run(600, None, of("rnaseq", "1.0")).await;
    runs.write(
        gone,
        700,
        "run_lost",
        json!({"host": "here", "last_seen_ms": 600}),
    )
    .await;

    let two = |a: &str, b: &str| vec![a.to_owned(), b.to_owned()];
    for (what, filter, want) in [
        (
            "two pipelines",
            RunFilter {
                pipelines: two("variants", "plots"),
                ..RunFilter::default()
            },
            vec![3, 2],
        ),
        (
            "two versions of one",
            RunFilter {
                pipelines: texts("rnaseq"),
                versions: two("1.0", "1.1"),
                ..RunFilter::default()
            },
            vec![5, 1, 0],
        ),
        (
            "two projects",
            RunFilter {
                projects: vec![atlas.clone(), rare.clone()],
                ..RunFilter::default()
            },
            vec![2, 1, 0],
        ),
        (
            "a project or none",
            RunFilter {
                projects: vec![atlas.clone()],
                no_project: true,
                ..RunFilter::default()
            },
            vec![5, 4, 3, 0],
        ),
        (
            "two sign-offs",
            RunFilter {
                sign_offs: vec![SignOff::Accepted, SignOff::Rejected],
                ..RunFilter::default()
            },
            vec![0],
        ),
        (
            "two states",
            RunFilter {
                states: vec![RunState::Lost, RunState::Failed],
                ..RunFilter::default()
            },
            vec![5],
        ),
    ] {
        assert_eq!(runs.listed(&filter).await, want, "{what}");
    }

    let of = |all: &[(&str, i64)]| -> std::collections::BTreeMap<String, i64> {
        all.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
    };
    let filter = RunFilter {
        states: vec![RunState::Succeeded],
        pipelines: texts("rnaseq"),
        versions: texts("1.0"),
        projects: vec![atlas],
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&filter).await, [0]);
    let counts = engine::view::count_runs(&runs.engine, &filter)
        .await
        .unwrap();
    // Each is counted with the other filters and without its own.
    assert_eq!((counts.total, counts.succeeded, counts.lost), (1, 1, 0));
    assert_eq!(counts.projects, of(&[("ATLAS", 1)]));
    assert_eq!(counts.versions, of(&[("1.0", 1)]));
    // A version is of its pipeline, so other pipelines don't need to have it.
    assert_eq!(counts.pipelines, of(&[("rnaseq", 1)]));
    assert_eq!(counts.sign_offs, of(&[("accepted", 1)]));
    assert_eq!(counts.started_by, of(&[("agent:helper", 1)]));
    let done = RunFilter {
        states: vec![RunState::Succeeded],
        ..RunFilter::default()
    };
    let counts = engine::view::count_runs(&runs.engine, &done).await.unwrap();
    assert_eq!((counts.total, counts.succeeded, counts.lost), (6, 5, 1));
    assert_eq!(counts.projects, of(&[("-", 2), ("ATLAS", 1), ("RARE", 2)]));
    assert_eq!(
        counts.pipelines,
        of(&[("plots", 1), ("rnaseq", 2), ("variants", 1)])
    );
    assert_eq!(counts.sign_offs, of(&[("accepted", 1), ("none", 4)]));
    assert_eq!(counts.versions, of(&[]));
}

#[tokio::test]
async fn runs_are_ordered_by_any_column_and_those_without_a_value_come_last() {
    let mut runs = Runs::new().await;
    let log = runs.engine.log().clone();
    let account = |n: u32| json!({"type": "account", "account": n});
    for (number, name) in [(1_i64, "Zoe"), (2, "adam")] {
        runs.db
            .batch_execute(&format!(
                "INSERT INTO elrio_account_events (ts_ms, payload) VALUES (0, '{{}}'); \
                 INSERT INTO elrio_accounts (number, role, email, name, created_ms, seq) \
                 VALUES ({number}, 'launch', '{name}@example.com', '{name}', 0, \
                   (SELECT max(seq) FROM elrio_account_events))"
            ))
            .await
            .unwrap();
    }
    for (start, end, more) in [
        (
            100,
            Some(900),
            json!({"pipeline": "rnaseq", "started_by": account(1)}),
        ),
        (
            200,
            Some(300),
            json!({"pipeline": "Plots", "started_by": account(2)}),
        ),
        (
            300,
            Some(500),
            json!({"pipeline": "rnaseq", "started_by": {"type": "agent", "name": "helper"}}),
        ),
        (400, None, json!({})),
    ] {
        runs.run(start, end, more).await;
    }
    let ids = runs.ids.clone();
    let code = "RNASEQ".parse().unwrap();
    log.number_run(ids[1], &code, RunKind::Draft).await.unwrap();
    // RNASEQ-10 comes after RNASEQ-2, though `1` is before `2`.
    for (run, taken) in [(0, 1_i64), (2, 9)] {
        runs.db
            .execute(
                "INSERT INTO elrio_run_numbers (pipeline, kind, number, run_id, seq) \
                 SELECT pipeline, 'run', $1, 'another', seq FROM elrio_run_numbers LIMIT 1",
                &[&taken],
            )
            .await
            .unwrap();
        log.number_run(ids[run], &code, RunKind::Run).await.unwrap();
    }
    for (run, title) in [(0, "beta"), (1, "Alpha"), (2, "alpha")] {
        log.title_run(ids[run], Some(title), None).await.unwrap();
    }
    for (run, name) in [(0, "Zebra"), (2, "apes")] {
        let key: core_types::project::ProjectKey = name.to_uppercase().parse().unwrap();
        log.projects()
            .create(name, Some(key.clone()), None)
            .await
            .unwrap();
        let analysis = log.analyses().create(name, Some(&key), None).await.unwrap();
        log.file_run(ids[run], Filing::Analysis(Some(analysis)), None)
            .await
            .unwrap();
    }
    // The newest first where two have the same.
    for (order, want) in [
        (up(Title), [2, 1, 0, 3]),
        (down(Title), [0, 2, 1, 3]),
        (up(Pipeline), [1, 2, 0, 3]),
        (down(Pipeline), [2, 0, 1, 3]),
        (up(Project), [2, 0, 3, 1]),
        (down(Project), [0, 2, 3, 1]),
        (up(Analysis), [2, 0, 3, 1]),
        (up(StartedBy), [1, 2, 0, 3]),
        (down(StartedBy), [0, 2, 1, 3]),
        (up(Ended), [1, 2, 0, 3]),
        (down(Ended), [0, 2, 1, 3]),
        (up(State), [3, 2, 1, 0]),
        (down(State), [2, 1, 0, 3]),
        (up(Started), [0, 1, 2, 3]),
    ] {
        let filter = RunFilter {
            order,
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{order:?}");
        // A page further on is the same runs, whichever way it is asked for.
        let later = RunFilter { skip: 1, ..filter };
        let page = engine::view::list_runs(&runs.engine, None, 2, &later)
            .await
            .unwrap();
        let page: Vec<RunId> = page.iter().map(|r| r.run_id).collect();
        assert_eq!(page, [ids[want[1]], ids[want[2]]], "{order:?}");
    }
    let named = RunFilter {
        order: up(Name),
        ..RunFilter::default()
    };
    // RNASEQ-2, RNASEQ-10, RNASEQ-DRAFT-1, and one without a number.
    assert_eq!(runs.listed(&named).await, [0, 2, 1, 3]);
}
