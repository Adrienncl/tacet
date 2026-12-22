//! Dedicated API-driver test: the `api` backend traverses the same
//! `run`/events/`cancel` contract as subscription drivers using a simulated
//! LLM client, with no API key or network access.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_drivers::{ApiDriver, Driver, DriverError, DriverEvent, DriverKind, DriverRunRequest};
use tokio::sync::{mpsc, Notify};

struct SimulatedLlm {
    started: Option<Arc<Notify>>,
    dropped: Option<Arc<AtomicBool>>,
}

impl LlmProvider for SimulatedLlm {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.complete_streaming(
            _history,
            _current_user_input,
            _scratchpad,
            _tools,
            _nudge,
            None,
        )
    }

    fn complete_streaming<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
        mut on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let started = self.started.clone();
        let dropped = self.dropped.clone();
        Box::pin(async move {
            struct DropFlag(Option<Arc<AtomicBool>>);
            impl Drop for DropFlag {
                fn drop(&mut self) {
                    if let Some(flag) = &self.0 {
                        flag.store(true, Ordering::SeqCst);
                    }
                }
            }
            let _flag = DropFlag(dropped);
            if let Some(started) = started {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            if let Some(cb) = on_delta.as_deref_mut() {
                cb("hello ");
                cb("world");
            }
            Ok(LlmResponse {
                output: LlmTurnOutput::FinalAnswer("hello world".to_string()),
                usage: TokenUsage {
                    prompt_tokens: 12,
                    completion_tokens: 5,
                    cached_tokens: 2,
                },
            })
        })
    }
}

fn request() -> DriverRunRequest {
    DriverRunRequest {
        prompt: "ping".to_string(),
        workdir: std::env::temp_dir(),
        model: Some("simulated-model".to_string()),
        session_id: None,
    }
}

#[tokio::test]
async fn api_driver_runs_and_streams_same_events_as_subscription_drivers() {
    let driver = ApiDriver::with_client(
        SimulatedLlm {
            started: None,
            dropped: None,
        },
        Some("simulated-model".to_string()),
    );
    assert_eq!(driver.kind(), DriverKind::Api);
    let (tx, mut rx) = mpsc::channel(16);
    let result = driver.run(request(), tx).await;
    assert_eq!(result, Ok(()));
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert_eq!(
        events.first(),
        Some(&DriverEvent::Output {
            text: "hello ".to_string()
        })
    );
    assert_eq!(
        events.get(1),
        Some(&DriverEvent::Output {
            text: "world".to_string()
        })
    );
    assert!(events.iter().any(|event| matches!(
        event,
        DriverEvent::Usage {
            input_tokens: 12,
            output_tokens: 5,
            cached_input_tokens: Some(2)
        }
    )));
    assert_eq!(
        events.last(),
        Some(&DriverEvent::Completed { exit_code: 0 })
    );
}

#[tokio::test]
async fn api_driver_cancel_returns_typed_cancelled_status() {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let driver = Arc::new(ApiDriver::with_client(
        SimulatedLlm {
            started: Some(Arc::clone(&started)),
            dropped: Some(Arc::clone(&dropped)),
        },
        Some("simulated-model".to_string()),
    ));
    let (tx, _rx) = mpsc::channel(4);
    let runner = Arc::clone(&driver);
    let task = tokio::spawn(async move { runner.run(request(), tx).await });
    started.notified().await;
    driver.cancel().await.expect("cancel must succeed");
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("run must finish after cancel")
        .expect("driver task must not panic");
    assert_eq!(result, Err(DriverError::Cancelled));
    assert!(dropped.load(Ordering::SeqCst));
}
