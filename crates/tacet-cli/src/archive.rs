//! Bounded archive search and session summary commands reusing `tacet-store`.

use std::fmt::Write as _;

use serde_json::{json, Value};
use tacet_store::{
    ArchiveSearchMatch, ArchiveSearchQuery, SessionDigest, Store, DEFAULT_ARCHIVE_SEARCH_LIMIT,
    DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS, DEFAULT_SESSION_SUMMARY_CHARS,
    MAX_ARCHIVE_SEARCH_RESULTS, MAX_ARCHIVE_SEARCH_SNIPPET_CHARS, MAX_SESSION_SUMMARY_CHARS,
};

use crate::session;

const SCHEMA_VERSION: u32 = 1;
const MAX_SESSION_ID_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchOptions {
    pub text: String,
    pub session_id: Option<String>,
    pub created_at_from: Option<i64>,
    pub created_at_to: Option<i64>,
    pub limit: usize,
    pub snippet_chars: usize,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SummaryOptions {
    pub session_id: String,
    pub max_chars: usize,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ArchiveCommand {
    Search(SearchOptions),
    Summary(SummaryOptions),
}

pub(crate) fn usage() -> String {
    format!(
        "Usage: tacet archive <search|summary> [OPTIONS]\n\n\
  tacet archive search [QUERY] [--session <id>] [--from <ts>] [--to <ts>]\n\
                       [--limit <N>] [--snippet-chars <N>] [--json]\n\
    Search archived turns case-insensitively (literal substring, empty lists\n\
    the newest turns). --limit defaults to {DEFAULT_ARCHIVE_SEARCH_LIMIT} and is\n\
    clamped to {MAX_ARCHIVE_SEARCH_RESULTS}; --snippet-chars defaults to\n\
    {DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS} and is clamped to {MAX_ARCHIVE_SEARCH_SNIPPET_CHARS}.\n\
    --from/--to are inclusive Unix timestamps. Output is bounded metadata\n\
    snippets only, never raw archived payloads.\n\n\
  tacet archive summary <session_id> [--max-chars <N>] [--json]\n\
    Print a deterministic, bounded summary of one session's permanent messages.\n\
    --max-chars defaults to {DEFAULT_SESSION_SUMMARY_CHARS} and is clamped to\n\
    {MAX_SESSION_SUMMARY_CHARS}.\n\n\
  --json          Print a stable JSON report on stdout\n\
  -h, --help      Show this help\n\n\
Reads the SQLite session store from TACET_DB_PATH (default .tacet/tacet.sqlite).\n\
Unknown options or subcommands print this usage and exit non-zero."
    )
}

pub(crate) fn print_help() {
    println!("{}", usage());
}

fn parse_usize(value: &str, flag: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("invalid {flag} `{value}`: expected a non-negative integer"))
}

fn parse_timestamp(value: &str, flag: &str) -> Result<i64, String> {
    value
        .parse::<i64>()
        .map_err(|_| format!("invalid {flag} `{value}`: expected an integer Unix timestamp"))
}

fn validate_session_id(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_SESSION_ID_BYTES || value.chars().any(char::is_control)
    {
        return Err("session id must be non-empty, bounded and free of control characters".into());
    }
    Ok(())
}

fn option_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str, String> {
    args.get(index + 1)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} expects a value"))
}

pub(crate) fn parse_args(args: &[String]) -> Result<ArchiveCommand, String> {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return Err("missing subcommand (expected `search` or `summary`)".to_string());
    };
    match subcommand {
        "search" => parse_search_args(&args[1..]),
        "summary" => parse_summary_args(&args[1..]),
        other => Err(format!(
            "unknown archive subcommand `{other}` (expected `search` or `summary`)"
        )),
    }
}

fn parse_search_args(args: &[String]) -> Result<ArchiveCommand, String> {
    let mut options = SearchOptions {
        text: String::new(),
        session_id: None,
        created_at_from: None,
        created_at_to: None,
        limit: DEFAULT_ARCHIVE_SEARCH_LIMIT,
        snippet_chars: DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS,
        json: false,
    };
    let mut positional = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {
                options.json = true;
                index += 1;
            }
            "--session" => {
                let value = option_value(args, index, "--session")?;
                validate_session_id(value)?;
                options.session_id = Some(value.to_string());
                index += 2;
            }
            "--from" => {
                let value = option_value(args, index, "--from")?;
                options.created_at_from = Some(parse_timestamp(value, "--from")?);
                index += 2;
            }
            "--to" => {
                let value = option_value(args, index, "--to")?;
                options.created_at_to = Some(parse_timestamp(value, "--to")?);
                index += 2;
            }
            "--limit" => {
                let value = option_value(args, index, "--limit")?;
                options.limit = parse_usize(value, "--limit")?.min(MAX_ARCHIVE_SEARCH_RESULTS);
                index += 2;
            }
            "--snippet-chars" => {
                let value = option_value(args, index, "--snippet-chars")?;
                options.snippet_chars =
                    parse_usize(value, "--snippet-chars")?.min(MAX_ARCHIVE_SEARCH_SNIPPET_CHARS);
                index += 2;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown search option `{value}`"));
            }
            value => {
                positional.push(value);
                index += 1;
            }
        }
    }
    if let (Some(from), Some(to)) = (options.created_at_from, options.created_at_to) {
        if from > to {
            return Err("--from must not exceed --to".to_string());
        }
    }
    options.text = positional.join(" ");
    Ok(ArchiveCommand::Search(options))
}

