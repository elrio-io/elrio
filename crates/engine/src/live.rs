//! Live logs and readings (ARCHITECTURE.md §14.3), and saving them to the
//! store's `logs/` area when an attempt ends (§5.2).
//!
//! While an attempt runs, a [`Shipper`] tails its `stdout.log` and
//! `stderr.log` into `elrio_log_pieces` and inserts each reading into
//! `elrio_readings`. Those are working tables, not the history: an
//! attempt's rows are deleted once its `AttemptLogged` event is appended.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cas::{LogStore, PutLog};
use core_types::Digest;
use core_types::StepId;
use core_types::exec::CancellationToken;
use core_types::ids::{AttemptId, RunId};
use core_types::logs::{LogFile, LogKey, SavedLog, Stream};
use core_types::spec::Resources;
use core_types::usage::Reading;
use serde::{Deserialize, Serialize};

use crate::db::pg;
use crate::run::{EngineError, Result};
use crate::session::Db;

/// How often a running attempt's new output is sent to the database.
pub const SHIP_INTERVAL: Duration = Duration::from_secs(1);
/// The largest piece of output in one row.
pub const PIECE_MAX: u64 = 256 * 1024;
/// Per stream per attempt, output up to this size is kept whole.
pub const LOG_LIMIT: u64 = 64 << 20;
/// Past [`LOG_LIMIT`], the first this many bytes are kept ...
pub const LOG_HEAD: u64 = 16 << 20;
/// ... and the last this many.
pub const LOG_TAIL: u64 = LOG_LIMIT - LOG_HEAD;

/// Rows of an attempt's `n`th try are numbered from `(n - 1)` times this, so
/// a try on another machine never collides with the interrupted one's.
pub(crate) const TRY_ROWS: i32 = 10_000_000;

/// The number before the first row of a try (from 1).
fn before_try(n: u32) -> i32 {
    i32::try_from(n.saturating_sub(1))
        .unwrap_or(i32::MAX)
        .saturating_mul(TRY_ROWS)
}

/// Which try of its attempt a row belongs to.
pub(crate) fn try_of(seq: i32) -> u32 {
    u32::try_from((seq - 1).max(0) / TRY_ROWS).unwrap_or(0) + 1
}

/// The number a reading had as a live row, from its place (from 1) in the
/// attempt's saved file `key`.
pub fn row_of_saved(attempt: AttemptId, key: &str, nth: i32) -> i32 {
    let n = LogKey::parse(key).map_or(1, |k| attempt.try_of(k.attempt));
    before_try(n).saturating_add(nth)
}

/// One piece of an attempt's output, as it left the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Order within the attempt, across both streams, from 1.
    pub seq: i32,
    pub stream: Stream,
    /// Where the piece starts in its stream.
    pub offset: u64,
    /// When it left the machine, in milliseconds since the Unix epoch.
    pub ts_ms: i64,
    pub bytes: Vec<u8>,
}

/// A reading with when it was taken: one line of a saved readings file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedReading {
    pub ts_ms: i64,
    pub reading: Reading,
}

/// A reading in the database, while its attempt runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveReading {
    pub attempt: AttemptId,
    /// Order within the attempt, from 1.
    pub seq: i32,
    pub ts_ms: i64,
    pub reading: Reading,
    /// What the step asked for.
    pub requested: Resources,
}

