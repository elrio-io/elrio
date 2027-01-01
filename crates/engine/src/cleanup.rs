//! Cleaning up a run (ARCHITECTURE.md §16.9): deleting the files that its
//! steps made for each other, and keeping its results, history and logs.

use std::collections::{BTreeMap, BTreeSet};

use core_types::event::Event;
use core_types::ids::RunId;
use core_types::reuse::Actor;
use core_types::spec::OutputKind;
use core_types::{Digest, Name, StepId};
use futures::{StreamExt, TryStreamExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::eventlog::EventLogError;
use crate::run::{Engine, EngineError};
use crate::view::{MANIFESTS_AT_ONCE, RunState, RunView, files_in, load_outputs, load_run};

type Result<T, E = EngineError> = std::result::Result<T, E>;

/// What someone should know before folders are deleted.
pub const WHOLE_FOLDERS: &str = "A folder goes as a whole, with any file in it that no step read. To keep one, its pipeline marks it as a result.";

/// Who or what cleans a run up.
#[derive(Debug, Clone)]
pub enum Cleaner {
    /// Someone, and who agreed when an agent asked.
    Asked {
        by: Actor,
        approved_by: Option<Actor>,
    },
    /// The setting of the run's project: this many days after it succeeded.
    Setting { after_days: u32 },
}

/// An output whose files a cleanup deletes, in all tasks of its step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupPart {
    pub step: String,
    pub output: String,
    pub files: u64,
    pub bytes: u64,
    /// Whether it is a folder. It goes as a whole, with any file in it that
    /// no step read.
    pub folder: bool,
}

/// What a cleanup of a run would delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupPreview {
    pub run_id: RunId,
    /// By step and output, the largest first. A file that several of them
    /// made counts for the first.
    pub parts: Vec<CleanupPart>,
    /// The run's own copies of its inputs. elrio keeps the imported ones.
    pub input_files: u64,
    pub input_bytes: u64,
    /// All of them together.
    pub files: u64,
    pub bytes: u64,
    /// How much space that frees: on one computer, a file that another run
    /// has too takes no space of its own.
    pub frees_bytes: u64,
    /// Whether the files are in S3, where the bucket may keep deleted ones
    /// for a while. On one computer they are gone at once.
    pub in_s3: bool,
}

/// What a cleanup came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleaned {
    /// It deleted this many files, of so many bytes.
    Now { files: u64, bytes: u64 },
    /// The run was cleaned up before.
    Before,
}

/// A cleanup that is in the history, and whose files are still to go.
#[derive(Debug)]
pub struct Begun(Doomed);

impl Begun {
    /// What it deletes.
    pub fn preview(&self) -> &CleanupPreview {
        &self.0.preview
    }
}

/// The files a cleanup deletes.
#[derive(Debug)]
struct Doomed {
    preview: CleanupPreview,
    outputs: BTreeMap<StepId, BTreeSet<Name>>,
    digests: Vec<Digest>,
}

fn refused(message: String) -> EngineError {
    EventLogError::Refused(message).into()
}

fn name_of(v: &RunView) -> String {
    let number = v.number.as_ref().map(ToString::to_string);
    number.unwrap_or_else(|| v.run_id.to_string())
}

fn nothing_to_delete(view: &RunView) -> EngineError {
    refused(format!(
        "{} has no intermediate files to delete",
        name_of(view)
    ))
}

impl Engine {
    async fn view_with_outputs(&self, run: RunId) -> Result<RunView> {
        let mut view = load_run(self, run)
            .await?
            .ok_or(EngineError::RunNotFound(run))?;
        load_outputs(self, &mut view).await?;
        Ok(view)
    }

