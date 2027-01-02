//! Task identity (ARCHITECTURE.md §4.3).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::canonical::{self, CanonicalError, HashKind};
use crate::spec::{CommandTemplate, OutputDecl, OutputKind, ParamValue};
use crate::{Digest, Name, RelPath};

/// Version of the task-identity rules. Bump when anything that feeds the task
/// hash changes meaning. History: 2 made every input a (possibly one-item) list;
/// 3 made each value in a command one argument, whatever it contains.
pub const IDENTITY_SCHEME: u32 = 3;

/// Version of the hermetic sandbox profile (environment, mounts, network,
/// hostname, shell). History: 2 fixed the container hostname (was random); 3 runs
/// the image ENTRYPOINT instead of overriding it; 4 fails a script when any
/// tool in a pipe fails, not just the last.
pub const SANDBOX_PROFILE: u32 = 4;

/// Everything a task can observe. Its canonical hash is the task hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskIdentity {
    pub scheme: u32,
    pub env_lock: EnvLock,
    /// Unrendered; rendering is a pure function of this struct.
    pub command: CommandTemplate,
    pub inputs: BTreeMap<Name, IdentityInput>,
    pub params: BTreeMap<Name, ParamValue>,
    pub outputs: BTreeMap<Name, OutputDecl>,
}

impl TaskIdentity {
    pub fn task_hash(&self) -> Result<Digest, CanonicalError> {
        canonical::hash(HashKind::Task, self)
    }
}

/// An input as the task sees it: one item, or an ordered list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdentityInput {
    pub list: bool,
    pub items: Vec<IdentityItem>,
}

/// Content digest (for a directory, its Tree blob) and where it is staged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IdentityItem {
    pub digest: Digest,
    pub kind: OutputKind,
    pub stage_as: RelPath,
}

/// The execution environment a task's identity is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvLock {
    pub executor: ExecutorLock,
    pub sandbox_profile: u32,
    /// False for process mode. Non-hermetic results must never be shared
    /// through a remote cache.
    pub hermetic: bool,
}

impl EnvLock {
    pub fn hash(&self) -> Result<Digest, CanonicalError> {
        canonical::hash(HashKind::EnvLock, self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutorLock {
    Container {
        image_digest: String,
        platform: String,
    },
    Process {},
}

/// The engine-injected seed (`TASK_SEED`): 16 hex characters derived from the
/// task hash, so it is reproducible and need not be part of the identity.
pub fn task_seed(task_hash: &Digest) -> String {
    let d = canonical::hash_bytes(HashKind::Seed, task_hash.as_bytes());
    d.to_hex()[..16].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Determinism;

    pub(crate) fn sample() -> TaskIdentity {
        TaskIdentity {
            scheme: IDENTITY_SCHEME,
            env_lock: EnvLock {
                executor: ExecutorLock::Process {},
                sandbox_profile: SANDBOX_PROFILE,
                hermetic: false,
            },
            command: CommandTemplate::Argv(vec![
                "toytool".into(),
                "upper".into(),
                "{inputs.src}".into(),
                "{outputs.out}".into(),
            ]),
            inputs: [(
                "src".parse().unwrap(),
                IdentityInput {
                    list: false,
                    items: vec![IdentityItem {
                        digest: Digest::of_blob(b"hello\n"),
                        kind: OutputKind::File,
                        stage_as: "src.txt".parse().unwrap(),
                    }],
                },
            )]
            .into(),
            params: [("n".parse().unwrap(), ParamValue::Int(3))].into(),
            outputs: [(
                "out".parse().unwrap(),
                OutputDecl {
                    path: "out.txt".parse().unwrap(),
                    kind: OutputKind::File,
                    determinism: Determinism::BitExact,
                    table: None,
                    result: false,
                },
            )]
            .into(),
        }
    }

    /// Golden value. If this changes, a version must have been bumped
    /// (IDENTITY_SCHEME or SANDBOX_PROFILE): every cached result keyed by
    /// the old hash is now unreachable.
    #[test]
    fn golden_task_hash() {
        assert_eq!(
            sample().task_hash().unwrap().to_hex(),
            "13ce4f144d3d90d1c552e0722c0f2c0d88a1f184b35145ba99205aecba675fda"
        );
    }

    /// A list is hashed as one, and not as its text.
    #[test]
    fn golden_task_hash_with_a_list() {
        let mut v = sample();
        let list = ["--gzip", "a b"].map(str::to_owned).to_vec();
        v.params
            .insert("n".parse().unwrap(), ParamValue::List(list));
        assert_eq!(
            v.task_hash().unwrap().to_hex(),
            "faaccc0c6892b2ff029f04f58f7e5315e8fc811891773ff634ecc377d744a48c"
        );
    }

    #[test]
    fn every_field_affects_the_hash() {
        let base = sample().task_hash().unwrap();
        let mut variants = Vec::new();
        let mut v = sample();
        v.inputs
            .values_mut()
            .for_each(|i| i.items[0].stage_as = "other.txt".parse().unwrap());
        variants.push(v);
        let mut v = sample();
        v.outputs
            .values_mut()
            .for_each(|o| o.path = "other.txt".parse().unwrap());
        variants.push(v);
        let mut v = sample();
        v.params.insert("n".parse().unwrap(), ParamValue::Int(4));
        variants.push(v);
        let mut v = sample();
        v.env_lock.executor = ExecutorLock::Container {
            image_digest: "sha256:00".into(),
            platform: "linux/amd64".into(),
        };
        variants.push(v);
        let mut v = sample();
        v.env_lock.sandbox_profile += 1;
        variants.push(v);
        let mut v = sample();
        v.scheme += 1;
        variants.push(v);
        let mut v = sample();
        v.inputs.values_mut().for_each(|i| i.list = true);
        variants.push(v);
        for v in variants {
            assert_ne!(v.task_hash().unwrap(), base, "{v:?}");
        }
    }

    #[test]
    fn seed_is_stable_and_short() {
        let h = sample().task_hash().unwrap();
        assert_eq!(task_seed(&h), task_seed(&h));
        assert_eq!(task_seed(&h).len(), 16);
    }
}
