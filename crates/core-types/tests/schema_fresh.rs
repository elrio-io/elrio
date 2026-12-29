//! Fails if `schema/` is stale. Regenerate with `cargo run -p cli -- schema --out schema`
//! or `UPDATE_SCHEMA=1 cargo test -p core-types --test schema_fresh`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

#[test]
fn checked_in_schemas_are_up_to_date() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema");
    let update = std::env::var_os("UPDATE_SCHEMA").is_some();
    for (name, generated) in core_types::schema::all() {
        let path = dir.join(name);
        if update {
            std::fs::write(&path, &generated).unwrap();
            continue;
        }
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            on_disk == generated,
            "schema/{name} is stale; run `UPDATE_SCHEMA=1 cargo test -p core-types --test schema_fresh`"
        );
    }
}
