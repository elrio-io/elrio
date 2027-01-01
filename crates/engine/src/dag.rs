//! Dependency structure of a plan.

use std::collections::{BTreeMap, BTreeSet};

use core_types::StepId;
use core_types::plan::{Plan, PlanRef, ResolvedStep};

/// Steps that `step` depends on: producers of its inputs and its decision gate.
pub fn dependencies(step: &ResolvedStep) -> BTreeSet<StepId> {
    let mut deps: BTreeSet<StepId> = step
        .inputs
        .values()
        .flat_map(|i| &i.items)
        .filter_map(|item| match &item.from {
            PlanRef::StepOutput { step, .. } => Some(step.clone()),
            PlanRef::Source(_) => None,
        })
        .collect();
    if let Some(gate) = &step.when {
        deps.insert(gate.decision.clone());
    }
    deps
}

/// A deterministic topological order (Kahn's algorithm, ties broken by id),
/// or the steps left on a cycle.
pub fn topo_order(steps: &BTreeMap<StepId, ResolvedStep>) -> Result<Vec<StepId>, Vec<StepId>> {
    order_after(steps, |_| false)
}

/// [`topo_order`] for steps added to a plan whose others are `planned`.
pub fn order_after(
    steps: &BTreeMap<StepId, ResolvedStep>,
    planned: impl Fn(&StepId) -> bool,
) -> Result<Vec<StepId>, Vec<StepId>> {
    let deps: BTreeMap<&StepId, BTreeSet<StepId>> = steps
        .iter()
        .map(|(n, s)| {
            let mut deps = dependencies(s);
            deps.retain(|d| !planned(d));
            (n, deps)
        })
        .collect();
    let mut done: BTreeSet<StepId> = BTreeSet::new();
    let mut order = Vec::with_capacity(steps.len());
    while order.len() < steps.len() {
        let ready: Vec<StepId> = deps
            .iter()
            .filter(|(n, d)| !done.contains(**n) && d.iter().all(|x| done.contains(x)))
            .map(|(n, _)| (*n).clone())
            .collect();
        if ready.is_empty() {
            return Err(steps
                .keys()
                .filter(|n| !done.contains(*n))
                .cloned()
                .collect());
        }
        for n in ready {
            done.insert(n.clone());
            order.push(n);
        }
    }
    Ok(order)
}

/// Steps that transitively depend on `step` (excluding `step` itself).
pub fn downstream(plan: &Plan, step: &StepId) -> BTreeSet<StepId> {
    let mut out = BTreeSet::new();
    let mut frontier = vec![step.clone()];
    while let Some(s) = frontier.pop() {
        for (n, st) in &plan.steps {
            if dependencies(st).contains(&s) && out.insert(n.clone()) {
                frontier.push(n.clone());
            }
        }
    }
    out
}
