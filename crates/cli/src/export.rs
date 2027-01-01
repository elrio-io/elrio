//! `elrio export`: a run's results as a folder (ARCHITECTURE.md §15.4).

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use core_types::event::Verdict;
use engine::images::human_bytes;
use engine::results::Files;
use engine::view::{RunState, RunView};
use tokio::signal::unix::{SignalKind, signal};

use crate::Cli;
use crate::commands::{open_engine, print_json, resolve_run};
use crate::through::Server;

pub async fn export(
    cli: &Cli,
    server: Option<&Server>,
    run: &str,
    folder: Option<&Path>,
    all: bool,
) -> Result<ExitCode> {
    let (view, files): (RunView, &dyn Files);
    let store;
    match server {
        Some(s) => {
            view = s.run(&s.run_named(Some(run)).await?).await?;
            files = s;
        }
        None => {
            let engine = open_engine(cli, 1).await?;
            let id = resolve_run(engine.log(), run).await?;
            let mut v = engine::view::load_run(&engine, id)
                .await?
                .with_context(|| format!("run {run} not found"))?;
            engine::view::load_outputs(&engine, &mut v).await?;
            view = v;
            store = engine.run_blobs(id);
            files = &store;
        }
    }
    let id = view.run_id;
    let name = view
        .number
        .as_ref()
        .map_or_else(|| id.to_string(), ToString::to_string);
    let Some(results) = engine::results::placed(&view, all) else {
        bail!(
            "{name} {}, and only a run that succeeded has all its results. Its page has the files of the steps that finished",
            match view.state {
                RunState::Running => "is still running",
                RunState::Interrupted => "was interrupted, and waits to be taken over",
                RunState::Failed => "failed",
                RunState::Cancelled => "was stopped",
                _ => "did not finish",
            }
        );
    };
    if all && let Some(c) = &view.cleanup {
        bail!(
            "{name} was cleaned up, so the files between its steps are gone ({}). Leave out --all to save its results",
            c.words()
        );
    }
    if results.is_empty() {
        bail!("{name} made no files, so there is nothing to save");
    }
    match view.verdict.as_ref().map(|v| &v.verdict) {
        Some(Verdict::Rejected { .. }) => eprintln!("warning: {name} was rejected"),
        Some(Verdict::Superseded { .. }) => {
            eprintln!("warning: {name} was superseded by another run");
        }
        _ => {}
    }
    let dest = folder.unwrap_or(Path::new(&name));
    let total: u64 = results.iter().map(|r| r.size).sum();
    let copied = AtomicU64::new(0);
    // Listens before anything is written, or Ctrl-C would leave it behind. Not
    // for a closed terminal (SIGHUP): listening would undo `nohup`.
    let mut ctrl_c = signal(SignalKind::interrupt())?;
    let mut kill = signal(SignalKind::terminate())?;
    let saved = tokio::select! {
        r = engine::results::save(files, &results, dest, &copied) => r,
        // Dropping the copy removes what it has written.
        _ = ctrl_c.recv() => {
            eprintln!("Stopped. Nothing was saved.");
            return Ok(ExitCode::from(130));
        }
        _ = kill.recv() => return Ok(ExitCode::from(143)),
        () = progress(&copied, total) => return Ok(ExitCode::FAILURE),
    };
    clear_line();
    let count = saved?;
    let dest = std::path::absolute(dest)?;
    if cli.json {
        let results: Vec<_> = results
            .iter()
            .map(|r| {
                serde_json::json!({
                    "path": r.path,
                    "digest": r.digest,
                    "size": r.size,
                    "kind": r.kind,
                })
            })
            .collect();
        print_json(&serde_json::json!({
            "run_id": id,
            "folder": dest,
            "files": count,
            "size": total,
            "results": results,
        }))?;
    } else {
        outln!(
            "Saved {count} {} ({}) of {name} in {}",
            if count == 1 { "file" } else { "files" },
            human_bytes(total),
            dest.display()
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Says how far the copy is, while someone watches. Never ends.
async fn progress(copied: &AtomicU64, total: u64) {
    if !std::io::stderr().is_terminal() {
        return std::future::pending().await;
    }
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let so_far = copied.load(Ordering::Relaxed);
        eprint!("\r\x1b[K{} of {}", human_bytes(so_far), human_bytes(total));
        let _ = std::io::stderr().flush();
    }
}

fn clear_line() {
    if std::io::stderr().is_terminal() {
        eprint!("\r\x1b[K");
    }
}