/// Where an attempt's logs and readings were saved, as carried from a
/// worker to the orchestrator and recorded in `AttemptLogged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptLogs {
    pub stdout: Option<SavedLog>,
    pub stderr: Option<SavedLog>,
    pub readings: Option<SavedLog>,
    /// False when rebuilt from the database after the machine was lost.
    pub complete: bool,
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn int(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Handle to the live tables. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Live {
    client: Db,
}

impl Live {
    /// Connects, creating the schema if needed.
    pub async fn connect(url: &str) -> Result<Self> {
        Ok(Self::new(Db::connect(url).await?))
    }

    pub(crate) fn new(client: Db) -> Self {
        Self { client }
    }

    /// The live tables, never waiting for a database that is away.
    fn impatient(&self) -> Self {
        Self::new(self.client.impatient())
    }

    async fn insert_pieces(&self, run: RunId, attempt: AttemptId, pieces: &[Piece]) -> Result<()> {
        if pieces.is_empty() {
            return Ok(());
        }
        let streams: Vec<&str> = pieces.iter().map(|p| p.stream.as_str()).collect();
        let seqs: Vec<i32> = pieces.iter().map(|p| p.seq).collect();
        let offsets: Vec<i64> = pieces.iter().map(|p| int(p.offset)).collect();
        let times: Vec<i64> = pieces.iter().map(|p| p.ts_ms).collect();
        let bytes: Vec<&[u8]> = pieces.iter().map(|p| p.bytes.as_slice()).collect();
        self.client
            .execute(
                "INSERT INTO elrio_log_pieces (attempt, run_id, stream, seq, offset_bytes, ts_ms, bytes)
                 SELECT $1, $2, u.s, u.q, u.o, u.t, u.b
                 FROM unnest($3::text[], $4::int[], $5::bigint[], $6::bigint[], $7::bytea[]) AS u(s, q, o, t, b)
                 ON CONFLICT DO NOTHING",
                &[
                    &attempt.to_string(),
                    &run.to_string(),
                    &streams,
                    &seqs,
                    &offsets,
                    &times,
                    &bytes,
                ],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Adds one piece of a build's log while it is written
    /// (ARCHITECTURE.md §6.7), as one stream of its attempt's `n`th try.
    pub(crate) async fn ship_build_log(
        &self,
        run: RunId,
        attempt: AttemptId,
        n: u32,
        seq: i32,
        offset: u64,
        bytes: Vec<u8>,
    ) -> Result<()> {
        let piece = Piece {
            seq: before_try(n).saturating_add(seq),
            stream: Stream::Stdout,
            offset,
            ts_ms: now_ms(),
            bytes,
        };
        self.insert_pieces(run, attempt, &[piece]).await
    }

    /// Everything shipped of an attempt's output so far, by its latest try,
    /// in order.
    pub async fn text_of(&self, attempt: AttemptId) -> Result<String> {
        let pieces = self.pieces_since(attempt, 0).await?;
        let latest = pieces.last().map_or(1, |p| try_of(p.seq));
        let bytes: Vec<u8> = pieces
            .into_iter()
            .filter(|p| try_of(p.seq) == latest)
            .flat_map(|p| p.bytes)
            .collect();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn insert_reading(
        &self,
        run: RunId,
        attempt: AttemptId,
        seq: i32,
        r: &TimedReading,
        requested: &Resources,
    ) -> Result<()> {
        let reading = serde_json::to_value(&r.reading).map_err(json)?;
        let cpus = i32::try_from(requested.cpus).unwrap_or(i32::MAX);
        self.client
            .execute(
                "INSERT INTO elrio_readings (attempt, run_id, seq, ts_ms, reading, cpus, memory_mb)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
                &[
                    &attempt.to_string(),
                    &run.to_string(),
                    &seq,
                    &r.ts_ms,
                    &reading,
                    &cpus,
                    &int(requested.memory_mb),
                ],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Deletes the rows of tries before the `n`th: that one starts afresh.
    /// The reading of 0 ms that says so (`PgQueue::claim`) stays, for pages
    /// that still show an earlier one.
    async fn forget_tries_before(&self, attempt: AttemptId, n: u32) -> Result<()> {
        for sql in [
            "DELETE FROM elrio_log_pieces WHERE attempt = $1 AND seq <= $2",
            "DELETE FROM elrio_readings WHERE attempt = $1 AND seq < $2",
        ] {
            self.client
                .execute(sql, &[&attempt.to_string(), &before_try(n)])
                .await
                .map_err(pg)?;
        }
        Ok(())
    }

    /// Deletes a stream's pieces after its head that end before `before`.
    async fn trim(&self, attempt: AttemptId, stream: Stream, before: u64) -> Result<()> {
        self.client
            .execute(
                "DELETE FROM elrio_log_pieces
                 WHERE attempt = $1 AND stream = $2 AND offset_bytes >= $3
                   AND offset_bytes + octet_length(bytes) <= $4",
                &[
                    &attempt.to_string(),
                    &stream.as_str(),
                    &int(LOG_HEAD),
                    &int(before),
                ],
            )
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// The attempt's pieces after `after_seq` (0 for all), in order.
    pub async fn pieces_since(&self, attempt: AttemptId, after_seq: i32) -> Result<Vec<Piece>> {
        let rows = self
            .client
            .query(
                "SELECT seq, stream, offset_bytes, ts_ms, bytes FROM elrio_log_pieces
                 WHERE attempt = $1 AND seq > $2 ORDER BY seq",
                &[&attempt.to_string(), &after_seq],
            )
            .await
            .map_err(pg)?;
        rows.iter()
            .map(|r| {
                let stream: String = r.get(1);
                Ok(Piece {
                    seq: r.get(0),
                    stream: stream.parse().map_err(EngineError::Database)?,
                    offset: u64::try_from(r.get::<_, i64>(2)).unwrap_or(0),
                    ts_ms: r.get(3),
                    bytes: r.get(4),
                })
            })
            .collect()
    }

    /// The attempt's readings after `after_seq` (0 for all), in order.
    pub async fn readings_since(
        &self,
        attempt: AttemptId,
        after_seq: i32,
    ) -> Result<Vec<LiveReading>> {
        let rows = self
            .client
            .query(
                "SELECT attempt, seq, ts_ms, reading, cpus, memory_mb FROM elrio_readings
                 WHERE attempt = $1 AND seq > $2 ORDER BY seq",
                &[&attempt.to_string(), &after_seq],
            )
            .await
            .map_err(pg)?;
        rows.iter().map(live_reading).collect()
    }

    /// Every reading of `run` still in the database, oldest first.
    pub async fn run_readings(&self, run: RunId) -> Result<Vec<LiveReading>> {
        let rows = self
            .client
            .query(
                "SELECT attempt, seq, ts_ms, reading, cpus, memory_mb FROM elrio_readings
                 WHERE run_id = $1 ORDER BY ts_ms, attempt, seq",
                &[&run.to_string()],
            )
            .await
            .map_err(pg)?;
        rows.iter().map(live_reading).collect()
    }

    /// The readings of these attempts after the one named for each, in order
    /// within an attempt. Reads nothing else, however long they have run.
    pub async fn new_readings(&self, after: &[(AttemptId, i32)]) -> Result<Vec<LiveReading>> {
        let attempts: Vec<String> = after.iter().map(|(a, _)| a.to_string()).collect();
        let seqs: Vec<i32> = after.iter().map(|(_, seq)| *seq).collect();
        let rows = self
            .client
            .query(
                "SELECT r.attempt, r.seq, r.ts_ms, r.reading, r.cpus, r.memory_mb
                 FROM unnest($1::text[], $2::int[]) AS a(attempt, seq)
                 JOIN elrio_readings r ON r.attempt = a.attempt AND r.seq > a.seq
                 ORDER BY r.attempt, r.seq",
                &[&attempts, &seqs],
            )
            .await
            .map_err(pg)?;
        rows.iter().map(live_reading).collect()
    }

    /// The latest reading of each of these attempts that has one.
    pub async fn latest_readings(&self, attempts: &[AttemptId]) -> Result<Vec<LiveReading>> {
        let ids: Vec<String> = attempts.iter().map(AttemptId::to_string).collect();
        let rows = self
            .client
            .query(
                "SELECT r.attempt, r.seq, r.ts_ms, r.reading, r.cpus, r.memory_mb
                 FROM unnest($1::text[]) AS a(attempt)
                 CROSS JOIN LATERAL (
                   SELECT * FROM elrio_readings WHERE attempt = a.attempt
                   ORDER BY seq DESC LIMIT 1) r",
                &[&ids],
            )
            .await
            .map_err(pg)?;
        rows.iter().map(live_reading).collect()
    }

    /// Whether the attempt still has rows in the live tables.
    pub async fn has_rows(&self, attempt: AttemptId) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM elrio_log_pieces WHERE attempt = $1)
                     OR EXISTS (SELECT 1 FROM elrio_readings WHERE attempt = $1)",
                &[&attempt.to_string()],
            )
            .await
            .map_err(pg)?;
        Ok(row.get(0))
    }

    /// Deletes the attempt's rows, once its logs are recorded.
    pub(crate) async fn prune(&self, attempt: AttemptId) -> Result<()> {
        let id = attempt.to_string();
        self.client
            .execute("DELETE FROM elrio_log_pieces WHERE attempt = $1", &[&id])
            .await
            .map_err(pg)?;
        self.client
            .execute("DELETE FROM elrio_readings WHERE attempt = $1", &[&id])
            .await
            .map_err(pg)?;
        Ok(())
    }

    /// Every attempt with rows, and its run.
    pub(crate) async fn attempts_with_rows(&self) -> Result<Vec<(RunId, AttemptId)>> {
        let rows = self
            .client
            .query(
                "SELECT run_id, attempt FROM elrio_log_pieces
                 UNION SELECT run_id, attempt FROM elrio_readings",
                &[],
            )
            .await
            .map_err(pg)?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let run: String = r.get(0);
                let attempt: String = r.get(1);
                Some((run.parse().ok()?, attempt.parse().ok()?))
            })
            .collect())
    }
}

fn json(e: serde_json::Error) -> EngineError {
    EngineError::Database(format!("live table JSON: {e}"))
}

fn live_reading(r: &tokio_postgres::Row) -> Result<LiveReading> {
    let attempt: String = r.get(0);
    Ok(LiveReading {
        attempt: attempt
            .parse()
            .map_err(|_| EngineError::Database(format!("bad attempt id {attempt}")))?,
        seq: r.get(1),
        ts_ms: r.get(2),
        reading: serde_json::from_value(r.get(3)).map_err(json)?,
        requested: Resources {
            cpus: u32::try_from(r.get::<_, i32>(4)).unwrap_or(0),
            memory_mb: u64::try_from(r.get::<_, i64>(5)).unwrap_or(0),
        },
    })
}

/// The new bytes of one log file since `from`, as `(offset, bytes)` pieces,
/// and the offset to read from next. Output up to [`LOG_LIMIT`] is read in
/// full; past it, only the newest [`PIECE_MAX`] bytes, leaving a gap.
/// Bytes read from a log file, with the offset they start at.
type Chunk = (u64, Vec<u8>);

fn read_new(path: &Path, from: u64) -> std::io::Result<(Vec<Chunk>, u64)> {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), from)),
        Err(e) => return Err(e),
    };
    let size = f.metadata()?.len();
    let mut out = Vec::new();
    let mut pos = from;
    let mut read_range = |start: u64, end: u64, out: &mut Vec<Chunk>| {
        let mut at = start;
        while at < end {
            let n = (end - at).min(PIECE_MAX);
            let mut buf = vec![0u8; usize::try_from(n).unwrap_or(0)];
            f.seek(SeekFrom::Start(at))?;
            f.read_exact(&mut buf)?;
            out.push((at, buf));
            at += n;
        }
        Ok::<(), std::io::Error>(())
    };
    if pos < LOG_LIMIT && pos < size {
        let end = size.min(LOG_LIMIT);
        read_range(pos, end, &mut out)?;
        pos = end;
    }
    if size > pos {
        let start = pos.max(size - PIECE_MAX);
        read_range(start, size, &mut out)?;
        pos = size;
    }
    Ok((out, pos))
}

