//! Spec → Lockfile resolution (ARCHITECTURE.md §4.2).
//!
//! Resolution reads and pins every source file and table, then expands
//! `for_each` steps into one concrete step per table group. After this, the
//! plan contains only concrete steps with concrete values: `{key}` and
//! `{row.<column>}` are substituted, variants are chosen, and list inputs are
//! enumerated in key order.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use core_types::exec::{ImageResolveError, ImageResolver, RemoteSources};
use core_types::plan::{
    Cell, LOCKFILE_SCHEME, Later, Lockfile, PLAN_SCHEME, Plan, PlanRef, ResolvedEnv, ResolvedGate,
    ResolvedInput, ResolvedItem, ResolvedStep, ResolvedTable, SourcePin,
};
use core_types::spec::{
    CommandTemplate, DecisionGate, Derived, Determinism, InputRef, NormaliserId, OutputKind,
    OverRows, ParamValue, SPEC_SCHEME, Select, Spec, SpecEnv, SpecStep, StepInput, StepKind,
    TableRef, TableSpec,
};
use core_types::template::{self, TemplateError};
use core_types::{Digest, Key, Name, RelPath, SourceId, StepId};

use crate::dag;
use crate::values;

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("unsupported spec scheme {0}; this engine supports {SPEC_SCHEME}")]
    UnsupportedScheme(u32),
    #[error("input {input}: cannot read {path}: {source}")]
    Source {
        input: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "input {input}: {path} is not a regular file (directory sources are not supported yet)"
    )]
    SourceNotFile { input: String, path: PathBuf },
    #[error("table {table}: {message}")]
    Table { table: Name, message: String },
    /// The launch left something without a location, or named something
    /// the spec does not have (ARCHITECTURE.md §17).
    #[error("{}. The spec has {has}", problems.join("; "))]
    Launch { problems: Vec<String>, has: String },
    #[error("step {step}: input {input} refers to unknown {reference}")]
    UnknownReference {
        step: StepId,
        input: Name,
        reference: Box<InputRef>,
    },
    #[error("step {step}: {message}")]
    Invalid { step: StepId, message: String },
    #[error("steps form a cycle: {0:?}")]
    Cycle(Vec<StepId>),
    #[error("step {step}: paths {a:?} and {b:?} overlap")]
    Overlap {
        step: StepId,
        a: RelPath,
        b: RelPath,
    },
    #[error("step {step}: {source}")]
    Template {
        step: StepId,
        #[source]
        source: TemplateError,
    },
    #[error("step {step}: {message}")]
    Decision { step: StepId, message: String },
    #[error("step {step}: output {output} uses unknown normaliser {id:?}")]
    UnknownNormaliser {
        step: StepId,
        output: Name,
        id: String,
    },
    #[error("step {step}: must declare at least one output")]
    NoOutputs { step: StepId },
    #[error("step {step}: {source}")]
    Image {
        step: StepId,
        #[source]
        source: ImageResolveError,
    },
    #[error(transparent)]
    Canonical(#[from] core_types::canonical::CanonicalError),
}

#[derive(Debug, Clone, Copy)]
pub struct ResolveOptions<'a> {
    /// Directory that relative source and table paths are resolved against.
    pub spec_dir: &'a Path,
    pub images: &'a dyn ImageResolver,
    /// Normalisers this engine knows. Empty in Phase 1.
    pub normalisers: &'a [NormaliserId],
    /// Looks up `s3://` sources (metadata only).
    pub remote: &'a dyn RemoteSources,
}

/// Locations given when a run starts, which replace or supply the spec's
/// own (ARCHITECTURE.md §17).
#[derive(Debug, Clone, Default)]
pub struct Launch {
    pub inputs: BTreeMap<Name, String>,
    /// Samplesheet locations, by table name.
    pub tables: BTreeMap<Name, String>,
    /// The settings that someone chose; the others have their defaults.
    pub settings: BTreeMap<Name, ParamValue>,
    /// The folder relative launch locations are resolved against: where the
    /// launch was made, not the spec's folder.
    pub base: PathBuf,
    /// Takes files only from S3, and from the pipeline's own folder: set on
    /// a server with logins (ARCHITECTURE.md §19), whose disk is neither the
    /// launching person's to read nor the pipeline's author's.
    pub s3_only: bool,
    /// S3 folders whoever launches it may not read, which the caller's
    /// `RemoteSources` refuses (ARCHITECTURE.md §18).
    pub closed: Vec<String>,
}

/// Why a location is refused with [`Launch::s3_only`].
pub(crate) fn not_from_s3(location: &str) -> String {
    format!("{location}: only s3:// files can be used on this server, not files on its own disk")
}

/// Why a file a pipeline names is refused with [`Launch::s3_only`].
pub(crate) fn not_in_folder(location: &str) -> String {
    format!(
        "{location} is outside the pipeline's folder, and on this server a pipeline can use only the files in its own folder and s3:// files"
    )
}

/// Whether a path in a pipeline's folder leads out of it. The path alone
/// tells, because a catalogue version holds no links.
pub(crate) fn leads_outside(path: &Path) -> bool {
    use std::path::Component;
    let mut depth = 0_usize;
    for c in path.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// Which files a samplesheet's rows may name.
pub(crate) enum MayName {
    Any,
    /// `s3://` files, for a samplesheet given at launch or kept in S3.
    S3,
    /// Also those in the pipeline's folder, for its own samplesheet: this
    /// one's folder, relative to the pipeline's.
    Own(PathBuf),
}

impl MayName {
    /// For the samplesheet of `table`, read from `location`.
    pub(crate) fn of(launch: &Launch, table: &Name, location: &str) -> Self {
        if !launch.s3_only {
            Self::Any
        } else if launch.tables.contains_key(table) || location.starts_with("s3://") {
            Self::S3
        } else {
            let folder = Path::new(location).parent().unwrap_or(Path::new(""));
            Self::Own(folder.to_owned())
        }
    }

    /// Why a row may not name `file`; `in_s3` when relative names are looked
    /// up beside a samplesheet in S3.
    pub(crate) fn refuses(&self, file: &str, in_s3: bool) -> Option<String> {
        if file.starts_with("s3://") {
            return None;
        }
        match self {
            Self::Any => None,
            Self::S3 if in_s3 && !file.contains("://") && !Path::new(file).is_absolute() => None,
            Self::S3 => Some(not_from_s3(file)),
            Self::Own(folder) => leads_outside(&folder.join(file)).then(|| not_in_folder(file)),
        }
    }
}

/// The largest samplesheet read from S3.
pub const MAX_SAMPLESHEET_BYTES: u64 = 64 << 20;

/// Checks a launch against the spec before any file is looked at.
fn check_launch(spec: &Spec, launch: &Launch) -> Result<(), ResolveError> {
    let mut problems = Vec::new();
    for name in launch.inputs.keys() {
        if !spec.inputs.contains_key(name) {
            problems.push(format!("there is no input {name}"));
        }
    }
    for name in launch.tables.keys() {
        if !spec.tables.contains_key(name) {
            problems.push(format!("there is no samplesheet {name}"));
        }
    }
    for (name, input) in &spec.inputs {
        if input.path.is_none() && !launch.inputs.contains_key(name) {
            problems.push(format!("input {name} must be given"));
        }
    }
    for (name, table) in &spec.tables {
        if table.path.is_none() && !launch.tables.contains_key(name) {
            problems.push(format!("samplesheet {name} must be given"));
        }
    }
    if problems.is_empty() {
        return Ok(());
    }
    let describe = |name: &Name, path: &Option<String>| match path {
        Some(p) => format!("{name} (default {p})"),
        None => format!("{name} (must be given)"),
    };
    let inputs: Vec<String> = spec
        .inputs
        .iter()
        .map(|(n, i)| describe(n, &i.path))
        .collect();
    let tables: Vec<String> = spec
        .tables
        .iter()
        .map(|(n, t)| describe(n, &t.path))
        .collect();
    let list = |v: &[String]| {
        if v.is_empty() {
            "none".to_owned()
        } else {
            v.join(", ")
        }
    };
    Err(ResolveError::Launch {
        problems,
        has: format!("inputs: {}; samplesheets: {}", list(&inputs), list(&tables)),
    })
}

/// Where pinned sources are bound; not part of the plan hash.
struct Bindings<'a> {
    paths: &'a mut BTreeMap<SourceId, String>,
    versions: &'a mut BTreeMap<SourceId, String>,
    remote: &'a dyn RemoteSources,
}

