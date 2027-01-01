//! `elrio compare` (ARCHITECTURE.md §16.6): two runs, step by step and file
//! by file, from their histories alone. It reads, and writes nothing. The page
//! that compares two runs shows the same report.
//!
//! A step whose fingerprint is the same in both runs either gave the same
//! bytes, or "differs though nothing changed": it did not reproduce. A step
//! whose fingerprint differs is explained by [`identity_changes`], which the
//! reuse preview uses too.

use std::collections::{BTreeMap, BTreeSet};

use core_types::event::{RunFailure, SkipReason};
use core_types::identity::{ExecutorLock, TaskIdentity};
use core_types::ids::RunId;
use core_types::manifest::OutputManifest;
use core_types::spec::{OutputKind, ParamValue, Spec, SpecEnv, SpecStep};
use core_types::{Digest, Name, StepId};
use futures::{StreamExt, TryStreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::RunResult;
use crate::planned::PlannedStep;
use crate::run::{Engine, EngineError, Result};
use crate::view::{MANIFESTS_AT_ONCE, RunState, RunView, StepState, split_name};

/// One way two task identities differ, in plain words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Change {
    /// The container image, or between a container and process mode.
    Program {
        a: String,
        b: String,
    },
    Command,
    /// An input's files, or its name, list or staging.
    Input {
        name: Name,
    },
    Param {
        name: Name,
        a: Option<String>,
        b: Option<String>,
    },
    Outputs,
    /// The sandbox or the identity rules themselves.
    Sandbox,
}

impl std::fmt::Display for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Program { a, b } => write!(f, "its program changed ({a} → {b})"),
            Self::Command => f.write_str("its command changed"),
            Self::Input { name } => write!(f, "its input {name} changed"),
            Self::Param { name, a, b } => {
                let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "unset".into());
                write!(f, "its param {name} changed ({} → {})", show(a), show(b))
            }
            Self::Outputs => f.write_str("its declared outputs changed"),
            Self::Sandbox => f.write_str("its sandbox changed"),
        }
    }
}

fn program(lock: &ExecutorLock) -> String {
    match lock {
        ExecutorLock::Container { image_digest, .. } => {
            let short = image_digest.split(':').next_back().unwrap_or(image_digest);
            format!("image {}", &short[..short.len().min(12)])
        }
        ExecutorLock::Process {} => "process mode".into(),
    }
}

/// What differs between two identities of the same step, empty if they are
/// the same. Settings outside the fingerprint, such as memory, never appear.
pub fn identity_changes(a: &TaskIdentity, b: &TaskIdentity) -> Vec<Change> {
    let mut out = Vec::new();
    if a.env_lock.executor != b.env_lock.executor {
        out.push(Change::Program {
            a: program(&a.env_lock.executor),
            b: program(&b.env_lock.executor),
        });
    } else if a.env_lock != b.env_lock || a.scheme != b.scheme {
        out.push(Change::Sandbox);
    }
    if a.command != b.command {
        out.push(Change::Command);
    }
    let names: BTreeSet<&Name> = a.inputs.keys().chain(b.inputs.keys()).collect();
    for name in names {
        if a.inputs.get(name) != b.inputs.get(name) {
            out.push(Change::Input { name: name.clone() });
        }
    }
    out.extend(param_changes(&a.params, &b.params));
    if a.outputs != b.outputs {
        out.push(Change::Outputs);
    }
    out
}

fn param_changes(a: &BTreeMap<Name, ParamValue>, b: &BTreeMap<Name, ParamValue>) -> Vec<Change> {
    let show = |v: Option<&ParamValue>| {
        v.map(|v| {
            serde_json::to_string(v)
                .unwrap_or_default()
                .trim_matches('"')
                .to_owned()
        })
    };
    let names: BTreeSet<&Name> = a.keys().chain(b.keys()).collect();
    names
        .into_iter()
        .filter(|name| a.get(*name) != b.get(*name))
        .map(|name| Change::Param {
            name: name.clone(),
            a: show(a.get(name)),
            b: show(b.get(name)),
        })
        .collect()
}

