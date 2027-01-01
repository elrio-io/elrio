//! Analyses (ARCHITECTURE.md §18): numbered in the install, named, and
//! holding the runs that tried to answer one question. A run in an analysis
//! is in the analysis's project.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::event::{Event, Verdict};
use core_types::ids::RunId;
use core_types::project::{AnalysisNumber, PipelineCode, ProjectKey, RunKind};
use core_types::reuse::Actor;
use engine::eventlog::{EventLog, Filing};

fn key(k: &str) -> ProjectKey {
    k.parse().unwrap()
}

fn analysis(n: u64) -> AnalysisNumber {
    AnalysisNumber::new(n).unwrap()
}

/// A database with `rnaseq` in its catalogue and the project ATLAS.
async fn setup() -> EventLog {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    log.catalogue()
        .add_pipeline(&"rnaseq".parse().unwrap(), None, Actor::Operator)
        .await
        .unwrap();
    log.projects()
        .create("Tumour atlas", Some(key("ATLAS")), None)
        .await
        .unwrap();
    log
}

/// A started, numbered run of `rnaseq`.
async fn run(log: &EventLog) -> RunId {
    let run = RunId::new();
    log.append(
        run,
        Event::RunStarted {
            plan_hash: core_types::Digest::of_blob(b"plan"),
            engine_version: "test".into(),
            executor: "process".into(),
            bindings: Default::default(),
            reuse: None,
            pipeline: Some("rnaseq".parse().unwrap()),
            samplesheets: Default::default(),
            started_by: None,
            approved_by: None,
            pipeline_version: None,
            results: Default::default(),
            settings: Default::default(),
            left_out: Default::default(),
        },
    )
    .await
    .unwrap();
    let code: PipelineCode = "RNASEQ".parse().unwrap();
    log.number_run(run, &code, RunKind::Run).await.unwrap();
    run
}

#[tokio::test]
async fn analyses_are_numbered_in_order_and_names_may_repeat() {
    let log = setup().await;
    let analyses = log.analyses();
    let a = analyses
        .create("Batch 3 quantification", Some(&key("ATLAS")), None)
        .await
        .unwrap();
    let b = analyses
        .create("Batch 3 quantification", None, None)
        .await
        .unwrap();
    assert_eq!((a, b), (analysis(1), analysis(2)));
    // A name must say something, and an unknown project adds nothing.
    assert!(analyses.create("  ", None, None).await.is_err());
    let err = analyses
        .create("Elsewhere", Some(&key("NOPE")), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no project NOPE"), "{err}");
    analyses
        .rename(b, "Batch 3, second look", None)
        .await
        .unwrap();
    let all = analyses.list().await.unwrap();
    let named: Vec<(u64, &str, Option<&str>)> = all
        .iter()
        .map(|v| {
            (
                v.number.get(),
                v.name.as_str(),
                v.project.as_ref().map(ProjectKey::as_str),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            (1, "Batch 3 quantification", Some("ATLAS")),
            (2, "Batch 3, second look", None)
        ]
    );
    // Numbers given at the same moment never collide.
    let mut tasks = Vec::new();
    for i in 0..6 {
        let analyses = log.analyses();
        tasks.push(tokio::spawn(async move {
            analyses
                .create(&format!("At once {i}"), None, None)
                .await
                .unwrap()
                .get()
        }));
    }
    let mut numbers = Vec::new();
    for t in tasks {
        numbers.push(t.await.unwrap());
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (3..=8).collect::<Vec<u64>>());
}

#[tokio::test]
async fn joining_an_analysis_is_kept_in_the_runs_history() {
    let log = setup().await;
    let n = log
        .analyses()
        .create("Batch 3 quantification", Some(&key("ATLAS")), None)
        .await
        .unwrap();
    // A run still going joins.
    let r = run(&log).await;
    let agent = Actor::agent("claude-code");
    assert!(
        log.file_run(r, Filing::Analysis(Some(n)), Some(agent.clone()))
            .await
            .unwrap()
    );
    let place = log.run_place(r).await.unwrap();
    assert_eq!(place.analysis, Some(n));
    assert_eq!(place.project, Some(key("ATLAS")));
    // Joining again changes nothing.
    assert!(
        !log.file_run(r, Filing::Analysis(Some(n)), None)
            .await
            .unwrap()
    );
    // It cannot be filed in another project while in the analysis.
    let err = log
        .file_run(r, Filing::Project(None), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("analysis 1"), "{err}");
    // Moving the analysis moves the run, without a filing of its own.
    assert!(log.analyses().file(n, None, None).await.unwrap());
    assert_eq!(log.run_place(r).await.unwrap().project, None);
    assert!(
        log.analyses()
            .file(n, Some(&key("ATLAS")), None)
            .await
            .unwrap()
    );
    // Leaving keeps the project it had through the analysis.
    assert!(
        log.file_run(r, Filing::Analysis(None), Some(Actor::Operator))
            .await
            .unwrap()
    );
    let place = log.run_place(r).await.unwrap();
    assert_eq!(place.analysis, None);
    assert_eq!(place.project, Some(key("ATLAS")));
    let filings: Vec<(Option<AnalysisNumber>, Option<ProjectKey>, Option<Actor>)> = log
        .run_events(r)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            Event::RunFiled {
                analysis,
                project,
                by,
            } => Some((analysis, project, by)),
            _ => None,
        })
        .collect();
    assert_eq!(
        filings,
        [
            (Some(n), Some(key("ATLAS")), Some(agent)),
            (None, Some(key("ATLAS")), Some(Actor::Operator)),
        ]
    );
    // The project counts the run once, and the analysis none now.
    let atlas = log.projects().list().await.unwrap();
    assert_eq!(atlas[0].runs, 1);
    assert_eq!(log.analyses().list().await.unwrap()[0].runs, 0);
}

