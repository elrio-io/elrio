//! The authored pipeline spec (ARCHITECTURE.md §4.1).
//!
//! The spec is what agents and humans write. It may contain host paths and
//! image tags; resolution turns it into a fully pinned [`crate::plan::Plan`].

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{Name, RelPath};

/// Version of the spec format.
pub const SPEC_SCHEME: u32 = 1;

/// A pipeline spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Spec format version. Must be 1.
    pub scheme: u32,
    /// The catalogue pipeline these files belong to, such as `rnaseq`. A
    /// folder or file run directly is a draft run of it (ARCHITECTURE.md
    /// §18). Never hashed: it is not part of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<Name>,
    /// What the pipeline does, in a sentence or two, for the people who
    /// start it. Not part of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Source data, bound to host files at resolution time.
    #[serde(default)]
    pub inputs: BTreeMap<Name, SpecInput>,
    /// Samplesheets that `for_each` steps fan out over.
    #[serde(default)]
    pub tables: BTreeMap<Name, TableSpec>,
    /// What a person may choose when starting a run, such as which peaks to
    /// look for (ARCHITECTURE.md §4.6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<Name, SpecSetting>,
    pub steps: BTreeMap<Name, SpecStep>,
}

/// A setting that a person chooses when starting a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpecSetting {
    #[serde(rename = "type")]
    pub kind: SettingType,
    /// What it does, for the people who choose it. Not part of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The values of a `choice`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Its value when nobody chooses one. Without it, the person must.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ParamValue>,
    /// The smallest value of a `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    /// The largest value of a `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingType {
    /// One of `choices`.
    Choice,
    /// A whole number. Write a decimal as text.
    Number,
    /// Any text on one line that doesn't start with an option.
    Text,
    /// Options for a program, such as `--gzip --fastqc`. Each word is an
    /// argument of its own, and quotes keep words together.
    Options,
    /// `true` or `false`.
    YesNo,
}

/// The most characters of a description that are shown.
const SHOWN: usize = 500;

/// A description as it is shown: on one line of at most [`SHOWN`]
/// characters, and without control characters, which could change what a
/// terminal shows, or marks that turn the direction of text, which could
/// show its words in another order. None if that leaves nothing.
pub fn shown(description: Option<&str>) -> Option<String> {
    let kept: String = description?
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let mut line = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = line.char_indices().nth(SHOWN) {
        line.truncate(cut);
        line.push('…');
    }
    (!line.is_empty()).then_some(line)
}

/// A CSV samplesheet, read and pinned at plan time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableSpec {
    /// What the samplesheet lists, for the people who fill it in. Not part
    /// of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Host path, relative to the spec file's directory, or `s3://` URL.
    /// Never hashed. Without one, it must be given at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Column whose distinct values become fan-out keys. Rows sharing a key
    /// form one group; file columns become lists, other columns must agree.
    pub key: Name,
    /// Columns naming files (relative to the table's directory) to pin.
    #[serde(default)]
    pub files: Vec<Name>,
    /// Derived columns, computed per group.
    #[serde(default)]
    pub columns: BTreeMap<Name, Derived>,
    /// The only values a column may hold, such as `status`: `["0", "1"]`; a
    /// samplesheet with any other is refused. Not part of the plan.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accepts: BTreeMap<Name, Vec<String>>,
    /// The value that a column `accepts` limits starts with in every row that
    /// the form in the web UI builds from a folder, such as `strandedness`: `auto`. A
    /// samplesheet's own empty cell is still refused. Not part of the plan.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prefill: BTreeMap<Name, String>,
    /// The launch wizard may build this table from a folder of files of
    /// this kind. Not part of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_folder: Option<FromFolder>,
}

/// What kind of folder a table can be built from (ARCHITECTURE.md §15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FromFolder {
    /// FASTQ files, paired by name: `_R1`/`_R2` or `_1`/`_2`, lanes as rows
    /// with the same key.
    Fastq,
}

