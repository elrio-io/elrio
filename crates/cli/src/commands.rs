use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use core_types::catalogue::PipelineRef;
use core_types::event::RunStatus;
use core_types::exec::{CancellationToken, ImageResolver, NoImages, PinnedImage};
use core_types::ids::RunId;
use core_types::plan::Lockfile;
use core_types::reuse::{Actor, ReusePlan, Selection, StepSelector};
use engine::images::human_bytes;
use engine::resolve::{ResolveOptions, resolve_launch};
use engine::run::Engine;
use executor_local::{
    ContainerExecutor, ContainerRuntime, LocalExecutor, NoAnswer, ProcessExecutor,
};

use crate::launch::{LaunchArgs, Target};
use crate::through::Server;
use crate::{Cli, CloudAction, Command, PipelinesAction, ReuseArgs};

fn container_runtime(cli: &Cli) -> Result<Option<ContainerRuntime>> {
    Ok(match cli.runtime.as_str() {
        "none" => None,
        "auto" => match ContainerRuntime::detect() {
            Ok(r) => Some(r),
            Err(NoAnswer::Hangs) => {
                eprintln!(
                    "warning: {}. Until then, steps that run in containers can't start.",
                    crate::db::HANGS
                );
                None
            }
            Err(NoAnswer::NotInstalled | NoAnswer::NotRunning) => None,
        },
        "docker" | "podman" => Some(ContainerRuntime::new(&cli.runtime)),
        other => bail!("unknown runtime {other:?}; expected auto, docker, podman or none"),
    })
}

/// Whether a command opens the database itself, and so needs it running.
fn needs_database(command: &Command) -> bool {
    !matches!(
        command,
        Command::Db { .. }
            | Command::Mcp { .. }
            | Command::Login { .. }
            | Command::Cloud { .. }
            | Command::Pool { .. }
            | Command::Approve { .. }
            | Command::Schema { .. }
    )
}

pub async fn dispatch(mut cli: Cli, mut launch: LaunchArgs) -> Result<ExitCode> {
    if let Command::Serve { stop: true, .. } = cli.command {
        return crate::local::stop_command();
    }
    let server = crate::through::server_for(&mut cli)?;
    let server = server.as_ref();
    // Held before the database starts, which can take minutes, so that a
    // second agent waits for this server instead of starting another.
    let _held = match cli.command {
        Command::Serve {
            background: true, ..
        } => match crate::local::hold()? {
            Some(held) => Some(held),
            None => return Ok(ExitCode::SUCCESS),
        },
        _ => None,
    };
    if server.is_none() && needs_database(&cli.command) {
        // A new server machine adds its first admin before it serves.
        let sets_up_a_server = matches!(
            cli.command,
            Command::Serve { .. }
                | Command::Accounts {
                    action: Some(crate::AccountsAction::Add { .. })
                }
        );
        crate::db::prepare(&cli.db, sets_up_a_server).await?;
    }
    match cli.command {
        Command::Plan {
            ref spec,
            ref out,
            ref reuse,
        } => plan(&cli, spec, out.as_deref(), reuse, &mut launch).await,
        Command::Run {
            ref file,
            lockfile,
            jobs,
            workers,
            ref scale_cmd,
            ref reuse,
            ref run_id,
            ref started_by_agent,
            started_from_web,
            started_by_account,
            ref approved_by,
            ref project,
            analysis,
            ref checked_for,
            ref title,
        } => {
            let start = engine::run::Start {
                run_id: run_id.as_deref().map(parse_run).transpose()?,
                started_by: Some(match (started_by_agent, started_by_account) {
                    (Some(name), for_account) => Actor::Agent {
                        name: name.clone(),
                        for_account,
                    },
                    (None, Some(account)) => Actor::Account { account },
                    (None, None) if started_from_web => Actor::WebPage,
                    (None, None) => Actor::Operator,
                }),
                approved_by: approved_by.as_deref().map(parse_approver).transpose()?,
                project: project.clone(),
                analysis,
                checked_for: match checked_for.as_deref() {
                    None => None,
                    Some("-") => Some(None),
                    Some(key) => Some(Some(key.parse()?)),
                },
                title: title.clone(),
                held_for: Some(held_for()?),
            };
            run(
                &cli,
                RunTarget {
                    file,
                    launch: &mut launch,
                    is_lockfile: lockfile,
                    start,
                },
                jobs,
                workers,
                scale_cmd.clone(),
                reuse,
            )
            .await
        }
        Command::Db { ref action } => crate::db::run(&cli, action).await,
        Command::Store { ref action } => crate::store::run(&cli, action.as_ref()).await,
        Command::Worker {
            ref id,
            lease,
            max_claims,
            jobs,
            cpus,
            memory_gb,
            only_what_fits,
            smaller_size,
            idle_exit,
            ref placement,
            affinity_delay,
            ref cloud,
        } => {
            let cloud = match cloud.as_deref() {
                None => None,
                Some("aws") => Some(engine::cloud::CloudNotices::of(
                    core_types::event::Cloud::Aws,
                )),
                Some(other) => bail!("unknown cloud {other:?}; expected aws"),
            };
            let placement = match placement.as_str() {
                "fifo" => engine::queue::Placement::Fifo,
                "affinity" => engine::queue::Placement::Affinity {
                    delay: std::time::Duration::from_secs_f64(affinity_delay.max(0.0)),
                },
                other => bail!("unknown placement {other:?}; expected affinity or fifo"),
            };
            worker(
                &cli,
                id.clone(),
                lease,
                max_claims,
                Size {
                    jobs,
                    cpus,
                    memory_gb,
                    takes: match only_what_fits {
                        true => engine::queue::Takes::WhatFits {
                            smaller: smaller_size,
                        },
                        false => engine::queue::Takes::Any,
                    },
                },
                idle_exit,
                Machine { placement, cloud },
            )
            .await
        }
        Command::Status { ref run } => status(&cli, server, run.as_deref()).await,
        Command::Watch { ref run } => match server {
            Some(s) => crate::live::watch_through(&cli, s, run.as_deref()).await,
            None => crate::live::watch(&cli, run.as_deref()).await,
        },
        Command::Logs {
            ref step,
            ref run,
            ref attempt,
            stdout,
            stderr,
            follow,
        } => {
            let only = match (stdout, stderr) {
                (true, _) => Some(core_types::logs::Stream::Stdout),
                (_, true) => Some(core_types::logs::Stream::Stderr),
                _ => None,
            };
            let (run, attempt) = (run.as_deref(), attempt.as_deref());
            match server {
                Some(s) => {
                    crate::live::logs_through(&cli, s, step, run, attempt, only, follow).await
                }
                None => crate::live::logs(&cli, step, run, attempt, only, follow).await,
            }
        }
        Command::Provenance {
            ref blob,
            recursive,
        } => provenance(&cli, server, blob, recursive).await,
        Command::Compare { ref a, ref b } => compare(&cli, server, a, b).await,
        Command::Runs {
            ref action,
            limit,
            ref project,
            analysis,
        } => match action {
            Some(a) => runs_action(&cli, a).await,
            None => {
                // The command line on the server sees every project.
                let filter = engine::view::RunFilter {
                    projects: project.clone().into_iter().collect(),
                    analysis,
                    ..Default::default()
                };
                runs(&cli, server, limit, &filter).await
            }
        },
        Command::Analyses { ref action } => analyses(&cli, server, action.as_ref()).await,
        Command::Projects { ref action } => projects(&cli, server, action.as_ref()).await,
        Command::Buckets { ref action } => buckets(&cli, server, action.as_ref()).await,
        Command::Builds { ref action } => builds(&cli, server, action.as_ref()).await,
        Command::Accounts { ref action } => accounts(&cli, server, action.as_ref()).await,
        Command::Pipelines { ref action } => pipelines_command(&cli, server, action.as_ref()).await,
        Command::Mcp { ref api, ref agent } => {
            crate::mcp::serve(&cli, api.as_deref(), agent.as_deref()).await
        }
        Command::Login {
            ref address,
            ref agent,
            no_browser,
        } => crate::login::login(address, agent.as_deref(), !no_browser).await,
        Command::Cloud { ref action } => match action {
            CloudAction::Up(a) => crate::cloud::up(a).await,
            CloudAction::Upgrade(a) => crate::cloud::upgrade(a).await,
            CloudAction::Allow(a) => crate::cloud::allow(a).await,
            CloudAction::Down(a) => crate::cloud::down(a).await,
        },
        Command::Pool { ref action } => crate::pool::command(&cli.db, action).await,
        Command::Approve {
            ref request,
            no,
            ref api,
        } => {
            let api = api.clone().unwrap_or_else(crate::local::address);
            approve(&api, request.as_deref(), no).await
        }
        Command::Export {
            ref run,
            ref folder,
            all,
        } => crate::export::export(&cli, server, run, folder.as_deref(), all).await,
        Command::Cat { ref blob } => cat(&cli, server, blob).await,
        Command::Schema { ref out } => schema(out),
        Command::Serve {
            ref listen,
            stop: _,
            background: _,
            ref ui,
            allow_launch,
            launch_workers,
            allow_catalogue,
            ref sign_in,
            ref sign_in_client,
            ref address,
            ref sign_in_front,
            allow_process_steps,
            ref cognito_user_pool,
            ref data_buckets,
        } => {
            let launch = allow_launch.then_some(crate::serve::Launching {
                workers: launch_workers,
                process_steps: allow_process_steps,
            });
            let sign_in = match (sign_in, sign_in_client, address) {
                (Some(issuer), Some(client_id), Some(address)) => Some(crate::sign_in::Options {
                    issuer: crate::sign_in::issuer_for(issuer)?,
                    client_id: client_id.clone(),
                    secret: std::env::var("ELRIO_SIGN_IN_SECRET")
                        .ok()
                        .filter(|s| !s.is_empty()),
                    address: address.clone(),
                    front: sign_in_front.clone(),
                }),
                _ => None,
            };
            let cognito = cognito_user_pool
                .as_deref()
                .map(crate::cognito::Cognito::new)
                .transpose()?;
            let listen = listen.clone().unwrap_or_else(crate::local::listen);
            crate::serve::serve(
                &cli,
                &listen,
                ui.clone(),
                launch,
                allow_catalogue,
                sign_in,
                cognito,
                data_buckets,
            )
            .await
        }
    }
}

pub(crate) fn print_json(v: &impl serde::Serialize) -> Result<()> {
    outln!("{}", serde_json::to_string_pretty(v)?)?;
    Ok(())
}

/// Finds the target unless the first parse already did.
async fn target_of(cli: &Cli, file: &Path, launch: &mut LaunchArgs) -> Result<Target> {
    match launch.target.take() {
        Some(t) => Ok(t),
        None => crate::launch::load_target(cli, &file.to_string_lossy()).await,
    }
}