/// Ends a run with this status.
async fn finish(log: &EventLog, run: RunId, status: core_types::event::RunStatus) {
    log.append(
        run,
        Event::RunFinished {
            status,
            reason: None,
        },
    )
    .await
    .unwrap();
}

/// A run of `rnaseq` that succeeded, in analysis 1 ("Batch 3").
async fn succeeded_in_batch(log: &EventLog) -> RunId {
    let r = run(log).await;
    finish(log, r, core_types::event::RunStatus::Succeeded).await;
    log.file_run(r, Filing::Analysis(Some(analysis(1))), None)
        .await
        .unwrap();
    r
}

async fn batch(log: &EventLog) {
    log.analyses().create("Batch 3", None, None).await.unwrap();
}

#[tokio::test]
async fn only_a_run_that_succeeded_can_be_accepted() {
    let log = setup().await;
    batch(&log).await;
    let failed = run(&log).await;
    finish(&log, failed, core_types::event::RunStatus::Failed).await;
    log.file_run(failed, Filing::Analysis(Some(analysis(1))), None)
        .await
        .unwrap();
    let err = log
        .sign_off(failed, Verdict::Accepted, Some(Actor::Operator))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("only a run that succeeded"),
        "{err}"
    );
    // A run still going cannot be accepted either; a failed one can be rejected.
    let going = run(&log).await;
    log.file_run(going, Filing::Analysis(Some(analysis(1))), None)
        .await
        .unwrap();
    assert!(log.sign_off(going, Verdict::Accepted, None).await.is_err());
    let rejected = Verdict::Rejected {
        reason: Some("a FASTQ file was cut short".into()),
    };
    assert!(log.sign_off(failed, rejected, None).await.unwrap());
    let ok = succeeded_in_batch(&log).await;
    assert!(log.sign_off(ok, Verdict::Accepted, None).await.unwrap());
}

