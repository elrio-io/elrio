//! Canonical serialisation and structured hashing (ARCHITECTURE.md §3).
//!
//! This is the only module allowed to call `serde_jcs`. Every hash of
//! structured data goes through [`hash`], which applies RFC 8785 (JCS) and a
//! per-kind BLAKE3 `derive_key` context, so digests of different kinds can never
//! collide with each other or with blob digests.

use serde::Serialize;

use crate::Digest;

/// What a structured digest identifies. Each kind has a fixed BLAKE3 context.
///
/// The context strings are part of every stored hash. Never edit one; add a
/// new kind (and bump the relevant `scheme`) instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashKind {
    Plan,
    Task,
    EnvLock,
    Seed,
    /// Action-cache key remembering the BLAKE3 digest of a remote source pin.
    RemoteSource,
}

impl HashKind {
    pub const fn context(self) -> &'static str {
        match self {
            Self::Plan => "pipeline-engine 2026 plan v1",
            Self::Task => "pipeline-engine 2026 task v1",
            Self::EnvLock => "pipeline-engine 2026 env-lock v1",
            Self::Seed => "pipeline-engine 2026 seed v1",
            Self::RemoteSource => "pipeline-engine 2026 remote-source v1",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("canonical JSON serialisation failed: {0}")]
pub struct CanonicalError(String);

/// RFC 8785 canonical JSON bytes.
pub fn to_canonical_bytes<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, CanonicalError> {
    serde_jcs::to_vec(value).map_err(|e| CanonicalError(e.to_string()))
}

/// Domain-separated digest of a value's canonical JSON.
pub fn hash<T: Serialize + ?Sized>(kind: HashKind, value: &T) -> Result<Digest, CanonicalError> {
    let bytes = to_canonical_bytes(value)?;
    Ok(hash_bytes(kind, &bytes))
}

/// Domain-separated digest of bytes that are already canonical.
pub fn hash_bytes(kind: HashKind, bytes: &[u8]) -> Digest {
    Digest::from_bytes(blake3::derive_key(kind.context(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn canon(input: &str) -> String {
        let v: Value = serde_json::from_str(input).unwrap();
        String::from_utf8(to_canonical_bytes(&v).unwrap()).unwrap()
    }

    /// Test inputs write JSON `\\uXXXX` escapes as `~uXXXX` to keep them
    /// readable; this restores the backslash before parsing.
    fn unescape_tilde(s: &str) -> String {
        s.replace("~u", "\\u")
    }

    /// RFC 8785 §3.2.2.
    #[test]
    fn rfc8785_sample() {
        let input = unescape_tilde(
            r#"{
          "numbers": [333333333.33333329, 1E30, 4.50, 2e-3, 0.000000000000000000000000001],
          "string": "~u20ac$~u000F~u000aA'~u0042~u0022~u005c\\\"\/",
          "literals": [null, true, false]
        }"#,
        );
        let expected = String::from(
            r#"{"literals":[null,true,false],"numbers":[333333333.3333333,1e+30,4.5,0.002,1e-27],"string":""#,
        ) + "\u{20ac}$"
            + &unescape_tilde(r#"~u000f\nA'B\"\\\\\"/"}"#);
        assert_eq!(canon(&input), expected);
    }

    /// RFC 8785 §3.2.3: keys sort by UTF-16 code units, not code points.
    #[test]
    fn rfc8785_key_order() {
        let input = unescape_tilde(
            r#"{
          "~u20ac": "Euro Sign", "\r": "Carriage Return", "~ufb33": "Hebrew Letter Dalet With Dagesh",
          "1": "One", "~ud83d~ude00": "Emoji: Grinning Face", "~u0080": "Control",
          "~u00f6": "Latin Small Letter O With Diaeresis"
        }"#,
        );
        let expected = "{\"\\r\":\"Carriage Return\",\"1\":\"One\",\"\u{80}\":\"Control\",\
            \"\u{f6}\":\"Latin Small Letter O With Diaeresis\",\"\u{20ac}\":\"Euro Sign\",\
            \"\u{1f600}\":\"Emoji: Grinning Face\",\"\u{fb33}\":\"Hebrew Letter Dalet With Dagesh\"}";
        assert_eq!(canon(&input), expected);
    }

    #[test]
    fn kinds_are_domain_separated() {
        let v = json!({"a": 1});
        let bytes = to_canonical_bytes(&v).unwrap();
        let plan = hash_bytes(HashKind::Plan, &bytes);
        let task = hash_bytes(HashKind::Task, &bytes);
        assert_ne!(plan, task);
        assert_ne!(plan, Digest::of_blob(&bytes));
    }

    #[test]
    fn contexts_are_frozen() {
        // Changing a context invalidates every stored hash of that kind.
        assert_eq!(
            hash_bytes(HashKind::Task, b"{}").to_hex(),
            Digest::from_bytes(blake3::derive_key("pipeline-engine 2026 task v1", b"{}")).to_hex()
        );
    }
}
