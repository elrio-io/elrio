//! Pipelines: folders holding `pipeline.json`, the options a launch gives
//! them, and how the catalogue lists them (ARCHITECTURE.md §17).

use std::path::{Path, PathBuf};

use core_types::Name;
use core_types::spec::{Spec, shown};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The spec file that makes a folder a pipeline.
pub const PIPELINE_FILE: &str = "pipeline.json";

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot parse {}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    #[error("{option} clashes with {with}; rename the {what} in the pipeline")]
    OptionClash {
        option: String,
        with: String,
        what: &'static str,
    },
    #[error("{0}")]
    Settings(String),
}

/// A target that is a pipeline's name rather than a file: no `/`, `\` or `.`.
pub fn is_name(target: &str) -> bool {
    !target.is_empty() && !target.contains(['/', '\\', '.'])
}

/// Reads and parses a spec file that someone wrote. Refuses one that uses a
/// name twice, because parsing alone would drop the first.
pub fn load_spec(path: &Path) -> Result<Spec, PipelineError> {
    let bytes = std::fs::read(path).map_err(|source| PipelineError::Read {
        path: path.to_owned(),
        source,
    })?;
    crate::repeats::check(&bytes)
        .and_then(|()| serde_json::from_slice(&bytes))
        .map_err(|e| PipelineError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })
}

/// One option a launch can give: a samplesheet or an input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchOption {
    /// As typed, such as `--genome`.
    pub option: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samplesheet: Option<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Name>,
    /// True when the spec gives no location of its own, and no run starts
    /// without one.
    pub must_be_given: bool,
    /// A run may go without it (ARCHITECTURE.md §4.6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// What it is, if the pipeline says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The spec's own location, which the option replaces.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// For a samplesheet: the kind of folder it can be built from, if its
    /// pipeline allows that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_folder: Option<core_types::spec::FromFolder>,
    /// For a samplesheet: its columns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<crate::sheets::SheetColumn>,
}

/// A setting that a launch may choose (ARCHITECTURE.md §4.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchSetting {
    /// Its name, as the pipeline and the API have it.
    pub name: Name,
    /// As typed, such as `--min-length`.
    pub option: String,
    #[serde(flatten)]
    pub setting: core_types::spec::SpecSetting,
}

/// A pipeline in the catalogue, as `elrio pipelines` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineListing {
    pub name: String,
    /// Its code, which numbers its runs (ARCHITECTURE.md §18).
    pub code: core_types::project::PipelineCode,
    /// Oldest first; empty for a pipeline that has joined with no versions.
    pub versions: Vec<VersionListing>,
}

/// One version of a pipeline: its options, or why it cannot be launched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionListing {
    pub version: String,
    pub default: bool,
    pub retired: bool,
    /// What the pipeline does, if it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tree: core_types::Digest,
    pub source: core_types::catalogue::PipelineSource,
    /// When it joined the catalogue, in milliseconds since the Unix epoch.
    pub added_ms: i64,
    pub added_by: core_types::reuse::Actor,
    pub options: Vec<LaunchOption>,
    /// The settings that a launch may choose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<LaunchSetting>,
    pub error: Option<String>,
}

