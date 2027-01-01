//! Projects and run numbers (ARCHITECTURE.md §18): numbers come from the
//! pipeline's code, draft runs are counted on their own, and projects are
//! optional.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::event::{Event, RunStatus};
use core_types::ids::RunId;
use core_types::project::{PipelineCode, ProjectKey, RunKind, RunNumber, RunRef};
use core_types::reuse::Actor;
use engine::eventlog::{EventLog, Filing};

fn key(k: &str) -> ProjectKey {
    k.parse().unwrap()
}

fn code(c: &str) -> PipelineCode {
    c.parse().unwrap()
}

fn number(n: &str) -> RunNumber {
    n.parse().unwrap()
}

fn started() -> Event {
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
    }
}

/// A database with the pipeline `rnaseq` (code `RNASEQ`) in its catalogue.
async fn with_rnaseq(db: &str) -> EventLog {
    let log = EventLog::connect(db).await.unwrap();
    let added = log
        .catalogue()
        .add_pipeline(&"rnaseq".parse().unwrap(), None, Actor::Operator)
        .await
        .unwrap();
    assert_eq!(added, code("RNASEQ"));
    log
}

#[tokio::test]
async fn a_database_starts_with_no_projects() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    assert!(log.projects().list().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_pipelines_code_is_never_given_twice() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let catalogue = log.catalogue();
    let name = |n: &str| n.parse().unwrap();
    // Suggested from the name: its letters and digits, in capitals.
    assert_eq!(
        catalogue
            .add_pipeline(&name("rnaseq"), None, Actor::Operator)
            .await
            .unwrap(),
        code("RNASEQ")
    );
    // A code asked for that is taken is refused, and adds nothing.
    let err = catalogue
        .add_pipeline(&name("rna_seq"), Some(code("RNASEQ")), Actor::Operator)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("code RNASEQ is taken"), "{err}");
    // Without one, the suggestion avoids taken codes.
    assert_eq!(
        catalogue
            .add_pipeline(&name("rna_seq"), None, Actor::Operator)
            .await
            .unwrap(),
        code("RNASEQ2")
    );
    // A name joins once.
    let err = catalogue
        .add_pipeline(&name("rnaseq"), None, Actor::Operator)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("already in the catalogue"),
        "{err}"
    );
    assert_eq!(
        catalogue.code_of(&name("rna_seq")).await.unwrap(),
        Some(code("RNASEQ2"))
    );
}

#[tokio::test]
async fn a_number_is_never_reused_even_when_a_run_fails_at_once() {
    let log = with_rnaseq(&testkit::fresh_db()).await;
    let a = RunId::new();
    log.append(a, started()).await.unwrap();
    assert_eq!(
        log.number_run(a, &code("RNASEQ"), RunKind::Run)
            .await
            .unwrap(),
        number("RNASEQ-1")
    );
    log.append(
        a,
        Event::RunFinished {
            status: RunStatus::Failed,
            reason: None,
        },
    )
    .await
    .unwrap();
    let b = RunId::new();
    log.append(b, started()).await.unwrap();
    assert_eq!(
        log.number_run(b, &code("RNASEQ"), RunKind::Run)
            .await
            .unwrap(),
        number("RNASEQ-2")
    );
    // Drafts are counted on their own.
    let c = RunId::new();
    log.append(c, started()).await.unwrap();
    assert_eq!(
        log.number_run(c, &code("RNASEQ"), RunKind::Draft)
            .await
            .unwrap(),
        number("RNASEQ-DRAFT-1")
    );
    assert_eq!(
        log.resolve(&RunRef::Number(number("rnaseq-1")))
            .await
            .unwrap(),
        Some(a)
    );
    assert_eq!(
        log.resolve(&RunRef::Number(number("RNASEQ-DRAFT-1")))
            .await
            .unwrap(),
        Some(c)
    );
}

