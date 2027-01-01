//! The resolved plan and the lockfile that carries it (ARCHITECTURE.md §4.2).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::canonical::{self, CanonicalError, HashKind};
use crate::spec::{
    CommandTemplate, OutputDecl, ParamValue, Resources, Spec, StepKind, parse_output_path,
};
use crate::{Digest, Key, Name, RelPath, SourceId, StepId};

/// Version of the plan format and its hashing rules. History: 2 added
/// fan-out (step instances, tables, list inputs, paths into outputs).
pub const PLAN_SCHEME: u32 = 2;

/// A fully pinned pipeline. Its canonical hash is the plan hash.
///
/// Fan-out is already expanded: every step here is one concrete task. Contains
/// no host paths, image tags, timestamps or resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub scheme: u32,
    /// Source files, pinned by content.
    pub sources: BTreeMap<SourceId, SourcePin>,
    /// Parsed tables (samplesheets), so the plan hash covers every value.
    pub tables: BTreeMap<Name, ResolvedTable>,
    pub steps: BTreeMap<StepId, ResolvedStep>,
    /// The value of every setting, the defaults included (ARCHITECTURE.md
    /// §4.6). Absent, and absent from the hash, for a pipeline without any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<Name, ParamValue>,
    /// What is planned while the run goes on, from tables that its steps
    /// make (ARCHITECTURE.md §4.5). Absent, and absent from the hash, when
    /// no step makes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<Box<Later>>,
}

/// The part of a pipeline whose tasks depend on tables made while running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Later {
    /// The spec for the chosen settings, without what never enters a plan: paths,
    /// descriptions, `accepts`, resources and image names.
    pub spec: Spec,
    /// The steps planned later, each with its pinned environment.
    pub env: BTreeMap<Name, ResolvedEnv>,
}

impl Plan {
    pub fn hash(&self) -> Result<Digest, CanonicalError> {
        canonical::hash(HashKind::Plan, self)
    }
}

/// How a source file is pinned in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SourcePin {
    /// A local file, pinned by its BLAKE3 digest.
    Content { digest: Digest, size: u64 },
    /// An object in S3, pinned at plan time by metadata only (no download).
    /// The ETag changes whenever the content does; the BLAKE3 digest is
    /// computed when the object is first ingested. Location (bucket, key,
    /// version) is in the lockfile's unhashed bindings.
    Remote { etag: String, size: u64 },
}

/// A table after grouping by its key column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedTable {
    /// The key column.
    pub key: Name,
    /// Each key's columns that have one value across its rows, its files,
    /// and its derived columns.
    pub groups: BTreeMap<Key, BTreeMap<Name, Cell>>,
    /// Every row, by key and then in samplesheet order, when some key's
    /// rows disagree on a column (such as `lane`), so that the plan hash
    /// covers every value. Empty, and absent from the hash, otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<BTreeMap<Name, Cell>>,
}

/// One column's value for one group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Cell {
    Value(String),
    /// Pinned files, one per row of the group that names one.
    Files(Vec<SourceId>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedStep {
    pub kind: StepKind,
    pub env: ResolvedEnv,
    pub command: CommandTemplate,
    pub inputs: BTreeMap<Name, ResolvedInput>,
    /// Params with defaults applied.
    pub params: BTreeMap<Name, ParamValue>,
    pub outputs: BTreeMap<Name, OutputDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<ResolvedGate>,
}

/// An input: one file (or directory), or a list of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedInput {
    pub list: bool,
    pub items: Vec<ResolvedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedItem {
    pub from: PlanRef,
    pub stage_as: RelPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolvedGate {
    pub decision: StepId,
    pub equals: String,
}

/// A resolved reference: `inputs.<source>` or
/// `steps.<step-id>.outputs.<name>[/<path>]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PlanRef {
    Source(SourceId),
    StepOutput {
        step: StepId,
        output: Name,
        path: Option<RelPath>,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("invalid plan reference {0:?}")]
pub struct InvalidPlanRef(String);

impl FromStr for PlanRef {
    type Err = InvalidPlanRef;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || InvalidPlanRef(s.to_owned());
        if let Some(src) = s.strip_prefix("inputs.") {
            return Ok(Self::Source(src.parse().map_err(|_| err())?));
        }
        let rest = s.strip_prefix("steps.").ok_or_else(err)?;
        // A key may contain '.', so look for ".outputs." after any ']'.
        let search_from = rest.find(']').unwrap_or(0);
        let at = rest[search_from..].find(".outputs.").ok_or_else(err)? + search_from;
        let step = rest[..at].parse().map_err(|_| err())?;
        let (output, path) = parse_output_path(&rest[at + ".outputs.".len()..]).ok_or_else(err)?;
        Ok(Self::StepOutput { step, output, path })
    }
}

impl TryFrom<String> for PlanRef {
    type Error = InvalidPlanRef;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for PlanRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(s) => write!(f, "inputs.{s}"),
            Self::StepOutput { step, output, path } => {
                write!(f, "steps.{step}.outputs.{output}")?;
                if let Some(p) = path {
                    write!(f, "/{p}")?;
                }
                Ok(())
            }
        }
    }
}

