//! Reading a step's log (ARCHITECTURE.md §15): from its saved files once
//! its attempt has ended, or from the live pieces while it runs, following
//! it if asked. `elrio logs` prints what this reads; the API streams it.

use std::time::Duration;

use core_types::event::{Event, LoggedEvent};
use core_types::ids::{AttemptId, RunId};
use core_types::logs::{LogKey, SavedLog, Stream};

use crate::live::{left_out_line, read_saved, resume_at, try_of};
use crate::run::{Engine, EngineError};
use crate::task::event_step;

/// How often a followed log looks for news.
pub const POLL: Duration = Duration::from_secs(1);

/// Which log to read.
#[derive(Debug, Clone)]
pub struct LogRequest {
    pub run: RunId,
    /// The step's full name, such as `count[alpha]`.
    pub step: String,
    /// An attempt, or the step's latest.
    pub attempt: Option<AttemptId>,
    pub streams: Vec<Stream>,
    /// Keep reading until the attempt ends.
    pub follow: bool,
}

/// Some output, in the order it was written per stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPiece {
    pub stream: Stream,
    /// When it left the machine, for live pieces.
    pub ts_ms: Option<i64>,
    pub bytes: Vec<u8>,
    /// Read from a saved file rather than a live piece.
    pub saved: bool,
}

/// How reading a log ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEnd {
    /// The step has no attempt in this run, and never will: why.
    NoAttempt(String),
    /// The step has not started (and the log was not followed).
    NotStarted,
    /// The attempt's log was read.
    Read {
        attempt: AttemptId,
        /// Its saved files were read (as opposed to live pieces only).
        saved: bool,
        /// False when the saved files were rebuilt after a lost machine,
        /// or when only live pieces were read.
        complete: bool,
        /// Bytes left out of the saved files, plus gaps between pieces.
        left_out_bytes: u64,
        /// Any saved file had text.
        saved_text: bool,
        /// Any live piece was passed on.
        live_text: bool,
        /// The attempt has ended, and no log was ever recorded for it.
        no_log_kept: bool,
    },
    /// The sink asked to stop.
    Stopped,
}

fn attempt_ended(e: &Event, attempt: AttemptId) -> bool {
    matches!(
        e,
        Event::TaskSucceeded { attempt: a, .. }
            | Event::TaskCancelled { attempt: a, .. }
            if *a == attempt
    ) || matches!(e, Event::TaskFailed { attempt: Some(a), .. } if *a == attempt)
}

fn stream_index(s: Stream) -> usize {
    match s {
        Stream::Stdout => 0,
        Stream::Stderr => 1,
    }
}

/// Why a step has no attempt to show, if it never will in this run.
pub fn no_attempt_reason(events: &[LoggedEvent], step: &str, run: RunId) -> Option<String> {
    let mine = |e: &&LoggedEvent| event_step(&e.event).is_some_and(|s| s.as_str() == step);
    let finished = events
        .iter()
        .any(|e| matches!(e.event, Event::RunFinished { .. }));
    for e in events.iter().filter(mine) {
        match &e.event {
            Event::TaskReused { from_run, .. } => {
                return Some(format!(
                    "{step} was reused from run {from_run}, so its log is in that run"
                ));
            }
            Event::TaskCacheHit { .. } => {
                return Some(format!(
                    "{step} was reused from the cache in run {run}, so it has no log in this run"
                ));
            }
            _ => {}
        }
    }
    if events
        .iter()
        .filter(mine)
        .any(|e| matches!(e.event, Event::TaskSkipped { .. }))
    {
        return Some(format!("{step} was skipped in run {run}, so it has no log"));
    }
    finished.then(|| format!("no step named {step} ran in run {run}"))
}

/// Says, between the two, that what follows is another try's output.
const AGAIN: &[u8] = b"\n[elrio: the step started again on another machine]\n";

