use std::path::Path;

use serde_json::Value;

const INDEX_HTML: &str = include_str!("../frontend/index.html");
const APP_JS: &str = include_str!("../frontend/assets/app.js");
const STYLES_CSS: &str = include_str!("../frontend/assets/index.css");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");
const CAPABILITY: &str = include_str!("../capabilities/default.json");
const CRATE_CARGO: &str = include_str!("../Cargo.toml");

fn strip_css_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn frontend_uses_only_local_static_assets_and_strict_html() {
    let css_no_comments = strip_css_comments(STYLES_CSS);
    for (name, content) in [
        ("index.html", INDEX_HTML),
        ("index.css", css_no_comments.as_str()),
    ] {
        for forbidden in [
            "https://",
            "http://",
            "//cdn",
            "fonts.googleapis",
            "fonts.gstatic",
            "@import",
            "url(",
        ] {
            assert!(
                !content.contains(forbidden),
                "{name} must not reference remote resources: {forbidden}"
            );
        }
    }

    assert_eq!(INDEX_HTML.matches("<script").count(), 1);
    assert!(INDEX_HTML.contains(r#"src="./assets/app.js""#));
    assert!(INDEX_HTML.contains(r#"href="./assets/index.css""#));
    assert!(!INDEX_HTML.contains("<style"));
    assert!(!INDEX_HTML.contains(" style="));
    assert!(!INDEX_HTML.contains("onclick="));
    assert!(!INDEX_HTML.contains("onerror="));
    assert!(!INDEX_HTML.contains("onload="));

    assert!(APP_JS.contains("__TAURI__"));
    assert!(APP_JS.contains("live-update"));
    assert!(APP_JS.contains("Mode Développeur"));
    assert!(APP_JS.contains("Tâches & Routines"));
    assert!(APP_JS.contains("Mémoire & Outils"));
    assert!(APP_JS.contains("Navigateur isolé"));
    assert!(APP_JS.contains("Prendre la main"));
    assert!(APP_JS.contains("Vérifier les mises à jour"));
    assert!(APP_JS.contains("check_desktop_update"));
    assert!(APP_JS.contains("install_desktop_update"));
    assert!(STYLES_CSS.contains("system-ui"));

    let ui_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/src");
    for rel in [
        "App.tsx",
        "main.tsx",
        "lib/tauri.ts",
        "components/BrowserPanel.tsx",
        "components/ChatView.tsx",
        "components/ConfirmModal.tsx",
        "components/DevModeView.tsx",
        "components/MarkdownMessage.tsx",
        "components/MemoryToolsView.tsx",
        "components/SettingsView.tsx",
        "components/TasksView.tsx",
    ] {
        let src = std::fs::read_to_string(ui_src.join(rel))
            .unwrap_or_else(|err| panic!("failed to read ui/src/{rel}: {err}"));
        for forbidden in [
            "dangerouslySetInnerHTML",
            "innerHTML",
            "outerHTML",
            "document.write",
            "eval(",
            "new Function",
            "fetch(",
            "XMLHttpRequest",
            "WebSocket",
            "localStorage",
            "sessionStorage",
            "window.confirm",
            "window.alert",
        ] {
            assert!(
                !src.contains(forbidden),
                "ui/src/{rel} must not use unsafe DOM, storage or network sink: {forbidden}"
            );
        }
    }
}

#[test]
fn tauri_config_has_strict_csp_and_minimal_capabilities() {
    let config: Value = serde_json::from_str(TAURI_CONF).unwrap();
    assert_eq!(config["build"]["frontendDist"], "frontend");
    assert_eq!(config["app"]["withGlobalTauri"], true);
    assert_eq!(config["bundle"]["active"], true);
    assert_eq!(config["bundle"]["targets"], "all");
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let hooks = config["bundle"]["windows"]["nsis"]["installerHooks"]
        .as_str()
        .expect("NSIS installer hooks must be configured to stop tacet-daemon");
    assert_eq!(hooks, "nsis/installer-hooks.nsh");
    let hooks_source = std::fs::read_to_string(manifest_dir.join(hooks))
        .expect("configured NSIS installer hooks file must exist");
    assert!(hooks_source.contains("NSIS_HOOK_PREINSTALL"));
    assert!(hooks_source.contains("NSIS_HOOK_PREUNINSTALL"));
    assert!(hooks_source.contains("taskkill"));
    assert!(hooks_source.contains("tacet-daemon.exe"));
    let icons = config["bundle"]["icon"]
        .as_array()
        .expect("bundle.icon must be an array");
    assert!(!icons.is_empty(), "bundle.icon must not be empty");
    for icon in icons {
        let rel = icon.as_str().expect("bundle icon entry must be a string");
        assert!(
            manifest_dir.join(rel).is_file(),
            "listed bundle icon must exist: {rel}"
        );
    }
    let plugins = config["plugins"]
        .as_object()
        .expect("plugins config must only declare the updater");
    assert_eq!(plugins.len(), 1, "unexpected Tauri plugin declared");
    let updater = plugins
        .get("updater")
        .expect("updater plugin config is required");
    let pubkey = updater["pubkey"]
        .as_str()
        .expect("updater pubkey must be a string");
    assert!(!pubkey.is_empty(), "updater pubkey must not be empty");
    let endpoints: Vec<&str> = updater["endpoints"]
        .as_array()
        .expect("updater endpoints must be an array")
        .iter()
        .map(|value| value.as_str().expect("updater endpoint must be a string"))
        .collect();
    assert!(
        endpoints
            .iter()
            .all(|url| url.starts_with("https://github.com/")),
        "updater endpoints must use pinned HTTPS GitHub release URLs: {endpoints:?}"
    );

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
        for forbidden in [
            "shell", "fs", "http", "process", "dialog", "opener", "updater",
        ] {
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
fn dashboard_dependencies_stay_isolated_from_engine_store_and_daemon() {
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
        "tauri-plugin-updater =",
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
    assert!(manifest_dir.join("frontend/index.html").exists());
    assert!(manifest_dir.join("frontend/assets/app.js").exists());
    assert!(manifest_dir.join("frontend/assets/index.css").exists());
}