impl Bindings<'_> {
    /// Pins a local path (relative to `base`) or an `s3://` URL.
    fn pin(
        &mut self,
        id: &SourceId,
        location: &str,
        base: &Path,
    ) -> Result<SourcePin, ResolveError> {
        if location.starts_with("s3://") {
            let obj = self
                .remote
                .head(location)
                .map_err(|message| ResolveError::Source {
                    input: id.to_string(),
                    path: PathBuf::from(location),
                    source: std::io::Error::other(message),
                })?;
            self.paths.insert(id.clone(), location.to_owned());
            if let Some(v) = obj.version {
                self.versions.insert(id.clone(), v);
            }
            return Ok(SourcePin::Remote {
                etag: obj.etag,
                size: obj.size,
            });
        }
        if location.contains("://") {
            return Err(ResolveError::Source {
                input: id.to_string(),
                path: PathBuf::from(location),
                source: std::io::Error::other(
                    "only local paths and s3:// URLs are supported; download it or copy it to S3",
                ),
            });
        }
        let (pin, abs) = pin_source(id.as_str(), &base.join(location))?;
        self.paths.insert(id.clone(), abs.display().to_string());
        Ok(pin)
    }
}

/// One column's value in a row, or in a task's rows.
#[derive(Debug, Clone)]
pub(crate) enum Value {
    Text(String),
    /// A samplesheet's pinned files, or files that the step which made the
    /// table made too.
    Files(Vec<PlanRef>),
}

pub(crate) type Row = BTreeMap<Name, Value>;

/// A row as the plan records it.
fn cells(row: &Row) -> BTreeMap<Name, Cell> {
    row.iter()
        .map(|(col, v)| {
            let cell = match v {
                Value::Text(v) => Cell::Value(v.clone()),
                Value::Files(files) => Cell::Files(
                    files
                        .iter()
                        .filter_map(|f| match f {
                            PlanRef::Source(id) => Some(id.clone()),
                            PlanRef::StepOutput { .. } => None,
                        })
                        .collect(),
                ),
            };
            (col.clone(), cell)
        })
        .collect()
}

/// A table as read: its rows by key, in the table's order within a key, and
/// every column it has, derived ones included.
#[derive(Debug, Clone)]
pub(crate) struct Sheet {
    pub(crate) key: Name,
    pub(crate) files: Vec<Name>,
    pub(crate) derived: BTreeMap<Name, Derived>,
    pub(crate) records: Vec<(Key, Row)>,
    pub(crate) columns: BTreeSet<Name>,
}

pub(crate) type Sheets = BTreeMap<TableRef, Sheet>;

impl Sheet {
    /// A samplesheet as a plan records it.
    pub(crate) fn planned(spec: &TableSpec, table: &ResolvedTable) -> Self {
        let row = |cells: &BTreeMap<Name, Cell>| -> Row {
            cells
                .iter()
                .filter(|(col, _)| !spec.columns.contains_key(*col))
                .map(|(col, cell)| {
                    let v = match cell {
                        Cell::Value(v) => Value::Text(v.clone()),
                        Cell::Files(f) => {
                            Value::Files(f.iter().cloned().map(PlanRef::Source).collect())
                        }
                    };
                    (col.clone(), v)
                })
                .collect()
        };
        // Where no key's rows disagree, one row for each key says the same
        // as all of them.
        let records: Vec<(Key, Row)> = if table.rows.is_empty() {
            table
                .groups
                .iter()
                .map(|(k, cells)| (k.clone(), row(cells)))
                .collect()
        } else {
            table
                .rows
                .iter()
                .filter_map(|cells| match cells.get(&table.key) {
                    Some(Cell::Value(k)) => Some((Key::part(k).ok()?, row(cells))),
                    _ => None,
                })
                .collect()
        };
        let mut columns: BTreeSet<Name> = spec.columns.keys().cloned().collect();
        columns.extend(records.iter().flat_map(|(_, r)| r.keys().cloned()));
        Self {
            key: spec.key.clone(),
            files: spec.files.clone(),
            derived: spec.columns.clone(),
            records,
            columns,
        }
    }
}

/// What one task of a `for_each` step sees of its rows.
#[derive(Debug, Clone, Default)]
pub(crate) struct TaskRow {
    /// Columns with one value across the task's rows, its files, and its
    /// derived columns.
    pub(crate) cells: Row,
    /// Columns whose value differs between the task's rows: the key that
    /// names those rows, and the values.
    pub(crate) varying: BTreeMap<Name, (Key, Vec<String>)>,
    /// The table each column comes from.
    pub(crate) origin: BTreeMap<Name, TableRef>,
}

/// One expansion of a spec step: the step itself, or one `for_each` task.
#[derive(Debug, Clone)]
pub(crate) struct Instance {
    pub(crate) id: StepId,
    pub(crate) base: Name,
    pub(crate) key: Option<Key>,
    pub(crate) row: Option<TaskRow>,
    /// The step after choosing a variant and substituting row values.
    pub(crate) step: SpecStep,
}

pub fn resolve(spec: &Spec, opts: ResolveOptions<'_>) -> Result<Lockfile, ResolveError> {
    resolve_launch(spec, opts, &Launch::default())
}

