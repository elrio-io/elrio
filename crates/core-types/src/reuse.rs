//! Reuse plans (ARCHITECTURE.md §16.5): which steps a new run takes from a
//! named earlier run instead of running them, and who chose that. Recorded
//! in `RunStarted`; never hashed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::StepId;
use crate::ids::RunId;

/// A run's choice to reuse results from one earlier run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReusePlan {
    /// The run whose finished steps may be reused.
    pub from_run: RunId,
    /// Made with `--resume`: the source run must not have succeeded.
    pub resume: bool,
    pub select: Selection,
    pub proposed_by: Actor,
    /// Who approved it. A plan proposed by an agent does not start without
    /// a person here.
    pub approved_by: Option<Actor>,
}

/// Which eligible steps are reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "steps", rename_all = "snake_case")]
pub enum Selection {
    /// Every eligible step.
    All,
    /// Every eligible step except these (`--rerun`).
    Rerun(Vec<StepSelector>),
    /// Only these, when eligible (`--reuse-only`).
    Only(Vec<StepSelector>),
}

impl Selection {
    /// Whether this selection lets `step` be reused, if it is eligible.
    pub fn allows(&self, step: &StepId) -> bool {
        match self {
            Self::All => true,
            Self::Rerun(s) => !s.iter().any(|s| s.matches(step)),
            Self::Only(s) => s.iter().any(|s| s.matches(step)),
        }
    }

    pub fn selectors(&self) -> &[StepSelector] {
        match self {
            Self::All => &[],
            Self::Rerun(s) | Self::Only(s) => s,
        }
    }
}

/// A step name, which covers every sample of it, or one step instance, as
/// `salmon_quant` or `salmon_quant[S7]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct StepSelector(pub String);

impl StepSelector {
    pub fn matches(&self, step: &StepId) -> bool {
        step.as_str() == self.0 || step.base() == self.0
    }
}

impl std::fmt::Display for StepSelector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Who proposed, started or approved something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Actor {
    /// A person. Without logins, the one at the terminal or the interface.
    Operator,
    /// An agent, by name. On a server with logins, it used the key of the
    /// account it acts for (ARCHITECTURE.md §19); absent otherwise, and in
    /// earlier history.
    Agent {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        for_account: Option<crate::account::AccountNumber>,
    },
    /// Whoever answered a prompt that an agent's app showed, by the app's
    /// name. elrio cannot know that a person answered it (ARCHITECTURE.md
    /// §15.1).
    Prompt { app: String },
    /// Whoever pressed Start on the launch form. Before logins, elrio
    /// cannot say who (ARCHITECTURE.md §15).
    WebPage,
    /// An account logged in to a server with logins, such as a person, by its number only
    /// (ARCHITECTURE.md §19).
    Account {
        account: crate::account::AccountNumber,
    },
}

impl Actor {
    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent { .. })
    }

    /// An agent acting for no account, as on a laptop.
    pub fn agent(name: impl Into<String>) -> Self {
        Self::Agent {
            name: name.into(),
            for_account: None,
        }
    }
}

impl std::fmt::Display for Actor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Operator => f.write_str("the operator"),
            Self::Agent {
                name,
                for_account: None,
            } => write!(f, "agent {name}"),
            Self::Agent {
                name,
                for_account: Some(a),
            } => write!(f, "agent {name}, acting for account {a}"),
            Self::Prompt { app } => write!(f, "a prompt in {app}"),
            Self::WebPage => f.write_str("someone on the web page"),
            Self::Account { account } => write!(f, "account {account}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_matches_a_step_or_every_sample_of_it() {
        let one: StepId = "quant[S7]".parse().unwrap();
        let other: StepId = "quant[S8]".parse().unwrap();
        let name = StepSelector("quant".into());
        let sample = StepSelector("quant[S7]".into());
        assert!(name.matches(&one) && name.matches(&other));
        assert!(sample.matches(&one) && !sample.matches(&other));
        assert!(!Selection::Rerun(vec![sample.clone()]).allows(&one));
        assert!(Selection::Rerun(vec![sample.clone()]).allows(&other));
        assert!(Selection::Only(vec![sample]).allows(&one));
        assert!(!Selection::Only(vec![name.clone()]).allows(&"count".parse().unwrap()));
        assert!(Selection::All.allows(&one));
    }
}
