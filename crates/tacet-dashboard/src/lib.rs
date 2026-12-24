//! Pure headless library for the Tacet desktop dashboard.
//!
//! The library owns the loopback-only configuration, bounded HTTP client,
//! DTO parsing, French view-model formatting, SSE parser and live controller.
//! It has no dependency on the engine, store, CLI or daemon crates and never
//! touches SQLite, `.env`, tokens or engine files. The Tauri shell in
//! `main.rs` is a thin adapter around these APIs.

pub mod backend;
pub mod client;
pub mod config;
pub mod error;
pub(crate) mod ipc;
pub mod local_daemon;
pub mod models;
pub mod sse;
pub mod view;

pub use backend::DashboardBackend;
pub use config::{
    ApiConfig, LocalIpcEndpoint, API_URL_ENV, DAEMON_API_SOCKET_ENV, DEFAULT_API_SOCKET_PATH,
    DEFAULT_API_URL,
};
pub use error::{DashboardError, ErrorKind};
