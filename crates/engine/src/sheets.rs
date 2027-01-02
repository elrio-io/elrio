//! Built samplesheets (ARCHITECTURE.md §15): the columns a samplesheet
//! needs, and rows paired from a folder of FASTQ files by their names.

use std::collections::BTreeMap;

use core_types::Name;
use core_types::spec::{
    CommandTemplate, ForEach, InputRef, OutputDecl, ParamValue, Spec, SpecStep, StepInput,
    TableRef, TableSpec,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColumnKind {
    /// The sample's name.
    Key,
    /// A file, such as `fastq_1`.
    File,
    /// Anything else a step reads, such as `strandedness`.
    Value,
}

/// One column of a samplesheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SheetColumn {
    pub name: Name,
    pub kind: ColumnKind,
    /// The only values the pipeline accepts, when it limits them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// What a form fills in for every row, for the person to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill: Option<String>,
}

/// A row's files, paired from a folder, with the key they suggest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairedRow {
    pub key: String,
    /// One per file column, in order.
    pub files: Vec<String>,
}

/// A table built from an S3 folder (`GET /api/v1/tables/from-folder`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BuiltTable {
    /// The launch option it is for, such as `samplesheet`.
    pub option: String,
    pub table: Name,
    pub location: String,
    pub columns: Vec<SheetColumn>,
    pub rows: Vec<PairedRow>,
    /// Files that made no row, such as a first read without its second.
    pub unpaired: Vec<String>,
}

/// The columns of `table`: its key, its file columns, then every other
/// column the spec reads or limits, by name. A column may take only the
/// values its table `accepts`, or else, when a one-column `lookup` reads it,
/// that lookup's keys.
pub fn columns(spec: &Spec, table: &Name) -> Vec<SheetColumn> {
    use core_types::spec::Derived;
    let Some(t) = spec.tables.get(table) else {
        return Vec::new();
    };
    let column = |name: &Name, kind| SheetColumn {
        name: name.clone(),
        kind,
        choices: Vec::new(),
        prefill: None,
    };
    let mut out = vec![column(&t.key, ColumnKind::Key)];
    out.extend(t.files.iter().map(|f| column(f, ColumnKind::File)));
    let mut read: BTreeMap<Name, Vec<String>> = BTreeMap::new();
    for derived in t.columns.values() {
        match derived {
            Derived::Lookup { columns, map } => {
                for c in columns {
                    let choices = read.entry(c.clone()).or_default();
                    if columns.len() == 1 {
                        *choices = map.keys().cloned().collect();
                    }
                }
            }
            Derived::IfPresent { column, .. } | Derived::Count { column } => {
                read.entry(column.clone()).or_default();
            }
        }
    }
    // What a step that runs over this table reads, unless another table it
    // runs over has that column: `{row.<name>}`, and the columns it runs
    // once per, keeps rows by or matches another step's tasks by.
    let this = TableRef::Sheet(table.clone());
    for step in spec.steps.values() {
        let levels = step.for_each.as_ref().map(ForEach::levels);
        for level in levels.iter().flatten().filter(|l| l.table.is(table)) {
            for col in level.per.iter().chain(level.only.keys()) {
                read.entry(col.clone()).or_default();
            }
        }
        let mut reads = |step: &SpecStep, col: Name| {
            if reads_from(spec, step, &this, &col) {
                read.entry(col).or_default();
            }
        };
        for col in row_columns(step) {
            reads(step, col);
        }
        for input in inputs_of(step) {
            let both = [Some(&input.from), input.otherwise.as_ref()];
            let from = both.into_iter().flatten().find_map(|f| match f {
                InputRef::StepOutput { step, .. } => Some(step),
                _ => None,
            });
            let Some(from) = from else {
                continue;
            };
            // Both tasks must have a column that they are matched by. An
            // input's `where` picks among the other step's tasks.
            for col in &input.matching {
                reads(step, col.clone());
            }
            if let Some(from) = spec.steps.get(from) {
                for col in input.matching.iter().chain(input.only.keys()) {
                    reads(from, col.clone());
                }
            }
        }
    }
    for (name, values) in &t.accepts {
        read.insert(name.clone(), values.clone());
    }
    for (name, choices) in read {
        let known = name == t.key || t.files.contains(&name) || t.columns.contains_key(&name);
        if !known {
            out.push(SheetColumn {
                prefill: t.prefill.get(&name).cloned(),
                name,
                kind: ColumnKind::Value,
                choices,
            });
        }
    }
    out
}

