//! Validated identifiers and relative paths.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {what} {value:?}: {reason}")]
pub struct InvalidName {
    pub what: &'static str,
    pub value: String,
    pub reason: &'static str,
}

/// An identifier for steps, inputs, outputs and params:
/// `[A-Za-z_][A-Za-z0-9_]*`, at most 64 characters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

impl Name {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Name {
    type Error = InvalidName;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let err = |reason| InvalidName {
            what: "name",
            value: value.clone(),
            reason,
        };
        let mut chars = value.chars();
        match chars.next() {
            None => return Err(err("must not be empty")),
            Some(c) if !(c.is_ascii_alphabetic() || c == '_') => {
                return Err(err("must start with a letter or underscore"));
            }
            _ => {}
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(err(
                "may contain only ASCII letters, digits and underscores",
            ));
        }
        if value.len() > 64 {
            return Err(err("must be at most 64 characters"));
        }
        Ok(Self(value))
    }
}

impl FromStr for Name {
    type Err = InvalidName;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.to_owned().try_into()
    }
}

impl From<Name> for String {
    fn from(n: Name) -> Self {
        n.0
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

crate::string_schema!(
    Name,
    "Name",
    "^[A-Za-z_][A-Za-z0-9_]{0,63}$",
    "Identifier for a step, input, output or param."
);

/// A normalised relative path inside a task's working directory: `/`-separated,
/// no leading `/`, no `.`/`..`/empty components, no backslashes or NULs.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelPath(String);

impl RelPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RelPath {
    type Error = InvalidName;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let err = |reason| InvalidName {
            what: "relative path",
            value: value.clone(),
            reason,
        };
        if value.is_empty() {
            return Err(err("must not be empty"));
        }
        if value.len() > 1024 {
            return Err(err("must be at most 1024 bytes"));
        }
        if value.starts_with('/') {
            return Err(err("must be relative"));
        }
        if value.contains('\\') || value.contains('\0') {
            return Err(err("must not contain backslashes or NUL"));
        }
        if value
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return Err(err("must not contain empty, '.' or '..' components"));
        }
        Ok(Self(value))
    }
}

impl FromStr for RelPath {
    type Err = InvalidName;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.to_owned().try_into()
    }
}

/// Every valid name is a valid single-component relative path.
impl From<Name> for RelPath {
    fn from(n: Name) -> Self {
        Self(n.0)
    }
}

impl From<RelPath> for String {
    fn from(p: RelPath) -> Self {
        p.0
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

crate::string_schema!(
    RelPath,
    "RelPath",
    "^(?!/)(?!.*(^|/)\\.{1,2}(/|$))(?!.*//)[^\\\\\\x00]+$",
    "Relative path inside the task working directory."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "_x", "step_1", "B2"] {
            assert!(ok.parse::<Name>().is_ok(), "{ok}");
        }
        for bad in ["", "1a", "a-b", "a.b", "é", &"a".repeat(65)] {
            assert!(bad.parse::<Name>().is_err(), "{bad}");
        }
    }

    #[test]
    fn rel_paths() {
        for ok in ["a", "a/b.txt", "reads.fq.gz", ".hidden"] {
            assert!(ok.parse::<RelPath>().is_ok(), "{ok}");
        }
        for bad in ["", "/abs", "a//b", "a/./b", "../x", "a/..", "a\\b", "a/"] {
            assert!(bad.parse::<RelPath>().is_err(), "{bad}");
        }
    }
}

macro_rules! validated_string {
    ($(#[$doc:meta])* $ty:ident, $what:literal, $check:expr, $pattern:literal) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $ty(String);

        impl $ty {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $ty {
            type Error = InvalidName;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                let check: fn(&str) -> Result<(), &'static str> = $check;
                match check(&value) {
                    Ok(()) => Ok(Self(value)),
                    Err(reason) => Err(InvalidName { what: $what, value, reason }),
                }
            }
        }

        impl FromStr for $ty {
            type Err = InvalidName;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.to_owned().try_into()
            }
        }

        impl From<$ty> for String {
            fn from(v: $ty) -> Self {
                v.0
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.pad(&self.0)
            }
        }

        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:?}", self.0)
            }
        }

        crate::string_schema!($ty, stringify!($ty), $pattern, $what);
    };
}

/// A key: one value, or several joined by commas, such as `T1,L001` for
/// a task run once per sample and lane.
fn check_key(s: &str) -> Result<(), &'static str> {
    if s.len() > 255 {
        return Err("must be at most 255 characters");
    }
    s.split(',').try_for_each(check_key_part)
}

/// One value of a key column.
fn check_key_part(s: &str) -> Result<(), &'static str> {
    if s.is_empty() || s.len() > 64 {
        return Err("must be 1 to 64 characters");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err("may contain only ASCII letters, digits, '_', '.' and '-'");
    }
    if s.starts_with('.') {
        return Err("must not start with '.'");
    }
    Ok(())
}

