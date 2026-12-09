//! Outil `run_shell` : exécute une commande système courte avec timeout (10 s)
//! et garde-fou anti-commandes destructrices.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};
use tokio::process::Command;
use tokio::time::timeout;

pub struct RunShellTool;

impl Tool for RunShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_shell",
            short_description:
                "Exécute une commande shell locale (timeout 10s, lecture/diagnostic).",
            parameters_json_schema: r#"{"type":"object","properties":{"command":{"type":"string","description":"Commande à exécuter"}},"required":["command"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'command' manquant".to_string())?;

            if let Some(reason) = check_safety(command) {
                return Err(format!(
                    "Commande bloquée par le garde-fou Tacet : {reason}"
                ));
            }

            let mut cmd = if cfg!(windows) {
                let mut c = Command::new("powershell");
                c.args(["-NoProfile", "-Command", command]);
                c
            } else {
                let mut c = Command::new("sh");
                c.args(["-c", command]);
                c
            };

            let output = timeout(Duration::from_secs(10), cmd.output())
                .await
                .map_err(|_| "Timeout dépassé (10s)".to_string())?
                .map_err(|e| format!("Impossible de lancer le shell: {e}"))?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let code = output.status.code().unwrap_or(-1);

            let mut combined = format!("[exit={code}]\n");
            if !stdout.trim().is_empty() {
                combined.push_str(stdout.trim());
            }
            if !stderr.trim().is_empty() {
                if !stdout.trim().is_empty() {
                    combined.push('\n');
                }
                combined.push_str("[stderr] ");
                combined.push_str(stderr.trim());
            }
            Ok(combined)
        })
    }
}

/// Garde-fou simple contre les commandes destructrices évidentes.
pub fn check_safety(command: &str) -> Option<&'static str> {
    let low = command.to_lowercase();
    let blocked = [
        ("rm -rf /", "suppression racine interdite"),
        ("format ", "formatage disque interdit"),
        ("shutdown", "extinction système interdite"),
        ("restart-computer", "redémarrage système interdit"),
        ("stop-computer", "extinction système interdite"),
        (
            "remove-item -recurse -force c:\\",
            "suppression récursive C:\\ interdite",
        ),
        ("del /f /s /q c:\\", "suppression récursive C:\\ interdite"),
    ];
    for (pattern, reason) in blocked {
        if low.contains(pattern) {
            return Some(reason);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::check_safety;

    #[test]
    fn safety_guard_blocks_destructive_commands() {
        assert!(check_safety("rm -rf /").is_some());
        assert!(check_safety("Stop-Computer -Force").is_some());
        assert!(check_safety("git status").is_none());
    }
}