/// Ships one attempt's output and readings to the database while it runs.
/// Dropping it (e.g. when its run is dropped) stops it.
pub(crate) struct Shipper {
    stop: CancellationToken,
    task: Option<tokio::task::JoinHandle<Vec<TimedReading>>>,
}

impl Drop for Shipper {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Shipper {
    /// Starts tailing `dir/stdout.log` and `dir/stderr.log` and watching
    /// `readings`, for the attempt's `n`th try.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        live: Live,
        run: RunId,
        attempt: AttemptId,
        n: u32,
        dir: &Path,
        mut readings: tokio::sync::watch::Receiver<Reading>,
        requested: Resources,
        interval: Duration,
    ) -> Self {
        let stop = CancellationToken::new();
        let files = [
            (Stream::Stdout, dir.join("stdout.log")),
            (Stream::Stderr, dir.join("stderr.log")),
        ];
        let task = tokio::spawn({
            let stop = stop.clone();
            async move {
                let mut state = ShipState {
                    // The next tick tries again; waiting here would miss
                    // readings meanwhile.
                    live: live.impatient(),
                    run,
                    attempt,
                    files,
                    offsets: [0, 0],
                    first: before_try(n),
                    seq: before_try(n),
                    readings: Vec::new(),
                    requested,
                };
                if n > 1
                    && let Err(e) = state.live.forget_tries_before(attempt, n).await
                {
                    // They only take room: a reader looks at the latest try.
                    tracing::warn!(error = %e, "deleting an earlier try's rows failed");
                }
                let mut tick = tokio::time::interval(interval);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut watching = true;
                loop {
                    let last = tokio::select! {
                        () = stop.cancelled() => true,
                        changed = readings.changed(), if watching => {
                            match changed {
                                Ok(()) => {
                                    let r = readings.borrow_and_update().clone();
                                    state.record(r).await;
                                }
                                Err(_) => watching = false,
                            }
                            continue;
                        }
                        _ = tick.tick() => false,
                    };
                    state.ship().await;
                    if last {
                        // The executor's final reading, if not seen yet.
                        let r = readings.borrow_and_update().clone();
                        state.record(r).await;
                        break;
                    }
                }
                state.readings
            }
        });
        Self {
            stop,
            task: Some(task),
        }
    }