/// A step's inputs, with those of each of its variants.
fn inputs_of(step: &SpecStep) -> impl Iterator<Item = &StepInput> {
    let cases = step.variants.iter().flat_map(|v| v.cases.values());
    step.inputs
        .values()
        .chain(cases.flat_map(|c| c.inputs.values()))
}

/// The columns that resolving `step` reads as `row.<column>`: a variant's
/// choice, an input, and `{row.<column>}` wherever it is filled in. The same
/// letters elsewhere, such as R's `row.names=FALSE`, are the tool's own.
fn row_columns(step: &SpecStep) -> Vec<Name> {
    let mut out: Vec<Name> = Vec::new();
    let command = |c: &Option<CommandTemplate>, out: &mut Vec<Name>| match c {
        Some(CommandTemplate::Argv(args)) => {
            for a in args {
                out.extend(placeholders(a, true));
            }
        }
        Some(CommandTemplate::Script(script)) => out.extend(placeholders(script, true)),
        None => {}
    };
    let values = |params: &BTreeMap<Name, ParamValue>,
                  outputs: &BTreeMap<Name, OutputDecl>,
                  out: &mut Vec<Name>| {
        for p in params.values() {
            match p {
                ParamValue::Str(s) => out.extend(placeholders(s, false)),
                ParamValue::List(items) => {
                    out.extend(items.iter().flat_map(|s| placeholders(s, false)));
                }
                ParamValue::Bool(_) | ParamValue::Int(_) => {}
            }
        }
        for o in outputs.values() {
            out.extend(placeholders(o.path.as_str(), false));
        }
    };
    command(&step.command, &mut out);
    values(&step.params, &step.outputs, &mut out);
    if let Some(v) = &step.variants {
        out.extend(v.by.strip_prefix("row.").and_then(|c| c.parse().ok()));
        for case in v.cases.values() {
            command(&case.command, &mut out);
            values(&case.params, &case.outputs, &mut out);
        }
    }
    for input in inputs_of(step) {
        for from in std::iter::once(&input.from).chain(&input.otherwise) {
            if let InputRef::Row(col) = from {
                out.push(col.clone());
            }
        }
        if let Some(s) = &input.stage_as {
            out.extend(placeholders(s, false));
        }
    }
    out
}

/// The columns named as `{row.<column>}` in `s`. In a command, `{{` is a
/// brace and starts no placeholder, as when it is filled in.
fn placeholders(s: &str, command: bool) -> Vec<Name> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find('{') {
        let after = &rest[start..];
        if command && after.starts_with("{{") {
            rest = &after[2..];
            continue;
        }
        let Some(end) = after.find('}') else { break };
        out.extend(
            after[1..end]
                .strip_prefix("row.")
                .and_then(|c| c.parse().ok()),
        );
        rest = &after[end + 1..];
    }
    out
}

/// What is wrong with a table of `spec` whatever its samplesheet, so that no
/// run could start. Checked when a version is added to the catalogue.
pub fn wrong_table(spec: &Spec) -> Option<String> {
    spec.tables.iter().find_map(|(name, table)| {
        accepts_problem(table).map(|problem| format!("table {name}: {problem}"))
    })
}

