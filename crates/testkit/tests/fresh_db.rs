//! Test schemas in the shared test Postgres.

#![allow(clippy::unwrap_used, clippy::expect_used)]

fn exists(name: &str) -> bool {
    let url = testkit::fresh_db();
    !testkit::sql(
        &url,
        &format!("SELECT 1 FROM pg_namespace WHERE nspname = '{name}'"),
    )
    .is_empty()
}

#[test]
fn test_schemas_older_than_a_day_are_removed() {
    // One made two days ago, as an earlier run would have left it.
    let two_days = 2 * 24 * 60 * 60 * 1000;
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
    let old = ulid::Ulid::from_parts(now - two_days, 7)
        .to_string()
        .to_lowercase();
    let old = format!("t_{old}");
    let url = testkit::fresh_db();
    testkit::sql(&url, &format!("CREATE SCHEMA {old}"));
    assert!(exists(&old));
    // A schema of this run stays.
    let new = url.split("search_path%3D").nth(1).unwrap().to_owned();
    assert!(testkit::sweep_old_schemas(testkit::OLD_SCHEMA_MS, 1000) >= 1);
    assert!(!exists(&old));
    assert!(exists(&new));
}
