//! A container image kept in the store (ARCHITECTURE.md §6.6): the archive
//! the container runtime saves, recorded as its list of entries, with each
//! file stored once as a blob. Layers shared by two images are the same
//! blob, so they are stored once.

use serde::{Deserialize, Serialize};

use crate::Digest;

/// Bumped whenever the meaning or layout of [`ImageArchive`] changes.
pub const IMAGE_ARCHIVE_SCHEME: u32 = 1;

/// The entries of a saved image archive, in archive order, stored as a
/// canonical-JSON blob. Loading writes them back as a tar archive in this
/// order. Nothing about the machine that saved it is recorded: no times,
/// owners or modes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageArchive {
    pub scheme: u32,
    pub entries: Vec<ArchiveEntry>,
}

/// One entry: a directory, or a file stored as a blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveEntry {
    /// The path inside the archive, `/`-separated, without a leading `/`;
    /// a directory's ends in `/`.
    pub path: String,
    /// `None` for a directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ArchiveFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveFile {
    pub digest: Digest,
    pub size: u64,
}

impl ImageArchive {
    pub fn new(entries: Vec<ArchiveEntry>) -> Self {
        Self {
            scheme: IMAGE_ARCHIVE_SCHEME,
            entries,
        }
    }

    /// Each file's path, digest and size, in archive order.
    pub fn files(&self) -> impl Iterator<Item = (&str, Digest, u64)> {
        self.entries
            .iter()
            .filter_map(|e| e.file.map(|f| (e.path.as_str(), f.digest, f.size)))
    }

    /// The total size of its files.
    pub fn size(&self) -> u64 {
        self.files().map(|(_, _, s)| s).sum()
    }

    /// The canonical-JSON bytes it is stored as.
    pub fn to_bytes(&self) -> Result<Vec<u8>, crate::canonical::CanonicalError> {
        crate::canonical::to_canonical_bytes(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ImageArchive {
        ImageArchive::new(vec![
            ArchiveEntry {
                path: "blobs/".into(),
                file: None,
            },
            ArchiveEntry {
                path: "blobs/sha256/".into(),
                file: None,
            },
            ArchiveEntry {
                path: "index.json".into(),
                file: Some(ArchiveFile {
                    digest: Digest::of_blob(b"{}"),
                    size: 2,
                }),
            },
        ])
    }

    /// Golden value. If this changes, IMAGE_ARCHIVE_SCHEME must have been
    /// bumped: archives already in stores are read with the old layout.
    #[test]
    fn golden_image_archive_bytes() {
        let bytes = sample().to_bytes().unwrap();
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            format!(
                r#"{{"entries":[{{"path":"blobs/"}},{{"path":"blobs/sha256/"}},{{"file":{{"digest":"{}","size":2}},"path":"index.json"}}],"scheme":1}}"#,
                Digest::of_blob(b"{}").to_hex()
            )
        );
    }

    #[test]
    fn files_and_size_skip_directories() {
        let a = sample();
        assert_eq!(a.files().count(), 1);
        assert_eq!(a.size(), 2);
    }
}
