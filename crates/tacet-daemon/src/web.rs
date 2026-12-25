//! Embedded static web control panel served on the loopback HTTP listener.
//!
//! The frontend is the unified React/Vite bundle compiled into the daemon
//! binary with `include_bytes!` alongside the installable PWA assets. There is
//! no Node runtime dependency and no external network dependency. Read-only GET
//! routes serve the assets without a token; writes still go through the
//! authenticated `/v1` API. Unknown assets return structured JSON `404` and
//! traversal attempts return `400 invalid_path`; responses carry strict
//! security and cache headers.

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;

/// Strict Content Security Policy for the embedded single-origin panel.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

/// One static asset compiled into the daemon binary.
struct WebAsset {
    bytes: &'static [u8],
    content_type: &'static str,
    cache_control: &'static str,
}

const INDEX_HTML: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/index.html"),
    content_type: "text/html; charset=utf-8",
    cache_control: "no-store",
};

const STYLES_CSS: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/assets/index.css"),
    content_type: "text/css; charset=utf-8",
    cache_control: "no-cache",
};

const APP_JS: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/assets/app.js"),
    content_type: "text/javascript; charset=utf-8",
    cache_control: "no-cache",
};

const MANIFEST: WebAsset = WebAsset {
    bytes: include_bytes!("../web/manifest.webmanifest"),
    content_type: "application/manifest+json; charset=utf-8",
    cache_control: "no-cache",
};

const ICON_SVG: WebAsset = WebAsset {
    bytes: include_bytes!("../web/icon.svg"),
    content_type: "image/svg+xml",
    cache_control: "no-cache",
};

const ICON_192_PNG: WebAsset = WebAsset {
    bytes: include_bytes!("../web/icon-192.png"),
    content_type: "image/png",
    cache_control: "no-cache",
};

const ICON_512_PNG: WebAsset = WebAsset {
    bytes: include_bytes!("../web/icon-512.png"),
    content_type: "image/png",
    cache_control: "no-cache",
};

const ICON_MASKABLE_512_PNG: WebAsset = WebAsset {
    bytes: include_bytes!("../web/icon-maskable-512.png"),
    content_type: "image/png",
    cache_control: "no-cache",
};

const APPLE_TOUCH_ICON_PNG: WebAsset = WebAsset {
    bytes: include_bytes!("../web/apple-touch-icon.png"),
    content_type: "image/png",
    cache_control: "no-cache",
};

const SERVICE_WORKER_JS: WebAsset = WebAsset {
    bytes: include_bytes!("../web/sw.js"),
    content_type: "text/javascript; charset=utf-8",
    cache_control: "no-cache",
};

const AVATAR_SQUIRCLE_WEBP: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/avatars/squircle.webp"),
    content_type: "image/webp",
    cache_control: "public, max-age=86400",
};

const AVATAR_BEANIE_WEBP: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/avatars/beanie.webp"),
    content_type: "image/webp",
    cache_control: "public, max-age=86400",
};

const AVATAR_PEBBLE_WEBP: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/avatars/pebble.webp"),
    content_type: "image/webp",
    cache_control: "public, max-age=86400",
};

const AVATAR_DOME_WEBP: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/avatars/dome.webp"),
    content_type: "image/webp",
    cache_control: "public, max-age=86400",
};

const AVATAR_CAPSULE_WEBP: WebAsset = WebAsset {
    bytes: include_bytes!("../../tacet-dashboard/frontend/avatars/capsule.webp"),
    content_type: "image/webp",
    cache_control: "public, max-age=86400",
};

/// Outcome of resolving a GET path against the embedded web assets.
enum WebRoute {
    Asset(WebAsset),
    InvalidPath,
    NotFound,
}

impl WebAsset {
    fn into_response(self) -> Response {
        let mut response = Response::new(Body::from(self.bytes));
        *response.status_mut() = StatusCode::OK;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(self.content_type),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(self.cache_control),
        );
        headers.insert(
            header::HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        );
        headers.insert(
            header::HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("no-referrer"),
        );
        headers.insert(
            header::HeaderName::from_static("x-frame-options"),
            HeaderValue::from_static("DENY"),
        );
        response
    }
}

/// Returns true when `path` is one of the exact static panel routes.
pub(crate) fn is_known_asset_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/app"
            | "/app/"
            | "/app/index.html"
            | "/assets/app.js"
            | "/assets/index.css"
            | "/app/assets/app.js"
            | "/app/assets/index.css"
            | "/avatars/squircle.webp"
            | "/avatars/beanie.webp"
            | "/avatars/pebble.webp"
            | "/avatars/dome.webp"
            | "/avatars/capsule.webp"
            | "/app/avatars/squircle.webp"
            | "/app/avatars/beanie.webp"
            | "/app/avatars/pebble.webp"
            | "/app/avatars/dome.webp"
            | "/app/avatars/capsule.webp"
            | "/manifest.webmanifest"
            | "/icon.svg"
            | "/icon-192.png"
            | "/icon-512.png"
            | "/icon-maskable-512.png"
            | "/apple-touch-icon.png"
            | "/sw.js"
    )
}

/// True when a path targets the embedded panel, including unknown `/app/*` or
/// `/assets/*` paths and the root-level PWA shell assets.
pub(crate) fn is_web_route(path: &str) -> bool {
    path == "/"
        || path == "/app"
        || path.starts_with("/app/")
        || path.starts_with("/assets/")
        || path.starts_with("/avatars/")
        || matches!(
            path,
            "/manifest.webmanifest"
                | "/icon.svg"
                | "/icon-192.png"
                | "/icon-512.png"
                | "/icon-maskable-512.png"
                | "/apple-touch-icon.png"
                | "/sw.js"
        )
}

