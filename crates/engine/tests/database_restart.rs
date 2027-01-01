//! What must hold when the database goes away and comes back
//! (ARCHITECTURE.md §10): nothing is recorded twice or not at all, and time
//! without a database is nobody's silence.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::time::Duration;

use core_types::digest::Digest;
use core_types::event::{Event, RunStatus};
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::reuse::Actor;
use engine::eventlog::EventLog;
use engine::queue::PgQueue;
use engine::run::{AttemptOutcome, Job, TaskSpec};
use serde_json::json;
use testkit::outage::{OwnPostgres, Relay};

const LEASE: Duration = Duration::from_secs(30);

fn job(step: &str) -> TaskSpec {
    let mut identity: core_types::identity::TaskIdentity = serde_json::from_value(json!({
        "scheme": 2,
        "env_lock": {"executor": {"process": {}}, "sandbox_profile": 3, "hermetic": false},
        "command": {"argv": ["true"]},
        "inputs": {}, "params": {}, "outputs": {}
    }))
    .unwrap();
    identity.scheme = core_types::identity::IDENTITY_SCHEME;
    TaskSpec {
        run_id: RunId::new(),
        attempt: AttemptId::new(),
        step: step.parse().unwrap(),
        task_hash: identity.task_hash().unwrap(),
        identity,
        env: core_types::plan::ResolvedEnv::Process {},
        kind: core_types::spec::StepKind::Task,
        resources: Default::default(),
        input_sizes: Default::default(),
        image_ref: None,
    }
}

fn finished() -> Event {
    Event::RunFinished {
        status: RunStatus::Succeeded,
        reason: None,
    }
}

fn started() -> Event {
    Event::RunStarted {
        plan_hash: Digest::of_blob(b"plan"),
        engine_version: "test".into(),
        executor: "process".into(),
        bindings: BTreeMap::new(),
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

#[tokio::test]
async fn an_event_whose_answer_was_lost_is_recorded_once() {
    let db = testkit::fresh_db();
    let relay = Relay::new(&db);
    let log = EventLog::connect(relay.url()).await.unwrap();
    let run = RunId::new();
    // The database records it, and restarts before it can say so.
    relay.cut_after("run_finished");
    let seq = log.append(run, finished()).await.unwrap();
    assert!(relay.has_cut());
    let events = log.run_events(run).await.unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].seq, seq);
}

#[tokio::test]
async fn an_event_that_never_arrived_is_sent_again() {
    let db = testkit::fresh_db();
    let relay = Relay::new(&db);
    let log = EventLog::connect(relay.url()).await.unwrap();
    let run = RunId::new();
    relay.cut_before("run_finished");
    let seq = log.append(run, finished()).await.unwrap();
    assert!(relay.has_cut());
    let events = log.run_events(run).await.unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].seq, seq);
}

/// The network fails while the database is still writing, so when elrio is
/// back its first write is neither there nor given up.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_still_being_written_when_the_connection_is_lost_is_recorded_once() {
    let db = testkit::fresh_db();
    let relay = Relay::new(&db);
    let log = EventLog::connect(relay.url()).await.unwrap();
    let run = RunId::new();
    // Every new event waits for a lock that this test holds.
    let (holder, connection) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    holder
        .batch_execute(
            "CREATE FUNCTION wait_for_test() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               PERFORM pg_advisory_xact_lock_shared(hashtext(current_schema()));
               RETURN NEW;
             END $$;
             CREATE TRIGGER wait_for_test BEFORE INSERT ON elrio_events
               FOR EACH ROW EXECUTE FUNCTION wait_for_test();
             SELECT pg_advisory_lock(hashtext(current_schema()))",
        )
        .await
        .unwrap();
    let write = tokio::spawn({
        let log = log.clone();
        async move { log.append(run, finished()).await }
    });
    let waiting = || async {
        let row = holder
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE wait_event = 'advisory' AND query LIKE '%elrio_events%'",
                &[],
            )
            .await
            .unwrap();
        row.get::<_, i64>(0) > 0
    };
    while !waiting().await {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    relay.down();
    tokio::time::sleep(Duration::from_millis(300)).await;
    relay.up();
    // Time to connect again, look for the event and send it again.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    holder
        .batch_execute("SELECT pg_advisory_unlock(hashtext(current_schema()))")
        .await
        .unwrap();
    write.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let events = log.run_events(run).await.unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
}

#[tokio::test]
async fn a_job_whose_answer_was_lost_is_queued_and_claimed_once() {
    let db = testkit::fresh_db();
    let relay = Relay::new(&db);
    let q = PgQueue::connect(relay.url(), "q").await.unwrap();
    let spec = job("align");
    relay.cut_after(&spec.attempt.to_string());
    q.enqueue(&Job::Task(spec.clone())).await.unwrap();
    assert!(relay.has_cut());

    // The claim is made, but the worker does not hear of it: it still runs
    // the job, rather than leave it until the lease runs out.
    // The question before it names the worker too; only the claim itself has
    // the name (23 letters) right after the job's number, 1.
    relay.cut_after("\0\0\u{1}\0\0\0\u{17}worker-with-a-long-name");
    let claimed = q.claim("worker-with-a-long-name", LEASE, 3).await.unwrap();
    assert!(relay.has_cut());
    let claimed = claimed.expect("it is ours");
    assert_eq!((claimed.job, claimed.claims), (Job::Task(spec), 1));
    assert!(q.claim("other", LEASE, 3).await.unwrap().is_none());

    // Nor is its result lost, or taken for another worker's.
    relay.cut_after("cancelled");
    let done = q
        .complete(
            claimed.id,
            "worker-with-a-long-name",
            &AttemptOutcome::Cancelled,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(relay.has_cut());
    assert!(done, "it is recorded as this worker's");
}

#[tokio::test]
async fn a_change_someone_asked_for_is_never_made_twice() {
    let db = testkit::fresh_db();
    let relay = Relay::new(&db);
    let log = EventLog::connect(relay.url()).await.unwrap();
    relay.cut_after("Tumour atlas");
    let e = log
        .projects()
        .create("Tumour atlas", None, Some(Actor::Operator))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("may or may not have been"), "{e}");
    // It says to look, and there it is.
    assert_eq!(
        testkit::sql(&db, "SELECT name FROM elrio_projects"),
        ["Tumour atlas"]
    );
    assert_eq!(
        testkit::sql(&db, "SELECT count(*) FROM elrio_project_events"),
        ["1"]
    );
}

