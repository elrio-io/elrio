//! `elrio logs` and `elrio watch` (ARCHITECTURE.md §14.3). Both only read:
//! the event log, the live tables and saved logs.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use core_types::event::{Event, LoggedEvent, RunStatus};
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::logs::Stream;
use core_types::usage::Usage;
use engine::live::{TimedReading, parse_readings, read_saved};
use engine::logread::{LogEnd, LogRequest, read_log};
use engine::run::{Engine, EngineError};
use engine::view::{
    InputProgress, LogLine, ReadingView, RunFold, RunState, RunView, StepState, StreamReading,
    StreamWaiting,
};
use serde_json::json;

use crate::Cli;
use crate::through::{Message, Server};

/// How often both commands look for news.
const POLL: Duration = Duration::from_secs(1);

async fn resolve_run(engine: &Engine, run: Option<&str>) -> Result<RunId> {
    Ok(match run {
        Some(r) => crate::commands::resolve_run(engine.log(), r).await?,
        None => engine
            .log()
            .latest_run()
            .await?
            .context("no runs recorded in this database")?,
    })
}

/// Writes output as raw bytes, or as JSON lines.
struct Printer {
    json: bool,
}

impl Printer {
    fn output(&self, stream: Stream, ts_ms: Option<i64>, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut out = std::io::stdout().lock();
        if self.json {
            let line = json!({
                "type": "output",
                "stream": stream,
                "ts_ms": ts_ms,
                "text": String::from_utf8_lossy(bytes),
            });
            writeln!(out, "{line}")?;
        } else {
            out.write_all(bytes)?;
        }
        out.flush()?;
        Ok(())
    }

    /// A saved log: one JSON line per line of text.
    fn saved(&self, stream: Stream, bytes: &[u8]) -> Result<()> {
        if !self.json {
            return self.output(stream, None, bytes);
        }
        for line in bytes.split_inclusive(|b| *b == b'\n') {
            self.output(stream, None, line)?;
        }
        Ok(())
    }

    fn end(&self, complete: bool, left_out_bytes: u64) -> Result<()> {
        if self.json {
            outln!(
                "{}",
                json!({"type": "end", "complete": complete, "left_out_bytes": left_out_bytes})
            )?;
        }
        Ok(())
    }
}