/// Resolves a spec with locations given at launch. The launch is checked
/// before any file or S3 object is looked at.
pub fn resolve_launch(
    spec: &Spec,
    opts: ResolveOptions<'_>,
    launch: &Launch,
) -> Result<Lockfile, ResolveError> {
    if spec.scheme != SPEC_SCHEME {
        return Err(ResolveError::UnsupportedScheme(spec.scheme));
    }
    let crate::settings::Applied {
        spec,
        settings,
        defaults,
        left_out,
    } = crate::settings::apply(
        spec,
        &launch.settings,
        |n| launch.inputs.contains_key(n),
        variant_used(spec, opts.spec_dir, opts.remote, launch),
    )
    .map_err(|problems| ResolveError::Launch {
        problems: problems.into_iter().map(|p| p.message).collect(),
        has: format!("settings: {}", crate::settings::names(spec)),
    })?;
    let spec = &spec;
    check_launch(spec, launch)?;
    if launch.s3_only
        && let Some((name, l)) = launch.inputs.iter().find(|(_, l)| !l.starts_with("s3://"))
    {
        return Err(ResolveError::Launch {
            problems: vec![format!("input {name}: {}", not_from_s3(l))],
            has: "inputs, which are s3:// addresses".to_owned(),
        });
    }
    // A launch location, relative to where the launch was made, else the
    // spec's own, relative to the spec. `check_launch` proved one exists.
    let locate = |given: Option<&String>, own: &Option<String>| -> (String, PathBuf) {
        match (given, own) {
            (Some(l), _) => (l.clone(), launch.base.clone()),
            (None, Some(p)) => (p.clone(), opts.spec_dir.to_owned()),
            (None, None) => (String::new(), opts.spec_dir.to_owned()),
        }
    };

    let mut sources = BTreeMap::new();
    let mut paths = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut bindings = Bindings {
        paths: &mut paths,
        versions: &mut versions,
        remote: opts.remote,
    };
    for (name, input) in &spec.inputs {
        let id = SourceId::from(name.clone());
        let (location, base) = locate(launch.inputs.get(name), &input.path);
        let pin = bindings.pin(&id, &location, &base)?;
        sources.insert(id, pin);
    }

    let mut tables = BTreeMap::new();
    let mut sheets = Sheets::new();
    let mut samplesheets = BTreeMap::new();
    for (name, table) in &spec.tables {
        let (location, base) = locate(launch.tables.get(name), &table.path);
        let may_name = MayName::of(launch, name, &location);
        let whole = SourceId::table(name);
        let taken = takes(spec, &InputRef::Table(name.clone()));
        let before = match taken {
            true => Some(bindings.pin(&whole, &location, &base)?),
            false => None,
        };
        let (resolved, sheet, read_from) = read_table(
            name,
            table,
            &location,
            &base,
            &may_name,
            opts.remote,
            &mut |id, location, base| {
                let pin = bindings.pin(id, location, base)?;
                sources.insert(id.clone(), pin);
                Ok(())
            },
        )?;
        // A step that takes the table must get the rows the steps were
        // planned from, so the file has to be the same after it was read.
        if let Some(pin) = before {
            if bindings.pin(&whole, &location, &base)? != pin {
                return Err(ResolveError::Table {
                    table: name.clone(),
                    message: format!("{location} changed while elrio was reading it; try again"),
                });
            }
            sources.insert(whole, pin);
        }
        for (input, own) in &spec.inputs {
            let replaced = launch.tables.contains_key(name) != launch.inputs.contains_key(input);
            if !replaced
                || !same_file(&table.path, &own.path, opts.spec_dir)
                || !takes(spec, &InputRef::Source(input.clone()))
            {
                continue;
            }
            // Pinned apart from the plan, only to compare.
            let pin = Bindings {
                paths: &mut BTreeMap::new(),
                versions: &mut BTreeMap::new(),
                remote: opts.remote,
            }
            .pin(&SourceId::table(name), &location, &base)?;
            if sources.get(&SourceId::from(input.clone())) != Some(&pin) {
                return Err(ResolveError::Table {
                    table: name.clone(),
                    message: format!(
                        "the pipeline's input {input} is the same file as this samplesheet, and \
                         only one of the two was replaced, so steps could read two different \
                         samplesheets. In pipeline.json, write tables.{name} instead of \
                         inputs.{input}, or give a file for both when you start the run"
                    ),
                });
            }
        }
        tables.insert(name.clone(), resolved);
        sheets.insert(TableRef::Sheet(name.clone()), sheet);
        samplesheets.insert(name.clone(), read_from);
    }

    // Steps that wait for a table made while running are checked now, and
    // planned from its rows then (ARCHITECTURE.md §4.5).
    let waiting = crate::made::waiting(spec);
    // Pass 1: expand every other step into instances.
    let mut instances = crate::made::check(spec, &waiting, &sheets, opts.normalisers)?;
    instances.retain(|i| !waiting.contains_key(&i.base));

    // Pass 2: resolve each instance.
    let mut steps = resolve_instances(spec, &instances, &instances, opts.normalisers)?;
    let mut later_env = BTreeMap::new();
    let mut resources = BTreeMap::new();
    let mut image_refs = BTreeMap::new();
    // image reference -> (environment, where to pull it from)
    let mut pinned_images: BTreeMap<String, (ResolvedEnv, String)> = BTreeMap::new();
    let later = waiting
        .keys()
        .map(|name| (StepId::from(name.clone()), &spec.steps[name]));
    for (id, step) in instances
        .iter()
        .map(|i| (i.id.clone(), &i.step))
        .chain(later)
    {
        // A pixi folder is built into an image named by its recipe; after
        // that, it is pinned like any image.
        let image = match &step.env {
            SpecEnv::Process {} => None,
            SpecEnv::Container { image } => Some((image.clone(), None)),
            SpecEnv::Pixi(folder) => {
                let recipe = crate::pixi::recipe(opts.spec_dir, folder).map_err(|message| {
                    ResolveError::Invalid {
                        step: id.clone(),
                        message,
                    }
                })?;
                Some((recipe.tag.clone(), Some(recipe)))
            }
        };
        let env = match image {
            None => ResolvedEnv::Process {},
            Some((image, recipe)) => {
                if !pinned_images.contains_key(&image) {
                    let pinned = match &recipe {
                        Some(recipe) => opts.images.build(recipe),
                        None => opts.images.resolve(&image),
                    }
                    .map_err(|source| ResolveError::Image {
                        step: id.clone(),
                        source,
                    })?;
                    let pull = pinned.pull_ref.unwrap_or_else(|| image.clone());
                    let env = ResolvedEnv::Container {
                        image_digest: pinned.digest,
                        platform: pinned.platform,
                    };
                    pinned_images.insert(image.clone(), (env, pull));
                }
                let (env, pull) = pinned_images[&image].clone();
                image_refs.insert(id.clone(), pull);
                env
            }
        };
        resources.insert(id.clone(), step.resources.clone());
        match steps.get_mut(&id) {
            Some(step) => step.env = env,
            None => {
                later_env.extend(id.base().parse::<Name>().map(|name| (name, env)));
            }
        }
    }

    dag::topo_order(&steps).map_err(ResolveError::Cycle)?;

    let plan = Plan {
        scheme: PLAN_SCHEME,
        sources,
        tables,
        steps,
        settings,
        later: crate::made::makes_tables(spec).then(|| {
            Box::new(Later {
                spec: crate::made::unlocated(spec),
                env: later_env,
            })
        }),
    };
    Ok(Lockfile {
        scheme: LOCKFILE_SCHEME,
        plan_hash: plan.hash()?,
        plan,
        bindings: paths,
        versions,
        resources,
        image_refs,
        pipeline: spec.pipeline.clone(),
        samplesheets,
        pipeline_version: None,
        defaults,
        left_out,
        results: marked_results(spec),
    })
}

/// The outputs that the pipeline marks as results, by step.
fn marked_results(spec: &Spec) -> BTreeMap<Name, BTreeSet<Name>> {
    let marked = spec.steps.iter().map(|(name, step)| {
        let outputs = step.outputs.iter().filter(|(_, o)| o.result);
        (name.clone(), outputs.map(|(o, _)| o.clone()).collect())
    });
    marked
        .filter(|(_, outputs): &(_, BTreeSet<_>)| !outputs.is_empty())
        .collect()
}

/// A step's tasks over `sheets`: one, or one for each key of its `for_each`.
pub(crate) fn expand_step(
    name: &Name,
    step: &SpecStep,
    sheets: &Sheets,
) -> Result<Vec<Instance>, ResolveError> {
    let Some(for_each) = &step.for_each else {
        let id = StepId::from(name.clone());
        let step = expand(&id, step, None, None)?;
        return Ok(vec![Instance {
            id,
            base: name.clone(),
            key: None,
            row: None,
            step,
        }]);
    };
    let invalid = |message: String| ResolveError::Invalid {
        step: StepId::from(name.clone()),
        message,
    };
    let mut out = Vec::new();
    for (key, row) in tasks(&for_each.levels(), sheets).map_err(invalid)? {
        let id = StepId::new(name, Some(&key));
        let step = expand(&id, step, Some(&key), Some(&row))?;
        out.push(Instance {
            id,
            base: name.clone(),
            key: Some(key),
            row: Some(row),
            step,
        });
    }
    Ok(out)
}

/// Resolves the tasks `wanted`, whose inputs may come from any of `all`.
/// Their environments are still to be filled in.
pub(crate) fn resolve_instances(
    spec: &Spec,
    wanted: &[Instance],
    all: &[Instance],
    normalisers: &[NormaliserId],
) -> Result<BTreeMap<StepId, ResolvedStep>, ResolveError> {
    let by_id: BTreeMap<&StepId, &Instance> = all.iter().map(|i| (&i.id, i)).collect();
    wanted
        .iter()
        .map(|i| {
            let step = resolve_instance(spec, i, all, &by_id, normalisers)?;
            Ok((i.id.clone(), step))
        })
        .collect()
}