/// Resolves a pipeline from the catalogue, a git source, a folder or a spec
/// file, with the locations given at launch (ARCHITECTURE.md §17).
pub(crate) async fn load_spec_and_resolve(
    cli: &Cli,
    target: &Target,
    launch: &LaunchArgs,
    engine: &Engine,
    asked_by: &Actor,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<Lockfile> {
    let (lock, _) = resolve_with_builds(
        cli,
        target,
        launch,
        engine,
        asked_by,
        Builds::Wait(progress),
    )
    .await?;
    Ok(lock)
}

/// What resolving does about images not built yet.
pub(crate) enum Builds<'a> {
    /// Builds them, telling `progress`, and waits.
    Wait(&'a (dyn Fn(&str) + Sync)),
    /// Starts their builds in the background, and pins them to
    /// [`engine::builds::NOT_BUILT_YET`] in a plan for a preview only.
    Start,
}

/// Builds the images a launch's pixi steps need, or waits for their builds.
pub(crate) async fn build_images(
    cli: &Cli,
    target: &Target,
    launch: &LaunchArgs,
    engine: &Engine,
    asked_by: &Actor,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let (dir, _) = target.prepare(engine.blobs(), &cli.store).await?;
    let wanted = images_wanted(target, launch, &dir)?;
    engine.ensure_built(&wanted, asked_by, progress).await?;
    Ok(())
}

/// The images the pixi steps need, one per folder.
fn images_wanted(
    target: &Target,
    launch: &LaunchArgs,
    dir: &Path,
) -> Result<Vec<engine::builds::Wanted>> {
    // Not those of the steps that the settings leave out. One whose samples
    // decide that may still be among them.
    let has = |n: &core_types::Name| launch.inputs.contains_key(n);
    let applied = engine::settings::apply(&target.spec, &launch.settings, has, |_, _| None);
    let spec = applied.as_ref().map_or(&target.spec, |a| &a.spec);
    let mut wanted = engine::pixi::wanted(spec, dir).map_err(anyhow::Error::msg)?;
    for w in &mut wanted {
        if w.pipeline.is_none() {
            w.pipeline = target.name();
        }
    }
    Ok(wanted)
}

/// Resolves, first making sure the pixi steps' images are built: a run
/// never builds (ARCHITECTURE.md §6.7). Returns the images
/// still being built, with [`Builds::Start`].
pub(crate) async fn resolve_with_builds(
    cli: &Cli,
    target: &Target,
    launch: &LaunchArgs,
    engine: &Engine,
    asked_by: &Actor,
    builds: Builds<'_>,
) -> Result<(Lockfile, Vec<engine::builds::Wanted>)> {
    let (dir, pipeline_version) = target.prepare(engine.blobs(), &cli.store).await?;
    let wanted = images_wanted(target, launch, &dir)?;
    let (built, missing, preview_platform) = match builds {
        Builds::Wait(progress) => (
            engine.ensure_built(&wanted, asked_by, progress).await?,
            Vec::new(),
            None,
        ),
        Builds::Start => {
            let (built, missing) = engine.built_already(&wanted).await?;
            if missing.is_empty() {
                (built, missing, None)
            } else {
                let platform = engine.build_platform().await?;
                start_builds(engine, missing.clone(), asked_by.clone());
                (built, missing, Some(platform))
            }
        }
    };
    // A published version runs the images recorded for it.
    let recorded = match pipeline_version.as_ref() {
        Some(PipelineRef {
            name: Some(name),
            version: Some(version),
            ..
        }) => engine.version_images(name.as_str(), version).await?,
        _ => engine::version_images::VersionImages::default(),
    };
    let cli = cli.clone();
    let spec = target.spec.clone();
    let pipeline = target.name();
    let connected = launch.connected.clone();
    let launch = crate::launch::launch_for(launch)?;
    let lock = tokio::task::spawn_blocking(move || {
        let mut lock = resolve_spec(
            &cli,
            &spec,
            &dir,
            &launch,
            &connected,
            &recorded,
            built,
            preview_platform,
        )?;
        lock.pipeline = pipeline;
        lock.pipeline_version = pipeline_version;
        anyhow::Ok(lock)
    })
    .await??;
    Ok((lock, missing))
}

/// Starts builds of `wanted` in the background, recording failures in the
/// build history and `elrio serve`'s log only.
pub(crate) fn start_builds(engine: &Engine, wanted: Vec<engine::builds::Wanted>, by: Actor) {
    let engine = engine.patient(CancellationToken::new());
    tokio::spawn(async move {
        let progress = |line: &str| tracing::info!(target: "elrio::build", "{line}");
        if let Err(e) = engine.ensure_built(&wanted, &by, &progress).await {
            tracing::warn!(error = %e, "a build started in the background failed");
        }
    });
}

/// The images a catalogue version's pixi steps need, one per folder.
pub(crate) async fn version_images(
    cli: &Cli,
    engine: &Engine,
    name: &str,
    version: &str,
) -> Result<Vec<engine::builds::Wanted>> {
    let target = crate::launch::load_target(cli, &format!("{name}@{version}")).await?;
    let (dir, _) = target.prepare(engine.blobs(), &cli.store).await?;
    let mut wanted = engine::pixi::wanted(&target.spec, &dir).map_err(anyhow::Error::msg)?;
    for w in &mut wanted {
        if w.pipeline.is_none() {
            w.pipeline = target.name();
        }
    }
    Ok(wanted)
}

/// Every problem with a launch's inputs (ARCHITECTURE.md §15), before it is
/// resolved.
pub(crate) async fn check_launch(
    cli: &Cli,
    target: &Target,
    launch: &LaunchArgs,
    engine: &Engine,
) -> Result<Vec<engine::checks::LaunchProblem>> {
    let (dir, _) = target.prepare(engine.blobs(), &cli.store).await?;
    let spec = target.spec.clone();
    let connected = launch.connected.clone();
    let launch = crate::launch::launch_for(launch)?;
    Ok(tokio::task::spawn_blocking(move || {
        let remote = cas::S3Sources::default()
            .without(&launch.closed)
            .only_connected(&connected);
        engine::checks::check_launch(&spec, &dir, &remote, &launch)
    })
    .await?)
}

/// Resolves a spec in `dir`. Blocking: it hashes files and pulls images.
#[allow(clippy::too_many_arguments)]
fn resolve_spec(
    cli: &Cli,
    spec: &core_types::spec::Spec,
    dir: &Path,
    launch: &engine::resolve::Launch,
    connected: &cas::Connected,
    recorded: &engine::version_images::VersionImages,
    built: std::collections::BTreeMap<String, core_types::exec::PinnedImage>,
    preview_platform: Option<String>,
) -> Result<Lockfile> {
    let normalisers = engine::determinism::known();
    let runtime = container_runtime(cli)?;
    let recorded = runtime
        .as_ref()
        .map(|inner| engine::version_images::Recorded {
            images: recorded,
            inner,
        });
    let inner: &dyn ImageResolver = match &recorded {
        Some(images) => images,
        None => &NoImages,
    };
    let images = &engine::builds::Prebuilt {
        built,
        inner,
        preview_platform,
    };
    Ok(resolve_launch(
        spec,
        ResolveOptions {
            spec_dir: dir,
            images,
            normalisers: &normalisers,
            remote: &cas::S3Sources::default()
                .without(&launch.closed)
                .only_connected(connected),
        },
        launch,
    )?)
}

fn parse_run(r: &str) -> Result<RunId> {
    r.parse().map_err(|_| anyhow::anyhow!("invalid run id {r}"))
}

/// The run a person names: its number, as `RNASEQ-14`, or its run ID
/// (ARCHITECTURE.md §18).
pub(crate) async fn resolve_run(log: &engine::eventlog::EventLog, r: &str) -> Result<RunId> {
    let named: core_types::project::RunRef = r.parse()?;
    log.resolve(&named)
        .await?
        .with_context(|| format!("no run {r}; `elrio runs` lists them"))
}

/// How text output names a run: its number, or its ID if it has none.
async fn run_name(log: &engine::eventlog::EventLog, run: RunId) -> Result<String> {
    Ok(log
        .run_number(run)
        .await?
        .map_or_else(|| run.to_string(), |n| n.to_string()))
}

/// `elrio approve` (ARCHITECTURE.md §15.1): lists the waiting requests, or
/// answers one as the operator.
async fn approve(api: &str, request: Option<&str>, no: bool) -> Result<ExitCode> {
    let api = api.trim_end_matches('/');
    let http = reqwest::Client::new();
    let unreachable = |e: reqwest::Error| {
        anyhow::anyhow!("cannot reach elrio serve at {api}: {e}. Is it running?")
    };
    let Some(request) = request else {
        let asked = http.get(format!("{api}/api/v1/requests"));
        let all: Vec<serde_json::Value> = crate::login::signed_in(asked, api)
            .await
            .send()
            .await
            .map_err(unreachable)?
            .error_for_status()?
            .json()
            .await?;
        let waiting: Vec<_> = all.iter().filter(|r| r["state"] == "waiting").collect();
        if waiting.is_empty() {
            outln!("Nothing is waiting for a person.")?;
        }
        for r in waiting {
            let by = match (&r["by"]["name"], &r["by"]["type"]) {
                (serde_json::Value::String(n), _) => n.clone(),
                (_, t) => t.as_str().unwrap_or("someone").to_owned(),
            };
            let actions: Vec<&str> = r["actions"]
                .as_array()
                .map(|a| a.iter().filter_map(|a| a.as_str()).collect())
                .unwrap_or_default();
            // "file COUNT-1 in ATLAS" for a request that starts no run.
            let what = match r["about"].as_str() {
                Some(about) => about.to_owned(),
                None => format!(
                    "start {} ({})",
                    r["pipeline"].as_str().unwrap_or_default(),
                    actions.join(", ")
                ),
            };
            outln!(
                "{}  {by} asks to {what}",
                r["request"].as_str().unwrap_or_default()
            )?;
        }
        return Ok(ExitCode::SUCCESS);
    };
    let answer = http.post(format!("{api}/api/v1/requests/{request}/answer"));
    let res = crate::login::signed_in(answer, api)
        .await
        .json(&serde_json::json!({ "approved": !no, "by": { "type": "operator" } }))
        .send()
        .await
        .map_err(unreachable)?;
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "elrio serve answered {status}: {}",
            body["error"].as_str().unwrap_or_default()
        );
    }
    let kind = body["kind"].as_str().unwrap_or("start");
    let approved = body["approved"].as_bool().unwrap_or(false);
    if !approved {
        let what = match kind {
            "start" => "started",
            "stop_run" => "stopped",
            "clean_up_run" => "deleted",
            _ => "filed",
        };
        outln!("Declined. Nothing was {what}.")?;
        return Ok(ExitCode::SUCCESS);
    }
    let project = body["project"]
        .as_str()
        .map_or_else(|| "no project".to_owned(), |p| format!("project {p}"));
    let run = body["run_id"].as_str().unwrap_or_default();
    let run_name = || async {
        let view: serde_json::Value = http
            .get(format!("{api}/api/v1/runs/{run}"))
            .send()
            .await
            .map_err(unreachable)?
            .json()
            .await
            .unwrap_or_default();
        Ok::<_, anyhow::Error>(view["number"].as_str().unwrap_or(run).to_owned())
    };
    match kind {
        "stop_run" => outln!("Approved. {} is stopping.", run_name().await?)?,
        "clean_up_run" => outln!("Approved. {} is being cleaned up.", run_name().await?)?,
        "file_run" => outln!("Approved. {} is now in {project}.", run_name().await?)?,
        "file_run_in_analysis" => {
            let name = run_name().await?;
            match body["analysis"].as_u64() {
                Some(a) => outln!("Approved. {name} is now in analysis {a}, and so in {project}.")?,
                None => outln!("Approved. {name} is now in no analysis.")?,
            }
        }
        "file_analysis" => outln!(
            "Approved. Analysis {} is now in {project}, with its runs.",
            body["analysis"].as_u64().unwrap_or_default()
        )?,
        _ => outln!("Approved. Run {run} has started; follow it with elrio watch {run}.")?,
    }
    Ok(ExitCode::SUCCESS)
}

/// `--approved-by`: `operator`, or `prompt:<app>`.
fn parse_approver(s: &str) -> Result<Actor> {
    match s.split_once(':') {
        _ if s == "operator" => Ok(Actor::Operator),
        Some(("prompt", app)) if !app.is_empty() => Ok(Actor::Prompt {
            app: app.to_owned(),
        }),
        Some(("account", n)) => match n.parse() {
            Ok(account) => Ok(Actor::Account { account }),
            Err(e) => bail!("--approved-by account:<n>: {e}"),
        },
        _ => bail!("--approved-by takes operator, prompt:<app> or account:<n>, not {s:?}"),
    }
}

/// A person's reuse plan from the command line, if any (ARCHITECTURE.md
/// §16.5). Asking for it is the person's choice, so they are recorded as
/// both proposer and approver.
pub(crate) async fn reuse_plan(
    args: &ReuseArgs,
    log: &engine::eventlog::EventLog,
) -> Result<Option<ReusePlan>> {
    let (from, resume) = match (&args.resume, &args.reuse_from) {
        (Some(_), Some(_)) => bail!("--resume and --reuse-from cannot be used together"),
        (Some(r), None) => (r, true),
        (None, Some(r)) => (r, false),
        (None, None) => {
            if !args.rerun.is_empty() || !args.reuse_only.is_empty() {
                bail!("--rerun and --reuse-only need --resume or --reuse-from");
            }
            return Ok(None);
        }
    };
    let selectors = |v: &[String]| v.iter().cloned().map(StepSelector).collect();
    let select = match (args.rerun.is_empty(), args.reuse_only.is_empty()) {
        (true, true) => Selection::All,
        (false, true) => Selection::Rerun(selectors(&args.rerun)),
        (true, false) => Selection::Only(selectors(&args.reuse_only)),
        (false, false) => {
            bail!("--rerun and --reuse-only cannot be used together: use one or the other")
        }
    };
    Ok(Some(ReusePlan {
        from_run: resolve_run(log, from).await?,
        resume,
        select,
        proposed_by: Actor::Operator,
        approved_by: Some(Actor::Operator),
    }))
}

