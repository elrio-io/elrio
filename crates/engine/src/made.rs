//! Tables that a step makes while its run goes on (ARCHITECTURE.md §4.5).
//!
//! The steps that run over such a table, and every step that takes something
//! from those, wait for it. What can be checked without the table is checked
//! before the run ([`check`]). When the step that makes it finishes, and
//! before its result is recorded, the table is read and the waiting steps
//! are planned from its rows ([`Planner`]).

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use cas::BlobStore;
use core_types::event::{Event, FailureReason, TableMade, TableRead};
use core_types::manifest::{OutputManifest, Tree};
use core_types::plan::{Later, Plan, PlanRef, ResolvedEnv, ResolvedStep};
use core_types::reuse::{Selection, StepSelector};
use core_types::spec::{
    InputRef, MadeTable, NormaliserId, OutputDecl, OutputKind, OverRows, Select, Spec, SpecEnv,
    SpecStep, StepInput, StepKind, TableRef,
};
use core_types::{Digest, Key, Name, RelPath, SourceId, StepId};

use crate::resolve::{
    Instance, MAX_SAMPLESHEET_BYTES, ResolveError, Row, Sheet, Sheets, TaskRow, Value,
    check_overlaps, check_shape, csv_table, deciding_task, expand, expand_step, level_tasks,
    per_columns, resolve_input, resolve_instances, stage, tasks,
};

/// A table that a step makes: the step, and the output.
type Made = (Name, Name);

/// The declaration of a table that a step makes.
pub(crate) fn declared<'a>(spec: &'a Spec, step: &Name, output: &Name) -> Option<&'a MadeTable> {
    spec.steps.get(step)?.outputs.get(output)?.table.as_ref()
}

/// The key column of a table.
pub(crate) fn key_of<'a>(spec: &'a Spec, table: &TableRef) -> Option<&'a Name> {
    match table {
        TableRef::Sheet(name) => spec.tables.get(name).map(|t| &t.key),
        TableRef::Made { step, output } => declared(spec, step, output).map(|t| &t.key),
    }
}

/// Whether some step makes a table.
pub(crate) fn makes_tables(spec: &Spec) -> bool {
    spec.steps
        .values()
        .any(|s| s.outputs.values().any(|o| o.table.is_some()))
}

/// The spec as a plan records it: without paths, descriptions, `accepts`,
/// `prefill`, settings, resources, image names and which outputs are results, none of
/// which a plan's hash may cover.
pub(crate) fn unlocated(spec: &Spec) -> Spec {
    let mut spec = spec.clone();
    spec.pipeline = None;
    spec.description = None;
    spec.settings = BTreeMap::new();
    for input in spec.inputs.values_mut() {
        input.description = None;
        input.path = None;
    }
    for table in spec.tables.values_mut() {
        table.description = None;
        table.path = None;
        table.accepts = BTreeMap::new();
        table.prefill = BTreeMap::new();
        table.from_folder = None;
    }
    for step in spec.steps.values_mut() {
        step.env = SpecEnv::Process {};
        step.resources = Default::default();
        for output in step.outputs.values_mut() {
            output.result = false;
        }
    }
    spec
}

/// A step's inputs, with those of each of its variants.
fn inputs(step: &SpecStep) -> impl Iterator<Item = &StepInput> {
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    step.inputs
        .values()
        .chain(cases.flat_map(|c| c.inputs.values()))
}

/// The steps that `step` takes something from, or asks for a decision.
fn takes_from(step: &SpecStep) -> BTreeSet<&Name> {
    inputs(step)
        .filter_map(|i| match &i.from {
            InputRef::StepOutput { step, .. } => Some(step),
            _ => None,
        })
        .chain(
            step.when
                .iter()
                .flat_map(|w| w.all())
                .filter_map(|c| c.decision.as_ref()),
        )
        .collect()
}

/// The steps that wait for tables made while running, each with every table
/// it waits for, directly or through a step it takes something from.
pub(crate) fn waiting(spec: &Spec) -> BTreeMap<Name, BTreeSet<Made>> {
    let mut out: BTreeMap<Name, BTreeSet<Made>> = BTreeMap::new();
    for (name, step) in &spec.steps {
        let made = step.for_each.iter().flat_map(|f| f.made());
        let made: BTreeSet<Made> = made.collect();
        if !made.is_empty() {
            out.insert(name.clone(), made);
        }
    }
    loop {
        let mut more = false;
        for (name, step) in &spec.steps {
            let through: Vec<Made> = takes_from(step)
                .into_iter()
                .filter_map(|s| out.get(s))
                .flatten()
                .cloned()
                .collect();
            if through.is_empty() {
                continue;
            }
            let mine = out.entry(name.clone()).or_default();
            for table in through {
                more |= mine.insert(table);
            }
        }
        if !more {
            return out;
        }
    }
}