/// For [`crate::settings::apply`]: which of a step's variants that lack a file
/// a sample uses, read from the samplesheets without looking at the files they
/// name. What can't be read is left for the plan to refuse.
pub(crate) fn variant_used<'a>(
    spec: &'a Spec,
    spec_dir: &'a Path,
    remote: &'a dyn RemoteSources,
    launch: &'a Launch,
) -> impl Fn(&Name, &BTreeSet<&str>) -> Option<String> + 'a {
    move |name, lacking| {
        let step = spec.steps.get(name)?;
        let for_each = step.for_each.as_ref()?;
        // Its rows are not known before the run, so any variant may come.
        if !for_each.made().is_empty() {
            return lacking.first().map(|case| (*case).to_owned());
        }
        let by = step.variants.as_ref()?.by.strip_prefix("row.")?;
        let levels = for_each.levels();
        let mut sheets = Sheets::new();
        for (table, declared) in &spec.tables {
            let id = TableRef::Sheet(table.clone());
            if !levels.iter().any(|l| l.table == id) {
                continue;
            }
            let (location, base) = match (launch.tables.get(table), &declared.path) {
                (Some(l), _) => (l, launch.base.as_path()),
                (None, Some(l)) => (l, spec_dir),
                (None, None) => return None,
            };
            let may_name = MayName::of(launch, table, location);
            let pin = &mut |_: &SourceId, _: &str, _: &Path| Ok(());
            let read = read_table(table, declared, location, base, &may_name, remote, pin);
            sheets.insert(id, read.ok()?.1);
        }
        let tasks = tasks(&levels, &sheets).ok()?;
        let mut values = tasks
            .iter()
            .filter_map(|(_, r)| row_value(Some(r), by).ok());
        values.find(|v| lacking.contains(v.as_str()))
    }
}

/// Whether two of a spec's own locations are one file.
fn same_file(a: &Option<String>, b: &Option<String>, spec_dir: &Path) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    let real = |l: &String| std::fs::canonicalize(spec_dir.join(l)).ok();
    a == b || real(a).is_some_and(|a| Some(a) == real(b))
}

/// Whether some step has an input from `from`. A table's file is one of the
/// plan's sources only then, so other plans keep their hash.
fn takes(spec: &Spec, from: &InputRef) -> bool {
    spec.steps.values().any(|step| {
        let cases = step.variants.iter().flat_map(|v| v.cases.values());
        step.inputs
            .values()
            .chain(cases.flat_map(|c| c.inputs.values()))
            .any(|i| i.from == *from)
    })
}

fn pin_source(id: &str, path: &Path) -> Result<(SourcePin, PathBuf), ResolveError> {
    let io = |source| ResolveError::Source {
        input: id.to_owned(),
        path: path.to_owned(),
        source,
    };
    let abs = std::fs::canonicalize(path).map_err(io)?;
    let meta = std::fs::metadata(&abs).map_err(io)?;
    if !meta.is_file() {
        return Err(ResolveError::SourceNotFile {
            input: id.to_owned(),
            path: abs,
        });
    }
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(File::open(&abs).map_err(io)?)
        .map_err(io)?;
    Ok((
        SourcePin::Content {
            digest: Digest::from(hasher.finalize()),
            size: meta.len(),
        },
        abs,
    ))
}

/// A reader of a CSV table's rows, and the names of its columns as written.
pub(crate) fn csv_table(
    bytes: &[u8],
) -> Result<(csv::Reader<&[u8]>, csv::StringRecord), csv::Error> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let headers = reader.headers()?.clone();
    Ok((reader, headers))
}

/// A samplesheet's columns. Steps may read each, so each needs a good name.
fn sheet_columns(headers: &csv::StringRecord) -> Result<Vec<Name>, String> {
    headers
        .iter()
        .map(|h| {
            h.parse()
                .map_err(|_| format!("column {h:?} is not an identifier"))
        })
        .collect()
}

/// Where a samplesheet's relative file paths are found.
enum SheetDir {
    Local(PathBuf),
    /// An `s3://bucket/prefix/` URL, ending in `/`.
    S3(String),
}

/// Reads a samplesheet from a local path (relative to `base`) or an `s3://`
/// URL, and returns it with where it was read from.
fn read_table(
    name: &Name,
    spec: &TableSpec,
    location: &str,
    base: &Path,
    may_name: &MayName,
    remote: &dyn RemoteSources,
    pin: &mut dyn FnMut(&SourceId, &str, &Path) -> Result<(), ResolveError>,
) -> Result<(ResolvedTable, Sheet, String), ResolveError> {
    let err = |message: String| ResolveError::Table {
        table: name.clone(),
        message,
    };
    let (bytes, dir, read_from) = if location.starts_with("s3://") {
        let bytes = remote
            .get(location, MAX_SAMPLESHEET_BYTES)
            .map_err(|m| err(format!("cannot read {location}: {m}")))?;
        let cut = location.rfind('/').map_or(location.len(), |i| i + 1);
        (
            bytes,
            SheetDir::S3(location[..cut].to_owned()),
            location.to_owned(),
        )
    } else if location.contains("://") {
        return Err(err(format!(
            "cannot read {location}: only local paths and s3:// URLs are supported"
        )));
    } else {
        let path = base.join(location);
        let read = || -> std::io::Result<(Vec<u8>, PathBuf)> {
            let abs = std::fs::canonicalize(&path)?;
            Ok((std::fs::read(&abs)?, abs))
        };
        let (bytes, abs) =
            read().map_err(|e| err(format!("cannot read {}: {e}", path.display())))?;
        let dir = abs.parent().unwrap_or(base).to_owned();
        (bytes, SheetDir::Local(dir), abs.display().to_string())
    };
    let (mut reader, headers) = csv_table(&bytes).map_err(|e| err(e.to_string()))?;
    let headers = sheet_columns(&headers).map_err(err)?;
    let key_idx = headers
        .iter()
        .position(|h| *h == spec.key)
        .ok_or_else(|| err(format!("no key column {}", spec.key)))?;
    for f in &spec.files {
        if !headers.contains(f) {
            return Err(err(format!("no file column {f}")));
        }
    }
    if let Some(m) = crate::sheets::accepts_problem(spec) {
        return Err(err(m));
    }
    if let Some(col) = spec.accepts.keys().find(|c| !headers.contains(c)) {
        return Err(err(format!("no column {col}")));
    }

    let mut grouped: BTreeMap<Key, Vec<csv::StringRecord>> = BTreeMap::new();
    for record in reader.records() {
        let record = record.map_err(|e| err(e.to_string()))?;
        let raw = record.get(key_idx).unwrap_or_default();
        let key = Key::part(raw).map_err(|e| err(format!("bad key {raw:?}: {e}")))?;
        let line = record.position().map_or(0, csv::Position::line);
        for (idx, col) in headers.iter().enumerate() {
            let value = record.get(idx).unwrap_or_default();
            if let Some(m) = crate::sheets::not_accepted(spec, raw, col, value, line) {
                return Err(err(m));
            }
        }
        grouped.entry(key).or_default().push(record);
    }
    if grouped.is_empty() {
        return Err(err("has no rows".into()));
    }

    // Each row as read, its files pinned, numbered within its key as before.
    let mut records: Vec<(Key, Row)> = Vec::new();
    for (key, group) in grouped {
        let mut counts: BTreeMap<&Name, usize> = BTreeMap::new();
        for record in group {
            let mut row: Row = BTreeMap::new();
            for (idx, col) in headers.iter().enumerate() {
                let v = record.get(idx).unwrap_or_default();
                if !spec.files.contains(col) {
                    row.insert(col.clone(), Value::Text(v.to_owned()));
                    continue;
                }
                let mut files = Vec::new();
                if !v.is_empty() {
                    if v.contains("://") && !v.starts_with("s3://") {
                        return Err(err(format!(
                            "{key}.{col}: only local paths and s3:// URLs are supported; download {v:?} first"
                        )));
                    }
                    if let Some(why) = may_name.refuses(v, matches!(dir, SheetDir::S3(_))) {
                        return Err(err(format!("{key}.{col}: {why}")));
                    }
                    let n = counts.entry(col).or_default();
                    let id = SourceId::table_file(name, &key, col, *n);
                    *n += 1;
                    match &dir {
                        SheetDir::S3(prefix)
                            if !v.starts_with("s3://") && !Path::new(v).is_absolute() =>
                        {
                            let rel = v.strip_prefix("./").unwrap_or(v);
                            pin(&id, &format!("{prefix}{rel}"), base)?
                        }
                        SheetDir::S3(_) => pin(&id, v, base)?,
                        SheetDir::Local(d) => pin(&id, v, d)?,
                    }
                    files.push(PlanRef::Source(id));
                }
                row.insert(col.clone(), Value::Files(files));
            }
            records.push((key.clone(), row));
        }
    }
    let mut columns: BTreeSet<Name> = headers.iter().cloned().collect();
    for col in spec.columns.keys() {
        if !columns.insert(col.clone()) {
            return Err(err(format!("derived column {col} shadows a CSV column")));
        }
    }

    let sheet = Sheet {
        key: spec.key.clone(),
        files: spec.files.clone(),
        derived: spec.columns.clone(),
        records,
        columns,
    };
    let records = &sheet.records;
    let table = TableRef::Sheet(name.clone());
    let mut groups = BTreeMap::new();
    let mut disagree = false;
    let mut start = 0;
    while start < records.len() {
        let key = &records[start].0;
        let end = start
            + records[start..]
                .iter()
                .take_while(|(k, _)| k == key)
                .count();
        let rows: Vec<&Row> = records[start..end].iter().map(|(_, r)| r).collect();
        let row =
            group_row(&table, &sheet, key, &rows).map_err(|m| err(format!("group {key}, {m}")))?;
        disagree |= !row.varying.is_empty();
        groups.insert(key.clone(), cells(&row.cells));
        start = end;
    }
    let rows = if disagree {
        records.iter().map(|(_, r)| cells(r)).collect()
    } else {
        Vec::new()
    };
    Ok((
        ResolvedTable {
            key: spec.key.clone(),
            groups,
            rows,
        },
        sheet,
        read_from,
    ))
}