/// What is wrong with a table's own `accepts` or `prefill`, whatever the
/// samplesheet.
pub(crate) fn accepts_problem(table: &TableSpec) -> Option<String> {
    let accepts = table.accepts.iter().find_map(|(col, values)| {
        if table.files.contains(col) {
            Some(format!("accepts: {col} is a file column"))
        } else if table.columns.contains_key(col) {
            Some(format!("accepts: {col} is a derived column"))
        } else if values.is_empty() {
            Some(format!("accepts: {col} has no values"))
        } else {
            None
        }
    });
    accepts.or_else(|| {
        if !table.prefill.is_empty() && table.from_folder.is_none() {
            return Some("prefill: only a table with from_folder uses it".to_owned());
        }
        table.prefill.iter().find_map(|(col, value)| {
            if *col == table.key {
                return Some(format!("prefill: {col} is the key column"));
            }
            match table.accepts.get(col) {
                None => Some(format!("prefill: accepts doesn't list {col}")),
                Some(values) if !values.contains(value) => Some(format!(
                    "prefill: {col} starts with {value:?}, which accepts doesn't list"
                )),
                Some(_) => None,
            }
        })
    })
}

/// What is wrong with a row's `value` in `col`, if the table does not
/// accept it. `line` is the row's line in the samplesheet.
pub(crate) fn not_accepted(
    table: &TableSpec,
    key: &str,
    col: &Name,
    value: &str,
    line: u64,
) -> Option<String> {
    let values = table.accepts.get(col)?;
    if values.iter().any(|v| v == value) {
        return None;
    }
    let has = if value.is_empty() {
        format!("no {col}")
    } else {
        format!("{col} {value:?}")
    };
    let shown: Vec<&str> = values
        .iter()
        .map(|v| if v.is_empty() { "nothing" } else { v })
        .collect();
    let wanted = match shown.as_slice() {
        [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => shown.concat(),
    };
    Some(format!(
        "{key} has {has} on line {line} of the samplesheet, but this pipeline accepts only {wanted}"
    ))
}

/// Whether `row.<column>` in `step` reads `table`: the step runs over it,
/// and it is the table its spec gives that column, or the first table the
/// step runs over when none does.
pub(crate) fn reads_from(spec: &Spec, step: &SpecStep, table: &TableRef, column: &Name) -> bool {
    let Some(for_each) = &step.for_each else {
        return false;
    };
    let levels = for_each.levels();
    let knows = |t: &TableRef| match t {
        TableRef::Sheet(t) => spec.tables.get(t).is_some_and(|t| {
            t.key == *column || t.files.contains(column) || t.columns.contains_key(column)
        }),
        TableRef::Made { step, output } => {
            crate::made::declared(spec, step, output).is_some_and(|t| {
                t.key == *column || t.files.contains(column) || t.values.contains(column)
            })
        }
    };
    match levels.iter().find(|l| knows(&l.table)) {
        Some(owner) => owner.table == *table,
        // A table that a step makes names all of its columns.
        None => levels
            .iter()
            .find(|l| l.table.sheet().is_some())
            .is_some_and(|l| l.table == *table),
    }
}

/// Whether a file's name says that it holds FASTQ reads.
pub fn is_fastq(name: &str) -> bool {
    fastq_stem(name).is_some()
}

/// A FASTQ file's name without its extension, or `None` if it is not one.
fn fastq_stem(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    [".fastq.gz", ".fq.gz", ".fastq", ".fq"]
        .iter()
        .find(|ext| lower.ends_with(*ext))
        .map(|ext| &name[..name.len() - ext.len()])
}

/// Splits a stem into what names its pair and its read number:
/// `S4_S4_L001_R1_001` is (`S4_S4_L001`, 1).
fn read_of(stem: &str) -> Option<(&str, u8)> {
    let stem = stem.strip_suffix("_001").unwrap_or(stem);
    for (token, read) in [("_R1", 1), ("_R2", 2), ("_1", 1), ("_2", 2)] {
        if let Some(base) = stem.strip_suffix(token) {
            return Some((base, read));
        }
    }
    None
}

/// The sample a pair belongs to: without a trailing lane (`_L001`) and
/// sample number (`_S4`).
fn sample_of(base: &str) -> &str {
    let base = strip_tag(base, 'L', Some(3));
    strip_tag(base, 'S', None)
}

/// `s` without a trailing `_<prefix><digits>`, such as `_L001`.
fn strip_tag(s: &str, prefix: char, digits: Option<usize>) -> &str {
    let Some(i) = s.rfind('_') else { return s };
    let mut chars = s[i + 1..].chars();
    let ok = chars.next() == Some(prefix) && {
        let rest = chars.as_str();
        !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
            && digits.is_none_or(|n| rest.len() == n)
    };
    if ok && i > 0 { &s[..i] } else { s }
}

/// Pairs FASTQ files (by location) into rows for `file_columns` file
/// columns; returns the rows and the files that made none. Files that are
/// not FASTQ are left out.
pub fn pair(files: &[String], file_columns: usize) -> (Vec<PairedRow>, Vec<String>) {
    let name = |l: &str| l.rsplit('/').next().unwrap_or(l).to_owned();
    let fastq: Vec<(&String, String)> = files
        .iter()
        .filter_map(|l| {
            let n = name(l);
            fastq_stem(&n).map(|s| (l, s.to_owned()))
        })
        .collect();
    let mut rows = Vec::new();
    let mut unpaired = Vec::new();
    match file_columns {
        1 => {
            for (location, stem) in &fastq {
                let base = read_of(stem).map_or(stem.as_str(), |(b, _)| b);
                rows.push((
                    sample_of(base).to_owned(),
                    name(location),
                    vec![(*location).clone()],
                ));
            }
        }
        2 => {
            // By what names each pair: its first and second read.
            let mut pairs: BTreeMap<&str, [Option<&String>; 2]> = BTreeMap::new();
            for (location, stem) in &fastq {
                match read_of(stem) {
                    Some((base, read)) => {
                        let slot = &mut pairs.entry(base).or_default()[usize::from(read - 1)];
                        match slot {
                            Some(_) => unpaired.push((*location).clone()),
                            None => *slot = Some(location),
                        }
                    }
                    None => unpaired.push((*location).clone()),
                }
            }
            for (base, reads) in pairs {
                match reads {
                    [Some(r1), Some(r2)] => rows.push((
                        sample_of(base).to_owned(),
                        base.to_owned(),
                        vec![r1.clone(), r2.clone()],
                    )),
                    [a, b] => unpaired.extend(a.into_iter().chain(b).cloned()),
                }
            }
        }
        _ => unpaired.extend(fastq.iter().map(|(l, _)| (*l).clone())),
    }
    rows.sort();
    unpaired.sort();
    let rows = rows
        .into_iter()
        .map(|(key, _, files)| PairedRow { key, files })
        .collect();
    (rows, unpaired)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(key: &str, files: &[&str]) -> PairedRow {
        PairedRow {
            key: key.to_owned(),
            files: files.iter().map(|f| format!("s3://lab/b/{f}")).collect(),
        }
    }

    fn in_folder(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| format!("s3://lab/b/{n}")).collect()
    }

    #[test]
    fn fastq_files_in_a_folder_are_paired_into_rows() {
        let files = in_folder(&[
            "SRX1603392_T1_R1.fastq.gz",
            "SRX1603392_T1_R2.fastq.gz",
            "S4_S4_L002_R2_001.fastq.gz",
            "S4_S4_L001_R1_001.fastq.gz",
            "S4_S4_L001_R2_001.fastq.gz",
            "S4_S4_L002_R1_001.fastq.gz",
            "C1_1.fq.gz",
            "C1_2.fq.gz",
            "D1_R1.fastq.gz",
            "notes.txt",
            "plain.fastq",
        ]);
        let (rows, unpaired) = pair(&files, 2);
        assert_eq!(
            rows,
            vec![
                row("C1", &["C1_1.fq.gz", "C1_2.fq.gz"]),
                row(
                    "S4",
                    &["S4_S4_L001_R1_001.fastq.gz", "S4_S4_L001_R2_001.fastq.gz"]
                ),
                row(
                    "S4",
                    &["S4_S4_L002_R1_001.fastq.gz", "S4_S4_L002_R2_001.fastq.gz"]
                ),
                row(
                    "SRX1603392_T1",
                    &["SRX1603392_T1_R1.fastq.gz", "SRX1603392_T1_R2.fastq.gz"]
                ),
            ]
        );
        // Not FASTQ: left out. FASTQ with no mate, or no read number: listed.
        assert_eq!(unpaired, in_folder(&["D1_R1.fastq.gz", "plain.fastq"]));
        // One file column: every FASTQ file is a row.
        let (rows, unpaired) = pair(&in_folder(&["b.fq", "a_R1_001.fastq.gz", "x.txt"]), 1);
        assert_eq!(
            rows,
            vec![row("a", &["a_R1_001.fastq.gz"]), row("b", &["b.fq"])]
        );
        assert!(unpaired.is_empty());
        // Three file columns cannot be paired by name.
        let (rows, unpaired) = pair(&in_folder(&["a_R1.fq", "a_R2.fq"]), 3);
        assert!(rows.is_empty());
        assert_eq!(unpaired, in_folder(&["a_R1.fq", "a_R2.fq"]));
    }

    #[test]
    fn a_samplesheets_columns_include_the_ones_a_step_runs_once_per_or_keeps_rows_by() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": {
                "samples": { "key": "sample", "files": ["reads"] },
                "regions": { "key": "region", "files": ["bed"] }
            },
            "steps": {
                "by_region": {
                    "for_each": [
                        { "table": "samples", "per": ["sample", "lane"], "where": { "status": "1" } },
                        "regions"
                    ],
                    "env": { "process": {} },
                    "command": { "argv": ["toytool", "{params.p}"] },
                    "inputs": { "bed": { "from": "row.bed" }, "r": { "from": "row.reads" } },
                    "params": { "p": "{row.patient}" },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }))
        .unwrap();
        let names = |t: &str| -> Vec<String> {
            columns(&spec, &t.parse().unwrap())
                .into_iter()
                .map(|c| c.name.to_string())
                .collect()
        };
        // `bed` is the regions table's, so the samplesheet does not need it.
        assert_eq!(
            names("samples"),
            ["sample", "reads", "lane", "patient", "status"]
        );
        // A column no table names is asked of the first.
        assert_eq!(names("regions"), ["region", "bed"]);
    }

    #[test]
    fn a_samplesheets_columns_include_the_ones_steps_are_matched_by() {
        let example = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/variants/pipeline.json"
        );
        let spec: Spec = serde_json::from_slice(&std::fs::read(example).unwrap()).unwrap();
        let names: Vec<String> = columns(&spec, &"samples".parse().unwrap())
            .into_iter()
            .map(|c| c.name.to_string())
            .collect();
        assert_eq!(names, ["sample", "fastq", "lane", "patient", "status"]);
    }

    #[test]
    fn a_samplesheets_columns_include_the_ones_an_input_keeps_another_steps_tasks_by() {
        let step = |inputs| {
            json!({
                "for_each": "samples",
                "env": { "process": {} },
                "command": { "argv": ["toytool"] },
                "inputs": inputs,
                "outputs": { "out": { "path": "out.txt" } }
            })
        };
        let mut all = step(json!({
            "normals": { "from": "steps.one[*].outputs.out", "where": { "tissue": "normal" } }
        }));
        // It runs once, so the column can only be the other step's.
        all.as_object_mut().unwrap().remove("for_each");
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample" } },
            "steps": { "one": step(json!({})), "all": all }
        }))
        .unwrap();
        let names: Vec<String> = columns(&spec, &"samples".parse().unwrap())
            .into_iter()
            .map(|c| c.name.to_string())
            .collect();
        assert_eq!(names, ["sample", "tissue"]);
    }

    #[test]
    fn a_samplesheets_columns_leave_out_words_of_a_script() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "files": ["reads"] } },
            "steps": {
                "norm": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "variants": { "by": "row.mode", "cases": { "fast": {
                        "command": { "script": "write.csv(d, row.names=FALSE); cp arrow.parquet {outputs.out}; awk '{{row.x}}' {row.chip}" },
                        "inputs": { "bed": { "from": "row.reads", "stage_as": "{row.lane}.bed" } }
                    } } },
                    "params": { "why": "in row.order", "batch": "{row.batch}" },
                    "outputs": { "out": { "path": "{row.plate}.txt" } }
                }
            }
        }))
        .unwrap();
        let names: Vec<String> = columns(&spec, &"samples".parse().unwrap())
            .into_iter()
            .map(|c| c.name.to_string())
            .collect();
        assert_eq!(
            names,
            ["sample", "reads", "batch", "chip", "lane", "mode", "plate"]
        );
    }

    #[test]
    fn a_column_says_which_value_a_form_starts_with() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": {
                "key": "sample",
                "accepts": { "status": ["0", "1"], "strandedness": ["auto", "reverse"] },
                "prefill": { "strandedness": "auto" }
            } },
            "steps": {}
        }))
        .unwrap();
        let got = columns(&spec, &"samples".parse().unwrap());
        let prefill: Vec<Option<&str>> = got.iter().map(|c| c.prefill.as_deref()).collect();
        // The key, status, strandedness. Nothing is guessed for status.
        assert_eq!(prefill, [None, None, Some("auto")]);
    }

    #[test]
    fn a_column_offers_the_values_its_pipeline_accepts() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "accepts": { "status": ["0", "1"] } } },
            "steps": {}
        }))
        .unwrap();
        let got = columns(&spec, &"samples".parse().unwrap());
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].name.as_str(), "status");
        assert_eq!(got[1].choices, ["0", "1"]);
    }

    #[test]
    fn a_samplesheets_columns_include_the_ones_its_steps_read() {
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": {
                "samples": {
                    "key": "sample",
                    "files": ["fastq_1", "fastq_2"],
                    "columns": {
                        "libtype": { "lookup": { "columns": ["strandedness"], "map": { "reverse": "ISR", "forward": "ISF" } } },
                        "both": { "lookup": { "columns": ["strandedness", "kit"], "map": { "reverse|a": "x" } } }
                    }
                }
            },
            "steps": {
                "quant": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "argv": ["salmon", "{params.lib}", "{params.batch}"] },
                    "inputs": { "r1": { "from": "row.fastq_1" } },
                    "params": { "lib": "{row.libtype}", "batch": "{row.batch}" },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }))
        .unwrap();
        let got: Vec<(String, ColumnKind, Vec<String>)> =
            columns(&spec, &"samples".parse().unwrap())
                .into_iter()
                .map(|c| (c.name.to_string(), c.kind, c.choices))
                .collect();
        let s = |x: &str| x.to_owned();
        assert_eq!(
            got,
            vec![
                (s("sample"), ColumnKind::Key, vec![]),
                (s("fastq_1"), ColumnKind::File, vec![]),
                (s("fastq_2"), ColumnKind::File, vec![]),
                // Read by a step; a derived column (libtype) is not asked for.
                (s("batch"), ColumnKind::Value, vec![]),
                (s("kit"), ColumnKind::Value, vec![]),
                (
                    s("strandedness"),
                    ColumnKind::Value,
                    vec![s("forward"), s("reverse")]
                ),
            ]
        );
    }
}
