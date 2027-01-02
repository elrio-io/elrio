//! Parsing `elrio run <pipeline>` and `elrio plan <pipeline>` with an option
//! per input, and finding the pipeline: a catalogue version, a git source, a
//! local folder or a spec file (ARCHITECTURE.md §17).
//!
//! A pipeline's options depend on its spec, so the arguments are read twice:
//! a first scan finds the command's target and the database to look it up
//! in, its spec is loaded, its options are added to the command, and clap
//! parses everything with them.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use cas::BlobStore;
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, CommandFactory, FromArgMatches, Parser};
use core_types::Name;
use core_types::catalogue::{PipelineRef, PipelineSource};
use core_types::spec::{ParamValue, SettingType, Spec};
use engine::catalogue::{self, CatalogueEntry, GitAddress};
use engine::pipelines::{self, LaunchOption, LaunchSetting, PIPELINE_FILE};

use crate::Cli;

/// Locations given on the command line for a run's inputs and samplesheets,
/// and the target the first pass already found.
#[derive(Debug, Default)]
pub struct LaunchArgs {
    pub inputs: BTreeMap<Name, String>,
    pub tables: BTreeMap<Name, String>,
    /// The settings that were chosen (ARCHITECTURE.md §4.6).
    pub settings: engine::settings::Values,
    pub target: Option<Target>,
    /// As in [`engine::resolve::Launch`].
    pub s3_only: bool,
    pub closed: Vec<String>,
    /// What may be used of the team's own buckets (ARCHITECTURE.md §18).
    pub connected: cas::Connected,
}

/// What `elrio run` was asked to run.
#[derive(Debug)]
pub struct Target {
    pub spec: Spec,
    pub origin: Origin,
}

/// Where a target's files are.
#[derive(Debug)]
pub enum Origin {
    /// A catalogue version, materialised from the store when it runs.
    Catalogue(Box<CatalogueEntry>),
    /// A local folder, or a git source fetched into `work`; snapshotted
    /// into the store when it runs, and recorded as not in the catalogue.
    Folder {
        dir: PathBuf,
        source: PipelineSource,
        /// Holds a fetched source's folder until the run is done with it.
        _work: Option<Scratch>,
    },
    /// A spec file, run as it is.
    SpecFile { dir: PathBuf },
}

/// A folder under the store's `tmp`, removed when dropped.
#[derive(Debug)]
pub struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `rnaseq` or `rnaseq@1.1`: a catalogue entry, not a path or git address.
pub fn catalogue_name(target: &str) -> Option<(&str, Option<&str>)> {
    let (name, version) = match target.split_once('@') {
        Some((n, v)) => (n, Some(v)),
        None => (target, None),
    };
    (pipelines::is_name(name) && version.is_none_or(|v| !v.contains(['/', '\\', '@'])))
        .then_some((name, version))
}