    /// Ships whatever is left and returns every reading taken.
    pub(crate) async fn finish(mut self) -> Vec<TimedReading> {
        self.stop.cancel();
        let Some(task) = self.task.take() else {
            return Vec::new();
        };
        task.await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "log shipper failed");
            Vec::new()
        })
    }
}

struct ShipState {
    live: Live,
    run: RunId,
    attempt: AttemptId,
    files: [(Stream, PathBuf); 2],
    offsets: [u64; 2],
    /// The number before this try's first row.
    first: i32,
    seq: i32,
    readings: Vec<TimedReading>,
    requested: Resources,
}

impl ShipState {
    async fn record(&mut self, reading: Reading) {
        if reading == Reading::default()
            || self.readings.last().is_some_and(|r| r.reading == reading)
        {
            return;
        }
        let r = TimedReading {
            ts_ms: now_ms(),
            reading,
        };
        let nth = i32::try_from(self.readings.len() + 1).unwrap_or(i32::MAX);
        let seq = self.first.saturating_add(nth);
        if let Err(e) = self
            .live
            .insert_reading(self.run, self.attempt, seq, &r, &self.requested)
            .await
        {
            tracing::warn!(error = %e, "shipping a reading failed");
        }
        self.readings.push(r);
    }

    async fn ship(&mut self) {
        // Nothing is read that cannot be sent; it stays in the files.
        if self.live.client.reachable_for().is_zero() {
            return;
        }
        let mut pieces = Vec::new();
        let before = self.offsets;
        for (i, (stream, path)) in self.files.iter().enumerate() {
            let (path, from) = (path.clone(), self.offsets[i]);
            let read = tokio::task::spawn_blocking(move || read_new(&path, from)).await;
            let (chunks, next) = match read {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "reading a log failed");
                    continue;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "reading a log failed");
                    continue;
                }
            };
            self.offsets[i] = next;
            let ts_ms = now_ms();
            for (offset, bytes) in chunks {
                self.seq += 1;
                pieces.push(Piece {
                    seq: self.seq,
                    stream: *stream,
                    offset,
                    ts_ms,
                    bytes,
                });
            }
        }
        if let Err(e) = self
            .live
            .insert_pieces(self.run, self.attempt, &pieces)
            .await
        {
            tracing::warn!(error = %e, "shipping log pieces failed");
            // Read again and sent next time, under new numbers, since these
            // may have arrived after all. Rebuilding a log skips repeats.
            self.offsets = before;
            return;
        }
        for (i, (stream, _)) in self.files.iter().enumerate() {
            if self.offsets[i] > LOG_LIMIT
                && let Err(e) = self
                    .live
                    .trim(self.attempt, *stream, self.offsets[i] - LOG_TAIL)
                    .await
            {
                tracing::warn!(error = %e, "trimming log pieces failed");
            }
        }
    }
}

