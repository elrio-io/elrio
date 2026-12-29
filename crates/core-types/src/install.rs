//! Which install a store belongs to (ARCHITECTURE.md §5.3). An install is
//! one database and the one store it writes to. None of this is ever
//! hashed: it is not part of task identity, plans, manifests or any event
//! that is hashed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::InstallId;
use crate::reuse::Actor;

/// The file at the root of a store that names the install it belongs to:
/// `install.json` in a folder, `<prefix>/install.json` in a bucket. It is
/// not a blob. Unknown fields are ignored, so later versions may add some.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreMarker {
    /// The install the store belongs to.
    pub install: InstallId,
}

/// What a claimed place is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// The install's store: a folder, or an S3 bucket and prefix.
    Store,
    /// One machine's local copy of a store in S3.
    Cache,
}

impl Place {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Cache => "cache",
        }
    }
}

/// One entry in an install's own history (`elrio_install_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstallEvent {
    /// The install wrote its ID into a place that had none.
    StoreClaimed {
        place: Place,
        /// `s3://bucket/prefix`, or the folder's absolute path.
        location: String,
    },
    /// A person made a place that belonged to another install, or that held
    /// files from before install IDs, belong to this one.
    StoreTakenOver {
        place: Place,
        location: String,
        /// The install it belonged to; absent for files from before install
        /// IDs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<InstallId>,
        by: Actor,
    },
    /// A person moved the install to another elrio version with `elrio
    /// cloud upgrade` (ARCHITECTURE.md §14.7).
    Upgraded {
        /// The version before; absent when it was installed without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
        by: Actor,
    },
    /// A person took the install's machines down with `elrio cloud down`;
    /// its data stays (ARCHITECTURE.md §14.7).
    Down {
        /// The version it ran.
        version: String,
        by: Actor,
    },
    /// A person brought the machines of an install that was down back with
    /// `elrio cloud up`.
    Up { version: String, by: Actor },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_reads_with_fields_it_does_not_know() {
        let m: StoreMarker =
            serde_json::from_str(r#"{"install":"01JE4Q8M2T0000000000000000","later":1}"#).unwrap();
        assert_eq!(m.install.to_string(), "01JE4Q8M2T0000000000000000");
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"install":"01JE4Q8M2T0000000000000000"}"#
        );
    }
}
