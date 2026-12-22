//! `http_fetch` tool: downloads a web page and filters the HTML in pure Rust
//! (strips `<script>`, `<style>`, `<svg>`, comments and tags) to save
//! up to 95% of the tokens before the data reaches the LLM.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};

/// Hard cap on a single `http_fetch` response body.
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum number of redirects followed for a single `http_fetch` call.
pub const MAX_REDIRECTS: usize = 5;
/// Maximum accepted URL length.
pub const MAX_URL_BYTES: usize = 2048;
/// Per-call timeout for `http_fetch` (including redirects and body download).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_POLICY_ENTRIES: usize = 128;

/// Allow/deny policy loaded from a bounded JSON file (default path
/// `.tacet/tool-network.json`, or `TACET_TOOL_NETWORK_POLICY` when set).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NetworkPolicy {
    pub allow_hosts: Vec<String>,
    pub allow_cidrs: Vec<String>,
    pub deny_hosts: Vec<String>,
    pub deny_cidrs: Vec<String>,
}

impl NetworkPolicy {
    /// Loads and validates a policy file. A missing file returns `Ok(None)`.
    pub fn from_file(path: &Path) -> Result<Option<Self>, String> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Self::from_json_str(&raw).map(Some),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!(
                "Failed to read tool network policy '{}': {err}",
                path.display()
            )),
        }
    }

    /// Parses and validates a policy from raw JSON, rejecting malformed or
    /// unknown fields and unbounded lists.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let mut policy: Self =
            serde_json::from_str(raw).map_err(|e| format!("Invalid tool network policy: {e}"))?;
        validate_host_list("allow_hosts", &mut policy.allow_hosts)?;
        validate_host_list("deny_hosts", &mut policy.deny_hosts)?;
        validate_cidr_list("allow_cidrs", &policy.allow_cidrs)?;
        validate_cidr_list("deny_cidrs", &policy.deny_cidrs)?;
        Ok(policy)
    }

    /// Loads the process policy: `TACET_TOOL_NETWORK_POLICY` if set (must
    /// exist), otherwise `.tacet/tool-network.json` if present, else default deny.
    pub fn load_default() -> Result<Self, String> {
        if let Some(path) = std::env::var_os("TACET_TOOL_NETWORK_POLICY").filter(|p| !p.is_empty())
        {
            let path = PathBuf::from(path);
            return Self::from_file(&path)?.ok_or_else(|| {
                format!(
                    "Tool network policy file '{}' selected by TACET_TOOL_NETWORK_POLICY not found",
                    path.display()
                )
            });
        }
        Ok(Self::from_file(Path::new(".tacet/tool-network.json"))?.unwrap_or_default())
    }

    /// Checks the URL shape and that every resolved address is authorized.
    pub async fn authorize_url(&self, url: &Url) -> Result<String, String> {
        validate_url_parts(url)?;
        let host = normalized_url_host(url)?;
        let port = url.port_or_known_default().unwrap_or(80);
        let addresses = resolve_host(&host, port).await?;
        for ip in addresses {
            self.authorize_ip(&host, ip)?;
        }
        Ok(host)
    }

    /// Authorizes one resolved IP for `host`. Restricted ranges are denied
    /// unless explicitly listed in `allow_hosts` or `allow_cidrs`; explicit
    /// deny entries always win.
    pub fn authorize_ip(&self, host: &str, ip: IpAddr) -> Result<(), String> {
        let host = normalize_host_entry(host)?;
        let ip = canonical_ip(ip);
        let denied = self.deny_hosts.iter().any(|entry| entry == &host)
            || self
                .deny_cidrs
                .iter()
                .filter_map(|entry| parse_cidr(entry).ok())
                .any(|cidr| cidr_contains(cidr, ip));
        if denied {
            return Err(format!(
                "Accès réseau bloqué par la politique pour l'hôte '{host}'"
            ));
        }
        if !is_restricted_ip(ip) {
            return Ok(());
        }
        let allowed = self.allow_hosts.iter().any(|entry| entry == &host)
            || self
                .allow_cidrs
                .iter()
                .filter_map(|entry| parse_cidr(entry).ok())
                .any(|cidr| cidr_contains(cidr, ip));
        if allowed {
            Ok(())
        } else {
            Err(format!(
                "Accès réseau bloqué vers '{host}' (adresse restreinte {ip})"
            ))
        }
    }
}

pub struct HttpFetchTool {
    client: Result<reqwest::Client, String>,
    policy: Result<NetworkPolicy, String>,
}