/// Reads a step's log, handing each piece to `sink`, which returns false to
/// stop. Errors with [`EngineError::RunNotFound`] for an unknown run, and
/// with [`EngineError::LogMismatch`] for a saved log changed by hand.
pub async fn read_log<F>(
    engine: &Engine,
    req: &LogRequest,
    mut sink: F,
) -> Result<LogEnd, EngineError>
where
    F: FnMut(LogPiece) -> bool,
{
    let run = req.run;
    let step = req.step.as_str();
    let mut events = engine.log().run_events(run).await?;
    if events.is_empty() {
        return Err(EngineError::RunNotFound(run));
    }

    // The attempt to show: the one asked for, or the step's latest.
    let attempt = loop {
        let mut started = events.iter().filter_map(|e| match &e.event {
            Event::TaskStarted {
                step: s, attempt, ..
            } if s.as_str() == step => Some(*attempt),
            _ => None,
        });
        let found = match req.attempt {
            Some(w) => started.find(|a| *a == w),
            None => started.next_back(),
        };
        if let Some(a) = found {
            break a;
        }
        if let Some(why) = no_attempt_reason(&events, step, run) {
            return Ok(LogEnd::NoAttempt(why));
        }
        if !req.follow {
            return Ok(LogEnd::NotStarted);
        }
        tokio::time::sleep(POLL).await;
        let last = events.last().map_or(0, |e| e.seq);
        events.extend(engine.log().run_events_since(run, last).await?);
    };

    // Original-stream offsets passed on so far, and the last piece seen.
    let mut printed = [0u64; 2];
    let mut gaps = 0u64;
    let mut last_seq = 0;
    // Which try they are of: another machine starts its output afresh.
    let mut current = 1;
    loop {
        let logged = events.iter().find_map(|e| match &e.event {
            Event::AttemptLogged {
                attempt: a,
                stdout,
                stderr,
                complete,
                ..
            } if *a == attempt => Some((stdout.clone(), stderr.clone(), *complete)),
            _ => None,
        });
        let ended = events.iter().any(|e| attempt_ended(&e.event, attempt));
        if let Some((stdout, stderr, complete)) = logged.clone().filter(|_| ended || !req.follow) {
            let mut left_out = 0;
            let mut saved_text = false;
            for stream in &req.streams {
                let meta: Option<&SavedLog> = match stream {
                    Stream::Stdout => stdout.as_ref(),
                    Stream::Stderr => stderr.as_ref(),
                };
                let Some(meta) = meta else { continue };
                let text = read_saved(engine.logs(), meta).await?;
                let at = stream_index(*stream);
                let same_try =
                    LogKey::parse(&meta.key).is_none_or(|k| k.attempt == attempt.of_try(current));
                if !same_try && std::mem::take(&mut printed[at]) > 0 {
                    let again = LogPiece {
                        stream: *stream,
                        ts_ms: None,
                        bytes: AGAIN.to_vec(),
                        saved: true,
                    };
                    if !sink(again) {
                        return Ok(LogEnd::Stopped);
                    }
                }
                let from = resume_at(&text, meta, complete, printed[at]);
                saved_text |= !text.is_empty();
                left_out += meta.left_out_bytes;
                let piece = LogPiece {
                    stream: *stream,
                    ts_ms: None,
                    bytes: text[from..].to_vec(),
                    saved: true,
                };
                if !piece.bytes.is_empty() && !sink(piece) {
                    return Ok(LogEnd::Stopped);
                }
            }
            return Ok(LogEnd::Read {
                attempt,
                saved: true,
                complete,
                left_out_bytes: left_out + gaps,
                saved_text,
                live_text: printed != [0, 0],
                no_log_kept: false,
            });
        }

        // Still running (or its logs were never recorded): live pieces.
        for p in engine.live().pieces_since(attempt, last_seq).await? {
            last_seq = p.seq;
            if try_of(p.seq) > current {
                current = try_of(p.seq);
                gaps = 0;
                for stream in Stream::ALL {
                    if std::mem::take(&mut printed[stream_index(stream)]) == 0 {
                        continue;
                    }
                    let again = LogPiece {
                        stream,
                        ts_ms: Some(p.ts_ms),
                        bytes: AGAIN.to_vec(),
                        saved: false,
                    };
                    if !sink(again) {
                        return Ok(LogEnd::Stopped);
                    }
                }
            }
            if !req.streams.contains(&p.stream) {
                continue;
            }
            let at = &mut printed[stream_index(p.stream)];
            let end = p.offset + p.bytes.len() as u64;
            if end <= *at {
                continue;
            }
            if p.offset > *at {
                gaps += p.offset - *at;
                let gap = LogPiece {
                    stream: p.stream,
                    ts_ms: Some(p.ts_ms),
                    bytes: left_out_line(p.offset - *at).into_bytes(),
                    saved: false,
                };
                if !sink(gap) {
                    return Ok(LogEnd::Stopped);
                }
            }
            let skip = usize::try_from(at.saturating_sub(p.offset)).unwrap_or(0);
            let piece = LogPiece {
                stream: p.stream,
                ts_ms: Some(p.ts_ms),
                bytes: p.bytes[skip..].to_vec(),
                saved: false,
            };
            *at = end;
            if !piece.bytes.is_empty() && !sink(piece) {
                return Ok(LogEnd::Stopped);
            }
        }
        let run_over = events
            .iter()
            .any(|e| matches!(e.event, Event::RunFinished { .. }));
        if !req.follow || ended || run_over {
            return Ok(LogEnd::Read {
                attempt,
                saved: false,
                complete: false,
                left_out_bytes: gaps,
                saved_text: false,
                live_text: printed != [0, 0],
                no_log_kept: ended && printed == [0, 0] && logged.is_none(),
            });
        }
        tokio::time::sleep(POLL).await;
        let last = events.last().map_or(0, |e| e.seq);
        events.extend(engine.log().run_events_since(run, last).await?);
    }
}