fn parse_summary_args(args: &[String]) -> Result<ArchiveCommand, String> {
    let mut max_chars = DEFAULT_SESSION_SUMMARY_CHARS;
    let mut json = false;
    let mut session_id = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => {
                json = true;
                index += 1;
            }
            "--max-chars" => {
                let value = option_value(args, index, "--max-chars")?;
                max_chars = parse_usize(value, "--max-chars")?.min(MAX_SESSION_SUMMARY_CHARS);
                index += 2;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown summary option `{value}`"));
            }
            value => {
                if session_id.is_some() {
                    return Err(format!("unexpected argument `{value}`"));
                }
                validate_session_id(value)?;
                session_id = Some(value.to_string());
                index += 1;
            }
        }
    }
    let session_id = session_id.ok_or_else(|| {
        "missing session id (usage: tacet archive summary <session_id>)".to_string()
    })?;
    Ok(ArchiveCommand::Summary(SummaryOptions {
        session_id,
        max_chars,
        json,
    }))
}

fn bounded_session_label(raw: &str) -> String {
    let label: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_SESSION_ID_BYTES)
        .collect();
    if label.is_empty() {
        "(unnamed)".to_string()
    } else {
        label
    }
}

fn print_json(value: &Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|err| err.to_string())?
    );
    Ok(())
}

fn run_search(store: &Store, options: &SearchOptions) -> Result<(), String> {
    let query = ArchiveSearchQuery {
        session_id: options.session_id.as_deref(),
        created_at_from: options.created_at_from,
        created_at_to: options.created_at_to,
        text: &options.text,
        limit: options.limit.min(MAX_ARCHIVE_SEARCH_RESULTS),
        snippet_chars: options.snippet_chars.min(MAX_ARCHIVE_SEARCH_SNIPPET_CHARS),
    };
    let matches = store
        .search_archive(&query)
        .map_err(|err| format!("archive search failed: {err}"))?;
    let matches_json: Vec<Value> = matches
        .iter()
        .map(|hit| {
            json!({
                "session_id": hit.session_id,
                "turn_index": hit.turn_index,
                "created_at": hit.created_at,
                "snippet": hit.snippet,
            })
        })
        .collect();
    if options.json {
        return print_json(&json!({
            "schema_version": SCHEMA_VERSION,
            "text": options.text,
            "session_id": options.session_id,
            "created_at_from": options.created_at_from,
            "created_at_to": options.created_at_to,
            "limit": query.limit,
            "snippet_chars": query.snippet_chars,
            "count": matches.len(),
            "matches": matches_json,
        }));
    }
    let mut out = format!(
        "Archive search: {} match(es) (limit={}, snippet_chars={})\n",
        matches.len(),
        query.limit,
        query.snippet_chars
    );
    for hit in &matches {
        let ArchiveSearchMatch {
            session_id: raw_session,
            turn_index,
            created_at,
            snippet,
        } = hit;
        let label = bounded_session_label(raw_session);
        let _ = writeln!(
            out,
            "- session {label} turn {turn_index} (created_at={created_at})\n  {snippet}"
        );
    }
    print!("{out}");
    Ok(())
}

fn run_summary(store: &Store, options: &SummaryOptions) -> Result<(), String> {
    let digest = store
        .summarize_session(&options.session_id, options.max_chars)
        .map_err(|err| format!("session summary failed: {err}"))?;
    let max_chars = options.max_chars.min(MAX_SESSION_SUMMARY_CHARS);
    let SessionDigest {
        session_id: raw_session,
        message_count,
        system_messages,
        user_messages,
        assistant_messages,
        included_messages,
        omitted_messages,
        truncated,
        text,
    } = digest;
    if options.json {
        return print_json(&json!({
            "schema_version": SCHEMA_VERSION,
            "session_id": raw_session,
            "max_chars": max_chars,
            "message_count": message_count,
            "system_messages": system_messages,
            "user_messages": user_messages,
            "assistant_messages": assistant_messages,
            "included_messages": included_messages,
            "omitted_messages": omitted_messages,
            "truncated": truncated,
            "text": text,
        }));
    }
    let label = bounded_session_label(&raw_session);
    let summary = format!(
        "Session {label}: {message_count} messages (system={system_messages}, user={user_messages}, assistant={assistant_messages})\n\
         Included: {included_messages} | Omitted: {omitted_messages} | Truncated: {}\n\n{text}",
        if truncated { "yes" } else { "no" }
    );
    println!("{summary}");
    Ok(())
}

fn open_store() -> Result<Store, String> {
    let path = session::database_path();
    if !path.exists() {
        return Err("session database not found".to_string());
    }
    session::open_session_store(&path).map_err(|err| format!("cannot open session database: {err}"))
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let command = parse_args(args)?;
    let store = open_store()?;
    match command {
        ArchiveCommand::Search(options) => run_search(&store, &options),
        ArchiveCommand::Summary(options) => run_summary(&store, &options),
    }
}

pub(crate) fn run(args: &[String]) -> i32 {
    if let Err(err) = run_inner(args) {
        eprintln!("Error: {err}");
        eprintln!("{}", usage());
        return 1;
    }
    0
}