/// Finds a target: a catalogue version, a git source (fetched now), a local
/// pipeline folder, or a spec file.
pub async fn load_target(cli: &Cli, target: &str) -> Result<Target> {
    if let Some((name, version)) = catalogue_name(target) {
        let log = engine::eventlog::EventLog::connect(&cli.db).await?;
        let entry = log.catalogue().find(name, version).await?;
        return Ok(Target {
            spec: entry.spec.clone(),
            origin: Origin::Catalogue(Box::new(entry)),
        });
    }
    if catalogue::is_git(target) {
        let address = GitAddress::parse(target)?;
        let work = cli
            .store
            .join("tmp")
            .join(format!("fetch-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&work).with_context(|| format!("create {}", work.display()))?;
        let scratch = Scratch(work.clone());
        let (dir, source) =
            tokio::task::spawn_blocking(move || catalogue::fetch_git(&address, &work)).await??;
        let spec = pipelines::load_spec(&dir.join(PIPELINE_FILE))?;
        return Ok(Target {
            spec,
            origin: Origin::Folder {
                dir,
                source,
                _work: Some(scratch),
            },
        });
    }
    let path = Path::new(target);
    if path.is_dir() {
        let spec = pipelines::load_spec(&path.join(PIPELINE_FILE))?;
        let abs = std::fs::canonicalize(path)?;
        return Ok(Target {
            spec,
            origin: Origin::Folder {
                dir: abs.clone(),
                source: PipelineSource::Local {
                    path: abs.display().to_string(),
                },
                _work: None,
            },
        });
    }
    let spec = pipelines::load_spec(path)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_owned();
    Ok(Target {
        spec,
        origin: Origin::SpecFile { dir },
    })
}

impl Target {
    /// The folder to resolve the spec in, and which pipeline it is: a
    /// catalogue version's files from the store, or a folder snapshotted
    /// into it now.
    pub async fn prepare(
        &self,
        blobs: &dyn BlobStore,
        store_root: &Path,
    ) -> Result<(PathBuf, Option<PipelineRef>)> {
        Ok(match &self.origin {
            Origin::Catalogue(e) => {
                let dir = catalogue::materialise(blobs, &e.tree, store_root)
                    .await
                    .map_err(|err| match err {
                        catalogue::CatalogueError::Cas(cas::CasError::NotFound(_)) => {
                            anyhow::anyhow!(
                                "the files of {name} {version} are gone from the store, for example because the folder they were kept in was deleted; add it again, from the same files, with `elrio pipelines add {name} <source> --version {version}` (it came from {})",
                                crate::commands::source_text(&e.source),
                                name = e.name,
                                version = e.version
                            )
                        }
                        other => other.into(),
                    })?;
                let r = PipelineRef {
                    name: Some(e.name.clone()),
                    version: Some(e.version.clone()),
                    tree: e.tree,
                    source: e.source.clone(),
                };
                (dir, Some(r))
            }
            Origin::Folder { dir, source, .. } => {
                let scratch = store_root.join("tmp");
                std::fs::create_dir_all(&scratch)?;
                let (tree, _) = catalogue::snapshot(blobs, dir, &scratch).await?;
                // A draft of the pipeline its spec names (ARCHITECTURE.md §18).
                let r = PipelineRef {
                    name: self.spec.pipeline.clone(),
                    version: None,
                    tree,
                    source: source.clone(),
                };
                (dir.clone(), Some(r))
            }
            Origin::SpecFile { dir } => (dir.clone(), None),
        })
    }

    /// The pipeline's name, for a catalogue version.
    /// The catalogue pipeline it is a run of: the version's, or the one a
    /// folder's or file's spec names, of which it is a draft.
    pub fn name(&self) -> Option<Name> {
        match &self.origin {
            Origin::Catalogue(e) => Some(e.name.clone()),
            _ => self.spec.pipeline.clone(),
        }
    }
}

/// The commands that take a pipeline's launch options.
const LAUNCHING: &[&str] = &["run", "plan"];

/// `run`'s and `plan`'s own long options, which no pipeline input may take.
pub fn own_options() -> Vec<String> {
    let mut cmd = Cli::command();
    cmd.build();
    let mut own: Vec<String> = LAUNCHING
        .iter()
        .filter_map(|name| cmd.find_subcommand(name))
        .flat_map(|sub| sub.get_arguments().filter_map(|a| a.get_long()))
        .map(str::to_owned)
        .chain(["help".to_owned(), "version".to_owned()])
        .collect();
    own.sort();
    own.dedup();
    own
}

/// The catalogue, as `elrio pipelines` lists it.
pub fn listing(
    pipelines: &[engine::catalogue::PipelineEntry],
    entries: &[CatalogueEntry],
) -> Vec<pipelines::PipelineListing> {
    let own = own_options();
    let own: Vec<&str> = own.iter().map(String::as_str).collect();
    pipelines::listing(pipelines, entries, &own)
}

/// What a launch of a pipeline takes.
#[derive(Debug, Default)]
pub struct Options {
    /// A location for each samplesheet and input.
    pub files: Vec<LaunchOption>,
    pub settings: Vec<LaunchSetting>,
}

/// The options for `spec`, checked against `run`'s and `plan`'s own.
pub fn options_for(spec: &Spec) -> Result<Options, pipelines::PipelineError> {
    let own = own_options();
    let own: Vec<&str> = own.iter().map(String::as_str).collect();
    let files = pipelines::launch_options(spec, &own)?;
    let settings = pipelines::launch_settings(spec, &files, &own)?;
    Ok(Options { files, settings })
}

/// What stands for a setting's value in the help, such as `<narrow|broad>`.
fn placeholder(s: &LaunchSetting) -> String {
    match s.setting.kind {
        SettingType::Choice => s.setting.choices.join("|"),
        SettingType::Number => "NUMBER".to_owned(),
        SettingType::Text => "TEXT".to_owned(),
        SettingType::Options => "OPTIONS".to_owned(),
        SettingType::YesNo => "yes|no".to_owned(),
    }
}

/// What happens to a setting that is not given.
fn unless_chosen(s: &LaunchSetting) -> String {
    match &s.setting.default {
        None => "must be chosen".to_owned(),
        Some(d) => match engine::settings::words(d) {
            d if d.is_empty() => "empty by default".to_owned(),
            d => format!("default {d}"),
        },
    }
}

/// One line per option, for errors and `elrio pipelines`.
pub fn describe(options: &[LaunchOption], settings: &[LaunchSetting]) -> String {
    let usage = |o: &LaunchOption| format!("{} <LOCATION>", o.option);
    let choose = |s: &LaunchSetting| format!("{} <{}>", s.option, placeholder(s));
    let widths = options.iter().map(|o| usage(o).len());
    let width = widths
        .chain(settings.iter().map(|s| choose(s).len()))
        .max()
        .unwrap_or(0);
    let settings = settings.iter().map(|s| {
        let line = format!("  {:<width$}  setting, {}", choose(s), unless_chosen(s));
        match &s.setting.description {
            Some(d) => format!("{line}\n  {:<width$}  {d}", ""),
            None => line,
        }
    });
    options
        .iter()
        .map(|o| {
            let what = match (&o.samplesheet, &o.input) {
                (Some(t), _) => format!("samplesheet {t}"),
                (None, Some(i)) => format!("input {i}"),
                (None, None) => String::new(),
            };
            let need = match &o.default {
                None if o.optional => "may be left out".to_owned(),
                None => "must be given".to_owned(),
                Some(d) => format!("default {d}"),
            };
            let line = format!("  {:<width$}  {what}, {need}", usage(o));
            match &o.description {
                Some(d) => format!("{line}\n  {:<width$}  {d}", ""),
                None => line,
            }
        })
        .chain(settings)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The id clap stores an option's value under.
fn id(o: &LaunchOption) -> String {
    format!("launch:{}", o.long())
}

fn setting_id(s: &LaunchSetting) -> String {
    format!("launch:{}", s.option)
}

/// What the first scan found after `run` or `plan`.
#[derive(Default)]
struct Scan {
    /// `run` or `plan`.
    command: &'static str,
    target: Option<String>,
    /// elrio's own options that say where the database and store are, as
    /// `--name value`, to look the target up before the real parse.
    connection: Vec<String>,
    lockfile: bool,
    help: bool,
    /// `--api`: the server that the command names.
    api: Option<String>,
}

/// The options [`Scan::connection`] keeps.
const CONNECTION: &[&str] = &["db", "store", "cas", "cache-max-gb"];

/// Finds the subcommand, then `run`'s or `plan`'s target, without knowing
/// the pipeline's options. An unknown `--option` is taken to have a value, as
/// every launch option does.
fn scan(args: &[OsString]) -> Option<Scan> {
    let mut root = Cli::command();
    root.build();
    let takes_value = |cmd: &clap::Command, token: &str| -> bool {
        if let Some(long) = token.strip_prefix("--") {
            return match cmd.get_arguments().find(|a| a.get_long() == Some(long)) {
                Some(a) => a.get_action().takes_values(),
                None => true,
            };
        }
        let short = token.chars().nth(1);
        token.len() == 2
            && cmd
                .get_arguments()
                .find(|a| a.get_short() == short)
                .is_some_and(|a| a.get_action().takes_values())
    };
    let tokens: Vec<String> = args
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut i = 0;
    // The subcommand: the first token that is neither an option nor a value.
    while i < tokens.len() {
        let t = &tokens[i];
        if t == "--" {
            return None;
        }
        if t.starts_with('-') {
            i += if !t.contains('=') && takes_value(&root, t) {
                2
            } else {
                1
            };
            continue;
        }
        break;
    }
    let command = *LAUNCHING
        .iter()
        .find(|c| tokens.get(i).map(String::as_str) == Some(**c))?;
    let run = root.find_subcommand(command)?;
    let mut scan = Scan {
        command,
        ..Scan::default()
    };
    let mut j = 0;
    while j < tokens.len() {
        let t = &tokens[j];
        if j == i {
            j += 1;
            continue;
        }
        if t == "--" {
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (long, tokens.get(j + 1).cloned()),
            };
            if let Some(v) = value {
                if name == "api" {
                    scan.api = Some(v);
                } else if CONNECTION.contains(&name) {
                    scan.connection.extend([format!("--{name}"), v]);
                }
            }
        }
        match t.as_str() {
            "--lockfile" => scan.lockfile = true,
            "--help" | "-h" => scan.help = true,
            _ => {}
        }
        if t.starts_with('-') {
            j += if !t.contains('=') && takes_value(run, t) {
                2
            } else {
                1
            };
            continue;
        }
        if j > i && scan.target.is_none() {
            scan.target = Some(t.clone());
        }
        j += 1;
    }
    Some(scan)
}

/// Parses the command line, adding the target's launch options to `run` or
/// `plan`.
/// On a usage error, prints it and returns the exit code.
pub fn parse(
    args: Vec<OsString>,
    rt: &tokio::runtime::Runtime,
) -> Result<(Cli, LaunchArgs), ExitCode> {
    let fail = |message: String| {
        eprintln!("error: {message}");
        ExitCode::from(2)
    };
    let mut cmd = Cli::command();
    let mut options = Options::default();
    let mut target_name = String::new();
    let mut found = None;
    let scanned = scan(&args);
    let command = scanned.as_ref().map_or("run", |s| s.command);
    // Refused before the catalogue here is read, which would start a database.
    let server = scanned
        .as_ref()
        .and_then(|s| crate::through::address(s.api.as_deref()));
    if let (Some(server), Some(false)) = (&server, scanned.as_ref().map(|s| s.help)) {
        return Err(fail(crate::through::only_looks(
            server,
            &format!("elrio {command}"),
        )));
    }
    if let Some(scan) = scanned
        && let Some(target) = scan.target.filter(|_| !scan.lockfile && server.is_none())
    {
        // Where to look it up: elrio's connection options, with their
        // settings and defaults, on a command that takes no other options.
        let mut first = vec!["elrio".to_owned()];
        first.extend(scan.connection);
        first.push("pipelines".to_owned());
        let loaded = match Cli::try_parse_from(first) {
            Ok(c) => {
                if catalogue_name(&target).is_some() && !scan.help {
                    rt.block_on(crate::db::prepare(&c.db, false))
                        .map_err(|e| fail(format!("{e:#}")))?;
                }
                rt.block_on(load_target(&c, &target))
            }
            Err(e) => Err(e.into()),
        };
        match loaded {
            Ok(t) => match options_for(&t.spec) {
                Ok(o) => {
                    options = o;
                    found = Some(t);
                }
                Err(e) => return Err(fail(format!("{target}: {e}"))),
            },
            // `--help` still works; a spec file that cannot be read is
            // reported when the run loads it.
            Err(_) if scan.help => {}
            Err(_)
                if !catalogue_name(&target).is_some()
                    && !catalogue::is_git(&target)
                    && !Path::new(&target).is_dir() => {}
            Err(e) => return Err(fail(format!("{e:#}"))),
        }
        target_name = target;
    }
    if !options.files.is_empty() || !options.settings.is_empty() {
        let heading = format!("Options for {target_name}");
        let settings = options.settings.iter().map(|s| {
            let what = s.setting.description.as_deref();
            let what = what.map_or(String::new(), |d| format!("{d} "));
            Arg::new(setting_id(s))
                .long(s.option.trim_start_matches('-').to_owned())
                .value_name(placeholder(s))
                .action(ArgAction::Set)
                // Such as `--shift -4`.
                .allow_hyphen_values(true)
                .help(format!("{what}({})", unless_chosen(s)))
                .help_heading(heading.clone())
        });
        let args: Vec<Arg> = options
            .files
            .iter()
            .map(|o| {
                let what = match (&o.samplesheet, &o.input) {
                    (Some(t), _) => format!("The samplesheet ({t})"),
                    (None, Some(i)) => format!("Input {i}"),
                    (None, None) => String::new(),
                };
                let need = match &o.default {
                    None if o.optional => "may be left out".to_owned(),
                    None => "must be given".to_owned(),
                    Some(d) => format!("default {d}, in the pipeline's folder"),
                };
                Arg::new(id(o))
                    .long(o.long().to_owned())
                    .value_name("LOCATION")
                    .action(ArgAction::Set)
                    .help(format!(
                        "{what}: a local path or s3:// URL; {need}{}",
                        o.description
                            .as_ref()
                            .map_or(String::new(), |d| format!(". {d}"))
                    ))
                    .help_heading(heading.clone())
            })
            .chain(settings)
            .collect();
        cmd = cmd.mut_subcommand(command, |sub| sub.args(args));
    }
    let takes = || describe(&options.files, &options.settings);
    let has_options = !takes().is_empty();
    let matches = match cmd.try_get_matches_from(args) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::UnknownArgument && has_options => {
            let _ = e.print();
            eprintln!("\n{target_name} takes:\n{}", takes());
            return Err(ExitCode::from(2));
        }
        Err(e) => e.exit(),
    };
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let mut launch = LaunchArgs {
        target: found,
        ..LaunchArgs::default()
    };
    if let Some(run) = matches.subcommand_matches(command) {
        let mut missing = Vec::new();
        for s in &options.settings {
            match run.get_one::<String>(&setting_id(s)) {
                Some(v) => {
                    let v = ParamValue::Str(v.clone());
                    launch.settings.insert(s.name.clone(), v);
                }
                None if s.setting.default.is_none() => missing.push(s.option.clone()),
                None => {}
            }
        }
        for o in &options.files {
            let value = run.get_one::<String>(&id(o)).cloned();
            match (value, &o.samplesheet, &o.input) {
                (Some(v), Some(t), _) => {
                    launch.tables.insert(t.clone(), v);
                }
                (Some(v), None, Some(i)) => {
                    launch.inputs.insert(i.clone(), v);
                }
                (None, _, _) if o.must_be_given => missing.push(o.option.clone()),
                _ => {}
            }
        }
        if !missing.is_empty() {
            return Err(fail(format!(
                "{} must be given. {target_name} takes:\n{}",
                missing.join(", "),
                takes()
            )));
        }
    }
    Ok((cli, launch))
}

/// The launch values, with relative locations taken from the current folder.
pub fn launch_for(launch: &LaunchArgs) -> Result<engine::resolve::Launch> {
    Ok(engine::resolve::Launch {
        inputs: launch.inputs.clone(),
        tables: launch.tables.clone(),
        settings: launch.settings.clone(),
        base: std::env::current_dir().context("find the current folder")?,
        s3_only: launch.s3_only,
        closed: launch.closed.clone(),
    })
}
