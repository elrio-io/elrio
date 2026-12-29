//! Using the database while others connect to it, and databases that an
//! older elrio made (ARCHITECTURE.md §10). Tests that need made-up future
//! migrations are in `src/migrations.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use engine::eventlog::EventLog;

/// A plain connection that does not look at the tables.
async fn raw(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
}

/// The clash of 2026-12-22: a page read one table and then another, while a
/// connecting command locked them in the other order.
#[tokio::test]
async fn reading_runs_never_clashes_with_a_command_that_connects() {
    let db = testkit::fresh_db();
    EventLog::connect(&db).await.unwrap();
    let mut reader = raw(&db).await;
    let page = reader.transaction().await.unwrap();
    page.query("SELECT 1 FROM elrio_tasks", &[]).await.unwrap();
    let url = db.clone();
    let connecting = tokio::spawn(async move { EventLog::connect(&url).await.map(|_| ()) });
    // Long enough for it to reach the table the page has read.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let read = page.query("SELECT 1 FROM elrio_run_filings", &[]).await;
    let connected = tokio::time::timeout(Duration::from_secs(20), connecting).await;
    assert!(read.is_ok(), "the page's read failed: {read:?}");
    connected
        .expect("connecting waited for the page")
        .unwrap()
        .unwrap();
}