impl HttpFetchTool {
    /// Builds the tool with an explicit in-memory policy.
    pub fn new(policy: NetworkPolicy) -> Self {
        Self {
            client: build_http_client(),
            policy: Ok(policy),
        }
    }

    /// Builds the tool from a policy file path (missing file means default deny).
    pub fn with_policy_path(path: &Path) -> Result<Self, String> {
        let policy = NetworkPolicy::from_file(path)?.unwrap_or_default();
        Ok(Self::new(policy))
    }

    /// Fetches and filters `raw_url` under the configured policy and limits.
    pub async fn fetch(&self, raw_url: &str) -> Result<String, String> {
        let client = self.client.as_ref().map_err(|e| e.clone())?;
        let policy = self.policy.as_ref().map_err(|e| e.clone())?;
        tokio::time::timeout(FETCH_TIMEOUT, fetch_inner(client, policy, raw_url))
            .await
            .map_err(|_| {
                format!(
                    "Timeout HTTP dépassé ({}s) pour la requête",
                    FETCH_TIMEOUT.as_secs()
                )
            })?
    }
}

impl Default for HttpFetchTool {
    fn default() -> Self {
        Self {
            client: build_http_client(),
            policy: NetworkPolicy::load_default(),
        }
    }
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FETCH_TIMEOUT)
        .user_agent("Tacet/0.1 (Rust autonomous harness)")
        .build()
        .map_err(|e| format!("Impossible d'initialiser le client HTTP: {e}"))
}

impl Tool for HttpFetchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "http_fetch",
            short_description: "Fetch HTTP(S) URL as clean text.",
            parameters_json_schema: r#"{"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}"#,
        }
    }

    fn is_network_tool(&self) -> bool {
        true
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'url' manquant".to_string())?;
            self.fetch(url).await
        })
    }
}

async fn fetch_inner(
    client: &reqwest::Client,
    policy: &NetworkPolicy,
    raw_url: &str,
) -> Result<String, String> {
    let mut current = parse_http_url(raw_url)?;
    let mut redirects = 0usize;
    loop {
        policy.authorize_url(&current).await?;
        let safe = safe_url(&current);
        let resp = client
            .get(current.clone())
            .send()
            .await
            .map_err(|e| format!("Erreur réseau GET {safe}: {}", e.without_url()))?;
        let status = resp.status();

        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    format!("Redirection HTTP {status} sans en-tête Location pour {safe}")
                })?;
            if redirects >= MAX_REDIRECTS {
                return Err(format!(
                    "Trop de redirections HTTP (max {MAX_REDIRECTS}) pour {safe}"
                ));
            }
            let next = current
                .join(location)
                .map_err(|_| format!("Cible de redirection invalide pour {safe}"))?;
            current = parse_http_url(next.as_str())?;
            redirects += 1;
            continue;
        }

        if !status.is_success() {
            return Err(format!("HTTP {status} pour {safe}"));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        if let Some(len) = resp.content_length() {
            if len > MAX_RESPONSE_BYTES as u64 {
                return Err(format!(
                    "Réponse HTTP trop volumineuse (> {MAX_RESPONSE_BYTES} octets) pour {safe}"
                ));
            }
        }

        let mut resp = resp;
        let mut body_bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Erreur lecture corps HTTP: {}", e.without_url()))?
        {
            if body_bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(format!(
                    "Réponse HTTP trop volumineuse (> {MAX_RESPONSE_BYTES} octets) pour {safe}"
                ));
            }
            body_bytes.extend_from_slice(&chunk);
        }
        let body = String::from_utf8_lossy(&body_bytes);

        let cleaned = if content_type.contains("html") || body.trim_start().starts_with('<') {
            strip_html_to_text(&body)
        } else {
            body.into_owned()
        };

        return Ok(format!("[HTTP {status}]\n{cleaned}"));
    }
}

/// Parses an `http(s)` URL and rejects embedded credentials and oversized URLs.
pub fn parse_http_url(raw: &str) -> Result<Url, String> {
    if raw.len() > MAX_URL_BYTES {
        return Err(format!("URL trop longue (max {MAX_URL_BYTES} octets)"));
    }
    let url = Url::parse(raw).map_err(|_| "URL invalide".to_string())?;
    validate_url_parts(&url)?;
    Ok(url)
}

