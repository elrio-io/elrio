//! Launch checks (ARCHITECTURE.md §15): what can be told about a launch's
//! inputs from their names and sizes alone, before it is resolved. Every
//! problem is collected, so that a form can show each next to its field.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use core_types::Name;
use core_types::exec::RemoteSources;
use core_types::spec::{Spec, SpecEnv};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::resolve::{Launch, MayName};

/// One thing wrong with a launch's inputs, with the input or samplesheet
/// it concerns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchProblem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samplesheet: Option<Name>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<Name>,
    /// The key of the row a samplesheet problem is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// In plain words, such as "B has no fastq_2 file".
    pub message: String,
}

/// A launch's problems; `422` from a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LaunchProblems {
    pub error: String,
    pub problems: Vec<LaunchProblem>,
}

/// Why a server with logins does not take a pipeline, whoever launches it
/// (ARCHITECTURE.md §19). Its author may be neither the person who launches it
/// nor the one who runs the server, so its steps run only in containers, or
/// they could read the server's secrets (`process_steps` lets them), and the
/// files it names are in its own folder or in S3. Those its samplesheets'
/// rows name are checked as they are read ([`MayName`]).
pub fn not_for_a_shared_server(spec: &Spec, process_steps: bool) -> Option<String> {
    let outside = |path: &str| {
        (!path.starts_with("s3://") && crate::resolve::leads_outside(Path::new(path)))
            .then(|| crate::resolve::not_in_folder(path))
    };
    for (name, input) in &spec.inputs {
        if let Some(why) = input.path.as_deref().and_then(outside) {
            return Some(format!("input {name}: {why}"));
        }
    }
    for (name, table) in &spec.tables {
        if let Some(why) = table.path.as_deref().and_then(outside) {
            return Some(format!("samplesheet {name}: {why}"));
        }
    }
    for (name, step) in &spec.steps {
        let why = match &step.env {
            SpecEnv::Pixi(folder) => outside(folder),
            SpecEnv::Process {} if !process_steps => Some(
                "it runs without a container, so it could read the server's own files and passwords, and this server doesn't allow that. Give the step a container or a pixi folder. If you trust everyone who writes pipelines for this server, start elrio serve with --allow-process-steps".to_owned(),
            ),
            SpecEnv::Process {} | SpecEnv::Container { .. } => None,
        };
        if let Some(why) = why {
            return Some(format!("step {name}: {why}"));
        }
    }
    None
}

