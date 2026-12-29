//! The build history (ARCHITECTURE.md §6.7): every build of a container image,
//! kept apart from runs in an append-only history of its own, like the
//! catalogue's.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::BuildId;
use crate::reuse::Actor;
use crate::{Digest, Name, StepId};

/// One entry of the build history (`elrio_build_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum BuildEvent {
    /// Someone or something asked for an image that was not built.
    Requested {
        build: BuildId,
        /// The image's name, made from its recipe, such as
        /// `elrio-pixi:<digest>`.
        tag: String,
        /// Such as `linux/amd64`.
        platform: String,
        /// The pixi folder, relative to the pipeline's.
        folder: String,
        /// The fingerprints of the folder's `pixi.toml` and `pixi.lock`.
        toml: Digest,
        lock: Digest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pipeline: Option<Name>,
        /// The steps that use the image.
        steps: Vec<StepId>,
        asked_by: Actor,
    },
    /// A machine began building.
    Started {
        build: BuildId,
        host: String,
        /// Keys the build's log while it is written (`elrio_log_pieces`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt: Option<crate::ids::AttemptId>,
    },
    Succeeded {
        build: BuildId,
        /// The image's exact ID, `sha256:…`.
        image: String,
        /// The platform the runtime gives the image, such as `linux/arm64`.
        image_platform: String,
        /// The size of the image as kept in the store, in bytes.
        size: u64,
        /// The whole build output, gzip, as a blob among imported data.
        log: Digest,
    },
    Failed {
        build: BuildId,
        /// What went wrong, in a sentence.
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        log: Option<Digest>,
    },
    /// The process building it ended without saying how the build went,
    /// found when the same image was asked for again.
    Lost { build: BuildId },
}

impl BuildEvent {
    pub fn build(&self) -> BuildId {
        match self {
            Self::Requested { build, .. }
            | Self::Started { build, .. }
            | Self::Succeeded { build, .. }
            | Self::Failed { build, .. }
            | Self::Lost { build } => *build,
        }
    }
}
