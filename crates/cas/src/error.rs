use core_types::Digest;

#[derive(Debug, thiserror::Error)]
pub enum CasError {
    #[error("{op} {target}: {source}")]
    Io {
        op: &'static str,
        target: String,
        #[source]
        source: std::io::Error,
    },
    #[error("blob not found: {0}")]
    NotFound(Digest),
    #[error("saved log not found: {0}")]
    LogNotFound(String),
    #[error("container image in the store: {0}")]
    BadImageName(String),
    /// An input could not be copied in, with its cause (ARCHITECTURE.md
    /// §14.4).
    #[error("copy {url}: {cause}")]
    SourceCopy {
        url: String,
        cause: core_types::event::SourceFailure,
    },
    #[error("digest mismatch: expected {expected}, got {actual}")]
    DigestMismatch { expected: Digest, actual: Digest },
    #[error("blob {digest} is corrupt: content hashes to {actual}")]
    Corrupt { digest: Digest, actual: Digest },
    /// A copy between areas of the store did not match its source.
    #[error("copy of {digest} did not match: {detail}")]
    CopyMismatch { digest: Digest, detail: String },
    #[error("unsupported file type at {path}: {kind}")]
    Unsupported { path: String, kind: &'static str },
    #[error("invalid tree blob {digest}: {message}")]
    InvalidTree { digest: Digest, message: String },
    #[error(transparent)]
    Canonical(#[from] core_types::canonical::CanonicalError),
    #[error("{op} {key}: {message}")]
    Remote {
        op: &'static str,
        key: String,
        message: String,
    },
    #[error(
        "{0} is closed to you: it belongs to a project you are not a member of, or is elrio's own storage. Ask an admin"
    )]
    Closed(String),
    #[error(
        "{0} is in a bucket that an admin connects to projects, and it isn't connected to one you can use here. Ask an elrio admin"
    )]
    NotConnected(String),
    #[error(
        "elrio isn't allowed to read {0}: S3 refused its login. On a team's server, an admin opens the bucket to elrio first (https://elrio.io/your-buckets.html). On your own computer, check that your AWS login may read it"
    )]
    NotAllowed(String),
    #[error(
        "cannot read {0}: elrio found no AWS login on this computer. Log in with the AWS command line (aws configure, or aws sso login), then try again"
    )]
    NoLogin(String),
    #[error(
        "cannot read {url}: the AWS login on this computer doesn't work. If it has ended, run aws sso login and try again. {message}"
    )]
    BadLogin { url: String, message: String },
    #[error("store configuration: {0}")]
    Config(String),
    #[error("background task failed: {0}")]
    Join(String),
}

/// An error's message with its causes, `outer: cause: root cause`. Layers
/// whose text the message already contains are skipped, since many errors
/// repeat their cause. Without this, a message such as "request or response
/// body error" hides whether the connection timed out or was reset.
pub fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

impl CasError {
    /// Whether the same request may work a little later: the remote store
    /// could not be reached or refused, or a download from it broke.
    pub fn may_pass(&self) -> bool {
        matches!(
            self,
            Self::Remote { .. }
                | Self::Io {
                    op: "download" | "read blob",
                    ..
                }
        )
    }

    /// Whether what is in the store is wrong or gone, so that no machine can
    /// use it.
    pub fn is_the_stores(&self) -> bool {
        matches!(
            self,
            Self::NotFound(_)
                | Self::Corrupt { .. }
                | Self::CopyMismatch { .. }
                | Self::InvalidTree { .. }
        )
    }

    pub(crate) fn io(op: &'static str, target: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            op,
            target: target.into(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    /// An error with an optional cause, like the layers of an S3 error.
    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);

    impl fmt::Display for Layer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Layer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|l| l as _)
        }
    }

    #[test]
    fn a_message_includes_the_underlying_cause() {
        // As on 2026-10-23: the outer layers repeat each other, and the
        // cause is only at the bottom.
        let e = Layer(
            "Generic S3 error: HTTP error: request or response body error",
            Some(Box::new(Layer(
                "HTTP error: request or response body error",
                Some(Box::new(Layer("operation timed out", None))),
            ))),
        );
        assert_eq!(
            super::chain(&e),
            "Generic S3 error: HTTP error: request or response body error: operation timed out"
        );
        assert_eq!(super::chain(&Layer("plain", None)), "plain");
    }
}
