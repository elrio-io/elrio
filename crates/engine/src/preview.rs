//! The reuse preview (ARCHITECTURE.md §16.5): what a run with a reuse plan
//! would reuse, and why each other step would run. It reads the plan and
//! the named run's results, and runs nothing.

use std::collections::{BTreeMap, VecDeque};

use core_types::StepId;
use core_types::event::Event;
use core_types::ids::RunId;
use core_types::plan::{Lockfile, SourcePin};
use core_types::reuse::{ReusePlan, Selection};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::compare::identity_changes;
use crate::dag;
use crate::made::HowMany;
use crate::run::{Done, Engine, EngineError, IngestSpec, Result, identity_for, load_manifest};
use crate::task::TaskState;

/// One step of a previewed run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PreviewStep {
    pub step: StepId,
    pub reused: bool,
    /// Why it would run, or a note on a reused step, in plain words.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Preview {
    pub from_run: RunId,
    pub steps: Vec<PreviewStep>,
    pub reused: usize,
    pub to_run: usize,
    /// Whether more than `to_run` may run: how many tasks some step has
    /// depends on a table that a step has yet to make.
    #[serde(default)]
    pub at_least: bool,
}

/// What a step was given in a run: CPUs and memory, from its last attempt.
fn requested(events: &[core_types::event::LoggedEvent]) -> BTreeMap<StepId, (u32, u64)> {
    let mut out = BTreeMap::new();
    for e in events {
        if let Event::AttemptMeasured { step, usage, .. } = &e.event {
            out.insert(
                step.clone(),
                (usage.requested.cpus, usage.requested.memory_mb),
            );
        }
    }
    out
}

