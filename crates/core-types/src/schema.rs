//! JSON Schemas generated from the Rust types. These are checked in under
//! `schema/` and must never be edited by hand.

use crate::event::LoggedEvent;
use crate::install::{InstallEvent, StoreMarker};
use crate::plan::Lockfile;
use crate::spec::Spec;

/// `(file name, pretty JSON)` for every published schema.
pub fn all() -> Vec<(&'static str, String)> {
    fn render(s: schemars::Schema) -> String {
        let mut out = serde_json::to_string_pretty(&s).unwrap_or_default();
        out.push('\n');
        out
    }
    vec![
        ("spec.schema.json", render(schemars::schema_for!(Spec))),
        (
            "lockfile.schema.json",
            render(schemars::schema_for!(Lockfile)),
        ),
        (
            "event.schema.json",
            render(schemars::schema_for!(LoggedEvent)),
        ),
        (
            "install-event.schema.json",
            render(schemars::schema_for!(InstallEvent)),
        ),
        (
            "store-marker.schema.json",
            render(schemars::schema_for!(StoreMarker)),
        ),
    ]
}