/// Every problem with `launch`'s inputs. Launch locations are relative to
/// `launch.base`, the spec's own to `spec_dir`. Blocking: it reads local
/// files' sizes and asks S3.
pub fn check_launch(
    spec: &Spec,
    spec_dir: &Path,
    remote: &dyn RemoteSources,
    launch: &Launch,
) -> Vec<LaunchProblem> {
    let mut problems = Vec::new();
    let has = |n: &Name| launch.inputs.contains_key(n);
    let used = crate::resolve::variant_used(spec, spec_dir, remote, launch);
    let applied = crate::settings::apply(spec, &launch.settings, has, &used).or_else(|wrong| {
        // The rest is checked with the settings that are right.
        let mut right = launch.settings.clone();
        right.retain(|n, _| {
            spec.settings.contains_key(n) && !wrong.iter().any(|w| w.setting.as_ref() == Some(n))
        });
        problems.extend(wrong.into_iter().map(|w| LaunchProblem {
            input: None,
            samplesheet: None,
            setting: w.setting,
            key: None,
            message: w.message,
        }));
        crate::settings::apply(spec, &right, has, &used)
    });
    // Without them, which files are needed is not known.
    let Ok(applied) = applied else {
        return problems;
    };
    let spec = &applied.spec;
    // Where a launch location or the spec's own points, by name.
    let place = |given: Option<&String>, own: &Option<String>| match (given, own) {
        (Some(l), _) => Some((l.clone(), launch.base.clone())),
        (None, Some(l)) => Some((l.clone(), spec_dir.to_owned())),
        (None, None) => None,
    };
    for (name, input) in &spec.inputs {
        let problem = |message: String| LaunchProblem {
            input: Some(name.clone()),
            samplesheet: None,
            setting: None,
            key: None,
            message,
        };
        match place(launch.inputs.get(name), &input.path) {
            None => problems.push(problem(format!("{name} must be given"))),
            Some((location, _))
                if launch.s3_only
                    && launch.inputs.contains_key(name)
                    && !location.starts_with("s3://") =>
            {
                problems.push(problem(crate::resolve::not_from_s3(&location)));
            }
            Some((location, base)) => {
                if let Err(m) = file(&location, &base, remote) {
                    problems.push(problem(m));
                }
            }
        }
    }
    for (name, table) in &spec.tables {
        let mut problem = |key: Option<String>, message: String| {
            problems.push(LaunchProblem {
                input: None,
                samplesheet: Some(name.clone()),
                setting: None,
                key,
                message,
            })
        };
        let Some((location, base)) = place(launch.tables.get(name), &table.path) else {
            problem(None, format!("samplesheet {name} must be given"));
            continue;
        };
        let may_name = MayName::of(launch, name, &location);
        let (bytes, dir) = match sheet(&location, &base, remote) {
            Ok(got) => got,
            Err(m) => {
                problem(None, m);
                continue;
            }
        };
        let mut reader = csv::ReaderBuilder::new()
            .trim(csv::Trim::All)
            .from_reader(bytes.as_slice());
        let headers: Vec<String> = match reader.headers() {
            Ok(h) => h.iter().map(str::to_owned).collect(),
            Err(e) => {
                problem(None, format!("the samplesheet cannot be read: {e}"));
                continue;
            }
        };
        let mut missing = false;
        if let Some(m) = crate::sheets::accepts_problem(table) {
            problem(None, m);
            continue;
        }
        let needed = std::iter::once(&table.key)
            .chain(&table.files)
            .chain(table.accepts.keys().filter(|c| **c != table.key));
        for col in needed {
            if headers.iter().any(|h| h == col.as_str()) {
                continue;
            }
            missing = true;
            let loose = |s: &str| s.replace('_', "").to_lowercase();
            let near = headers.iter().find(|h| loose(h) == loose(col.as_str()));
            problem(
                None,
                match near {
                    Some(h) => format!("the samplesheet has no column {col} (it has {h})"),
                    None => format!("the samplesheet has no column {col}"),
                },
            );
        }
        if missing {
            continue;
        }
        let at = |col: &Name| headers.iter().position(|h| h == col.as_str());
        let key_at = at(&table.key).unwrap_or_default();
        // Each sample's files by column, in the samplesheet's order.
        let mut samples: Vec<(String, BTreeMap<&Name, ColumnFiles>)> = Vec::new();
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        let mut rows = 0;
        for record in reader.records() {
            let record = match record {
                Ok(r) => r,
                Err(e) => {
                    problem(None, format!("the samplesheet cannot be read: {e}"));
                    break;
                }
            };
            rows += 1;
            let line = record.position().map_or(0, csv::Position::line);
            let sample = record.get(key_at).unwrap_or_default().to_owned();
            let i = match samples.iter().position(|(s, _)| *s == sample) {
                Some(i) => i,
                None => {
                    samples.push((sample.clone(), BTreeMap::new()));
                    samples.len() - 1
                }
            };
            for col in table.accepts.keys() {
                let value = at(col).and_then(|i| record.get(i)).unwrap_or_default();
                if let Some(m) = crate::sheets::not_accepted(table, &sample, col, value, line) {
                    problem(Some(sample.clone()), m);
                }
            }
            for col in &table.files {
                let value = at(col).and_then(|i| record.get(i)).unwrap_or_default();
                let files = samples[i].1.entry(col).or_default();
                if value.is_empty() {
                    files.without.push(line);
                    continue;
                }
                let location = dir.locate(value);
                if let Some(why) = may_name.refuses(value, matches!(dir, SheetDir::S3(_))) {
                    problem(Some(sample.clone()), format!("{sample}'s {col} file {why}"));
                    files.with.push(line);
                    continue;
                }
                files.with.push(line);
                if seen.insert(location.clone(), sample.clone()).is_some() {
                    problem(Some(sample.clone()), format!("{location} is listed twice"));
                    continue;
                }
                if let Err(m) = file(&location, &base_of(&dir, &base), remote) {
                    problem(Some(sample.clone()), format!("{sample}'s {col} file {m}"));
                }
            }
        }
        if rows == 0 {
            problem(None, "the samplesheet has no samples".to_owned());
        }
        let needed = needed_columns(spec, name);
        for (sample, files) in &samples {
            for col in &needed {
                if files.get(col).is_none_or(|f| f.with.is_empty()) {
                    problem(Some(sample.clone()), format!("{sample} has no {col} file"));
                }
            }
            // One lane's file missing: a step over the whole sample would
            // read the others and leave this lane's reads out.
            for (col, f) in files {
                let (Some(has), Some(_)) = (f.with.first(), f.without.first()) else {
                    continue;
                };
                let lines: Vec<String> = f.without.iter().map(u64::to_string).collect();
                let s = if lines.len() == 1 { "" } else { "s" };
                problem(
                    Some(sample.clone()),
                    format!(
                        "{sample} has no {col} file on line{s} {} of the samplesheet, but it has one on line {has}",
                        lines.join(", ")
                    ),
                );
            }
        }
    }
    problems
}