impl From<PlanRef> for String {
    fn from(r: PlanRef) -> Self {
        r.to_string()
    }
}

crate::string_schema!(
    PlanRef,
    "PlanRef",
    "^(inputs\\..+|steps\\..+\\.outputs\\.[A-Za-z_][A-Za-z0-9_]*(/.+)?)$",
    "`inputs.<source>` or `steps.<step-id>.outputs.<name>[/<path>]`."
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ResolvedEnv {
    Container {
        /// The runtime's image ID, e.g. `sha256:…`.
        image_digest: String,
        /// e.g. `linux/amd64`.
        platform: String,
    },
    Process {},
}

/// Version of the lockfile format.
pub const LOCKFILE_SCHEME: u32 = 2;

/// The output of resolution: the hashed [`Plan`] plus host-specific bindings
/// that are deliberately excluded from the plan hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lockfile {
    pub scheme: u32,
    pub plan_hash: Digest,
    pub plan: Plan,
    /// Host path or `s3://` URL of each source file. Not hashed.
    pub bindings: BTreeMap<SourceId, String>,
    /// Object version pinned for each S3 source, where the bucket is
    /// versioned. Not hashed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub versions: BTreeMap<SourceId, String>,
    /// Scheduling resources per step; for a step planned while running, by
    /// its name without a key. Not hashed.
    pub resources: BTreeMap<StepId, Resources>,
    /// Where each container step's image can be pulled from: an immutable
    /// `repo@sha256:…` when the registry provides one, else the reference it
    /// was resolved from. Not hashed.
    #[serde(default)]
    pub image_refs: BTreeMap<StepId, String>,
    /// The supported pipeline this plan was launched as, if any
    /// (ARCHITECTURE.md §17). Not hashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<Name>,
    /// Where each samplesheet was read from: an absolute host path or an
    /// `s3://` URL. Not hashed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub samplesheets: BTreeMap<Name, String>,
    /// The defaults of the plan's settings that have one. Not hashed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defaults: BTreeMap<Name, ParamValue>,
    /// The steps that the settings, or an optional file that nobody gave,
    /// leave out, each with why, such as "trim is no". Not hashed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left_out: BTreeMap<Name, String>,
    /// Exactly which pipeline this plan came from: its catalogue version or
    /// snapshot, and where that was taken from. Not hashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline_version: Option<crate::catalogue::PipelineRef>,
    /// The outputs that the pipeline marks as results, by step
    /// (ARCHITECTURE.md §16.9). Not hashed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub results: BTreeMap<Name, BTreeSet<Name>>,
}

impl Lockfile {
    /// Every step's environment: the planned tasks', by their ids, and those
    /// of the steps planned while running, by their names.
    pub fn envs(&self) -> impl Iterator<Item = (StepId, &ResolvedEnv)> {
        let later = self.plan.later.iter().flat_map(|l| &l.env);
        self.plan
            .steps
            .iter()
            .map(|(id, s)| (id.clone(), &s.env))
            .chain(later.map(|(name, env)| (StepId::from(name.clone()), env)))
    }

    /// Every setting of the plan, with the pipeline's own value for it.
    pub fn settings_used(&self) -> BTreeMap<Name, crate::event::SettingUsed> {
        let all = self.plan.settings.iter();
        all.map(|(name, value)| {
            let used = crate::event::SettingUsed {
                value: value.clone(),
                default: self.defaults.get(name).cloned(),
            };
            (name.clone(), used)
        })
        .collect()
    }

    /// What `of` holds for a task: its own entry, or the one of its step,
    /// for a task planned while running.
    pub fn for_task<'a, T>(of: &'a BTreeMap<StepId, T>, task: &StepId) -> Option<&'a T> {
        of.get(task).or_else(|| of.get(&task.base().parse().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_refs_roundtrip_with_dotted_keys() {
        for s in [
            "inputs.reads",
            "inputs.samples/WT.1/fastq_1/0",
            "steps.a.outputs.o",
            "steps.a[WT.1].outputs.o/x/y.sf",
        ] {
            let r: PlanRef = s.parse().unwrap();
            assert_eq!(r.to_string(), s);
        }
        let r: PlanRef = "steps.a[WT.1].outputs.o".parse().unwrap();
        assert!(matches!(r, PlanRef::StepOutput { ref step, .. } if step.key() == Some("WT.1")));
    }
}
