//! The steps that a run will have (ARCHITECTURE.md §15), so that its page and
//! the list of runs say how much is left. A run's history names a step only
//! once it is ready to start. The rest is worked out from what the history
//! does say: the pipeline's snapshot, and the files that the run was given.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use core_types::Digest;
use core_types::spec::{OverRows, Spec, TableRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::made::declared;
use crate::pipelines::PIPELINE_FILE;
use crate::view::RunView;

/// A step that a run has, or will have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlannedStep {
    pub name: String,
    /// Whether it runs once per row of a table.
    pub per_row: bool,
    /// How many tasks it has. Absent when only the samplesheet says, as for
    /// a step that runs for some of its rows, or a table whose rows may name
    /// no file: elrio never reads that file again, because it may have
    /// changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<usize>,
    /// The most tasks it can have, while that is all that is known: it runs
    /// once per row of a table that a step has yet to make.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_to: Option<usize>,
    /// The step that makes that table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
}

impl PlannedStep {
    /// Says how many tasks it turned out to have.
    pub(crate) fn settle(&mut self, tasks: usize) {
        self.tasks = Some(tasks);
        self.up_to = None;
        self.made_by = None;
    }
}

/// The steps of `spec` in an order they can run in, over the tables whose
/// files are among `sources`, a run's names for its inputs.
pub fn planned<'a>(spec: &Spec, sources: impl Iterator<Item = &'a str>) -> Vec<PlannedStep> {
    // A table's file is `<table>/<row>/<column>/<number>`.
    let mut rows: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for name in sources {
        let mut parts = name.split('/');
        if let (Some(table), Some(row), Some(_)) = (parts.next(), parts.next(), parts.next()) {
            rows.entry(table).or_default().insert(row);
        }
    }
    // Rows without a file have no name here: where there may be some, how
    // many rows there are is not known.
    rows.retain(|table, _| every_row_has_a_file(spec, table));
    let mut after: BTreeMap<&str, BTreeSet<&str>> = spec
        .steps
        .keys()
        .map(|n| (n.as_str(), BTreeSet::new()))
        .collect();
    let graph = crate::pipelines::graph(spec);
    for e in &graph.edges {
        if let (Some(from), Some(to)) = (e.from.strip_prefix("steps."), e.to.strip_prefix("steps."))
            && let Some(deps) = after.get_mut(to)
        {
            deps.insert(from);
        }
    }
    let mut out = Vec::with_capacity(after.len());
    while !after.is_empty() {
        let mut next: Vec<&str> = after
            .iter()
            .filter(|(_, deps)| deps.iter().all(|d| !after.contains_key(d)))
            .map(|(n, _)| *n)
            .collect();
        if next.is_empty() {
            // A cycle, which no run has.
            next = after.keys().copied().collect();
        }
        for name in next {
            after.remove(name);
            let levels = spec
                .steps
                .iter()
                .find(|(n, _)| n.as_str() == name)
                .and_then(|(_, s)| s.for_each.as_ref())
                .map(|f| f.levels());
            // A samplesheet's rows, where they are known.
            let rows_of = |l: &OverRows| {
                let table = l.table.sheet()?;
                (l.per.is_empty() && l.only.is_empty())
                    .then(|| Some(rows.get(table.as_str())?.len()))?
            };
            let most = |l: &OverRows| match &l.table {
                TableRef::Sheet(_) => rows_of(l),
                TableRef::Made { step, output } => {
                    usize::try_from(declared(spec, step, output)?.max_rows?).ok()
                }
            };
            let product = |n: &dyn Fn(&OverRows) -> Option<usize>| {
                let mut levels = levels.iter().flatten();
                levels.try_fold(1, |all: usize, l| all.checked_mul(n(l)?))
            };
            let made_by = levels.iter().flatten().find_map(|l| match &l.table {
                TableRef::Made { step, .. } => Some(step.to_string()),
                TableRef::Sheet(_) => None,
            });
            out.push(PlannedStep {
                name: name.to_owned(),
                per_row: levels.is_some(),
                tasks: product(&rows_of),
                up_to: made_by.as_ref().and_then(|_| product(&most)),
                made_by,
            });
        }
    }
    out
}

/// Whether a run could only start with a file in each row of `table`: some
/// step that runs once for every row needs one.
fn every_row_has_a_file(spec: &Spec, table: &str) -> bool {
    use core_types::spec::InputRef;
    let Some((table, _)) = spec.tables.iter().find(|(n, _)| n.as_str() == table) else {
        return false;
    };
    spec.steps.values().any(|step| {
        let every_row = step.for_each.as_ref().is_some_and(|f| {
            f.levels()
                .iter()
                .any(|l| l.table.is(table) && l.per.is_empty() && l.only.is_empty())
        });
        let this = TableRef::Sheet(table.clone());
        every_row
            && step.inputs.values().any(|i| match &i.from {
                InputRef::Row(c) => !i.optional && crate::sheets::reads_from(spec, step, &this, c),
                _ => false,
            })
    })
}