/// The samplesheet lines on which a sample names a file in one column, and
/// those on which it leaves that column empty.
#[derive(Default)]
struct ColumnFiles {
    with: Vec<u64>,
    without: Vec<u64>,
}

/// The columns of `table` that some step reads without `optional`.
fn needed_columns<'a>(spec: &'a Spec, table: &Name) -> Vec<&'a Name> {
    use core_types::spec::InputRef;
    let this = core_types::spec::TableRef::Sheet(table.clone());
    let mut out: Vec<&Name> = Vec::new();
    for step in spec.steps.values() {
        if !step.for_each.as_ref().is_some_and(|f| f.uses(table)) {
            continue;
        }
        let cases = step.variants.iter().flat_map(|v| v.cases.values());
        let inputs = step
            .inputs
            .values()
            .chain(cases.flat_map(|c| c.inputs.values()));
        for i in inputs {
            if let InputRef::Row(col) = &i.from
                && crate::sheets::reads_from(spec, step, &this, col)
                && !i.optional
                && !out.contains(&col)
            {
                out.push(col);
            }
        }
    }
    out
}

/// Where a samplesheet's relative file values point.
enum SheetDir {
    /// An S3 folder, ending in `/`.
    S3(String),
    /// A local folder.
    Local(PathBuf),
}

impl SheetDir {
    /// A value as a location, as resolution reads it.
    fn locate(&self, value: &str) -> String {
        match self {
            Self::S3(prefix) if !value.contains("://") && !Path::new(value).is_absolute() => {
                format!("{prefix}{}", value.strip_prefix("./").unwrap_or(value))
            }
            Self::Local(dir) if !value.contains("://") => dir.join(value).display().to_string(),
            _ => value.to_owned(),
        }
    }
}

/// What a location from [`SheetDir::locate`] is relative to. A local one
/// already starts with the samplesheet's folder.
fn base_of(dir: &SheetDir, base: &Path) -> PathBuf {
    match dir {
        SheetDir::Local(_) => PathBuf::new(),
        SheetDir::S3(_) => base.to_owned(),
    }
}

/// Words for a lookup that failed: missing, or unreadable for a reason.
fn failed(location: &str, error: &str) -> String {
    let e = error.to_lowercase();
    if e.contains("not found") || e.contains("nosuchkey") || e.contains("404") {
        format!("{location} cannot be found")
    } else {
        format!("{location} cannot be read: {error}")
    }
}

/// A file's size, or what is wrong with it.
fn file(location: &str, base: &Path, remote: &dyn RemoteSources) -> Result<u64, String> {
    let size = if location.starts_with("s3://") {
        remote
            .head(location)
            .map_err(|e| failed(location, &e))?
            .size
    } else if location.contains("://") {
        return Err(format!(
            "{location}: only local paths and s3:// URLs are supported"
        ));
    } else {
        let path = base.join(location);
        let shown = path.display().to_string();
        let meta = std::fs::metadata(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("{shown} cannot be found")
            } else {
                format!("{shown} cannot be read: {e}")
            }
        })?;
        if !meta.is_file() {
            return Err(format!("{shown} is not a file"));
        }
        meta.len()
    };
    if size == 0 {
        let shown = if location.starts_with("s3://") {
            location.to_owned()
        } else {
            base.join(location).display().to_string()
        };
        return Err(format!("{shown} is empty"));
    }
    Ok(size)
}