/// A derived table column. The vocabulary is deliberately small and closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Derived {
    /// `then` if the column is non-empty (a file column: names any file), else `else`.
    IfPresent {
        column: Name,
        then: String,
        #[serde(rename = "else")]
        otherwise: String,
    },
    /// Looks up the columns' values joined with `|` in `map`; a missing entry is an error.
    Lookup {
        columns: Vec<Name>,
        map: BTreeMap<String, String>,
    },
    /// The number of files a file column names in the group.
    Count { column: Name },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpecInput {
    /// What the file is, for the people who choose it. Not part of the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Host path, relative to the spec file's directory, or `s3://` URL.
    /// Never hashed. Without one, it must be given at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A run may start without this file. A step that needs it is then left
    /// out, unless its own input says otherwise (ARCHITECTURE.md §4.6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpecStep {
    #[serde(default)]
    pub kind: StepKind,
    /// Run once per group of this table's rows, or once per combination of
    /// several tables' groups (ARCHITECTURE.md §4.2). `{key}`
    /// and `{row.<column>}` in the command, string params, output paths and
    /// `stage_as` are replaced at plan time, and `row.<column>` inputs name
    /// that group's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_each: Option<ForEach>,
    pub env: SpecEnv,
    /// Required unless every variant supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandTemplate>,
    /// Per-instance alternatives chosen at plan time by a row value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variants: Option<Variants>,
    #[serde(default)]
    pub inputs: BTreeMap<Name, StepInput>,
    #[serde(default)]
    pub params: BTreeMap<Name, ParamValue>,
    pub outputs: BTreeMap<Name, OutputDecl>,
    /// Scheduling resources. Never part of task identity, and templates cannot
    /// reference them.
    #[serde(default)]
    pub resources: Resources,
    /// Run this step only if a decision step recorded the given value, or a
    /// setting has it. Every condition of a list must hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<When>,
}

impl SpecStep {
    /// The decision made during the run that says whether this step runs.
    pub fn gate(&self) -> Option<DecisionGate> {
        let mut all = self.when.iter().flat_map(When::all);
        all.find_map(|c| {
            Some(DecisionGate {
                decision: c.decision.clone()?,
                equals: c.equals.render(),
            })
        })
    }
}

/// What a step runs once per: one table, or every combination of several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ForEach {
    One(Over),
    /// Once per combination, such as each tumour with each region.
    Combine(Vec<Over>),
}

impl ForEach {
    /// The tables that steps make while running, in order.
    pub fn made(&self) -> Vec<(Name, Name)> {
        self.levels()
            .into_iter()
            .filter_map(|l| match l.table {
                TableRef::Made { step, output } => Some((step, output)),
                TableRef::Sheet(_) => None,
            })
            .collect()
    }

    /// The tables, in order, each with what it runs once per.
    pub fn levels(&self) -> Vec<OverRows> {
        let one = |o: &Over| match o {
            Over::Table(table) => OverRows {
                table: table.clone(),
                per: Vec::new(),
                only: BTreeMap::new(),
            },
            Over::Rows(r) => r.clone(),
        };
        match self {
            Self::One(o) => vec![one(o)],
            Self::Combine(v) => v.iter().map(one).collect(),
        }
    }

    /// Whether it runs over the samplesheet `table`.
    pub fn uses(&self, table: &Name) -> bool {
        self.levels().iter().any(|l| l.table.is(table))
    }
}

/// One table a step runs over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Over {
    /// Once per value of the table's key column.
    Table(TableRef),
    Rows(OverRows),
}

/// A table to run over: a samplesheet by its name, or
/// `steps.<step>.outputs.<output>`, a table that a step makes while running
/// (ARCHITECTURE.md §4.5).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum TableRef {
    Sheet(Name),
    Made { step: Name, output: Name },
}

impl TableRef {
    /// The samplesheet's name, if it is one.
    pub fn sheet(&self) -> Option<&Name> {
        match self {
            Self::Sheet(n) => Some(n),
            Self::Made { .. } => None,
        }
    }

