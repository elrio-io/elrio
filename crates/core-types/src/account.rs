//! Accounts and roles (ARCHITECTURE.md §19): who may log in to a server with
//! logins, and what each role may do. Names and email addresses are never in
//! these types' events, so that a person can be erased without changing the
//! history. Never hashed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::permissions::{Action, Place};
use crate::reuse::Actor;

/// An account's number: unique in the install, given in order from 1 and
/// never reused. The history names a person only by it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "u64", into = "u64")]
pub struct AccountNumber(u64);

impl AccountNumber {
    /// `None` for 0.
    pub fn new(n: u64) -> Option<Self> {
        (n >= 1).then_some(Self(n))
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for AccountNumber {
    type Error = String;
    fn try_from(n: u64) -> Result<Self, Self::Error> {
        Self::new(n).ok_or_else(|| "an account number starts at 1".to_owned())
    }
}

impl From<AccountNumber> for u64 {
    fn from(n: AccountNumber) -> u64 {
        n.0
    }
}

impl std::fmt::Display for AccountNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for AccountNumber {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || format!("{s} is not an account number, such as 7");
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || s.starts_with('0') {
            return Err(bad());
        }
        s.parse::<u64>().ok().and_then(Self::new).ok_or_else(bad)
    }
}

/// What a person may do, by default (decided by Jordan on 2026-12-06).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Looks at everything and changes nothing.
    Member,
    /// Also starts and stops runs, and organises them into analyses, without changing
    /// any run's project.
    Launch,
    /// Everything, including accounts and projects.
    Admin,
}

impl Role {
    pub const ALL: [Role; 3] = [Self::Member, Self::Launch, Self::Admin];

    pub fn name(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Launch => "launch",
            Self::Admin => "admin",
        }
    }

    /// Whether this role may take an action in a place, at the starting
    /// permissions, before any admin changes them. A role is the same
    /// everywhere so far, so the place only has to be one the action fits.
    pub fn allows(self, action: Action, place: &Place) -> bool {
        action.fits(place) && self.starting_allows(action)
    }

    /// Whether this role may take an action in any place at all, to say what
    /// to offer someone. It never decides whether they may.
    pub fn allows_somewhere(self, action: Action) -> bool {
        self.starting_allows(action)
    }

    fn starting_allows(self, action: Action) -> bool {
        match self {
            Self::Admin => true,
            Self::Launch => matches!(
                action,
                Action::StartRun
                    | Action::ReuseEarlierWork
                    | Action::RerunWithMoreMemory
                    | Action::RunDraftOnTestData
                    | Action::RunDraftOnRealSamples
                    | Action::TitleRun
                    | Action::AddAnalysis
                    | Action::RenameAnalysis
                    | Action::FileRunInAnalysis
                    | Action::SignOff
                    | Action::StopRun
                    | Action::CleanUpRun
            ),
            Self::Member => false,
        }
    }

    /// The least role that may take an action at the starting permissions.
    pub fn least_for(action: Action) -> Role {
        Self::ALL
            .into_iter()
            .find(|r| r.starting_allows(action))
            .unwrap_or(Self::Admin)
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|r| r.name() == s)
            .ok_or_else(|| format!("{s} is not a role: member, launch or admin"))
    }
}

