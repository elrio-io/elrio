//! Projects, pipeline codes and run numbers (ARCHITECTURE.md §18). Never
//! hashed: a run's number and project say what it is called and where it
//! is filed, not what it computed.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::RunId;
use crate::names::InvalidName;
use crate::reuse::Actor;

/// A short code: 2 to 10 characters, a capital letter then capitals or
/// digits. Read in any case and kept in capitals.
macro_rules! short_code {
    ($ty:ident, $what:literal, $doc:literal, $example:literal) => {
        #[doc = $doc]
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $ty(String);

        impl $ty {
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// This code with a number on the end, kept within 10 characters.
            pub fn with_suffix(&self, n: u32) -> Self {
                let s = n.to_string();
                let keep = self.0.len().min(10usize.saturating_sub(s.len()).max(1));
                Self(format!("{}{s}", &self.0[..keep]))
            }

            /// A code from `name`'s letters and digits, capitalised, at most
            /// `max`, with `P` in front when it would not start with a letter.
            fn from_name(name: &str, max: usize) -> Self {
                let mut k: String = name
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|c| c.to_ascii_uppercase())
                    .take(max)
                    .collect();
                if !k.starts_with(|c: char| c.is_ascii_uppercase()) {
                    k.insert(0, 'P');
                    k.truncate(10);
                }
                while k.len() < 2 {
                    k.push('P');
                }
                Self(k)
            }
        }

        impl TryFrom<String> for $ty {
            type Error = InvalidName;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                let value = value.to_ascii_uppercase();
                let err = |reason| InvalidName {
                    what: $what,
                    value: value.clone(),
                    reason,
                };
                if !(2..=10).contains(&value.len()) {
                    return Err(err("must be 2 to 10 characters"));
                }
                if !value.starts_with(|c: char| c.is_ascii_uppercase()) {
                    return Err(err("must start with a capital letter"));
                }
                if !value
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                {
                    return Err(err("may contain only capital letters and digits"));
                }
                Ok(Self(value))
            }
        }

        impl FromStr for $ty {
            type Err = InvalidName;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.to_owned().try_into()
            }
        }

        impl From<$ty> for String {
            fn from(k: $ty) -> Self {
                k.0
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:?}", self.0)
            }
        }

        crate::string_schema!($ty, stringify!($ty), "^[A-Z][A-Z0-9]{1,9}$", $example);
    };
}

short_code!(
    ProjectKey,
    "project key",
    "A project's short key, such as `ATLAS`. It never changes.",
    "A project's key, such as ATLAS."
);

short_code!(
    PipelineCode,
    "pipeline code",
    "A pipeline's short code, such as `RNASEQ`, chosen when it joins the catalogue. It never changes, and numbers its runs.",
    "A pipeline's code, such as RNASEQ."
);

impl ProjectKey {
    /// A key suggested from a project's name: its letters and digits,
    /// capitalised, at most 8 (`Tumour atlas` -> `TUMOURAT`).
    pub fn suggest(name: &str) -> Self {
        Self::from_name(name, 8)
    }
}

impl PipelineCode {
    /// A code suggested from a pipeline's name: its letters and digits,
    /// capitalised, at most 10 (`rnaseq` -> `RNASEQ`).
    pub fn suggest(name: &str) -> Self {
        Self::from_name(name, 10)
    }
}

/// What a run ran, which decides how it is counted (ARCHITECTURE.md §18).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// A version from the catalogue: `RNASEQ-14`.
    Run,
    /// Files that are not a catalogue version, such as a folder being
    /// developed: `RNASEQ-DRAFT-7`.
    Draft,
    /// A pipeline's own test: `RNASEQ-TEST-12`. Not made yet.
    Test,
}

impl RunKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Draft => "draft",
            Self::Test => "test",
        }
    }

    /// The word in a run number, if the kind has one.
    fn infix(self) -> Option<&'static str> {
        match self {
            Self::Run => None,
            Self::Draft => Some("DRAFT"),
            Self::Test => Some("TEST"),
        }
    }
}

impl FromStr for RunKind {
    type Err = InvalidName;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "run" => Ok(Self::Run),
            "draft" => Ok(Self::Draft),
            "test" => Ok(Self::Test),
            _ => Err(InvalidName {
                what: "kind of run",
                value: s.to_owned(),
                reason: "must be run, draft or test",
            }),
        }
    }
}

/// A run's number from its pipeline, written `RNASEQ-14`, `RNASEQ-DRAFT-7`
/// or `RNASEQ-TEST-12`, and read in any case.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunNumber {
    pub pipeline: PipelineCode,
    pub kind: RunKind,
    pub number: u64,
}

