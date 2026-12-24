//! Built-in stdio JSON-RPC 2.0 MCP servers (`tacet mcp <files|email|calendar>`).
//!
//! Each subcommand runs as a standalone MCP server communicating over
//! newline-delimited JSON-RPC 2.0 on stdin/stdout, with bounded responses,
//! strict path confinement (for `files`), and environment-based secrets
//! (never CLI argv).

mod calendar;
mod email;
mod files;

use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_REQUEST_LINE_BYTES: usize = 1024 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;

pub(crate) fn usage() -> &'static str {
    "Usage: tacet mcp <files|email|calendar> [OPTIONS]\n\n\
  tacet mcp files --root <dir> [--read-only-default]\n\
    Offline local-files MCP server confined strictly to <dir>.\n\n\
  tacet mcp email [--imap-host <host>] [--smtp-host <host>] [--account <addr>] [--maildir <dir>] [--read-only-default]\n\
    Email MCP server (IMAP/SMTP or local Maildir). Reads token from env TACET_EMAIL_TOKEN.\n\n\
  tacet mcp calendar [--caldav-url <url>] [--ics <path>] [--timezone <tz>] [--read-only-default]\n\
    Calendar MCP server (CalDAV/ICS or local .ics file/dir). Reads token from env TACET_CALENDAR_TOKEN.\n\n\
  -h, --help      Show this help"
}

pub(crate) fn print_help() {
    println!("{}", usage());
}

pub(crate) async fn run(args: &[String]) -> i32 {
    let result = match args.first().map(String::as_str) {
        Some("files") => files::run(&args[1..]),
        Some("email") => email::run(&args[1..]).await,
        Some("calendar") => calendar::run(&args[1..]).await,
        Some(other) => Err(format!(
            "unknown mcp server `{}` (expected `files`, `email`, or `calendar`)\nTry `tacet mcp --help`",
            bounded_arg(other)
        )),
        None => Err(
            "missing mcp server name (expected `files`, `email`, or `calendar`)\nTry `tacet mcp --help`"
                .to_string(),
        ),
    };
    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Erreur : {err}");
            1
        }
    }
}

pub(crate) fn bounded_arg(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(80)
        .collect()
}

pub(crate) fn truncate_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

pub(crate) fn tool_spec(name: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
    })
}

pub(crate) fn text_result(text: String, max_bytes: usize) -> Value {
    let (bounded, truncated) = truncate_utf8(&text, max_bytes);
    let final_text = if truncated {
        format!("{bounded}\n...[truncated at {max_bytes} bytes]")
    } else {
        bounded
    };
    json!({
        "content": [
            {
                "type": "text",
                "text": final_text,
            }
        ]
    })
}

pub(crate) fn error_result(message: String) -> Value {
    let (bounded, _) = truncate_utf8(&message, 4096);
    json!({
        "isError": true,
        "content": [
            {
                "type": "text",
                "text": bounded,
            }
        ]
    })
}

pub(crate) fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

pub(crate) fn json_rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

pub(crate) fn write_response(stdout: &mut impl Write, payload: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(payload)
        .map_err(|err| format!("failed to serialize JSON-RPC response: {err}"))?;
    line.push('\n');
    stdout
        .write_all(line.as_bytes())
        .map_err(|err| format!("failed to write MCP stdout: {err}"))?;
    stdout
        .flush()
        .map_err(|err| format!("failed to flush MCP stdout: {err}"))
}

pub(crate) fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if total == 0 {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes {
                reader.consume(take);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "JSON-RPC request line exceeds maximum allowed size",
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if total + len > max_bytes {
            reader.consume(len);
            // Drain through the next newline so the remainder of the oversized
            // line is never parsed as a subsequent JSON-RPC request.
            loop {
                let rest = reader.fill_buf()?;
                if rest.is_empty() {
                    break;
                }
                if let Some(pos) = rest.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    break;
                }
                let rlen = rest.len();
                reader.consume(rlen);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON-RPC request line exceeds maximum allowed size",
            ));
        }
        buf.extend_from_slice(available);
        total += len;
        reader.consume(len);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// Runs a synchronous stdio MCP JSON-RPC 2.0 loop.