    /// Whether it is the samplesheet `table`.
    pub fn is(&self, table: &Name) -> bool {
        self.sheet() == Some(table)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid table {0:?}: expected a samplesheet's name or `steps.<step>.outputs.<output>`")]
pub struct InvalidTableRef(String);

impl TryFrom<String> for TableRef {
    type Error = InvalidTableRef;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        let err = || InvalidTableRef(s.clone());
        let Some(rest) = s.strip_prefix("steps.") else {
            return Ok(Self::Sheet(s.parse().map_err(|_| err())?));
        };
        let (step, output) = rest.split_once(".outputs.").ok_or_else(err)?;
        Ok(Self::Made {
            step: step.parse().map_err(|_| err())?,
            output: output.parse().map_err(|_| err())?,
        })
    }
}

impl fmt::Display for TableRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sheet(n) => write!(f, "{n}"),
            Self::Made { step, output } => write!(f, "steps.{step}.outputs.{output}"),
        }
    }
}

impl From<TableRef> for String {
    fn from(t: TableRef) -> Self {
        t.to_string()
    }
}

crate::string_schema!(
    TableRef,
    "TableRef",
    "^([A-Za-z_][A-Za-z0-9_]{0,63}|steps\\.[A-Za-z_][A-Za-z0-9_]*\\.outputs\\.[A-Za-z_][A-Za-z0-9_]*)$",
    "A samplesheet's name, or `steps.<step>.outputs.<output>` for a table that a step makes."
);

/// A table, the columns whose values make one task, and the rows kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverRows {
    pub table: TableRef,
    /// One task per distinct combination of these columns' values, such as
    /// `["sample", "lane"]`. Defaults to the table's key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per: Vec<Name>,
    /// Only the tasks whose rows have these values, such as `status: "1"`.
    #[serde(default, rename = "where", skip_serializing_if = "BTreeMap::is_empty")]
    pub only: BTreeMap<Name, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Variants {
    /// `row.<column>` or `settings.<name>`; its value selects a case.
    pub by: String,
    pub cases: BTreeMap<String, VariantCase>,
}

/// Overrides for one variant. `command` replaces the step's; `inputs`,
/// `outputs` and `params` are merged into the step's, entry by entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VariantCase {
    #[serde(default)]
    pub command: Option<CommandTemplate>,
    #[serde(default)]
    pub inputs: BTreeMap<Name, StepInput>,
    #[serde(default)]
    pub outputs: BTreeMap<Name, OutputDecl>,
    #[serde(default)]
    pub params: BTreeMap<Name, ParamValue>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// An ordinary task.
    #[default]
    Task,
    /// A task whose single output is a `DecisionRecord`.
    Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SpecEnv {
    /// Run in a container. `image` may be a tag; resolution pins it to a digest.
    Container { image: String },
    /// Run in a container built from a pixi folder: the folder, relative to
    /// the spec's, holding `pixi.toml` and `pixi.lock`. The lock is installed
    /// as it is, and the image is pinned like any other.
    Pixi(String),
    /// Run as a host process. Not hermetic; intended for tests.
    Process {},
}

/// The command a task runs, with `{params.X}`, `{inputs.X}` and `{outputs.X}`
/// placeholders. `{{` and `}}` are literal braces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandTemplate {
    /// Executed directly, without a shell.
    Argv(Vec<String>),
    /// Run by `/bin/sh -eu`. The step fails as soon as a command fails,
    /// including any tool in a pipe. Write `|| true` after one that may fail.
    Script(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StepInput {
    pub from: InputRef,
    /// Path under `in/`. For a list input it must contain `{key}` or `{i}`.
    /// Defaults to the input's name (`<name>/{i}` or `<name>/{key}` for lists).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_as: Option<String>,
    /// For `row.<column>` inputs: an empty list omits the input instead of
    /// failing.
    /// Also for a step that was left out, or an optional file that nobody
    /// gave.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// What to take when `from` is an optional file that nobody gave, or
    /// comes from a step that was left out (ARCHITECTURE.md §4.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otherwise: Option<InputRef>,
    /// For a step output: the columns whose values its tasks must share
    /// with this task, instead of the columns that step runs once per,
    /// such as `["patient"]` for a tumour's normal.
    #[serde(default, rename = "match", skip_serializing_if = "Vec::is_empty")]
    pub matching: Vec<Name>,
    /// For a step output: only its tasks whose rows have these values.
    #[serde(default, rename = "where", skip_serializing_if = "BTreeMap::is_empty")]
    pub only: BTreeMap<Name, String>,
}

/// Where a step input comes from:
///
/// - `inputs.<name>`: a source input;
/// - `tables.<name>`: a whole samplesheet, the file the run was started with;
/// - `row.<column>`: the files a table column names for this instance (a list);
/// - `steps.<step>.outputs.<name>`: that step's output (the instance with the
///   same key, if both steps fan out over the same table);
/// - `steps.<step>[*].outputs.<name>`: every instance's output (a list);
/// - `steps.<step>[<key>].outputs.<name>`: one instance's output.
///
/// A step output may be followed by `/<path>` to take a file inside a
/// directory output.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum InputRef {
    Source(Name),
    Table(Name),
    Row(Name),
    StepOutput {
        step: Name,
        select: Select,
        output: Name,
        path: Option<RelPath>,
    },
}

