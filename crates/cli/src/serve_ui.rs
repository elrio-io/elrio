//! The user interface's pages (ARCHITECTURE.md §15): built into elrio from
//! `ui/dist`, or served from a folder with `elrio serve --ui`. Without a
//! built interface, every page is a notice saying how to build it.

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

/// The interface built into elrio. Release builds embed `ui/dist`;
/// development builds read it from disk. It may be missing.
#[derive(rust_embed::Embed)]
#[folder = "../../ui/dist"]
#[allow_missing = true]
struct Built;

/// Where the pages come from.
#[derive(Debug, Clone)]
pub enum Pages {
    Built,
    Dir(PathBuf),
}

impl Pages {
    fn file(&self, rel: &str) -> Option<Cow<'static, [u8]>> {
        match self {
            Pages::Built => Built::get(rel).map(|f| f.data),
            Pages::Dir(dir) => {
                // Only plain names below the folder.
                let safe = Path::new(rel)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)));
                if !safe {
                    return None;
                }
                std::fs::read(dir.join(rel)).ok().map(Cow::Owned)
            }
        }
    }

    /// The answer for a path outside `/api/`: a file of the interface, or
    /// its `index.html` for the interface's own page addresses.
    pub fn page(&self, path: &str) -> Response {
        let rel = path.trim_start_matches('/');
        if !rel.is_empty()
            && let Some(bytes) = self.file(rel)
        {
            // Built files under assets/ carry their fingerprint in their name.
            let cache = if rel.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, content_type(rel)),
                    (header::CACHE_CONTROL, cache),
                ],
                bytes.into_owned(),
            )
                .into_response();
        }
        match self.file("index.html") {
            Some(index) => (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-cache"),
                    // A report shown in a page can't take its frame to
                    // another site, with what it holds in the address.
                    (header::CONTENT_SECURITY_POLICY, "frame-src 'self'"),
                ],
                index.into_owned(),
            )
                .into_response(),
            None => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                NOTICE,
            )
                .into_response(),
        }
    }
}

/// The few kinds of file a built interface holds.
fn content_type(rel: &str) -> &'static str {
    match rel.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

const NOTICE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>elrio</title></head><body><main><h1>The interface was not built</h1><p>This elrio was built without its user interface. Build it with <code>pnpm --filter ui build</code>, then build elrio again, or start <code>elrio serve --ui ui/dist</code>. The API still answers under <code>/api/v1/</code>.</p></main></body></html>";
