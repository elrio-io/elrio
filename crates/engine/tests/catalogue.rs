//! The pipeline catalogue's history (ARCHITECTURE.md §17).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use core_types::Digest;
use core_types::catalogue::PipelineSource;
use core_types::reuse::Actor;
use core_types::spec::Spec;
use engine::eventlog::EventLog;
use serde_json::json;

#[tokio::test]
async fn the_catalogue_history_cannot_be_changed() {
    let db = testkit::fresh_db();
    let log = EventLog::connect(&db).await.unwrap();
    let spec: Spec = serde_json::from_value(json!({ "scheme": 1, "steps": {} })).unwrap();
    let source = PipelineSource::Local {
        path: "/pipelines/count".into(),
    };
    log.catalogue()
        .add(
            &"count".parse().unwrap(),
            "1.0",
            Digest::of_blob(b"tree"),
            &source,
            &spec,
            None,
            Actor::Operator,
        )
        .await
        .unwrap();
    // The pipeline joining, then its first version.
    let before = log.catalogue().history("count").await.unwrap();
    assert_eq!(before.len(), 2);
    let (client, conn) = tokio_postgres::connect(&db, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    for sql in [
        "UPDATE elrio_catalogue_events SET ts_ms = 0",
        "DELETE FROM elrio_catalogue_events",
        "TRUNCATE elrio_catalogue_events CASCADE",
    ] {
        let err = client.batch_execute(sql).await.unwrap_err();
        assert!(
            err.as_db_error().unwrap().message().contains("append-only"),
            "{sql}: {err}"
        );
    }
    assert_eq!(log.catalogue().history("count").await.unwrap(), before);
}