pub async fn logs(
    cli: &Cli,
    step: &str,
    run: Option<&str>,
    attempt: Option<&str>,
    only: Option<Stream>,
    follow: bool,
) -> Result<ExitCode> {
    // Whoever follows a run stops it themselves; a database restart does not.
    let engine = crate::commands::open_engine(cli, 1)
        .await?
        .patient(CancellationToken::new());
    let run = resolve_run(&engine, run).await?;
    let wanted: Option<AttemptId> = attempt
        .map(|a| {
            a.parse()
                .map_err(|_| anyhow::anyhow!("invalid attempt id {a}"))
        })
        .transpose()?;
    let req = LogRequest {
        run,
        step: step.to_owned(),
        attempt: wanted,
        streams: match only {
            Some(s) => vec![s],
            None => Stream::ALL.to_vec(),
        },
        follow,
    };
    let printer = Printer { json: cli.json };
    let mut failed: Option<anyhow::Error> = None;
    let end = read_log(&engine, &req, |p| {
        let wrote = if p.saved {
            printer.saved(p.stream, &p.bytes)
        } else {
            printer.output(p.stream, p.ts_ms, &p.bytes)
        };
        match wrote {
            Ok(()) => true,
            Err(e) => {
                failed = Some(e);
                false
            }
        }
    })
    .await;
    let end = match end {
        Ok(end) => end,
        Err(e @ EngineError::LogMismatch { .. }) => {
            eprintln!("error: {e}");
            return Ok(ExitCode::from(1));
        }
        Err(e) => return Err(e.into()),
    };
    match end {
        LogEnd::Stopped => {
            Err(failed.unwrap_or_else(|| anyhow::anyhow!("stopped writing the log")))
        }
        LogEnd::NoAttempt(why) => {
            eprintln!("{why}");
            Ok(ExitCode::from(1))
        }
        LogEnd::NotStarted => {
            eprintln!("{step} has not started in run {run}");
            Ok(ExitCode::from(1))
        }
        LogEnd::Read {
            attempt,
            saved,
            complete,
            left_out_bytes,
            saved_text,
            live_text,
            no_log_kept,
        } => {
            if saved {
                if !saved_text && !live_text && !cli.json {
                    let only = only.map(|s| s.to_string());
                    eprintln!("{}", wrote_nothing(step, only.as_deref()));
                }
                printer.end(complete, left_out_bytes)?;
            } else if no_log_kept {
                eprintln!("no log was kept for attempt {attempt} of {step}");
                return Ok(ExitCode::from(1));
            } else {
                printer.end(false, left_out_bytes)?;
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `elrio logs` through an `elrio serve`.
pub async fn logs_through(
    cli: &Cli,
    server: &Server,
    step: &str,
    run: Option<&str>,
    attempt: Option<&str>,
    only: Option<Stream>,
    follow: bool,
) -> Result<ExitCode> {
    let run = server.run_named(run).await?;
    let only = only.map(|s| s.to_string());
    let mut query = Vec::new();
    if let Some(a) = attempt {
        query.push(("attempt", a));
    }
    if let Some(s) = &only {
        query.push(("stream", s.as_str()));
    }
    if follow {
        query.push(("follow", "true"));
    }
    let printer = Printer { json: cli.json };
    let mut lines = server.log(&run, step, &query).await?;
    let mut any = false;
    while let Some(some) = lines.next().await? {
        for line in some {
            match line {
                LogLine::Output {
                    stream,
                    ts_ms,
                    text,
                } => {
                    any = any || !text.is_empty();
                    printer.output(stream, ts_ms, text.as_bytes())?;
                }
                LogLine::End {
                    complete,
                    left_out_bytes,
                } => {
                    if complete && !any && !cli.json {
                        eprintln!("{}", wrote_nothing(step, only.as_deref()));
                    }
                    printer.end(complete, left_out_bytes)?;
                    return Ok(ExitCode::SUCCESS);
                }
                LogLine::None { why } => {
                    eprintln!("{why}");
                    return Ok(ExitCode::from(1));
                }
            }
        }
    }
    // The server says how a log ends, so this one was cut short.
    bail!(
        "{} stopped sending the log before its end: it was stopped, or you may no longer see this run",
        server.address()
    )
}

fn wrote_nothing(step: &str, only: Option<&str>) -> String {
    match only {
        Some(s) => format!("{step} wrote nothing to its {s} stream"),
        None => format!("{step} wrote nothing to its output or error streams"),
    }
}

/// What `watch` shows of one step.
#[derive(Clone, PartialEq)]
struct StepView {
    state: StepState,
    started_ms: Option<i64>,
    waiting_since_ms: Option<i64>,
    ended_ms: Option<i64>,
    reading: Option<ReadingView>,
    usage: Option<Usage>,
}

impl StepView {
    /// As [`engine::view::StepView::ran_ms`].
    fn ran_ms(&self, now_ms: i64) -> Option<i64> {
        engine::view::ran_ms(
            self.ended_ms.is_some(),
            self.usage.as_ref(),
            self.reading.as_ref(),
            now_ms,
        )
    }

    fn of(s: &engine::view::StepView) -> Self {
        Self {
            state: s.state,
            started_ms: s.current().map(|a| a.started_ms),
            waiting_since_ms: s.waiting_since_ms,
            ended_ms: s.ended_ms,
            reading: s.reading.clone(),
            usage: s.current().and_then(|a| a.usage.clone()),
        }
    }
}

fn step_views(v: &RunView) -> BTreeMap<String, StepView> {
    v.steps
        .iter()
        .map(|(k, s)| (k.clone(), StepView::of(s)))
        .collect()
}

pub(crate) fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    if b >= (1u64 << 30) as f64 {
        format!("{:.1} GiB", b / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MiB", b / (1u64 << 20) as f64)
    }
}

/// Average CPUs in use, with a leading space; empty for under a second,
/// where the average means little.
fn cpus(cpu_usec: Option<u64>, elapsed_ms: u64) -> String {
    match cpu_usec {
        Some(c) if elapsed_ms >= 1000 => {
            format!("  {:.1} CPUs", c as f64 / (elapsed_ms as f64 * 1000.0))
        }
        _ => String::new(),
    }
}

fn human_ms(ms: i64) -> String {
    let s = u64::try_from(ms.max(0) / 1000).unwrap_or(0);
    match s {
        0..=119 => format!("{s}s"),
        120..=7199 => format!("{}m", s / 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}

fn step_line(step: &str, v: &StepView, now_ms: i64) -> String {
    let state = v.state.label();
    let mut line = format!("  {step:<20} {state:<10}");
    let time = match (v.waiting_since_ms, v.started_ms) {
        (_, None) => return line.trim_end().to_owned(),
        // How long it has waited.
        (Some(since), _) => human_ms(now_ms - since),
        _ => v.ran_ms(now_ms).map(human_ms).unwrap_or_default(),
    };
    line.push_str(&format!(" {time:>6}"));
    let figure = |f: Option<core_types::usage::Figure>| f.map(|f| f.value);
    match (&v.usage, &v.reading) {
        (Some(u), _) => line.push_str(&format!(
            "  peak memory {}{}  peak disk {}",
            memory_text(
                figure(u.memory_in_use_peak_bytes),
                figure(u.memory_peak_bytes),
                u.requested.memory_mb
            ),
            cpus(figure(u.cpu_usec), u.wall_ms),
            figure(u.scratch_peak_bytes).map_or("?".into(), fmt_bytes),
        )),
        (None, Some(r)) if v.ended_ms.is_none() => {
            let x = &r.reading;
            line.push_str(&format!(
                "  memory {} (peak {}){}  disk {}",
                memory_text(
                    figure(x.memory_in_use_bytes),
                    figure(x.memory_bytes),
                    r.requested.memory_mb
                ),
                figure(x.memory_in_use_peak_bytes.or(x.memory_peak_bytes))
                    .map_or("?".into(), fmt_bytes),
                cpus(figure(x.cpu_usec), x.elapsed_ms),
                figure(x.scratch_bytes).map_or("?".into(), fmt_bytes),
            ));
        }
        _ => {}
    }
    line
}

/// Memory in use against what the step asked for, then the figure with
/// file cache when that is more: `210.0 MiB of 2.0 GiB (2.0 GiB with file
/// cache)`. Records from before 2026-12-06 have only the figure with cache.
fn memory_text(in_use: Option<u64>, with_cache: Option<u64>, requested_mb: u64) -> String {
    let shown = in_use.or(with_cache).map_or("?".into(), fmt_bytes);
    let asked = fmt_bytes(requested_mb << 20);
    match (in_use, with_cache) {
        (Some(i), Some(c)) if c > i => {
            format!("{shown} of {asked} ({} with file cache)", fmt_bytes(c))
        }
        _ => format!("{shown} of {asked}"),
    }
}

/// How far copying a run's inputs has got, and what is being retried.
fn input_lines(p: &InputProgress) -> Vec<String> {
    let mut out = Vec::new();
    if p.total > 0 {
        out.push(format!(
            "  inputs: {} of {} copied, {}",
            p.copied,
            p.total,
            fmt_bytes(p.copied_bytes)
        ));
    }
    for (source, r) in &p.retrying {
        out.push(format!(
            "  retrying input {source}: try {} failed: {}; next try in {}",
            r.attempt,
            r.cause,
            human_ms(i64::try_from(r.retry_in_ms).unwrap_or(i64::MAX))
        ));
    }
    // The run goes on without them, so say so before it ends.
    for (source, cause) in &p.failed {
        out.push(format!("  could not copy input {source}: {cause}"));
    }
    out
}

/// One line of `watch --json`, with the time it is ordered by.
struct Item {
    ts_ms: i64,
    line: serde_json::Value,
}

/// Shows a run as it goes, from wherever its history comes.
struct Screen {
    json: bool,
    tty: bool,
    first: bool,
    interrupted: bool,
    /// What was shown last.
    steps: BTreeMap<String, StepView>,
    inputs: InputProgress,
}

impl Screen {
    fn new(json: bool) -> Self {
        Self {
            json,
            tty: !json && std::io::stdout().is_terminal(),
            first: true,
            interrupted: false,
            steps: BTreeMap::new(),
            inputs: InputProgress::default(),
        }
    }

    fn show(&mut self, view: &RunView, mut items: Vec<Item>, state: RunState) -> Result<()> {
        let lost = state == RunState::Lost;
        let steps = step_views(view);
        let first = self.first;
        let status = view.status;
        let reason = view.reason.clone();
        let stop = view.stop.clone();
        let inputs = &view.inputs;
        let name = view
            .number
            .as_ref()
            .map_or_else(|| view.run_id.to_string(), ToString::to_string);

        let now = engine::live::now_ms();
        if self.json {
            items.sort_by_key(|i| i.ts_ms);
            let mut out = std::io::stdout().lock();
            for i in items {
                writeln!(out, "{}", i.line)?;
            }
            if lost {
                writeln!(out, "{}", json!({"type": "lost"}))?;
            }
            out.flush()?;
        } else if self.tty {
            let mut out = std::io::stdout().lock();
            write!(
                out,
                "\x1b[H\x1b[2J{}",
                header(&name, &steps, status, state, stop.is_some())
            )?;
            for line in input_lines(inputs) {
                writeln!(out, "{line}")?;
            }
            for (step, v) in &steps {
                writeln!(out, "{}", step_line(step, v, now))?;
            }
            if let Some(r) = &reason {
                writeln!(out, "  why: {r}")?;
            }
            if let Some(s) = &stop {
                writeln!(out, "  {}", s.words(status))?;
            }
            out.flush()?;
        } else {
            let mut out = std::io::stdout().lock();
            let interrupted = state == RunState::Interrupted;
            if interrupted != self.interrupted {
                let words = match interrupted {
                    true => "interrupted: its orchestrator went silent; waiting to be taken over",
                    false => "running again",
                };
                writeln!(out, "{words}")?;
            }
            self.interrupted = interrupted;
            if first {
                write!(
                    out,
                    "{}",
                    header(&name, &steps, status, state, stop.is_some())
                )?;
            }
            if first || *inputs != self.inputs {
                for line in input_lines(inputs) {
                    writeln!(out, "{line}")?;
                }
            }
            for (step, v) in &steps {
                if self.steps.get(step) != Some(v) {
                    writeln!(out, "{}", step_line(step, v, now))?;
                }
            }
            if let Some(ended) = status {
                writeln!(out, "{ended:?}")?;
                if let Some(r) = &reason {
                    writeln!(out, "  why: {r}")?;
                }
                if let Some(s) = &stop {
                    writeln!(out, "  {}", s.words(status))?;
                }
            } else if lost {
                writeln!(
                    out,
                    "lost: the orchestrator stopped before the run finished"
                )?;
            }
            out.flush()?;
        }
        self.first = false;
        self.inputs = inputs.clone();
        self.steps = steps;
        Ok(())
    }
}

/// The exit code of `watch`, once the run has ended.
fn ended(status: Option<RunStatus>, state: RunState) -> Option<ExitCode> {
    match (status, state == RunState::Lost) {
        (Some(RunStatus::Succeeded), _) => Some(ExitCode::SUCCESS),
        (Some(_), _) => Some(ExitCode::from(1)),
        (None, true) => Some(ExitCode::from(2)),
        (None, false) => None,
    }
}

/// A history entry, as `watch --json` prints it.
fn entry_item(e: &LoggedEvent) -> Item {
    Item {
        ts_ms: e.ts_ms,
        line: json!({"type": "event", "seq": e.seq, "ts_ms": e.ts_ms, "event": e.event}),
    }
}

pub async fn watch(cli: &Cli, run: Option<&str>) -> Result<ExitCode> {
    // Whoever follows a run stops it themselves; a database restart does not.
    let engine = crate::commands::open_engine(cli, 1)
        .await?
        .patient(CancellationToken::new());
    let run = resolve_run(&engine, run).await?;
    let mut screen = Screen::new(cli.json);
    let mut fold = RunFold::new(run);
    let mut emitted: BTreeSet<(AttemptId, i32)> = BTreeSet::new();
    loop {
        let new = engine.log().run_events_since(run, fold.last_seq()).await?;
        if screen.first && new.is_empty() {
            bail!("run {run} not found");
        }
        let mut items: Vec<Item> = Vec::new();
        for e in &new {
            items.push(entry_item(e));
            fold.apply(e)?;
            if let Event::AttemptLogged {
                attempt,
                readings: Some(saved),
                ..
            } = &e.event
                && cli.json
            {
                // A finished attempt's readings, for a late watcher.
                let step = fold.step_of(*attempt).unwrap_or_default().to_owned();
                match read_saved(engine.logs(), saved).await {
                    Ok(bytes) => {
                        for (i, r) in parse_readings(&bytes).into_iter().enumerate() {
                            let nth = i32::try_from(i + 1).unwrap_or(i32::MAX);
                            let seq = engine::live::row_of_saved(*attempt, &saved.key, nth);
                            if emitted.insert((*attempt, seq)) {
                                items.push(reading_item(&step, *attempt, seq, &r));
                            }
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "reading saved readings failed"),
                }
            }
        }
        for r in engine.live().run_readings(run).await? {
            let Some(step) = fold.step_of(r.attempt).map(str::to_owned) else {
                continue;
            };
            if cli.json && emitted.insert((r.attempt, r.seq)) {
                let timed = TimedReading {
                    ts_ms: r.ts_ms,
                    reading: r.reading.clone(),
                };
                items.push(reading_item(&step, r.attempt, r.seq, &timed));
            }
            fold.apply_reading(r);
        }
        if !fold.under_way().is_empty() {
            fold.apply_waiting(&engine.log().waiting_attempts(&[run]).await?);
        }
        if fold.view().status.is_none() {
            fold.settle(engine.log().run_last_seen(run).await?);
        }
        let view = fold.view();
        screen.show(view, items, view.state)?;
        match ended(view.status, view.state) {
            Some(code) => return Ok(code),
            None => tokio::time::sleep(POLL).await,
        }
    }
}

/// A run as its stream tells it.
struct Followed<'a> {
    server: &'a Server,
    run: String,
    json: bool,
    fold: RunFold,
    /// The steps that wait for a machine.
    waiting: BTreeSet<String>,
    /// The readings printed so far, which a stream opened again repeats.
    emitted: BTreeSet<(AttemptId, i32)>,
    items: Vec<Item>,
}

impl Followed<'_> {
    async fn take(&mut self, m: &Message) -> Result<()> {
        let bad = || self.server.other_version();
        match m.name.as_str() {
            "entry" => {
                let e: LoggedEvent = serde_json::from_str(&m.data).with_context(bad)?;
                self.items.push(entry_item(&e));
                self.fold.apply(&e)?;
                if self.json
                    && let Event::AttemptLogged {
                        attempt,
                        readings: Some(saved),
                        ..
                    } = &e.event
                {
                    self.saved(*attempt, &saved.key).await;
                }
            }
            "reading" => {
                let r: StreamReading = serde_json::from_str(&m.data).with_context(bad)?;
                let v = r.reading;
                let timed = TimedReading {
                    ts_ms: v.ts_ms,
                    reading: v.reading.clone(),
                };
                self.reading(&r.step, v.attempt, v.seq, &timed);
                self.fold.apply_reading(v);
            }
            "waiting" => {
                let w: StreamWaiting = serde_json::from_str(&m.data).with_context(bad)?;
                self.waiting = w.steps.into_iter().collect();
            }
            // A newer server's, which this elrio can do without.
            _ => {}
        }
        Ok(())
    }

    fn reading(&mut self, step: &str, attempt: AttemptId, seq: i32, r: &TimedReading) {
        if self.json && self.emitted.insert((attempt, seq)) {
            self.items.push(reading_item(step, attempt, seq, r));
        }
    }

    /// The saved readings of a finished attempt, for a late watcher.
    async fn saved(&mut self, attempt: AttemptId, key: &str) {
        let step = self.fold.step_of(attempt).unwrap_or_default().to_owned();
        let id = attempt.to_string();
        let saved = match self.server.readings(&self.run, &step, &id).await {
            Ok(r) => r.readings,
            Err(e) => {
                tracing::warn!(error = %e, "reading saved readings failed");
                return;
            }
        };
        for (i, r) in saved.into_iter().enumerate() {
            let nth = i32::try_from(i + 1).unwrap_or(i32::MAX);
            let seq = engine::live::row_of_saved(attempt, key, nth);
            let timed = TimedReading {
                ts_ms: r.ts_ms,
                reading: r.reading,
            };
            self.reading(&step, attempt, seq, &timed);
        }
    }

    /// Shows what has come since, once anything has.
    fn show(&mut self, screen: &mut Screen, state: RunState) -> Result<()> {
        if self.fold.last_seq() == 0 {
            return Ok(());
        }
        // The stream does not say since when a step waits, so it counts from
        // when the step was given to the queue.
        let steps = self.fold.view().steps.values();
        let since = steps
            .filter(|s| self.waiting.contains(&s.name))
            .filter_map(|s| s.current().map(|a| (a.id, a.started_ms)))
            .collect();
        self.fold.apply_waiting(&since);
        screen.show(self.fold.view(), std::mem::take(&mut self.items), state)
    }
}

/// `elrio watch` through an `elrio serve`: its stream has the history and the
/// readings, and a lost connection is taken up again after the last entry.
pub async fn watch_through(cli: &Cli, server: &Server, run: Option<&str>) -> Result<ExitCode> {
    // By its run id, which the entries name.
    let run = server.run(&server.run_named(run).await?).await?.run_id;
    let mut screen = Screen::new(cli.json);
    let mut followed = Followed {
        server,
        run: run.to_string(),
        json: cli.json,
        fold: RunFold::new(run),
        waiting: BTreeSet::new(),
        emitted: BTreeSet::new(),
        items: Vec::new(),
    };
    let mut away = false;
    loop {
        let after = followed.fold.last_seq();
        let Some(mut stream) = server.events(&followed.run, after).await? else {
            if !std::mem::replace(&mut away, true) {
                eprintln!(
                    "cannot reach elrio serve at {}: trying again until it answers",
                    server.address()
                );
            }
            tokio::time::sleep(POLL).await;
            continue;
        };
        away = false;
        // A new stream says who waits only once somebody does.
        followed.waiting.clear();
        // The stream does not say that the run's orchestrator went silent.
        let mut state = state_of(server, &followed.run).await?;
        let mut look = tokio::time::interval_at(tokio::time::Instant::now() + LOOK, LOOK);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + POLL, POLL);
        loop {
            tokio::select! {
                some = stream.next() => match some {
                    Some(messages) => {
                        for m in &messages {
                            followed.take(m).await?;
                        }
                    }
                    None => break,
                },
                _ = tick.tick() => followed.show(&mut screen, state)?,
                _ = look.tick() => state = state_of(server, &followed.run).await?,
            }
        }
        // The stream ends with the run, and breaks off with the server.
        let status = followed.fold.view().status;
        let state = state_of(server, &followed.run).await?;
        followed.show(&mut screen, state)?;
        if let Some(code) = ended(status, state) {
            return Ok(code);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// How often a run that is watched through a server is asked where it stands.
const LOOK: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a run stands, as far as the server can say now.
async fn state_of(server: &Server, run: &str) -> Result<RunState> {
    let there = server.run_if_there(run).await?;
    Ok(there.map_or(RunState::Running, |v| v.state))
}

fn reading_item(step: &str, attempt: AttemptId, seq: i32, r: &TimedReading) -> Item {
    Item {
        ts_ms: r.ts_ms,
        line: json!({
            "type": "reading",
            "ts_ms": r.ts_ms,
            "step": step,
            "attempt": attempt,
            "seq": seq,
            "reading": r.reading,
        }),
    }
}

fn header(
    run: &str,
    steps: &BTreeMap<String, StepView>,
    status: Option<RunStatus>,
    state: RunState,
    stopping: bool,
) -> String {
    let count = |label: &str| steps.values().filter(|v| v.state.label() == label).count();
    let state = match (status, state) {
        (Some(s), _) => format!("{s:?}"),
        (None, RunState::Interrupted) => "interrupted, waiting to be taken over".into(),
        (None, RunState::Running) if stopping => "stopping".into(),
        (None, s) => s.name().into(),
    };
    format!(
        "run {run}  {state}  {} running,{} {} committed\n",
        count("running"),
        match count("queued") {
            0 => String::new(),
            n => format!(" {n} waiting for a machine,"),
        },
        count("committed") + count("reused")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_leads_with_memory_in_use_and_adds_file_cache() {
        let mib = 1 << 20;
        assert_eq!(
            memory_text(Some(210 * mib), Some(2000 * mib), 2000),
            format!(
                "{} of {} ({} with file cache)",
                fmt_bytes(210 * mib),
                fmt_bytes(2000 * mib),
                fmt_bytes(2000 * mib)
            )
        );
        // No file cache, or a record from before 2026-12-06.
        assert_eq!(
            memory_text(Some(64 * mib), Some(64 * mib), 100),
            format!("{} of {}", fmt_bytes(64 * mib), fmt_bytes(100 * mib))
        );
        assert_eq!(
            memory_text(None, Some(806 * mib), 2000),
            format!("{} of {}", fmt_bytes(806 * mib), fmt_bytes(2000 * mib))
        );
        assert_eq!(
            memory_text(None, None, 100),
            format!("? of {}", fmt_bytes(100 * mib))
        );
    }
}
