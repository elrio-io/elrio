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
use engine::run_filter::{RunFilter, RunOrder, SignOff};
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
        if filter.state.is_none() {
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
        pipeline: text(pipeline),
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&RunFilter::default()).await, [5, 4, 3, 2, 1, 0]);
    assert_eq!(runs.listed(&of("rnaseq")).await, [5, 2, 1, 0]);
    assert_eq!(runs.listed(&of("rna")).await, [0; 0]);
    for (v, want) in [("1.0", vec![5, 0]), ("1.1", vec![1]), ("draft", vec![2])] {
        let filter = RunFilter {
            version: text(v),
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
            started_by: text(by),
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
        started_by: text("account:2"),
        pipeline: text("rnaseq"),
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
            sign_off: Some(said),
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
        (RunOrder::Newest, [5, 4, 3, 2, 1, 0]),
        (RunOrder::Oldest, [0, 1, 2, 3, 4, 5]),
        (RunOrder::Longest, [0, 3, 2, 1, 4, 5]),
        (RunOrder::Shortest, [4, 1, 2, 3, 0, 5]),
    ] {
        let filter = RunFilter {
            order,
            ..RunFilter::default()
        };
        assert_eq!(runs.listed(&filter).await, want, "{order:?}");
    }
    let done = RunFilter {
        order: RunOrder::Longest,
        state: Some(RunState::Succeeded),
        ..RunFilter::default()
    };
    assert_eq!(runs.listed(&done).await, [0, 2, 1, 4]);
}