fn validate_url_parts(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Seules les URLs http:// ou https:// sont autorisées.".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs avec identifiants embarqués refusées.".to_string());
    }
    if url.host_str().is_none() {
        return Err("URL sans hôte refusée.".to_string());
    }
    if url.as_str().len() > MAX_URL_BYTES {
        return Err(format!("URL trop longue (max {MAX_URL_BYTES} octets)"));
    }
    Ok(())
}

/// Returns a log-safe URL with credentials, query and fragment stripped.
fn safe_url(url: &Url) -> String {
    let mut safe = url.clone();
    let _ = safe.set_username("");
    let _ = safe.set_password(None);
    safe.set_query(None);
    safe.set_fragment(None);
    safe.to_string()
}

fn normalized_url_host(url: &Url) -> Result<String, String> {
    let host = url
        .host_str()
        .ok_or_else(|| "URL sans hôte refusée.".to_string())?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    normalize_host_entry(host).map_err(|_| "Hôte URL invalide".to_string())
}

async fn resolve_host(host: &str, port: u16) -> Result<Vec<IpAddr>, String> {
    if host == "localhost" || host.ends_with(".localhost") {
        return Ok(vec![
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    let mut addresses: Vec<IpAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| format!("Résolution DNS impossible pour '{host}'"))?
        .map(|addr| addr.ip())
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    if addresses.is_empty() {
        return Err(format!("Aucune adresse résolue pour '{host}'"));
    }
    Ok(addresses)
}

fn normalize_host_entry(entry: &str) -> Result<String, String> {
    if entry.is_empty() || entry.len() > 253 || entry.trim() != entry {
        return Err(format!("Invalid host '{entry}'"));
    }
    if entry.chars().any(|c| {
        c.is_control() || c.is_whitespace() || matches!(c, '/' | '@' | '\\' | '?' | '#' | '[' | ']')
    }) {
        return Err(format!("Invalid host '{entry}'"));
    }
    if let Ok(ip) = entry.parse::<IpAddr>() {
        return Ok(canonical_ip(ip).to_string());
    }
    let host = entry.trim_end_matches('.');
    if host.is_empty() || host.len() > 253 {
        return Err(format!("Invalid host '{entry}'"));
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(format!("Invalid host '{entry}'"));
        }
    }
    Ok(host.to_ascii_lowercase())
}

fn validate_host_list(label: &str, list: &mut [String]) -> Result<(), String> {
    if list.len() > MAX_POLICY_ENTRIES {
        return Err(format!(
            "Tool network policy field '{label}' exceeds {MAX_POLICY_ENTRIES} entries"
        ));
    }
    for entry in list.iter_mut() {
        *entry = normalize_host_entry(entry)
            .map_err(|e| format!("Tool network policy field '{label}': {e}"))?;
    }
    Ok(())
}

fn validate_cidr_list(label: &str, list: &[String]) -> Result<(), String> {
    if list.len() > MAX_POLICY_ENTRIES {
        return Err(format!(
            "Tool network policy field '{label}' exceeds {MAX_POLICY_ENTRIES} entries"
        ));
    }
    for entry in list {
        parse_cidr(entry).map_err(|e| format!("Tool network policy field '{label}': {e}"))?;
    }
    Ok(())
}

fn parse_cidr(raw: &str) -> Result<(IpAddr, u8), String> {
    if raw.is_empty() || raw.trim() != raw || raw.len() > 64 {
        return Err(format!("Invalid CIDR '{raw}'"));
    }
    let (addr_part, prefix_part) = match raw.split_once('/') {
        Some((addr, prefix)) => (addr, Some(prefix)),
        None => (raw, None),
    };
    let addr = canonical_ip(
        addr_part
            .parse::<IpAddr>()
            .map_err(|_| format!("Invalid CIDR '{raw}'"))?,
    );
    let max_prefix = if addr.is_ipv4() { 32 } else { 128 };
    let prefix = match prefix_part {
        Some(part) => part
            .parse::<u8>()
            .map_err(|_| format!("Invalid CIDR '{raw}'"))?,
        None => max_prefix,
    };
    if prefix > max_prefix {
        return Err(format!("Invalid CIDR '{raw}'"));
    }
    Ok((addr, prefix))
}

fn cidr_contains((cidr_addr, prefix): (IpAddr, u8), ip: IpAddr) -> bool {
    match (cidr_addr, canonical_ip(ip)) {
        (IpAddr::V4(net), IpAddr::V4(ip)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(net) & mask) == (u32::from(ip) & mask)
        }
        (IpAddr::V6(net), IpAddr::V6(ip)) => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(net) & mask) == (u128::from(ip) & mask)
        }
        _ => false,
    }
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let segments = v6.segments();
            if segments[..6].iter().all(|s| *s == 0) && !(segments[6] == 0 && segments[7] <= 1) {
                let v4 = Ipv4Addr::from(((segments[6] as u32) << 16) | segments[7] as u32);
                return IpAddr::V4(v4);
            }
            IpAddr::V6(v6)
        }
        other => other,
    }
}

