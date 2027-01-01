//! The Postgres event log (ARCHITECTURE.md §10).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::Digest;
use core_types::event::{Event, RunStatus};
use core_types::ids::RunId;
use engine::eventlog::EventLog;

#[tokio::test]
async fn append_read_and_reject_mutation() {
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let run = RunId::new();
    let s1 = log
        .append(
            run,
            Event::RunFinished {
                status: RunStatus::Succeeded,
                reason: None,
            },
        )
        .await
        .unwrap();
    let s2 = log
        .append(
            run,
            Event::RunFinished {
                status: RunStatus::Failed,
                reason: None,
            },
        )
        .await
        .unwrap();
    assert!(s2 > s1);
    let events = log.run_events(run).await.unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1].event,
        Event::RunFinished {
            status: RunStatus::Failed,
            reason: None,
        }
    );

    // Append-only is enforced by the database, not just by the API.
    let (client, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    for sql in [
        "UPDATE elrio_events SET kind = 'x'",
        "DELETE FROM elrio_events",
        "TRUNCATE elrio_events CASCADE",
    ] {
        let err = client.batch_execute(sql).await.unwrap_err();
        assert!(
            err.as_db_error().unwrap().message().contains("append-only"),
            "{sql}: {err}"
        );
    }
    assert_eq!(log.all_events().await.unwrap().len(), 2);
}

#[tokio::test]
async fn commit_events_index_their_blobs_and_logs_are_shared() {
    let db = testkit::fresh_db();
    let (a, b) = (
        EventLog::connect(&db).await.unwrap(),
        EventLog::connect(&db).await.unwrap(),
    );
    let (blob, manifest, task) = (
        Digest::of_blob(b"b"),
        Digest::of_blob(b"m"),
        Digest::of_blob(b"t"),
    );
    let run = RunId::new();
    a.append(
        run,
        Event::RunStarted {
            plan_hash: task,
            engine_version: "x".into(),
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
    )
    .await
    .unwrap();
    a.append(
        run,
        Event::OutputsCommitted {
            step: "s".parse().unwrap(),
            task_hash: task,
            manifest,
            blobs: vec![blob],
        },
    )
    .await
    .unwrap();
    // A second connection (another orchestrator) sees the same history.
    assert_eq!(b.producers(blob).await.unwrap().len(), 1);
    assert_eq!(b.producers(manifest).await.unwrap().len(), 1);
    assert!(b.producers(task).await.unwrap().is_empty());
    assert_eq!(b.latest_run().await.unwrap(), Some(run));
}