/// The marker joining a long log's head and tail.
pub fn left_out_line(bytes: u64) -> String {
    let tenths = bytes.saturating_mul(10) / (1 << 20);
    format!("[elrio: {}.{} MiB left out]\n", tenths / 10, tenths % 10)
}

/// A stream's saved form: whole up to [`LOG_LIMIT`], otherwise head, a
/// marker line and tail. Returns the bytes and how many were left out.
fn limited(path: &Path) -> std::io::Result<Option<(Vec<u8>, u64)>> {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let size = f.metadata()?.len();
    if size == 0 {
        return Ok(None);
    }
    if size <= LOG_LIMIT {
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        return Ok(Some((buf, 0)));
    }
    let left_out = size - LOG_LIMIT;
    let mut head = vec![0u8; usize::try_from(LOG_HEAD).unwrap_or(0)];
    f.read_exact(&mut head)?;
    let mut tail = vec![0u8; usize::try_from(LOG_TAIL).unwrap_or(0)];
    f.seek(SeekFrom::Start(size - LOG_TAIL))?;
    f.read_exact(&mut tail)?;
    Ok(Some((join_with_marker(head, &tail, left_out), left_out)))
}

fn join_with_marker(mut head: Vec<u8>, tail: &[u8], left_out: u64) -> Vec<u8> {
    if !head.ends_with(b"\n") {
        head.push(b'\n');
    }
    head.extend_from_slice(left_out_line(left_out).as_bytes());
    head.extend_from_slice(tail);
    head
}