/// The catalogue's entries, grouped by pipeline, with each version's
/// options checked against `reserved` (the launching command's own
/// options, without `--`).
pub fn listing(
    pipelines: &[crate::catalogue::PipelineEntry],
    entries: &[crate::catalogue::CatalogueEntry],
    reserved: &[&str],
) -> Vec<PipelineListing> {
    let code_of = |name: &str| {
        pipelines
            .iter()
            .find(|p| p.name.as_str() == name)
            .map_or_else(
                || core_types::project::PipelineCode::suggest(name),
                |p| p.code.clone(),
            )
    };
    let mut out: Vec<PipelineListing> = Vec::new();
    for e in entries {
        let read = launch_options(&e.spec, reserved).and_then(|options| {
            let settings = launch_settings(&e.spec, &options, reserved)?;
            Ok((options, settings))
        });
        let (options, settings, error) = match read {
            Ok((options, settings)) => (options, settings, None),
            Err(err) => (Vec::new(), Vec::new(), Some(err.to_string())),
        };
        let v = VersionListing {
            version: e.version.clone(),
            default: e.is_default,
            retired: e.retired,
            description: shown(e.spec.description.as_deref()),
            tree: e.tree,
            source: e.source.clone(),
            added_ms: e.added_ms,
            added_by: e.added_by.clone(),
            options,
            settings,
            error,
        };
        match out.iter_mut().find(|p| p.name == e.name.as_str()) {
            Some(p) => p.versions.push(v),
            None => out.push(PipelineListing {
                name: e.name.to_string(),
                code: code_of(e.name.as_str()),
                versions: vec![v],
            }),
        }
    }
    for p in pipelines {
        if !out.iter().any(|l| l.name == p.name.as_str()) {
            out.push(PipelineListing {
                name: p.name.to_string(),
                code: p.code.clone(),
                versions: Vec::new(),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

impl LaunchOption {
    /// The option's name without its leading `--`.
    pub fn long(&self) -> &str {
        self.option.trim_start_matches('-')
    }
}

/// The options a launch of `spec` takes: `--samplesheet` for its one
/// samplesheet, or one option per samplesheet when it has several, then one
/// per input, with `_` written as `-`. Fails if two options would share a
/// name, or one would share a name with `reserved` (options of the command
/// itself, without `--`).
pub fn launch_options(spec: &Spec, reserved: &[&str]) -> Result<Vec<LaunchOption>, PipelineError> {
    let flag = |name: &Name| format!("--{}", name.as_str().replace('_', "-"));
    let mut options = Vec::new();
    let one_sheet = spec.tables.len() == 1;
    for (name, table) in &spec.tables {
        options.push(LaunchOption {
            option: if one_sheet {
                "--samplesheet".to_owned()
            } else {
                flag(name)
            },
            samplesheet: Some(name.clone()),
            input: None,
            must_be_given: table.path.is_none(),
            optional: false,
            description: shown(table.description.as_deref()),
            default: table.path.clone(),
            from_folder: table.from_folder,
            columns: crate::sheets::columns(spec, name),
        });
    }
    for (name, input) in &spec.inputs {
        options.push(LaunchOption {
            option: flag(name),
            samplesheet: None,
            input: Some(name.clone()),
            must_be_given: input.path.is_none() && !input.optional,
            optional: input.optional,
            description: shown(input.description.as_deref()),
            default: input.path.clone(),
            from_folder: None,
            columns: Vec::new(),
        });
    }
    for (i, o) in options.iter().enumerate() {
        let what = if o.input.is_some() {
            "input"
        } else {
            "samplesheet"
        };
        if reserved.contains(&o.long()) {
            return Err(PipelineError::OptionClash {
                option: o.option.clone(),
                with: format!("elrio's own option {}", o.option),
                what,
            });
        }
        if let Some(other) = options[..i].iter().find(|p| p.option == o.option) {
            let of = |p: &LaunchOption| match (&p.input, &p.samplesheet) {
                (Some(n), _) => format!("input {n}"),
                (None, Some(n)) => format!("samplesheet {n}"),
                (None, None) => String::new(),
            };
            return Err(PipelineError::OptionClash {
                option: o.option.clone(),
                with: format!("the option for {}", of(other)),
                what,
            });
        }
    }
    Ok(options)
}

/// The settings a launch of `spec` may choose. Fails if the pipeline's are
/// wrong, or one would share its option with `options` or `reserved`.
pub fn launch_settings(
    spec: &Spec,
    options: &[LaunchOption],
    reserved: &[&str],
) -> Result<Vec<LaunchSetting>, PipelineError> {
    if let Some(wrong) = crate::settings::wrong_settings(spec) {
        return Err(PipelineError::Settings(wrong));
    }
    let mut out: Vec<LaunchSetting> = Vec::new();
    for (name, setting) in &spec.settings {
        let option = format!("--{}", name.as_str().replace('_', "-"));
        let with = if reserved.contains(&option.trim_start_matches('-')) {
            Some(format!("elrio's own option {option}"))
        } else if let Some(o) = options.iter().find(|o| o.option == option) {
            let of = o.input.as_ref().or(o.samplesheet.as_ref());
            Some(format!(
                "the option for {}",
                of.map_or_else(String::new, ToString::to_string)
            ))
        } else {
            let same = out.iter().find(|s| s.option == option);
            same.map(|s| format!("the option for setting {}", s.name))
        };
        if let Some(with) = with {
            return Err(PipelineError::OptionClash {
                option,
                with,
                what: "setting",
            });
        }
        let mut setting = setting.clone();
        setting.description = shown(setting.description.as_deref());
        out.push(LaunchSetting {
            name: name.clone(),
            option,
            setting,
        });
    }
    Ok(out)
}

/// A catalogue version with its graph of steps
/// (`GET /api/v1/pipelines/{name}/{version}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineVersionView {
    pub name: String,
    #[serde(flatten)]
    pub listing: VersionListing,
    pub graph: PipelineGraph,
}

/// What a pipeline's steps read, and from where (ARCHITECTURE.md §15).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineGraph {
    /// Inputs, then tables, then steps, each by name.
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Input,
    Table,
    Step,
    Decision,
}

/// An input, a table or a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphNode {
    /// `inputs.<name>`, `tables.<name>` or `steps.<name>`.
    pub id: String,
    pub name: Name,
    pub kind: NodeKind,
    /// The table a step runs once per row of: a samplesheet, or a step's
    /// output that is one. The first, for a step run once per combination of
    /// several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_each: Option<Name>,
    /// What picks between a step's variants, such as `row.mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variants_by: Option<String>,
    /// The settings that a step needs to run at all, such as "trim is yes"
    /// (ARCHITECTURE.md §4.6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only_if: Vec<String>,
    /// A run may go without this input.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// A step's container image, as the spec names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The CPUs and memory a step asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<core_types::spec::Resources>,
    /// A step's outputs, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Name>,
    /// What a step runs, with its placeholders: one command, or one for each
    /// of its variants that has its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<StepCommand>,
}

/// A step's command, as the pipeline writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StepCommand {
    /// The variant it is for, if not every task runs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// A shell script, or a command's words with spaces between them, in
    /// quotes where a shell would read more into one.
    pub command: String,
}

/// How a step reads what an edge comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Link {
    /// A source input, a whole table, or a step that runs once.
    One,
    /// The rows of a samplesheet, or of a table that a step makes: one task
    /// per row.
    Rows,
    /// Each row's result, by a step that also runs once per row.
    EachRow,
    /// Every row's result, gathered.
    AllRows,
    /// One row's result, by its key.
    OneRow { key: String },
    /// Runs only when a decision recorded this value.
    OnlyIf { equals: String },
}

