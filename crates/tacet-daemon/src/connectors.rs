//! Guided everyday connector templates and per-agent isolated activation.
//!
//! Each activation writes a dedicated MCP configuration file inside the
//! configured agent directory with owner-only permissions. Credentials are
//! never stored in the SQLite metadata, audit trail, API responses or SSE
//! events; the API only reports credential field names and status.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tacet_store::{ConnectorBinding, ConnectorBindingDraft, Store};
use tacet_tools::{load_mcp_config, McpConfig, McpNetworkPolicy, McpServerConfig};

use crate::config::MAX_AGENT_NAME_BYTES;
use crate::team::normalize_agent_name;

pub(crate) const MAX_CONNECTOR_NAME_BYTES: usize = 64;
pub(crate) const MAX_CONNECTOR_CONFIG_BYTES: usize = 2048;
pub(crate) const MAX_CONNECTOR_SECRET_BYTES: usize = 4096;
pub(crate) const MAX_CONNECTOR_CREDENTIAL_FIELDS: usize = 32;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConnectorFieldTemplate {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub required: bool,
    pub default_value: Option<&'static str>,
    pub placeholder: Option<&'static str>,
    pub options: &'static [&'static str],
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConnectorTemplate {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub network: &'static str,
    pub requires_credentials: bool,
    pub skill_filename: Option<&'static str>,
    pub fields: &'static [ConnectorFieldTemplate],
}