/// How many tasks a step that waits for a table may have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HowMany {
    Exactly(usize),
    /// At most this many, by the table's `max_rows`.
    UpTo(usize),
    /// As many as the table that this step makes turns out to say.
    Unknown,
}

/// A step planned while the run goes on, as a preview shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingStep {
    pub name: Name,
    /// The step whose table it waits for.
    pub waits_for: Name,
    pub tasks: HowMany,
}

impl std::fmt::Display for WaitingStep {
    /// Such as "up to 50 times, after cluster makes its table".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.tasks {
            HowMany::Exactly(1) => f.write_str("once")?,
            HowMany::Exactly(n) => write!(f, "{n} times")?,
            HowMany::UpTo(1) => f.write_str("at most once")?,
            HowMany::UpTo(n) => write!(f, "up to {n} times")?,
            HowMany::Unknown => f.write_str("once per row")?,
        }
        write!(f, ", after {} makes its table", self.waits_for)
    }
}

/// The steps of a plan whose tasks are not in it yet.
pub fn waiting_steps(plan: &Plan) -> Vec<WaitingStep> {
    let Some(later) = &plan.later else {
        return Vec::new();
    };
    let sheets = sheets(plan, &later.spec);
    let steps = waiting(&later.spec).into_iter();
    steps
        .filter_map(|(name, tables)| {
            let step = later.spec.steps.get(&name)?;
            let levels = step.for_each.as_ref().map(|f| f.levels());
            let own = step.for_each.iter().flat_map(|f| f.made()).next();
            let mut tasks = HowMany::Exactly(1);
            for level in levels.unwrap_or_default() {
                let (n, exact) = match &level.table {
                    TableRef::Sheet(_) => {
                        let rows = sheets.get(&level.table);
                        let n = rows.and_then(|s| level_tasks(&level, s).ok());
                        (n.map(|t| t.len()), true)
                    }
                    TableRef::Made { step, output } => {
                        let most = declared(&later.spec, step, output).and_then(|t| t.max_rows);
                        (most.and_then(|n| usize::try_from(n).ok()), false)
                    }
                };
                tasks = match (tasks, n) {
                    (HowMany::Exactly(m), Some(n)) if exact => HowMany::Exactly(m * n),
                    (HowMany::Exactly(m) | HowMany::UpTo(m), Some(n)) => {
                        HowMany::UpTo(m.saturating_mul(n))
                    }
                    _ => HowMany::Unknown,
                };
            }
            Some(WaitingStep {
                waits_for: own.or_else(|| tables.into_iter().next())?.0,
                name,
                tasks,
            })
        })
        .collect()
}

/// The samplesheets of a plan.
fn sheets(plan: &Plan, spec: &Spec) -> Sheets {
    plan.tables
        .iter()
        .filter_map(|(name, table)| {
            let sheet = Sheet::planned(spec.tables.get(name)?, table);
            Some((TableRef::Sheet(name.clone()), sheet))
        })
        .collect()
}

/// A column that a step's rows have: its table, and whether it names files.
type Columns = BTreeMap<Name, (TableRef, bool)>;

/// The columns that a step may read.
fn columns(spec: &Spec, step: &SpecStep, sheets: &Sheets) -> Result<Columns, String> {
    let mut out = Columns::new();
    for level in step.for_each.iter().flat_map(|f| f.levels()) {
        let table = &level.table;
        let mine: Vec<(Name, bool)> = match table {
            TableRef::Sheet(name) => {
                let sheet = sheets
                    .get(table)
                    .ok_or_else(|| format!("for_each refers to unknown table {name}"))?;
                let named = sheet.columns.iter();
                named
                    .map(|c| (c.clone(), sheet.files.contains(c)))
                    .collect()
            }
            TableRef::Made { step, output } => {
                let t = declared(spec, step, output).ok_or_else(|| {
                    format!("for_each: {table} is not a table; give that output a `table`")
                })?;
                let files = t.files.iter().map(|c| (c.clone(), true));
                let values = t.values.iter().chain([&t.key]).map(|c| (c.clone(), false));
                files.chain(values).collect()
            }
        };
        for (col, file) in mine {
            if let Some((other, _)) = out.get(&col) {
                return Err(format!(
                    "{col} is a column of both {other} and {table}; rename one to combine them"
                ));
            }
            out.insert(col, (table.clone(), file));
        }
        for (what, col) in level
            .per
            .iter()
            .map(|c| ("per", c))
            .chain(level.only.keys().map(|c| ("where", c)))
        {
            match out.get(col) {
                Some((t, false)) if t == table => {}
                Some((t, true)) if t == table => {
                    return Err(format!("{what}: {col} is a file column of {table}"));
                }
                _ => return Err(format!("{what}: {table} has no column {col}")),
            }
        }
    }
    Ok(out)
}