/// What a task over `rows` (named by `key` in messages) sees: the columns
/// with one value across them, every row's files, and derived columns. A
/// derived column that reads a column which differs is left out too.
fn group_row(table: &TableRef, sheet: &Sheet, key: &Key, rows: &[&Row]) -> Result<TaskRow, String> {
    let mut out = TaskRow::default();
    let Some(first) = rows.first() else {
        return Ok(out);
    };
    for col in first.keys() {
        let cells: Vec<&Value> = rows.iter().filter_map(|r| r.get(col)).collect();
        out.origin.insert(col.clone(), table.clone());
        if sheet.files.contains(col) {
            let files = cells
                .iter()
                .flat_map(|c| match c {
                    Value::Files(f) => f.clone(),
                    Value::Text(_) => Vec::new(),
                })
                .collect();
            out.cells.insert(col.clone(), Value::Files(files));
            continue;
        }
        let mut values: Vec<String> = Vec::new();
        for c in cells {
            if let Value::Text(v) = c
                && !values.contains(v)
            {
                values.push(v.clone());
            }
        }
        match values.as_slice() {
            [one] => {
                out.cells.insert(col.clone(), Value::Text(one.clone()));
            }
            _ => {
                out.varying.insert(col.clone(), (key.clone(), values));
            }
        }
    }
    for (col, derived) in &sheet.derived {
        out.origin.insert(col.clone(), table.clone());
        let reads: Vec<&Name> = match derived {
            Derived::IfPresent { column, .. } | Derived::Count { column } => vec![column],
            Derived::Lookup { columns, .. } => columns.iter().collect(),
        };
        if let Some(c) = reads.iter().find(|c| out.varying.contains_key(**c)) {
            let (k, values) = out.varying[*c].clone();
            out.varying.insert(col.clone(), (k, values));
            continue;
        }
        let value = derive(derived, &out.cells).map_err(|m| format!("column {col}: {m}"))?;
        out.cells.insert(col.clone(), Value::Text(value));
    }
    Ok(out)
}