/// What differs between a step's definitions in two pipelines, for one that
/// has no result to take an identity from.
fn spec_changes(a: &SpecStep, b: &SpecStep) -> Vec<Change> {
    let mut out = Vec::new();
    if a.env != b.env {
        let show = |env: &SpecEnv| match env {
            SpecEnv::Container { image } => format!("image {image}"),
            SpecEnv::Pixi(folder) => format!("pixi folder {folder}"),
            SpecEnv::Process {} => "process mode".to_owned(),
        };
        out.push(Change::Program {
            a: show(&a.env),
            b: show(&b.env),
        });
    }
    let mut command = a.command != b.command;
    let mut outputs = a.outputs != b.outputs;
    let names = a.inputs.keys().chain(b.inputs.keys());
    let mut inputs: BTreeSet<&Name> = names
        .filter(|n| a.inputs.get(*n) != b.inputs.get(*n))
        .collect();
    let mut params = param_changes(&a.params, &b.params);
    // What a variant has of its own.
    let cases = |s: &SpecStep| s.variants.clone().map(|v| v.cases).unwrap_or_default();
    let (in_a, in_b) = (cases(a), cases(b));
    for (name, x) in &in_a {
        let Some(y) = in_b.get(name) else { continue };
        command |= x.command != y.command;
        outputs |= x.outputs != y.outputs;
        let names = a
            .inputs
            .keys()
            .chain(x.inputs.keys())
            .chain(y.inputs.keys());
        inputs.extend(names.filter(|n| x.inputs.get(*n) != y.inputs.get(*n)));
        for change in param_changes(&x.params, &y.params) {
            if !params.contains(&change) {
                params.push(change);
            }
        }
    }
    if command {
        out.push(Change::Command);
    }
    out.extend(
        inputs
            .into_iter()
            .map(|n| Change::Input { name: n.clone() }),
    );
    out.extend(params);
    if outputs {
        out.push(Change::Outputs);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Same fingerprint, same bytes.
    Same,
    /// One run reused it from the other, or both from the same run.
    Reused,
    /// Its fingerprint differs: see `changes`.
    Differs,
    /// Same fingerprint, different bytes: it did not reproduce.
    DiffersThoughNothingChanged,
    /// It gave no result in one of them, or in neither: `a_state` and
    /// `b_state` say how it ended.
    Unfinished,
    OnlyInA,
    OnlyInB,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OutputComparison {
    pub a: Option<Digest>,
    pub b: Option<Digest>,
    pub same: bool,
    /// Signs that the output can never reproduce, such as its run's date.
    pub warnings: Vec<String>,
}

/// Settings that are not part of the fingerprint, as each run had them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Outside {
    pub cpus: Option<(u32, u32)>,
    pub memory_mb: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepComparison {
    pub status: StepStatus,
    /// How it ended in each run; absent in one that does not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a_state: Option<StepState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b_state: Option<StepState>,
    /// What differs between the two tasks; for one that did not finish in
    /// both, between its definitions in the two pipelines, where both runs
    /// have one.
    pub changes: Vec<Change>,
    /// The steps that made what differs in each changed input, by input. One
    /// that no step made, or that is a file in a step's folder, is not here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub made_by: BTreeMap<Name, BTreeSet<String>>,
    pub outputs: BTreeMap<Name, OutputComparison>,
    /// The run each side's result was reused from, if it was.
    pub a_from: Option<RunId>,
    pub b_from: Option<RunId>,
    /// Differences outside the fingerprint, when there are any.
    pub outside: Option<Outside>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompareReport {
    pub a: RunId,
    pub b: RunId,
    pub steps: BTreeMap<StepId, StepComparison>,
    /// The pipeline's settings that are not the same in both (ARCHITECTURE.md
    /// §4.6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<Name, SettingComparison>,
    /// The runs that ended, or stand, before every step had its turn, and
    /// whose history does not say which steps are missing from this report.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub may_have_more: BTreeSet<RunId>,
}

/// A setting as each run had it; absent in one whose pipeline lacks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SettingComparison {
    pub a: Option<ParamValue>,
    pub b: Option<ParamValue>,
}

fn compare_settings(a: &RunView, b: &RunView) -> BTreeMap<Name, SettingComparison> {
    let names: BTreeSet<&Name> = a.chosen.keys().chain(b.chosen.keys()).collect();
    let value = |v: &RunView, n: &Name| v.chosen.get(n).map(|s| s.value.clone());
    let both = names.into_iter().map(|n| {
        let (a, b) = (value(a, n), value(b, n));
        (n.clone(), SettingComparison { a, b })
    });
    both.filter(|(_, c)| c.a != c.b).collect()
}

/// The answer of `GET /api/v1/runs/{run}/compare/{other}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunComparison {
    #[serde(flatten)]
    pub report: CompareReport,
    /// The numbers of the two runs, and of those that they reused results
    /// from, of the runs that the caller sees.
    pub numbers: BTreeMap<RunId, core_types::project::RunNumber>,
}

impl CompareReport {
    /// Whether both runs have the same steps and every one is the same.
    pub fn same(&self) -> bool {
        self.may_have_more.is_empty()
            && self
                .steps
                .values()
                .all(|s| matches!(s.status, StepStatus::Same | StepStatus::Reused))
    }
}

/// One of the two runs.
struct Side {
    run: RunId,
    view: RunView,
    results: BTreeMap<StepId, RunResult>,
    manifests: BTreeMap<Digest, OutputManifest>,
    /// The steps that made each file or folder, without `[sample]`, apart from
    /// one with the bytes of a file from outside.
    makers: BTreeMap<Digest, BTreeSet<String>>,
    /// Its pipeline, where it has one that can still be read.
    spec: Option<std::sync::Arc<Spec>>,
    /// The steps that each input of a step comes from, by step and input,
    /// where the pipeline is known.
    from: Option<BTreeMap<(String, Name), BTreeSet<String>>>,
}

impl Side {
    /// How a step ended, or stands. `None` if the run does not have it, or
    /// a decision left it out.
    fn state(&self, step: &StepId) -> Option<StepState> {
        if let Some(s) = self.view.steps.get(step.as_str()) {
            return (!self.left_out(step.as_str())).then_some(s.state);
        }
        // The history of a run that ended early does not name every step.
        // Where its pipeline is not known either, a step that it does not
        // have did not run in it all the same.
        let (group, _) = split_name(step.as_str());
        let to_come = !self.had_every_step()
            && (self.view.planned.is_empty() || self.view.planned.iter().any(|p| p.name == group));
        to_come.then_some(StepState::Pending)
    }

    /// Whether a decision left a step out, and not a failure before it: the
    /// first step that was skipped says why.
    fn left_out(&self, step: &str) -> bool {
        let mut at = step;
        // A step is skipped for one before it, so this ends; the count keeps
        // it so for a history that says otherwise.
        for _ in 0..=self.view.steps.len() {
            match self.view.steps.get(at).and_then(|s| s.skipped.as_ref()) {
                Some(SkipReason::DecisionGate { .. }) => return true,
                Some(SkipReason::UpstreamSkipped { upstream }) => at = upstream.as_str(),
                _ => return false,
            }
        }
        false
    }

    /// Whether the run went on until every step had finished, failed or been
    /// skipped, so that its history names them all.
    fn had_every_step(&self) -> bool {
        match self.view.state {
            RunState::Succeeded => true,
            RunState::Failed => !matches!(self.view.reason, Some(RunFailure::Engine { .. }) | None),
            _ => false,
        }
    }

    /// Whether it may have steps, or rows of one, that are not in `steps`.
    fn may_have_more(&self, other: &Self, steps: &BTreeMap<StepId, StepComparison>) -> bool {
        if self.had_every_step() {
            return false;
        }
        // The other run names every step of the same plan, except that
        // tables made while the two went on can lead to other tasks.
        let same_plan =
            self.view.plan_hash.is_some() && self.view.plan_hash == other.view.plan_hash;
        let known = same_plan && other.had_every_step();
        let waited =
            |v: &RunView, step: &str| v.made.contains_key(step) || v.unplanned.contains(step);
        let from_a_table = |p: &PlannedStep| {
            p.made_by.is_some() || waited(&self.view, &p.name) || waited(&other.view, &p.name)
        };
        let any_waited = |v: &RunView| !v.made.is_empty() || !v.unplanned.is_empty();
        if known
            && !any_waited(&self.view)
            && !any_waited(&other.view)
            && !self.view.planned.iter().any(from_a_table)
        {
            return false;
        }
        let mut listed: BTreeMap<String, usize> = BTreeMap::new();
        for step in steps.keys() {
            let (group, key) = split_name(step.as_str());
            // Alone, the name of a step with rows stands for all of them.
            let n = if key.is_some() { 1 } else { usize::MAX };
            let all = listed.entry(group).or_default();
            *all = all.saturating_add(n);
        }
        self.view.planned.is_empty()
            || self.view.planned.iter().any(|p| {
                if known && !from_a_table(p) {
                    return false;
                }
                let n = listed.get(&p.name).copied().unwrap_or(0);
                n < p.tasks.unwrap_or(usize::MAX)
            })
    }

    /// The step's definition in the run's pipeline.
    fn defined(&self, step: &StepId) -> Option<&SpecStep> {
        let (group, _) = split_name(step.as_str());
        let steps = &self.spec.as_ref()?.steps;
        steps
            .iter()
            .find(|(n, _)| n.as_str() == group)
            .map(|(_, s)| s)
    }

    /// The steps that made this file, of those that the input can come from.
    /// Two steps can make the same file, such as an empty one. Where the
    /// pipeline is not known, a file that several made names none.
    fn made_for(&self, reader: &str, input: &Name, file: &Digest) -> BTreeSet<String> {
        let mut makers = self.makers.get(file).cloned().unwrap_or_default();
        match &self.from {
            Some(from) => {
                let from = from.get(&(reader.to_owned(), input.clone()));
                makers.retain(|m| from.is_some_and(|f| f.contains(m)));
            }
            None => {
                makers.remove(reader);
                if makers.len() > 1 {
                    makers.clear();
                }
            }
        }
        makers
    }

    /// The CPUs and memory that a step's latest attempt asked for.
    fn requested(&self, step: &StepId) -> Option<(u32, u64)> {
        let attempts = &self.view.steps.get(step.as_str())?.attempts;
        let usage = attempts.iter().rev().find_map(|a| a.usage.as_ref())?;
        Some((usage.requested.cpus, usage.requested.memory_mb))
    }

    /// The manifest of a step with a result.
    fn made(&self, step: &StepId) -> Option<(&RunResult, &OutputManifest)> {
        let r = self.results.get(step)?;
        Some((r, self.manifests.get(&r.manifest)?))
    }
}

/// The steps that made what `a` read as this input and `b` did not, and the
/// other way round.
fn makers_of(
    reader: &str,
    name: &Name,
    (a, ma): (&Side, &OutputManifest),
    (b, mb): (&Side, &OutputManifest),
) -> BTreeSet<String> {
    let read = |m: &OutputManifest| -> BTreeSet<Digest> {
        let input = m.identity.inputs.get(name);
        input
            .map(|i| i.items.iter().map(|f| f.digest).collect())
            .unwrap_or_default()
    };
    let (in_a, in_b) = (read(ma), read(mb));
    let (only_a, only_b) = (in_a.difference(&in_b), in_b.difference(&in_a));
    only_a
        .flat_map(|d| a.made_for(reader, name, d))
        .chain(only_b.flat_map(|d| b.made_for(reader, name, d)))
        .collect()
}

impl Engine {
    /// Compares two runs (ARCHITECTURE.md §16.6). Reads only. Of the files
    /// that differ though nothing changed, it searches at most `search`
    /// bytes for what can never reproduce, such as a date.
    pub async fn compare(&self, a: RunId, b: RunId, search: u64) -> Result<CompareReport> {
        let (a, b) = (self.side(a).await?, self.side(b).await?);
        let when_b = b.view.started_ms.and_then(|t| u64::try_from(t / 1000).ok());
        let mut left = search;

        let mut names: BTreeSet<StepId> =
            a.results.keys().chain(b.results.keys()).cloned().collect();
        for name in a.view.steps.keys().chain(b.view.steps.keys()) {
            // Every one was a step's name when its run began.
            names.extend(name.parse::<StepId>().ok());
        }
        // A step that neither run came to is in no history.
        let named: BTreeSet<String> = names.iter().map(|n| split_name(n.as_str()).0).collect();
        for p in a.view.planned.iter().chain(&b.view.planned) {
            if !named.contains(&p.name) {
                names.extend(p.name.parse::<StepId>().ok());
            }
        }
        let mut steps = BTreeMap::new();
        for step in names {
            let (ra, rb) = (a.results.get(&step), b.results.get(&step));
            let (a_state, b_state) = (a.state(&step), b.state(&step));
            let mut c = StepComparison {
                status: StepStatus::Unfinished,
                a_state,
                b_state,
                changes: Vec::new(),
                made_by: BTreeMap::new(),
                outputs: BTreeMap::new(),
                a_from: ra.and_then(|r| r.from_run),
                b_from: rb.and_then(|r| r.from_run),
                outside: None,
            };
            // Also of a step that failed: it may have run out of memory.
            c.outside = match (a.requested(&step), b.requested(&step)) {
                (Some(x), Some(y)) if x != y => Some(Outside {
                    cpus: (x.0 != y.0).then_some((x.0, y.0)),
                    memory_mb: (x.1 != y.1).then_some((x.1, y.1)),
                }),
                _ => None,
            };
            let (Some((ra, ma)), Some((rb, mb))) = (a.made(&step), b.made(&step)) else {
                c.status = match (a_state, b_state) {
                    // A decision left it out of both.
                    (None, None) => continue,
                    (Some(_), None) => StepStatus::OnlyInA,
                    (None, Some(_)) => StepStatus::OnlyInB,
                    (Some(_), Some(_)) => StepStatus::Unfinished,
                };
                if c.status == StepStatus::Unfinished
                    && let (Some(x), Some(y)) = (a.defined(&step), b.defined(&step))
                {
                    c.changes = spec_changes(x, y);
                }
                steps.insert(step, c);
                continue;
            };
            c.outputs = compare_outputs(ma, mb);
            c.changes = identity_changes(&ma.identity, &mb.identity);
            for change in &c.changes {
                if let Change::Input { name } = change {
                    let makers = makers_of(&split_name(step.as_str()).0, name, (&a, ma), (&b, mb));
                    if !makers.is_empty() {
                        c.made_by.insert(name.clone(), makers);
                    }
                }
            }
            let reused = rb.from_run == Some(a.run)
                || ra.from_run == Some(b.run)
                || (ra.from_run.is_some() && ra.from_run == rb.from_run);
            c.status = if ra.task_hash != rb.task_hash {
                StepStatus::Differs
            } else if !c.outputs.values().all(|o| o.same) {
                self.warn(b.run, mb, &mut c.outputs, when_b, &mut left)
                    .await;
                StepStatus::DiffersThoughNothingChanged
            } else if reused {
                StepStatus::Reused
            } else {
                StepStatus::Same
            };
            steps.insert(step, c);
        }
        let may_have_more = [(&a, &b), (&b, &a)]
            .into_iter()
            .filter(|(x, y)| x.may_have_more(y, &steps))
            .map(|(x, _)| x.run)
            .collect();
        Ok(CompareReport {
            a: a.run,
            b: b.run,
            steps,
            settings: compare_settings(&a.view, &b.view),
            may_have_more,
        })
    }

    async fn side(&self, run: RunId) -> Result<Side> {
        let view = crate::view::load_run(self, run).await?;
        let view = view.ok_or(EngineError::RunNotFound(run))?;
        let results: BTreeMap<StepId, RunResult> = self
            .log()
            .run_results(run)
            .await?
            .into_iter()
            .map(|r| (r.step.clone(), r))
            .collect();
        let made: BTreeSet<Digest> = results.values().map(|r| r.manifest).collect();
        let manifests: BTreeMap<Digest, OutputManifest> = futures::stream::iter(made)
            .map(async |m| Ok::<_, EngineError>((m, self.manifest_in(run, &m).await?)))
            .buffer_unordered(MANIFESTS_AT_ONCE)
            .try_collect()
            .await?;
        let outside: BTreeSet<Digest> = view.sources.iter().filter_map(|s| s.digest).collect();
        let mut makers: BTreeMap<Digest, BTreeSet<String>> = BTreeMap::new();
        for (step, r) in &results {
            for o in manifests
                .get(&r.manifest)
                .iter()
                .flat_map(|m| m.outputs.values())
            {
                if !outside.contains(&o.digest) {
                    let (group, _) = split_name(step.as_str());
                    makers.entry(o.digest).or_default().insert(group);
                }
            }
        }
        let spec = self.run_spec(&view);
        let from = spec.as_ref().map(|spec| {
            let mut from: BTreeMap<(String, Name), BTreeSet<String>> = BTreeMap::new();
            for e in crate::pipelines::graph(spec).edges {
                let ends = (e.from.strip_prefix("steps."), e.to.strip_prefix("steps."));
                let (Some(maker), Some(reader)) = ends else {
                    continue;
                };
                for input in e.inputs {
                    let key = (reader.to_owned(), input);
                    from.entry(key).or_default().insert(maker.to_owned());
                }
            }
            from
        });
        Ok(Side {
            spec,
            from,
            run,
            view,
            results,
            manifests,
            makers,
        })
    }

    /// Searches the files of `b` that differ for signs that they never
    /// reproduce, while `left` lets it.
    async fn warn(
        &self,
        b: RunId,
        mb: &OutputManifest,
        outputs: &mut BTreeMap<Name, OutputComparison>,
        when_b: Option<u64>,
        left: &mut u64,
    ) {
        for (name, o) in outputs.iter_mut().filter(|(_, o)| !o.same) {
            if let Some(eb) = mb.outputs.get(name)
                && eb.kind == OutputKind::File
                && eb.size <= SEARCH_LIMIT.min(*left)
            {
                *left -= eb.size;
                if let Ok(bytes) = self.run_blobs(b).read_verified(&eb.digest).await {
                    o.warnings = warnings_for(&bytes, when_b.unwrap_or_else(now_secs));
                }
            }
        }
    }
}

fn compare_outputs(ma: &OutputManifest, mb: &OutputManifest) -> BTreeMap<Name, OutputComparison> {
    let names: BTreeSet<&Name> = ma.outputs.keys().chain(mb.outputs.keys()).collect();
    let mut out = BTreeMap::new();
    for name in names {
        let (ea, eb) = (ma.outputs.get(name), mb.outputs.get(name));
        // Once normalisers exist, a known harmless difference is ignored.
        let key = |e: &core_types::manifest::OutputEntry| e.normalised_digest.unwrap_or(e.digest);
        out.insert(
            name.clone(),
            OutputComparison {
                a: ea.map(|e| e.digest),
                b: eb.map(|e| e.digest),
                same: matches!((ea, eb), (Some(x), Some(y)) if key(x) == key(y)),
                warnings: Vec::new(),
            },
        );
    }
    out
}

/// Largest output searched for warning patterns.
const SEARCH_LIMIT: u64 = 64 * 1024 * 1024;

/// Signs in an output made at `when` (seconds since the Unix epoch) that it
/// can never reproduce: the date it was made, or a gzip header stamped then.
pub fn warnings_for(bytes: &[u8], when: u64) -> Vec<String> {
    let mut out = Vec::new();
    // gzip (RFC 1952) stores MTIME in bytes 4..8 (BGZF writes 0). Only one
    // near when it was made suggests the tool stamped the time; an old one is
    // usually inherited from an input (e.g. by concatenation).
    if bytes.len() >= 10 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mtime = u64::from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]));
        if mtime != 0 && when.abs_diff(mtime) < 2 * 86_400 {
            out.push("its gzip header records when it was made".into());
        }
    }
    let (y, m, d) = civil(when);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS[usize::try_from(m - 1).unwrap_or(0)];
    for pat in [
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}{m:02}{d:02}"),
        format!("{y:04}/{m:02}/{d:02}"),
        // C `asctime` style, e.g. "Oct 20" or "Oct  5".
        format!("{mon} {d:>2}"),
    ] {
        if contains(bytes, pat.as_bytes()) {
            out.push(format!("it contains the date of its run ({pat})"));
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The UTC date of `secs` (Howard Hinnant's civil-from-days algorithm).
pub(crate) fn civil(secs: u64) -> (i64, u32, u32) {
    let z = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_on_gzip_mtime_and_the_runs_date() {
        let now = now_secs();
        let stamp = u32::try_from(now).unwrap().to_le_bytes();
        let gz = [
            0x1f, 0x8b, 8, 0, stamp[0], stamp[1], stamp[2], stamp[3], 0, 3,
        ];
        assert_eq!(
            warnings_for(&gz, now),
            ["its gzip header records when it was made"]
        );
        let old = [0x1f, 0x8b, 8, 0, 1, 2, 3, 4, 0, 3];
        assert!(
            warnings_for(&old, now).is_empty(),
            "an inherited old MTIME is not flagged"
        );
        let bgzf = [0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 0xff];
        assert!(warnings_for(&bgzf, now).is_empty());

        let (y, m, day) = civil(now);
        let vcf = format!("##fileDate={y:04}{m:02}{day:02}\n");
        assert_eq!(warnings_for(vcf.as_bytes(), now).len(), 1);
        // A date compares with the run's own date, not today's.
        assert!(warnings_for(vcf.as_bytes(), now - 10 * 86_400).is_empty());

        let months = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let asctime = format!(
            "Date=Tue {} {day:>2} 14:01:49 {y}",
            months[(m - 1) as usize]
        );
        assert_eq!(warnings_for(asctime.as_bytes(), now).len(), 1);
    }

    #[test]
    fn runs_that_may_have_more_steps_are_not_the_same() {
        let (a, b) = (RunId::new(), RunId::new());
        let mut report = CompareReport {
            a,
            b,
            steps: BTreeMap::new(),
            settings: BTreeMap::new(),
            may_have_more: BTreeSet::new(),
        };
        assert!(report.same());
        report.may_have_more.insert(b);
        assert!(!report.same());
    }

    #[test]
    fn civil_date_is_sane() {
        let (y, m, d) = civil(now_secs());
        assert!(y >= 2025 && (1..=12).contains(&m) && (1..=31).contains(&d));
        assert_eq!(civil(0), (1970, 1, 1));
    }
}