/// Checks the tables that steps make and the steps that wait for them, as
/// far as that is possible before the tables are there, so that a mistake
/// in the pipeline or a samplesheet ends a launch and not a run that has gone
/// on for hours. Returns every task that is known already, of the steps that
/// wait too.
pub(crate) fn check(
    spec: &Spec,
    waiting: &BTreeMap<Name, BTreeSet<Made>>,
    sheets: &Sheets,
    normalisers: &[NormaliserId],
) -> Result<Vec<Instance>, ResolveError> {
    let invalid = |name: &Name, message: String| ResolveError::Invalid {
        step: StepId::from(name.clone()),
        message,
    };
    for (name, step) in &spec.steps {
        check_tables(step).map_err(|m| invalid(name, m))?;
    }
    // A step that waits for itself would wait forever.
    let mut left: BTreeSet<&Name> = waiting.keys().collect();
    loop {
        let ready: Vec<&Name> = left
            .iter()
            .filter(|n| {
                let step = &spec.steps[**n];
                let made = step.for_each.iter().flat_map(|f| f.made());
                let mut before: BTreeSet<Name> = made.map(|(s, _)| s).collect();
                before.extend(takes_from(step).into_iter().cloned());
                !before.iter().any(|b| left.contains(b))
            })
            .copied()
            .collect();
        if ready.is_empty() {
            break;
        }
        left.retain(|n| !ready.contains(n));
    }
    if !left.is_empty() {
        let steps = left.into_iter().cloned().map(StepId::from).collect();
        return Err(ResolveError::Cycle(steps));
    }
    // Each step's own tables first, so that a mistake there is not blamed on
    // a step that takes something from it.
    for name in waiting.keys() {
        columns(spec, &spec.steps[name], sheets).map_err(|m| invalid(name, m))?;
    }
    let mut known = Vec::new();
    let mut made_up = Vec::new();
    for (name, step) in &spec.steps {
        match &step.for_each {
            Some(f) if !f.made().is_empty() => made_up.extend(tasks_so_far(spec, name, sheets)?),
            _ => known.extend(expand_step(name, step, sheets)?),
        }
    }
    let by_id: BTreeMap<&StepId, &Instance> = known.iter().map(|i| (&i.id, i)).collect();
    let waits = known.iter().filter(|i| waiting.contains_key(&i.base));
    for task in waits.chain(&made_up) {
        check_waiting(spec, task, &known, &by_id, sheets, normalisers)?;
    }
    Ok(known)
}

/// Checks the tables that a step says it makes.
fn check_tables(step: &SpecStep) -> Result<(), String> {
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    if cases
        .flat_map(|c| c.outputs.values())
        .any(|o| o.table.is_some())
    {
        return Err("a variant's output can't be a table; put it in the step's own outputs".into());
    }
    for (output, o) in &step.outputs {
        let Some(t) = &o.table else { continue };
        let wrong = |m: &str| Err(format!("output {output}: {m}"));
        if step.for_each.is_some() {
            return wrong(
                "a table comes from a step that runs once, and this one has a for_each. Add a step that joins the tables into one",
            );
        }
        if step.kind == StepKind::Decision {
            return wrong("a decision step can't make a table");
        }
        if o.kind != OutputKind::File {
            return wrong("a table is a file, not a folder");
        }
        if t.max_rows == Some(0) {
            return wrong("max_rows must be at least 1");
        }
        let mut seen = BTreeSet::from([&t.key]);
        if let Some(twice) = t.files.iter().chain(&t.values).find(|c| !seen.insert(c)) {
            return wrong(&format!("its table names column {twice} twice"));
        }
    }
    Ok(())
}