#[tokio::test]
async fn runs_numbered_at_the_same_time_get_different_numbers() {
    let db = testkit::fresh_db();
    with_rnaseq(&db).await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let db = db.clone();
        tasks.push(tokio::spawn(async move {
            let log = EventLog::connect(&db).await.unwrap();
            let run = RunId::new();
            log.append(run, started()).await.unwrap();
            log.number_run(run, &code("RNASEQ"), RunKind::Run)
                .await
                .unwrap()
                .number
        }));
    }
    let mut numbers = Vec::new();
    for t in tasks {
        numbers.push(t.await.unwrap());
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=8).collect::<Vec<u64>>());
}

#[tokio::test]
async fn a_plan_of_no_pipeline_in_the_catalogue_is_refused() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let run = RunId::new();
    log.append(run, started()).await.unwrap();
    let err = log
        .number_run(run, &code("NOPE"), RunKind::Run)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("NOPE"), "{err}");
    assert_eq!(log.run_events(run).await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_unknown_project_files_nothing() {
    let log = with_rnaseq(&testkit::fresh_db()).await;
    let run = RunId::new();
    log.append(run, started()).await.unwrap();
    let err = log
        .file_run(run, Filing::Project(Some(key("NOPE"))), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no project NOPE"), "{err}");
    assert_eq!(log.run_events(run).await.unwrap().len(), 1);
    log.projects()
        .create("Tumour atlas", Some(key("ATLAS")), None)
        .await
        .unwrap();
    log.file_run(run, Filing::Project(Some(key("ATLAS"))), None)
        .await
        .unwrap();
    assert!(log.run_events(run).await.unwrap().iter().any(|e| matches!(
        &e.event,
        Event::RunFiled { project: Some(p), .. } if *p == key("ATLAS")
    )));
}

#[tokio::test]
async fn a_project_key_is_never_given_twice() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let projects = log.projects();
    projects
        .create("Tumour atlas", Some(key("ATLAS")), None)
        .await
        .unwrap();
    let err = projects
        .create("Another atlas", Some(key("ATLAS")), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ATLAS is taken"), "{err}");
    // Without a key, one is suggested from the name, avoiding taken ones.
    let k = projects.create("Atlas", None, None).await.unwrap();
    assert_eq!(k, key("ATLAS2"));
    projects
        .rename(&key("ATLAS"), "Tumour atlas 2026", None)
        .await
        .unwrap();
    let names: Vec<String> = projects
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert!(names.contains(&"Tumour atlas 2026".to_owned()), "{names:?}");
}

#[tokio::test]
async fn filing_a_run_is_kept_in_its_history() {
    let log = with_rnaseq(&testkit::fresh_db()).await;
    let projects = log.projects();
    projects
        .create("Tumour atlas", Some(key("ATLAS")), None)
        .await
        .unwrap();
    projects
        .create("Heart study", Some(key("HEART")), None)
        .await
        .unwrap();
    let run = RunId::new();
    log.append(run, started()).await.unwrap();
    log.number_run(run, &code("RNASEQ"), RunKind::Run)
        .await
        .unwrap();
    let agent = Actor::agent("claude-code");
    assert!(
        log.file_run(
            run,
            Filing::Project(Some(key("ATLAS"))),
            Some(Actor::Operator)
        )
        .await
        .unwrap()
    );
    assert!(
        log.file_run(
            run,
            Filing::Project(Some(key("HEART"))),
            Some(agent.clone())
        )
        .await
        .unwrap()
    );
    // Filing it where it already is changes nothing, and records nothing.
    assert!(
        !log.file_run(run, Filing::Project(Some(key("HEART"))), None)
            .await
            .unwrap()
    );
    assert!(
        log.file_run(run, Filing::Project(None), Some(Actor::Operator))
            .await
            .unwrap()
    );
    let filings: Vec<(Option<ProjectKey>, Option<Actor>)> = log
        .run_events(run)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.event {
            Event::RunFiled { project, by, .. } => Some((project, by)),
            _ => None,
        })
        .collect();
    assert_eq!(
        filings,
        vec![
            (Some(key("ATLAS")), Some(Actor::Operator)),
            (Some(key("HEART")), Some(agent)),
            (None, Some(Actor::Operator)),
        ]
    );
    assert_eq!(log.run_project(run).await.unwrap(), None);
    // The number stays.
    assert_eq!(
        log.resolve(&RunRef::Number(number("RNASEQ-1")))
            .await
            .unwrap(),
        Some(run)
    );
    // Each project counts only the runs filed in it now.
    for p in log.projects().list().await.unwrap() {
        assert_eq!(p.runs, 0, "{p:?}");
    }
}

#[tokio::test]
async fn membership_is_kept_in_the_projects_history() {
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let atlas: ProjectKey = "ATLAS".parse().unwrap();
    log.projects()
        .create("Tumour atlas", Some(atlas.clone()), None)
        .await
        .unwrap();
    let projects = log.projects();
    let sam = core_types::account::AccountNumber::new(2).unwrap();
    let priya = Actor::Account {
        account: core_types::account::AccountNumber::new(1).unwrap(),
    };
    assert!(
        projects
            .add_member(&atlas, sam, priya.clone())
            .await
            .unwrap()
    );
    // Adding again changes nothing.
    assert!(
        !projects
            .add_member(&atlas, sam, priya.clone())
            .await
            .unwrap()
    );
    assert_eq!(projects.members(&atlas).await.unwrap(), [sam]);
    assert_eq!(
        projects.of(sam).await.unwrap(),
        std::slice::from_ref(&atlas)
    );
    assert!(
        projects
            .remove_member(&atlas, sam, priya.clone())
            .await
            .unwrap()
    );
    assert!(!projects.remove_member(&atlas, sam, priya).await.unwrap());
    assert!(projects.members(&atlas).await.unwrap().is_empty());
    // Both changes are in the project's history, which cannot change.
    let (client, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let kinds: Vec<String> = client
        .query(
            "SELECT payload->>'type' FROM elrio_project_events ORDER BY seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(kinds, ["created", "member_added", "member_removed"]);
    assert!(
        client
            .execute("DELETE FROM elrio_project_events", &[])
            .await
            .is_err()
    );
}

/// Two admins add overlapping folders at the same moment, through one
/// `elrio serve`, whose requests share a connection to the database.
#[tokio::test(flavor = "multi_thread")]
async fn overlapping_folders_added_at_once_are_never_both_kept() {
    let log = EventLog::connect(&testkit::fresh_db()).await.unwrap();
    let projects = log.projects();
    for k in ["ATLAS", "CLIENTX"] {
        projects.create(k, Some(key(k)), None).await.unwrap();
    }
    for i in 0..20 {
        let (above, inside) = (format!("s3://lab/c{i}/"), format!("s3://lab/c{i}/reads/"));
        let (atlas, clientx) = (key("ATLAS"), key("CLIENTX"));
        let (a, b) = tokio::join!(
            projects.add_folder(&atlas, &above, Actor::Operator),
            projects.add_folder(&clientx, &inside, Actor::Operator),
        );
        assert!(a.is_ok() != b.is_ok(), "exactly one is kept: {a:?} {b:?}");
    }
    assert_eq!(projects.folders().await.unwrap().len(), 20);
}

/// As when the browser that asked goes away half way.
#[tokio::test]
async fn a_folder_change_cut_off_half_way_does_not_block_other_processes() {
    let db = testkit::fresh_db();
    let ours = EventLog::connect(&db).await.unwrap();
    let theirs = EventLog::connect(&db).await.unwrap();
    let atlas = key("ATLAS");
    ours.projects()
        .create("ATLAS", Some(atlas.clone()), None)
        .await
        .unwrap();
    for i in 0..40 {
        let projects = ours.projects();
        let folder = format!("s3://lab/c{i}/");
        let change = projects.add_folder(&atlas, &folder, Actor::Operator);
        let _ = tokio::time::timeout(std::time::Duration::from_micros(i * 250), change).await;
    }
    theirs
        .projects()
        .add_folder(&atlas, "s3://lab/last/", Actor::Operator)
        .await
        .unwrap();
}