fn asset_for_path(path: &str) -> Option<WebAsset> {
    match path {
        "/" | "/app" | "/app/" | "/app/index.html" => Some(INDEX_HTML),
        "/assets/index.css" | "/app/assets/index.css" => Some(STYLES_CSS),
        "/assets/app.js" | "/app/assets/app.js" => Some(APP_JS),
        "/avatars/squircle.webp" | "/app/avatars/squircle.webp" => Some(AVATAR_SQUIRCLE_WEBP),
        "/avatars/beanie.webp" | "/app/avatars/beanie.webp" => Some(AVATAR_BEANIE_WEBP),
        "/avatars/pebble.webp" | "/app/avatars/pebble.webp" => Some(AVATAR_PEBBLE_WEBP),
        "/avatars/dome.webp" | "/app/avatars/dome.webp" => Some(AVATAR_DOME_WEBP),
        "/avatars/capsule.webp" | "/app/avatars/capsule.webp" => Some(AVATAR_CAPSULE_WEBP),
        "/manifest.webmanifest" => Some(MANIFEST),
        "/icon.svg" => Some(ICON_SVG),
        "/icon-192.png" => Some(ICON_192_PNG),
        "/icon-512.png" => Some(ICON_512_PNG),
        "/icon-maskable-512.png" => Some(ICON_MASKABLE_512_PNG),
        "/apple-touch-icon.png" => Some(APPLE_TOUCH_ICON_PNG),
        "/sw.js" => Some(SERVICE_WORKER_JS),
        _ => None,
    }
}

/// Resolves a decoded request path into an embedded asset, a traversal
/// refusal, or a structured not-found outcome.
fn resolve_get(path: &str) -> WebRoute {
    if !is_web_route(path) {
        return WebRoute::NotFound;
    }
    if !is_known_asset_path(path) && has_traversal_segment(path) {
        return WebRoute::InvalidPath;
    }
    match asset_for_path(path) {
        Some(asset) => WebRoute::Asset(asset),
        None => WebRoute::NotFound,
    }
}

/// Serves a resolved static asset or returns the structured error response for
/// traversal attempts and unknown assets.
pub(crate) fn serve_get(path: &str) -> Option<Response> {
    if !is_web_route(path) {
        return None;
    }
    match resolve_get(path) {
        WebRoute::Asset(asset) => Some(asset.into_response()),
        WebRoute::InvalidPath => Some(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_path",
            "path traversal is not allowed",
        )),
        WebRoute::NotFound => Some(error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown asset",
        )),
    }
}

/// Returns true when an `/app/*` or `/assets/*` path contains an encoded or
/// literal traversal segment or an encoded separator that could escape the
/// embedded asset set.
fn has_traversal_segment(path: &str) -> bool {
    let Some(rest) = path
        .strip_prefix("/app/")
        .or_else(|| path.strip_prefix("/assets/"))
        .or_else(|| path.strip_prefix("/avatars/"))
    else {
        return false;
    };
    for raw_segment in rest.split('/') {
        let Ok(decoded) = percent_decode(raw_segment) else {
            return true;
        };
        if decoded == "."
            || decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.chars().any(|ch| ch.is_control())
        {
            return true;
        }
    }
    false
}

fn percent_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1).ok_or(())?;
            let low = *bytes.get(index + 2).ok_or(())?;
            out.push((hex_value(high)? << 4) | hex_value(low)?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn hex_value(byte: u8) -> Result<u8, ()> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(()),
    }
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    let body = serde_json::json!({"error": {"code": code, "message": message}});
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| {
        br#"{"error":{"code":"internal_error","message":"could not serialize error"}}"#.to_vec()
    });
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_assets_and_refuses_traversal() {
        assert!(matches!(resolve_get("/"), WebRoute::Asset(_)));
        assert!(matches!(resolve_get("/app"), WebRoute::Asset(_)));
        assert!(matches!(resolve_get("/app/"), WebRoute::Asset(_)));
        assert!(matches!(resolve_get("/assets/app.js"), WebRoute::Asset(_)));
        assert!(matches!(
            resolve_get("/assets/index.css"),
            WebRoute::Asset(_)
        ));
        assert!(matches!(
            resolve_get("/app/assets/app.js"),
            WebRoute::Asset(_)
        ));
        assert!(matches!(
            resolve_get("/app/assets/index.css"),
            WebRoute::Asset(_)
        ));
        for path in [
            "/manifest.webmanifest",
            "/icon.svg",
            "/icon-192.png",
            "/icon-512.png",
            "/icon-maskable-512.png",
            "/apple-touch-icon.png",
            "/sw.js",
        ] {
            assert!(matches!(resolve_get(path), WebRoute::Asset(_)));
        }
        assert!(matches!(
            resolve_get("/app/%2e%2e/app.js"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(
            resolve_get("/assets/%2e%2e/app.js"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(
            resolve_get("/app/../Cargo.toml"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(
            resolve_get("/assets/../Cargo.toml"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(
            resolve_get("/app/styles%5c.css"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(
            resolve_get("/assets/index%5c.css"),
            WebRoute::InvalidPath
        ));
        assert!(matches!(resolve_get("/app/missing.js"), WebRoute::NotFound));
        assert!(matches!(
            resolve_get("/assets/missing.js"),
            WebRoute::NotFound
        ));
        assert!(matches!(resolve_get("/v1/health"), WebRoute::NotFound));
    }
}