/// The run and the worker lose the database together, and the worker is
/// back first, minutes later.
#[tokio::test]
async fn time_without_a_database_is_not_silence() {
    let db = testkit::fresh_db();
    testkit::long_running_pg();
    let relay = Relay::new(&db);
    let q = PgQueue::connect(relay.url(), "q").await.unwrap();
    let log = EventLog::connect(relay.url()).await.unwrap();
    let (queued, running) = (job("queued"), job("running"));
    for spec in [&running, &queued] {
        log.run_alive(spec.run_id, "here").await.unwrap();
        log.append(spec.run_id, started()).await.unwrap();
        q.enqueue(&Job::Task(spec.clone())).await.unwrap();
    }
    let held = q.claim("w1", LEASE, 1).await.unwrap().unwrap();
    assert_eq!(held.job, Job::Task(running.clone()));

    relay.down();
    testkit::sql(
        &db,
        "UPDATE elrio_runs SET last_seen = now() - interval '5 minutes'",
    );
    testkit::sql(
        &db,
        "UPDATE elrio_tasks SET lease_expires = now() - interval '4 minutes' WHERE state = 'claimed'",
    );
    relay.up();

    // Neither run is lost, so the waiting step is there to be claimed, and
    // the running one is still its worker's.
    let next = loop {
        // A worker asks again after an error, as when its connection turns
        // out to be gone.
        if let Ok(next) = q.claim("w2", LEASE, 1).await {
            break next.expect("a job");
        }
    };
    assert_eq!(next.job, Job::Task(queued.clone()));
    assert!(q.claim("w2", LEASE, 1).await.unwrap().is_none());
    assert!(q.results(&[running.attempt]).await.unwrap().is_empty());
    let age = log
        .run_last_seen(queued.run_id)
        .await
        .unwrap()
        .unwrap()
        .ago_s;
    assert!(age < 60.0, "{age}");
    let lost = log.lost_runs(engine::run::RUN_LOST_AFTER).await.unwrap();
    assert!(lost.is_empty(), "{lost:?}");

    // Someone who never lost the database knows better.
    let steady = PgQueue::connect(&db, "q").await.unwrap();
    assert!(steady.claim("w3", LEASE, 1).await.unwrap().is_none());
    let results = steady.results(&[running.attempt]).await.unwrap();
    assert!(
        matches!(results[..], [(_, AttemptOutcome::Failed { .. }, _)]),
        "{results:?}"
    );
}

/// A database that has run for long crashes and recovers, and someone new is
/// there before the run and its worker are back.
#[tokio::test]
async fn someone_new_after_a_crash_takes_nobody_for_lost() {
    if std::env::var_os("ELRIO_TEST_DOCKER").is_none() {
        eprintln!("skipped: set ELRIO_TEST_DOCKER=1");
        return;
    }
    let pg = OwnPostgres::new();
    let spec = job("queued");
    {
        let q = PgQueue::connect(&pg.url(), "q").await.unwrap();
        let log = EventLog::connect(&pg.url()).await.unwrap();
        log.run_alive(spec.run_id, "here").await.unwrap();
        log.append(spec.run_id, started()).await.unwrap();
        q.enqueue(&Job::Task(spec.clone())).await.unwrap();
    }
    // Longer than a run may be silent.
    tokio::time::sleep(engine::run::RUN_LOST_AFTER + Duration::from_secs(5)).await;
    pg.crash();

    let log = EventLog::connect(&pg.url()).await.unwrap();
    let lost = log.lost_runs(engine::run::RUN_LOST_AFTER).await.unwrap();
    assert!(lost.is_empty(), "{lost:?}");
    let age = log.run_last_seen(spec.run_id).await.unwrap().unwrap().ago_s;
    assert!(age < 60.0, "{age}");
    let q = PgQueue::connect(&pg.url(), "q").await.unwrap();
    let next = q.claim("new", LEASE, 1).await.unwrap();
    assert_eq!(next.expect("not cancelled").job, Job::Task(spec));
}

#[tokio::test]
async fn a_connection_nobody_uses_is_closed_and_not_made_again() {
    let db = testkit::fresh_db();
    let name = format!("unused-{}", ulid::Ulid::generate());
    let relay = Relay::new(&format!("{db}&application_name={name}"));
    let open = || {
        testkit::sql(
            &db,
            &format!("SELECT count(*) FROM pg_stat_activity WHERE application_name = '{name}'"),
        )[0]
        .clone()
    };
    let q = PgQueue::connect(relay.url(), "q").await.unwrap();
    let patient = q.patient(CancellationToken::new());
    assert_eq!(open(), "1");
    drop((q, patient));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(open(), "0");
}
