//! `elrio store`: which install the store belongs to, its claims and
//! takeovers, copying a local store to S3, and taking over a store whose database was lost
//! (ARCHITECTURE.md §5.3).

use std::process::ExitCode;

use anyhow::Result;
use core_types::ids::InstallId;
use core_types::install::InstallEvent;
use core_types::reuse::Actor;
use engine::install::{Owner, Places};

use crate::live::fmt_bytes;
use crate::{Cli, StoreAction};

/// How often a copy says how far it is.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// `--from`: an install ID, or `none` for files from before install IDs.
#[derive(Debug, Clone, Copy)]
pub struct From(Option<InstallId>);

impl std::str::FromStr for From {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if s.eq_ignore_ascii_case("none") {
            return Ok(Self(None));
        }
        s.parse()
            .map(|id| Self(Some(id)))
            .map_err(|_| format!("{s:?} is not an install ID (26 letters and digits) or `none`"))
    }
}

pub async fn run(cli: &Cli, action: Option<&StoreAction>) -> Result<ExitCode> {
    let log = engine::eventlog::EventLog::connect(&cli.db).await?;
    let install = log.install();
    match action {
        None => {
            let places = Places::open(&cli.store, cli.cas.as_deref())?;
            outln!("install  {}", install.id().await?)?;
            for (place, location, owner) in places.owners(&install).await? {
                let state = match owner {
                    Owner::Ours => "belongs to this install".to_owned(),
                    Owner::Unclaimed => "not claimed yet".to_owned(),
                    Owner::Other(id) => format!("belongs to another install ({id})"),
                    Owner::FromBefore => "holds files from before install IDs".to_owned(),
                };
                outln!("{:<8} {location}  {state}", place.as_str())?;
            }
            if cli.cas.is_none() {
                for folder in places.earlier(&install).await? {
                    outln!(
                        "earlier  {}  read for the runs, pipelines and images kept there",
                        folder.display()
                    )?;
                }
            }
            for folder in places.earlier_to_copy(&install).await? {
                outln!(
                    "earlier  {}  not copied to S3, so not read",
                    folder.local.root().display()
                )?;
            }
        }
        Some(StoreAction::History) => {
            for (ts, event) in install.history().await? {
                let when = ts / 1000;
                match event {
                    InstallEvent::StoreClaimed { place, location } => {
                        outln!("{when}  claimed {} {location}", place.as_str())?;
                    }
                    InstallEvent::StoreTakenOver {
                        place,
                        location,
                        from,
                        ..
                    } => outln!(
                        "{when}  took over {} {location} {}",
                        place.as_str(),
                        from_text(from)
                    )?,
                    InstallEvent::Upgraded { from, to, .. } => outln!(
                        "{when}  upgraded elrio from {} to {to}",
                        from.as_deref().unwrap_or("an unnumbered version")
                    )?,
                    InstallEvent::Down { version, .. } => {
                        outln!("{when}  took the machines down, on elrio {version}")?;
                    }
                    InstallEvent::Up { version, .. } => {
                        outln!("{when}  brought the machines back, on elrio {version}")?;
                    }
                }
            }
        }
        Some(StoreAction::CopyToS3) => {
            let places = Places::open(&cli.store, cli.cas.as_deref())?;
            let mut folders = places.earlier_to_copy(&install).await?;
            folders.insert(0, places);
            let last = std::sync::Mutex::new(None::<std::time::Instant>);
            let progress = |c: engine::install::Copied| {
                let Ok(mut last) = last.lock() else { return };
                if last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
                    *last = Some(std::time::Instant::now());
                    eprintln!(
                        "copied {} of {} files ({} of {})",
                        c.files,
                        c.of_files,
                        fmt_bytes(c.bytes),
                        fmt_bytes(c.of_bytes)
                    );
                }
            };
            let to = cli.cas.as_deref().unwrap_or_default();
            for folder in folders {
                let done = folder.copy_to_s3(&install, &progress).await?;
                let from = folder.local.root().display();
                if done.files == 0 {
                    outln!("Nothing to copy: {to} has every file in {from}.")?;
                } else {
                    outln!(
                        "Copied {} files ({}) to {to}, which now has every file in {from}.",
                        done.files,
                        fmt_bytes(done.bytes)
                    )?;
                }
            }
        }
        Some(StoreAction::TakeOver { from: From(from) }) => {
            let places = Places::open(&cli.store, cli.cas.as_deref())?;
            let taken = places.take_over(&install, *from, Actor::Operator).await?;
            if taken.is_empty() {
                outln!("Nothing to take over: the store already belongs to this install.")?;
            }
            for t in taken {
                outln!(
                    "Took over the {} {} {}. Runs it held cannot be reached any more.",
                    t.place.as_str(),
                    t.location,
                    from_text(t.from)
                )?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn from_text(from: Option<InstallId>) -> String {
    match from {
        Some(id) => format!("from install {id}"),
        None => "from before install IDs".into(),
    }
}