    /// What cleaning up `run` would delete, or why it can't be cleaned up.
    pub async fn cleanup_preview(&self, run: RunId) -> Result<CleanupPreview> {
        let view = self.view_with_outputs(run).await?;
        let name = name_of(&view);
        if view.cleanup.is_some() {
            return Err(refused(format!("{name} is cleaned up already")));
        }
        self.may_clean_up(&view).await?;
        let doomed = self.doomed(&view).await?;
        if doomed.digests.is_empty() {
            return Err(nothing_to_delete(&view));
        }
        Ok(doomed.preview)
    }

    async fn may_clean_up(&self, view: &RunView) -> Result<()> {
        let name = name_of(view);
        let why = match view.state {
            RunState::Succeeded => None,
            RunState::Running => Some("is still running"),
            RunState::Failed => Some("failed"),
            RunState::Cancelled => Some("was stopped"),
            RunState::Interrupted => Some("was interrupted"),
            _ => Some("did not finish"),
        };
        if let Some(why) = why {
            return Err(refused(format!(
                "{name} {why}, and only a run that succeeded can be cleaned up: another may still be resumed from its files"
            )));
        }
        let reusing = self.log().reusing_from(view.run_id).await?;
        if let Some(first) = reusing.first() {
            let number = self.log().run_number(*first).await?;
            let other = number.map_or_else(|| first.to_string(), |n| n.to_string());
            return Err(refused(format!(
                "{other} has not ended and reuses steps from {name}: clean up {name} once it has ended"
            )));
        }
        Ok(())
    }

    /// The files of `view`'s run that no result has, as they are in the run's
    /// own area now. Once its cleanup has started, the history says which
    /// outputs those are.
    async fn doomed(&self, view: &RunView) -> Result<Doomed> {
        let run = view.run_id;
        let started = view.cleanup.is_some();
        // Every output's files, those in its folders included. The listings
        // of the folders stay, so that the files still have names.
        let mut all = Vec::new();
        for s in view.steps.values() {
            for o in &s.outputs {
                let keep = if started { !o.deleted } else { o.result };
                all.push((s, o, keep));
            }
        }
        let outputs: Vec<(OutputKind, Digest)> =
            all.iter().map(|(_, o, _)| (o.kind, o.digest)).collect();
        let files: Vec<Vec<Digest>> = futures::stream::iter(outputs)
            .map(async |(kind, digest)| match kind {
                OutputKind::File => Ok::<_, EngineError>(vec![digest]),
                OutputKind::Dir => {
                    let inside = files_in(self, run, digest).await?;
                    let files = inside.iter().filter(|e| e.kind == OutputKind::File);
                    Ok(files.map(|e| e.digest).collect())
                }
            })
            .buffered(MANIFESTS_AT_ONCE)
            .try_collect()
            .await?;
        // elrio's own records, and every file of a result, whoever else made
        // the same bytes.
        let mut kept: BTreeSet<Digest> = view.steps.values().filter_map(|s| s.manifest).collect();
        for ((_, o, keep), files) in all.iter().zip(&files) {
            if o.kind == OutputKind::Dir {
                kept.extend(self.folders_in(run, o.digest).await?);
            }
            if *keep {
                kept.extend(files);
            }
        }
        let blobs = self.run_blobs(run);
        let sizes = async |digests: BTreeSet<Digest>| -> Result<BTreeMap<Digest, (u64, u64)>> {
            futures::stream::iter(digests)
                .map(async |d| Ok::<_, EngineError>((d, blobs.held(&d).await?)))
                .buffer_unordered(MANIFESTS_AT_ONCE)
                .try_filter_map(async |(d, held)| Ok(held.map(|h| (d, (h.size, h.frees)))))
                .try_collect()
                .await
        };
        let made: BTreeSet<Digest> = all
            .iter()
            .zip(&files)
            .filter(|((_, _, keep), _)| !keep)
            .flat_map(|(_, files)| files)
            .filter(|d| !kept.contains(d))
            .copied()
            .collect();
        // A copy of an input may go only while the imported one is there.
        let imports = self.imports();
        let given: BTreeSet<Digest> = view.sources.iter().filter_map(|s| s.digest).collect();
        let copies: Vec<Digest> = given
            .into_iter()
            .filter(|d| !kept.contains(d) && !made.contains(d))
            .collect();
        let given: BTreeSet<Digest> = futures::stream::iter(copies)
            .map(async |d| Ok::<_, EngineError>((d, imports.held(&d).await?.is_some())))
            .buffer_unordered(MANIFESTS_AT_ONCE)
            .try_filter_map(async |(d, there)| Ok(there.then_some(d)))
            .try_collect()
            .await?;
        let made = sizes(made).await?;
        let given = sizes(given).await?;

        let mut outputs: BTreeMap<StepId, BTreeSet<Name>> = BTreeMap::new();
        let mut parts: BTreeMap<(&str, &str), (u64, u64, bool)> = BTreeMap::new();
        let mut counted = BTreeSet::new();
        for ((s, o, keep), files) in all.iter().zip(&files) {
            if *keep || !files.iter().any(|d| made.contains_key(d)) {
                continue;
            }
            if let (Ok(step), Ok(output)) = (s.name.parse(), o.name.parse()) {
                outputs.entry(step).or_default().insert(output);
            }
            let part = parts.entry((&s.group, &o.name)).or_default();
            part.2 |= o.kind == OutputKind::Dir;
            for d in files.iter().filter(|d| counted.insert(**d)) {
                if let Some((size, _)) = made.get(d) {
                    part.0 += 1;
                    part.1 += size;
                }
            }
        }
        let mut parts: Vec<CleanupPart> = parts
            .into_iter()
            .map(|((step, output), (files, bytes, folder))| CleanupPart {
                step: step.to_owned(),
                output: output.to_owned(),
                files,
                bytes,
                folder,
            })
            .collect();
        parts.sort_by_key(|p| std::cmp::Reverse(p.bytes));
        let every = || made.values().chain(given.values());
        Ok(Doomed {
            preview: CleanupPreview {
                run_id: run,
                parts,
                input_files: given.len() as u64,
                input_bytes: given.values().map(|(size, _)| size).sum(),
                files: every().count() as u64,
                bytes: every().map(|(size, _)| size).sum(),
                frees_bytes: every().map(|(_, frees)| frees).sum(),
                in_s3: self.keeps_files_in_s3(),
            },
            outputs,
            digests: made.keys().chain(given.keys()).copied().collect(),
        })
    }