/// Rebuilds a stream from its pieces, in offset order, with a marker line
/// wherever a gap in offsets shows output that never reached the database.
fn from_pieces(pieces: &[&Piece]) -> Option<(Vec<u8>, u64)> {
    if pieces.is_empty() {
        return None;
    }
    let mut sorted = pieces.to_vec();
    sorted.sort_by_key(|p| p.offset);
    let (mut out, mut at, mut left_out) = (Vec::new(), 0u64, 0u64);
    for p in sorted {
        if p.offset > at {
            let gap = p.offset - at;
            left_out += gap;
            out = join_with_marker(out, &[], gap);
        }
        let end = p.offset + p.bytes.len() as u64;
        if end <= at {
            continue;
        }
        let skip = usize::try_from(at.saturating_sub(p.offset)).unwrap_or(0);
        out.extend_from_slice(&p.bytes[skip..]);
        at = end;
    }
    Some((out, left_out))
}

/// Saves one file under `logs/`, or records the one already there.
async fn save(
    logs: &dyn LogStore,
    key: LogKey,
    bytes: Vec<u8>,
    left_out_bytes: u64,
) -> Result<SavedLog> {
    let (gz, bytes) = tokio::task::spawn_blocking(move || (cas::gz::compress(&bytes), bytes))
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;
    match logs.put_log(&key, gz.clone()).await? {
        PutLog::Created => Ok(SavedLog {
            key: key.path(),
            digest: Digest::of_blob(&bytes),
            bytes: bytes.len() as u64,
            stored_bytes: gz.len() as u64,
            left_out_bytes,
        }),
        // Written once: the first file wins, and is what gets recorded.
        PutLog::Exists => {
            let stored = logs.get_log(&key).await?;
            let plain = cas::gz::decompress(&stored)?;
            let left_out_bytes = if plain == bytes { left_out_bytes } else { 0 };
            Ok(SavedLog {
                key: key.path(),
                digest: Digest::of_blob(&plain),
                bytes: plain.len() as u64,
                stored_bytes: stored.len() as u64,
                left_out_bytes,
            })
        }
    }
}

fn readings_lines(readings: &[TimedReading]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in readings {
        if let Ok(line) = serde_json::to_vec(r) {
            out.extend(line);
            out.push(b'\n');
        }
    }
    out
}

