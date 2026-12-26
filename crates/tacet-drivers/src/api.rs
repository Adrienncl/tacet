//! Optional API-key driver backed by the built-in Rust LLM client.
//!
//! It implements the same [`Driver`] contract as the subscription CLIs
//! (`run`/`cancel`/streaming [`DriverEvent`]s) and also exposes the inner
//! [`LlmProvider`] so the harness engine keeps its tool loop and permission
//! gate when this path is selected for 24/7 use without subscription quotas.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tokio::sync::Notify;

use crate::{
    parse_quota_error, Driver, DriverConfig, DriverError, DriverEvent, DriverEventSender,
    DriverKind, DriverRunRequest,
};

const DEFAULT_API_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
const DEFAULT_API_MODEL: &str = "deepseek-v4.1-flash";

/// Returns `true` when `value` is a non-empty API key and not a known template
/// placeholder (`colle_ta_cle`, `your_api_key_here`).
pub fn is_configured_api_key(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !trimmed.contains("colle_ta_cle")
        && !trimmed.contains("your_api_key_here")
}

#[derive(Debug, Default)]
struct ApiRunState {
    cancelled: AtomicBool,
    notify: Notify,
}

impl ApiRunState {
    fn cancel_now(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.cancelled.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

/// API-key backend implementing the common [`Driver`] interface.
pub struct ApiDriver {
    client: Arc<dyn LlmProvider>,
    model: String,
    state: Arc<ApiRunState>,
}

impl ApiDriver {
    /// Builds a driver around a simulated or custom LLM provider (tests,
    /// embeddings, custom transports).
    pub fn with_client<P: LlmProvider + 'static>(client: P, model: Option<String>) -> Self {
        Self {
            client: Arc::new(client),
            model: model.unwrap_or_else(|| DEFAULT_API_MODEL.to_string()),
            state: Arc::new(ApiRunState::default()),
        }
    }

    /// Builds the production HTTP-backed driver from `TACET_API_KEY` /
    /// `TACET_API_BASE_URL` / `TACET_MODEL`, with per-config env overrides.
    pub fn from_config(config: &DriverConfig) -> Result<Self, DriverError> {
        let lookup = |name: &str| -> Option<String> {
            config
                .env
                .get(name)
                .cloned()
                .or_else(|| std::env::var(name).ok())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let api_key = lookup("TACET_API_KEY")
            .filter(|value| is_configured_api_key(value))
            .ok_or_else(|| DriverError::Spawn {
                command: "api".to_string(),
                message: "TACET_API_KEY is not configured or contains a placeholder".to_string(),
            })?;
        let base_url =
            lookup("TACET_API_BASE_URL").unwrap_or_else(|| DEFAULT_API_BASE_URL.to_string());
        let model = config
            .model
            .clone()
            .or_else(|| lookup("TACET_MODEL"))
            .unwrap_or_else(|| DEFAULT_API_MODEL.to_string());
        let client =
            tacet_core::openai::OpenAiCompatibleClient::new(base_url, api_key, model.clone());
        Ok(Self::with_client(client, Some(model)))
    }

    /// Configured model name used by this driver.
    pub fn model(&self) -> &str {
        &self.model
    }
}

impl LlmProvider for ApiDriver {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.client
            .complete(history, current_user_input, scratchpad, tools, nudge)
    }

    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.client.complete_streaming(
            history,
            current_user_input,
            scratchpad,
            tools,
            nudge,
            on_delta,
        )
    }
}