/// From what a step reads, to the step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    #[serde(flatten)]
    pub link: Link,
    /// The step's inputs this edge feeds; empty for a decision gate.
    pub inputs: Vec<Name>,
}

fn commands(step: &core_types::spec::SpecStep) -> Vec<StepCommand> {
    use core_types::spec::CommandTemplate;
    let words = |c: &CommandTemplate| match c {
        CommandTemplate::Script(s) => s.clone(),
        CommandTemplate::Argv(words) => {
            let quoted = words.iter().map(|w| {
                // No shell reads these words, so `a|b` is no pipe: quotes
                // around everything that a shell would act on say so. The
                // braces are elrio's own, as in `{inputs.reads}`.
                let plain = |c: char| c.is_alphanumeric() || "_-./:=+@%{}".contains(c);
                let plain = !w.is_empty() && w.chars().all(plain);
                match plain {
                    true => w.clone(),
                    false => format!("'{}'", w.replace('\'', r"'\''")),
                }
            });
            quoted.collect::<Vec<_>>().join(" ")
        }
    };
    let shared = step.command.iter().map(|c| StepCommand {
        variant: None,
        command: words(c),
    });
    let own = step.variants.iter().flat_map(|v| &v.cases);
    let own = own.filter_map(|(case, v)| {
        Some(StepCommand {
            variant: Some(case.clone()),
            command: words(v.command.as_ref()?),
        })
    });
    shared.chain(own).collect()
}

/// What an input takes: its `from`, and what it takes otherwise.
fn sources_of<'a>(
    (name, input): (&'a Name, &'a core_types::spec::StepInput),
) -> impl Iterator<Item = (&'a Name, &'a core_types::spec::InputRef)> {
    let all = std::iter::once(&input.from).chain(&input.otherwise);
    all.map(move |from| (name, from))
}

