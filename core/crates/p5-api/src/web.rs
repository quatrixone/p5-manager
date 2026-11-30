//! The web interface, served from wherever the build put it: the same React
//! build the browser gets (`backend/dist`), so there is one design for the
//! server, the desktop app and the phone. Anything that is not a file is the
//! single-page app's own route and gets index.html.

use crate::state::State;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub async fn page(state: axum::extract::State<Arc<State>>, request: Request) -> Response {
    let Some(root) = state.web_dir.clone() else {
        return (
            StatusCode::NOT_FOUND,
            "No web interface in this build - point --web at the frontend build (backend/dist)",
        )
            .into_response();
    };
    let path = request.uri().path().trim_start_matches('/');
    match read(&root, path).or_else(|| read(&root, "index.html")) {
        Some((bytes, content_type)) => {
            ([(header::CONTENT_TYPE, content_type)], Body::from(bytes)).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Not found").into_response(),
    }
}

fn read(root: &Path, requested: &str) -> Option<(Vec<u8>, &'static str)> {
    let relative = if requested.is_empty() {
        "index.html"
    } else {
        requested
    };
    let file = safe_join(root, relative)?;
    let bytes = std::fs::read(&file).ok()?;
    Some((bytes, content_type(&file)))
}

/// Joins a requested path onto the root, refusing anything that would leave it.
fn safe_join(root: &Path, requested: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    for component in Path::new(requested).components() {
        match component {
            Component::Normal(part) => out.push(part),
            // "..", "/" and the like are a way out of the directory, not a file.
            _ => return None,
        }
    }
    Some(out)
}

fn content_type(file: &Path) -> &'static str {
    match file.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_cannot_leave_the_web_directory() {
        let root = Path::new("/srv/web");
        assert_eq!(
            safe_join(root, "assets/app.js").unwrap(),
            Path::new("/srv/web/assets/app.js")
        );
        assert!(safe_join(root, "../secrets").is_none());
        assert!(safe_join(root, "/etc/passwd").is_none());
        assert!(safe_join(root, "assets/../../etc/passwd").is_none());
    }

    #[test]
    fn files_are_served_as_what_they_are() {
        assert_eq!(
            content_type(Path::new("a/index.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type(Path::new("a/index-x.js")),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("icon.svg")), "image/svg+xml");
        assert_eq!(content_type(Path::new("thing")), "application/octet-stream");
    }
}