impl Engine {
    /// Previews a run of `lock` with `plan` (ARCHITECTURE.md §16.5). A step
    /// after one that would run cannot be known yet: it is reused only if
    /// that step's output comes out byte for byte the same.
    pub async fn preview(&self, lock: &Lockfile, plan: ReusePlan) -> Result<Preview> {
        let ctx = self.prepare_reuse(lock, plan).await?;
        let from = ctx.plan.from_run;
        let log = self.log();
        let source = self.run_blobs(from);
        let results: BTreeMap<StepId, crate::eventlog::RunResult> = log
            .run_results(from)
            .await?
            .into_iter()
            .map(|r| (r.step.clone(), r))
            .collect();
        let cleaned = self.cleaned_tasks(from).await?;
        let was_given = requested(&log.run_events(from).await?);

        // Inputs whose digest is known before the run: local files, and S3
        // objects that were imported before.
        let mut sources = BTreeMap::new();
        for (id, pin) in &lock.plan.sources {
            match pin {
                SourcePin::Content { digest, size } => {
                    sources.insert(id.clone(), (*digest, *size));
                }
                SourcePin::Remote { etag, size } => {
                    let spec = IngestSpec {
                        run_id: RunId::new(),
                        attempt: core_types::ids::AttemptId::new(),
                        source: id.clone(),
                        url: lock.bindings.get(id).cloned().unwrap_or_default(),
                        etag: etag.clone(),
                        version: lock.versions.get(id).cloned(),
                        size: *size,
                    };
                    if let Some(known) = log.imported(spec.memo_key()?).await? {
                        sources.insert(id.clone(), known);
                    }
                }
            }
        }

        let cycle = |c: Vec<StepId>| EngineError::InvalidPlan(format!("cycle: {c:?}"));
        let mut order: VecDeque<StepId> = dag::topo_order(&lock.plan.steps).map_err(cycle)?.into();
        // The tables of a step that is reused are there already, so what
        // was planned from them is previewed too (ARCHITECTURE.md §4.5).
        let mut planned = lock.plan.steps.clone();
        let planner = crate::made::Planner::new(&lock.plan)
            .map_err(|e| EngineError::InvalidPlan(e.to_string()))?;
        let mut waiting = crate::made::waiting_steps(&lock.plan);
        let executor = self.inner().executor.clone();
        let mut done: BTreeMap<StepId, Done> = BTreeMap::new();
        let mut steps = Vec::new();
        while let Some(name) = order.pop_front() {
            let step = &planned[&name].clone();
            let mut push = |reused: bool, reason: Option<String>| {
                steps.push(PreviewStep {
                    step: name.clone(),
                    reused,
                    reason,
                })
            };
            if let Some(dep) = dag::dependencies(step)
                .into_iter()
                .find(|d| !done.contains_key(d))
            {
                push(
                    false,
                    Some(format!("to run, unless {dep}'s output comes out the same")),
                );
                continue;
            }
            if let Some(missing) = step
                .inputs
                .values()
                .flat_map(|i| &i.items)
                .find_map(|item| match &item.from {
                    core_types::plan::PlanRef::Source(s) if !sources.contains_key(s) => Some(s),
                    _ => None,
                })
            {
                push(
                    false,
                    Some(format!(
                        "to run, unless its input {missing} has the same bytes as before \
                         (it has not been brought in yet)"
                    )),
                );
                continue;
            }
            let (identity, _) = identity_for(
                executor.as_ref(),
                source.as_ref(),
                &sources,
                &name,
                step,
                &done,
            )
            .await?;
            let task_hash = identity.task_hash()?;
            let allowed = ctx.plan.select.allows(&name);
            match log.run_result(from, task_hash).await? {
                Some(_) if allowed && cleaned.contains(&name) => push(
                    false,
                    Some(format!(
                        "its files were deleted when run {from} was cleaned up"
                    )),
                ),
                Some(manifest) if allowed && (identity.env_lock.hermetic || ctx.process_ok) => {
                    let m = load_manifest(source.as_ref(), &manifest).await?;
                    if let Some(planner) = planner.as_ref().filter(|p| p.has_tables(&name)) {
                        if let Err(reason) = planner.plan(source.as_ref(), &name, &m).await? {
                            push(false, Some(format!("in run {from} it {reason}")));
                            continue;
                        }
                        if let Some(stretch) = planner.take(&name).await {
                            if let Some(selector) = stretch.unmatched(&ctx.plan.select).first() {
                                return Err(EngineError::Reuse(format!(
                                    "{} names {selector}, but the table that {name} made in run \
                                     {from} has no such row",
                                    crate::run::flag(&ctx.plan.select)
                                )));
                            }
                            let more =
                                dag::order_after(&stretch.steps, |s| planned.contains_key(s))
                                    .map_err(cycle)?;
                            order.extend(more);
                            planned.extend(stretch.steps);
                            waiting.retain(|w| !stretch.tasks.contains_key(&w.name));
                        }
                    }
                    let mut notes = Vec::new();
                    let now = Lockfile::for_task(&lock.resources, &name)
                        .cloned()
                        .unwrap_or_default();
                    if let Some((cpus, memory_mb)) = was_given.get(&name) {
                        if *memory_mb != now.memory_mb {
                            notes.push(format!(
                                "its memory changed ({memory_mb} MB → {} MB), which is not part \
                                 of any fingerprint",
                                now.memory_mb
                            ));
                        }
                        if *cpus != now.cpus {
                            notes.push(format!(
                                "its CPUs changed ({cpus} → {}), which are not part of any \
                                 fingerprint",
                                now.cpus
                            ));
                        }
                    }
                    done.insert(
                        name.clone(),
                        Done {
                            failure: None,
                            task_hash: Some(task_hash),
                            state: TaskState::Reused {
                                task_hash,
                                manifest,
                                from_run: Some(from),
                            },
                            manifest: Some(m),
                            executed: false,
                            decision: None,
                        },
                    );
                    push(true, (!notes.is_empty()).then(|| notes.join("; ")));
                }
                Some(_) if !allowed => push(
                    false,
                    Some(match ctx.plan.select {
                        Selection::Only(_) => "not named by --reuse-only".into(),
                        _ => "named by --rerun".into(),
                    }),
                ),
                Some(_) => push(
                    false,
                    Some(
                        "process mode: its tools are not part of its fingerprint, so it is \
                         reused only from a run on this machine without workers"
                            .into(),
                    ),
                ),
                None => {
                    let reason = match results.get(&name) {
                        Some(r) => {
                            let before = load_manifest(source.as_ref(), &r.manifest).await?;
                            let changes = identity_changes(&before.identity, &identity);
                            if changes.is_empty() {
                                "its fingerprint changed".to_owned()
                            } else {
                                changes
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join("; ")
                            }
                        }
                        None => format!("not in run {from}"),
                    };
                    push(false, Some(reason));
                }
            }
        }
        let at_least = waiting.iter().any(|w| w.tasks != HowMany::Exactly(1));
        for w in waiting {
            let reason = format!("to run {w}");
            steps.push(PreviewStep {
                step: w.name.into(),
                reused: false,
                reason: Some(reason),
            });
        }
        let reused = steps.iter().filter(|s| s.reused).count();
        Ok(Preview {
            from_run: from,
            to_run: steps.len() - reused,
            reused,
            at_least,
            steps,
        })
    }
}