/// How many snapshots' specs are kept.
const KEPT: usize = 200;

/// How long a page waits for snapshots that it has not read yet. Without
/// them it is still worth showing, and the next answer may have them.
const WAIT: Duration = Duration::from_secs(1);

/// After this long, a snapshot that the store has not sent is asked for
/// again.
const GIVE_UP: Duration = Duration::from_secs(60);

/// The specs of the snapshots that runs name. A snapshot never changes, so
/// each is read once.
#[derive(Debug, Default)]
pub(crate) struct Specs(Mutex<BTreeMap<Digest, Held>>);

#[derive(Debug, Clone)]
enum Held {
    /// `None` if it is not in the store, or this elrio cannot read it.
    Read(Option<Arc<Spec>>),
    /// On its way since then. The channel closes when it is here, or could
    /// not be read.
    Asked(Instant, watch::Receiver<()>),
}

impl Specs {
    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<Digest, Held>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl crate::run::Engine {
    /// The snapshot of `view`'s run, if its spec has yet to be read.
    pub(crate) fn unread_pipeline(&self, view: &RunView) -> Option<Digest> {
        let tree = view.pipeline_version.as_ref()?.tree;
        (!matches!(self.inner().specs.held().get(&tree), Some(Held::Read(_)))).then_some(tree)
    }

    /// Reads the specs of these snapshots, and waits for them, but at most
    /// [`WAIT`]: a slow store goes on in the background, and holds up one
    /// answer and no more.
    pub(crate) async fn read_pipelines(&self, trees: impl IntoIterator<Item = Digest>) {
        let mut waits = Vec::new();
        for tree in trees {
            let mut held = self.inner().specs.held();
            match held.get(&tree) {
                Some(Held::Read(_)) => continue,
                Some(Held::Asked(since, done)) if since.elapsed() < GIVE_UP => {
                    waits.push((*since, done.clone()));
                    continue;
                }
                _ => {}
            }
            if held.len() >= KEPT {
                held.clear();
            }
            let (here, done) = watch::channel(());
            let now = Instant::now();
            held.insert(tree, Held::Asked(now, done.clone()));
            drop(held);
            waits.push((now, done));
            let (blobs, specs) = (self.inner().blobs.clone(), self.inner().specs.clone());
            tokio::spawn(async move {
                let read = tokio::time::timeout(GIVE_UP, read_spec(&*blobs, tree)).await;
                let mut held = specs.held();
                match read {
                    Ok(Ok(spec)) => {
                        held.insert(tree, Held::Read(spec));
                    }
                    failed => {
                        tracing::debug!(?failed, %tree, "could not read a run's pipeline");
                        held.remove(&tree);
                    }
                }
                drop(held);
                drop(here);
            });
        }
        for (since, mut done) in waits {
            let left = WAIT.saturating_sub(since.elapsed());
            // An error says that it closed, which is what this waits for.
            let _ = tokio::time::timeout(left, done.changed()).await;
        }
    }

    /// The steps that `view`'s run will have. Empty when the history does
    /// not say which pipeline it ran, as for a spec file run directly, or its
    /// snapshot is gone. `None` when the snapshot has yet to be read.
    pub(crate) fn planned_steps(&self, view: &RunView) -> Option<Vec<PlannedStep>> {
        let Some(tree) = view.pipeline_version.as_ref().map(|p| p.tree) else {
            return Some(Vec::new());
        };
        let Some(Held::Read(spec)) = self.inner().specs.held().get(&tree).cloned() else {
            return None;
        };
        let spec = spec.map(|spec| as_run(spec, view));
        let names = view.sources.iter().map(|s| s.name.as_str());
        let mut steps = spec.map_or_else(Vec::new, |spec| planned(&spec, names));
        for step in &mut steps {
            if let Some(tasks) = view.made.get(&step.name) {
                step.settle(*tasks);
            } else if view.unplanned.contains(&step.name) {
                step.settle(1);
            }
        }
        Some(steps)
    }
}

impl crate::run::Engine {
    /// The pipeline of `view`'s run, for the settings that it had, which [`crate::view::load_run`] has
    /// read. `None` when [`Self::planned_steps`] has no steps for it.
    pub(crate) fn run_spec(&self, view: &RunView) -> Option<Arc<Spec>> {
        let tree = view.pipeline_version.as_ref()?.tree;
        match self.inner().specs.held().get(&tree) {
            Some(Held::Read(spec)) => spec.clone().map(|spec| as_run(spec, view)),
            _ => None,
        }
    }