static EMAIL_FIELDS: &[ConnectorFieldTemplate] = &[
    ConnectorFieldTemplate {
        key: "command",
        label: "Binaire serveur MCP",
        kind: "text",
        required: true,
        default_value: Some("tacet"),
        placeholder: Some("tacet"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "imap_host",
        label: "Serveur IMAP",
        kind: "text",
        required: true,
        default_value: Some("imap.example.com"),
        placeholder: Some("imap.example.com"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "smtp_host",
        label: "Serveur SMTP",
        kind: "text",
        required: true,
        default_value: Some("smtp.example.com"),
        placeholder: Some("smtp.example.com"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "account",
        label: "Compte email",
        kind: "text",
        required: true,
        default_value: Some("assistant@example.com"),
        placeholder: Some("assistant@example.com"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "token",
        label: "Jeton d'application (secret)",
        kind: "secret",
        required: true,
        default_value: None,
        placeholder: Some("your_token_here"),
        options: &[],
    },
];

static CALENDAR_FIELDS: &[ConnectorFieldTemplate] = &[
    ConnectorFieldTemplate {
        key: "command",
        label: "Binaire serveur MCP",
        kind: "text",
        required: true,
        default_value: Some("tacet"),
        placeholder: Some("tacet"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "caldav_url",
        label: "URL CalDAV",
        kind: "text",
        required: true,
        default_value: Some("https://caldav.example.com/dav/assistant@example.com/"),
        placeholder: Some("https://caldav.example.com/dav/assistant@example.com/"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "timezone",
        label: "Fuseau horaire",
        kind: "text",
        required: true,
        default_value: Some("UTC"),
        placeholder: Some("UTC"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "token",
        label: "Jeton CalDAV (secret)",
        kind: "secret",
        required: true,
        default_value: None,
        placeholder: Some("your_token_here"),
        options: &[],
    },
];

static FILES_FIELDS: &[ConnectorFieldTemplate] = &[
    ConnectorFieldTemplate {
        key: "command",
        label: "Binaire serveur MCP",
        kind: "text",
        required: true,
        default_value: Some("tacet"),
        placeholder: Some("tacet"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "root",
        label: "Dossier partagé",
        kind: "text",
        required: true,
        default_value: Some("./documents"),
        placeholder: Some("./documents"),
        options: &[],
    },
];

static CUSTOM_FIELDS: &[ConnectorFieldTemplate] = &[
    ConnectorFieldTemplate {
        key: "command",
        label: "Binaire serveur MCP",
        kind: "text",
        required: true,
        default_value: None,
        placeholder: Some("my-mcp-server"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "args",
        label: "Arguments (un par ligne)",
        kind: "textarea",
        required: false,
        default_value: None,
        placeholder: Some("--verbose\n./workspace"),
        options: &[],
    },
    ConnectorFieldTemplate {
        key: "network",
        label: "Politique réseau",
        kind: "select",
        required: false,
        default_value: Some("none"),
        placeholder: None,
        options: &["none", "host"],
    },
    ConnectorFieldTemplate {
        key: "env",
        label: "Identifiants / variables secrètes (KEY=VALUE par ligne)",
        kind: "env_secret",
        required: false,
        default_value: None,
        placeholder: Some("MY_MCP_TOKEN=your_token_here"),
        options: &[],
    },
];

pub(crate) const CONNECTOR_TEMPLATES: &[ConnectorTemplate] = &[
    ConnectorTemplate {
        id: "email",
        name: "Email",
        description: "Triez, résumez et préparez vos emails (validation humaine avant envoi ou suppression).",
        network: "host",
        requires_credentials: true,
        skill_filename: Some("email-assistant.md"),
        fields: EMAIL_FIELDS,
    },
    ConnectorTemplate {
        id: "calendar",
        name: "Calendrier",
        description: "Briefings d'agenda et détection de conflits (validation humaine avant modification).",
        network: "host",
        requires_credentials: true,
        skill_filename: Some("calendar-assistant.md"),
        fields: CALENDAR_FIELDS,
    },
    ConnectorTemplate {
        id: "files",
        name: "Fichiers locaux",
        description: "Recherche, synthèse et rangement de fichiers locaux hors-ligne (bwrap --unshare-net).",
        network: "none",
        requires_credentials: false,
        skill_filename: Some("files-assistant.md"),
        fields: FILES_FIELDS,
    },
    ConnectorTemplate {
        id: "custom",
        name: "MCP personnalisé",
        description: "Branchez un serveur MCP stdio personnalisé avec des variables d'environnement isolées par agent.",
        network: "none",
        requires_credentials: false,
        skill_filename: None,
        fields: CUSTOM_FIELDS,
    },
];

const EMAIL_SKILL: &str = include_str!("../../../templates/connectors/email/email-assistant.md");
const CALENDAR_SKILL: &str =
    include_str!("../../../templates/connectors/calendar/calendar-assistant.md");
const FILES_SKILL: &str = include_str!("../../../templates/connectors/files/files-assistant.md");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivateConnectorRequest {
    pub template: String,
    #[serde(default)]
    pub name: Option<String>,
    pub agent: String,
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    #[serde(default)]
    pub credentials: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub(crate) enum ConnectorFailure {
    Invalid { code: &'static str, message: String },
    Store,
    Io,
}

impl ConnectorFailure {
    fn invalid(code: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid {
            code,
            message: message.into(),
        }
    }
}

type PreparedParts = (McpServerConfig, BTreeMap<String, String>, Vec<String>);

#[derive(Debug, Clone)]
pub(crate) struct PreparedActivation {
    pub template: &'static str,
    pub name: String,
    pub agent: String,
    pub network: &'static str,
    pub config_json: String,
    pub credential_fields: Vec<String>,
    pub server: McpServerConfig,
    pub skill: Option<(&'static str, &'static str)>,
}

pub(crate) fn find_template(id: &str) -> Result<&'static ConnectorTemplate, ConnectorFailure> {
    CONNECTOR_TEMPLATES
        .iter()
        .find(|template| template.id == id)
        .ok_or_else(|| {
            let available = CONNECTOR_TEMPLATES
                .iter()
                .map(|template| template.id)
                .collect::<Vec<_>>()
                .join(", ");
            ConnectorFailure::invalid(
                "unknown_template",
                format!("unknown connector template (available: {available})"),
            )
        })
}

fn validate_name(raw: Option<&str>, template: &str) -> Result<String, ConnectorFailure> {
    let candidate = raw.unwrap_or(template).trim();
    if candidate.is_empty() || candidate.len() > MAX_CONNECTOR_NAME_BYTES {
        return Err(ConnectorFailure::invalid(
            "invalid_connector_name",
            "connector name must be non-empty and bounded",
        ));
    }
    if !candidate.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
    }) {
        return Err(ConnectorFailure::invalid(
            "invalid_connector_name",
            "connector name must use lowercase letters, digits, dashes or underscores",
        ));
    }
    Ok(candidate.to_string())
}

fn validate_agent(raw: &str) -> Result<String, ConnectorFailure> {
    let name = normalize_agent_name(raw).map_err(|message| {
        ConnectorFailure::invalid("invalid_agent", format!("invalid 'agent': {message}"))
    })?;
    if name.len() > MAX_AGENT_NAME_BYTES {
        return Err(ConnectorFailure::invalid(
            "invalid_agent",
            "'agent' exceeds the configured name limit",
        ));
    }
    Ok(name)
}

fn validate_value(
    key: &str,
    value: &str,
    allow_empty: bool,
    max_bytes: usize,
    allow_newlines: bool,
) -> Result<String, ConnectorFailure> {
    let trimmed = value.trim();
    if trimmed.is_empty() && !allow_empty {
        return Err(ConnectorFailure::invalid(
            "missing_field",
            format!("field '{key}' must not be empty"),
        ));
    }
    if value.len() > max_bytes {
        return Err(ConnectorFailure::invalid(
            "invalid_config",
            format!("field '{key}' exceeds {max_bytes} bytes"),
        ));
    }
    if value.chars().any(|ch| {
        ch == '\0' || (ch.is_control() && !(allow_newlines && matches!(ch, '\n' | '\r' | '\t')))
    }) {
        return Err(ConnectorFailure::invalid(
            "invalid_config",
            format!("field '{key}' contains forbidden control characters"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_secret(key: &str, raw: &str) -> Result<String, ConnectorFailure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConnectorFailure::invalid(
            "missing_field",
            format!("credential '{key}' must not be empty"),
        ));
    }
    if raw.len() > MAX_CONNECTOR_SECRET_BYTES {
        return Err(ConnectorFailure::invalid(
            "invalid_credentials",
            format!("credential '{key}' exceeds {MAX_CONNECTOR_SECRET_BYTES} bytes"),
        ));
    }
    if raw.chars().any(|ch| ch.is_control() || ch == '\0') {
        return Err(ConnectorFailure::invalid(
            "invalid_credentials",
            format!("credential '{key}' must not contain control characters"),
        ));
    }
    Ok(trimmed.to_string())
}

fn ensure_allowed_keys(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
) -> Result<(), ConnectorFailure> {
    for key in config.keys() {
        let allowed = template
            .fields
            .iter()
            .any(|field| field.key == key && field.kind != "env_secret");
        if !allowed {
            return Err(ConnectorFailure::invalid(
                "invalid_config",
                format!("unexpected configuration field '{key}'"),
            ));
        }
    }
    Ok(())
}

fn config_value(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
    key: &str,
) -> Result<String, ConnectorFailure> {
    let field = template
        .fields
        .iter()
        .find(|field| field.key == key)
        .ok_or_else(|| {
            ConnectorFailure::invalid("invalid_config", format!("unknown field '{key}'"))
        })?;
    let raw = config
        .get(key)
        .map(String::as_str)
        .or(field.default_value)
        .unwrap_or("");
    let max_bytes = if field.kind == "textarea" {
        MAX_CONNECTOR_CONFIG_BYTES
    } else {
        512
    };
    validate_value(
        key,
        raw,
        !field.required,
        max_bytes,
        field.kind == "textarea",
    )
}

fn insert_arg(args: &mut Vec<String>, flag: &str, value: String) {
    args.push(flag.to_string());
    args.push(value);
}

fn prepare_email(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
    credentials: &BTreeMap<String, String>,
) -> Result<PreparedParts, ConnectorFailure> {
    let command = config_value(template, config, "command")?;
    let imap_host = config_value(template, config, "imap_host")?;
    let smtp_host = config_value(template, config, "smtp_host")?;
    let account = config_value(template, config, "account")?;
    let token = credentials.get("token").ok_or_else(|| {
        ConnectorFailure::invalid("missing_credentials", "credential 'token' is required")
    })?;
    let token = validate_secret("token", token)?;
    for key in credentials.keys() {
        if key != "token" {
            return Err(ConnectorFailure::invalid(
                "invalid_credentials",
                format!("unexpected credential field '{key}'"),
            ));
        }
    }
    let mut args = vec!["mcp".to_string(), "email".to_string()];
    insert_arg(&mut args, "--imap-host", imap_host);
    insert_arg(&mut args, "--smtp-host", smtp_host);
    insert_arg(&mut args, "--account", account);
    args.push("--read-only-default".to_string());
    let mut env = BTreeMap::new();
    env.insert("TACET_EMAIL_TOKEN".to_string(), token);
    let server = McpServerConfig {
        command,
        args,
        env,
        timeout_ms: 15_000,
        network: McpNetworkPolicy::Host,
        max_response_bytes: 262_144,
        sandbox_masked_paths: Vec::new(),
    };
    Ok((server, BTreeMap::new(), vec!["token".to_string()]))
}

fn prepare_calendar(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
    credentials: &BTreeMap<String, String>,
) -> Result<PreparedParts, ConnectorFailure> {
    let command = config_value(template, config, "command")?;
    let caldav_url = config_value(template, config, "caldav_url")?;
    let timezone = config_value(template, config, "timezone")?;
    let token = credentials.get("token").ok_or_else(|| {
        ConnectorFailure::invalid("missing_credentials", "credential 'token' is required")
    })?;
    let token = validate_secret("token", token)?;
    for key in credentials.keys() {
        if key != "token" {
            return Err(ConnectorFailure::invalid(
                "invalid_credentials",
                format!("unexpected credential field '{key}'"),
            ));
        }
    }
    let mut args = vec!["mcp".to_string(), "calendar".to_string()];
    insert_arg(&mut args, "--caldav-url", caldav_url);
    insert_arg(&mut args, "--timezone", timezone);
    args.push("--read-only-default".to_string());
    let mut env = BTreeMap::new();
    env.insert("TACET_CALENDAR_TOKEN".to_string(), token);
    let server = McpServerConfig {
        command,
        args,
        env,
        timeout_ms: 15_000,
        network: McpNetworkPolicy::Host,
        max_response_bytes: 131_072,
        sandbox_masked_paths: Vec::new(),
    };
    Ok((server, BTreeMap::new(), vec!["token".to_string()]))
}

fn prepare_files(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
    credentials: &BTreeMap<String, String>,
) -> Result<PreparedParts, ConnectorFailure> {
    if !credentials.is_empty() {
        return Err(ConnectorFailure::invalid(
            "invalid_credentials",
            "files connector does not accept credentials",
        ));
    }
    let command = config_value(template, config, "command")?;
    let root = config_value(template, config, "root")?;
    let server = McpServerConfig {
        command,
        args: vec![
            "mcp".to_string(),
            "files".to_string(),
            "--root".to_string(),
            root,
            "--read-only-default".to_string(),
        ],
        env: BTreeMap::new(),
        timeout_ms: 10_000,
        network: McpNetworkPolicy::None,
        max_response_bytes: 262_144,
        sandbox_masked_paths: Vec::new(),
    };
    Ok((server, BTreeMap::new(), Vec::new()))
}

fn prepare_custom(
    template: &ConnectorTemplate,
    config: &BTreeMap<String, String>,
    credentials: &BTreeMap<String, String>,
) -> Result<PreparedParts, ConnectorFailure> {
    let command = config_value(template, config, "command")?;
    let args_raw = config_value(template, config, "args")?;
    let network_raw = config_value(template, config, "network")?;
    let network = match network_raw.as_str() {
        "host" => McpNetworkPolicy::Host,
        "none" | "" => McpNetworkPolicy::None,
        _ => {
            return Err(ConnectorFailure::invalid(
                "invalid_config",
                "network must be 'none' or 'host'",
            ))
        }
    };
    let args = args_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    if args.len() > 64 {
        return Err(ConnectorFailure::invalid(
            "invalid_config",
            "custom connector accepts at most 64 arguments",
        ));
    }
    if credentials.len() > MAX_CONNECTOR_CREDENTIAL_FIELDS {
        return Err(ConnectorFailure::invalid(
            "invalid_credentials",
            format!("at most {MAX_CONNECTOR_CREDENTIAL_FIELDS} credential fields are accepted"),
        ));
    }
    let mut env = BTreeMap::new();
    let mut credential_fields = Vec::new();
    for (key, value) in credentials {
        let valid_key = !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !valid_key {
            return Err(ConnectorFailure::invalid(
                "invalid_credentials",
                "credential environment keys must match [A-Za-z_][A-Za-z0-9_]*",
            ));
        }
        env.insert(key.clone(), validate_secret(key, value)?);
        credential_fields.push(key.clone());
    }
    credential_fields.sort();
    let server = McpServerConfig {
        command,
        args,
        env,
        timeout_ms: 10_000,
        network,
        max_response_bytes: 262_144,
        sandbox_masked_paths: Vec::new(),
    };
    let mut sanitized = BTreeMap::new();
    if let Some(args) = config.get("args") {
        sanitized.insert("args".to_string(), args.clone());
    }
    sanitized.insert(
        "network".to_string(),
        if network == McpNetworkPolicy::Host {
            "host".to_string()
        } else {
            "none".to_string()
        },
    );
    Ok((server, sanitized, credential_fields))
}

pub(crate) fn prepare_activation(
    request: &ActivateConnectorRequest,
) -> Result<PreparedActivation, ConnectorFailure> {
    let template = find_template(request.template.trim())?;
    let name = validate_name(request.name.as_deref(), template.id)?;
    let agent = validate_agent(&request.agent)?;
    ensure_allowed_keys(template, &request.config)?;

    let (server, sanitized_config, credential_fields) = match template.id {
        "email" => prepare_email(template, &request.config, &request.credentials)?,
        "calendar" => prepare_calendar(template, &request.config, &request.credentials)?,
        "files" => prepare_files(template, &request.config, &request.credentials)?,
        "custom" => prepare_custom(template, &request.config, &request.credentials)?,
        _ => {
            return Err(ConnectorFailure::invalid(
                "unknown_template",
                "unsupported connector template",
            ))
        }
    };
    server
        .validate()
        .map_err(|message| ConnectorFailure::invalid("invalid_config", message))?;

    let network_label = match server.network {
        McpNetworkPolicy::Host => "host",
        McpNetworkPolicy::None => "none",
    };
    let config_json = serde_json::to_string(&sanitized_config)
        .map_err(|_| ConnectorFailure::invalid("invalid_config", "could not serialize config"))?;
    let skill = match template.id {
        "email" => Some(("email-assistant.md", EMAIL_SKILL)),
        "calendar" => Some(("calendar-assistant.md", CALENDAR_SKILL)),
        "files" => Some(("files-assistant.md", FILES_SKILL)),
        _ => None,
    };
    Ok(PreparedActivation {
        template: template.id,
        name,
        agent,
        network: network_label,
        config_json,
        credential_fields,
        server,
        skill,
    })
}

/// Filesystem-safe encoding so an agent name can never escape the directory.
fn agent_dir_component(agent: &str) -> String {
    let mut encoded = String::with_capacity(agent.len());
    for byte in agent.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(crate) fn agent_connector_dir(connectors_dir: &Path, agent: &str) -> PathBuf {
    connectors_dir
        .join("agents")
        .join(agent_dir_component(agent))
}

pub(crate) fn activation_file_path(connectors_dir: &Path, agent: &str, name: &str) -> PathBuf {
    agent_connector_dir(connectors_dir, agent).join(format!("{name}.json"))
}

fn write_owner_only(path: &Path, content: &[u8]) -> Result<(), ConnectorFailure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| ConnectorFailure::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|_| ConnectorFailure::Io)?;
    file.write_all(content).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        ConnectorFailure::Io
    })?;
    file.sync_all().map_err(|_| {
        let _ = fs::remove_file(&tmp);
        ConnectorFailure::Io
    })?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        ConnectorFailure::Io
    })
}

fn write_skill_template(
    connectors_dir: &Path,
    skill: Option<(&'static str, &'static str)>,
) -> Result<(), ConnectorFailure> {
    let Some((filename, markdown)) = skill else {
        return Ok(());
    };
    let Some(tacet_dir) = connectors_dir.parent() else {
        return Ok(());
    };
    let skills_dir = tacet_dir.join("skills");
    fs::create_dir_all(&skills_dir).map_err(|_| ConnectorFailure::Io)?;
    let path = skills_dir.join(filename);
    if path.exists() {
        return Ok(());
    }
    fs::write(path, markdown).map_err(|_| ConnectorFailure::Io)
}

fn connector_id(agent: &str, name: &str, now: i64) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (agent, name, now).hash(&mut hasher);
    format!("conn-{:016x}", hasher.finish())
}

pub(crate) fn activate_connector(
    store: &mut Store,
    connectors_dir: &Path,
    request: &ActivateConnectorRequest,
    now: i64,
) -> Result<ConnectorBinding, ConnectorFailure> {
    let prepared = prepare_activation(request)?;
    let path = activation_file_path(connectors_dir, &prepared.agent, &prepared.name);
    let existing = store
        .list_connector_bindings()
        .map_err(|_| ConnectorFailure::Store)?
        .into_iter()
        .find(|binding| binding.agent == prepared.agent && binding.name == prepared.name);
    let id = existing
        .as_ref()
        .map(|binding| binding.id.clone())
        .unwrap_or_else(|| connector_id(&prepared.agent, &prepared.name, now));

    let mut servers = BTreeMap::new();
    servers.insert(prepared.name.clone(), prepared.server.clone());
    let config = McpConfig {
        mcp_servers: servers,
    };
    let mut rendered = serde_json::to_string_pretty(&config)
        .map_err(|_| ConnectorFailure::invalid("invalid_config", "could not render config"))?;
    rendered.push('\n');
    write_owner_only(&path, rendered.as_bytes())?;
    write_skill_template(connectors_dir, prepared.skill)?;
    match store.upsert_connector_binding(&ConnectorBindingDraft {
        id: &id,
        template: prepared.template,
        name: &prepared.name,
        agent: &prepared.agent,
        network: prepared.network,
        config_json: &prepared.config_json,
        credential_fields: &prepared.credential_fields,
    }) {
        Ok(binding) => Ok(binding),
        Err(_) => {
            let _ = fs::remove_file(&path);
            Err(ConnectorFailure::Store)
        }
    }
}

pub(crate) fn revoke_connector(
    store: &mut Store,
    connectors_dir: &Path,
    id: &str,
) -> Result<Option<ConnectorBinding>, ConnectorFailure> {
    let binding = store
        .load_connector_binding(id)
        .map_err(|_| ConnectorFailure::Store)?;
    let Some(binding) = binding else {
        return Ok(None);
    };
    let path = activation_file_path(connectors_dir, &binding.agent, &binding.name);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ConnectorFailure::Io),
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        let _ = fs::remove_dir(parent);
    }
    store
        .delete_connector_binding(id)
        .map_err(|_| ConnectorFailure::Store)?;
    Ok(Some(binding))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Checks whether an MCP server executable can be resolved without spawning it
/// or exposing any environment credentials.
pub(crate) fn command_is_available(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let cmd_path = Path::new(trimmed);
    if cmd_path.is_absolute()
        || trimmed.contains(std::path::MAIN_SEPARATOR)
        || trimmed.contains('/')
    {
        return is_executable_file(cmd_path);
    }
    // Check sibling binary next to the current executable (e.g. `tacet` next to `tacetd`).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if is_executable_file(&dir.join(trimmed)) {
                return true;
            }
            #[cfg(windows)]
            if is_executable_file(&dir.join(format!("{trimmed}.exe"))) {
                return true;
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if is_executable_file(&dir.join(trimmed)) {
                return true;
            }
            #[cfg(windows)]
            if is_executable_file(&dir.join(format!("{trimmed}.exe"))) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn binding_status(connectors_dir: &Path, binding: &ConnectorBinding) -> &'static str {
    let path = activation_file_path(connectors_dir, &binding.agent, &binding.name);
    match load_mcp_config(&path) {
        Ok(Some(config)) => match config.mcp_servers.get(&binding.name) {
            Some(server) if command_is_available(&server.command) => "active",
            Some(_) => "missing_binary",
            None => "missing",
        },
        Ok(None) => "missing",
        Err(_) => "invalid",
    }
}

/// Loads only the connector files bound to one agent so credentials and tool
/// definitions of one agent are never visible to another agent or unattributed
/// turns.
pub(crate) fn load_agent_connector_config(connectors_dir: &Path, agent: &str) -> McpConfig {
    let mut merged = McpConfig::default();
    let dir = agent_connector_dir(connectors_dir, agent);
    let Ok(entries) = fs::read_dir(&dir) else {
        return merged;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        match load_mcp_config(&path) {
            Ok(Some(config)) => {
                for (name, server) in config.mcp_servers {
                    merged.mcp_servers.insert(name, server);
                }
            }
            Ok(None) => {}
            Err(_) => {
                crate::daemon::log_event(
                    "warn",
                    "connector_config_read_failed",
                    serde_json::json!({"kind": "invalid_json"}),
                );
            }
        }
    }
    merged
}

pub(crate) fn credential_field_summary(binding: &ConnectorBinding) -> Vec<String> {
    let fields: BTreeSet<String> = binding.credential_fields.iter().cloned().collect();
    fields.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tacet_connectors_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn templates_cover_everyday_apps_and_validate_defaults() {
        let ids: Vec<&str> = CONNECTOR_TEMPLATES
            .iter()
            .map(|template| template.id)
            .collect();
        assert_eq!(ids, vec!["email", "calendar", "files", "custom"]);
        for template in CONNECTOR_TEMPLATES {
            assert!(!template.name.is_empty() && !template.description.is_empty());
            assert!(matches!(template.network, "none" | "host"));
            for field in template.fields {
                assert!(!field.key.is_empty() && !field.label.is_empty());
            }
        }
    }

    #[test]
    fn activation_builds_isolated_owner_only_files_per_agent() {
        let root = temp_dir("isolated");
        let connectors_dir = root.join(".tacet/connectors");
        let mut store = Store::open_in_memory().unwrap();
        let email = ActivateConnectorRequest {
            template: "email".to_string(),
            name: None,
            agent: "inbox-agent".to_string(),
            config: BTreeMap::from([
                ("imap_host".to_string(), "imap.example.com".to_string()),
                ("smtp_host".to_string(), "smtp.example.com".to_string()),
                ("account".to_string(), "assistant@example.com".to_string()),
            ]),
            credentials: BTreeMap::from([(
                "token".to_string(),
                "synthetic-email-token-value".to_string(),
            )]),
        };
        let binding = activate_connector(&mut store, &connectors_dir, &email, 100).unwrap();
        assert_eq!(binding.template, "email");
        assert_eq!(binding.agent, "inbox-agent");
        assert_eq!(binding.credential_fields, vec!["token"]);
        let file_a = activation_file_path(&connectors_dir, "inbox-agent", "email");
        assert!(file_a.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file_a).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let config_a = load_agent_connector_config(&connectors_dir, "inbox-agent");
        assert!(config_a.mcp_servers.contains_key("email"));
        let email_srv = &config_a.mcp_servers["email"];
        assert_eq!(email_srv.command, "tacet");
        assert_eq!(email_srv.args[..2], ["mcp", "email"]);
        assert!(
            !email_srv
                .args
                .iter()
                .any(|arg| arg == "--token" || arg.contains("synthetic-email-token-value")),
            "token must never appear on argv"
        );
        assert_eq!(
            email_srv.env.get("TACET_EMAIL_TOKEN").map(String::as_str),
            Some("synthetic-email-token-value")
        );
        // A different agent sees no tools or credentials from the inbox binding.
        let config_b = load_agent_connector_config(&connectors_dir, "calendar-agent");
        assert!(config_b.mcp_servers.is_empty());
        // Update rotates credentials without changing the binding id.
        let rotated = ActivateConnectorRequest {
            credentials: BTreeMap::from([(
                "token".to_string(),
                "synthetic-rotated-token-value".to_string(),
            )]),
            ..email.clone()
        };
        let updated = activate_connector(&mut store, &connectors_dir, &rotated, 200).unwrap();
        assert_eq!(updated.id, binding.id);
        assert_eq!(updated.created_at, binding.created_at);
        let raw_file = fs::read_to_string(&file_a).unwrap();
        assert!(raw_file.contains("synthetic-rotated-token-value"));
        assert!(!raw_file.contains("synthetic-email-token-value"));
        // Revocation removes both the file and metadata row.
        let revoked = revoke_connector(&mut store, &connectors_dir, &binding.id).unwrap();
        assert!(revoked.is_some());
        assert!(!file_a.exists());
        assert!(store.load_connector_binding(&binding.id).unwrap().is_none());
        assert!(revoke_connector(&mut store, &connectors_dir, &binding.id)
            .unwrap()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_connector_maps_credentials_to_isolated_env() {
        let root = temp_dir("custom");
        let connectors_dir = root.join(".tacet/connectors");
        let mut store = Store::open_in_memory().unwrap();
        let request = ActivateConnectorRequest {
            template: "custom".to_string(),
            name: Some("notes-mcp".to_string()),
            agent: "notes-agent".to_string(),
            config: BTreeMap::from([
                ("command".to_string(), "notes-mcp-server".to_string()),
                ("args".to_string(), "--vault\n./notes".to_string()),
                ("network".to_string(), "none".to_string()),
            ]),
            credentials: BTreeMap::from([(
                "NOTES_MCP_TOKEN".to_string(),
                "synthetic-custom-secret".to_string(),
            )]),
        };
        let binding = activate_connector(&mut store, &connectors_dir, &request, 10).unwrap();
        assert_eq!(binding.name, "notes-mcp");
        assert_eq!(binding.credential_fields, vec!["NOTES_MCP_TOKEN"]);
        let path = activation_file_path(&connectors_dir, "notes-agent", "notes-mcp");
        let config = load_mcp_config(&path).unwrap().unwrap();
        let server = &config.mcp_servers["notes-mcp"];
        assert_eq!(server.command, "notes-mcp-server");
        assert_eq!(server.args, vec!["--vault", "./notes"]);
        assert_eq!(server.network, McpNetworkPolicy::None);
        assert_eq!(
            server.env.get("NOTES_MCP_TOKEN").map(String::as_str),
            Some("synthetic-custom-secret")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_requests_and_traversal_agents_are_refused() {
        let cases = [
            ActivateConnectorRequest {
                template: "bogus".to_string(),
                name: None,
                agent: "a".to_string(),
                config: BTreeMap::new(),
                credentials: BTreeMap::new(),
            },
            ActivateConnectorRequest {
                template: "files".to_string(),
                name: Some("../escape".to_string()),
                agent: "a".to_string(),
                config: BTreeMap::new(),
                credentials: BTreeMap::new(),
            },
            ActivateConnectorRequest {
                template: "files".to_string(),
                name: None,
                agent: "../escape".to_string(),
                config: BTreeMap::new(),
                credentials: BTreeMap::new(),
            },
            ActivateConnectorRequest {
                template: "email".to_string(),
                name: None,
                agent: "a".to_string(),
                config: BTreeMap::new(),
                credentials: BTreeMap::new(),
            },
            ActivateConnectorRequest {
                template: "files".to_string(),
                name: None,
                agent: "a".to_string(),
                config: BTreeMap::from([("secret".to_string(), "x".to_string())]),
                credentials: BTreeMap::new(),
            },
        ];
        for case in cases {
            assert!(
                prepare_activation(&case).is_err(),
                "expected refusal: {case:?}"
            );
        }
    }

    #[test]
    fn binding_status_checks_config_and_executable_availability() {
        let root = temp_dir("status");
        let connectors_dir = root.join(".tacet/connectors");
        let mut store = Store::open_in_memory().unwrap();

        // Missing binary reports `missing_binary`.
        let missing_bin_req = ActivateConnectorRequest {
            template: "custom".to_string(),
            name: Some("missing-bin".to_string()),
            agent: "status-agent".to_string(),
            config: BTreeMap::from([(
                "command".to_string(),
                "definitely-not-a-real-tacet-mcp-binary".to_string(),
            )]),
            credentials: BTreeMap::new(),
        };
        let missing_bin =
            activate_connector(&mut store, &connectors_dir, &missing_bin_req, 10).unwrap();
        assert_eq!(
            binding_status(&connectors_dir, &missing_bin),
            "missing_binary"
        );

        // Existing executable reports `active`.
        let current_exe = std::env::current_exe().unwrap();
        let active_req = ActivateConnectorRequest {
            template: "custom".to_string(),
            name: Some("real-bin".to_string()),
            agent: "status-agent".to_string(),
            config: BTreeMap::from([(
                "command".to_string(),
                current_exe.to_string_lossy().into_owned(),
            )]),
            credentials: BTreeMap::new(),
        };
        let active = activate_connector(&mut store, &connectors_dir, &active_req, 20).unwrap();
        assert_eq!(binding_status(&connectors_dir, &active), "active");

        // Deleting the file reports `missing`; corrupting it reports `invalid`.
        let active_path = activation_file_path(&connectors_dir, "status-agent", "real-bin");
        fs::write(&active_path, "{broken json").unwrap();
        assert_eq!(binding_status(&connectors_dir, &active), "invalid");
        fs::remove_file(&active_path).unwrap();
        assert_eq!(binding_status(&connectors_dir, &active), "missing");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn calendar_connector_uses_env_token_not_argv() {
        let request = ActivateConnectorRequest {
            template: "calendar".to_string(),
            name: None,
            agent: "cal-agent".to_string(),
            config: BTreeMap::new(),
            credentials: BTreeMap::from([(
                "token".to_string(),
                "synthetic-cal-secret".to_string(),
            )]),
        };
        let prepared = prepare_activation(&request).unwrap();
        assert_eq!(prepared.server.command, "tacet");
        assert_eq!(prepared.server.args[..2], ["mcp", "calendar"]);
        assert!(
            !prepared
                .server
                .args
                .iter()
                .any(|arg| arg == "--token" || arg.contains("synthetic-cal-secret")),
            "calendar token must never appear on argv"
        );
        assert_eq!(
            prepared
                .server
                .env
                .get("TACET_CALENDAR_TOKEN")
                .map(String::as_str),
            Some("synthetic-cal-secret")
        );
    }
}