/// Saves an attempt's logs from its scratch folder `dir`, and its readings.
/// `None` if the command never ran (no log files and no readings). `id` is
/// the try's own (`AttemptId::of_try`).
pub(crate) async fn save_from_files(
    logs: &dyn LogStore,
    run: RunId,
    step: &StepId,
    id: AttemptId,
    dir: &Path,
    readings: &[TimedReading],
) -> Result<Option<AttemptLogs>> {
    let key = |file| LogKey::new(run, step.clone(), id, file);
    let mut saved: BTreeMap<Stream, SavedLog> = BTreeMap::new();
    let mut any_file = false;
    for stream in Stream::ALL {
        let path = dir.join(format!("{stream}.log"));
        any_file |= path.exists();
        let read = tokio::task::spawn_blocking(move || limited(&path))
            .await
            .map_err(|e| EngineError::Join(e.to_string()))?
            .map_err(|source| EngineError::Io {
                path: dir.join(format!("{stream}.log")),
                source,
            })?;
        if let Some((bytes, left_out)) = read {
            let s = save(logs, key(LogFile::Stream(stream)), bytes, left_out).await?;
            saved.insert(stream, s);
        }
    }
    if !any_file && readings.is_empty() {
        return Ok(None);
    }
    let readings = match readings.is_empty() {
        true => None,
        false => Some(save(logs, key(LogFile::Readings), readings_lines(readings), 0).await?),
    };
    Ok(Some(AttemptLogs {
        stdout: saved.remove(&Stream::Stdout),
        stderr: saved.remove(&Stream::Stderr),
        readings,
        complete: true,
    }))
}

/// Saves an attempt's logs from its latest try's rows in the live tables,
/// marked incomplete: for a machine that was lost before it saved them. `None` if
/// the attempt has no rows.
pub(crate) async fn save_from_rows(
    live: &Live,
    logs: &dyn LogStore,
    run: RunId,
    step: &StepId,
    attempt: AttemptId,
) -> Result<Option<AttemptLogs>> {
    let mut pieces = live.pieces_since(attempt, 0).await?;
    let mut rows = live.readings_since(attempt, 0).await?;
    // One that only says that another machine started is not a measurement.
    rows.retain(|r| r.seq % TRY_ROWS != 0);
    let latest = pieces
        .iter()
        .map(|p| p.seq)
        .chain(rows.iter().map(|r| r.seq))
        .max()
        .map_or(1, try_of);
    pieces.retain(|p| try_of(p.seq) == latest);
    rows.retain(|r| try_of(r.seq) == latest);
    let readings: Vec<TimedReading> = rows
        .into_iter()
        .map(|r| TimedReading {
            ts_ms: r.ts_ms,
            reading: r.reading,
        })
        .collect();
    if pieces.is_empty() && readings.is_empty() {
        return Ok(None);
    }
    let key = |file| LogKey::new(run, step.clone(), attempt.of_try(latest), file);
    let mut saved: BTreeMap<Stream, SavedLog> = BTreeMap::new();
    for stream in Stream::ALL {
        let mine: Vec<&Piece> = pieces.iter().filter(|p| p.stream == stream).collect();
        if let Some((bytes, left_out)) = from_pieces(&mine) {
            let s = save(logs, key(LogFile::Stream(stream)), bytes, left_out).await?;
            saved.insert(stream, s);
        }
    }
    let readings = match readings.is_empty() {
        true => None,
        false => Some(save(logs, key(LogFile::Readings), readings_lines(&readings), 0).await?),
    };
    Ok(Some(AttemptLogs {
        stdout: saved.remove(&Stream::Stdout),
        stderr: saved.remove(&Stream::Stderr),
        readings,
        complete: false,
    }))
}

/// Reads a saved file and checks it against the fingerprint the history
/// recorded for it.
pub async fn read_saved(logs: &dyn LogStore, saved: &SavedLog) -> Result<Vec<u8>> {
    let key = LogKey::parse(&saved.key)
        .ok_or_else(|| EngineError::Database(format!("not a log key: {}", saved.key)))?;
    let stored = logs.get_log(&key).await?;
    let plain = cas::gz::decompress(&stored)?;
    let actual = Digest::of_blob(&plain);
    if actual != saved.digest {
        return Err(EngineError::LogMismatch {
            key: saved.key.clone(),
            expected: saved.digest,
            actual,
        });
    }
    Ok(plain)
}