/// Which instances of a fanned-out step an input refers to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Select {
    /// The instance with the same key (or the only one).
    Same,
    /// Every instance, as a list sorted by key.
    All,
    /// The instance with this key.
    Key(crate::Key),
}

#[derive(Debug, thiserror::Error)]
#[error(
    "invalid input reference {0:?}: expected `inputs.<name>`, `tables.<name>`, `row.<column>` or \
     `steps.<step>[*|<key>]?.outputs.<name>[/<path>]`"
)]
pub struct InvalidInputRef(String);

/// Splits `<output>[/<path>]` after `.outputs.`.
pub(crate) fn parse_output_path(rest: &str) -> Option<(Name, Option<RelPath>)> {
    let (out, path) = match rest.split_once('/') {
        Some((o, p)) => (o, Some(p.parse().ok()?)),
        None => (rest, None),
    };
    Some((out.parse().ok()?, path))
}

impl FromStr for InputRef {
    type Err = InvalidInputRef;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || InvalidInputRef(s.to_owned());
        if let Some(name) = s.strip_prefix("inputs.") {
            return Ok(Self::Source(name.parse().map_err(|_| err())?));
        }
        if let Some(name) = s.strip_prefix("tables.") {
            return Ok(Self::Table(name.parse().map_err(|_| err())?));
        }
        if let Some(col) = s.strip_prefix("row.") {
            return Ok(Self::Row(col.parse().map_err(|_| err())?));
        }
        let rest = s.strip_prefix("steps.").ok_or_else(err)?;
        let (step, select, rest) = match rest.find(['.', '[']) {
            Some(i) if rest.as_bytes()[i] == b'[' => {
                let close = rest.find(']').ok_or_else(err)?;
                let sel = &rest[i + 1..close];
                let select = if sel == "*" {
                    Select::All
                } else {
                    Select::Key(sel.parse().map_err(|_| err())?)
                };
                (&rest[..i], select, &rest[close + 1..])
            }
            Some(i) => (&rest[..i], Select::Same, &rest[i..]),
            None => return Err(err()),
        };
        let rest = rest.strip_prefix(".outputs.").ok_or_else(err)?;
        let (output, path) = parse_output_path(rest).ok_or_else(err)?;
        Ok(Self::StepOutput {
            step: step.parse().map_err(|_| err())?,
            select,
            output,
            path,
        })
    }
}

impl TryFrom<String> for InputRef {
    type Error = InvalidInputRef;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl fmt::Display for InputRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(n) => write!(f, "inputs.{n}"),
            Self::Table(n) => write!(f, "tables.{n}"),
            Self::Row(c) => write!(f, "row.{c}"),
            Self::StepOutput {
                step,
                select,
                output,
                path,
            } => {
                write!(f, "steps.{step}")?;
                match select {
                    Select::Same => {}
                    Select::All => f.write_str("[*]")?,
                    Select::Key(k) => write!(f, "[{k}]")?,
                }
                write!(f, ".outputs.{output}")?;
                if let Some(p) = path {
                    write!(f, "/{p}")?;
                }
                Ok(())
            }
        }
    }
}

impl From<InputRef> for String {
    fn from(r: InputRef) -> Self {
        r.to_string()
    }
}

