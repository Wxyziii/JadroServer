//! Serves the browser client from a host folder (JADRO_WEB_ROOT), on Core's own origin so the
//! session cookie and the Origin checks apply unchanged. Only plain files with known types under
//! that folder are served; anything else is a 404.
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use std::path::{Path, PathBuf};

const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const POLICY: &str = "default-src 'self'; img-src 'self' data:; connect-src 'self'; \
    style-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; \
    form-action 'self'; frame-ancestors 'none'";

/// The folder to serve, if the host configured one that exists.
pub(super) fn root() -> anyhow::Result<Option<PathBuf>> {
    let Some(value) = std::env::var_os("JADRO_WEB_ROOT") else {
        return Ok(None);
    };
    let path = std::fs::canonicalize(&value)?;
    anyhow::ensure!(path.is_dir(), "JADRO_WEB_ROOT must be a folder");
    Ok(Some(path))
}

pub(super) fn routes<S: Clone + Send + Sync + 'static>(root: Option<PathBuf>) -> Router<S> {
    match root {
        Some(root) => Router::new().fallback(serve).with_state(root),
        None => Router::new(),
    }
}

/// Maps a request path to a file name below the root, or None for anything unexpected.
fn relative(path: &str) -> Option<String> {
    if path.starts_with("/v1/") || path == "/v1" {
        return None;
    }
    let trimmed = path.trim_start_matches('/');
    let name = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };
    let parts: Vec<_> = name.split('/').collect();
    let safe = parts.len() <= MAX_DEPTH
        && parts.iter().all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        });
    safe.then(|| name.to_owned())
}

fn content_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

async fn serve(State(root): State<PathBuf>, method: Method, uri: Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    match read(&root, uri.path()).await {
        Some((kind, bytes)) => {
            let mut response = Response::new(if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(bytes)
            });
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(POLICY),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn read(root: &Path, path: &str) -> Option<(&'static str, Vec<u8>)> {
    let name = relative(path)?;
    let kind = content_type(&name)?;
    // Resolve links and refuse anything that ends up outside the root.
    let file = tokio::fs::canonicalize(root.join(&name)).await.ok()?;
    if !file.starts_with(root) {
        return None;
    }
    let metadata = tokio::fs::metadata(&file).await.ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return None;
    }
    let bytes = tokio::fs::read(&file).await.ok()?;
    (bytes.len() as u64 <= MAX_FILE).then_some((kind, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_only_plain_paths_below_the_root() {
        assert_eq!(relative("/").as_deref(), Some("index.html"));
        assert_eq!(relative("/app/main.js").as_deref(), Some("app/main.js"));
        for bad in [
            "/v1/account",
            "/../etc/passwd",
            "/a/../../b.js",
            "/.git/config",
            "/a//b.js",
            "/a b.js",
            "/%2e%2e/x.js",
        ] {
            assert_eq!(relative(bad), None, "{bad}");
        }
        assert_eq!(content_type("index.html"), Some("text/html; charset=utf-8"));
        assert_eq!(content_type("secret.env"), None);
    }

    #[tokio::test]
    async fn refuses_links_out_of_the_root() {
        let base = std::env::temp_dir().join(format!("jadro-web-{}", std::process::id()));
        let root = base.join("site");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.join("outside.js"), "secret").unwrap();
        std::fs::write(root.join("index.html"), "<p>hi</p>").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("outside.js"), root.join("link.js")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        assert!(read(&root, "/").await.is_some());
        assert!(read(&root, "/link.js").await.is_none());
        assert!(read(&root, "/missing.js").await.is_none());
        std::fs::remove_dir_all(base).unwrap();
    }
}
