//! Saved logs and readings (ARCHITECTURE.md §5.2). Never hashed: logs are
//! not outputs and are outside every task's identity.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Digest;
use crate::StepId;
use crate::ids::{AttemptId, RunId};

/// One of an attempt's two output streams.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    pub const ALL: [Stream; 2] = [Stream::Stdout, Stream::Stderr];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Stream {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "stdout" => Ok(Self::Stdout),
            "stderr" => Ok(Self::Stderr),
            _ => Err(format!("unknown stream {s:?}")),
        }
    }
}

/// Which saved file of an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogFile {
    Stream(Stream),
    Readings,
}

impl LogFile {
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Stream(Stream::Stdout) => "stdout.log.gz",
            Self::Stream(Stream::Stderr) => "stderr.log.gz",
            Self::Readings => "readings.jsonl.gz",
        }
    }

    /// The media type of the uncompressed content.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Stream(_) => "text/plain; charset=utf-8",
            Self::Readings => "application/x-ndjson",
        }
    }

    fn from_file_name(name: &str) -> Option<Self> {
        match name {
            "stdout.log.gz" => Some(Self::Stream(Stream::Stdout)),
            "stderr.log.gz" => Some(Self::Stream(Stream::Stderr)),
            "readings.jsonl.gz" => Some(Self::Readings),
            _ => None,
        }
    }
}

/// Where a saved file lives: `logs/<run>/<step>/<attempt>/<file>`, with a
/// step `base[key]` written as `base.key`. A base never contains `.` and a
/// key never starts with one, so the mapping is reversible.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LogKey {
    pub run: RunId,
    pub step: StepId,
    pub attempt: AttemptId,
    pub file: LogFile,
}

impl LogKey {
    pub fn new(run: RunId, step: StepId, attempt: AttemptId, file: LogFile) -> Self {
        Self {
            run,
            step,
            attempt,
            file,
        }
    }

    /// The step as one path segment.
    pub fn step_segment(step: &StepId) -> String {
        match step.key() {
            Some(key) => format!("{}.{key}", step.base()),
            None => step.base().to_owned(),
        }
    }

    /// The path relative to the store root.
    pub fn path(&self) -> String {
        format!(
            "logs/{}/{}/{}/{}",
            self.run,
            Self::step_segment(&self.step),
            self.attempt,
            self.file.file_name()
        )
    }

    /// Parses a path made by [`LogKey::path`].
    pub fn parse(path: &str) -> Option<Self> {
        let mut parts = path.split('/');
        if parts.next()? != "logs" {
            return None;
        }
        let run = parts.next()?.parse().ok()?;
        let segment = parts.next()?;
        let step = match segment.split_once('.') {
            Some((base, key)) => format!("{base}[{key}]"),
            None => segment.to_owned(),
        }
        .parse()
        .ok()?;
        let attempt = parts.next()?.parse().ok()?;
        let file = LogFile::from_file_name(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self::new(run, step, attempt, file))
    }
}

impl fmt::Display for LogKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path())
    }
}

/// A saved log or readings file, as recorded in the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedLog {
    /// Path relative to the store root, e.g. `logs/<run>/count/<attempt>/stderr.log.gz`.
    pub key: String,
    /// blake3 of the uncompressed bytes, as saved.
    pub digest: Digest,
    /// Uncompressed size.
    pub bytes: u64,
    /// Compressed size, as stored.
    pub stored_bytes: u64,
    /// Bytes of the stream left out to keep it under the size limit.
    pub left_out_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn key(step: &str) -> LogKey {
        LogKey::new(
            RunId::new(),
            step.parse().unwrap(),
            AttemptId::new(),
            LogFile::Stream(Stream::Stderr),
        )
    }

    #[test]
    fn a_fanned_out_step_is_written_with_a_dot() {
        let k = key("star[WT_REP1]");
        let path = k.path();
        assert!(path.contains("/star.WT_REP1/"), "{path}");
        assert!(path.ends_with("/stderr.log.gz"), "{path}");
        assert_eq!(LogKey::parse(&path), Some(k));
    }

    #[test]
    fn other_paths_are_not_log_keys() {
        assert_eq!(LogKey::parse("cas/ab/cd/abcd"), None);
        let path = key("count").path();
        assert_eq!(LogKey::parse(&format!("{path}/extra")), None);
        assert_eq!(LogKey::parse(&path.replace("stderr.log.gz", "x.gz")), None);
    }

    proptest! {
        #[test]
        fn every_valid_step_name_maps_back_from_its_path(
            step in "[A-Za-z_][A-Za-z0-9_]{0,63}(\\[[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}\\])?"
        ) {
            let k = key(&step);
            prop_assert_eq!(LogKey::parse(&k.path()), Some(k));
        }
    }
}