impl TryFrom<String> for RunNumber {
    type Error = InvalidName;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let err = |reason| InvalidName {
            what: "run number",
            value: value.clone(),
            reason,
        };
        let parts: Vec<&str> = value.split('-').collect();
        let (code, kind, n) = match parts.as_slice() {
            [code, n] => (*code, RunKind::Run, *n),
            [code, infix, n] => {
                let kind = match infix.to_ascii_uppercase().as_str() {
                    "DRAFT" => RunKind::Draft,
                    "TEST" => RunKind::Test,
                    _ => return Err(err("may only have DRAFT or TEST between code and number")),
                };
                (*code, kind, *n)
            }
            _ => {
                return Err(err(
                    "must be a pipeline code, a dash and a number, as RNASEQ-14 or RNASEQ-DRAFT-7",
                ));
            }
        };
        let pipeline = code
            .parse()
            .map_err(|_| err("has an invalid pipeline code"))?;
        // One spelling per run: `RNASEQ-03` is refused.
        let number = Some(n)
            .filter(|n| !n.starts_with('0'))
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or_else(|| err("must end in a number from 1"))?;
        Ok(Self {
            pipeline,
            kind,
            number,
        })
    }
}

impl FromStr for RunNumber {
    type Err = InvalidName;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.to_owned().try_into()
    }
}

impl From<RunNumber> for String {
    fn from(n: RunNumber) -> Self {
        n.to_string()
    }
}

impl fmt::Display for RunNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind.infix() {
            Some(infix) => write!(f, "{}-{infix}-{}", self.pipeline, self.number),
            None => write!(f, "{}-{}", self.pipeline, self.number),
        }
    }
}

impl fmt::Debug for RunNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_string())
    }
}

crate::string_schema!(
    RunNumber,
    "RunNumber",
    "^[A-Z][A-Z0-9]{1,9}-((DRAFT|TEST)-)?[1-9][0-9]*$",
    "A run's number from its pipeline, such as RNASEQ-14 or RNASEQ-DRAFT-7."
);

/// How a person or program names a run: its number or its run ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunRef {
    Id(RunId),
    Number(RunNumber),
}

impl FromStr for RunRef {
    type Err = InvalidName;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Ok(id) = s.parse() {
            return Ok(Self::Id(id));
        }
        s.parse().map(Self::Number).map_err(|_| InvalidName {
            what: "run",
            value: s.to_owned(),
            reason: "must be a run number, as RNASEQ-14, or a run ID",
        })
    }
}

impl fmt::Display for RunRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            Self::Number(n) => write!(f, "{n}"),
        }
    }
}

/// Who may use what an admin connected to elrio (ARCHITECTURE.md §18).
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reach {
    /// Every project, and runs in none.
    Everyone,
    Project {
        key: ProjectKey,
    },
}

impl Reach {
    /// Whether a run that goes in `project`, or in none, is included.
    pub fn includes(&self, project: Option<&ProjectKey>) -> bool {
        match self {
            Self::Everyone => true,
            Self::Project { key } => project == Some(key),
        }
    }
}

/// One entry in the projects' history (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProjectEvent {
    Created {
        key: ProjectKey,
        name: String,
        /// Who made it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    Renamed {
        key: ProjectKey,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    /// An account may now see the project's runs (ARCHITECTURE.md §18).
    MemberAdded {
        key: ProjectKey,
        account: crate::account::AccountNumber,
        by: Actor,
    },
    /// It may no longer, unless it is an admin.
    MemberRemoved {
        key: ProjectKey,
        account: crate::account::AccountNumber,
        by: Actor,
    },
    /// Only the project's members may now browse this S3 folder or launch
    /// on its files: `s3://<bucket>/<folder>/`.
    FolderAdded {
        key: ProjectKey,
        folder: String,
        by: Actor,
    },
    /// It is no longer the project's.
    FolderRemoved {
        key: ProjectKey,
        folder: String,
        by: Actor,
    },
    /// Runs that go in `to` may now use this place in one of the team's own
    /// buckets: `s3://<bucket>/` or `s3://<bucket>/<folder>/`.
    BucketConnected { place: String, to: Reach, by: Actor },
    /// They no longer may, unless another connection still lets them.
    BucketDisconnected { place: String, to: Reach, by: Actor },
    /// The project's runs are cleaned up this many days after they succeed,
    /// or not by themselves when `after_days` is absent (ARCHITECTURE.md
    /// §16.9).
    CleanupSet {
        key: ProjectKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_days: Option<u32>,
        by: Actor,
    },
}

/// An analysis's number: unique in the install, given in order from 1 and
/// never reused (ARCHITECTURE.md §18). Shown as `12`, and on the pages at
/// `/analyses/12`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "u64", into = "u64")]
pub struct AnalysisNumber(u64);