#[tokio::test]
async fn a_rejection_may_leave_out_its_reason() {
    let log = setup().await;
    batch(&log).await;
    let r = succeeded_in_batch(&log).await;
    let rejected = |reason: Option<&str>| Verdict::Rejected {
        reason: reason.map(Into::into),
    };
    // Only spaces are no reason, and the history then has none.
    for none in [Some("  "), None] {
        log.sign_off(r, rejected(none), None).await.unwrap();
        let kept = log.verdict(r).await.unwrap().unwrap().0;
        assert_eq!(kept, rejected(None));
        let written = serde_json::to_string(&kept).unwrap();
        assert_eq!(written, r#"{"type":"rejected"}"#);
        assert_eq!(
            serde_json::from_str::<Verdict>(&written).unwrap(),
            rejected(None)
        );
    }
    // A reason can be added later, and is read as it always was.
    let swapped = rejected(Some("swapped"));
    assert!(log.sign_off(r, swapped.clone(), None).await.unwrap());
    assert_eq!(log.verdict(r).await.unwrap().unwrap().0, swapped);
    assert_eq!(
        serde_json::from_str::<Verdict>(r#"{"type":"rejected","reason":"swapped"}"#).unwrap(),
        swapped
    );
    let long = "x".repeat(501);
    assert!(log.sign_off(r, rejected(Some(&long)), None).await.is_err());
}

#[tokio::test]
async fn a_verdict_is_kept_in_the_runs_history_with_who_gave_it() {
    let log = setup().await;
    batch(&log).await;
    let old = succeeded_in_batch(&log).await;
    let new = succeeded_in_batch(&log).await;
    let sam = Actor::Account {
        account: core_types::account::AccountNumber::new(2).unwrap(),
    };
    assert!(
        log.sign_off(old, Verdict::Accepted, Some(sam.clone()))
            .await
            .unwrap()
    );
    // The same verdict again changes nothing.
    assert!(
        !log.sign_off(old, Verdict::Accepted, Some(sam.clone()))
            .await
            .unwrap()
    );
    let superseded = Verdict::Superseded { by_run: new };
    assert!(
        log.sign_off(old, superseded.clone(), Some(sam.clone()))
            .await
            .unwrap()
    );
    // A run cannot be superseded by itself.
    assert!(
        log.sign_off(new, Verdict::Superseded { by_run: new }, None)
            .await
            .is_err()
    );
    let verdicts: Vec<(Verdict, Option<Actor>)> = log
        .run_events(old)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            Event::RunSignedOff {
                analysis: a,
                verdict,
                by,
            } => {
                assert_eq!(a, analysis(1));
                Some((verdict, by))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        verdicts,
        [
            (Verdict::Accepted, Some(sam.clone())),
            (superseded, Some(sam))
        ]
    );
    // Clearing goes back to none, and clearing none changes nothing.
    assert!(log.sign_off(old, Verdict::Cleared, None).await.unwrap());
    assert!(log.sign_off(old, Verdict::Cleared, None).await.is_err());
}

#[tokio::test]
async fn a_run_outside_an_analysis_cannot_be_signed_off() {
    let log = setup().await;
    let r = run(&log).await;
    finish(&log, r, core_types::event::RunStatus::Succeeded).await;
    let err = log.sign_off(r, Verdict::Accepted, None).await.unwrap_err();
    assert!(err.to_string().contains("not in an analysis"), "{err}");
}

#[tokio::test]
async fn a_run_with_a_verdict_cannot_leave_its_analysis() {
    let log = setup().await;
    batch(&log).await;
    log.analyses().create("Batch 4", None, None).await.unwrap();
    let r = succeeded_in_batch(&log).await;
    log.sign_off(r, Verdict::Accepted, None).await.unwrap();
    for to in [Some(analysis(2)), None] {
        let err = log
            .file_run(r, Filing::Analysis(to), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("clear its verdict"), "{err}");
    }
    // Superseded only by a run in the same analysis.
    let elsewhere = run(&log).await;
    finish(&log, elsewhere, core_types::event::RunStatus::Succeeded).await;
    log.file_run(elsewhere, Filing::Analysis(Some(analysis(2))), None)
        .await
        .unwrap();
    assert!(
        log.sign_off(r, Verdict::Superseded { by_run: elsewhere }, None)
            .await
            .is_err()
    );
    // Cleared, it moves.
    log.sign_off(r, Verdict::Cleared, None).await.unwrap();
    assert!(
        log.file_run(r, Filing::Analysis(Some(analysis(2))), None)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn analyses_are_let_go_when_whoever_asked_to_hold_them_stops_waiting() {
    let db = testkit::fresh_db();
    let ours = EventLog::connect(&db).await.unwrap();
    let theirs = EventLog::connect(&db).await.unwrap();
    // Gone at any moment: before, while and after the database gives the lock.
    for n in 0..100 {
        let wait = std::time::Duration::from_micros(n * 20);
        let analyses = ours.analyses();
        drop(tokio::time::timeout(wait, analyses.hold_still()).await);
    }
    let wait = std::time::Duration::from_secs(10);
    let analyses = theirs.analyses();
    let held = tokio::time::timeout(wait, analyses.hold_still()).await;
    held.expect("the lock stayed taken").unwrap();
}
