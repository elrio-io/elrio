//! Output manifests and directory trees (ARCHITECTURE.md §4.4).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::identity::TaskIdentity;
use crate::spec::{Determinism, OutputKind};
use crate::{Digest, Name};

pub const MANIFEST_SCHEME: u32 = 1;

/// The committed record of a task's outputs, stored as a canonical-JSON blob.
/// It embeds the full identity so provenance survives without the event log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputManifest {
    pub scheme: u32,
    pub task_hash: Digest,
    pub identity: TaskIdentity,
    pub outputs: BTreeMap<Name, OutputEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputEntry {
    /// Blob digest (for a directory, the digest of its Tree blob).
    pub digest: Digest,
    pub size: u64,
    pub kind: OutputKind,
    pub determinism: Determinism,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalised_digest: Option<Digest>,
}

/// A directory listing, stored as a canonical-JSON blob. Entries are sorted
/// bytewise by name. Only the executable bit is recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tree {
    pub entries: Vec<TreeEntry>,
}

impl Tree {
    pub fn new(mut entries: Vec<TreeEntry>) -> Self {
        entries.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        Self { entries }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreeEntry {
    /// A single path component.
    pub name: String,
    pub kind: OutputKind,
    pub executable: bool,
    pub digest: Digest,
    pub size: u64,
}
