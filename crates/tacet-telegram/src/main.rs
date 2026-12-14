use std::env;
use std::fs;
use std::path::Path;

use serde_json::json;
use tacet_telegram::{TelegramConfig, TelegramGateway};

#[tokio::main]
async fn main() {
    load_dotenv();
    let config = match TelegramConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            log_failure("config_error", err.code());
            std::process::exit(1);
        }
    };
    let gateway = match TelegramGateway::new(config) {
        Ok(gateway) => gateway,
        Err(err) => {
            log_failure("gateway_init_failed", err.code());
            std::process::exit(1);
        }
    };
    if let Err(err) = gateway.run().await {
        log_failure("gateway_failed", err.code());
        std::process::exit(1);
    }
}

fn log_failure(event: &str, code: &str) {
    eprintln!(
        "{}",
        json!({"level": "error", "event": event, "code": code})
    );
}

fn load_dotenv() {
    let candidates = [Path::new(".env"), Path::new("../../.env")];
    for path in candidates {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = value.trim().trim_matches('"').trim_matches('\'');
                    if env::var(key).is_err() {
                        env::set_var(key, value);
                    }
                }
            }
            break;
        }
    }
}