    /// A folder and every folder in it.
    async fn folders_in(&self, run: RunId, folder: Digest) -> Result<Vec<Digest>> {
        let inside = files_in(self, run, folder).await?;
        let folders = inside.iter().filter(|e| e.kind == OutputKind::Dir);
        Ok(std::iter::once(folder)
            .chain(folders.map(|e| e.digest))
            .collect())
    }

    /// Deletes `run`'s intermediate files. An interrupted cleanup is finished
    /// by asking again, or by `elrio serve`.
    pub async fn clean_up(&self, run: RunId, cleaner: Cleaner) -> Result<Cleaned> {
        match self.begin_cleanup(run, cleaner).await? {
            Some(begun) => self.finish_cleanup(begun).await,
            None => Ok(Cleaned::Before),
        }
    }

    /// Records the cleanup of `run`, or takes up one that was interrupted.
    /// What it deletes is in the history before [`Self::finish_cleanup`]
    /// deletes the first file. `None` for a run that is cleaned up already.
    pub async fn begin_cleanup(&self, run: RunId, cleaner: Cleaner) -> Result<Option<Begun>> {
        let view = self.view_with_outputs(run).await?;
        if let Some(c) = &view.cleanup {
            if c.done {
                return Ok(None);
            }
            return Ok(Some(Begun(self.doomed(&view).await?)));
        }
        self.may_clean_up(&view).await?;
        let doomed = self.doomed(&view).await?;
        if doomed.digests.is_empty() {
            return Err(nothing_to_delete(&view));
        }
        let (by, approved_by, after_days) = match cleaner {
            Cleaner::Asked { by, approved_by } => (Some(by), approved_by, None),
            Cleaner::Setting { after_days } => (None, None, Some(after_days)),
        };
        let started = Event::RunCleanupStarted {
            by,
            approved_by,
            after_days,
            outputs: doomed.outputs.clone(),
            files: doomed.preview.files,
            bytes: doomed.preview.bytes,
        };
        self.log().append(run, started).await?;
        Ok(Some(Begun(doomed)))
    }