impl AnalysisNumber {
    /// `None` for 0.
    pub fn new(n: u64) -> Option<Self> {
        (n >= 1).then_some(Self(n))
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for AnalysisNumber {
    type Error = String;
    fn try_from(n: u64) -> Result<Self, Self::Error> {
        Self::new(n).ok_or_else(|| "an analysis number starts at 1".to_owned())
    }
}

impl From<AnalysisNumber> for u64 {
    fn from(n: AnalysisNumber) -> u64 {
        n.0
    }
}

impl std::fmt::Display for AnalysisNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for AnalysisNumber {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || format!("{s} is not an analysis number, such as 12");
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with('0') {
            return Err(bad());
        }
        s.parse::<u64>().ok().and_then(Self::new).ok_or_else(bad)
    }
}

/// One entry in the analyses' history (ARCHITECTURE.md §18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnalysisEvent {
    Created {
        number: AnalysisNumber,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectKey>,
        /// Who made it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    Renamed {
        number: AnalysisNumber,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
    /// Filed in a project, or in none when `project` is absent; its runs
    /// move with it.
    Filed {
        number: AnalysisNumber,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<Actor>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_keys_are_short_capitals_and_digits() {
        for ok in ["RUN", "ATLAS", "A1", "ABCDEFGHIJ"] {
            assert!(ok.parse::<ProjectKey>().is_ok(), "{ok}");
        }
        for bad in ["A", "1AB", "AT-LAS", "ABCDEFGHIJK", ""] {
            assert!(bad.parse::<ProjectKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_key_is_suggested_from_a_name() {
        assert_eq!(ProjectKey::suggest("Tumour atlas").as_str(), "TUMOURAT");
        assert_eq!(ProjectKey::suggest("2026 batch").as_str(), "P2026BATC");
        assert_eq!(ProjectKey::suggest("x").as_str(), "XP");
        assert_eq!(
            ProjectKey::suggest("Atlas").with_suffix(2).as_str(),
            "ATLAS2"
        );
        assert_eq!(
            ProjectKey::suggest("Tumour atlas").with_suffix(12).as_str(),
            "TUMOURAT12"
        );
    }

    #[test]
    fn a_code_is_suggested_from_a_pipelines_name() {
        assert_eq!(PipelineCode::suggest("rnaseq").as_str(), "RNASEQ");
        assert_eq!(
            PipelineCode::suggest("nf-core_rnaseq").as_str(),
            "NFCORERNAS"
        );
        assert_eq!(PipelineCode::suggest("16s").as_str(), "P16S");
    }

    #[test]
    fn run_numbers_are_a_code_a_kind_and_a_number() {
        let n: RunNumber = "RNASEQ-14".parse().unwrap();
        assert_eq!(
            (n.pipeline.as_str(), n.kind, n.number),
            ("RNASEQ", RunKind::Run, 14)
        );
        assert_eq!(n.to_string(), "RNASEQ-14");
        assert_eq!(serde_json::to_value(&n).unwrap(), "RNASEQ-14");
        let d: RunNumber = "RNASEQ-DRAFT-7".parse().unwrap();
        assert_eq!((d.kind, d.number), (RunKind::Draft, 7));
        assert_eq!(d.to_string(), "RNASEQ-DRAFT-7");
        let t: RunNumber = "RNASEQ-TEST-12".parse().unwrap();
        assert_eq!(t.kind, RunKind::Test);
        for bad in [
            "RNASEQ",
            "RNASEQ-0",
            "RNASEQ-03",
            "RNASEQ-x",
            "-3",
            "RNASEQ-OTHER-1",
            "A-B-C-1",
        ] {
            assert!(bad.parse::<RunNumber>().is_err(), "{bad}");
        }
    }

    #[test]
    fn keys_and_run_numbers_are_read_in_any_case_and_kept_in_capitals() {
        let k: ProjectKey = "atlas".parse().unwrap();
        assert_eq!(k.as_str(), "ATLAS");
        let n: RunNumber = "Rnaseq-draft-3".parse().unwrap();
        assert_eq!(n.to_string(), "RNASEQ-DRAFT-3");
        assert_eq!(
            serde_json::from_value::<RunNumber>(serde_json::json!("rnaseq-draft-3")).unwrap(),
            n
        );
        assert_eq!(
            "rnaseq-draft-3".parse::<RunRef>().unwrap(),
            RunRef::Number(n)
        );
    }

    #[test]
    fn a_run_is_named_by_its_number_or_its_id() {
        let id = RunId::new();
        assert_eq!(id.to_string().parse::<RunRef>().unwrap(), RunRef::Id(id));
        assert!(matches!(
            "RNASEQ-12".parse::<RunRef>().unwrap(),
            RunRef::Number(_)
        ));
        assert!("nonsense".parse::<RunRef>().is_err());
    }

    #[test]
    fn analysis_numbers_start_at_one_and_have_no_leading_zero() {
        assert_eq!("12".parse::<AnalysisNumber>().unwrap().get(), 12);
        for bad in ["0", "012", "-1", "a", "", "1.5"] {
            assert!(bad.parse::<AnalysisNumber>().is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<AnalysisNumber>("0").is_err());
        assert_eq!(
            serde_json::to_string(&AnalysisNumber::new(3).unwrap()).unwrap(),
            "3"
        );
    }
}