/// A step's tasks as far as they are known before its tables are made. Its
/// samplesheets' rows are all here. A table that a step has yet to make
/// stands for one row, with a made-up value in each column, and for one row
/// per variant where it is what chooses the variant.
fn tasks_so_far(spec: &Spec, name: &Name, sheets: &Sheets) -> Result<Vec<Instance>, ResolveError> {
    let step = &spec.steps[name];
    let invalid = |message: String| ResolveError::Invalid {
        step: StepId::from(name.clone()),
        message,
    };
    let levels = step.for_each.iter().flat_map(|f| f.levels());
    let (here, later): (Vec<OverRows>, Vec<OverRows>) =
        levels.partition(|l| l.table.sheet().is_some());

    // Values that differ, so that no two paths are the same by chance.
    let mut numbers = 1..;
    let mut made_up = || format!("x{}", numbers.next().unwrap_or_default());
    let mut wanted: BTreeMap<&Name, &String> = BTreeMap::new();
    let mut made = Sheets::new();
    for level in &later {
        let TableRef::Made { step, output } = &level.table else {
            continue;
        };
        let Some(t) = declared(spec, step, output) else {
            continue;
        };
        wanted.extend(&level.only);
        let mut row = Row::new();
        for col in &t.files {
            let file = PlanRef::StepOutput {
                step: step.clone().into(),
                output: output.clone(),
                path: None,
            };
            row.insert(col.clone(), Value::Files(vec![file]));
        }
        for col in t.values.iter().chain([&t.key]) {
            let value = level.only.get(col).cloned().unwrap_or_else(&mut made_up);
            row.insert(col.clone(), Value::Text(value));
        }
        let key: Key = "x".parse().map_err(|e| invalid(format!("{e}")))?;
        made.insert(level.table.clone(), sheet(t, vec![(key, row)]));
    }
    let made = tasks(&later, &made).map_err(invalid)?;

    let rows = match here.is_empty() {
        true => vec![(None, TaskRow::default())],
        false => {
            let rows = tasks(&here, sheets).map_err(invalid)?.into_iter();
            rows.map(|(key, row)| (Some(key), row)).collect()
        }
    };
    let mut out = Vec::new();
    for (sample, row) in rows {
        // Messages name the rows that a person can look up.
        let id = StepId::new(name, sample.as_ref());
        for (key, more) in &made {
            let mut row = row.clone();
            row.cells.extend(more.cells.clone());
            row.origin.extend(more.origin.clone());
            let key = Key::join(sample.iter().chain([key])).map_err(|e| invalid(e.to_owned()))?;
            let by = step.variants.as_ref().and_then(|v| {
                let col: Name = v.by.strip_prefix("row.")?.parse().ok()?;
                let from_made = matches!(row.origin.get(&col), Some(TableRef::Made { .. }));
                (from_made && !wanted.contains_key(&col)).then_some((col, &v.cases))
            });
            let rows: Vec<TaskRow> = match by {
                None => vec![row],
                Some((col, cases)) => {
                    let with = |case: &String| {
                        let mut row = row.clone();
                        let value = Value::Text(case.clone());
                        row.cells.insert(col.clone(), value);
                        row
                    };
                    cases.keys().map(with).collect()
                }
            };
            for row in rows {
                let task = Instance {
                    step: expand(&id, step, Some(&key), Some(&row))?,
                    id: id.clone(),
                    base: name.clone(),
                    key: Some(key.clone()),
                    row: Some(row),
                };
                out.push(task);
            }
        }
    }
    Ok(out)
}

/// Whether what an input of `task` takes is known before any table is made:
/// the tasks of the step it takes from are, and so are the values that
/// choose among them.
fn known(spec: &Spec, task: &Instance, input: &StepInput) -> bool {
    let origin = |col: &Name| task.row.as_ref().and_then(|r| r.origin.get(col));
    let made = |col: &Name| matches!(origin(col), Some(TableRef::Made { .. }));
    match &input.from {
        InputRef::Source(_) | InputRef::Table(_) => true,
        InputRef::Row(col) => !made(col),
        InputRef::StepOutput { step, select, .. } => {
            let Some(target) = spec.steps.get(step).filter(|_| *step != task.base) else {
                return true;
            };
            let Some(for_each) = &target.for_each else {
                return true;
            };
            let by = match select {
                _ if !input.matching.is_empty() => input.matching.clone(),
                Select::Same => per_columns(spec, target),
                Select::All | Select::Key(_) => Vec::new(),
            };
            for_each.made().is_empty() && !by.iter().any(made)
        }
    }
}

