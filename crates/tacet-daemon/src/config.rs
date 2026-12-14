//! Configuration for the headless daemon.

use std::path::PathBuf;
use std::time::Duration;

use tacet_core::engine::EngineConfig;
use tacet_store::RetentionPolicy;

/// Default Unix socket path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_SOCKET_PATH: &str = ".tacet/daemon.sock";
/// Default health snapshot path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_HEALTH_PATH: &str = ".tacet/daemon-health.json";
/// Default bounded wait for an in-flight turn during shutdown.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Default system prompt for newly created daemon sessions.
pub const DEFAULT_SYSTEM_PROMPT: &str = "Tu es Tacet, assistant autonome rapide et sobre en tokens. \
Les fichiers du projet sont dans le dossier courant ('.'). \
Si un nom de fichier est connu, appelle `read_file` directement ; pour un symbole ou une version, utilise `search_text` ; n'utilise `run_shell` que si aucun outil fichier/recherche/web ne suffit. \
Réponds de façon concise.";

/// Paths, engine settings, retention and shutdown bounds for a [`crate::Daemon`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub health_path: PathBuf,
    pub database_path: PathBuf,
    pub engine_config: EngineConfig,
    pub retention_policy: RetentionPolicy,
    pub system_prompt: String,
    pub shutdown_grace: Duration,
}

impl DaemonConfig {
    /// Builds a config with default engine, retention, prompt and shutdown settings.
    pub fn new(
        socket_path: impl Into<PathBuf>,
        health_path: impl Into<PathBuf>,
        database_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            socket_path: socket_path.into(),
            health_path: health_path.into(),
            database_path: database_path.into(),
            engine_config: EngineConfig::default(),
            retention_policy: RetentionPolicy::default(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
        }
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self::new(
            DEFAULT_DAEMON_SOCKET_PATH,
            DEFAULT_DAEMON_HEALTH_PATH,
            tacet_store::default_path(),
        )
    }
}
