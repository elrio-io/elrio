//! The permissions harness (ARCHITECTURE.md §15.1): the actions an agent can
//! ask elrio to take, the rule each has, and the history of agents'
//! requests. Never hashed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{RequestId, RunId};
use crate::project::ProjectKey;
use crate::reuse::Actor;

/// Something an agent can ask elrio to do. The list is closed: an action
/// that is not on it cannot be asked for.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Start a supported pipeline on a team's samples.
    StartRun,
    /// Reuse steps from a named earlier run.
    ReuseEarlierWork,
    /// Rerun a failed step with a larger memory allowance.
    RerunWithMoreMemory,
    /// Run a draft pipeline on what the catalogue marks as test data.
    RunDraftOnTestData,
    /// Run a draft pipeline on real samples.
    RunDraftOnRealSamples,
    /// Publish a pipeline version that others can launch.
    PublishVersion,
    /// Start a run that no person asked for, such as on a new batch.
    StartRunUnasked,
    /// Add a project (ARCHITECTURE.md §18).
    AddProject,
    /// Give a run a title, or change it.
    TitleRun,
    /// File a run in a project, move it to another, or take it out
    /// (ARCHITECTURE.md §18).
    FileRun,
    /// Add an analysis.
    AddAnalysis,
    /// Rename an analysis.
    RenameAnalysis,
    /// Add a run to an analysis, move it to another, or take it out. When
    /// the run's project changes too, the request names `FileRun` as well.
    FileRunInAnalysis,
    /// File an analysis in a project, move it to another, or take it out.
    FileAnalysis,
    /// Add accounts, remove them, or change their role (ARCHITECTURE.md §19).
    ManageAccounts,
    /// Change who is in a project, its S3 folders, and when its runs are
    /// cleaned up by themselves (ARCHITECTURE.md §18).
    ManageProject,
    /// Say which projects may use a team's own buckets (ARCHITECTURE.md §18).
    ConnectData,
    /// Sign a run off within its analysis: accept it, reject it, mark it
    /// superseded, or clear its verdict (ARCHITECTURE.md §18).
    SignOff,
    /// Stop a run that is going or about to start (ARCHITECTURE.md §15.2).
    StopRun,
    /// Delete a run's intermediate files (ARCHITECTURE.md §16.9).
    CleanUpRun,
}

impl Action {
    pub const ALL: [Action; 20] = [
        Self::StartRun,
        Self::ReuseEarlierWork,
        Self::RerunWithMoreMemory,
        Self::RunDraftOnTestData,
        Self::RunDraftOnRealSamples,
        Self::PublishVersion,
        Self::StartRunUnasked,
        Self::AddProject,
        Self::TitleRun,
        Self::FileRun,
        Self::AddAnalysis,
        Self::RenameAnalysis,
        Self::FileRunInAnalysis,
        Self::FileAnalysis,
        Self::ManageAccounts,
        Self::ManageProject,
        Self::ConnectData,
        Self::SignOff,
        Self::StopRun,
        Self::CleanUpRun,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::StartRun => "start-run",
            Self::ReuseEarlierWork => "reuse-earlier-work",
            Self::RerunWithMoreMemory => "rerun-with-more-memory",
            Self::RunDraftOnTestData => "run-draft-on-test-data",
            Self::RunDraftOnRealSamples => "run-draft-on-real-samples",
            Self::PublishVersion => "publish-version",
            Self::StartRunUnasked => "start-run-unasked",
            Self::AddProject => "add-project",
            Self::TitleRun => "title-run",
            Self::FileRun => "file-run",
            Self::AddAnalysis => "add-analysis",
            Self::RenameAnalysis => "rename-analysis",
            Self::FileRunInAnalysis => "file-run-in-analysis",
            Self::FileAnalysis => "file-analysis",
            Self::ManageAccounts => "manage-accounts",
            Self::ManageProject => "manage-project",
            Self::ConnectData => "connect-data",
            Self::SignOff => "sign-off",
            Self::StopRun => "stop-run",
            Self::CleanUpRun => "clean-up-run",
        }
    }

    /// What it does, in plain words.
    pub fn what(self) -> &'static str {
        match self {
            Self::StartRun => "Start a supported pipeline",
            Self::ReuseEarlierWork => "Reuse steps from a named earlier run",
            Self::RerunWithMoreMemory => "Rerun a failed step with more memory, at most 3 times",
            Self::RunDraftOnTestData => "Run a draft pipeline on test data",
            Self::RunDraftOnRealSamples => "Run a draft pipeline on real samples",
            Self::PublishVersion => "Publish a pipeline version that others can launch",
            Self::StartRunUnasked => "Start a run that no person asked for",
            Self::AddProject => "Add a project",
            Self::TitleRun => "Give a run a title, or change it",
            Self::FileRun => "File a run in a project, move it to another, or take it out",
            Self::AddAnalysis => "Add an analysis",
            Self::RenameAnalysis => "Rename an analysis",
            Self::FileRunInAnalysis => {
                "Add a run to an analysis, move it to another, or take it out"
            }
            Self::FileAnalysis => {
                "File an analysis in a project, move it to another, or take it out"
            }
            Self::ManageAccounts => "Add accounts, remove them, or change their role",
            Self::ManageProject => {
                "Change a project's members, S3 folders and when its runs are cleaned up"
            }
            Self::ConnectData => "Say which projects may use a bucket",
            Self::SignOff => "Sign a run off within its analysis: accept, reject or supersede it",
            Self::StopRun => "Stop a run",
            Self::CleanUpRun => "Clean up a run, which deletes its intermediate files",
        }
    }
}