/// Where, in a stream's saved form `saved`, a follower resumes that has
/// already printed the original stream up to offset `printed`. A long
/// stream's saved form is its head, a marker line and its tail; a lost
/// machine's (`complete == false`) was rebuilt from the very pieces the
/// follower saw, so nothing is left to print once it has a gap.
pub fn resume_at(saved: &[u8], meta: &SavedLog, complete: bool, printed: u64) -> usize {
    let len = saved.len();
    let clamp = |v: u64| usize::try_from(v).unwrap_or(usize::MAX).min(len);
    if meta.left_out_bytes == 0 {
        return clamp(printed);
    }
    if !complete {
        return len;
    }
    let head = clamp(LOG_HEAD);
    // A newline is added when the head ends mid-line.
    let marker_start = match saved.get(head) {
        Some(b'\n') if saved[head + 1..].starts_with(b"[elrio: ") => head + 1,
        _ => head,
    };
    let tail_saved = marker_start + left_out_line(meta.left_out_bytes).len();
    let tail_original = LOG_LIMIT + meta.left_out_bytes - LOG_TAIL;
    if printed <= LOG_HEAD {
        clamp(printed)
    } else if printed < tail_original {
        marker_start.min(len)
    } else {
        (tail_saved + clamp(printed - tail_original)).min(len)
    }
}

/// Parses a saved readings file.
pub fn parse_readings(bytes: &[u8]) -> Vec<TimedReading> {
    bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn piece(offset: u64, bytes: &[u8]) -> Piece {
        Piece {
            seq: 0,
            stream: Stream::Stderr,
            offset,
            ts_ms: 0,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn pieces_rebuild_with_a_marker_for_each_gap() {
        let a = piece(0, b"one\n");
        let b = piece(4, b"two\n");
        let c = piece(4 + 4 + (3 << 20), b"last\n");
        let (bytes, left_out) = from_pieces(&[&c, &a, &b]).unwrap();
        assert_eq!(left_out, 3 << 20);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "one\ntwo\n[elrio: 3.0 MiB left out]\nlast\n"
        );
    }

    #[test]
    fn the_marker_names_the_size_in_mib() {
        assert_eq!(left_out_line(36 << 20), "[elrio: 36.0 MiB left out]\n");
        assert_eq!(
            left_out_line((36 << 20) + (1 << 19)),
            "[elrio: 36.5 MiB left out]\n"
        );
    }

    #[test]
    fn a_follower_resumes_after_what_it_printed() {
        let meta = |left_out_bytes| SavedLog {
            key: String::new(),
            digest: Digest::of_blob(b""),
            bytes: 0,
            stored_bytes: 0,
            left_out_bytes,
        };
        assert_eq!(resume_at(b"hello\nworld\n", &meta(0), true, 6), 6);
        assert_eq!(resume_at(b"hello\n", &meta(0), true, 99), 6);
        // A long log: head (ending mid-line), newline, marker, tail.
        let left_out = 3 << 20;
        let head = vec![b'x'; usize::try_from(LOG_HEAD).unwrap()];
        let tail = vec![b'y'; usize::try_from(LOG_TAIL).unwrap()];
        let saved = join_with_marker(head, &tail, left_out);
        let marker_start = usize::try_from(LOG_HEAD).unwrap() + 1;
        let tail_saved = marker_start + left_out_line(left_out).len();
        assert_eq!(resume_at(&saved, &meta(left_out), true, 10), 10);
        assert_eq!(
            resume_at(&saved, &meta(left_out), true, LOG_HEAD + 5),
            marker_start
        );
        let tail_original = LOG_LIMIT + left_out - LOG_TAIL;
        assert_eq!(
            resume_at(&saved, &meta(left_out), true, tail_original + 7),
            tail_saved + 7
        );
        assert_eq!(resume_at(&saved, &meta(left_out), false, 10), saved.len());
    }

    #[test]
    fn past_the_limit_only_the_newest_bytes_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stderr.log");
        std::fs::write(
            &path,
            vec![b'x'; usize::try_from(LOG_LIMIT + (1 << 20)).unwrap()],
        )
        .unwrap();
        let (pieces, next) = read_new(&path, LOG_LIMIT - 10).unwrap();
        assert_eq!(next, LOG_LIMIT + (1 << 20));
        assert_eq!(pieces[0], (LOG_LIMIT - 10, vec![b'x'; 10]));
        let (last_at, last) = pieces.last().unwrap();
        assert_eq!(*last_at + last.len() as u64, next);
        assert_eq!(last.len() as u64, PIECE_MAX);
    }
}