/// Checks a task of a step that waits for a table: in full what is known
/// already, and for the rest that it names things that exist.
fn check_waiting(
    spec: &Spec,
    task: &Instance,
    all: &[Instance],
    by_id: &BTreeMap<&StepId, &Instance>,
    sheets: &Sheets,
    normalisers: &[NormaliserId],
) -> Result<(), ResolveError> {
    let id = &task.id;
    let invalid = |message: String| ResolveError::Invalid {
        step: id.clone(),
        message,
    };
    let mine = columns(spec, &spec.steps[&task.base], sheets).map_err(invalid)?;
    let mut has: BTreeSet<&Name> = BTreeSet::new();
    let mut paths: Vec<RelPath> = Vec::new();
    for (n, (name, input)) in task.step.inputs.iter().enumerate() {
        let staged = if known(spec, task, input) {
            match resolve_input(spec, task, all, by_id, name, input)? {
                Some(input) => input,
                None => continue,
            }
        } else {
            let list = check_input(spec, task, &mine, name, input, sheets).map_err(invalid)?;
            has.insert(name);
            // How many it will be is not known, or whether it will be any.
            if list || input.optional {
                continue;
            }
            let file = PlanRef::Source(SourceId::table(name));
            stage(
                task,
                name,
                input,
                vec![(file, Some(format!("y{n}")))],
                false,
            )?
        };
        has.insert(name);
        paths.extend(staged.items.into_iter().map(|i| i.stage_as));
    }
    check_shape(id, &task.step, normalisers, |n| has.contains(n))?;
    check_overlaps(id, paths.iter())?;
    if let Some(gate) = task.step.gate() {
        let decides = spec.steps.get(&gate.decision);
        let asks = StepInput {
            from: InputRef::StepOutput {
                step: gate.decision.clone(),
                select: Select::Same,
                output: gate.decision.clone(),
                path: None,
            },
            stage_as: None,
            optional: false,
            otherwise: None,
            matching: Vec::new(),
            only: BTreeMap::new(),
        };
        if known(spec, task, &asks) {
            deciding_task(spec, task, all, &gate)?;
        } else if decides.is_none_or(|d| d.kind != StepKind::Decision) {
            return Err(ResolveError::Decision {
                step: id.clone(),
                message: "`when.decision` must name another step of kind `decision`".into(),
            });
        }
    }
    Ok(())
}

/// Checks an input that only a table will say more about, and says whether
/// it is a list.
fn check_input(
    spec: &Spec,
    task: &Instance,
    mine: &Columns,
    name: &Name,
    input: &StepInput,
    sheets: &Sheets,
) -> Result<bool, String> {
    let unknown = || format!("input {name} refers to unknown {}", input.from);
    let list = match &input.from {
        InputRef::Source(_) | InputRef::Table(_) => false,
        InputRef::Row(col) => {
            if !mine.get(col).ok_or_else(unknown)?.1 {
                return Err(format!("input {name}: row.{col} is not a file column"));
            }
            true
        }
        InputRef::StepOutput {
            step,
            select,
            output,
            path,
        } => {
            let target = spec.steps.get(step).filter(|_| *step != task.base);
            let target = target.ok_or_else(unknown)?;
            let cases = target.variants.iter().flat_map(|v| v.cases.values());
            let made: Vec<&OutputDecl> = std::iter::once(&target.outputs)
                .chain(cases.map(|c| &c.outputs))
                .filter_map(|o| o.get(output))
                .collect();
            if made.is_empty() {
                return Err(unknown());
            }
            if path.is_some() && !made.iter().any(|o| o.kind == OutputKind::Dir) {
                return Err(format!(
                    "input {name}: a /path needs a directory output, {step}.{output} is a file"
                ));
            }
            let at = |m: String| format!("input {name}: {m}");
            let theirs =
                columns(spec, target, sheets).map_err(|m| at(format!("step {step}: {m}")))?;
            let explicit = !input.matching.is_empty();
            let by = match select {
                Select::Key(_) if explicit || !input.only.is_empty() => {
                    return Err(at(format!(
                        "match and where apply to steps.{step} or steps.{step}[*], not to one key"
                    )));
                }
                _ if explicit => input.matching.clone(),
                Select::Same => per_columns(spec, target),
                Select::All | Select::Key(_) => Vec::new(),
            };
            for col in &by {
                let Some((from, _)) = mine.get(col) else {
                    return Err(at(match explicit {
                        true => format!("match: this step has no column {col}"),
                        false => format!(
                            "step {step} runs once per {col}, and this step does not; use steps.{step}[*] or steps.{step}[<key>]"
                        ),
                    }));
                };
                if let (TableRef::Sheet(a), Some((TableRef::Sheet(b), _))) = (from, theirs.get(col))
                    && a != b
                {
                    return Err(at(format!(
                        "column {col} comes from {a} here and from {b} in step {step}"
                    )));
                }
            }
            if let Some(col) = by
                .iter()
                .chain(input.only.keys())
                .find(|c| !theirs.contains_key(*c))
            {
                return Err(at(format!("step {step} has no column {col}")));
            }
            *select == Select::All
        }
    };
    let each = |s: &String| s.contains("{i}") || s.contains("{key}");
    if list && input.stage_as.as_ref().is_some_and(|s| !each(s)) {
        return Err(format!(
            "input {name} is a list; its stage_as must contain {{i}} or {{key}}"
        ));
    }
    Ok(list)
}

/// The steps planned from the tables that one step made.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stretch {
    /// Each step that is planned now, with its tasks: none, if no row is
    /// for it.
    pub(crate) tasks: BTreeMap<Name, Vec<StepId>>,
    pub(crate) steps: BTreeMap<StepId, ResolvedStep>,
}

