//! Fails if `schema/api.schema.json` is stale. Regenerate with
//! `UPDATE_SCHEMA=1 cargo test -p engine --test api_schema_fresh`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

#[test]
fn the_api_schema_and_openapi_document_are_up_to_date() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema");
    for (name, generated) in [engine::view::api_schema(), engine::api::openapi_file()] {
        let path = dir.join(name);
        if std::env::var_os("UPDATE_SCHEMA").is_some() {
            std::fs::write(&path, &generated).unwrap();
            continue;
        }
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            on_disk == generated,
            "schema/{name} is stale; run `UPDATE_SCHEMA=1 cargo test -p engine --test api_schema_fresh`"
        );
    }
}

#[test]
fn every_schema_the_openapi_document_names_is_in_it() {
    let doc = engine::api::openapi();
    let text = serde_json::to_string(&doc).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for part in text.split("#/components/schemas/").skip(1) {
        let name: String = part
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        assert!(
            schemas.contains_key(&name),
            "{name} is referred to but not defined"
        );
    }
    assert_eq!(doc["openapi"], "3.1.0");
}