/// Returns true for SSRF-sensitive address ranges: loopback, private,
/// link-local/metadata, multicast, unspecified and reserved ranges.
pub fn is_restricted_ip(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => is_restricted_ipv4(v4),
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfec0
        }
    }
}

fn is_restricted_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && matches!(b, 18 | 19))
        || a >= 240
}

/// Ultra-fast HTML -> text cleaner in pure Rust (0 external dependency).
pub fn strip_html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 4);
    let bytes = html.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
            }

            // Noisy blocks to skip entirely: <script>, <style>, <noscript>, <svg>
            if let Some(skip_to) = skip_noisy_block(html, i) {
                i = skip_to;
                continue;
            }

            // Line break on common block tags
            let rest = &html[i + 1..];
            if let Some(gt) = rest.find('>') {
                let tag_raw = rest[..gt].trim();
                let tag_name = tag_raw
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag_name.as_str(),
                    "p" | "div"
                        | "br"
                        | "li"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "tr"
                        | "section"
                        | "article"
                ) && !out.ends_with('\n')
                {
                    out.push('\n');
                }
                i += 1 + gt + 1;
                continue;
            }
        }

        // Regular UTF-8 character
        if let Some(ch) = html[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    // Fast decoding of the most common HTML entities + whitespace normalization
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");

    let mut compact_lines = Vec::new();
    for line in decoded.lines() {
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            compact_lines.push(collapsed);
        }
    }
    compact_lines.join("\n")
}

fn skip_noisy_block(html: &str, start: usize) -> Option<usize> {
    let rest = &html.as_bytes()[start..];
    const NOISY_TAGS: [(&[u8], &[u8]); 4] = [
        (b"<script", b"</script>"),
        (b"<style", b"</style>"),
        (b"<noscript", b"</noscript>"),
        (b"<svg", b"</svg>"),
    ];

    for (open, close) in NOISY_TAGS {
        if rest.len() > open.len() && rest[..open.len()].eq_ignore_ascii_case(open) {
            let after_open = rest[open.len()];
            if matches!(after_open, b'>' | b' ' | b'\t' | b'\n' | b'\r') {
                if let Some(pos) = find_ascii_case_insensitive(&rest[open.len()..], close) {
                    return Some(start + open.len() + pos + close.len());
                }
                return Some(html.len());
            }
        }
    }
    None
}

/// Case-insensitive ASCII search in O(N) with 0 allocation.
fn find_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::strip_html_to_text;

    #[test]
    fn html_stripper_removes_scripts_styles_and_tags() {
        let noisy = r#"
            <html>
                <head>
                    <style>body { color: red; font-size: 14px; }</style>
                    <script>console.log("tracking noise");</script>
                </head>
                <body>
                    <!-- commentaire -->
                    <h1>Example Domain</h1>
                    <p>Hello &amp; welcome to <b>Tacet</b>.</p>
                </body>
            </html>
        "#;
        let clean = strip_html_to_text(noisy);
        assert!(clean.contains("Example Domain"));
        assert!(clean.contains("Hello & welcome to Tacet."));
        assert!(!clean.contains("console.log"));
        assert!(!clean.contains("color: red"));
        assert!(!clean.contains("commentaire"));
    }

    #[test]
    fn html_stripper_handles_large_noisy_html_linearly() {
        let mut big_html = String::from("<html><body><h1>Title</h1>");
        for i in 0..150 {
            big_html.push_str("<SCRIPT type=\"text/javascript\">");
            big_html.push_str(&"var x = 1234567890;".repeat(60));
            big_html.push_str("</SCRIPT>");
            big_html.push_str(&format!("<p>Paragraph {i}</p>"));
        }
        big_html.push_str("</body></html>");

        let start = std::time::Instant::now();
        let clean = strip_html_to_text(&big_html);
        let elapsed_ms = start.elapsed().as_millis();

        assert!(clean.contains("Title"));
        assert!(clean.contains("Paragraph 149"));
        assert!(!clean.contains("1234567890"));
        assert!(
            elapsed_ms < 200,
            "expected linear-time HTML stripping (<200ms), got {elapsed_ms}ms"
        );
    }
}