impl Stretch {
    /// The tasks that a selection names and that no row led to.
    pub(crate) fn unmatched<'a>(&self, select: &'a Selection) -> Vec<&'a StepSelector> {
        let missing = |s: &&StepSelector| {
            let Some((step, _)) = s.0.split_once('[') else {
                return false;
            };
            let tasks = self.tasks.iter().find(|(n, _)| n.as_str() == step);
            tasks.is_some_and(|(_, ids)| !ids.iter().any(|id| s.matches(id)))
        };
        select.selectors().iter().filter(missing).collect()
    }
}

/// Plans the steps of one run that wait for tables, as the tables are made.
#[derive(Debug)]
pub(crate) struct Planner {
    spec: Spec,
    env: BTreeMap<Name, ResolvedEnv>,
    waiting: BTreeMap<Name, BTreeSet<Made>>,
    state: tokio::sync::Mutex<State>,
}

#[derive(Debug, Clone, Default)]
struct State {
    sheets: Sheets,
    /// Every task planned so far.
    instances: Vec<Instance>,
    /// The tables made so far.
    made: BTreeMap<Made, Digest>,
    /// The steps already planned from a table.
    planned: BTreeSet<Name>,
    /// What each step's tables led to, until the run takes it.
    stretches: BTreeMap<StepId, Stretch>,
}

impl Planner {
    /// For a run of `plan`; `None` when none of its steps makes a table.
    pub(crate) fn new(plan: &Plan) -> Result<Option<Self>, ResolveError> {
        let Some(later) = &plan.later else {
            return Ok(None);
        };
        let Later { spec, env } = &**later;
        let waiting = waiting(spec);
        let sheets = sheets(plan, spec);
        let mut instances = Vec::new();
        for (name, step) in &spec.steps {
            if !waiting.contains_key(name) {
                instances.extend(expand_step(name, step, &sheets)?);
            }
        }
        Ok(Some(Self {
            spec: spec.clone(),
            env: env.clone(),
            waiting,
            state: tokio::sync::Mutex::new(State {
                sheets,
                instances,
                ..State::default()
            }),
        }))
    }

    /// The steps that wait for tables, each with the steps that make them.
    pub(crate) fn waiting(&self) -> BTreeMap<Name, BTreeSet<StepId>> {
        let makers = |t: &BTreeSet<Made>| t.iter().map(|(s, _)| s.clone().into()).collect();
        self.waiting
            .iter()
            .map(|(name, tables)| (name.clone(), makers(tables)))
            .collect()
    }

    /// Whether `step` makes a table.
    pub(crate) fn has_tables(&self, step: &StepId) -> bool {
        self.tables(step).next().is_some()
    }

    fn tables(&self, step: &StepId) -> impl Iterator<Item = (&Name, &Name, &MadeTable)> {
        let found = self
            .spec
            .steps
            .iter()
            .find(|(n, _)| n.as_str() == step.as_str());
        found.into_iter().flat_map(|(name, s)| {
            s.outputs
                .iter()
                .filter_map(move |(o, d)| Some((name, o, d.table.as_ref()?)))
        })
    }

    /// Reads the tables that `step` made and plans the steps that waited
    /// for nothing else. Returns the event that records it; [`Self::take`]
    /// has the plan. The outer error is the store's, the inner one the
    /// step's: its table can't be used, and nothing was planned.
    pub(crate) async fn plan(
        &self,
        blobs: &dyn BlobStore,
        step: &StepId,
        manifest: &OutputManifest,
    ) -> Result<Result<Event, FailureReason>, cas::CasError> {
        let mut kept = self.state.lock().await;
        let mut state = kept.clone();
        let mut tables = BTreeMap::new();
        for (name, output, declared) in self.tables(step) {
            let bad = |message: String| FailureReason::BadTable {
                output: output.clone(),
                message,
            };
            let sheet = match read(blobs, name, output, declared, manifest).await? {
                Ok(sheet) => sheet,
                Err(message) => return Ok(Err(bad(message))),
            };
            let digest = manifest.outputs[output].digest;
            tables.insert(
                output.clone(),
                TableMade {
                    digest,
                    rows: sheet.records.len() as u64,
                },
            );
            state.made.insert((name.clone(), output.clone()), digest);
            let table = TableRef::Made {
                step: name.clone(),
                output: output.clone(),
            };
            state.sheets.insert(table, sheet);
        }
        let stretch = match self.stretch(&mut state) {
            Ok(stretch) => stretch,
            Err((waiting, e)) => {
                let its = |(s, _): &&Made| s.as_str() == step.as_str();
                let output = self.waiting[&waiting].iter().find(its);
                let output = output.map(|(_, o)| o.clone());
                let output = output.or_else(|| tables.keys().next().cloned());
                return Ok(Err(match output {
                    Some(output) => FailureReason::BadTable {
                        output,
                        message: e.to_string(),
                    },
                    None => FailureReason::Engine {
                        message: e.to_string(),
                    },
                }));
            }
        };
        let event = Event::StepsPlanned {
            step: step.clone(),
            tables,
            tasks: stretch.tasks.clone(),
            over: self.over(&stretch, &state),
        };
        state.stretches.insert(step.clone(), stretch);
        *kept = state;
        Ok(Ok(event))
    }