impl Driver for ApiDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Api
    }

    fn run<'a>(
        &'a self,
        request: DriverRunRequest,
        events: DriverEventSender,
    ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
        Box::pin(async move {
            self.state.cancelled.store(false, Ordering::SeqCst);
            let history = SessionHistory::new();
            let scratchpad = TurnScratchpad::default();
            let tools: [ToolSpec; 0] = [];
            let deltas: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let mut on_delta = |chunk: &str| {
                deltas
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(chunk.to_string());
            };
            let completion = self.client.complete_streaming(
                &history,
                &request.prompt,
                &scratchpad,
                &tools,
                None,
                Some(&mut on_delta),
            );
            let response = tokio::select! {
                biased;
                _ = self.state.cancelled() => return Err(DriverError::Cancelled),
                result = completion => result,
            };
            let chunks = deltas
                .into_inner()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match response {
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer(answer),
                    usage,
                }) => {
                    if chunks.is_empty() {
                        if !answer.is_empty() {
                            let _ = events.send(DriverEvent::Output { text: answer }).await;
                        }
                    } else {
                        for chunk in chunks {
                            if !chunk.is_empty() {
                                let _ = events.send(DriverEvent::Output { text: chunk }).await;
                            }
                        }
                    }
                    let _ = events
                        .send(DriverEvent::Usage {
                            input_tokens: u64::from(usage.prompt_tokens),
                            output_tokens: u64::from(usage.completion_tokens),
                            cached_input_tokens: (usage.cached_tokens > 0)
                                .then_some(u64::from(usage.cached_tokens)),
                        })
                        .await;
                    let _ = events.send(DriverEvent::Completed { exit_code: 0 }).await;
                    Ok(())
                }
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(calls),
                    ..
                }) => {
                    let message = format!(
                        "api driver received {} tool call(s) without a harness tool loop",
                        calls.len()
                    );
                    let _ = events
                        .send(DriverEvent::Failed {
                            message: message.clone(),
                        })
                        .await;
                    Err(DriverError::Refused(message))
                }
                Err(message) => {
                    let error = parse_quota_error(&message).unwrap_or(DriverError::Exit {
                        code: None,
                        message,
                    });
                    let _ = events
                        .send(DriverEvent::Failed {
                            message: error.to_string(),
                        })
                        .await;
                    Err(error)
                }
            }
        })
    }

    fn cancel<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
        Box::pin(async move {
            self.request_cancel();
            Ok(())
        })
    }

    fn request_cancel(&self) {
        self.state.cancel_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;
    use tacet_core::llm::TokenUsage;
    use tokio::sync::mpsc;

    struct MockClient {
        calls: AtomicUsize,
    }

    impl LlmProvider for MockClient {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("answer".to_string()),
                    usage: TokenUsage {
                        prompt_tokens: 11,
                        completion_tokens: 4,
                        cached_tokens: 2,
                    },
                })
            })
        }

        fn complete_streaming<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
            on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if let Some(cb) = on_delta {
                    cb("hello ");
                    cb("world");
                }
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("hello world".to_string()),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 3,
                        cached_tokens: 1,
                    },
                })
            })
        }
    }

    #[test]
    fn api_driver_with_mock_client_traverses_run_events() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let driver = ApiDriver::with_client(
                MockClient {
                    calls: AtomicUsize::new(0),
                },
                Some("stub".into()),
            );
            let (tx, mut rx) = mpsc::channel(16);
            let request = DriverRunRequest {
                prompt: "ping".to_string(),
                workdir: std::env::temp_dir(),
                model: Some("stub".to_string()),
                session_id: None,
            };
            let result = driver.run(request, tx).await;
            assert_eq!(result, Ok(()));
            let mut events = Vec::new();
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
            assert_eq!(
                events.first(),
                Some(&DriverEvent::Output {
                    text: "hello ".into()
                })
            );
            assert_eq!(
                events.get(1),
                Some(&DriverEvent::Output {
                    text: "world".into()
                })
            );
            assert!(matches!(
                events.get(2),
                Some(DriverEvent::Usage {
                    input_tokens: 10,
                    output_tokens: 3,
                    cached_input_tokens: Some(1)
                })
            ));
            assert_eq!(
                events.last(),
                Some(&DriverEvent::Completed { exit_code: 0 })
            );
            assert_eq!(driver.model(), "stub");
            assert_eq!(driver.kind(), DriverKind::Api);
        });
    }

    #[test]
    fn api_driver_cancellation_returns_typed_status_and_drops_client_future() {
        struct BlockingClient {
            started: Arc<Notify>,
            dropped: Arc<AtomicBool>,
        }
        impl LlmProvider for BlockingClient {
            fn complete<'a>(
                &'a self,
                _history: &'a SessionHistory,
                _input: &'a str,
                _scratchpad: &'a TurnScratchpad,
                _tools: &'a [ToolSpec],
                _nudge: Option<&'a str>,
            ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>
            {
                Box::pin(async move { Err("unused".to_string()) })
            }

            fn complete_streaming<'a>(
                &'a self,
                _history: &'a SessionHistory,
                _input: &'a str,
                _scratchpad: &'a TurnScratchpad,
                _tools: &'a [ToolSpec],
                _nudge: Option<&'a str>,
                _on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
            ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>
            {
                let started = Arc::clone(&self.started);
                let dropped = Arc::clone(&self.dropped);
                struct DropFlag(Arc<AtomicBool>);
                impl Drop for DropFlag {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                Box::pin(async move {
                    let _flag = DropFlag(dropped);
                    started.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!()
                })
            }
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let started = Arc::new(Notify::new());
            let dropped = Arc::new(AtomicBool::new(false));
            let driver = Arc::new(ApiDriver::with_client(
                BlockingClient {
                    started: Arc::clone(&started),
                    dropped: Arc::clone(&dropped),
                },
                Some("stub".into()),
            ));
            let (tx, _rx) = mpsc::channel(4);
            let request = DriverRunRequest {
                prompt: "wait".to_string(),
                workdir: std::env::temp_dir(),
                model: None,
                session_id: None,
            };
            let runner = Arc::clone(&driver);
            let task = tokio::spawn(async move { runner.run(request, tx).await });
            started.notified().await;
            driver.cancel().await.unwrap();
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
                .await
                .expect("run must finish after cancel")
                .unwrap();
            assert_eq!(result, Err(DriverError::Cancelled));
            assert!(
                dropped.load(Ordering::SeqCst),
                "pending LLM future must be dropped"
            );
        });
    }

    #[test]
    fn api_driver_from_config_requires_key_and_uses_override_env() {
        let missing = DriverConfig {
            kind: DriverKind::Api,
            executable: "api".into(),
            model: None,
            extra_args: vec![],
            env: BTreeMap::new(),
            sandbox: None,
        };
        // Only assert the missing-key error when the ambient env has no key.
        if std::env::var_os("TACET_API_KEY").is_none() {
            assert!(ApiDriver::from_config(&missing).is_err());
        }
        let configured = DriverConfig {
            env: std::collections::BTreeMap::from([
                (
                    "TACET_API_BASE_URL".to_string(),
                    "http://127.0.0.1:1/v1".to_string(),
                ),
                (
                    "TACET_API_KEY".to_string(),
                    "synthetic-placeholder".to_string(),
                ),
                ("TACET_MODEL".to_string(), "stub-model".to_string()),
            ]),
            ..missing
        };
        let driver = ApiDriver::from_config(&configured).unwrap();
        assert_eq!(driver.model(), "stub-model");
        assert_eq!(driver.kind(), DriverKind::Api);

        for placeholder in ["colle_ta_cle_ici", "your_api_key_here"] {
            let rejected = DriverConfig {
                env: std::collections::BTreeMap::from([(
                    "TACET_API_KEY".to_string(),
                    placeholder.to_string(),
                )]),
                ..configured.clone()
            };
            assert!(
                ApiDriver::from_config(&rejected).is_err(),
                "placeholder {placeholder} should be rejected"
            );
        }
    }
}