/// One entry in the accounts' history (`elrio_account_events`): numbers and
/// roles only, never names or email addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AccountEvent {
    /// A person was added, and may log in.
    Added {
        number: AccountNumber,
        role: Role,
        by: Actor,
    },
    /// The person logged in for the first time, and the account is now tied
    /// to their identity at the sign-in service.
    Linked { number: AccountNumber },
    RoleChanged {
        number: AccountNumber,
        role: Role,
        by: Actor,
    },
    /// The person may no longer log in; their logins ended and their
    /// agents' keys were cancelled.
    Removed { number: AccountNumber, by: Actor },
    /// The person made a key for an agent, which acts for them. The key
    /// itself is never recorded, only its id and the agent's name.
    KeyMade {
        number: AccountNumber,
        key: String,
        agent: String,
        by: Actor,
        /// The key is the person's own command line, acting as them, not
        /// an agent's (`elrio login` without `--agent`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        as_person: bool,
    },
    /// The key stopped working.
    KeyCancelled {
        number: AccountNumber,
        key: String,
        by: Actor,
    },
    /// An admin let in anyone the sign-in service vouches for at the
    /// company's domain, such as `example.com`.
    DirectoryOpened { domain: String, by: Actor },
    /// An admin stopped letting new people in that way.
    DirectoryClosed { by: Actor },
    /// Someone joined through the open directory, as a member, linked at
    /// once to their identity at the sign-in service.
    Joined { number: AccountNumber },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_admin_starts_with_every_permission() {
        for a in Action::ALL {
            assert!(Role::Admin.starting_allows(a), "{a}");
            assert!(!Role::Member.starting_allows(a), "{a}");
        }
        for a in [
            Action::StartRun,
            Action::TitleRun,
            Action::AddAnalysis,
            Action::RenameAnalysis,
            Action::FileRunInAnalysis,
            Action::SignOff,
            Action::StopRun,
            Action::CleanUpRun,
        ] {
            assert!(Role::Launch.starting_allows(a), "{a}");
        }
        for a in [
            Action::AddProject,
            Action::FileRun,
            Action::FileAnalysis,
            Action::PublishVersion,
            Action::ManageAccounts,
            Action::ManageProject,
            Action::ConnectData,
        ] {
            assert!(!Role::Launch.starting_allows(a), "{a}");
            assert_eq!(Role::least_for(a), Role::Admin);
        }
        assert_eq!(Role::least_for(Action::StartRun), Role::Launch);
    }

    /// What each role may do in each kind of place. A role is the same in
    /// every project so far: whoever changes that changes this table.
    #[test]
    fn a_role_may_do_the_same_in_every_place_that_an_action_fits() {
        let places = [
            Place::Server,
            Place::Project("ATLAS".parse().unwrap()),
            Place::Project("BEACON".parse().unwrap()),
            Place::NoProject,
            Place::Somewhere,
        ];
        // The places are in the order above: y fits, - doesn't.
        let table = [
            ("start-run", "-yyyy", "launch"),
            ("reuse-earlier-work", "-yyyy", "launch"),
            ("rerun-with-more-memory", "-yyyy", "launch"),
            ("run-draft-on-test-data", "-yyyy", "launch"),
            ("run-draft-on-real-samples", "-yyyy", "launch"),
            ("publish-version", "y----", "admin"),
            ("start-run-unasked", "-yyyy", "admin"),
            ("add-project", "y----", "admin"),
            ("title-run", "-yyyy", "launch"),
            ("file-run", "-yyyy", "admin"),
            ("add-analysis", "-yyyy", "launch"),
            ("rename-analysis", "-yyyy", "launch"),
            ("file-run-in-analysis", "-yyyy", "launch"),
            ("file-analysis", "-yyyy", "admin"),
            ("manage-accounts", "y----", "admin"),
            ("manage-project", "-yy--", "admin"),
            ("connect-data", "y----", "admin"),
            ("sign-off", "-yyyy", "launch"),
            ("stop-run", "-yyyy", "launch"),
            ("clean-up-run", "-yyyy", "launch"),
        ];
        assert_eq!(
            table.map(|(a, ..)| a),
            Action::ALL.map(Action::name),
            "every action is in the table"
        );
        for (action, fits, least) in table {
            let action: Action = action.parse().unwrap();
            let least: Role = least.parse().unwrap();
            for (place, fits) in places.iter().zip(fits.chars()) {
                for role in Role::ALL {
                    assert_eq!(
                        role.allows(action, place),
                        fits == 'y' && role >= least,
                        "{role}: {action} {place}"
                    );
                }
            }
        }
    }

    #[test]
    fn account_numbers_start_at_one_and_have_no_leading_zero() {
        assert_eq!("7".parse::<AccountNumber>().unwrap().get(), 7);
        for bad in ["0", "07", "-1", "a", ""] {
            assert!(bad.parse::<AccountNumber>().is_err(), "{bad}");
        }
        assert!(serde_json::from_str::<AccountNumber>("0").is_err());
    }
}