    /// The tables that each newly planned step runs over.
    fn over(&self, stretch: &Stretch, state: &State) -> BTreeMap<Name, Vec<TableRead>> {
        let tables = |name: &Name| -> Vec<TableRead> {
            let made = self.spec.steps[name].for_each.iter().flat_map(|f| f.made());
            made.filter_map(|table| {
                let digest = *state.made.get(&table)?;
                let (step, output) = table;
                Some(TableRead {
                    step,
                    output,
                    digest,
                })
            })
            .collect()
        };
        let steps = stretch.tasks.keys().map(|n| (n.clone(), tables(n)));
        steps.filter(|(_, t)| !t.is_empty()).collect()
    }

    /// Plans every step whose tables are all there. An error names the step
    /// that could not be planned.
    fn stretch(&self, state: &mut State) -> Result<Stretch, (Name, ResolveError)> {
        let mut out = Stretch::default();
        let mut new: Vec<(&Name, Vec<Instance>)> = Vec::new();
        for (name, tables) in &self.waiting {
            if state.planned.contains(name) || !tables.iter().all(|t| state.made.contains_key(t)) {
                continue;
            }
            let tasks = expand_step(name, &self.spec.steps[name], &state.sheets)
                .map_err(|e| (name.clone(), e))?;
            let ids = tasks.iter().map(|t| t.id.clone()).collect();
            out.tasks.insert(name.clone(), ids);
            state.instances.extend(tasks.iter().cloned());
            new.push((name, tasks));
            state.planned.insert(name.clone());
        }
        // No normaliser exists yet, and the launch refused any it did not
        // know.
        for (name, tasks) in &new {
            let mut steps = resolve_instances(&self.spec, tasks, &state.instances, &[])
                .map_err(|e| ((*name).clone(), e))?;
            for step in steps.values_mut() {
                step.env = self.env[*name].clone();
            }
            out.steps.extend(steps);
        }
        Ok(out)
    }

    /// The steps planned from the tables of `step`, once.
    pub(crate) async fn take(&self, step: &StepId) -> Option<Stretch> {
        self.state.lock().await.stretches.remove(step)
    }
}

/// A made table as `for_each` reads it.
fn sheet(declared: &MadeTable, records: Vec<(Key, Row)>) -> Sheet {
    let columns = declared.files.iter().chain(&declared.values);
    Sheet {
        key: declared.key.clone(),
        files: declared.files.clone(),
        derived: BTreeMap::new(),
        records,
        columns: columns.chain([&declared.key]).cloned().collect(),
    }
}

/// Reads and checks a table that `step` made.
async fn read(
    blobs: &dyn BlobStore,
    step: &Name,
    output: &Name,
    declared: &MadeTable,
    manifest: &OutputManifest,
) -> Result<Result<Sheet, String>, cas::CasError> {
    let (Some(entry), Some(decl)) = (
        manifest.outputs.get(output),
        manifest.identity.outputs.get(output),
    ) else {
        return Ok(Err("the step did not make it".into()));
    };
    if entry.size > MAX_SAMPLESHEET_BYTES {
        return Ok(Err(format!(
            "it is larger than {} MB",
            MAX_SAMPLESHEET_BYTES >> 20
        )));
    }
    let bytes = blobs.read_verified(&entry.digest).await?;
    let (mut sheet, lines) = match rows(&bytes, declared) {
        Ok(read) => read,
        Err(message) => return Ok(Err(message)),
    };
    // Where its rows name files, relative to its own folder.
    let folder: Vec<&str> = decl.path.as_str().split('/').collect();
    let folder = &folder[..folder.len() - 1];
    let mut trees: BTreeMap<Digest, Tree> = BTreeMap::new();
    for ((key, row), (line, named)) in sheet.records.iter_mut().zip(lines) {
        for (col, file) in named {
            let found = match within(folder, &file) {
                Some(path) => find(blobs, manifest, &path, &mut trees).await?,
                None => None,
            };
            let Some((from, path)) = found else {
                return Ok(Err(format!(
                    "{key} names {file:?} in column {col} on line {line}, and {step} made no such file in its outputs. Name files relative to the folder that the table is in"
                )));
            };
            let file = PlanRef::StepOutput {
                step: step.clone().into(),
                output: from,
                path,
            };
            row.insert(col, Value::Files(vec![file]));
        }
    }
    Ok(Ok(sheet))
}