/// The tasks of a step that runs over `levels`: one per distinct value of
/// each level's `per` columns among the rows its `where` keeps, or one per
/// combination when there are several levels.
pub(crate) fn tasks(levels: &[OverRows], sheets: &Sheets) -> Result<Vec<(Key, TaskRow)>, String> {
    let mut combined: Vec<(Vec<Key>, TaskRow)> = vec![(Vec::new(), TaskRow::default())];
    let mut seen: Vec<&TableRef> = Vec::new();
    for level in levels {
        let sheet = sheets
            .get(&level.table)
            .ok_or_else(|| format!("for_each refers to unknown table {}", level.table))?;
        for earlier in &seen {
            let other = &sheets[*earlier];
            if let Some(col) = sheet.columns.intersection(&other.columns).next() {
                return Err(format!(
                    "{col} is a column of both {earlier} and {}; rename one to combine them",
                    level.table
                ));
            }
        }
        seen.push(&level.table);
        let mine = level_tasks(level, sheet)?;
        let mut next = Vec::new();
        for (keys, row) in &combined {
            for (key, more) in &mine {
                let mut row = row.clone();
                row.cells.extend(more.cells.clone());
                row.varying.extend(more.varying.clone());
                row.origin.extend(more.origin.clone());
                let mut keys = keys.clone();
                keys.push(key.clone());
                next.push((keys, row));
            }
        }
        combined = next;
    }
    let mut out = combined
        .into_iter()
        .map(|(keys, row)| {
            Key::join(&keys)
                .map(|k| (k, row))
                .map_err(|e| format!("task name {:?}: {e}", keys))
        })
        .collect::<Result<Vec<_>, _>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// One level's tasks, by key.
pub(crate) fn level_tasks(level: &OverRows, sheet: &Sheet) -> Result<Vec<(Key, TaskRow)>, String> {
    let table = &level.table;
    let per: Vec<Name> = if level.per.is_empty() {
        vec![sheet.key.clone()]
    } else {
        level.per.clone()
    };
    for col in &per {
        if sheet.files.contains(col) || sheet.derived.contains_key(col) {
            return Err(format!(
                "per: {col} must be a column of {table}'s samplesheet that is not a file"
            ));
        }
        if !sheet.columns.contains(col) {
            return Err(format!("per: {table} has no column {col}"));
        }
    }
    for col in level.only.keys() {
        if !sheet.columns.contains(col) {
            return Err(format!("where: {table} has no column {col}"));
        }
    }
    let mut grouped: BTreeMap<Key, Vec<&Row>> = BTreeMap::new();
    for (_, row) in &sheet.records {
        let parts = per
            .iter()
            .map(|col| match row.get(col) {
                Some(Value::Text(v)) => Key::part(v)
                    .map_err(|e| format!("value {v:?} of column {col} cannot name a task: {e}")),
                _ => Err(format!("per: {table} has no column {col}")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let key = Key::join(&parts).map_err(|e| format!("task name {parts:?}: {e}"))?;
        grouped.entry(key).or_default().push(row);
    }
    let mut out = Vec::new();
    for (key, rows) in grouped {
        let row =
            group_row(table, sheet, &key, &rows).map_err(|m| format!("{table} {key}, {m}"))?;
        let mut keep = true;
        for (col, want) in &level.only {
            keep &= value_of(&row, col)? == *want;
        }
        if keep {
            out.push((key, row));
        }
    }
    Ok(out)
}

/// A column's one value for a task.
fn value_of(row: &TaskRow, col: &Name) -> Result<String, String> {
    match (row.cells.get(col), row.varying.get(col)) {
        (Some(Value::Text(v)), _) => Ok(v.clone()),
        (Some(Value::Files(_)), _) => {
            Err(format!("row.{col} is a file column; use it as an input"))
        }
        (None, Some((key, values))) => Err(format!(
            "column {col} differs between the rows of {key} ({}), so a task for all of {key} cannot read it",
            values
                .iter()
                .map(|v| format!("{v:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (None, None) => Err(format!("unknown column row.{col}")),
    }
}

fn derive(d: &Derived, row: &Row) -> Result<String, String> {
    let cell = |c: &Name| row.get(c).ok_or_else(|| format!("unknown column {c}"));
    let present = |c: &Name| -> Result<bool, String> {
        Ok(match cell(c)? {
            Value::Text(v) => !v.is_empty(),
            Value::Files(f) => !f.is_empty(),
        })
    };
    match d {
        Derived::IfPresent {
            column,
            then,
            otherwise,
        } => Ok(if present(column)? {
            then.clone()
        } else {
            otherwise.clone()
        }),
        Derived::Count { column } => match cell(column)? {
            Value::Files(f) => Ok(f.len().to_string()),
            Value::Text(_) => Err(format!("count needs a file column, {column} is not one")),
        },
        Derived::Lookup { columns, map } => {
            let parts = columns
                .iter()
                .map(|c| match cell(c)? {
                    Value::Text(v) => Ok(v.clone()),
                    Value::Files(_) => Err(format!("lookup cannot use file column {c}")),
                })
                .collect::<Result<Vec<_>, String>>()?;
            let joined = parts.join("|");
            map.get(&joined)
                .cloned()
                .ok_or_else(|| format!("no lookup entry for {joined:?}"))
        }
    }
}

/// Applies the chosen variant and substitutes `{key}` / `{row.<column>}`.
pub(crate) fn expand(
    id: &StepId,
    step: &SpecStep,
    key: Option<&Key>,
    row: Option<&TaskRow>,
) -> Result<SpecStep, ResolveError> {
    let invalid = |message: String| ResolveError::Invalid {
        step: id.clone(),
        message,
    };
    let mut out = step.clone();
    if let Some(variants) = &step.variants {
        // One that goes by a setting was chosen before (`crate::settings`).
        let col = variants.by.strip_prefix("row.").ok_or_else(|| {
            invalid(format!(
                "variants.by must be `row.<column>`, got {:?}",
                variants.by
            ))
        })?;
        let value = row_value(row, col).map_err(invalid)?;
        let case = variants.cases.get(&value).ok_or_else(|| {
            let known: Vec<&String> = variants.cases.keys().collect();
            invalid(format!(
                "no variant for {} = {value:?} (cases: {known:?})",
                variants.by
            ))
        })?;
        if let Some(cmd) = &case.command {
            out.command = Some(cmd.clone());
        }
        out.inputs.extend(case.inputs.clone());
        out.outputs.extend(case.outputs.clone());
        out.params.extend(case.params.clone());
        out.variants = None;
    }

    let mut command = out
        .command
        .take()
        .ok_or_else(|| invalid("has no command (and no variant supplied one)".into()))?;
    let script = matches!(command, CommandTemplate::Script(_));
    let sub = |s: &str| {
        let text = substitute(s, key, row).map_err(invalid)?;
        if text != s {
            values::no_code(script, &text).map_err(invalid)?;
        }
        Ok::<_, ResolveError>(text)
    };
    let taken = out.params.keys().cloned().collect();
    let value = |inner: &str| values::in_row(inner, key, |col| row_value(row, col));
    let lifted = values::lift(&mut command, &taken, value).map_err(invalid)?;
    for (_, text) in lifted.values() {
        values::no_code(script, text).map_err(invalid)?;
    }
    let mut chosen: BTreeSet<Name> = lifted.keys().cloned().collect();
    for (name, v) in &mut out.params {
        match v {
            ParamValue::Str(s) => {
                if values::starts_with_value(s) {
                    chosen.insert(name.clone());
                }
                *s = sub(s)?;
            }
            ParamValue::List(items) => {
                for item in items {
                    let outside = values::starts_with_value(item);
                    *item = sub(item)?;
                    if outside && values::is_option(item) {
                        return Err(invalid(values::option_message(item)));
                    }
                }
            }
            ParamValue::Bool(_) | ParamValue::Int(_) => {}
        }
    }
    let lifted = lifted.into_iter();
    out.params
        .extend(lifted.map(|(n, (_, v))| (n, ParamValue::Str(v))));
    values::no_option(&command, &out.params, &chosen).map_err(invalid)?;
    out.command = Some(command);
    for o in out.outputs.values_mut() {
        let path = sub(o.path.as_str())?;
        o.path = path
            .parse()
            .map_err(|e| invalid(format!("output path {path:?}: {e}")))?;
    }
    for i in out.inputs.values_mut() {
        if let Some(s) = &i.stage_as {
            // `{i}` and `{key}` in list stage_as are per item; resolved later.
            i.stage_as = Some(substitute_keep_items(s, key, row).map_err(invalid)?);
        }
    }
    Ok(out)
}

fn row_value(row: Option<&TaskRow>, col: &str) -> Result<String, String> {
    let row = row.ok_or("uses row values but has no for_each")?;
    let col: Name = col
        .parse()
        .map_err(|_| format!("bad column name {col:?}"))?;
    value_of(row, &col)
}

/// Replaces `{key}` and `{row.<column>}` in a param or a path, and keeps
/// other text in braces.
fn substitute(s: &str, key: Option<&Key>, row: Option<&TaskRow>) -> Result<String, String> {
    replace(s, false, |inner| {
        values::in_row(inner, key, |col| row_value(row, col))
    })
}

/// Replaces each `{name}` in `s` that `value` has something for, and keeps
/// the others. In a command, `{{` is a brace.
pub(crate) fn replace(
    s: &str,
    command: bool,
    mut value: impl FnMut(&str) -> Result<Option<String>, String>,
) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if command && after.starts_with("{{") {
            out.push_str("{{");
            rest = &after[2..];
            continue;
        }
        let Some(end) = after.find('}') else {
            out.push_str(after);
            return Ok(out);
        };
        match value(&after[1..end])? {
            Some(v) => out.push_str(&v),
            None => out.push_str(&after[..=end]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Like [`substitute`], but leaves `{i}` and `{key}` for per-item expansion.
fn substitute_keep_items(
    s: &str,
    key: Option<&Key>,
    row: Option<&TaskRow>,
) -> Result<String, String> {
    let protected = s
        .replace("{i}", "\u{0}i\u{0}")
        .replace("{key}", "\u{0}key\u{0}");
    let done = substitute(&protected, key, row)?;
    Ok(done
        .replace("\u{0}i\u{0}", "{i}")
        .replace("\u{0}key\u{0}", "{key}"))
}

fn resolve_instance(
    spec: &Spec,
    inst: &Instance,
    instances: &[Instance],
    by_id: &BTreeMap<&StepId, &Instance>,
    normalisers: &[NormaliserId],
) -> Result<ResolvedStep, ResolveError> {
    let id = &inst.id;
    let step = &inst.step;
    if step.outputs.is_empty() {
        return Err(ResolveError::NoOutputs { step: id.clone() });
    }

    let mut inputs = BTreeMap::new();
    for (name, input) in &step.inputs {
        if let Some(input) = resolve_input(spec, inst, instances, by_id, name, input)? {
            inputs.insert(name.clone(), input);
        }
    }

    let command = check_shape(id, step, normalisers, |n| inputs.contains_key(n))?;
    check_overlaps(
        id,
        inputs
            .values()
            .flat_map(|i| i.items.iter().map(|it| &it.stage_as)),
    )?;

    let when = match step.gate() {
        None => None,
        Some(gate) => Some(ResolvedGate {
            decision: deciding_task(spec, inst, instances, &gate)?,
            equals: gate.equals.clone(),
        }),
    };

    Ok(ResolvedStep {
        kind: step.kind,
        env: ResolvedEnv::Process {},
        command,
        inputs,
        params: step.params.clone(),
        // Which outputs are tables or results is elrio's to know, not the
        // task's, so it stays out of the task's identity.
        outputs: step
            .outputs
            .iter()
            .map(|(name, o)| {
                let o = core_types::spec::OutputDecl {
                    table: None,
                    result: false,
                    ..o.clone()
                };
                (name.clone(), o)
            })
            .collect(),
        when,
    })
}

/// What an input of `inst` takes, and where it is staged. `None` if it is
/// optional and there is nothing for it.
pub(crate) fn resolve_input(
    spec: &Spec,
    inst: &Instance,
    instances: &[Instance],
    by_id: &BTreeMap<&StepId, &Instance>,
    name: &Name,
    input: &StepInput,
) -> Result<Option<ResolvedInput>, ResolveError> {
    let found = input_items(spec, inst, instances, by_id, name, input)?;
    found
        .map(|(items, list)| stage(inst, name, input, items, list))
        .transpose()
}

/// What an input takes, each with its key for `{key}` in `stage_as`, and
/// whether they are a list.
type Items = (Vec<(PlanRef, Option<String>)>, bool);

fn input_items(
    spec: &Spec,
    inst: &Instance,
    instances: &[Instance],
    by_id: &BTreeMap<&StepId, &Instance>,
    name: &Name,
    input: &StepInput,
) -> Result<Option<Items>, ResolveError> {
    let id = &inst.id;
    let invalid = |message: String| ResolveError::Invalid {
        step: id.clone(),
        message,
    };
    let unknown = || ResolveError::UnknownReference {
        step: id.clone(),
        input: name.clone(),
        reference: Box::new(input.from.clone()),
    };
    let found = match &input.from {
        InputRef::Source(s) => {
            if !spec.inputs.contains_key(s) {
                return Err(unknown());
            }
            (vec![(PlanRef::Source(s.clone().into()), None)], false)
        }
        InputRef::Table(t) => {
            if !spec.tables.contains_key(t) {
                return Err(unknown());
            }
            if !input.matching.is_empty() || !input.only.is_empty() {
                return Err(invalid(format!(
                    "input {name}: tables.{t} gives the whole table; drop match and where"
                )));
            }
            (vec![(PlanRef::Source(SourceId::table(t)), None)], false)
        }
        InputRef::Row(col) => {
            let row = inst.row.as_ref().map(|r| &r.cells).ok_or_else(|| {
                invalid(format!(
                    "input {name} uses row.{col} but the step has no for_each"
                ))
            })?;
            match row.get(col) {
                Some(Value::Files(files)) => {
                    if files.is_empty() {
                        if input.optional {
                            return Ok(None);
                        }
                        return Err(invalid(format!(
                            "input {name}: row.{col} names no files for this group (mark it optional?)"
                        )));
                    }
                    (files.iter().map(|f| (f.clone(), None)).collect(), true)
                }
                Some(Value::Text(_)) => {
                    return Err(invalid(format!(
                        "input {name}: row.{col} is not a file column"
                    )));
                }
                None => return Err(unknown()),
            }
        }
        InputRef::StepOutput {
            step: target,
            select,
            output,
            path,
        } => {
            let target_spec = spec.steps.get(target).ok_or_else(unknown)?;
            if *target == inst.base {
                return Err(unknown());
            }
            let targets = select_tasks(spec, inst, instances, target, target_spec, select, input)
                .map_err(|m| invalid(format!("input {name}: {m}")))?;
            if targets.is_empty() {
                if input.optional {
                    return Ok(None);
                }
                return Err(invalid(format!(
                    "input {name}: no task of {target} matches{}",
                    described(&wanted(inst, target_spec, spec, select, input).unwrap_or_default())
                )));
            }
            let mut items = Vec::new();
            for t in targets {
                if t == *id {
                    return Err(unknown());
                }
                let target_inst = by_id.get(&t).ok_or_else(unknown)?;
                let decl = target_inst.step.outputs.get(output).ok_or_else(unknown)?;
                if path.is_some() && decl.kind != OutputKind::Dir {
                    return Err(invalid(format!(
                        "input {name}: a /path needs a directory output, {t}.{output} is a file"
                    )));
                }
                let item_key = t.key().map(str::to_owned);
                items.push((
                    PlanRef::StepOutput {
                        step: t,
                        output: output.clone(),
                        path: path.clone(),
                    },
                    item_key,
                ));
            }
            (items, matches!(select, Select::All))
        }
    };
    Ok(Some(found))
}

/// Where the items of an input go in the step's folder.
pub(crate) fn stage(
    inst: &Instance,
    name: &Name,
    input: &StepInput,
    items: Vec<(PlanRef, Option<String>)>,
    list: bool,
) -> Result<ResolvedInput, ResolveError> {
    let invalid = |message: String| ResolveError::Invalid {
        step: inst.id.clone(),
        message,
    };
    let template = input
        .stage_as
        .clone()
        .unwrap_or_else(|| match (&input.from, list) {
            (_, false) => name.to_string(),
            (InputRef::Row(_), true) => format!("{name}/{{i}}"),
            (_, true) => format!("{name}/{{key}}"),
        });
    if list && !template.contains("{i}") && !template.contains("{key}") {
        return Err(invalid(format!(
            "input {name} is a list; its stage_as must contain {{i}} or {{key}}"
        )));
    }
    let mut resolved_items = Vec::new();
    for (i, (from, item_key)) in items.into_iter().enumerate() {
        let k = item_key
            .or_else(|| inst.key.as_ref().map(ToString::to_string))
            .unwrap_or_default();
        let s = template.replace("{i}", &i.to_string()).replace("{key}", &k);
        let stage_as: RelPath = s
            .parse()
            .map_err(|e| invalid(format!("input {name}: stage_as {s:?}: {e}")))?;
        resolved_items.push(ResolvedItem { from, stage_as });
    }
    Ok(ResolvedInput {
        list,
        items: resolved_items,
    })
}

/// The decision that says whether `inst` runs.
pub(crate) fn deciding_task(
    spec: &Spec,
    inst: &Instance,
    instances: &[Instance],
    gate: &DecisionGate,
) -> Result<StepId, ResolveError> {
    let decision_err = |message: &str| ResolveError::Decision {
        step: inst.id.clone(),
        message: message.into(),
    };
    let target = spec
        .steps
        .get(&gate.decision)
        .filter(|d| d.kind == StepKind::Decision && gate.decision != inst.base);
    let target = target
        .ok_or_else(|| decision_err("`when.decision` must name another step of kind `decision`"))?;
    let same = StepInput {
        from: InputRef::StepOutput {
            step: gate.decision.clone(),
            select: Select::Same,
            output: "decision".parse().map_err(|_| decision_err("bad name"))?,
            path: None,
        },
        stage_as: None,
        optional: false,
        otherwise: None,
        matching: Vec::new(),
        only: BTreeMap::new(),
    };
    let decision = select_tasks(
        spec,
        inst,
        instances,
        &gate.decision,
        target,
        &Select::Same,
        &same,
    )
    .map_err(|m| decision_err(&format!("`when.decision`: {m}")))?
    .into_iter()
    .next()
    .ok_or_else(|| decision_err("`when.decision` matches no task"))?;
    Ok(decision)
}

/// Checks what does not depend on where a task's inputs come from: its
/// command, its outputs and its kind. Returns the command.
pub(crate) fn check_shape(
    id: &StepId,
    step: &SpecStep,
    normalisers: &[NormaliserId],
    has_input: impl Fn(&Name) -> bool,
) -> Result<CommandTemplate, ResolveError> {
    if step.outputs.is_empty() {
        return Err(ResolveError::NoOutputs { step: id.clone() });
    }
    let command = step.command.clone().ok_or_else(|| ResolveError::Invalid {
        step: id.clone(),
        message: "has no command".into(),
    })?;
    template::validate(&command, &step.params, has_input, |n| {
        step.outputs.contains_key(n)
    })
    .map_err(|source| ResolveError::Template {
        step: id.clone(),
        source,
    })?;
    check_overlaps(id, step.outputs.values().map(|o| &o.path))?;
    for (output, decl) in &step.outputs {
        if let Determinism::Normalised { normaliser } = &decl.determinism
            && !normalisers.contains(normaliser)
        {
            return Err(ResolveError::UnknownNormaliser {
                step: id.clone(),
                output: output.clone(),
                id: String::from(normaliser.clone()),
            });
        }
    }
    let single_file =
        step.outputs.len() == 1 && step.outputs.values().all(|o| o.kind == OutputKind::File);
    if step.kind == StepKind::Decision && !single_file {
        return Err(ResolveError::Decision {
            step: id.clone(),
            message: "a decision step must declare exactly one file output".into(),
        });
    }
    Ok(command)
}

/// The columns a step runs once per: each level's `per`, or its table's key.
pub(crate) fn per_columns(spec: &Spec, step: &SpecStep) -> Vec<Name> {
    let Some(for_each) = &step.for_each else {
        return Vec::new();
    };
    for_each
        .levels()
        .into_iter()
        .flat_map(|l| {
            if l.per.is_empty() {
                crate::made::key_of(spec, &l.table)
                    .map(|key| vec![key.clone()])
                    .unwrap_or_default()
            } else {
                l.per
            }
        })
        .collect()
}

/// The values a task of the target must have, for an input of `inst`: the
/// consumer's values of the columns matched, then the input's `where`.
fn wanted(
    inst: &Instance,
    target_spec: &SpecStep,
    spec: &Spec,
    select: &Select,
    input: &StepInput,
) -> Result<Vec<(Name, String)>, String> {
    let InputRef::StepOutput { step: target, .. } = &input.from else {
        return Ok(Vec::new());
    };
    let explicit = !input.matching.is_empty();
    let columns = match select {
        _ if explicit => input.matching.clone(),
        Select::Same => per_columns(spec, target_spec),
        Select::All | Select::Key(_) => Vec::new(),
    };
    let mut out = Vec::new();
    for col in columns {
        let row = inst.row.as_ref();
        let has = row.is_some_and(|r| r.cells.contains_key(&col) || r.varying.contains_key(&col));
        if !has {
            let per = per_columns(spec, target_spec)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" and ");
            return Err(if explicit {
                format!("match: this step has no column {col}")
            } else {
                format!(
                    "step {target} runs once per {per}, and this step does not; use steps.{target}[*] or steps.{target}[<key>]"
                )
            });
        }
        let row = row.ok_or_else(|| format!("match: this step has no column {col}"))?;
        out.push((col.clone(), value_of(row, &col)?));
    }
    out.extend(input.only.iter().map(|(c, v)| (c.clone(), v.clone())));
    Ok(out)
}

/// `patient = P2, status = 0`, after a space; empty for no values.
fn described(values: &[(Name, String)]) -> String {
    if values.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = values.iter().map(|(c, v)| format!("{c} = {v}")).collect();
    format!(" {}", parts.join(", "))
}

/// The tasks of `target` an input of `inst` takes (ARCHITECTURE.md §4.2):
/// without a selector exactly one, the one whose values match; with `[*]`
/// every task, or every matching one; with `[<key>]` that task.
fn select_tasks(
    spec: &Spec,
    inst: &Instance,
    instances: &[Instance],
    target: &Name,
    target_spec: &SpecStep,
    select: &Select,
    input: &StepInput,
) -> Result<Vec<StepId>, String> {
    let filtered = !input.matching.is_empty() || !input.only.is_empty();
    if target_spec.for_each.is_none() {
        if !matches!(select, Select::Same) {
            return Err(format!(
                "step {target} does not fan out; drop the [..] selector"
            ));
        }
        if filtered {
            return Err(format!("step {target} runs once; drop match and where"));
        }
        return Ok(vec![StepId::from(target.clone())]);
    }
    if let Select::Key(k) = select {
        if filtered {
            return Err(format!(
                "match and where apply to steps.{target} or steps.{target}[*], not to one key"
            ));
        }
        return Ok(vec![StepId::new(target, Some(k))]);
    }
    let want = wanted(inst, target_spec, spec, select, input)?;
    let mine = inst.row.as_ref();
    let mut found = Vec::new();
    for t in instances.iter().filter(|i| i.base == *target) {
        let Some(row) = &t.row else { continue };
        let mut keep = true;
        for (col, value) in &want {
            if !(row.cells.contains_key(col) || row.varying.contains_key(col)) {
                return Err(format!("step {target} has no column {col}"));
            }
            // A column matched by name must come from the same samplesheet.
            // A table made while running may name another table's values,
            // such as the samples that passed a check.
            if let (Some(a @ TableRef::Sheet(_)), Some(b @ TableRef::Sheet(_))) =
                (mine.and_then(|m| m.origin.get(col)), row.origin.get(col))
                && a != b
                && !input.only.contains_key(col)
            {
                return Err(format!(
                    "column {col} comes from {a} here and from {b} in step {target}"
                ));
            }
            keep &= value_of(row, col)? == *value;
        }
        if keep {
            found.push(t.id.clone());
        }
    }
    if matches!(select, Select::Same) && found.len() > 1 {
        let names: Vec<String> = found.iter().map(ToString::to_string).collect();
        return Err(format!(
            "{} tasks of {target} match{} ({}); exactly one must, or take them all with steps.{target}[*]",
            found.len(),
            described(&want),
            names.join(", ")
        ));
    }
    Ok(found)
}

/// Rejects equal paths and paths nested inside one another.
pub(crate) fn check_overlaps<'a>(
    step: &StepId,
    paths: impl Iterator<Item = &'a RelPath>,
) -> Result<(), ResolveError> {
    let mut seen: BTreeSet<&RelPath> = BTreeSet::new();
    for p in paths {
        for q in &seen {
            let (a, b) = (p.as_str(), q.as_str());
            let nested = |x: &str, y: &str| {
                x.len() > y.len() && x.starts_with(y) && x.as_bytes()[y.len()] == b'/'
            };
            if a == b || nested(a, b) || nested(b, a) {
                return Err(ResolveError::Overlap {
                    step: step.clone(),
                    a: p.clone(),
                    b: (*q).clone(),
                });
            }
        }
        seen.insert(p);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_params_text_keeps_other_placeholders() {
        let key: Key = "S1".parse().unwrap();
        let row = TaskRow {
            cells: [("mode".parse().unwrap(), Value::Text("a{b}".into()))].into(),
            ..TaskRow::default()
        };
        let got = substitute("x {key} {row.mode} {other}", Some(&key), Some(&row));
        assert_eq!(got.unwrap(), "x S1 a{b} {other}");
        assert!(substitute("{row.mode}", None, None).is_err());
        assert_eq!(
            substitute_keep_items("p/{key}/{i}_{row.mode}", Some(&key), Some(&row)).unwrap(),
            "p/{key}/{i}_a{b}"
        );
    }
}
