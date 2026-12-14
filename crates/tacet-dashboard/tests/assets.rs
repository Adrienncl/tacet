use std::path::Path;

use serde_json::Value;

const INDEX_HTML: &str = include_str!("../frontend/index.html");
const APP_JS: &str = include_str!("../frontend/app.js");
const STYLES_CSS: &str = include_str!("../frontend/styles.css");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const CAPABILITY: &str = include_str!("../capabilities/default.json");
const CRATE_CARGO: &str = include_str!("../Cargo.toml");

#[test]
fn frontend_uses_only_local_static_assets_and_safe_dom_apis() {
    for (name, content) in [
        ("index.html", INDEX_HTML),
        ("app.js", APP_JS),
        ("styles.css", STYLES_CSS),
    ] {
        for forbidden in [
            "https://",
            "http://",
            "//cdn",
            "fonts.googleapis",
            "fonts.gstatic",
            "@import",
        ] {
            assert!(
                !content.contains(forbidden),
                "{name} must not reference remote resources: {forbidden}"
            );
        }
    }

    assert_eq!(INDEX_HTML.matches("<script").count(), 1);
    assert!(INDEX_HTML.contains(r#"<script src="app.js" defer></script>"#));
    assert!(INDEX_HTML.contains(r#"<link rel="stylesheet" href="styles.css" />"#));
    assert!(!INDEX_HTML.contains("<style"));
    assert!(!INDEX_HTML.contains(" style="));
    assert!(!INDEX_HTML.contains("onclick="));
    assert!(!INDEX_HTML.contains("onerror="));
    assert!(!INDEX_HTML.contains("onload="));

    assert!(APP_JS.contains("textContent"));
    for forbidden in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "fetch(",
        "XMLHttpRequest",
        "WebSocket",
        "createContextualFragment",
        "srcdoc",
        "javascript:",
    ] {
        assert!(
            !APP_JS.contains(forbidden),
            "app.js must not use unsafe DOM or network sink: {forbidden}"
        );
    }
    assert!(APP_JS.contains("__TAURI__.core.invoke"));
    assert!(APP_JS.contains("live-update"));
    assert!(APP_JS.contains("MAX_LIVE_EVENTS = 500"));
    assert!(APP_JS.contains("MAX_SESSIONS_RENDERED = 500"));
    assert!(APP_JS.contains("MAX_ARCHIVE_TURNS = 200"));
    assert!(APP_JS.contains("trimLiveList"));
    assert!(APP_JS.contains("appendExpandable"));
    for ui_state in [
        "Chargement…",
        "error-box",
        "Afficher tout",
        "Réduire",
        "Flux en pause",
        "Aucune session pour le moment.",
    ] {
        assert!(
            APP_JS.contains(ui_state),
            "app.js must expose readable French UI state: {ui_state}"
        );
    }
    assert!(!APP_JS.contains("localStorage"));
    assert!(!APP_JS.contains("sessionStorage"));

    assert!(STYLES_CSS.contains("system-ui"));
    assert!(!STYLES_CSS.contains("url("));
}

#[test]
fn tauri_config_has_strict_csp_and_minimal_capabilities() {
    let config: Value = serde_json::from_str(TAURI_CONF).unwrap();
    assert_eq!(config["build"]["frontendDist"], "frontend");
    assert_eq!(config["app"]["withGlobalTauri"], true);
    assert_eq!(config["bundle"]["active"], false);
    assert!(config.get("plugins").is_none());

    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let directives: Vec<&str> = csp.split(';').map(str::trim).collect();
    let find = |name: &str| -> Option<&str> {
        directives
            .iter()
            .find(|directive| directive.starts_with(&format!("{name} ")))
            .copied()
    };
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("script-src 'self'"));
    assert!(csp.contains("style-src 'self'"));
    assert!(csp.contains("img-src 'self' data:"));
    assert!(csp.contains("font-src 'self'"));
    assert!(csp.contains("object-src 'none'"));
    assert!(csp.contains("base-uri 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("form-action 'none'"));
    let connect = find("connect-src").unwrap();
    assert!(connect.contains("'self'"));
    assert!(connect.contains("ipc:"));
    assert!(connect.contains("http://ipc.localhost"));
    assert!(!connect.contains('*'));
    assert!(!csp.contains("unsafe-inline"));
    assert!(!csp.contains("unsafe-eval"));
    assert!(!csp.contains("https:"));
    assert!(!csp.contains('*'));
    let without_ipc = csp.replace("http://ipc.localhost", "");
    assert!(!without_ipc.contains("http://"));
    assert!(!csp.contains("ws:"));

    let capability: Value = serde_json::from_str(CAPABILITY).unwrap();
    assert_eq!(capability["identifier"], "default");
    assert_eq!(capability["windows"], serde_json::json!(["main"]));
    let permissions: Vec<&str> = capability["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(
        permissions,
        vec!["core:event:default", "core:window:default"]
    );
    for permission in &permissions {
        for forbidden in ["shell", "fs", "http", "process", "dialog", "opener"] {
            assert!(
                !permission.contains(forbidden),
                "broad permission not allowed: {permission}"
            );
        }
    }
    assert!(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("icons/icon.png")
        .exists());
}

#[test]
fn dashboard_dependencies_stay_isolated_from_engine_store_and_node() {
    for forbidden in [
        "tacet-core",
        "tacet-store",
        "tacet-cli",
        "tacet-daemon",
        "rusqlite",
        "tiny_http",
        "warp",
        "axum",
    ] {
        assert!(
            !CRATE_CARGO.contains(forbidden),
            "dashboard crate must not depend on {forbidden}"
        );
    }
    for required in [
        "tauri =",
        "tauri-build =",
        "tokio.workspace",
        "serde.workspace",
        "reqwest.workspace",
    ] {
        assert!(
            CRATE_CARGO.contains(required),
            "dashboard crate must declare {required}"
        );
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(!manifest_dir.join("package.json").exists());
    assert!(!manifest_dir.join("node_modules").exists());
    assert!(manifest_dir.join("frontend/index.html").exists());
    assert!(manifest_dir.join("frontend/app.js").exists());
    assert!(manifest_dir.join("frontend/styles.css").exists());
}