/// A row's line, and the files it names by column.
type Named = (u64, Vec<(Name, String)>);

/// The rows of a table, sorted by key, with the files that each still has
/// to have looked up.
fn rows(bytes: &[u8], declared: &MadeTable) -> Result<(Sheet, Vec<Named>), String> {
    let (mut reader, headers) = csv_table(bytes).map_err(|e| e.to_string())?;
    // A column that is not declared may be called anything: R's write.csv
    // starts with one that has no name.
    let mut columns: Vec<(&Name, usize)> = Vec::new();
    for col in [&declared.key]
        .into_iter()
        .chain(&declared.files)
        .chain(&declared.values)
    {
        let mut at = headers
            .iter()
            .enumerate()
            .filter(|(_, h)| *h == col.as_str());
        let Some((i, _)) = at.next() else {
            let has: Vec<&str> = headers.iter().collect();
            return Err(format!(
                "it has no column {col}; its columns are {}",
                has.join(", ")
            ));
        };
        if at.next().is_some() {
            return Err(format!("it has two columns {col}"));
        }
        columns.push((col, i));
    }
    let mut read: Vec<((Key, Row), Named)> = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        let line = record.position().map_or(0, csv::Position::line);
        let mut row = Row::new();
        let mut files = Vec::new();
        let mut key = None;
        for (col, i) in &columns {
            let value = record.get(*i).unwrap_or_default();
            if **col == declared.key {
                key = Some(Key::part(value).map_err(|e| {
                    format!("{value:?} in column {col} on line {line} can't name a task: {e}")
                })?);
            }
            if !declared.files.contains(col) {
                row.insert((*col).clone(), Value::Text(value.to_owned()));
                continue;
            }
            row.insert((*col).clone(), Value::Files(Vec::new()));
            if !value.is_empty() {
                files.push(((*col).clone(), value.to_owned()));
            }
        }
        if let Some(key) = key {
            read.push(((key, row), (line, files)));
        }
    }
    if let Some(most) = declared.max_rows
        && read.len() > usize::try_from(most).unwrap_or(usize::MAX)
    {
        return Err(format!(
            "it has {} rows, and its max_rows is {most}",
            read.len()
        ));
    }
    // Sorted, so that lists built from them don't depend on the table's order.
    read.sort_by(|a, b| a.0.0.cmp(&b.0.0));
    for pair in read.windows(2) {
        let [((key, _), (first, _)), ((next, _), (second, _))] = pair else {
            continue;
        };
        if key == next {
            return Err(format!(
                "it names {key} twice, on lines {first} and {second}. Each row needs its own name in column {}",
                declared.key
            ));
        }
    }
    let (records, lines) = read.into_iter().unzip();
    Ok((sheet(declared, records), lines))
}

/// `file`, as named from `folder`, as a path among the step's outputs.
/// `None` if it leads out of them.
fn within(folder: &[&str], file: &str) -> Option<RelPath> {
    if file.starts_with('/') {
        return None;
    }
    let mut at: Vec<&str> = folder.to_vec();
    for part in file.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                at.pop()?;
            }
            _ => at.push(part),
        }
    }
    at.join("/").parse().ok()
}

/// The output that is or holds `path`, and the path within it, if the step
/// made it.
async fn find(
    blobs: &dyn BlobStore,
    manifest: &OutputManifest,
    path: &RelPath,
    trees: &mut BTreeMap<Digest, Tree>,
) -> Result<Option<(Name, Option<RelPath>)>, cas::CasError> {
    for (output, decl) in &manifest.identity.outputs {
        let Some(entry) = manifest.outputs.get(output) else {
            continue;
        };
        if decl.path == *path {
            return Ok(Some((output.clone(), None)));
        }
        let inside = path.as_str().strip_prefix(decl.path.as_str());
        let Some(inside) = inside.and_then(|p| p.strip_prefix('/')) else {
            continue;
        };
        if entry.kind != OutputKind::Dir {
            return Ok(None);
        }
        let (mut at, mut kind) = (entry.digest, entry.kind);
        for part in inside.split('/') {
            if kind != OutputKind::Dir {
                return Ok(None);
            }
            let tree = match trees.entry(at) {
                Entry::Occupied(read) => read.into_mut(),
                Entry::Vacant(e) => e.insert(cas::tree::read_tree(blobs, &at).await?),
            };
            let found = tree.entries.iter().find(|e| e.name == part);
            let Some(found) = found else { return Ok(None) };
            (at, kind) = (found.digest, found.kind);
        }
        return Ok(inside.parse().ok().map(|p| (output.clone(), Some(p))));
    }
    Ok(None)
}
