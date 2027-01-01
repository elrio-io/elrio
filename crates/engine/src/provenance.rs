//! Provenance queries (ARCHITECTURE.md §10): which task produced a blob, and
//! from which inputs and params. Producers come from `OutputsCommitted`
//! events; details come from the committed manifest, which embeds the full
//! task identity. Runs that reused a producer's result (`TaskReused`) are
//! listed with it. A task planned from a table that another step made says
//! which, from `StepsPlanned`: it may take nothing else from that step.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use core_types::event::{Event, TableRead};
use core_types::identity::ExecutorLock;
use core_types::ids::RunId;
use core_types::spec::{CommandTemplate, ParamValue};
use core_types::{Digest, Name, RelPath, StepId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::run::{Engine, Result};

/// Maximum depth followed by `--recursive`.
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub blob: Digest,
    /// Usually one. Several if identical bytes were produced by different tasks.
    pub producers: Vec<Producer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Producer {
    pub step: StepId,
    pub run_id: RunId,
    /// The run's number, such as RNASEQ-14, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_number: Option<core_types::project::RunNumber>,
    /// The run's verdict within its analysis, if a person signed it off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_verdict: Option<core_types::event::Verdict>,
    pub committed_at_ms: i64,
    pub task_hash: Digest,
    pub manifest: Digest,
    /// Which of the task's outputs is this blob (`manifest` for the manifest
    /// itself; empty if it is a file inside a directory output).
    pub as_outputs: Vec<String>,
    /// What the step called the file, such as `volcano.png`; absent for one
    /// inside a folder output, or for a manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub executor: ExecutorLock,
    /// A name for the container image, such as `salmon:1.10`, where a
    /// version in the catalogue names this exact image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    pub hermetic: bool,
    pub command: CommandTemplate,
    pub params: BTreeMap<Name, ParamValue>,
    pub inputs: BTreeMap<Name, ProvenanceInput>,
    /// The tables, made by other steps of the run, whose rows its step runs
    /// for: they say that this task was there at all, and its values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<ProvenanceTable>,
    /// Runs that reused this result, copied in from this run or from a run
    /// that had reused it.
    pub reused_by: Vec<RunId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProvenanceInput {
    pub list: bool,
    pub items: Vec<ProvenanceItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProvenanceItem {
    pub digest: Digest,
    pub stage_as: RelPath,
    /// Present with `recursive`. Empty producers means a source input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Box<Provenance>>,
    /// With `recursive`: this file's history is given earlier in the same
    /// answer, so it is not repeated here and `provenance` is absent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_shown: bool,
}

/// A table that a step made and another runs over.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProvenanceTable {
    /// The step that made it, and its output.
    pub step: Name,
    pub output: Name,
    pub digest: Digest,
    /// Present with `recursive`, as for an input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Box<Provenance>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_shown: bool,
}

/// What the history says about a file and, when traced recursively, about
/// every file it came from. Each file is read once, however many steps and
/// runs lead to it, so the work grows with the number of files. Laying it
/// out as a tree comes after, once it is known which runs may be shown.
#[derive(Debug)]
pub struct Trace {
    blob: Digest,
    recursive: bool,
    /// Every file reached and its producers, whose inputs are not traced here.
    files: BTreeMap<Digest, Vec<Producer>>,
}

impl Trace {
    /// Every run the trace names.
    pub fn runs(&self) -> BTreeSet<RunId> {
        self.files
            .values()
            .flatten()
            .flat_map(|p| std::iter::once(p.run_id).chain(p.reused_by.iter().copied()))
            .collect()
    }

    /// The trace as a tree, with only what the runs `keep` accepts made or
    /// reused. A file's history is given in full the first time it comes up,
    /// and marked `already_shown` after that: files can lead back to
    /// themselves (a step whose output is its input, byte for byte), and
    /// every rerun of a pipeline makes the same files again.
    pub fn tree(&self, keep: impl Fn(RunId) -> bool) -> Provenance {
        let depth = if self.recursive { MAX_DEPTH } else { 0 };
        self.lay_out(self.blob, depth, &keep, &mut BTreeSet::new())
    }

    fn lay_out(
        &self,
        blob: Digest,
        depth: usize,
        keep: &impl Fn(RunId) -> bool,
        shown: &mut BTreeSet<Digest>,
    ) -> Provenance {
        let mut producers: Vec<Producer> = self
            .files
            .get(&blob)
            .into_iter()
            .flatten()
            .filter(|p| keep(p.run_id))
            .cloned()
            .collect();
        // A source has no history to repeat, so it is never marked.
        if !producers.is_empty() {
            shown.insert(blob);
        }
        for producer in &mut producers {
            producer.reused_by.retain(|r| keep(*r));
            if depth == 0 {
                continue;
            }
            let items = producer.inputs.values_mut().flat_map(|i| &mut i.items);
            let items = items.map(|i| (i.digest, &mut i.provenance, &mut i.already_shown));
            let tables = producer.tables.iter_mut();
            let tables = tables.map(|t| (t.digest, &mut t.provenance, &mut t.already_shown));
            for (digest, provenance, already_shown) in items.chain(tables) {
                if shown.contains(&digest) {
                    *already_shown = true;
                } else {
                    let inner = self.lay_out(digest, depth - 1, keep, shown);
                    *provenance = Some(Box::new(inner));
                }
            }
        }
        Provenance { blob, producers }
    }
}

/// The tables that each step of a run ran over, by the step's name.
type PlannedOver = BTreeMap<String, Vec<TableRead>>;

impl Engine {
    pub async fn provenance(&self, blob: Digest, recursive: bool) -> Result<Provenance> {
        Ok(self.trace(blob, recursive).await?.tree(|_| true))
    }

    /// Reads where `blob` came from; `recursive` follows its inputs back to
    /// the sources.
    pub async fn trace(&self, blob: Digest, recursive: bool) -> Result<Trace> {
        let mut files = BTreeMap::new();
        let mut planned = BTreeMap::new();
        let mut to_read = vec![blob];
        while let Some(next) = to_read.pop() {
            if files.contains_key(&next) {
                continue;
            }
            let producers = self.producers_of(next, &mut planned).await?;
            if recursive {
                let inputs = producers.iter().flat_map(|p| p.inputs.values());
                to_read.extend(inputs.flat_map(|i| &i.items).map(|i| i.digest));
                let tables = producers.iter().flat_map(|p| &p.tables);
                to_read.extend(tables.map(|t| t.digest));
            }
            files.insert(next, producers);
        }
        // Whatever leads to a file should say what became of its run.
        let made = || files.values().flatten().map(|p: &Producer| p.run_id);
        let runs: Vec<RunId> = made().collect::<BTreeSet<_>>().into_iter().collect();
        let numbers = self.log().run_numbers(&runs).await?;
        let verdicts = self.log().verdicts(&runs).await?;
        let locks = files.values().flatten().map(|p| &p.executor);
        let names = self.image_names(locks).await?;
        for p in files.values_mut().flatten() {
            if let ExecutorLock::Container { image_digest, .. } = &p.executor {
                p.image = names.get(image_digest).cloned();
            }
            p.run_number = numbers.get(&p.run_id).cloned();
            p.run_verdict = verdicts.get(&p.run_id).map(|(v, _)| v.clone());
        }
        Ok(Trace {
            blob,
            recursive,
            files,
        })
    }

    /// The tables that each step of `run` ran over, by step.
    async fn tables_of(&self, run: RunId) -> Result<PlannedOver> {
        let events = self.log().run_events_of(run, &["steps_planned"]).await?;
        let over = events.into_iter().filter_map(|e| match e.event {
            Event::StepsPlanned { over, .. } => Some(over),
            _ => None,
        });
        let steps = over.flatten().map(|(step, t)| (step.to_string(), t));
        Ok(steps.collect())
    }

    /// The steps that made `blob`, oldest first, with their inputs untraced.
    /// `planned` keeps what [`Self::tables_of`] says of each run.
    async fn producers_of(
        &self,
        blob: Digest,
        planned: &mut BTreeMap<RunId, PlannedOver>,
    ) -> Result<Vec<Producer>> {
        let mut producers = Vec::new();
        let logged_all = self.log().producers(blob).await?;
        // (run that reused, run it reused from, manifest)
        let reused: Vec<(RunId, RunId, Digest)> = logged_all
            .iter()
            .filter_map(|l| match &l.event {
                Event::TaskReused {
                    manifest, from_run, ..
                } => Some((l.run_id, *from_run, *manifest)),
                _ => None,
            })
            .collect();
        for logged in logged_all {
            let Event::OutputsCommitted {
                step,
                task_hash,
                manifest,
                ..
            } = logged.event
            else {
                continue;
            };
            let m = self.manifest_in(logged.run_id, &manifest).await?;
            let mut as_outputs: Vec<String> = m
                .outputs
                .iter()
                .filter(|(_, o)| o.digest == blob)
                .map(|(n, _)| n.to_string())
                .collect();
            let file_name = m
                .outputs
                .iter()
                .find(|(_, o)| o.digest == blob)
                .and_then(|(n, _)| m.identity.outputs.get(n))
                .map(|d| crate::view::last_part(d.path.as_str()));
            if manifest == blob {
                as_outputs.push("manifest".into());
            }
            let inputs = m
                .identity
                .inputs
                .iter()
                .map(|(name, input)| {
                    let items = input
                        .items
                        .iter()
                        .map(|item| ProvenanceItem {
                            digest: item.digest,
                            stage_as: item.stage_as.clone(),
                            provenance: None,
                            already_shown: false,
                        })
                        .collect();
                    let list = input.list;
                    (name.clone(), ProvenanceInput { list, items })
                })
                .collect();
            let run = logged.run_id;
            let over = match planned.entry(run) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(e) => e.insert(self.tables_of(run).await?),
            };
            let tables = over.get(step.base()).into_iter().flatten();
            let tables = tables
                .map(|t| ProvenanceTable {
                    step: t.step.clone(),
                    output: t.output.clone(),
                    digest: t.digest,
                    provenance: None,
                    already_shown: false,
                })
                .collect();
            producers.push(Producer {
                step,
                run_id: logged.run_id,
                run_number: None,
                run_verdict: None,
                committed_at_ms: logged.ts_ms,
                task_hash,
                manifest,
                as_outputs,
                file_name,
                image: None,
                executor: m.identity.env_lock.executor.clone(),
                hermetic: m.identity.env_lock.hermetic,
                command: m.identity.command.clone(),
                params: m.identity.params.clone(),
                inputs,
                tables,
                reused_by: reused_from(&reused, logged.run_id, manifest),
            });
        }
        Ok(producers)
    }
}

/// The runs that reused `manifest` from `run`, directly or from a run that
/// had reused it, in the order they did.
fn reused_from(reused: &[(RunId, RunId, Digest)], run: RunId, manifest: Digest) -> Vec<RunId> {
    let mut out: Vec<RunId> = Vec::new();
    let mut sources = vec![run];
    for (by, from, m) in reused {
        if *m == manifest && sources.contains(from) && !out.contains(by) {
            out.push(*by);
            sources.push(*by);
        }
    }
    out
}