crate::string_schema!(
    InputRef,
    "InputRef",
    "^(inputs\\.[A-Za-z_][A-Za-z0-9_]*|tables\\.[A-Za-z_][A-Za-z0-9_]*|row\\.[A-Za-z_][A-Za-z0-9_]*|steps\\.[A-Za-z_][A-Za-z0-9_]*(\\[(\\*|[A-Za-z0-9_.-]+)\\])?\\.outputs\\.[A-Za-z_][A-Za-z0-9_]*(/.+)?)$",
    "`inputs.<name>`, `tables.<name>` (the whole samplesheet the run was started with), \
     `row.<column>` or `steps.<step>[*|<key>]?.outputs.<name>[/<path>]`."
);

/// A param value. Floats are deliberately unsupported (ARCHITECTURE.md §3.2):
/// pass decimals as strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ParamValue {
    Bool(bool),
    Int(i64),
    Str(String),
    /// Each item is an argument of its own.
    List(Vec<String>),
}

impl ParamValue {
    /// The value as text, such as for a message or a path.
    pub fn render(&self) -> String {
        self.words().join(" ")
    }

    /// The arguments that it is in a command: one, or one for each item of
    /// a list.
    pub fn words(&self) -> Vec<String> {
        match self {
            Self::Bool(b) => vec![b.to_string()],
            Self::Int(i) => vec![i.to_string()],
            Self::Str(s) => vec![s.clone()],
            Self::List(items) => items.clone(),
        }
    }
}

impl<'de> Deserialize<'de> for ParamValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = ParamValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, integer, boolean or list of strings")
            }
            fn visit_bool<E>(self, v: bool) -> Result<ParamValue, E> {
                Ok(ParamValue::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<ParamValue, E> {
                Ok(ParamValue::Int(v))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<ParamValue, E> {
                i64::try_from(v)
                    .map(ParamValue::Int)
                    .map_err(|_| E::custom("integer param out of range for i64"))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<ParamValue, E> {
                Err(E::custom(
                    "floating-point params are not allowed; pass decimals as strings",
                ))
            }
            fn visit_str<E>(self, v: &str) -> Result<ParamValue, E> {
                Ok(ParamValue::Str(v.to_owned()))
            }
            fn visit_string<E>(self, v: String) -> Result<ParamValue, E> {
                Ok(ParamValue::Str(v))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<ParamValue, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(ParamValue::List(items))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputDecl {
    /// Path under `out/`.
    pub path: RelPath,
    #[serde(default)]
    pub kind: OutputKind,
    #[serde(default)]
    pub determinism: Determinism,
    /// The file is a table that other steps run over: they are planned from
    /// its rows when this step finishes (ARCHITECTURE.md §4.5). Never part
    /// of task identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<MadeTable>,
    /// The file is a result to keep and show, even if a later step reads it.
    /// Without this, a run's results are the files that no later step read
    /// (ARCHITECTURE.md §16.9). Never part of task identity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub result: bool,
}

/// The columns of a CSV table that a step makes while running, and how many
/// rows it may have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MadeTable {
    /// Column that names the tasks. Each row needs its own value.
    pub key: Name,
    /// Columns naming files or folders that the same step made, relative to
    /// the table's own folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Name>,
    /// The other columns that steps may read, such as `species`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Name>,
    /// The step fails if the table has more rows than this. Without it,
    /// elrio can't say before the run how many tasks there may be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u32>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    #[default]
    File,
    Dir,
}

/// How an output's reproducibility is judged (ARCHITECTURE.md §8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Determinism {
    /// Byte-identical across runs.
    #[default]
    BitExact,
    /// Identical after applying the named normaliser.
    Normalised { normaliser: NormaliserId },
}

/// `<name>@<version>`, e.g. `vcf_header@1`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NormaliserId {
    pub name: Name,
    pub version: u32,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid normaliser id {0:?}: expected `<name>@<version>`")]
pub struct InvalidNormaliserId(String);

impl TryFrom<String> for NormaliserId {
    type Error = InvalidNormaliserId;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        let err = || InvalidNormaliserId(s.clone());
        let (name, version) = s.split_once('@').ok_or_else(err)?;
        Ok(Self {
            name: name.parse().map_err(|_| err())?,
            version: version.parse().map_err(|_| err())?,
        })
    }
}

impl From<NormaliserId> for String {
    fn from(n: NormaliserId) -> Self {
        format!("{}@{}", n.name, n.version)
    }
}

crate::string_schema!(
    NormaliserId,
    "NormaliserId",
    "^[A-Za-z_][A-Za-z0-9_]*@[0-9]+$",
    "Normaliser name and version, `<name>@<version>`."
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    #[serde(default = "default_cpus")]
    pub cpus: u32,
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u64,
}

fn default_cpus() -> u32 {
    1
}

fn default_memory_mb() -> u64 {
    1024
}

impl Default for Resources {
    fn default() -> Self {
        Self {
            cpus: default_cpus(),
            memory_mb: default_memory_mb(),
        }
    }
}

/// When a step runs: one condition, or a list that must all hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum When {
    One(Condition),
    All(Vec<Condition>),
}

impl When {
    pub fn all(&self) -> &[Condition] {
        match self {
            Self::One(c) => std::slice::from_ref(c),
            Self::All(all) => all,
        }
    }
}

// By hand, because serde's own would say only that nothing matched.
impl<'de> Deserialize<'de> for When {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let read = match v.is_array() {
            true => serde_json::from_value(v).map(Self::All),
            false => serde_json::from_value(v).map(Self::One),
        };
        read.map_err(serde::de::Error::custom)
    }
}

