//! The pipeline catalogue (ARCHITECTURE.md §17): named versions of
//! pipelines, each a snapshot of a folder kept in the store, and the
//! history of changes to it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::reuse::Actor;
use crate::spec::Spec;
use crate::{Digest, Name};

/// Where a pipeline's snapshot was taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PipelineSource {
    /// A folder in a git repository, at one commit.
    Git {
        /// As given, such as `github.com/your-lab/pipelines`.
        repository: String,
        /// The folder in the repository; empty for its top.
        folder: String,
        /// The full commit the revision pointed to.
        commit: String,
        /// The tag, branch or commit that was asked for.
        asked_for: String,
    },
    /// A folder on the machine that took the snapshot.
    Local { path: String },
}

/// Which pipeline a run ran: a catalogue version, or a snapshot taken for
/// that run alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PipelineRef {
    /// The pipeline's name, when it came from the catalogue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// Its version in the catalogue; absent when it was not in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The snapshot's fingerprint: a folder tree in the store.
    pub tree: Digest,
    pub source: PipelineSource,
}

/// One change to the catalogue. The history of them is never changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CatalogueEvent {
    /// A pipeline joined the catalogue, with its code (ARCHITECTURE.md §18).
    /// It may have no versions yet.
    PipelineAdded {
        name: Name,
        code: crate::project::PipelineCode,
        by: Actor,
    },
    VersionAdded {
        name: Name,
        version: String,
        tree: Digest,
        source: PipelineSource,
        /// The version's `pipeline.json`, as read when it was added.
        spec: Box<Spec>,
        by: Actor,
    },
    /// Which exact image the version runs for one its `pipeline.json` names,
    /// recorded when it was published or first launched. Never changed, so
    /// moving the image's tag does not change the version.
    ImagePinned {
        name: Name,
        version: String,
        /// As `pipeline.json` names it, such as `quay.io/biocontainers/star:2.7`.
        image: String,
        /// Its exact ID, `sha256:…`.
        id: String,
        platform: String,
        /// `<repository>@sha256:…`, where a registry has it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pull_ref: Option<String>,
        by: Actor,
    },
    DefaultChanged {
        name: Name,
        version: String,
        by: Actor,
    },
    VersionRetired {
        name: Name,
        version: String,
        by: Actor,
    },
}

/// Checks a version label: letters, digits, `.`, `-` and `_`, starting with
/// a letter or digit, at most 64 characters.
pub fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}