/// The graph of a pipeline's steps, from its spec alone: no samplesheet is
/// read, so a step run once per sample is one node.
pub fn graph(spec: &Spec) -> PipelineGraph {
    use core_types::spec::{InputRef, Select, SpecEnv, StepKind, TableRef};
    // Rows come from a samplesheet, or from the step that makes the table.
    let source = |t: &TableRef| match t {
        TableRef::Sheet(name) => format!("tables.{name}"),
        TableRef::Made { step, .. } => format!("steps.{step}"),
    };
    let mut nodes = Vec::new();
    let plain = |id: String, name: &Name, kind| GraphNode {
        id,
        name: name.clone(),
        kind,
        for_each: None,
        variants_by: None,
        only_if: Vec::new(),
        optional: false,
        image: None,
        resources: None,
        outputs: Vec::new(),
        commands: Vec::new(),
    };
    for (name, input) in &spec.inputs {
        nodes.push(GraphNode {
            optional: input.optional,
            ..plain(format!("inputs.{name}"), name, NodeKind::Input)
        });
    }
    for name in spec.tables.keys() {
        nodes.push(plain(format!("tables.{name}"), name, NodeKind::Table));
    }
    let mut edges: Vec<GraphEdge> = Vec::new();
    for (name, step) in &spec.steps {
        let to = format!("steps.{name}");
        let mut outputs: Vec<Name> = step.outputs.keys().cloned().collect();
        let mut inputs: Vec<(&Name, &InputRef)> = step.inputs.iter().flat_map(sources_of).collect();
        for case in step.variants.iter().flat_map(|v| v.cases.values()) {
            inputs.extend(case.inputs.iter().flat_map(sources_of));
            outputs.extend(case.outputs.keys().cloned());
        }
        outputs.sort();
        outputs.dedup();
        let tables: Vec<TableRef> = step
            .for_each
            .iter()
            .flat_map(|f| f.levels())
            .map(|l| l.table)
            .collect();
        let mut mine: Vec<GraphEdge> = Vec::new();
        for (input, from) in inputs {
            let (from, link) = match from {
                InputRef::Source(n) => (format!("inputs.{n}"), Link::One),
                InputRef::Table(n) => (format!("tables.{n}"), Link::One),
                InputRef::Row(col) => match tables
                    .iter()
                    .find(|t| crate::sheets::reads_from(spec, step, t, col))
                {
                    Some(t) => (source(t), Link::Rows),
                    // Refused when the spec is resolved; nothing to draw.
                    None => continue,
                },
                InputRef::StepOutput {
                    step: producer,
                    select,
                    ..
                } => {
                    let fans = |s: &Name| spec.steps.get(s).is_some_and(|s| s.for_each.is_some());
                    let link = match select {
                        Select::Same if fans(producer) && step.for_each.is_some() => Link::EachRow,
                        Select::Same => Link::One,
                        Select::All => Link::AllRows,
                        Select::Key(k) => Link::OneRow { key: k.to_string() },
                    };
                    (format!("steps.{producer}"), link)
                }
            };
            match mine.iter_mut().find(|e| e.from == from && e.link == link) {
                Some(e) if e.inputs.contains(input) => {}
                Some(e) => e.inputs.push(input.clone()),
                None => mine.push(GraphEdge {
                    from,
                    to: to.clone(),
                    link,
                    inputs: vec![input.clone()],
                }),
            }
        }
        // A step run once per sample that reads no column, nor each sample's
        // result, still gets its samples from the samplesheet; a step run
        // once per combination gets each of its tables.
        let fed = mine
            .iter()
            .any(|e| matches!(e.link, Link::Rows | Link::EachRow));
        for t in &tables {
            let from = source(t);
            let has_rows = |e: &GraphEdge| e.from == from && e.link == Link::Rows;
            // Nothing else says that it waits for a table made while running.
            let made = t.sheet().is_none();
            if (tables.len() > 1 || !fed || made) && !mine.iter().any(has_rows) {
                mine.push(GraphEdge {
                    from,
                    to: to.clone(),
                    link: Link::Rows,
                    inputs: Vec::new(),
                });
            }
        }
        mine.sort_by(|a, b| a.from.cmp(&b.from));
        if let Some(gate) = step.gate() {
            mine.push(GraphEdge {
                from: format!("steps.{}", gate.decision),
                to: to.clone(),
                link: Link::OnlyIf {
                    equals: gate.equals.clone(),
                },
                inputs: Vec::new(),
            });
        }
        edges.extend(mine);
        nodes.push(GraphNode {
            id: to,
            name: name.clone(),
            kind: match step.kind {
                StepKind::Task => NodeKind::Step,
                StepKind::Decision => NodeKind::Decision,
            },
            for_each: tables.first().map(|t| match t {
                TableRef::Sheet(name) | TableRef::Made { output: name, .. } => name.clone(),
            }),
            variants_by: step.variants.as_ref().map(|v| v.by.clone()),
            only_if: step
                .when
                .iter()
                .flat_map(|w| w.all())
                .filter_map(|c| {
                    let value = crate::settings::words(&c.equals);
                    Some(format!("{} is {value}", c.setting.as_ref()?))
                })
                .collect(),
            optional: false,
            image: match &step.env {
                SpecEnv::Container { image } => Some(image.clone()),
                SpecEnv::Pixi(folder) => Some(format!("built from {folder}/pixi.lock")),
                SpecEnv::Process {} => None,
            },
            resources: Some(step.resources.clone()),
            outputs,
            commands: commands(step),
        });
    }
    PipelineGraph { nodes, edges }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(v: serde_json::Value) -> Spec {
        serde_json::from_value(v).unwrap()
    }

    fn read(text: &str) -> Result<Spec, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PIPELINE_FILE);
        std::fs::write(&path, text).unwrap();
        load_spec(&path).map_err(|e| match e {
            PipelineError::Parse { message, .. } => message,
            e => panic!("{e}"),
        })
    }

    /// A pipeline of one step, `trim`, with `more` among its fields.
    fn trim(more: &str) -> String {
        format!(
            r#"{{ "scheme": 1, "steps": {{
  "trim": {{
    "env": {{ "process": {{}} }}, "command": {{ "argv": ["toytool"] }},
    {more}
    "outputs": {{ "out": {{ "path": "out.txt" }} }}
  }}
}} }}"#
        )
    }

    #[test]
    fn a_step_named_twice_is_refused_with_its_line() {
        let step =
            r#"{ "env": { "process": {} }, "command": { "argv": ["toytool"] }, "outputs": {} }"#;
        let text = format!(
            "{{ \"scheme\": 1, \"steps\": {{\n  \"trim\": {step},\n  \"count\": {step},\n  \"trim\": {step}\n}} }}"
        );
        let err = read(&text).unwrap_err();
        assert!(
            err.starts_with(r#""trim" is there twice in "steps", the second time at line 4 "#),
            "{err}"
        );
    }

    #[test]
    fn a_name_used_twice_deep_in_a_step_is_refused_with_where_it_is() {
        let err = read(&trim(r#""params": { "min": 20, "min": 30 },"#)).unwrap_err();
        assert!(
            err.starts_with(r#""min" is there twice in "steps.trim.params", "#)
                && err.contains(" at line 4 "),
            "{err}"
        );
        // Written another way, it is the same name.
        let err = read(&trim(r#""params": { "min": 20, "m\u0069n": 30 },"#)).unwrap_err();
        assert!(err.starts_with(r#""min" is there twice"#), "{err}");
        // Inside a list.
        let err = read(&trim(
            r#""for_each": ["a", { "table": "b", "where": { "x": "1", "x": "2" } }],"#,
        ))
        .unwrap_err();
        assert!(
            err.starts_with(r#""x" is there twice in "steps.trim.for_each[1].where", "#),
            "{err}"
        );
        let err = read(r#"{ "scheme": 1, "steps": {}, "steps": {} }"#).unwrap_err();
        assert!(
            err.starts_with(r#""steps" is there twice in the file, "#),
            "{err}"
        );
    }

    #[test]
    fn a_name_may_be_used_again_in_another_place() {
        // The step, its input, its param and its output share one name.
        let spec = read(
            r#"{ "scheme": 1, "inputs": { "trim": {} }, "steps": { "trim": {
                "env": { "process": {} }, "command": { "argv": ["toytool"] },
                "inputs": { "trim": { "from": "inputs.trim" } },
                "params": { "trim": -1, "on": true },
                "outputs": { "trim": { "path": "out.txt" } } } } }"#,
        )
        .unwrap();
        assert_eq!(spec.steps.len(), 1);
    }

    fn edges(g: &PipelineGraph) -> Vec<(String, String, serde_json::Value, Vec<String>)> {
        g.edges
            .iter()
            .map(|e| {
                (
                    e.from.clone(),
                    e.to.clone(),
                    serde_json::to_value(&e.link).unwrap(),
                    e.inputs.iter().map(|n| n.to_string()).collect(),
                )
            })
            .collect()
    }

    fn step(for_each: Option<&str>, inputs: serde_json::Value) -> serde_json::Value {
        let mut s = json!({
            "env": { "process": {} },
            "command": { "argv": ["toytool"] },
            "inputs": inputs,
            "outputs": { "out": { "path": "out.txt" } }
        });
        if let Some(t) = for_each {
            s["for_each"] = json!(t);
        }
        s
    }

    #[test]
    fn a_step_run_once_per_combination_is_fed_by_each_of_its_tables() {
        let mut by_region = step(None, json!({ "bed": { "from": "row.bed" } }));
        by_region["for_each"] =
            json!([{ "table": "samples", "where": { "status": "1" } }, "regions"]);
        let g = graph(&spec(json!({
            "scheme": 1,
            "tables": {
                "samples": { "key": "sample", "files": ["reads"] },
                "regions": { "key": "region", "files": ["bed"] }
            },
            "steps": { "by_region": by_region }
        })));
        let node = g.nodes.iter().find(|n| n.id == "steps.by_region").unwrap();
        assert_eq!(node.for_each.as_ref().unwrap().as_str(), "samples");
        let s = |x: &str| x.to_owned();
        assert_eq!(
            edges(&g),
            vec![
                (
                    s("tables.regions"),
                    s("steps.by_region"),
                    json!({ "kind": "rows" }),
                    vec![s("bed")]
                ),
                (
                    s("tables.samples"),
                    s("steps.by_region"),
                    json!({ "kind": "rows" }),
                    vec![]
                ),
            ]
        );
    }

    #[test]
    fn a_steps_commands_are_shown_as_its_pipeline_writes_them() {
        let g = graph(&spec(json!({
            "scheme": 1,
            "inputs": {"a": {}},
            "tables": {"samples": {"key": "sample"}},
            "steps": {
                "trim": {
                    "env": {"process": {}},
                    "for_each": "samples",
                    "command": {"argv": ["trim", "it's {row.sample}", "", "{print$1;exit}", "a|b", ">x", "{outputs.out}"]},
                    "outputs": {"out": {"path": "out"}},
                    "variants": {"by": "row.mode", "cases": {
                        "fast": {"command": {"script": "trim --fast\ntouch out"}},
                        "plain": {}
                    }}
                }
            }
        })));
        let commands = |id: &str| {
            let n = g.nodes.iter().find(|n| n.id == id).unwrap();
            serde_json::to_value(&n.commands).unwrap()
        };
        assert_eq!(commands("inputs.a"), json!([]));
        assert_eq!(
            commands("steps.trim"),
            json!([
                {"command": r"trim 'it'\''s {row.sample}' '' '{print$1;exit}' 'a|b' '>x' {outputs.out}"},
                {"variant": "fast", "command": "trim --fast\ntouch out"},
            ])
        );
    }

    #[test]
    fn a_pipelines_graph_links_each_row_and_gathers_all_rows() {
        let g = graph(&spec(json!({
            "scheme": 1,
            "inputs": { "genome": {} },
            "tables": { "samples": { "key": "sample", "files": ["fastq_1", "fastq_2"] } },
            "steps": {
                "index": {
                    "env": { "container": { "image": "salmon:1.10" } },
                    "command": { "argv": ["salmon"] },
                    "inputs": { "fasta": { "from": "inputs.genome" } },
                    "outputs": { "index": { "path": "index", "kind": "dir" } },
                    "resources": { "cpus": 4, "memory_mb": 16000 }
                },
                "trim": step(Some("samples"), json!({
                    "r1": { "from": "row.fastq_1" },
                    "r2": { "from": "row.fastq_2" }
                })),
                "quant": step(Some("samples"), json!({
                    "index": { "from": "steps.index.outputs.index" },
                    "r1": { "from": "steps.trim.outputs.out" },
                    "r2": { "from": "steps.trim.outputs.out" }
                })),
                "merge": step(None, json!({
                    "quants": { "from": "steps.quant[*].outputs.out", "stage_as": "q/{key}" }
                })),
                "first": step(None, json!({ "q": { "from": "steps.quant[alpha].outputs.out" } })),
                "tag": step(Some("samples"), json!({ "genome": { "from": "inputs.genome" } }))
            }
        })));
        let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "inputs.genome",
                "tables.samples",
                "steps.first",
                "steps.index",
                "steps.merge",
                "steps.quant",
                "steps.tag",
                "steps.trim"
            ]
        );
        let index = &g.nodes[3];
        assert_eq!(index.kind, NodeKind::Step);
        assert_eq!(index.image.as_deref(), Some("salmon:1.10"));
        assert_eq!(index.resources.as_ref().unwrap().memory_mb, 16000);
        assert_eq!(index.outputs, vec!["index".parse::<Name>().unwrap()]);
        assert_eq!(g.nodes[5].for_each.as_ref().unwrap().as_str(), "samples");
        let s = |x: &str| x.to_owned();
        assert_eq!(
            edges(&g),
            vec![
                (
                    s("steps.quant"),
                    s("steps.first"),
                    json!({ "kind": "one_row", "key": "alpha" }),
                    vec![s("q")]
                ),
                (
                    s("inputs.genome"),
                    s("steps.index"),
                    json!({ "kind": "one" }),
                    vec![s("fasta")]
                ),
                (
                    s("steps.quant"),
                    s("steps.merge"),
                    json!({ "kind": "all_rows" }),
                    vec![s("quants")]
                ),
                (
                    s("steps.index"),
                    s("steps.quant"),
                    json!({ "kind": "one" }),
                    vec![s("index")]
                ),
                (
                    s("steps.trim"),
                    s("steps.quant"),
                    json!({ "kind": "each_row" }),
                    vec![s("r1"), s("r2")]
                ),
                // A step run once per sample that reads no column still
                // gets its samples from the samplesheet.
                (
                    s("inputs.genome"),
                    s("steps.tag"),
                    json!({ "kind": "one" }),
                    vec![s("genome")]
                ),
                (
                    s("tables.samples"),
                    s("steps.tag"),
                    json!({ "kind": "rows" }),
                    vec![]
                ),
                (
                    s("tables.samples"),
                    s("steps.trim"),
                    json!({ "kind": "rows" }),
                    vec![s("r1"), s("r2")]
                ),
            ]
        );
    }

    #[test]
    fn a_step_that_takes_a_whole_table_has_an_arrow_that_says_so() {
        let whole = json!({ "sheet": { "from": "tables.samples" } });
        let g = graph(&spec(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample" } },
            "steps": {
                "compare": step(None, whole.clone()),
                // This one also runs once per row.
                "tag": step(Some("samples"), whole)
            }
        })));
        let s = |x: &str| x.to_owned();
        let arrow = |to: &str, kind: &str, inputs: Vec<String>| {
            (s("tables.samples"), s(to), json!({ "kind": kind }), inputs)
        };
        assert_eq!(
            edges(&g),
            vec![
                arrow("steps.compare", "one", vec![s("sheet")]),
                arrow("steps.tag", "one", vec![s("sheet")]),
                arrow("steps.tag", "rows", vec![]),
            ]
        );
    }

    #[test]
    fn a_decision_gate_is_an_arrow_of_its_own() {
        let mut big = step(None, json!({ "src": { "from": "inputs.data" } }));
        big["when"] = json!({ "decision": "choose", "equals": "upper" });
        big["variants"] = json!({
            "by": "params.mode",
            "cases": { "a": { "inputs": { "extra": { "from": "inputs.more" } } } }
        });
        let mut choose = step(None, json!({ "src": { "from": "inputs.data" } }));
        choose["kind"] = json!("decision");
        let g = graph(&spec(json!({
            "scheme": 1,
            "inputs": { "data": {}, "more": {} },
            "steps": { "big": big, "choose": choose }
        })));
        assert_eq!(g.nodes[3].kind, NodeKind::Decision);
        assert_eq!(g.nodes[2].variants_by.as_deref(), Some("params.mode"));
        let s = |x: &str| x.to_owned();
        assert_eq!(
            edges(&g),
            vec![
                (
                    s("inputs.data"),
                    s("steps.big"),
                    json!({ "kind": "one" }),
                    vec![s("src")]
                ),
                // A variant's inputs are the step's too.
                (
                    s("inputs.more"),
                    s("steps.big"),
                    json!({ "kind": "one" }),
                    vec![s("extra")]
                ),
                (
                    s("steps.choose"),
                    s("steps.big"),
                    json!({ "kind": "only_if", "equals": "upper" }),
                    vec![]
                ),
                (
                    s("inputs.data"),
                    s("steps.choose"),
                    json!({ "kind": "one" }),
                    vec![s("src")]
                ),
            ]
        );
    }
}