/// Where an action would take effect. Every check of a permission names it,
/// so that a role can come to differ between projects (ARCHITECTURE.md
/// §19). Today a role is the same everywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// The whole install: its accounts, its catalogue and its projects.
    Server,
    Project(ProjectKey),
    /// Runs and analyses in no project.
    NoProject,
    /// At least one project, or none: for getting a run ready before anyone
    /// has said where it goes, such as browsing S3.
    Somewhere,
}

impl Place {
    /// A run's or an analysis's place.
    pub fn of(project: Option<&ProjectKey>) -> Self {
        project.map_or(Self::NoProject, |p| Self::Project(p.clone()))
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server => f.write_str("on the server"),
            Self::Project(p) => write!(f, "in {p}"),
            Self::NoProject => f.write_str("in no project"),
            Self::Somewhere => f.write_str("somewhere"),
        }
    }
}

/// One thing that someone wants to do, and where.
pub type Ask = (Action, Place);

/// Moving a run or an analysis: both the place it leaves and the one it
/// joins have to agree.
pub fn moving(action: Action, from: &Place, to: &Place) -> [Ask; 2] {
    [(action, from.clone()), (action, to.clone())]
}

/// Starting a run in `into`. `reusing` is where the runs are whose work it
/// takes, if it takes any: their results end up in the new run's place, so
/// both have to agree.
pub fn starting(into: &Place, reusing: Option<Vec<Place>>) -> Vec<Ask> {
    let mut asks = vec![(Action::StartRun, into.clone())];
    if let Some(from) = reusing {
        asks.push((Action::ReuseEarlierWork, into.clone()));
        asks.extend(from.into_iter().map(|p| (Action::ReuseEarlierWork, p)));
    }
    asks
}

impl Action {
    /// Whether the action can take effect in such a place. A check that
    /// names another kind is a mistake in elrio, and is refused.
    pub fn fits(self, place: &Place) -> bool {
        match self {
            Self::PublishVersion | Self::AddProject | Self::ManageAccounts | Self::ConnectData => {
                matches!(place, Place::Server)
            }
            Self::ManageProject => matches!(place, Place::Project(_)),
            Self::StartRun
            | Self::ReuseEarlierWork
            | Self::RerunWithMoreMemory
            | Self::RunDraftOnTestData
            | Self::RunDraftOnRealSamples
            | Self::StartRunUnasked
            | Self::TitleRun
            | Self::FileRun
            | Self::AddAnalysis
            | Self::RenameAnalysis
            | Self::FileRunInAnalysis
            | Self::FileAnalysis
            | Self::SignOff
            | Self::StopRun
            | Self::CleanUpRun => !matches!(place, Place::Server),
        }
    }
}

impl std::fmt::Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Action {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|a| a.name() == s)
            .ok_or_else(|| format!("{s} is not an action agents can ask for"))
    }
}

/// What happens when an agent asks for an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    /// The agent just does it, and the history says so.
    Allowed,
    /// The request waits until a person answers.
    Ask,
    /// elrio refuses it.
    Never,
}

/// The rule every team starts with (approved 2026-11-10; projects and
/// titles 2026-11-17; filing and analyses 2026-12-05; accounts 2026-12-06;
/// sign-off 2026-12-07; stopping 2026-12-27; cleaning up 2027-01-01). Teams cannot change them until step 2.
pub fn starting_rule(action: Action) -> Rule {
    match action {
        Action::RerunWithMoreMemory
        | Action::RunDraftOnTestData
        | Action::AddProject
        | Action::TitleRun
        | Action::AddAnalysis
        | Action::RenameAnalysis
        | Action::FileRunInAnalysis => Rule::Allowed,
        Action::StartRun
        | Action::ReuseEarlierWork
        | Action::PublishVersion
        | Action::FileRun
        | Action::FileAnalysis
        | Action::StopRun
        | Action::CleanUpRun => Rule::Ask,
        Action::RunDraftOnRealSamples
        | Action::StartRunUnasked
        | Action::ManageAccounts
        | Action::ManageProject
        | Action::ConnectData
        | Action::SignOff => Rule::Never,
    }
}

