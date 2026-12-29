//! Run and attempt identifiers. These are never part of any hash.

use std::fmt;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

macro_rules! ulid_id {
    ($ty:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $ty(Ulid);

        impl $ty {
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Ulid::generate())
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($ty), self.0)
            }
        }

        impl std::str::FromStr for $ty {
            type Err = ulid::DecodeError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ulid::from_string(s).map(Self)
            }
        }

        crate::string_schema!($ty, stringify!($ty), "^[0-9A-HJKMNP-TV-Z]{26}$", $doc);
    };
}

ulid_id!(RunId, "Identifies one execution of a plan (a ULID).");
ulid_id!(
    RequestId,
    "Identifies one request from an agent that a rule must allow (a ULID)."
);
ulid_id!(
    AttemptId,
    "Identifies one execution attempt of a task (a ULID)."
);
ulid_id!(
    BuildId,
    "Identifies one build of a container image (a ULID). Never hashed."
);
ulid_id!(
    InstallId,
    "Identifies one install: a database and the one store it writes to (a ULID). Never hashed."
);

impl AttemptId {
    /// Where the attempt's `n`th try (from 1) files its logs: a try on
    /// another machine must not find the interrupted one's, which are
    /// written once (ARCHITECTURE.md §5.2). The first try's is the attempt's
    /// own id.
    pub fn of_try(self, n: u32) -> Self {
        let earlier = u128::from(n.saturating_sub(1));
        Self(Ulid::from(u128::from(self.0).wrapping_add(earlier)))
    }

    /// Which try of this attempt `id` stands for ([`Self::of_try`]).
    pub fn try_of(self, id: Self) -> u32 {
        let earlier = u128::from(id.0).wrapping_sub(u128::from(self.0));
        u32::try_from(earlier).unwrap_or(0).saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_try_has_its_own_id_and_the_first_is_the_attempts() {
        let a = AttemptId::new();
        assert_eq!(a.of_try(1), a);
        assert_ne!(a.of_try(2), a);
        assert_ne!(a.of_try(3), a.of_try(2));
        assert_eq!(a.try_of(a.of_try(3)), 3);
        assert_eq!(a.try_of(a), 1);
    }
}