/// What must hold: the value of a setting, known before the run, or of a
/// decision made during it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// The decision step whose recorded value is tested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Name>,
    /// The setting whose value is tested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<Name>,
    pub equals: ParamValue,
}

/// A decision that a step waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionGate {
    pub decision: Name,
    pub equals: String,
}

/// The single output of a decision step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionRecord {
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn params_reject_floats() {
        let ok: Vec<ParamValue> = serde_json::from_value(json!([true, 3, "x"])).unwrap();
        assert_eq!(
            ok,
            vec![
                ParamValue::Bool(true),
                ParamValue::Int(3),
                ParamValue::Str("x".into())
            ]
        );
        let err = serde_json::from_value::<ParamValue>(json!(1.5)).unwrap_err();
        assert!(err.to_string().contains("floating-point"));
    }

    #[test]
    fn input_refs() {
        for ok in [
            "steps.gen.outputs.out",
            "inputs.reads",
            "row.fastq_1",
            "tables.samples",
            "steps.salmon[*].outputs.sf",
            "steps.salmon[WT.1-a].outputs.quant",
            "steps.salmon.outputs.quant/aux_info/meta.json",
            "steps.salmon[*].outputs.quant/quant.sf",
        ] {
            let r: InputRef = ok.parse().unwrap();
            assert_eq!(r.to_string(), ok);
        }
        let r: InputRef = "steps.s[*].outputs.q/x.sf".parse().unwrap();
        assert!(matches!(
            r,
            InputRef::StepOutput {
                select: Select::All,
                path: Some(_),
                ..
            }
        ));
        for bad in [
            "inputs",
            "steps.a.out",
            "inputs.a.b",
            "tables.samples.group",
            "steps.a.outputs.1",
            "steps.a[].outputs.o",
            "steps.a[*.outputs.o",
            "steps.a.outputs.o/../x",
        ] {
            assert!(bad.parse::<InputRef>().is_err(), "{bad}");
        }
    }

    #[test]
    fn spec_rejects_unknown_fields() {
        let v = json!({"scheme": 1, "steps": {}, "stpes": {}});
        assert!(serde_json::from_value::<Spec>(v).is_err());
    }

    #[test]
    fn a_long_or_tricky_description_is_shown_short_and_in_order() {
        assert_eq!(shown(Some(" \n\t")), None);
        assert_eq!(shown(Some("a\u{202e}b \u{2066}c")).unwrap(), "ab c");
        let long = "é".repeat(SHOWN + 1);
        let s = shown(Some(&long)).unwrap();
        assert_eq!(s.chars().count(), SHOWN + 1);
        assert!(s.ends_with("é…"));
        let fits = "é".repeat(SHOWN);
        assert_eq!(shown(Some(&fits)).unwrap(), fits);
    }
}