    /// Deletes the files of a cleanup that is in the history.
    pub async fn finish_cleanup(&self, begun: Begun) -> Result<Cleaned> {
        let Begun(doomed) = begun;
        let run = doomed.preview.run_id;
        let blobs = self.run_blobs(run);
        futures::stream::iter(doomed.digests)
            .map(async |d| blobs.remove(&d).await.map_err(EngineError::from))
            .buffer_unordered(MANIFESTS_AT_ONCE)
            .try_collect::<Vec<()>>()
            .await?;
        self.log().append(run, Event::RunCleanedUp {}).await?;
        Ok(Cleaned::Now {
            files: doomed.preview.files,
            bytes: doomed.preview.bytes,
        })
    }

    /// Finishes the cleanups that were interrupted, and cleans up the runs
    /// whose project's setting says so. `elrio serve` does this now and then.
    pub async fn clean_up_due(&self, now_ms: i64) -> Result<()> {
        for run in self.log().unfinished_cleanups().await? {
            // Whoever started it is in its history.
            let again = Cleaner::Setting { after_days: 0 };
            if let Err(e) = self.clean_up(run, again).await {
                tracing::warn!(%run, error = %cas::chain(&e), "finishing a cleanup failed");
            }
        }
        for (project, set) in self.log().projects().cleanups().await? {
            let wait = i64::from(set.after_days) * 24 * 60 * 60 * 1000;
            // The days count from the setting too, so that a mistake in it
            // can be undone.
            if now_ms - set.since_ms < wait {
                continue;
            }
            for run in self.log().due_for_cleanup(&project, now_ms - wait).await? {
                let verdict = self.log().verdict(run).await?;
                if verdict.is_some_and(|(v, _)| v == core_types::event::Verdict::Accepted) {
                    continue;
                }
                let after_days = set.after_days;
                match self.clean_up(run, Cleaner::Setting { after_days }).await {
                    Ok(_) => tracing::info!(%run, %project, "cleaned up a run"),
                    Err(EngineError::EventLog(EventLogError::Refused(why))) => {
                        tracing::debug!(%run, %why, "not cleaned up");
                    }
                    Err(e) => {
                        tracing::warn!(%run, error = %cas::chain(&e), "cleaning up a run failed");
                    }
                }
            }
        }
        Ok(())
    }

    /// The tasks of `run` whose files its cleanup deleted, which therefore
    /// can't be reused.
    pub async fn cleaned_tasks(&self, run: RunId) -> Result<BTreeSet<StepId>> {
        let events = self.log().run_events_of(run, &["run_cleanup_started"]);
        Ok(events
            .await?
            .into_iter()
            .flat_map(|e| match e.event {
                Event::RunCleanupStarted { outputs, .. } => outputs.into_keys().collect(),
                _ => Vec::new(),
            })
            .collect())
    }

    /// The runs with a file `digest` that were cleaned up: why it may be
    /// gone.
    pub async fn cleaned_up_with(&self, digest: Digest) -> Result<Vec<RunId>> {
        let mut cleaned = Vec::new();
        for run in self.log().runs_with_blob(digest).await? {
            let started = self.log().run_events_of(run, &["run_cleanup_started"]);
            if !started.await?.is_empty() {
                cleaned.push(run);
            }
        }
        Ok(cleaned)
    }
}