validated_string!(
    /// A fan-out key: one value of a table's key column, e.g. a sample name,
    /// or several values joined by commas, e.g. `T1,L001`.
    Key,
    "key",
    check_key,
    "^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}(,[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63})*$"
);

impl Key {
    pub fn from_name(n: &Name) -> Self {
        Self(n.0.clone())
    }

    /// One value, which may not contain a comma.
    pub fn part(s: &str) -> Result<Self, &'static str> {
        check_key_part(s)?;
        Ok(Self(s.to_owned()))
    }

    /// Values joined by commas.
    pub fn join<'a>(parts: impl IntoIterator<Item = &'a Key>) -> Result<Self, &'static str> {
        let joined: Vec<&str> = parts.into_iter().map(|k| k.0.as_str()).collect();
        let s = joined.join(",");
        check_key(&s)?;
        Ok(Self(s))
    }
}

fn check_step_id(s: &str) -> Result<(), &'static str> {
    let (base, key) = match s.split_once('[') {
        None => (s, None),
        Some((b, rest)) => (
            b,
            Some(
                rest.strip_suffix(']')
                    .ok_or("an instance key must end with ']'")?,
            ),
        ),
    };
    base.parse::<Name>()
        .map_err(|_| "step name must be an identifier")?;
    if let Some(k) = key {
        check_key(k)?;
    }
    Ok(())
}

validated_string!(
    /// A step in a resolved plan: a spec step name, or `name[key]` for one
    /// instance of a `for_each` step.
    StepId,
    "step id",
    check_step_id,
    "^[A-Za-z_][A-Za-z0-9_]{0,63}(\\[[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}(,[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63})*\\])?$"
);

impl StepId {
    pub fn new(base: &Name, key: Option<&Key>) -> Self {
        match key {
            None => Self(base.0.clone()),
            Some(k) => Self(format!("{}[{}]", base.0, k.0)),
        }
    }

    /// The spec step this was expanded from.
    pub fn base(&self) -> &str {
        self.0.split_once('[').map_or(&self.0, |(b, _)| b)
    }

    /// The instance key, for an expanded `for_each` step.
    pub fn key(&self) -> Option<&str> {
        self.0.split_once('[').map(|(_, k)| k.trim_end_matches(']'))
    }
}

impl From<Name> for StepId {
    fn from(n: Name) -> Self {
        Self(n.0)
    }
}

fn check_source_id(s: &str) -> Result<(), &'static str> {
    if s.is_empty() || s.len() > 256 {
        return Err("must be 1 to 256 characters");
    }
    let mut parts = s.split('/');
    let first = parts.next().unwrap_or_default();
    first
        .parse::<Name>()
        .map_err(|_| "must start with an identifier")?;
    for p in parts {
        check_key_part(p)?;
    }
    Ok(())
}

validated_string!(
    /// A pinned source file: a spec input name,
    /// `<table>/<key>/<column>/<index>` for a file named in a table, or
    /// `tables/<table>` for a table that a step takes whole.
    SourceId,
    "source id",
    check_source_id,
    "^[A-Za-z_][A-Za-z0-9_]*(/[A-Za-z0-9_-][A-Za-z0-9_.-]*)*$"
);

impl From<Name> for SourceId {
    fn from(n: Name) -> Self {
        Self(n.0)
    }
}

impl SourceId {
    /// A whole table. Two parts, so it is neither an input nor a file named
    /// in a table called `tables`.
    pub fn table(table: &Name) -> Self {
        Self(format!("tables/{}", table.0))
    }

    pub fn table_file(table: &Name, key: &Key, column: &Name, index: usize) -> Self {
        Self(format!("{}/{}/{}/{index}", table.0, key.0, column.0))
    }
}

#[cfg(test)]
mod id_tests {
    use super::*;

    #[test]
    fn step_ids() {
        let s: StepId = "fastp[WT_REP1]".parse().unwrap();
        assert_eq!((s.base(), s.key()), ("fastp", Some("WT_REP1")));
        let s: StepId = "index".parse().unwrap();
        assert_eq!((s.base(), s.key()), ("index", None));
        let s: StepId = "align[T1,L001]".parse().unwrap();
        assert_eq!((s.base(), s.key()), ("align", Some("T1,L001")));
        for bad in [
            "fastp[",
            "fastp[]",
            "fastp[a b]",
            "1x",
            "a[b]c",
            "a[.x]",
            "a[b,]",
            "a[,b]",
        ] {
            assert!(bad.parse::<StepId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_and_sources() {
        assert!("WT_REP1".parse::<Key>().is_ok());
        assert!("sample.1-a".parse::<Key>().is_ok());
        assert!("a b".parse::<Key>().is_err());
        assert!("T1,L001".parse::<Key>().is_ok());
        assert!(Key::part("T1,L001").is_err());
        assert!("samples/T1,L1/x".parse::<SourceId>().is_err());
        assert!("samples/WT_REP1/fastq_1/0".parse::<SourceId>().is_ok());
        assert!("reads".parse::<SourceId>().is_ok());
        assert!("samples//x".parse::<SourceId>().is_err());
    }
}