/// A samplesheet's bytes and the folder its relative values point into.
fn sheet(
    location: &str,
    base: &Path,
    remote: &dyn RemoteSources,
) -> Result<(Vec<u8>, SheetDir), String> {
    if location.starts_with("s3://") {
        let bytes = remote
            .get(location, crate::resolve::MAX_SAMPLESHEET_BYTES)
            .map_err(|e| failed(location, &e))?;
        let cut = location.rfind('/').map_or(location.len(), |i| i + 1);
        return Ok((bytes, SheetDir::S3(location[..cut].to_owned())));
    }
    if location.contains("://") {
        return Err(format!(
            "{location}: only local paths and s3:// URLs are supported"
        ));
    }
    let path = base.join(location);
    let shown = path.display().to_string();
    let bytes = std::fs::read(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("{shown} cannot be found")
        } else {
            format!("{shown} cannot be read: {e}")
        }
    })?;
    // As given, not canonical, so that messages show the person's paths.
    let dir = path.parent().unwrap_or(base).to_owned();
    Ok((bytes, SheetDir::Local(dir)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use core_types::exec::RemoteObject;
    use serde_json::json;

    /// S3, as a map from URL to bytes.
    #[derive(Debug, Default)]
    struct Fake(BTreeMap<String, Vec<u8>>);

    impl RemoteSources for Fake {
        fn head(&self, url: &str) -> Result<RemoteObject, String> {
            self.0
                .get(url)
                .map(|b| RemoteObject {
                    etag: format!("{}", b.len()),
                    size: b.len() as u64,
                    version: None,
                })
                .ok_or_else(|| format!("{url}: not found"))
        }

        fn get(&self, url: &str, _max: u64) -> Result<Vec<u8>, String> {
            self.0
                .get(url)
                .cloned()
                .ok_or_else(|| format!("{url}: not found"))
        }
    }

    fn fake(objects: &[(&str, &str)]) -> Fake {
        Fake(
            objects
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.as_bytes().to_vec()))
                .collect(),
        )
    }

    fn launch(inputs: &[(&str, &str)], tables: &[(&str, &str)]) -> Launch {
        Launch {
            inputs: inputs
                .iter()
                .map(|(k, v)| (k.parse().unwrap(), (*v).to_owned()))
                .collect(),
            tables: tables
                .iter()
                .map(|(k, v)| (k.parse().unwrap(), (*v).to_owned()))
                .collect(),
            base: std::env::temp_dir(),
            ..Launch::default()
        }
    }

    /// A pipeline whose one step reads both read files of each sample.
    fn paired() -> Spec {
        serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "files": ["fastq_1", "fastq_2"] } },
            "steps": {
                "trim": {
                    "for_each": "samples",
                    "env": { "process": {} },
                    "command": { "argv": ["toytool"] },
                    "inputs": {
                        "r1": { "from": "row.fastq_1" },
                        "r2": { "from": "row.fastq_2" }
                    },
                    "outputs": { "out": { "path": "out.txt" } }
                }
            }
        }))
        .unwrap()
    }

    fn messages(problems: &[LaunchProblem]) -> Vec<(String, String, String)> {
        problems
            .iter()
            .map(|p| {
                let of = p
                    .input
                    .as_ref()
                    .or(p.samplesheet.as_ref())
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                (of, p.key.clone().unwrap_or_default(), p.message.clone())
            })
            .collect()
    }

    #[test]
    fn missing_and_empty_files_are_problems() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ann.txt"), "").unwrap();
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "inputs": {
                "genome": {}, "gtf": {}, "extra": {}, "ann": { "path": "ann.txt" }, "fine": {}
            },
            "steps": {}
        }))
        .unwrap();
        let remote = fake(&[("s3://lab/empty.gtf", ""), ("s3://lab/ok.fa", "ACGT")]);
        let got = messages(&check_launch(
            &spec,
            dir.path(),
            &remote,
            &launch(
                &[
                    ("genome", "s3://lab/missing.fa"),
                    ("gtf", "s3://lab/empty.gtf"),
                    ("fine", "s3://lab/ok.fa"),
                ],
                &[],
            ),
        ));
        let ann = dir.path().join("ann.txt").display().to_string();
        let s = |x: &str| x.to_owned();
        assert_eq!(
            got,
            vec![
                (s("ann"), s(""), format!("{ann} is empty")),
                (s("extra"), s(""), s("extra must be given")),
                (s("genome"), s(""), s("s3://lab/missing.fa cannot be found")),
                (s("gtf"), s(""), s("s3://lab/empty.gtf is empty")),
            ]
        );
    }

    #[test]
    fn a_missing_column_a_repeated_file_and_a_missing_second_read_are_problems() {
        let dir = tempfile::tempdir().unwrap();
        let remote = fake(&[
            (
                "s3://lab/b1/samples.csv",
                "sample,fastq_1,fastq_2\nA,A_1.fq,A_2.fq\nA,A_1.fq,A_2.fq\nB,B_1.fq,\n",
            ),
            ("s3://lab/b1/A_1.fq", "@r"),
            ("s3://lab/b1/A_2.fq", "@r"),
            ("s3://lab/b1/B_1.fq", "@r"),
            (
                "s3://lab/b2/samples.csv",
                "sample,fastq_1,fastq2\nA,A_1.fq,A_2.fq\n",
            ),
        ]);
        let got = messages(&check_launch(
            &paired(),
            dir.path(),
            &remote,
            &launch(&[], &[("samples", "s3://lab/b1/samples.csv")]),
        ));
        let s = |x: &str| x.to_owned();
        assert_eq!(
            got,
            vec![
                (
                    s("samples"),
                    s("A"),
                    s("s3://lab/b1/A_1.fq is listed twice")
                ),
                (
                    s("samples"),
                    s("A"),
                    s("s3://lab/b1/A_2.fq is listed twice")
                ),
                (s("samples"), s("B"), s("B has no fastq_2 file")),
            ]
        );
        let got = messages(&check_launch(
            &paired(),
            dir.path(),
            &remote,
            &launch(&[], &[("samples", "s3://lab/b2/samples.csv")]),
        ));
        assert_eq!(
            got,
            vec![(
                s("samples"),
                s(""),
                s("the samplesheet has no column fastq_2 (it has fastq2)")
            )]
        );
        // A samplesheet that cannot be read is one problem.
        let got = messages(&check_launch(
            &paired(),
            dir.path(),
            &remote,
            &launch(&[], &[("samples", "s3://lab/nope.csv")]),
        ));
        assert_eq!(
            got,
            vec![(s("samples"), s(""), s("s3://lab/nope.csv cannot be found"))]
        );
    }

    #[test]
    fn rows_with_the_same_sample_are_one_sample_not_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let remote = fake(&[
            (
                "s3://lab/b1/samples.csv",
                "sample,fastq_1,fastq_2\nA,L1_1.fq,L1_2.fq\nA,L2_1.fq,L2_2.fq\n",
            ),
            ("s3://lab/b1/L1_1.fq", "@r"),
            ("s3://lab/b1/L1_2.fq", "@r"),
            ("s3://lab/b1/L2_1.fq", "@r"),
            ("s3://lab/b1/L2_2.fq", "@r"),
        ]);
        let got = check_launch(
            &paired(),
            dir.path(),
            &remote,
            &launch(&[], &[("samples", "s3://lab/b1/samples.csv")]),
        );
        assert_eq!(got, vec![]);
    }

    #[test]
    fn a_lane_without_its_second_read_file_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        // The second read is optional, as in a pipeline that also takes
        // single-end samples.
        let mut spec = serde_json::to_value(paired()).unwrap();
        spec["steps"]["trim"]["inputs"]["r2"]["optional"] = json!(true);
        let optional: Spec = serde_json::from_value(spec).unwrap();
        for n in [
            "A1_1.fq", "A1_2.fq", "A2_1.fq", "B1_1.fq", "B2_1.fq", "C1_1.fq", "C1_2.fq", "C2_1.fq",
            "C2_2.fq",
        ] {
            std::fs::write(dir.path().join(n), "@r").unwrap();
        }
        std::fs::write(
            dir.path().join("samples.csv"),
            "sample,fastq_1,fastq_2\n\
             A,A1_1.fq,A1_2.fq\nA,A2_1.fq,\n\
             B,B1_1.fq,\nB,B2_1.fq,\n\
             C,C1_1.fq,C1_2.fq\nC,C2_1.fq,C2_2.fq\n",
        )
        .unwrap();
        let mut launch = launch(&[], &[("samples", "samples.csv")]);
        launch.base = dir.path().to_owned();
        let a = (
            "samples".to_owned(),
            "A".to_owned(),
            "A has no fastq_2 file on line 3 of the samplesheet, but it has one on line 2"
                .to_owned(),
        );
        // B is single-end throughout, and C is complete.
        let got = check_launch(&optional, dir.path(), &fake(&[]), &launch);
        assert_eq!(messages(&got), vec![a.clone()]);
        // Where the pipeline needs both, B is a problem too, once.
        let got = check_launch(&paired(), dir.path(), &fake(&[]), &launch);
        let b = (
            "samples".to_owned(),
            "B".to_owned(),
            "B has no fastq_2 file".to_owned(),
        );
        assert_eq!(messages(&got), vec![a, b]);
    }

    #[test]
    fn a_pipelines_own_samplesheet_is_checked_from_a_relative_folder() {
        // As with `--store store`: the pipeline's folder is a relative path.
        let dir = Path::new("../../tests/fixtures/levels");
        let spec: Spec =
            serde_json::from_slice(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
        let got = check_launch(&spec, dir, &fake(&[]), &launch(&[], &[]));
        assert_eq!(messages(&got), vec![]);
    }

    #[test]
    fn a_value_the_pipeline_does_not_accept_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let spec: Spec = serde_json::from_value(json!({
            "scheme": 1,
            "tables": { "samples": { "key": "sample", "accepts": { "status": ["0", "1"] } } },
            "steps": {}
        }))
        .unwrap();
        let check = |sheet: &str| {
            let remote = fake(&[("s3://lab/samples.csv", sheet)]);
            let launch = launch(&[], &[("samples", "s3://lab/samples.csv")]);
            messages(&check_launch(&spec, dir.path(), &remote, &launch))
        };
        let s = |x: &str| x.to_owned();
        assert_eq!(check("sample,status\nN1,0\nT1,1\n"), vec![]);
        assert_eq!(
            check("sample,status\nN1,0\nT1,tumour\nT2,\n"),
            vec![
                (
                    s("samples"),
                    s("T1"),
                    s(
                        "T1 has status \"tumour\" on line 3 of the samplesheet, but this pipeline accepts only 0 or 1"
                    )
                ),
                (
                    s("samples"),
                    s("T2"),
                    s(
                        "T2 has no status on line 4 of the samplesheet, but this pipeline accepts only 0 or 1"
                    )
                ),
            ]
        );
        assert_eq!(
            check("sample,Status\nN1,0\n"),
            vec![(
                s("samples"),
                s(""),
                s("the samplesheet has no column status (it has Status)")
            )]
        );
    }

    #[test]
    fn relative_files_in_an_s3_samplesheet_are_checked_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let remote = fake(&[
            (
                "s3://lab/b1/samples.csv",
                "sample,fastq_1,fastq_2\nA,reads/A_1.fq,./reads/A_2.fq\nB,s3://other/B_1.fq,reads/B_2.fq\n",
            ),
            ("s3://lab/b1/reads/A_1.fq", "@r"),
            ("s3://lab/b1/reads/A_2.fq", "@r"),
            ("s3://other/B_1.fq", "@r"),
        ]);
        let got = messages(&check_launch(
            &paired(),
            dir.path(),
            &remote,
            &launch(&[], &[("samples", "s3://lab/b1/samples.csv")]),
        ));
        let s = |x: &str| x.to_owned();
        assert_eq!(
            got,
            vec![(
                s("samples"),
                s("B"),
                s("B's fastq_2 file s3://lab/b1/reads/B_2.fq cannot be found")
            )]
        );
    }
}
