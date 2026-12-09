//! Outil `http_fetch` : télécharge une page web et filtre le HTML en Rust pur
//! (supprime `<script>`, `<style>`, `<svg>`, commentaires et balises) pour économiser
//! jusqu'à 95 % des tokens avant que la donnée n'atteigne le LLM.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};

pub struct HttpFetchTool {
    client: reqwest::Client,
}

impl Default for HttpFetchTool {
    fn default() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("Tacet/0.1 (Rust autonomous harness)")
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { client }
    }
}

impl Tool for HttpFetchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "http_fetch",
            short_description: "Télécharge une URL HTTP/HTTPS et extrait son texte propre (sans bruit HTML/JS/CSS).",
            parameters_json_schema: r#"{"type":"object","properties":{"url":{"type":"string","description":"URL complète (http:// ou https://)"}},"required":["url"]}"#,
        }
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

            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err("Seules les URLs http:// ou https:// sont autorisées.".to_string());
            }

            let resp = self
                .client
                .get(url)
                .send()
                .await
                .map_err(|e| format!("Erreur réseau GET {url}: {e}"))?;

            let status = resp.status();
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_lowercase();

            let body = resp
                .text()
                .await
                .map_err(|e| format!("Erreur lecture corps HTTP: {e}"))?;

            if !status.is_success() {
                return Err(format!("HTTP {status} pour {url}"));
            }

            let raw_len = body.chars().count();
            let cleaned = if content_type.contains("html") || body.trim_start().starts_with('<') {
                strip_html_to_text(&body)
            } else {
                body
            };
            let clean_len = cleaned.chars().count();

            Ok(format!(
                "[HTTP {status} | HTML->Texte Rust: {raw_len} -> {clean_len} chars]\n{cleaned}"
            ))
        })
    }
}

/// Nettoyeur HTML -> texte ultra-rapide en Rust pur (0 dépendance externe).
pub fn strip_html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 4);
    let bytes = html.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Commentaire HTML <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
            }

            // Blocs bruyants à ignorer intégralement : <script>, <style>, <noscript>, <svg>
            if let Some(skip_to) = skip_noisy_block(html, i) {
                i = skip_to;
                continue;
            }

            // Saut de ligne sur les balises de bloc courantes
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

        // Caractère UTF-8 normal
        if let Some(ch) = html[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    // Décodage rapide des entités HTML les plus fréquentes + normalisation des espaces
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
    let lower_prefix: String = html[start..]
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    for tag in ["script", "style", "noscript", "svg"] {
        let open = format!("<{tag}");
        if lower_prefix.starts_with(&open) {
            let after_open = html[start + open.len()..].chars().next();
            if matches!(after_open, Some('>' | ' ' | '\t' | '\n' | '\r')) {
                let close = format!("</{tag}>");
                let lower_rest = html[start..].to_ascii_lowercase();
                if let Some(pos) = lower_rest.find(&close) {
                    return Some(start + pos + close.len());
                }
                return Some(html.len());
            }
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
}
