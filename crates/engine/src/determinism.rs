//! Determinism classes (ARCHITECTURE.md §8). Phase 1 has no normalisers; this
//! is the hook the commit protocol calls for every output.

use std::path::Path;

use core_types::Digest;
use core_types::spec::{Determinism, NormaliserId};

/// A normaliser maps an output to a canonical form for comparison.
pub trait Normaliser: Send + Sync {
    fn id(&self) -> NormaliserId;
    fn normalise(&self, raw: &Path, out: &Path) -> Result<(), String>;
}

/// Normalisers known to this engine. Empty in Phase 1.
pub fn known() -> Vec<NormaliserId> {
    Vec::new()
}

/// The normalised digest of an output, or `None` for bit-exact outputs.
pub fn normalise(determinism: &Determinism, _raw: &Path) -> Result<Option<Digest>, String> {
    match determinism {
        Determinism::BitExact => Ok(None),
        Determinism::Normalised { normaliser } => Err(format!(
            "normaliser {} is not available in this engine",
            String::from(normaliser.clone())
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_exact_has_no_normalised_digest_and_unknown_normalisers_fail() {
        let p = Path::new("unused");
        assert_eq!(normalise(&Determinism::BitExact, p), Ok(None));
        let id: NormaliserId = serde_json::from_value(serde_json::json!("vcf_header@1")).unwrap();
        assert!(normalise(&Determinism::Normalised { normaliser: id }, p).is_err());
        assert!(known().is_empty());
    }
}
