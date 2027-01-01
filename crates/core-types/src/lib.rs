//! Core types shared by every crate: digests, canonical hashing, the spec,
//! the resolved plan, task identity, output manifests and events.
//!
//! Every type that is hashed lives here, so that the hashing rules in
//! `ARCHITECTURE.md` §3 can be enforced in one place.

pub mod account;
pub mod build;
pub mod canonical;
pub mod catalogue;
pub mod digest;
pub mod event;
pub mod exec;
pub mod identity;
pub mod ids;
pub mod image;
pub mod install;
pub mod logs;
pub mod manifest;
pub mod names;
pub mod permissions;
pub mod plan;
pub mod project;
pub mod reuse;
pub mod schema;
pub mod script;
pub mod spec;
pub mod template;
pub mod usage;

pub use digest::Digest;

/// This build's elrio version: the release number CI gives it, such as
/// `0.1.412`, or the crate's version with `-dev` for a build from source
/// (ARCHITECTURE.md §14.7). A run records it, and its
/// jobs carry it, so each run finishes on the version it started with.
pub const VERSION: &str = match option_env!("ELRIO_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};
pub use names::{Key, Name, RelPath, SourceId, StepId};

/// Implements `JsonSchema` for a newtype serialised as a constrained string.
macro_rules! string_schema {
    ($ty:ty, $name:expr, $pattern:expr, $desc:literal) => {
        impl schemars::JsonSchema for $ty {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                $name.into()
            }
            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({
                    "type": "string",
                    "pattern": $pattern,
                    "description": $desc,
                })
            }
        }
    };
}
pub(crate) use string_schema;