async fn plan(
    cli: &Cli,
    spec: &Path,
    out: Option<&Path>,
    reuse: &ReuseArgs,
    launch: &mut LaunchArgs,
) -> Result<ExitCode> {
    let engine = open_engine(cli, 1).await?;
    let reuse = reuse_plan(reuse, engine.log()).await?;
    let target = target_of(cli, spec, launch).await?;
    let lock = check_and_resolve(cli, &target, launch, &engine).await?;
    warn_memory(&engine, &lock);
    if let Some(out) = out {
        let mut text = serde_json::to_string_pretty(&lock)?;
        text.push('\n');
        std::fs::write(out, text).with_context(|| format!("write {}", out.display()))?;
    }
    if let Some(reuse) = reuse {
        for w in other_settings(&engine, reuse.from_run, &lock).await? {
            eprintln!("warning: {w}");
        }
        let preview = engine.preview(&lock, reuse).await?;
        if cli.json {
            print_json(&preview)?;
        } else {
            let from = run_name(engine.log(), preview.from_run).await?;
            outln!("plan {}  reusing from {from}", lock.plan_hash)?;
            print_settings(&lock.settings_used(), &lock.left_out)?;
            for s in &preview.steps {
                let what = if s.reused { "reused" } else { "to run" };
                match (&s.reason, s.reused) {
                    (Some(r), false) if r.starts_with("to run") => {
                        outln!("  {:<20} {r}", s.step)?;
                    }
                    (Some(r), _) => outln!("  {:<20} {what}: {r}", s.step)?,
                    (None, _) => outln!("  {:<20} {what}", s.step)?,
                }
            }
            let more = if preview.at_least { " or more" } else { "" };
            outln!("{} reused, {}{more} to run", preview.reused, preview.to_run)?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    let waiting = engine::made::waiting_steps(&lock.plan);
    if cli.json {
        let mut plan = serde_json::json!({ "plan_hash": lock.plan_hash, "steps": lock.plan.steps.keys().collect::<Vec<_>>() });
        if !waiting.is_empty() {
            let counts = engine::launch::step_counts(&lock.plan).into_iter();
            plan["later"] = counts
                .filter(|s| s.made_by.is_some())
                .map(|s| serde_json::json!(s))
                .collect();
        }
        if !lock.plan.settings.is_empty() {
            plan["settings"] = serde_json::json!(lock.plan.settings);
        }
        if !lock.left_out.is_empty() {
            plan["left_out"] = serde_json::json!(lock.left_out);
        }
        print_json(&plan)?;
    } else {
        outln!("{}", lock.plan_hash)?;
        print_settings(&lock.settings_used(), &lock.left_out)?;
        for w in &waiting {
            outln!("  {:<20} to run {w}", w.name.as_str())?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Resolves a launch from a terminal, after the same checks of its inputs
/// that a preview makes (ARCHITECTURE.md §15), listing every problem.
async fn check_and_resolve(
    cli: &Cli,
    target: &Target,
    launch: &LaunchArgs,
    engine: &Engine,
) -> Result<Lockfile> {
    let problems = check_launch(cli, target, launch, engine).await?;
    if !problems.is_empty() {
        let list: Vec<String> = problems
            .iter()
            .map(|p| match &p.samplesheet {
                Some(t) => format!("  - {t}: {}", p.message),
                None => format!("  - {}", p.message),
            })
            .collect();
        let s = if problems.len() == 1 { "" } else { "s" };
        bail!(
            "{} problem{s}, so nothing was run:\n{}",
            problems.len(),
            list.join("\n")
        );
    }
    load_spec_and_resolve(cli, target, launch, engine, &Actor::Operator, &show_build).await
}

/// Shows a build's progress and log on standard error, as it goes.
fn show_build(line: &str) {
    eprintln!("{line}");
}

/// Warns, on standard error, about steps that ask for more memory than
/// Docker has here (ARCHITECTURE.md §6.4).
fn warn_memory(engine: &Engine, lock: &Lockfile) {
    for w in engine.memory_warnings(lock) {
        eprintln!("warning: {w}");
    }
}

/// A run's settings and the steps they leave out, a line each.
fn print_settings(
    settings: &BTreeMap<core_types::Name, core_types::event::SettingUsed>,
    left_out: &BTreeMap<core_types::Name, String>,
) -> Result<()> {
    for (name, s) in settings {
        let value = engine::settings::words(&s.value);
        match s.default.as_ref().filter(|_| s.changed()) {
            Some(d) => {
                let default = engine::settings::words(d);
                outln!("  {name}: {value} (default {default})")?;
            }
            None => outln!("  {name}: {value}")?,
        }
    }
    for (step, why) in left_out {
        outln!("  {:<20} left out: {why}", step.as_str())?;
    }
    Ok(())
}

/// Which settings are not those of the run to reuse from, so that one that
/// was forgotten is noticed (ARCHITECTURE.md §4.6).
pub(crate) async fn other_settings(
    engine: &Engine,
    from: RunId,
    lock: &Lockfile,
) -> Result<Vec<String>> {
    let before = engine.settings_of(from).await?;
    let differ = engine::settings::differences(&before, &lock.plan.settings);
    if differ.is_empty() {
        return Ok(Vec::new());
    }
    let name = run_name(engine.log(), from).await?;
    let all = differ.into_iter();
    Ok(all.map(|d| format!("{d} in {name}")).collect())
}

/// Warns, on standard error, if steps of the run to reuse from have no files
/// in this store, since they then run again.
async fn warn_results_gone(cli: &Cli, engine: &Engine, from: RunId) -> Result<()> {
    let (gone, finished) = engine.results_gone(from).await?;
    if gone > 0 {
        let name = run_name(engine.log(), from).await?;
        let elsewhere = match cli.cas {
            Some(_) => "",
            None => {
                " If you moved or kept them somewhere else, press Ctrl-C and point `--store` at them."
            }
        };
        eprintln!(
            "warning: the files of {gone} of the {finished} steps {name} finished are not in this store, so those steps run again.{elsewhere}"
        );
    }
    let cleaned = engine.cleaned_tasks(from).await?;
    if !cleaned.is_empty() {
        let name = run_name(engine.log(), from).await?;
        let steps: BTreeSet<&str> = cleaned.iter().map(|task| task.base()).collect();
        let steps: Vec<&str> = steps.into_iter().collect();
        eprintln!(
            "warning: {name} was cleaned up, so these of its steps run again: {}",
            steps.join(", ")
        );
    }
    Ok(())
}

pub(crate) async fn open_engine(cli: &Cli, jobs: usize) -> Result<Engine> {
    // Process mode: tasks see the CLI's PATH. Host-specific, never hashed.
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let container = container_runtime(cli)?.map(ContainerExecutor::new);
    let executor = Arc::new(LocalExecutor::new(ProcessExecutor::new(path), container));
    let engine = match (&cli.cas, cli.cache_max_gb) {
        (Some(url), Some(gb)) => {
            std::fs::create_dir_all(&cli.store)?;
            let remote = cas::RemoteStore::s3(url, cli.store.join("tmp").join("download"))?;
            let limit = Some((gb.max(0.0) * 1e9) as u64);
            Engine::open_remote(&cli.store, remote, limit, &cli.db, executor, jobs).await?
        }
        _ => Engine::open(&cli.store, cli.cas.as_deref(), &cli.db, executor, jobs).await?,
    };
    if let Some(cas) = &cli.cas {
        warn_not_in_s3(cli, cas, &engine).await?;
    }
    Ok(engine)
}

/// Warns, on standard error, of folders used as the store before that were
/// never copied to S3: with S3 on, nothing in them is found.
async fn warn_not_in_s3(cli: &Cli, cas: &str, engine: &Engine) -> Result<()> {
    let places = engine::install::Places::open(&cli.store, Some(cas))?;
    let folders = places.earlier_to_copy(&engine.log().install()).await?;
    if folders.is_empty() {
        return Ok(());
    }
    let named: Vec<String> = folders
        .iter()
        .map(|f| f.local.root().display().to_string())
        .collect();
    let store = if cli.store == crate::default_store() {
        String::new()
    } else {
        format!(
            "--store {} ",
            engine::install::shell_word(&cli.store.to_string_lossy())
        )
    };
    eprintln!(
        "warning: elrio kept results and pipelines in {} before, and they may not be in {cas}, so commands that use S3 cannot find them. `elrio {store}--cas {cas} store copy-to-s3` copies them, and deletes nothing.",
        named.join(", ")
    );
    Ok(())
}

async fn load_lock(
    cli: &Cli,
    file: &Path,
    launch: &mut LaunchArgs,
    is_lockfile: bool,
    engine: &Engine,
) -> Result<Lockfile> {
    Ok(if is_lockfile {
        if crate::launch::catalogue_name(&file.to_string_lossy()).is_some() && !file.is_file() {
            bail!("--lockfile takes a lockfile, not a pipeline's name");
        }
        let bytes = std::fs::read(file).with_context(|| format!("read {}", file.display()))?;
        let lock: Lockfile = serde_json::from_slice(&bytes).context("parse lockfile")?;
        if lock.plan.hash()? != lock.plan_hash {
            bail!("lockfile plan_hash does not match its plan; was it edited?");
        }
        lock
    } else {
        let target = target_of(cli, file, launch).await?;
        check_and_resolve(cli, &target, launch, engine).await?
    })
}

/// What `elrio run` runs: a pipeline or spec with its launch values, or a
/// lockfile.
struct RunTarget<'a> {
    file: &'a Path,
    launch: &'a mut LaunchArgs,
    is_lockfile: bool,
    start: engine::run::Start,
}

async fn run(
    cli: &Cli,
    target: RunTarget<'_>,
    jobs: Option<usize>,
    workers: bool,
    scale_cmd: Option<String>,
    reuse: &ReuseArgs,
) -> Result<ExitCode> {
    // A run that `elrio serve` starts has its ID already, and waited there.
    if target.start.run_id.is_none() && crate::machine::launches_held() {
        bail!(
            "elrio is being upgraded, and a run started now could fail or be ended. \
             Start it again once `elrio cloud upgrade` is done"
        );
    }
    // Workers that nothing starts may be of any size.
    let sized = workers && scale_cmd.is_some();
    let engine = if workers {
        open_with_workers(cli, &cli.queue_name, jobs.unwrap_or(256), scale_cmd).await?
    } else {
        open_engine(cli, jobs.unwrap_or(4)).await?
    };
    let mut reuse = reuse_plan(reuse, engine.log()).await?;
    // An agent's plan is the agent's, approved only by whoever agreed to
    // its run; with no one, the engine refuses it.
    if let (Some(plan), Some(agent @ Actor::Agent { .. })) = (&mut reuse, &target.start.started_by)
    {
        plan.proposed_by = agent.clone();
        plan.approved_by = target.start.approved_by.clone();
    }
    let lock = load_lock(cli, target.file, target.launch, target.is_lockfile, &engine).await?;
    // Every run is of a pipeline in the catalogue (ARCHITECTURE.md §18).
    if lock.pipeline.is_none() {
        bail!(
            "{} names no pipeline, and every run is of a pipeline in the catalogue; add \
             \"pipeline\": \"<name>\" to its pipeline.json, naming one from `elrio pipelines`",
            target.file.display()
        );
    }
    // A version published before its images were recorded: this launch does.
    let by = target.start.started_by.clone().unwrap_or(Actor::Operator);
    let others = engine.record_launched_images(&lock, &by).await?;
    if !others.is_empty() {
        let others = others.join(", ");
        if !target.is_lockfile {
            bail!(
                "someone else launched this version for the first time just now, with another \
                 {others}; launch it again to run the same one"
            );
        }
        eprintln!(
            "warning: this lockfile runs another {others} than the one recorded for its version"
        );
    }
    // Workers have their own machines; only a run here is checked.
    if !workers {
        warn_memory(&engine, &lock);
    }
    if sized {
        let too_large = crate::pool::too_large(&lock)?;
        if !too_large.is_empty() {
            bail!("nothing was run: {}", too_large.join("\n"));
        }
    }
    let from = reuse.as_ref().map(|r| r.from_run);
    if let Some(from) = from {
        warn_results_gone(cli, &engine, from).await?;
        for w in other_settings(&engine, from, &lock).await? {
            eprintln!("warning: {w}");
        }
    }
    let cancel = CancellationToken::new();
    let run = engine.run_started(&lock, reuse, cancel.clone(), target.start);
    match or_stopped(&cancel, run).await? {
        Some(report) => print_report(cli, &engine, &report, from).await,
        // Nothing records its end, so it is soon recorded as lost, as if
        // elrio had been killed.
        None => {
            eprintln!(
                "Stopped. `elrio runs` will show the run as lost within a few minutes; --resume carries on from it."
            );
            Ok(ExitCode::from(130))
        }
    }
}

/// How long a run with workers waits to be taken over (ARCHITECTURE.md
/// §14.8), from `ELRIO_TAKE_OVER_WITHIN`, in minutes. Not an option of
/// `elrio run`, whose options are also the names of a pipeline's inputs.
fn held_for() -> Result<std::time::Duration> {
    let said = std::env::var("ELRIO_TAKE_OVER_WITHIN").ok();
    match said.filter(|v| !v.trim().is_empty()) {
        None => Ok(engine::takeover::HELD_FOR),
        Some(v) => held_within(&v),
    }
}

fn held_within(minutes: &str) -> Result<std::time::Duration> {
    // A year. Far more than that is a time that Postgres cannot tell.
    const MOST: u64 = 365 * 24 * 60;
    match minutes.trim().parse::<u64>() {
        Ok(m) if m <= MOST => Ok(std::time::Duration::from_secs(m * 60)),
        _ => bail!(
            "ELRIO_TAKE_OVER_WITHIN must be a whole number of minutes, {MOST} (a year) at most, \
             or 0 for not at all, and is {minutes}"
        ),
    }
}

/// An engine that sends steps to the workers on `queue`.
async fn open_with_workers(
    cli: &Cli,
    queue: &str,
    jobs: usize,
    scale_cmd: Option<String>,
) -> Result<Engine> {
    let queue = Arc::new(engine::queue::PgQueue::connect(&cli.db, queue).await?);
    let scale = scale_cmd.map(|command| engine::queue::ScaleHook {
        command,
        every: std::time::Duration::from_secs(60),
        on_failure: Some(crate::machine::pool_failed),
    });
    let poll = std::time::Duration::from_millis(250);
    let dispatcher = engine::queue::QueueDispatcher::with_scaling(queue, poll, scale);
    Ok(open_engine(cli, jobs).await?.with_dispatcher(dispatcher))
}

/// `elrio runs take-over`.
async fn take_over(
    cli: &Cli,
    run: &str,
    jobs: usize,
    scale_cmd: Option<String>,
) -> Result<ExitCode> {
    let here = open_engine(cli, 1).await?;
    let id = resolve_run(here.log(), run).await?;
    // Its steps are on the queue it started with, whatever this one is.
    let queue = here.log().queue_of(id).await?;
    let queue = queue.as_deref().unwrap_or(&cli.queue_name);
    let engine = open_with_workers(cli, queue, jobs, scale_cmd).await?;
    let cancel = CancellationToken::new();
    match or_stopped(&cancel, engine.take_over(id, cancel.clone())).await? {
        Some(report) => print_report(cli, &engine, &report, None).await,
        None => {
            eprintln!(
                "Stopped. `elrio runs` will show the run as lost within a few minutes; --resume carries on from it."
            );
            Ok(ExitCode::from(130))
        }
    }
}

/// Waits for a run that goes on here. The first Ctrl-C stops it with
/// `cancel`; after a second, nothing waits for it any more (`None`).
async fn or_stopped(
    cancel: &CancellationToken,
    run: impl Future<Output = Result<engine::run::RunReport, engine::run::EngineError>>,
) -> Result<Option<engine::run::RunReport>> {
    let twice = async {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!(
                "Stopping the run. Press Ctrl-C again to stop without waiting for its steps."
            );
            cancel.cancel();
            if tokio::signal::ctrl_c().await.is_ok() {
                return;
            }
        }
        // Signals cannot be listened for.
        std::future::pending().await
    };
    tokio::select! {
        report = run => Ok(Some(report?)),
        // Dropping the run kills its steps.
        () = twice => Ok(None),
    }
}

/// Prints how a run ended, and returns what `elrio run` exits with.
async fn print_report(
    cli: &Cli,
    engine: &Engine,
    report: &engine::run::RunReport,
    from: Option<RunId>,
) -> Result<ExitCode> {
    if cli.json {
        print_json(report)?;
    } else {
        let mut sources: Vec<RunId> = report
            .steps
            .values()
            .filter_map(|s| s.reused_from)
            .collect();
        sources.extend(from);
        let names = engine.log().run_numbers(&sources).await?;
        let name = |r: RunId| {
            names
                .get(&r)
                .map_or_else(|| r.to_string(), |n| n.to_string())
        };
        match from {
            Some(f) => outln!(
                "run {}  plan {}  reusing from {}",
                report.number,
                report.plan_hash,
                name(f)
            )?,
            None => outln!("run {}  plan {}", report.number, report.plan_hash)?,
        }
        for (step, s) in &report.steps {
            match s.reused_from {
                Some(r) => outln!("  {step:<20} reused from {}", name(r))?,
                None => {
                    let how = if s.executed { "executed" } else { "" };
                    outln!("  {step:<20} {:<10} {how}", s.state)?;
                }
            }
            if let Some(f) = &s.failure {
                outln!("      reason: {}", serde_json::to_string(&f.reason)?)?;
                if let Some(dir) = &f.scratch {
                    outln!("      scratch: {dir}")?;
                }
                if let Some(tail) = f.stderr_tail.as_deref().filter(|t| !t.trim().is_empty()) {
                    for line in tail
                        .trim_end()
                        .lines()
                        .rev()
                        .take(10)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        outln!("      | {line}")?;
                    }
                }
            }
        }
        for (input, cause) in &report.failed_inputs {
            outln!("  could not copy input {input}: {cause}")?;
        }
        let reused = report
            .steps
            .values()
            .filter(|s| s.reused_from.is_some())
            .count();
        match from {
            Some(f) if reused > 0 => outln!(
                "{:?}: {reused} {} reused from {}",
                report.status,
                if reused == 1 { "step" } else { "steps" },
                name(f)
            )?,
            _ => outln!("{:?}", report.status)?,
        }
    }
    Ok(exit_for(report.status))
}

/// How a worker chooses its tasks, and where it runs.
struct Machine {
    placement: engine::queue::Placement,
    cloud: Option<engine::cloud::CloudNotices>,
}

/// How much work a worker takes on at once.
struct Size {
    jobs: Option<usize>,
    cpus: Option<u32>,
    memory_gb: Option<f64>,
    takes: engine::queue::Takes,
}

/// `8:29000`, as the worker pool writes a size of machine.
pub fn smaller_size(s: &str) -> Result<(u32, u64), String> {
    s.split_once(':')
        .and_then(|(cpus, mb)| Some((cpus.parse().ok()?, mb.parse().ok()?)))
        .ok_or_else(|| "give CPUs and MB, such as 8:29000".to_owned())
}

async fn worker(
    cli: &Cli,
    id: Option<String>,
    lease: u64,
    max_claims: u32,
    size: Size,
    idle_exit: Option<u64>,
    Machine { placement, cloud }: Machine,
) -> Result<ExitCode> {
    use std::time::Duration;
    let id = id.unwrap_or_else(|| {
        let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "worker".into());
        format!("{host}-{}-{}", std::process::id(), ulid::Ulid::generate())
    });
    let queue = Arc::new(engine::queue::PgQueue::connect(&cli.db, &cli.queue_name).await?);
    let cpus = size.cpus.unwrap_or_else(|| {
        std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(1))
    });
    let memory_mb = size.memory_gb.map(|gb| (gb.max(0.0) * 1000.0) as u64);
    let jobs = size.jobs.unwrap_or(usize::MAX);
    let engine = open_engine(cli, jobs.min(256)).await?;
    let cfg = engine::worker::WorkerConfig {
        id: id.clone(),
        lease: Duration::from_secs(lease.max(1)),
        max_claims,
        concurrency: jobs,
        cpus,
        memory_mb,
        poll: Duration::from_millis(500),
        idle_exit: idle_exit.map(Duration::from_secs),
        placement,
        takes: size.takes,
        cloud,
    };
    // Ctrl-C or SIGTERM (e.g. a spot interruption): stop claiming, finish
    // running attempts, exit.
    let shutdown = CancellationToken::new();
    tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let term = async {
                match term.as_mut() {
                    Some(t) => {
                        t.recv().await;
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                () = term => {}
            }
            shutdown.cancel();
        }
    });
    eprintln!(
        "worker {id} serving queue {:?} with {cpus} CPUs, memory {}",
        cli.queue_name,
        memory_mb.map_or("untracked".into(), |m| format!(
            "{:.1} GB",
            m as f64 / 1000.0
        ))
    );
    let stats = engine::worker::run_worker(engine, queue, cfg, shutdown).await?;
    eprintln!(
        "worker {id} done: {} completed, {} lost, {} bytes downloaded, {} uploaded",
        stats.completed, stats.lost, stats.downloaded, stats.uploaded
    );
    if stats.left_for_faults {
        eprintln!(
            "worker {id} left because this machine kept failing its steps: each went back to the queue with its reason, for another machine"
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn exit_for(status: RunStatus) -> ExitCode {
    match status {
        RunStatus::Succeeded => ExitCode::SUCCESS,
        RunStatus::Failed => ExitCode::from(1),
        RunStatus::Cancelled => ExitCode::from(130),
    }
}

#[derive(Debug, serde::Serialize)]
struct StatusReport {
    run_id: RunId,
    number: Option<core_types::project::RunNumber>,
    title: Option<String>,
    plan_hash: Option<String>,
    /// `None` if the run never finished (e.g. the engine was killed).
    status: Option<RunStatus>,
    /// For an unfinished run: `running` while its orchestrator is seen, then
    /// `interrupted` while another may take it over, then `lost`. `None` when finished or when the orchestrator kept no record.
    liveness: Option<&'static str>,
    /// While it is interrupted: when it was last seen, and until when it
    /// waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    interrupted: Option<engine::view::InterruptedView>,
    /// Each time that another orchestrator took it over.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    taken_over: Vec<engine::view::TakeoverView>,
    /// Seconds since the orchestrator was last seen, and on which host.
    last_seen_s: Option<f64>,
    host: Option<String>,
    sources: SourceProgress,
    /// What ended a failed run, as its history records it.
    reason: Option<core_types::event::RunFailure>,
    /// Who asked for it to stop, if anyone did.
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<engine::view::StopView>,
    /// Its cleanup, if its intermediate files were deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    cleanup: Option<engine::view::CleanupView>,
    /// The pipeline's settings, and the steps that they left out.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    settings: BTreeMap<core_types::Name, core_types::event::SettingUsed>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    left_out: BTreeMap<core_types::Name, String>,
    steps: BTreeMap<String, &'static str>,
    /// Why each failed step failed.
    failures: BTreeMap<String, core_types::event::FailureReason>,
    /// The run each reused step was reused from.
    reused_from: BTreeMap<String, RunId>,
}

/// How far mirroring a run's sources has got.
#[derive(Debug, Default, serde::Serialize)]
struct SourceProgress {
    total: usize,
    mirrored: usize,
    /// Bytes of the mirrored sources, and of those new to the store in this run.
    mirrored_bytes: u64,
    fetched_bytes: u64,
}

/// A run as it stands now, from this computer's database.
async fn run_here(cli: &Cli, run: Option<&str>) -> Result<engine::view::RunView> {
    let engine = open_engine(cli, 1).await?;
    let run_id: RunId = match run {
        Some(r) => resolve_run(engine.log(), r).await?,
        None => engine
            .log()
            .latest_run()
            .await?
            .context("no runs recorded in this store")?,
    };
    let events = engine.log().run_events(run_id).await?;
    if events.is_empty() {
        bail!("run {run_id} not found");
    }
    let mut fold = engine::view::RunFold::new(run_id);
    for e in &events {
        fold.apply(e)?;
    }
    fold.apply_waiting(&engine.log().waiting_attempts(&[run_id]).await?);
    if fold.view().status.is_none() {
        fold.settle(engine.log().run_last_seen(run_id).await?);
    }
    let mut view = fold.into_view();
    engine::view::place(engine.log(), &mut view).await?;
    Ok(view)
}

async fn status(cli: &Cli, server: Option<&Server>, run: Option<&str>) -> Result<ExitCode> {
    let view = match server {
        Some(s) => s.run(&s.run_named(run).await?).await?,
        None => run_here(cli, run).await?,
    };
    let run_id = view.run_id;
    let status = view.status;
    let sources = SourceProgress {
        total: view.inputs.total,
        mirrored: view.inputs.copied,
        mirrored_bytes: view.inputs.copied_bytes,
        fetched_bytes: view.inputs.fetched_bytes,
    };
    // A recorded loss, or else what the liveness table says.
    let seen = match (status, &view.lost) {
        (Some(_), _) => None,
        (None, Some(lost)) => {
            let ago = (engine::live::now_ms() - lost.last_seen_ms) as f64 / 1000.0;
            let ago = ago.max(engine::run::RUN_LOST_AFTER.as_secs_f64());
            Some((lost.host.clone(), ago))
        }
        (None, None) => view.host.clone().zip(view.last_seen_s),
    };
    let liveness = seen.as_ref().map(|_| view.state.name());
    let interrupted = view.interrupted.clone();
    let report = StatusReport {
        run_id,
        number: view.number.clone(),
        title: view.title.clone(),
        plan_hash: view.plan_hash.map(|h| h.to_hex()),
        status,
        liveness,
        interrupted,
        taken_over: view.taken_over.clone(),
        last_seen_s: seen.as_ref().map(|(_, ago)| *ago),
        host: seen.map(|(host, _)| host),
        sources,
        reason: view.reason.clone(),
        stop: view.stop.clone(),
        cleanup: view.cleanup.clone(),
        settings: view.chosen.clone(),
        left_out: view.left_out.clone(),
        steps: view
            .steps
            .iter()
            .map(|(k, v)| (k.clone(), v.state.label()))
            .collect(),
        failures: view
            .steps
            .iter()
            .filter(|(_, v)| v.state == engine::view::StepState::Failed)
            .filter_map(|(k, v)| v.failure.clone().map(|f| (k.clone(), f)))
            .collect(),
        reused_from: view
            .steps
            .iter()
            .filter_map(|(k, v)| v.reused_from.map(|r| (k.clone(), r)))
            .collect(),
    };
    if cli.json {
        print_json(&report)?;
    } else {
        let name = report
            .number
            .as_ref()
            .map_or_else(|| run_id.to_string(), ToString::to_string);
        let status = match (report.status, report.liveness, report.last_seen_s) {
            (Some(s), _, _) => format!("{s:?}"),
            (None, Some("running"), _) if report.stop.is_some() => "stopping".into(),
            (None, Some("running"), _) => "running".into(),
            (None, Some("interrupted"), Some(ago)) => interrupted_words(&report, ago),
            (None, Some(_), Some(ago)) => format!(
                "orchestrator lost (last seen {} ago on {}); carry on with --resume {name}",
                human_duration(ago),
                report.host.as_deref().unwrap_or("?")
            ),
            _ => "not finished (the engine stopped, or predates liveness records)".into(),
        };
        outln!("run {name}  {status}")?;
        if let Some(t) = &report.title {
            outln!("  title: {t}")?;
        }
        for t in &report.taken_over {
            let ago = (engine::live::now_ms() - t.ts_ms) as f64 / 1000.0;
            let silent = (t.ts_ms - t.last_seen_ms) as f64 / 1000.0;
            outln!(
                "  taken over {} ago on {}, after {} was silent for {}",
                human_duration(ago),
                t.host,
                t.from_host,
                human_duration(silent)
            )?;
        }
        if report.liveness == Some("interrupted") {
            outln!("  carry it on with `elrio runs take-over {name}`, unless `elrio serve` does")?;
        }
        if let Some(reason) = &report.reason {
            outln!("  why: {reason}")?;
        }
        if let Some(stop) = &report.stop {
            outln!("  {}", stop.words(report.status))?;
        }
        if let Some(cleanup) = &report.cleanup {
            outln!("  {}", cleanup.words())?;
        }
        print_settings(&report.settings, &report.left_out)?;
        let p = &report.sources;
        if p.total > 0 {
            let gb = |b: u64| b as f64 / 1e9;
            outln!(
                "  sources: {}/{} mirrored, {:.1} GB ({:.1} GB new to the store this run)",
                p.mirrored,
                p.total,
                gb(p.mirrored_bytes),
                gb(p.fetched_bytes)
            )?;
        }
        for (step, state) in &report.steps {
            match (report.reused_from.get(step), report.failures.get(step)) {
                (Some(r), _) => outln!("  {step:<20} reused from {r}")?,
                (None, Some(why)) => outln!("  {step:<20} {state}: {why}")?,
                (None, None) => outln!("  {step:<20} {state}")?,
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Such as "interrupted: its orchestrator on head-1 was last seen 5m ago;
/// waiting 55m more to be taken over".
fn interrupted_words(report: &StatusReport, ago: f64) -> String {
    let left = report.interrupted.as_ref().map_or(0.0, |i| {
        (i.until_ms - engine::live::now_ms()) as f64 / 1000.0
    });
    format!(
        "interrupted: its orchestrator on {} was last seen {} ago; waiting {} more to be taken over",
        report.host.as_deref().unwrap_or("?"),
        human_duration(ago),
        human_duration(left)
    )
}

fn human_duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..=119 => format!("{s}s"),
        120..=7199 => format!("{}m", s / 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}

async fn provenance(
    cli: &Cli,
    server: Option<&Server>,
    blob: &str,
    recursive: bool,
) -> Result<ExitCode> {
    let blob: core_types::Digest = blob.parse()?;
    let prov = match server {
        Some(s) => {
            let recursive = recursive.to_string();
            let path = ["files", &blob.to_string(), "provenance"];
            s.get(&path, &[("recursive", &recursive)]).await?
        }
        None => {
            let engine = open_engine(cli, 1).await?;
            engine.provenance(blob, recursive).await?
        }
    };
    if cli.json {
        print_json(&prov)?;
    } else if prov.producers.is_empty() {
        outln!(
            "{blob}: no producing task recorded (a source input, or not produced in this store)"
        )?;
    } else {
        print_provenance(&prov, 0)?;
    }
    Ok(if prov.producers.is_empty() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

fn print_provenance(prov: &engine::provenance::Provenance, depth: usize) -> Result<()> {
    let pad = "  ".repeat(depth);
    if prov.producers.is_empty() {
        outln!("{pad}{}  (source)", prov.blob)?;
    }
    for p in &prov.producers {
        outln!(
            "{pad}{}  <- step {} (outputs: {})",
            prov.blob,
            p.step,
            p.as_outputs.join(", ")
        )?;
        outln!(
            "{pad}  task {}  run {}  hermetic {}",
            p.task_hash,
            p.run_id,
            p.hermetic
        )?;
        if !p.reused_by.is_empty() {
            let runs: Vec<String> = p.reused_by.iter().map(ToString::to_string).collect();
            outln!("{pad}  reused by run {}", runs.join(", "))?;
        }
        for (k, v) in &p.params {
            outln!("{pad}  param {k} = {}", v.render())?;
        }
        let above = |shown: bool| match shown {
            true => "  (already shown above)",
            false => "",
        };
        for t in &p.tables {
            let above = above(t.already_shown);
            outln!(
                "{pad}  runs over the table {} of step {} = {}{above}",
                t.output,
                t.step,
                t.digest
            )?;
            if let Some(inner) = &t.provenance {
                print_provenance(inner, depth + 2)?;
            }
        }
        for (k, input) in &p.inputs {
            for i in &input.items {
                let above = above(i.already_shown);
                outln!("{pad}  input {k} ({}) = {}{above}", i.stage_as, i.digest)?;
                if let Some(inner) = &i.provenance {
                    print_provenance(inner, depth + 2)?;
                }
            }
        }
    }
    Ok(())
}

/// How a step ended in one of two runs that are compared.
fn how_it_ended(s: engine::view::StepState) -> &'static str {
    use engine::view::StepState as S;
    match s {
        S::Succeeded | S::Committed | S::Reused => "finished",
        S::Failed => "failed",
        S::Cancelled => "was cancelled",
        S::Queued | S::Running => "has not finished",
        S::Pending | S::Ready | S::Skipped => "did not run",
    }
}

async fn compare(cli: &Cli, server: Option<&Server>, a: &str, b: &str) -> Result<ExitCode> {
    use engine::compare::StepStatus;
    use engine::view::StepState;
    let report = match server {
        Some(s) => {
            let (a, b) = (s.run_named(Some(a)).await?, s.run_named(Some(b)).await?);
            let found: engine::compare::RunComparison =
                s.get(&["runs", &a, "compare", &b], &[]).await?;
            found.report
        }
        None => {
            let engine = open_engine(cli, 1).await?;
            let a = resolve_run(engine.log(), a).await?;
            let b = resolve_run(engine.log(), b).await?;
            match engine.compare(a, b, u64::MAX).await {
                Ok(r) => r,
                Err(engine::run::EngineError::RunNotFound(run)) => {
                    eprintln!("error: run {run} not found");
                    return Ok(ExitCode::from(2));
                }
                Err(e) => return Err(e.into()),
            }
        }
    };
    let (a, b) = (report.a, report.b);
    if cli.json {
        print_json(&report)?;
    } else {
        outln!("compare {a}  {b}")?;
        for (name, s) in &report.settings {
            let show = |v: &Option<core_types::spec::ParamValue>| {
                v.as_ref()
                    .map_or_else(|| "not there".to_owned(), engine::settings::words)
            };
            outln!("  setting {name}: {} → {}", show(&s.a), show(&s.b))?;
        }
        for (step, c) in &report.steps {
            let what = match c.status {
                StepStatus::Same => "same".to_owned(),
                StepStatus::Reused => match (c.a_from, c.b_from) {
                    (_, Some(r)) | (Some(r), None) => format!("same (reused from {r})"),
                    (None, None) => "same (reused)".to_owned(),
                },
                StepStatus::Differs => format!(
                    "differs: {}",
                    c.changes
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                StepStatus::DiffersThoughNothingChanged => "differs though nothing changed".into(),
                StepStatus::Unfinished => {
                    let ended = |s: Option<StepState>| s.map_or("did not run", how_it_ended);
                    let (in_a, in_b) = (ended(c.a_state), ended(c.b_state));
                    let mut said = if in_a != in_b {
                        format!("{in_a} in {a}, {in_b} in {b}")
                    } else if in_a == "did not run" {
                        "did not run in either".to_owned()
                    } else {
                        format!("{in_a} in both")
                    };
                    for change in &c.changes {
                        said.push_str(&format!("; {change}"));
                    }
                    said
                }
                StepStatus::OnlyInA => format!("only in {a}"),
                StepStatus::OnlyInB => format!("only in {b}"),
            };
            outln!("  {step:<20} {what}")?;
            if c.status == StepStatus::DiffersThoughNothingChanged {
                for (name, o) in c.outputs.iter().filter(|(_, o)| !o.same) {
                    outln!("      {name}: differs")?;
                    for w in &o.warnings {
                        outln!("        {w}")?;
                    }
                }
            }
            if let Some(out) = &c.outside {
                let mut parts = Vec::new();
                if let Some((x, y)) = out.cpus {
                    parts.push(format!("CPUs {x} → {y}"));
                }
                if let Some((x, y)) = out.memory_mb {
                    parts.push(format!("memory {x} MB → {y} MB"));
                }
                outln!("      not part of the fingerprint: {}", parts.join(", "))?;
            }
        }
        for run in &report.may_have_more {
            outln!("  {run} did not get to every step, so some may be missing here")?;
        }
    }
    Ok(if report.same() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// Where `elrio runs` reads from.
enum Runs<'a> {
    Through(&'a Server),
    Here(Box<Engine>),
}

async fn runs(
    cli: &Cli,
    server: Option<&Server>,
    limit: i64,
    filter: &engine::view::RunFilter,
) -> Result<ExitCode> {
    let limit = limit.max(1);
    let from = match server {
        Some(s) => Runs::Through(s),
        None => Runs::Here(Box::new(open_engine(cli, 1).await?)),
    };
    if let Some(p) = filter.projects.first() {
        let exists = match &from {
            Runs::Through(s) => s
                .get::<Vec<engine::projects::ProjectView>>(&["projects"], &[])
                .await?
                .iter()
                .any(|v| v.key == *p),
            Runs::Here(e) => e.log().projects().exists(p).await?,
        };
        if !exists {
            bail!("there is no project {p}; `elrio projects` lists them");
        }
    }
    if let Some(a) = filter.analysis {
        let exists = match &from {
            Runs::Through(s) => s
                .get::<Vec<engine::analyses::AnalysisSummary>>(&["analyses"], &[])
                .await?
                .iter()
                .any(|v| v.number == a),
            Runs::Here(e) => e.log().analyses().get(a).await?.is_some(),
        };
        if !exists {
            bail!("there is no analysis {a}; `elrio analyses` lists them");
        }
    }
    let runs = match &from {
        Runs::Through(s) => s.runs(usize::try_from(limit)?, filter).await?,
        Runs::Here(e) => engine::view::list_runs(e, None, limit, filter).await?,
    };
    if cli.json {
        print_json(&runs)?;
        return Ok(ExitCode::SUCCESS);
    }
    let sources: Vec<RunId> = runs.iter().filter_map(|r| r.reuse_from).collect();
    let names = match &from {
        Runs::Through(s) => s.numbers(&sources, &runs).await?,
        Runs::Here(e) => e.log().run_numbers(&sources).await?,
    };
    let name_of = |r: &engine::view::RunSummary| {
        r.number
            .as_ref()
            .map_or_else(|| r.run_id.to_string(), ToString::to_string)
    };
    // Numbers such as RNASEQ-DRAFT-12 are long: one column fits them all.
    let width = runs
        .iter()
        .map(|r| name_of(r).len())
        .max()
        .unwrap_or(0)
        .max(10);
    for r in &runs {
        let state = serde_json::to_value(r.state)?
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let took = match (r.started_ms, r.ended_ms) {
            (Some(s), Some(e)) => human_duration((e - s) as f64 / 1000.0),
            (Some(s), None) => human_duration((engine::live::now_ms() - s) as f64 / 1000.0),
            _ => "?".into(),
        };
        let n = &r.steps;
        let name = name_of(r);
        let mut line = format!(
            "{name:<width$} {state:<11} {took:>7}  {}/{}{} done",
            n.done + n.reused,
            if n.at_least { "at least " } else { "" },
            n.total
        );
        if let Some(p) = &r.pipeline {
            line.push_str(&format!("  {p}"));
        }
        if let Some(from) = r.reuse_from {
            let from = names
                .get(&from)
                .map_or_else(|| from.to_string(), ToString::to_string);
            line.push_str(&format!("  {} reused from {from}", n.reused));
        }
        if let Some(t) = &r.title {
            line.push_str(&format!("  \"{t}\""));
        }
        outln!("{line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// "2 files (5 GB)".
fn files_words(files: u64, bytes: u64) -> String {
    let word = if files == 1 { "file" } else { "files" };
    format!("{files} {word} ({})", human_bytes(bytes))
}

/// `elrio runs clean-up` (ARCHITECTURE.md §16.9), recorded as the operator.
async fn clean_up(cli: &Cli, engine: &Engine, run: &str, yes: bool) -> Result<ExitCode> {
    use engine::cleanup::{Cleaned, Cleaner};
    let id = resolve_run(engine.log(), run).await?;
    let name = run_name(engine.log(), id).await?;
    let before = engine::view::load_run(engine, id)
        .await?
        .and_then(|v| v.cleanup);
    // One that was interrupted was agreed to already.
    if before.is_none() {
        let p = engine.cleanup_preview(id).await?;
        if cli.json && !yes {
            print_json(&p)?;
            return Ok(ExitCode::SUCCESS);
        }
        if !cli.json {
            outln!(
                "Cleaning up {name} deletes {}:",
                files_words(p.files, p.bytes)
            )?;
            let inputs = (p.input_files > 0).then(|| {
                let what = "its copies of its inputs".to_owned();
                (what, files_words(p.input_files, p.input_bytes))
            });
            let parts = p.parts.iter().map(|part| {
                let what = format!("{}.{}", part.step, part.output);
                let files = files_words(part.files, part.bytes);
                let whole = if part.folder { ", a whole folder" } else { "" };
                (what, format!("{files}{whole}"))
            });
            let lines: Vec<(String, String)> = parts.chain(inputs).collect();
            let width = lines.iter().map(|(what, _)| what.len()).max().unwrap_or(0);
            for (what, files) in &lines {
                outln!("  {what:<width$}  {files}")?;
            }
            if p.parts.iter().any(|part| part.folder) {
                outln!("{}", engine::cleanup::WHOLE_FOLDERS)?;
            }
            if p.frees_bytes < p.bytes {
                outln!(
                    "That frees {}: other runs or elrio's imported files share the rest.",
                    human_bytes(p.frees_bytes)
                )?;
            }
            outln!(
                "Its results, history and logs stay. A later run that reuses {name} runs these steps again."
            )?;
            outln!(
                "{}",
                if p.in_s3 {
                    "An install on AWS can get a deleted file back for 7 days. In any other bucket, that depends on the bucket."
                } else {
                    "The files are deleted from this computer at once, and can't be got back."
                }
            )?;
        }
        if !yes && !crate::cloud::confirmed(&format!("cleaning up {name}"))? {
            outln!("Nothing was deleted.")?;
            return Ok(ExitCode::SUCCESS);
        }
    }
    let by = Cleaner::Asked {
        by: Actor::Operator,
        approved_by: None,
    };
    let cleaned = engine.clean_up(id, by).await?;
    if cli.json {
        let (files, bytes) = match cleaned {
            Cleaned::Now { files, bytes } => (files, bytes),
            Cleaned::Before => (0, 0),
        };
        print_json(&serde_json::json!({
            "run_id": id, "deleted_files": files, "deleted_bytes": bytes
        }))?;
        return Ok(ExitCode::SUCCESS);
    }
    match cleaned {
        Cleaned::Now { files, bytes } => outln!(
            "{name} is cleaned up: {} deleted.",
            files_words(files, bytes)
        )?,
        Cleaned::Before => outln!("{name} is cleaned up already.")?,
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio runs title` and `elrio runs file` (ARCHITECTURE.md §18).
async fn runs_action(cli: &Cli, action: &crate::RunsAction) -> Result<ExitCode> {
    if let crate::RunsAction::TakeOver {
        run,
        jobs,
        scale_cmd,
    } = action
    {
        return take_over(cli, run, *jobs, scale_cmd.clone()).await;
    }
    let engine = open_engine(cli, 1).await?;
    let log = engine.log();
    match action {
        crate::RunsAction::CleanUp { run, yes } => {
            return clean_up(cli, &engine, run, *yes).await;
        }
        crate::RunsAction::TakeOver { .. } => unreachable!("returned above"),
        crate::RunsAction::SignOff {
            run,
            accept,
            reject,
            superseded_by,
            clear,
        } => {
            use core_types::event::Verdict;
            let id = resolve_run(log, run).await?;
            let name = run_name(log, id).await?;
            let verdict = match (accept, reject, superseded_by, clear) {
                (true, ..) => Verdict::Accepted,
                (_, Some(reason), ..) => Verdict::Rejected {
                    reason: reason.clone(),
                },
                (_, _, Some(other), _) => Verdict::Superseded {
                    by_run: resolve_run(log, other).await?,
                },
                _ => Verdict::Cleared,
            };
            let words = match &verdict {
                Verdict::Superseded { by_run } => {
                    format!("superseded by {}", run_name(log, *by_run).await?)
                }
                Verdict::Cleared => "without a verdict".to_owned(),
                v => engine::eventlog::verdict_words(v).to_owned(),
            };
            let changed = log.sign_off(id, verdict, Some(Actor::Operator)).await?;
            let place = log.run_place(id).await?;
            let analysis = match place.analysis {
                Some(a) => {
                    let aname = log
                        .analyses()
                        .get(a)
                        .await?
                        .map(|v| v.name)
                        .unwrap_or_default();
                    format!("analysis {a}, {aname}")
                }
                None => "no analysis".to_owned(),
            };
            let state = if changed { "" } else { "already " };
            outln!("{name} is {state}{words} in {analysis}.")?;
        }
        crate::RunsAction::File {
            run,
            project,
            no_project,
            analysis,
            no_analysis,
        } => {
            use engine::eventlog::Filing;
            let id = resolve_run(log, run).await?;
            let name = run_name(log, id).await?;
            let by = || Some(Actor::Operator);
            if *no_analysis {
                let changed = log.file_run(id, Filing::Analysis(None), by()).await?;
                let state = if changed { "now" } else { "already" };
                outln!("{name} is {state} in no analysis.")?;
            }
            if let Some(a) = *analysis {
                let changed = log.file_run(id, Filing::Analysis(Some(a)), by()).await?;
                let found = log.analyses().get(a).await?;
                let aname = found.as_ref().map(|v| v.name.clone()).unwrap_or_default();
                if changed {
                    let project = found
                        .and_then(|v| v.project)
                        .map_or_else(|| "no project".to_owned(), |p| format!("project {p}"));
                    outln!("{name} is now in analysis {a}, {aname}, and so in {project}.")?;
                } else {
                    outln!("{name} is already in analysis {a}, {aname}.")?;
                }
            }
            if project.is_some() || *no_project {
                let to = if *no_project { None } else { project.clone() };
                let changed = log.file_run(id, Filing::Project(to.clone()), by()).await?;
                let state = if changed { "now" } else { "already" };
                match to {
                    Some(key) => {
                        let projects = log.projects().list().await?;
                        let full = projects
                            .iter()
                            .find(|p| p.key == key)
                            .map_or_else(|| key.to_string(), |p| format!("{key}, {}", p.name));
                        outln!("{name} is {state} in project {full}.")?
                    }
                    None => outln!("{name} is {state} in no project.")?,
                }
            }
        }
        crate::RunsAction::Title { run, title } => {
            let id = resolve_run(log, run).await?;
            log.title_run(id, Some(title), Some(Actor::Operator))
                .await?;
            let name = run_name(log, id).await?;
            match title.trim() {
                "" => outln!("{name} has no title now.")?,
                t => outln!("{name} is now titled \"{t}\".")?,
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio analyses` and its subcommands (ARCHITECTURE.md §18).
/// "is now an admin", or "now has the role launch".
fn role_words(role: core_types::account::Role) -> String {
    match role {
        core_types::account::Role::Admin => "is now an admin".to_owned(),
        r => format!("now has the role {r}"),
    }
}

/// `elrio accounts` (ARCHITECTURE.md §19), on the server machine, recorded
/// as the operator.
async fn accounts(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&crate::AccountsAction>,
) -> Result<ExitCode> {
    let Some(action) = action else {
        let list = match server {
            Some(s) => s.get(&["accounts"], &[]).await?,
            None => open_engine(cli, 1).await?.log().accounts().list().await?,
        };
        return print_accounts(cli, &list);
    };
    let engine = open_engine(cli, 1).await?;
    let accounts = engine.log().accounts();
    let find = |s: String| {
        let accounts = accounts.clone();
        async move {
            accounts
                .find(&s)
                .await?
                .filter(|p| !p.removed)
                .ok_or_else(|| {
                    anyhow::anyhow!("nobody on the list is {s}; `elrio accounts` lists them")
                })
        }
    };
    match action {
        crate::AccountsAction::Add {
            if_no_admin: true, ..
        } if accounts.has_admin().await? => {
            outln!("There is an admin already: nobody was added.")?;
        }
        crate::AccountsAction::Add {
            email, name, role, ..
        } => {
            let p = accounts.add(email, name, *role, Actor::Operator).await?;
            let with = match role {
                core_types::account::Role::Admin => "an admin".to_owned(),
                r => format!("with the role {r}"),
            };
            outln!(
                "Added {} ({}) as account {}, {with}.",
                p.name,
                p.email,
                p.number
            )?;
        }
        crate::AccountsAction::Role { account, role } => {
            let p = find(account.clone()).await?;
            accounts.set_role(p.number, *role, Actor::Operator).await?;
            outln!("{} (account {}) {}.", p.name, p.number, role_words(*role))?;
        }
        crate::AccountsAction::Remove { account } => {
            let p = find(account.clone()).await?;
            accounts.remove(p.number, Actor::Operator).await?;
            outln!(
                "Removed {} (account {}): they can no longer log in.",
                p.name,
                p.number
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_accounts(cli: &Cli, list: &[engine::accounts::Account]) -> Result<ExitCode> {
    if cli.json {
        print_json(&list)?;
        return Ok(ExitCode::SUCCESS);
    }
    if list.is_empty() {
        outln!(
            "Nobody yet. Add the first admin with elrio accounts add <email> --name <name> --role admin."
        )?;
    }
    let width =
        |f: &dyn Fn(&engine::accounts::Account) -> usize| list.iter().map(f).max().unwrap_or(0);
    let numw = width(&|p| p.number.to_string().len());
    let nw = width(&|p| p.name.chars().count());
    let ew = width(&|p| p.email.chars().count());
    for p in list {
        let role = if p.removed {
            "removed".to_owned()
        } else {
            p.role.to_string()
        };
        outln!(
            "{:<numw$}  {:<nw$}  {:<ew$}  {role}",
            p.number,
            p.name,
            p.email
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

async fn analyses(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&crate::AnalysesAction>,
) -> Result<ExitCode> {
    let Some(action) = action else {
        let list = match server {
            Some(s) => s.get(&["analyses"], &[]).await?,
            None => open_engine(cli, 1).await?.log().analyses().list().await?,
        };
        return print_analyses(cli, &list);
    };
    let engine = open_engine(cli, 1).await?;
    let log = engine.log();
    let analyses = log.analyses();
    let project_named = |key: &core_types::project::ProjectKey,
                         list: &[engine::projects::ProjectView]| {
        list.iter()
            .find(|p| &p.key == key)
            .map_or_else(|| key.to_string(), |p| format!("{key}, {}", p.name))
    };
    match action {
        crate::AnalysesAction::Add { name, project } => {
            let n = analyses
                .create(name, project.as_ref(), Some(Actor::Operator))
                .await?;
            match project {
                Some(p) => outln!("Added analysis {n}, {}, in project {p}.", name.trim())?,
                None => outln!("Added analysis {n}, {}.", name.trim())?,
            }
        }
        crate::AnalysesAction::Rename { analysis, name } => {
            analyses
                .rename(*analysis, name, Some(Actor::Operator))
                .await?;
            outln!("Analysis {analysis} is now named {}.", name.trim())?;
        }
        crate::AnalysesAction::File {
            analysis,
            project,
            no_project,
        } => {
            let to = if *no_project { None } else { project.as_ref() };
            let changed = analyses.file(*analysis, to, Some(Actor::Operator)).await?;
            let projects = log.projects().list().await?;
            let place = to.map_or_else(
                || "no project".to_owned(),
                |p| format!("project {}", project_named(p, &projects)),
            );
            if changed {
                let runs = analyses.get(*analysis).await?.map_or(0, |v| v.runs);
                let with = match runs {
                    0 => String::new(),
                    1 => ", with its 1 run".to_owned(),
                    n => format!(", with its {n} runs"),
                };
                outln!("Analysis {analysis} is now in {place}{with}.")?;
            } else {
                outln!("Analysis {analysis} is already in {place}.")?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_analyses(cli: &Cli, list: &[engine::analyses::AnalysisSummary]) -> Result<ExitCode> {
    if cli.json {
        print_json(&list)?;
        return Ok(ExitCode::SUCCESS);
    }
    if list.is_empty() {
        outln!("No analyses yet.")?;
    }
    let project = |v: &engine::analyses::AnalysisSummary| {
        v.project
            .as_ref()
            .map_or_else(|| "–".to_owned(), ToString::to_string)
    };
    let numw = list
        .iter()
        .map(|v| v.number.to_string().len())
        .max()
        .unwrap_or(0);
    let nw = list
        .iter()
        .map(|v| v.name.chars().count())
        .max()
        .unwrap_or(0);
    let pw = list
        .iter()
        .map(|v| project(v).chars().count())
        .max()
        .unwrap_or(0);
    for v in list {
        let runs = if v.runs == 1 { "run" } else { "runs" };
        let p = project(v);
        let ppad = pw.saturating_sub(p.chars().count());
        let npad = nw.saturating_sub(v.name.chars().count());
        outln!(
            "{:<numw$}  {}{}  {p}{}  {} {runs}",
            v.number.to_string(),
            v.name,
            " ".repeat(npad),
            " ".repeat(ppad),
            v.runs
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio projects` and its subcommands (ARCHITECTURE.md §18).
async fn projects(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&crate::ProjectsAction>,
) -> Result<ExitCode> {
    let Some(action) = action else {
        let list = match server {
            Some(s) => s.get(&["projects"], &[]).await?,
            None => open_engine(cli, 1).await?.log().projects().list().await?,
        };
        return print_projects(cli, &list);
    };
    if let Some(s) = server {
        return project_through(cli, s, action).await;
    }
    let engine = open_engine(cli, 1).await?;
    let projects = engine.log().projects();
    match action {
        crate::ProjectsAction::Add { name, key } => {
            let key = projects
                .create(name, key.clone(), Some(Actor::Operator))
                .await?;
            outln!("Added project {key}, {}.", name.trim())?;
        }
        crate::ProjectsAction::Rename { key, name } => {
            projects.rename(key, name, Some(Actor::Operator)).await?;
            outln!("Project {key} is now called {}.", name.trim())?;
        }
        crate::ProjectsAction::CleanUp {
            key,
            after_days,
            never,
        } => {
            if after_days.is_some() || *never {
                projects
                    .set_cleanup(key, *after_days, Actor::Operator)
                    .await?;
            }
            let list = projects.list().await?;
            print_cleanup(cli, key, &list)?;
        }
        crate::ProjectsAction::Folders { key, action } => {
            if !projects.exists(key).await? {
                bail!("there is no project {key}; `elrio projects` lists them");
            }
            match action {
                Some(crate::FoldersAction::Add { folder }) => {
                    let (folder, added) = projects.add_folder(key, folder, Actor::Operator).await?;
                    let state = if added { "now" } else { "already" };
                    outln!("{folder} is {state} open only to members of {key} and admins.")?;
                }
                Some(crate::FoldersAction::Remove { folder }) => {
                    let (folder, removed) =
                        projects.remove_folder(key, folder, Actor::Operator).await?;
                    let state = if removed { "no longer" } else { "not" };
                    outln!("{folder} is {state} a folder of {key}.")?;
                }
                None => {
                    let mut folders = projects.folders().await?;
                    folders.retain(|f| f.project == *key);
                    print_folders(&folders)?;
                }
            }
        }
        crate::ProjectsAction::Members { key, action } => {
            if !projects.exists(key).await? {
                bail!("there is no project {key}; `elrio projects` lists them");
            }
            let accounts = engine.log().accounts();
            let find = |a: String| {
                let accounts = accounts.clone();
                async move {
                    accounts.find(&a).await?.ok_or_else(|| {
                        anyhow::anyhow!("there is no account {a}; `elrio accounts` lists them")
                    })
                }
            };
            match action {
                Some(crate::MembersAction::Add { account }) => {
                    let who = find(account.clone()).await?;
                    let added = projects
                        .add_member(key, who.number, Actor::Operator)
                        .await?;
                    let state = if added { "now" } else { "already" };
                    outln!("{} is {state} a member of {key}.", who.name)?;
                }
                Some(crate::MembersAction::Remove { account }) => {
                    let who = find(account.clone()).await?;
                    let removed = projects
                        .remove_member(key, who.number, Actor::Operator)
                        .await?;
                    let state = if removed { "no longer" } else { "not" };
                    outln!("{} is {state} a member of {key}.", who.name)?;
                }
                None => {
                    let mut members = Vec::new();
                    for n in projects.members(key).await? {
                        members.extend(accounts.get(n).await?);
                    }
                    print_members(&members)?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The team's own buckets: what is connected, and changes to it
/// (ARCHITECTURE.md §18).
async fn buckets(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&crate::BucketsAction>,
) -> Result<ExitCode> {
    use core_types::project::Reach;
    let reach = |to: &crate::BucketsTo| -> Vec<Reach> {
        match to.everyone {
            true => vec![Reach::Everyone],
            false => (to.project.iter().cloned())
                .map(|key| Reach::Project { key })
                .collect(),
        }
    };
    let words = |to: &Reach| match to {
        Reach::Everyone => "everyone".to_owned(),
        Reach::Project { key } => key.to_string(),
    };
    let Some(action) = action else {
        let all = match server {
            Some(s) => {
                let b: engine::launch::Buckets = s.get(&["buckets"], &[]).await?;
                b.connected
            }
            None => {
                (open_engine(cli, 1).await?.log().projects())
                    .buckets()
                    .await?
            }
        };
        if cli.json {
            print_json(&all)?;
        } else if all.is_empty() {
            outln!("No bucket is connected.")?;
        }
        if !cli.json {
            for c in all {
                outln!("{}  {}", c.place, words(&c.to))?;
            }
        }
        return Ok(ExitCode::SUCCESS);
    };
    let engine = open_engine(cli, 1).await?;
    let projects = engine.log().projects();
    match action {
        crate::BucketsAction::Connect { place, to } => {
            for to in reach(to) {
                let (c, new) = projects.connect_bucket(place, to, Actor::Operator).await?;
                let state = if new { "now" } else { "already" };
                outln!("{} is {state} connected to {}.", c.place, words(&c.to))?;
            }
        }
        crate::BucketsAction::Disconnect { place, to } => {
            for to in reach(to) {
                let (c, gone) = projects
                    .disconnect_bucket(place, to, Actor::Operator)
                    .await?;
                let state = if gone { "no longer" } else { "not" };
                outln!("{} is {state} connected to {}.", c.place, words(&c.to))?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A project's members or folders, from a server. What changes either never
/// gets here ([`crate::through::server_for`]).
async fn project_through(
    cli: &Cli,
    server: &Server,
    action: &crate::ProjectsAction,
) -> Result<ExitCode> {
    match action {
        crate::ProjectsAction::Members { key, action: None } => {
            let path = ["projects", key.as_str(), "members"];
            print_members(&server.get::<Vec<_>>(&path, &[]).await?)?;
        }
        crate::ProjectsAction::Folders { key, action: None } => {
            let path = ["projects", key.as_str(), "folders"];
            print_folders(&server.get::<Vec<_>>(&path, &[]).await?)?;
        }
        crate::ProjectsAction::CleanUp { key, .. } => {
            let list: Vec<engine::projects::ProjectView> = server.get(&["projects"], &[]).await?;
            print_cleanup(cli, key, &list)?;
        }
        _ => bail!(crate::through::only_looks(
            server.address(),
            "elrio projects"
        )),
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether the runs of the project `key` are cleaned up by themselves.
fn print_cleanup(
    cli: &Cli,
    key: &core_types::project::ProjectKey,
    list: &[engine::projects::ProjectView],
) -> Result<()> {
    let Some(p) = list.iter().find(|p| p.key == *key) else {
        bail!("there is no project {key}; `elrio projects` lists them");
    };
    if cli.json {
        return print_json(p);
    }
    match p.cleanup_after_days {
        Some(n) => {
            let days = if n == 1 { "day" } else { "days" };
            outln!(
                "{key}'s runs are cleaned up {n} {days} after they succeed, while `elrio serve --allow-launch` runs. Accepted runs stay as they are, and so do those of a pipeline that marks no output as a result."
            )?;
        }
        None => outln!("{key}'s runs are cleaned up only by hand, with `elrio runs clean-up`.")?,
    }
    Ok(())
}

fn print_members(members: &[engine::accounts::Account]) -> Result<()> {
    for a in members {
        outln!("{}  {}  {}", a.number, a.name, a.email)?;
    }
    Ok(())
}

fn print_folders(folders: &[engine::projects::ProjectFolder]) -> Result<()> {
    for f in folders {
        outln!("{}", f.folder)?;
    }
    Ok(())
}

fn print_projects(cli: &Cli, list: &[engine::projects::ProjectView]) -> Result<ExitCode> {
    if cli.json {
        print_json(&list)?;
        return Ok(ExitCode::SUCCESS);
    }
    let kw = list.iter().map(|p| p.key.as_str().len()).max().unwrap_or(0);
    let nw = list
        .iter()
        .map(|p| p.name.chars().count())
        .max()
        .unwrap_or(0);
    for p in list {
        let runs = if p.runs == 1 { "run" } else { "runs" };
        let cleaned = match p.cleanup_after_days {
            Some(1) => ", cleaned up after 1 day".to_owned(),
            Some(n) => format!(", cleaned up after {n} days"),
            None => String::new(),
        };
        outln!(
            "{:<kw$}  {:<nw$}  {} {runs}{cleaned}",
            p.key.as_str(),
            p.name,
            p.runs
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio pipelines` and its subcommands: the catalogue (ARCHITECTURE.md
/// §17).
async fn pipelines_command(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&PipelinesAction>,
) -> Result<ExitCode> {
    if let Some(s) = server {
        return match action {
            None => print_pipelines(cli, &s.get::<Vec<_>>(&["pipelines"], &[]).await?),
            Some(PipelinesAction::History { name }) => bail!(
                "`elrio pipelines history` can't read a server's history yet: see its versions at {}/pipelines/{name}?tab=versions",
                s.address()
            ),
            Some(_) => bail!(crate::through::only_looks(s.address(), "elrio pipelines")),
        };
    }
    if let Some(PipelinesAction::Add {
        name,
        source,
        version,
        api: Some(api),
        no_browser,
        ..
    }) = action
    {
        return add_through_serve(cli, api, name, source, version, !*no_browser).await;
    }
    // Joining by name needs only the database, not the store.
    if let Some(PipelinesAction::New { name, code }) = action {
        let log = engine::eventlog::EventLog::connect(&cli.db).await?;
        let parsed = pipeline_name(name)?;
        let code = log
            .catalogue()
            .add_pipeline(&parsed, code.clone(), Actor::Operator)
            .await?;
        outln!("{}", joined(name, &code))?;
        return Ok(ExitCode::SUCCESS);
    }
    let engine = open_engine(cli, 1).await?;
    let catalogue = engine.log().catalogue();
    match action {
        None => {
            let listed =
                crate::launch::listing(&catalogue.pipelines().await?, &catalogue.list().await?);
            print_pipelines(cli, &listed)?;
        }
        // `--api` and `new` were handled above.
        Some(PipelinesAction::New { .. }) => {}
        Some(PipelinesAction::Add {
            name,
            source,
            version,
            code,
            no_build,
            ..
        }) => {
            let entry = add_version(
                cli,
                &engine,
                name,
                source,
                version,
                code.clone(),
                Actor::Operator,
                &|_| Ok(()),
            )
            .await?;
            outln!("{entry}")?;
            let added = catalogue.find(name, Some(version)).await?;
            match record_images(cli, &engine, &added, &Actor::Operator).await {
                Ok(Some(pins)) => {
                    for (image, pin) in &pins {
                        outln!("image {image}: {}", pin.digest)?;
                    }
                }
                Ok(None) => eprintln!(
                    "warning: no container runtime here, so {name} {version}'s first launch \
                     will record which exact images it runs"
                ),
                Err(e) => eprintln!(
                    "warning: {e:#}. {name} {version}'s first launch will try again, and record \
                     which exact images it runs"
                ),
            }
            // A version's images are built when it is added, so that its
            // launches need not wait (ARCHITECTURE.md §6.7).
            let wanted = version_images(cli, &engine, name, version).await?;
            if !no_build && !wanted.is_empty() {
                let built = engine
                    .ensure_built(&wanted, &Actor::Operator, &show_build)
                    .await?;
                for w in &wanted {
                    let steps: Vec<&str> = w.steps.iter().map(|s| s.as_str()).collect();
                    outln!(
                        "image for {}: {}",
                        steps.join(", "),
                        built[&w.recipe.tag].digest
                    )?;
                }
            }
        }
        Some(PipelinesAction::Default { name, version }) => {
            catalogue
                .set_default(name, version, Actor::Operator)
                .await?;
            outln!("{name} {version} is now the default")?;
        }
        Some(PipelinesAction::Retire { name, version }) => {
            catalogue.retire(name, version, Actor::Operator).await?;
            outln!("{name} {version} is retired")?;
        }
        Some(PipelinesAction::History { name }) => {
            let history = catalogue.history(name).await?;
            if cli.json {
                let rows: Vec<_> = history
                    .iter()
                    .map(|(ts, e)| serde_json::json!({ "ts_ms": ts, "event": e }))
                    .collect();
                print_json(&rows)?;
                return Ok(ExitCode::SUCCESS);
            }
            for (ts, e) in &history {
                use core_types::catalogue::CatalogueEvent as E;
                let when = ts / 1000;
                match e {
                    E::PipelineAdded { code, .. } => outln!("{when}  joined with the code {code}")?,
                    E::VersionAdded {
                        version, source, ..
                    } => outln!("{when}  added {version} from {}", source_text(source))?,
                    E::ImagePinned {
                        version, image, id, ..
                    } => outln!("{when}  {version} runs {image} as {id}")?,
                    E::DefaultChanged { version, .. } => outln!("{when}  default is {version}")?,
                    E::VersionRetired { version, .. } => outln!("{when}  retired {version}")?,
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn print_pipelines(cli: &Cli, listed: &[engine::pipelines::PipelineListing]) -> Result<ExitCode> {
    if cli.json {
        print_json(&listed)?;
        return Ok(ExitCode::SUCCESS);
    }
    if listed.is_empty() {
        outln!(
            "the catalogue is empty; add a pipeline with `elrio pipelines new` or `elrio pipelines add`"
        )?;
    }
    for p in listed {
        if p.versions.is_empty() {
            outln!("{} ({})  no versions yet", p.name, p.code)?;
        }
        for v in &p.versions {
            let mut tags = Vec::new();
            if v.default {
                tags.push("default");
            }
            if v.retired {
                tags.push("retired");
            }
            let tags = if tags.is_empty() {
                String::new()
            } else {
                format!(" ({})", tags.join(", "))
            };
            outln!(
                "{} ({}) {}{tags}  from {}",
                p.name,
                p.code,
                v.version,
                source_text(&v.source)
            )?;
            if let Some(d) = &v.description {
                outln!("  {d}")?;
            }
            match &v.error {
                Some(e) => outln!("  cannot be launched: {e}")?,
                None => outln!("{}", crate::launch::describe(&v.options, &v.settings))?,
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Where a version came from, in a few words.
pub(crate) fn source_text(source: &core_types::catalogue::PipelineSource) -> String {
    match source {
        core_types::catalogue::PipelineSource::Git {
            repository,
            folder,
            commit,
            asked_for,
        } => format!(
            "{repository}//{folder}@{asked_for} ({})",
            &commit[..commit.len().min(12)]
        ),
        core_types::catalogue::PipelineSource::Local { path } => format!("the folder {path}"),
    }
}

/// Records the exact image of each container step of a version just added, by
/// the name the pipeline gives it, pulling those not on this machine and
/// keeping each in the store. `None` without a container runtime.
async fn record_images(
    cli: &Cli,
    engine: &Engine,
    entry: &engine::catalogue::CatalogueEntry,
    by: &Actor,
) -> Result<Option<BTreeMap<String, PinnedImage>>> {
    let names: Vec<String> = engine::version_images::named_images(&entry.spec)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Ok(Some(BTreeMap::new()));
    }
    let cli = cli.clone();
    let images = tokio::task::spawn_blocking(move || {
        let Some(runtime) = container_runtime(&cli)? else {
            return anyhow::Ok(None);
        };
        let mut out = BTreeMap::new();
        for name in names {
            tracing::info!(image = name, "finding the exact image");
            let pin = runtime.resolve(&name)?;
            out.insert(name, pin);
        }
        Ok(Some(out))
    })
    .await??;
    Ok(match images {
        Some(images) => Some(engine.record_published_images(entry, &images, by).await?),
        None => None,
    })
}

/// Records the exact images of a version just added through `elrio serve`,
/// in the background, because pulling them can take minutes. If it fails,
/// the version's first launch records them, or says what is wrong.
pub(crate) fn record_images_soon(
    cli: &Cli,
    engine: &Engine,
    entry: &engine::catalogue::CatalogueEntry,
    by: Actor,
) {
    let (cli, engine, entry) = (cli.clone(), engine.clone(), entry.clone());
    tokio::spawn(async move {
        if let Err(e) = record_images(&cli, &engine, &entry, &by).await {
            tracing::warn!(
                pipeline = %entry.name, version = entry.version, error = format!("{e:#}"),
                "could not record a version's images; its first launch will"
            );
        }
    });
}

/// Snapshots a git source or local folder and adds it to the catalogue,
/// after checking that it loads. Returns what happened, in words.
///
/// `check` may refuse the pipeline once it is fetched, before it is added.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn add_version(
    cli: &Cli,
    engine: &Engine,
    name: &str,
    source: &str,
    version: &str,
    code: Option<core_types::project::PipelineCode>,
    by: Actor,
    check: &(dyn Fn(&core_types::spec::Spec) -> Result<(), String> + Sync),
) -> Result<String> {
    let parsed = pipeline_name(name)?;
    if crate::launch::catalogue_name(source).is_some() && !Path::new(source).is_dir() {
        bail!(
            "{source} is not a git source or a folder; write <repository>//<folder>@<revision> or ./<folder>"
        );
    }
    let target = crate::launch::load_target(cli, source).await?;
    let crate::launch::Origin::Folder {
        dir, source: from, ..
    } = &target.origin
    else {
        bail!("{source} is not a pipeline folder (it needs a pipeline.json) or a git source");
    };
    let refused = |e: String| anyhow::anyhow!("{name} {version} cannot be added: {e}");
    crate::launch::options_for(&target.spec).map_err(|e| refused(e.to_string()))?;
    engine::sheets::wrong_table(&target.spec).map_or(Ok(()), |e| Err(refused(e)))?;
    check(&target.spec).map_err(refused)?;
    let scratch = cli.store.join("tmp");
    std::fs::create_dir_all(&scratch)?;
    let (tree, spec) = engine::catalogue::snapshot(engine.blobs(), dir, &scratch).await?;
    let added = engine
        .log()
        .catalogue()
        .add(&parsed, version, tree, from, &spec, code, by)
        .await?;
    let entry = engine.log().catalogue().find(name, Some(version)).await?;
    let default = if entry.is_default {
        " (the default)"
    } else {
        ""
    };
    let what = match added.added {
        engine::catalogue::Added::Added => {
            format!("added {name} {version}{default} from {}", source_text(from))
        }
        engine::catalogue::Added::Unchanged => {
            format!("{name} {version} is already in the catalogue with these files")
        }
    };
    Ok(match added.new_pipeline {
        Some(code) => format!("{}\n{what}", joined(name, &code)),
        None => what,
    })
}

fn pipeline_name(name: &str) -> Result<core_types::Name> {
    name.parse().map_err(|_| {
        anyhow::anyhow!("{name:?} is not a pipeline name: use letters, digits and underscores")
    })
}

/// What `elrio pipelines new` says, and adding a pipeline's first version.
fn joined(name: &str, code: &core_types::project::PipelineCode) -> String {
    format!(
        "added pipeline {name}, code {code}: its runs are {code}-1, {code}-2, …, and its draft runs {code}-DRAFT-1, …"
    )
}

/// Waits for the person's click on the Requests page, for a version their
/// command line asked to add, and says how it went.
async fn wait_for_approval(
    cli: &Cli,
    api: &str,
    (name, version): (&str, &str),
    asked: &serde_json::Value,
    browser: bool,
) -> Result<ExitCode> {
    /// As long as `elrio login` waits.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
    let request = asked["request"]
        .as_str()
        .context("the server's answer names no request")?;
    let page = format!(
        "{api}{}",
        asked["approve_at"].as_str().unwrap_or("/requests")
    );
    eprintln!("Approve adding {name} {version} in your browser.");
    eprintln!("If no browser opens, go to: {page}");
    if browser {
        crate::login::open_browser(&page);
    }
    let get = async |path: &str| -> Result<serde_json::Value> {
        let url = format!("{api}{path}");
        let res = crate::login::signed_in(reqwest::Client::new().get(&url), api)
            .await
            .send()
            .await?
            .error_for_status()?;
        Ok(res.json().await?)
    };
    let started = std::time::Instant::now();
    loop {
        // A server that is away for a moment is asked again.
        let state = match get("/api/v1/requests").await {
            Ok(all) => all
                .as_array()
                .and_then(|all| all.iter().find(|r| r["request"] == request))
                .and_then(|r| r["state"].as_str())
                .unwrap_or("waiting")
                .to_owned(),
            Err(e) => {
                tracing::warn!(error = %e, "could not see whether it was approved");
                "waiting".to_owned()
            }
        };
        match state.as_str() {
            "approved" => break,
            "waiting" => {}
            _ => bail!("{name} {version} was not added: it was {state} in the browser"),
        }
        if started.elapsed() > WAIT {
            bail!(
                "nobody approved it in the browser within 10 minutes, so {name} {version} is not added yet; it can still be approved at {page} for 7 days"
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    if cli.json {
        print_json(&get(&format!("/api/v1/pipelines/{name}/{version}")).await?)?;
    } else {
        outln!("added {name} {version}, which you approved in the browser")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio pipelines add --api`: asks an `elrio serve` to fetch and add it.
async fn add_through_serve(
    cli: &Cli,
    api: &str,
    name: &str,
    source: &str,
    version: &str,
    browser: bool,
) -> Result<ExitCode> {
    let api = api.trim_end_matches('/');
    let url = format!("{api}/api/v1/pipelines");
    let res = crate::login::signed_in(reqwest::Client::new().post(&url), api)
        .await
        .json(&serde_json::json!({ "name": name, "version": version, "source": source }))
        .send()
        .await
        .with_context(|| {
            format!("cannot reach elrio serve at {api}; on AWS, open scripts/ui.sh first")
        })?;
    let status = res.status();
    let body: serde_json::Value = res.json().await.unwrap_or(serde_json::Value::Null);
    if status == reqwest::StatusCode::UNAUTHORIZED {
        bail!(
            "elrio serve at {api} has logins: sign this command line in with `elrio login {}`, then try again ({})",
            api.trim_end_matches('/'),
            body["error"].as_str().unwrap_or_default()
        );
    }
    if !status.is_success() {
        bail!(
            "elrio serve answered {status}: {}",
            body["error"].as_str().unwrap_or_default()
        );
    }
    if status == reqwest::StatusCode::ACCEPTED {
        return wait_for_approval(cli, api, (name, version), &body, browser).await;
    }
    if cli.json {
        print_json(&body)?;
    } else {
        outln!("{}", body["message"].as_str().unwrap_or_default())?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `elrio builds` (ARCHITECTURE.md §6.7).
async fn builds(
    cli: &Cli,
    server: Option<&Server>,
    action: Option<&crate::BuildsAction>,
) -> Result<ExitCode> {
    use engine::builds::BuildView;
    let line = |b: &BuildView| {
        let what = b
            .pipeline
            .as_ref()
            .map_or_else(|| b.folder.clone(), |p| format!("{p} {}", b.folder));
        let result = match (&b.image, &b.message) {
            (Some(image), _) => image.clone(),
            (None, Some(message)) => message.lines().next().unwrap_or_default().to_owned(),
            (None, None) => String::new(),
        };
        let state = serde_json::to_value(b.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        format!("{}  {state:<9}  {what}  {result}", b.build)
    };
    match action {
        None => {
            let all = match server {
                Some(s) => s.get(&["builds"], &[]).await?,
                None => open_engine(cli, 1).await?.log().builds().list().await?,
            };
            if cli.json {
                print_json(&all)?;
            } else if all.is_empty() {
                outln!("No builds yet.")?;
            } else {
                for b in &all {
                    outln!("{}", line(b))?;
                }
            }
        }
        Some(crate::BuildsAction::Show { build }) => {
            let (b, log) = match server {
                Some(s) => {
                    let found: engine::builds::BuildDetail =
                        s.get(&["builds", &build.to_string()], &[]).await?;
                    (found.build, Some(found.log).filter(|l| !l.is_empty()))
                }
                None => {
                    let engine = open_engine(cli, 1).await?;
                    let Some(b) = engine.log().builds().get(*build).await? else {
                        bail!("there is no build {build}; `elrio builds` lists them");
                    };
                    (b, engine.build_log(*build).await?)
                }
            };
            if cli.json {
                print_json(&serde_json::json!({ "build": b, "log": log }))?;
            } else {
                outln!("{}", line(&b))?;
                let steps: Vec<&str> = b.steps.iter().map(|s| s.as_str()).collect();
                outln!("  steps:     {}", steps.join(", "))?;
                outln!("  platform:  {}", b.platform)?;
                outln!("  asked by:  {}", b.asked_by)?;
                if let Some(host) = &b.host {
                    outln!("  built on:  {host}")?;
                }
                if let (Some(s), Some(f)) = (b.started_ms, b.finished_ms) {
                    outln!("  took:      {} s", (f - s) / 1000)?;
                }
                outln!("  pixi.lock: {}", b.lock)?;
                outln!()?;
                outln!("{}", log.as_deref().unwrap_or("(no log was saved)"))?;
            }
        }
        Some(crate::BuildsAction::Start { pipeline }) => {
            let engine = open_engine(cli, 1).await?;
            let mut launch = LaunchArgs::default();
            let target = target_of(cli, pipeline, &mut launch).await?;
            let (dir, _) = target.prepare(engine.blobs(), &cli.store).await?;
            let mut wanted =
                engine::pixi::wanted(&target.spec, &dir).map_err(anyhow::Error::msg)?;
            for w in &mut wanted {
                if w.pipeline.is_none() {
                    w.pipeline = target.name();
                }
            }
            if wanted.is_empty() {
                outln!(
                    "{} has no steps built from a pixi folder.",
                    pipeline.display()
                )?;
                return Ok(ExitCode::SUCCESS);
            }
            let built = engine
                .ensure_built(&wanted, &Actor::Operator, &show_build)
                .await?;
            for w in &wanted {
                let steps: Vec<&str> = w.steps.iter().map(|s| s.as_str()).collect();
                outln!("{}: {}", steps.join(", "), built[&w.recipe.tag].digest)?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes a server's file to stdout. It can come straight from S3, by a
/// signed link, so its bytes are checked against its fingerprint here.
async fn cat_through(server: &Server, digest: core_types::Digest) -> Result<ExitCode> {
    use tokio::io::AsyncWriteExt;
    let path = ["files", &digest.to_string(), "download"];
    let mut res = server.open(&path, &[]).await?;
    let mut stdout = tokio::io::stdout();
    let mut hasher = blake3::Hasher::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .with_context(|| format!("{digest} broke off before its end"))?
    {
        hasher.update(&chunk);
        stdout.write_all(&chunk).await?;
    }
    stdout.flush().await?;
    if hasher.finalize().to_hex().as_str() != digest.to_hex() {
        bail!(
            "what {} sent is not {digest}: do not use it",
            server.address()
        );
    }
    Ok(ExitCode::SUCCESS)
}

async fn cat(cli: &Cli, server: Option<&Server>, blob: &str) -> Result<ExitCode> {
    use tokio::io::AsyncWriteExt;
    let digest: core_types::Digest = blob.parse()?;
    if let Some(s) = server {
        return cat_through(s, digest).await;
    }
    let engine = open_engine(cli, 1).await?;
    let mut reader = match engine.store_for(digest).await?.open(&digest).await {
        Ok(r) => r,
        Err(e) => {
            if let Some(&run) = engine.cleaned_up_with(digest).await?.first() {
                let name = run_name(engine.log(), run).await?;
                bail!("{digest} was deleted when {name} was cleaned up");
            }
            return Err(e.into());
        }
    };
    let mut stdout = tokio::io::stdout();
    let copied = async {
        tokio::io::copy(&mut reader, &mut stdout).await?;
        stdout.flush().await
    };
    match copied.await {
        // The reader went away (e.g. `elrio cat … | head`): not an error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        other => other?,
    }
    Ok(ExitCode::SUCCESS)
}

fn schema(out: &Path) -> Result<ExitCode> {
    std::fs::create_dir_all(out)?;
    for (name, text) in core_types::schema::all()
        .into_iter()
        .chain([engine::view::api_schema(), engine::api::openapi_file()])
    {
        std::fs::write(out.join(name), text)?;
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_waits_for_a_year_at_most() {
        let minutes = |s: &str| held_within(s).map(|d| d.as_secs() / 60).ok();
        assert_eq!(minutes(" 90 "), Some(90));
        assert_eq!(minutes("0"), Some(0));
        assert_eq!(minutes("525600"), Some(525_600));
        for wrong in ["525601", "4294967295", "-1", "1.5", "an hour"] {
            let e = held_within(wrong).unwrap_err().to_string();
            assert!(e.contains(wrong) && e.contains("a year"), "{e}");
        }
    }
}