pub(crate) fn run_stdio_sync<F>(
    server_name: &str,
    max_output_bytes: usize,
    tools: Vec<Value>,
    mut call_tool: F,
) -> Result<(), String>
where
    F: FnMut(&str, &Value) -> Result<String, String>,
{
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let stdout = io::stdout();
    let mut writer = stdout.lock();

    loop {
        let line = match read_bounded_line(&mut reader, MAX_REQUEST_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                let _ = write_response(
                    &mut writer,
                    &json_rpc_error(Value::Null, -32700, &format!("Parse error: {err}")),
                );
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(err) => {
                write_response(
                    &mut writer,
                    &json_rpc_error(Value::Null, -32700, &format!("Invalid JSON: {err}")),
                )?;
                continue;
            }
        };

        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            if let Some(id) = msg.get("id").cloned() {
                write_response(
                    &mut writer,
                    &json_rpc_error(id, -32600, "Invalid request: missing method"),
                )?;
            }
            continue;
        };

        // Notifications have no `id` and expect no response.
        let Some(id) = msg.get("id").cloned() else {
            continue;
        };

        let response = match method {
            "initialize" => json_rpc_ok(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": server_name,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
            "ping" => json_rpc_ok(id, json!({})),
            "tools/list" => json_rpc_ok(id, json!({ "tools": tools })),
            "tools/call" => {
                let params = msg.get("params").unwrap_or(&Value::Null);
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    write_response(
                        &mut writer,
                        &json_rpc_error(id, -32602, "tools/call requires string 'name'"),
                    )?;
                    continue;
                };
                let args = params.get("arguments").unwrap_or(&Value::Null);
                let result = match call_tool(name, args) {
                    Ok(output) => text_result(output, max_output_bytes),
                    Err(err) => error_result(err),
                };
                json_rpc_ok(id, result)
            }
            _ => json_rpc_error(id, -32601, "Method not found"),
        };

        write_response(&mut writer, &response)?;
    }

    Ok(())
}

/// Runs an async stdio MCP JSON-RPC 2.0 loop.
pub(crate) async fn run_stdio_async<F, Fut>(
    server_name: &str,
    max_output_bytes: usize,
    tools: Vec<Value>,
    mut call_tool: F,
) -> Result<(), String>
where
    F: FnMut(String, Value) -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let stdout = io::stdout();
    let mut writer = stdout.lock();

    loop {
        let line = match read_bounded_line(&mut reader, MAX_REQUEST_LINE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => {
                let _ = write_response(
                    &mut writer,
                    &json_rpc_error(Value::Null, -32700, &format!("Parse error: {err}")),
                );
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(err) => {
                write_response(
                    &mut writer,
                    &json_rpc_error(Value::Null, -32700, &format!("Invalid JSON: {err}")),
                )?;
                continue;
            }
        };

        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            if let Some(id) = msg.get("id").cloned() {
                write_response(
                    &mut writer,
                    &json_rpc_error(id, -32600, "Invalid request: missing method"),
                )?;
            }
            continue;
        };

        let Some(id) = msg.get("id").cloned() else {
            continue;
        };

        let response = match method {
            "initialize" => json_rpc_ok(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": server_name,
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
            "ping" => json_rpc_ok(id, json!({})),
            "tools/list" => json_rpc_ok(id, json!({ "tools": tools })),
            "tools/call" => {
                let params = msg.get("params").unwrap_or(&Value::Null);
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    write_response(
                        &mut writer,
                        &json_rpc_error(id, -32602, "tools/call requires string 'name'"),
                    )?;
                    continue;
                };
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let result = match call_tool(name.to_string(), args).await {
                    Ok(output) => text_result(output, max_output_bytes),
                    Err(err) => error_result(err),
                };
                json_rpc_ok(id, result)
            }
            _ => json_rpc_error(id, -32601, "Method not found"),
        };

        write_response(&mut writer, &response)?;
    }

    Ok(())
}

pub(crate) fn output_cap(default_cap: usize) -> usize {
    default_cap.min(DEFAULT_MAX_OUTPUT_BYTES)
}