/// What a request made of several actions comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Ask,
    /// The first action whose rule is never.
    Refused(Action),
}

/// Never wins over ask, and ask over allowed.
pub fn decide(actions: &[Action]) -> Decision {
    let rules: Vec<(Action, Rule)> = actions.iter().map(|&a| (a, starting_rule(a))).collect();
    if let Some((a, _)) = rules.iter().find(|(_, r)| *r == Rule::Never) {
        Decision::Refused(*a)
    } else if rules.iter().any(|(_, r)| *r == Rule::Ask) {
        Decision::Ask
    } else {
        Decision::Allowed
    }
}

/// One entry of the request history (`elrio_request_events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RequestEvent {
    /// An agent asked, and the request waits for a person.
    Asked {
        request: RequestId,
        by: Actor,
        actions: Vec<Action>,
        /// The run it would start or change; absent for filing an analysis.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        /// The pipeline it would start; empty for a request that starts no run.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pipeline: String,
        /// What it asks, in words, for a request that starts no run, such
        /// as "title RNASEQ-3".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
    },
    /// The rules allowed it without asking.
    Allowed {
        request: RequestId,
        by: Actor,
        actions: Vec<Action>,
        /// The run it started or changed; absent for adding a project.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<RunId>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pipeline: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
    },
    /// A rule of never refused it.
    Refused {
        request: RequestId,
        by: Actor,
        actions: Vec<Action>,
        refused: Action,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pipeline: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
    },
    /// Someone answered a waiting request.
    Answered {
        request: RequestId,
        approved: bool,
        /// The operator, or whoever answered a prompt in the agent's app.
        by: Actor,
    },
}

impl RequestEvent {
    pub fn request(&self) -> RequestId {
        match self {
            Self::Asked { request, .. }
            | Self::Allowed { request, .. }
            | Self::Refused { request, .. }
            | Self::Answered { request, .. } => *request,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_team_starts_at_the_safe_settings() {
        let rules: Vec<(&str, Rule)> = Action::ALL
            .iter()
            .map(|&a| (a.name(), starting_rule(a)))
            .collect();
        assert_eq!(
            rules,
            [
                ("start-run", Rule::Ask),
                ("reuse-earlier-work", Rule::Ask),
                ("rerun-with-more-memory", Rule::Allowed),
                ("run-draft-on-test-data", Rule::Allowed),
                ("run-draft-on-real-samples", Rule::Never),
                ("publish-version", Rule::Ask),
                ("start-run-unasked", Rule::Never),
                ("add-project", Rule::Allowed),
                ("title-run", Rule::Allowed),
                ("file-run", Rule::Ask),
                ("add-analysis", Rule::Allowed),
                ("rename-analysis", Rule::Allowed),
                ("file-run-in-analysis", Rule::Allowed),
                ("file-analysis", Rule::Ask),
                ("manage-accounts", Rule::Never),
                ("manage-project", Rule::Never),
                ("connect-data", Rule::Never),
                ("sign-off", Rule::Never),
                ("stop-run", Rule::Ask),
                ("clean-up-run", Rule::Ask),
            ]
        );
        for a in Action::ALL {
            assert_eq!(
                serde_json::to_value(a).unwrap(),
                serde_json::Value::String(a.name().into())
            );
        }
    }

    #[test]
    fn an_action_not_on_the_list_is_refused() {
        assert_eq!("start-run".parse(), Ok(Action::StartRun));
        let e = "delete-everything".parse::<Action>().unwrap_err();
        assert!(e.contains("not an action"), "{e}");
        assert!(serde_json::from_str::<Action>(r#""delete-everything""#).is_err());
    }

    #[test]
    fn one_action_set_to_never_refuses_the_whole_request() {
        assert_eq!(decide(&[Action::RerunWithMoreMemory]), Decision::Allowed);
        assert_eq!(
            decide(&[Action::RerunWithMoreMemory, Action::StartRun]),
            Decision::Ask
        );
        assert_eq!(
            decide(&[Action::StartRun, Action::ReuseEarlierWork]),
            Decision::Ask
        );
        assert_eq!(
            decide(&[Action::StartRun, Action::RunDraftOnRealSamples]),
            Decision::Refused(Action::RunDraftOnRealSamples)
        );
    }
}