    /// The graph of the steps of `view`'s run, which [`crate::view::load_run`]
    /// has read. Empty when [`Self::planned_steps`] is.
    pub fn run_graph(&self, view: &RunView) -> crate::pipelines::PipelineGraph {
        self.run_spec(view)
            .map(|spec| crate::pipelines::graph(&spec))
            .unwrap_or_default()
    }
}

/// What `view`'s run ran of its pipeline, for the settings that it had.
fn as_run(spec: Arc<Spec>, view: &RunView) -> Arc<Spec> {
    let sources = view.sources.iter().map(|s| s.name.as_str()).collect();
    crate::settings::as_run(&spec, &view.chosen, &view.left_out, &sources).map_or(spec, Arc::new)
}

/// A snapshot's spec; `None` if it is not in the store, or this elrio cannot
/// read it. One that uses a name twice is still read, as it was when it ran:
/// only [`crate::pipelines::load_spec`] refuses that.
async fn read_spec(
    blobs: &dyn cas::BlobStore,
    tree: Digest,
) -> Result<Option<Arc<Spec>>, cas::CasError> {
    let missing = |e: &cas::CasError| matches!(e, cas::CasError::NotFound(_));
    let folder = match blobs.read_verified(&tree).await {
        Err(e) if missing(&e) => return Ok(None),
        read => read?,
    };
    let Ok(folder) = serde_json::from_slice::<core_types::manifest::Tree>(&folder) else {
        return Ok(None);
    };
    let Some(file) = folder.entries.iter().find(|e| e.name == PIPELINE_FILE) else {
        return Ok(None);
    };
    let bytes = match blobs.read_verified(&file.digest).await {
        Err(e) if missing(&e) => return Ok(None),
        read => read?,
    };
    Ok(serde_json::from_slice(&bytes).ok().map(Arc::new))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn step(for_each: serde_json::Value, inputs: serde_json::Value) -> serde_json::Value {
        let mut s = json!({
            "env": { "process": {} },
            "command": { "argv": ["toytool"] },
            "inputs": inputs,
            "outputs": { "out": { "path": "out.txt" } }
        });
        if !for_each.is_null() {
            s["for_each"] = for_each;
        }
        s
    }

    #[tokio::test]
    async fn a_stored_pipeline_that_names_something_twice_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let store = cas::LocalStore::open(dir.path().join("store")).unwrap();
        let folder = dir.path().join("pipeline");
        std::fs::create_dir(&folder).unwrap();
        let text = r#"{ "scheme": 1, "inputs": { "a": {}, "a": {} }, "steps": {} }"#;
        std::fs::write(folder.join(PIPELINE_FILE), text).unwrap();
        // It can't be started or added any more.
        assert!(crate::pipelines::load_spec(&folder.join(PIPELINE_FILE)).is_err());
        let tree = cas::tree::put_dir(&store, &folder).await.unwrap().digest;
        let spec = read_spec(&store, tree).await.unwrap().unwrap();
        assert_eq!(spec.inputs.len(), 1);
    }

    #[test]
    fn a_runs_steps_and_how_many_tasks_each_has_are_known_from_its_files() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "inputs": { "genome": {} },
            "tables": {
                "samples": { "key": "sample", "files": ["r1", "r2"] },
                "regions": { "key": "region", "files": ["bed"] }
            },
            "steps": {
                "all": step(json!(null), json!({ "q": { "from": "steps.quant[*].outputs.out", "stage_as": "q/{key}" } })),
                "quant": step(json!("samples"), json!({ "t": { "from": "steps.trim.outputs.out" } })),
                "trim": step(json!("samples"), json!({ "r1": { "from": "row.r1" } })),
                "tumours": step(json!({ "table": "samples", "where": { "status": "1" } }), json!({ "r1": { "from": "row.r1" } })),
                "both": step(json!(["samples", "regions"]), json!({ "bed": { "from": "row.bed" } }))
            }
        }))
        .unwrap();
        let sources = [
            "genome",
            "samples/a/r1/0",
            "samples/a/r1/1",
            "samples/a/r2/0",
            "samples/b/r1/0",
            "samples/c/r1/0",
            "regions/chr1/bed/0",
            "regions/chr2/bed/0",
        ];
        let got: Vec<_> = planned(&spec, sources.into_iter())
            .into_iter()
            .map(|p| (p.name, p.per_row, p.tasks))
            .collect();
        let s = |n: &str, per_row, tasks| (n.to_owned(), per_row, tasks);
        assert_eq!(
            got,
            [
                s("both", true, Some(6)),
                s("trim", true, Some(3)),
                // Only the samplesheet says which samples are tumours.
                s("tumours", true, None),
                s("quant", true, Some(3)),
                s("all", false, Some(1)),
            ]
        );
    }
    #[test]
    fn rows_that_may_have_no_file_are_not_counted() {
        let tasks = |optional: bool| {
            let spec: Spec = serde_json::from_value(json!({
                "scheme": 1,
                "tables": { "samples": { "key": "sample", "files": ["reads"] } },
                "steps": { "trim": step(json!("samples"), json!({ "r": { "from": "row.reads", "optional": optional } })) }
            }))
            .unwrap();
            planned(
                &spec,
                ["samples/a/reads/0", "samples/b/reads/0"].into_iter(),
            )[0]
            .tasks
        };
        assert_eq!(tasks(false), Some(2));
        // There may be a third, such as a sample that is still to come.
        assert_eq!(tasks(true), None);
    }
}
