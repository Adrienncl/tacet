//! Bounded interactive tool approval manager and daemon permission gate.
//!
//! Pending approvals live in memory only, keyed by random unguessable ids and
//! bounded in count, argument size and lifetime. Decisions are delivered over
//! a single-use oneshot channel; timeouts, cancellations, daemon shutdown and
//! dropped waiters all resolve to deny by default. Arguments are redacted and
//! bounded before storage, SSE publication or panel listing.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard};
use std::time::Duration;

use serde::Serialize;
use tacet_core::cancellation::CancellationToken;
use tacet_core::permissions::{ToolPermissionDecision, ToolPermissionGate};
use tacet_store::{AuditEventInput, Store};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::api::{generate_hex_bytes, EventHub};
use crate::daemon::{log_event, Clock};
use crate::protocol::EventRecord;

/// Tools that mutate the workspace or external state and require approval.
pub(crate) const GATED_TOOLS: &[&str] = &["write_file", "edit_file", "run_shell", "git", "github"];
/// Maximum number of pending approval requests kept in memory.
pub(crate) const MAX_PENDING_APPROVALS: usize = 32;
/// Maximum UTF-8 byte length of redacted tool arguments stored/emitted.
pub(crate) const MAX_APPROVAL_ARGS_BYTES: usize = 2048;
const MAX_APPROVAL_SESSION_ID_BYTES: usize = 128;
const MAX_APPROVAL_TOOL_NAME_BYTES: usize = 128;
pub(crate) const MAX_APPROVAL_ID_BYTES: usize = 64;
const MAX_RESOLVED_TRACKING: usize = 512;
const RESOLVED_TRACKING_TTL_SECS: i64 = 10 * 60;
const TRUNCATION_MARKER: &str = "...[truncated]";

/// Snapshot of one pending approval exposed by the read API and panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PendingApproval {
    pub id: String,
    pub session_id: String,
    pub tool_name: String,
    pub arguments_json: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Final outcome of a pending approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalDecision {
    Approved,
    Denied,
    Expired,
}

impl ApprovalDecision {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }
}

/// Resolved approval payload sent to the waiting permission gate.
#[derive(Debug, Clone)]
pub(crate) struct ApprovalResolution {
    pub decision: ApprovalDecision,
    pub actor: String,
    pub actor_session_id: Option<String>,
    pub reason: String,
    pub resolved_at: i64,
}

/// Successful decision returned to the HTTP handler.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedApproval {
    pub approval: PendingApproval,
    pub resolution: ApprovalResolution,
}

/// Structured failure returned by a decision route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalResolveError {
    NotFound,
    AlreadyResolved,
    Expired,
}

/// Immediate denial with a clear non-secret reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApprovalReject {
    pub reason: String,
}

/// Ticket for a pending approval request.
pub(crate) struct ApprovalTicket {
    pub approval_id: String,
    pub receiver: oneshot::Receiver<ApprovalResolution>,
}

struct PendingEntry {
    approval: PendingApproval,
    waiter: Option<oneshot::Sender<ApprovalResolution>>,
}

struct Inner {
    pending: HashMap<String, PendingEntry>,
    resolved: HashMap<String, (i64, ApprovalDecision)>,
    resolved_order: VecDeque<String>,
}

impl Inner {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            resolved: HashMap::new(),
            resolved_order: VecDeque::new(),
        }
    }

    fn mark_resolved(&mut self, id: &str, now: i64, decision: ApprovalDecision) {
        if self
            .resolved
            .insert(id.to_string(), (now, decision))
            .is_none()
        {
            self.resolved_order.push_back(id.to_string());
        }
        while self.resolved.len() > MAX_RESOLVED_TRACKING {
            let Some(oldest) = self.resolved_order.pop_front() else {
                break;
            };
            self.resolved.remove(&oldest);
        }
    }

    fn prune_resolved(&mut self, now: i64) {
        self.resolved.retain(|_, (resolved_at, _)| {
            resolved_at.saturating_add(RESOLVED_TRACKING_TTL_SECS) > now
        });
        self.resolved_order
            .retain(|id| self.resolved.contains_key(id));
    }
}

/// In-memory approval manager shared by daemon turns and the HTTP API.
pub(crate) struct ApprovalManager {
    inner: StdMutex<Inner>,
    events: Arc<EventHub>,
    store: Arc<AsyncMutex<Store>>,
    clock: Clock,
    timeout: Option<Duration>,
    max_pending: usize,
}

/// Outcome of waiting for a human decision on a registered approval request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ApprovalWaitOutcome {
    Approved,
    Denied { reason: String, expired: bool },
}

impl ApprovalManager {
    pub(crate) fn new(
        events: Arc<EventHub>,
        store: Arc<AsyncMutex<Store>>,
        clock: Clock,
        timeout: Option<Duration>,
        max_pending: usize,
    ) -> Self {
        Self {
            inner: StdMutex::new(Inner::new()),
            events,
            store,
            clock,
            timeout,
            max_pending: max_pending.max(1),
        }
    }

    /// Waits for a registered approval request to be decided, expired, or
    /// cancelled by daemon shutdown. Defaults to deny on every non-approval
    /// outcome and cleans up the pending entry.
    pub(crate) async fn wait_for_decision(
        self: &Arc<Self>,
        ticket: ApprovalTicket,
        shutdown: &CancellationToken,
    ) -> ApprovalWaitOutcome {
        let approval_id = ticket.approval_id;
        let mut receiver = ticket.receiver;
        let Some(timeout) = self.timeout else {
            let reason = "interactive approval is disabled".to_string();
            self.cancel(&approval_id, ApprovalDecision::Denied, &reason)
                .await;
            return ApprovalWaitOutcome::Denied {
                reason,
                expired: false,
            };
        };
        let mut guard = PendingApprovalGuard::new(Arc::clone(self), approval_id.clone());
        let deadline = tokio::time::Instant::now() + timeout;
        let resolution = tokio::select! {
            biased;
            received = &mut receiver => {
                guard.disarm();
                match received {
                    Ok(resolution) => resolution,
                    Err(_) => {
                        return ApprovalWaitOutcome::Denied {
                            reason: "tool approval request cancelled".to_string(),
                            expired: false,
                        };
                    }
                }
            }
            _ = shutdown.cancelled() => {
                guard.disarm();
                let reason = "tool approval cancelled: daemon shutting down";
                self.cancel(&approval_id, ApprovalDecision::Denied, reason).await;
                return ApprovalWaitOutcome::Denied {
                    reason: reason.to_string(),
                    expired: false,
                };
            }
            _ = tokio::time::sleep_until(deadline) => {
                guard.disarm();
                let reason = format!("tool approval timed out after {}", format_timeout(timeout));
                self.cancel(&approval_id, ApprovalDecision::Expired, &reason).await;
                return ApprovalWaitOutcome::Denied { reason, expired: true };
            }
        };
        match resolution.decision {
            ApprovalDecision::Approved => ApprovalWaitOutcome::Approved,
            ApprovalDecision::Denied | ApprovalDecision::Expired => ApprovalWaitOutcome::Denied {
                reason: resolution.reason,
                expired: resolution.decision == ApprovalDecision::Expired,
            },
        }
    }

    pub(crate) fn timeout_secs(&self) -> u64 {
        self.timeout.map_or(0, |timeout| timeout.as_secs())
    }

    pub(crate) fn max_pending(&self) -> usize {
        self.max_pending
    }

    /// Lists pending approvals after pruning expired entries.
    pub(crate) async fn list(&self) -> Vec<PendingApproval> {
        self.prune_expired().await;
        let inner = lock_inner(&self.inner);
        let mut pending: Vec<PendingApproval> = inner
            .pending
            .values()
            .map(|entry| entry.approval.clone())
            .collect();
        pending.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        pending.truncate(self.max_pending);
        pending
    }

    /// Registers a pending approval request and emits the requested event and
    /// audit row. Returns an immediate rejection when disabled, invalid or full.
    pub(crate) async fn request(
        &self,
        actor: &str,
        session_id: &str,
        tool_name: &str,
        arguments_json: &str,
    ) -> Result<ApprovalTicket, ApprovalReject> {
        let now = (self.clock)();
        self.prune_expired().await;
        let Some(timeout) = self.timeout else {
            let reason = "interactive tool approval is disabled".to_string();
            self.record_rejected(actor, session_id, tool_name, &reason)
                .await;
            return Err(ApprovalReject { reason });
        };
        if !valid_identifier(session_id, MAX_APPROVAL_SESSION_ID_BYTES) {
            let reason = "invalid approval session id".to_string();
            self.record_rejected(actor, session_id, tool_name, &reason)
                .await;
            return Err(ApprovalReject { reason });
        }
        if !valid_identifier(tool_name, MAX_APPROVAL_TOOL_NAME_BYTES) {
            let reason = "invalid approval tool name".to_string();
            self.record_rejected(actor, session_id, tool_name, &reason)
                .await;
            return Err(ApprovalReject { reason });
        }
        let Ok(approval_id) = generate_hex_bytes(16) else {
            let reason = "could not allocate an approval id".to_string();
            self.record_rejected(actor, session_id, tool_name, &reason)
                .await;
            return Err(ApprovalReject { reason });
        };
        let timeout_secs = timeout.as_secs();
        let expiry_secs = timeout_secs.saturating_add(u64::from(timeout.subsec_nanos() > 0));
        let expires_at = now.saturating_add(i64::try_from(expiry_secs).unwrap_or(i64::MAX));
        let approval = PendingApproval {
            id: approval_id.clone(),
            session_id: sanitize_identifier(session_id, MAX_APPROVAL_SESSION_ID_BYTES),
            tool_name: sanitize_bounded(tool_name, MAX_APPROVAL_TOOL_NAME_BYTES),
            arguments_json: sanitize_bounded(arguments_json, MAX_APPROVAL_ARGS_BYTES),
            created_at: now,
            expires_at,
        };
        let (sender, receiver) = oneshot::channel();
        let rejected_full = {
            let mut inner = lock_inner(&self.inner);
            inner.prune_resolved(now);
            if inner.pending.len() >= self.max_pending {
                true
            } else {
                inner.pending.insert(
                    approval_id.clone(),
                    PendingEntry {
                        approval: approval.clone(),
                        waiter: Some(sender),
                    },
                );
                false
            }
        };
        if rejected_full {
            let reason = format!(
                "approval queue is full (max {} pending requests)",
                self.max_pending
            );
            self.record_rejected(actor, session_id, tool_name, &reason)
                .await;
            return Err(ApprovalReject { reason });
        }
        self.publish_requested(&approval);
        self.record_audit(
            actor,
            "tool_approval_requested",
            Some(&approval.session_id),
            "requested",
            &approval_summary(
                &approval.tool_name,
                &approval.id,
                Some(&format!("timeout={expiry_secs}s")),
            ),
        )
        .await;
        Ok(ApprovalTicket {
            approval_id,
            receiver,
        })
    }

    /// Applies a human decision from a paired panel session.
    pub(crate) async fn resolve(
        &self,
        id: &str,
        approve: bool,
        actor: &str,
        actor_session_id: Option<String>,
    ) -> Result<ResolvedApproval, ApprovalResolveError> {
        self.prune_expired().await;
        let now = (self.clock)();
        let mut resolved_entry: Option<(PendingEntry, ApprovalResolution)> = None;
        let mut expired_entry: Option<(PendingEntry, ApprovalResolution)> = None;
        {
            let mut inner = lock_inner(&self.inner);
            if let Some(entry) = inner.pending.remove(id) {
                if now >= entry.approval.expires_at {
                    inner.mark_resolved(id, now, ApprovalDecision::Expired);
                    let resolution = ApprovalResolution {
                        decision: ApprovalDecision::Expired,
                        actor: "system".to_string(),
                        actor_session_id: None,
                        reason: "approval request expired before a decision".to_string(),
                        resolved_at: now,
                    };
                    expired_entry = Some((entry, resolution));
                } else {
                    let decision = if approve {
                        ApprovalDecision::Approved
                    } else {
                        ApprovalDecision::Denied
                    };
                    inner.mark_resolved(id, now, decision);
                    let reason = if approve {
                        "approved via paired panel session".to_string()
                    } else {
                        "denied via paired panel session".to_string()
                    };
                    let resolution = ApprovalResolution {
                        decision,
                        actor: actor.to_string(),
                        actor_session_id,
                        reason,
                        resolved_at: now,
                    };
                    resolved_entry = Some((entry, resolution));
                }
            } else if let Some((_, decision)) = inner.resolved.get(id) {
                return Err(match decision {
                    ApprovalDecision::Expired => ApprovalResolveError::Expired,
                    ApprovalDecision::Approved | ApprovalDecision::Denied => {
                        ApprovalResolveError::AlreadyResolved
                    }
                });
            } else {
                return Err(ApprovalResolveError::NotFound);
            }
        }
        if let Some((mut entry, resolution)) = expired_entry {
            self.finish_resolution(&entry.approval, &resolution).await;
            if let Some(sender) = entry.waiter.take() {
                let _ = sender.send(resolution);
            }
            return Err(ApprovalResolveError::Expired);
        }
        let (mut entry, resolution) = resolved_entry.expect("resolved entry must exist");
        self.finish_resolution(&entry.approval, &resolution).await;
        if let Some(sender) = entry.waiter.take() {
            let _ = sender.send(resolution.clone());
        }
        Ok(ResolvedApproval {
            approval: entry.approval,
            resolution,
        })
    }

    /// Removes a pending request due to timeout, cancellation or shutdown.
    /// Returns false when the request was already resolved or expired.
    pub(crate) async fn cancel(&self, id: &str, decision: ApprovalDecision, reason: &str) -> bool {
        let now = (self.clock)();
        let removed = {
            let mut inner = lock_inner(&self.inner);
            if let Some(entry) = inner.pending.remove(id) {
                inner.mark_resolved(id, now, decision);
                Some((
                    entry.approval,
                    approval_resolution(decision, "system", None, reason, now),
                ))
            } else {
                None
            }
        };
        let Some((approval, resolution)) = removed else {
            return false;
        };
        self.finish_resolution(&approval, &resolution).await;
        true
    }

    async fn prune_expired(&self) {
        let now = (self.clock)();
        let mut expired: Vec<(PendingEntry, ApprovalResolution)> = Vec::new();
        {
            let mut inner = lock_inner(&self.inner);
            inner.prune_resolved(now);
            let ids: Vec<String> = inner
                .pending
                .iter()
                .filter(|(_, entry)| entry.approval.expires_at <= now)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(entry) = inner.pending.remove(&id) {
                    inner.mark_resolved(&id, now, ApprovalDecision::Expired);
                    let resolution = ApprovalResolution {
                        decision: ApprovalDecision::Expired,
                        actor: "system".to_string(),
                        actor_session_id: None,
                        reason: "approval request expired before a decision".to_string(),
                        resolved_at: now,
                    };
                    expired.push((entry, resolution));
                }
            }
        }
        for (mut entry, resolution) in expired {
            self.finish_resolution(&entry.approval, &resolution).await;
            if let Some(sender) = entry.waiter.take() {
                let _ = sender.send(resolution);
            }
        }
    }

    async fn finish_resolution(&self, approval: &PendingApproval, resolution: &ApprovalResolution) {
        self.publish_resolved(approval, resolution);
        let (action, outcome) = match resolution.decision {
            ApprovalDecision::Approved => ("tool_approval_approved", "approved"),
            ApprovalDecision::Denied => ("tool_approval_denied", "denied"),
            ApprovalDecision::Expired => ("tool_approval_expired", "expired"),
        };
        let extra = match &resolution.actor_session_id {
            Some(session_id) => {
                format!(
                    "reason={} panel_session={}",
                    bounded_label(&resolution.reason, 96),
                    bounded_label(session_id, 64)
                )
            }
            None => format!("reason={}", bounded_label(&resolution.reason, 96)),
        };
        self.record_audit(
            &resolution.actor,
            action,
            Some(&approval.session_id),
            outcome,
            &approval_summary(&approval.tool_name, &approval.id, Some(&extra)),
        )
        .await;
    }

    async fn record_rejected(&self, actor: &str, session_id: &str, tool_name: &str, reason: &str) {
        let summary = format!(
            "tool={} reason={}",
            bounded_label(tool_name, 64),
            bounded_label(reason, 128)
        );
        self.record_audit(
            actor,
            "tool_approval_denied",
            valid_identifier(session_id, MAX_APPROVAL_SESSION_ID_BYTES).then_some(session_id),
            "denied",
            &summary,
        )
        .await;
    }

    fn publish_requested(&self, approval: &PendingApproval) {
        self.events.publish(
            &approval.session_id,
            EventRecord::ToolApprovalRequested {
                approval_id: approval.id.clone(),
                tool_name: approval.tool_name.clone(),
                arguments_json: approval.arguments_json.clone(),
                created_at: approval.created_at,
                expires_at: approval.expires_at,
            },
        );
    }

    fn publish_resolved(&self, approval: &PendingApproval, resolution: &ApprovalResolution) {
        self.events.publish(
            &approval.session_id,
            EventRecord::ToolApprovalResolved {
                approval_id: approval.id.clone(),
                tool_name: approval.tool_name.clone(),
                decision: resolution.decision.as_str().to_string(),
                reason: resolution.reason.clone(),
                actor: resolution.actor.clone(),
                resolved_at: resolution.resolved_at,
            },
        );
    }

    async fn record_audit(
        &self,
        actor: &str,
        action: &str,
        session_id: Option<&str>,
        outcome: &str,
        summary: &str,
    ) {
        let timestamp = (self.clock)();
        let mut store = self.store.lock().await;
        if store
            .append_audit_event(&AuditEventInput {
                timestamp,
                actor,
                action,
                session_id,
                task_id: None,
                outcome,
                summary,
            })
            .is_err()
        {
            log_event(
                "warn",
                "audit_write_failed",
                serde_json::json!({"action": action, "kind": "store_error"}),
            );
        }
    }

    fn abandon_sync(self: &Arc<Self>, id: &str) {
        let now = (self.clock)();
        let removed = {
            let mut inner = lock_inner(&self.inner);
            if let Some(entry) = inner.pending.remove(id) {
                inner.mark_resolved(id, now, ApprovalDecision::Denied);
                Some((
                    entry.approval,
                    approval_resolution(
                        ApprovalDecision::Denied,
                        "system",
                        None,
                        "tool approval waiter dropped",
                        now,
                    ),
                ))
            } else {
                None
            }
        };
        let Some((approval, resolution)) = removed else {
            return;
        };
        self.publish_resolved(&approval, &resolution);
        let manager = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                manager
                    .record_audit(
                        "system",
                        "tool_approval_denied",
                        Some(&approval.session_id),
                        "denied",
                        &approval_summary(
                            &approval.tool_name,
                            &approval.id,
                            Some("reason=waiter_dropped"),
                        ),
                    )
                    .await;
            });
        }
    }
}

fn approval_resolution(
    decision: ApprovalDecision,
    actor: &str,
    actor_session_id: Option<String>,
    reason: &str,
    resolved_at: i64,
) -> ApprovalResolution {
    ApprovalResolution {
        decision,
        actor: actor.to_string(),
        actor_session_id,
        reason: reason.to_string(),
        resolved_at,
    }
}

fn approval_summary(tool_name: &str, approval_id: &str, extra: Option<&str>) -> String {
    let mut summary = format!(
        "tool={} approval_id={}",
        bounded_label(tool_name, 64),
        bounded_label(approval_id, 64)
    );
    if let Some(extra) = extra {
        summary.push(' ');
        summary.push_str(extra);
    }
    summary
}

fn bounded_label(value: &str, max_bytes: usize) -> String {
    let redacted = tacet_core::redact::redact_secrets(value);
    let cleaned: String = redacted
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    truncate_utf8(&cleaned, max_bytes)
}

fn sanitize_bounded(value: &str, max_bytes: usize) -> String {
    let redacted = tacet_core::redact::redact_secrets(value);
    let cleaned: String = redacted
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' && ch != '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    format!("{}{}", truncate_utf8(&cleaned, budget), TRUNCATION_MARKER)
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

fn sanitize_identifier(value: &str, max_bytes: usize) -> String {
    truncate_utf8(&value.replace(char::is_control, " "), max_bytes)
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

fn lock_inner(inner: &StdMutex<Inner>) -> StdMutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Returns true when the daemon interactive gate must ask for approval.
pub(crate) fn requires_approval(tool_name: &str) -> bool {
    GATED_TOOLS.contains(&tool_name)
}

/// Permission gate that routes mutating tool calls through the approval
/// manager and lets read-only tools pass through immediately.
pub(crate) struct DaemonApprovalGate {
    manager: Arc<ApprovalManager>,
    session_id: String,
    timeout: Duration,
    cancellation: CancellationToken,
    shutdown: CancellationToken,
    actor: String,
}

impl DaemonApprovalGate {
    pub(crate) fn new(
        manager: Arc<ApprovalManager>,
        session_id: String,
        timeout: Duration,
        cancellation: CancellationToken,
        shutdown: CancellationToken,
        actor: String,
    ) -> Self {
        Self {
            manager,
            session_id,
            timeout,
            cancellation,
            shutdown,
            actor,
        }
    }
}

struct PendingApprovalGuard {
    manager: Arc<ApprovalManager>,
    approval_id: String,
    armed: bool,
}

impl PendingApprovalGuard {
    fn new(manager: Arc<ApprovalManager>, approval_id: String) -> Self {
        Self {
            manager,
            approval_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingApprovalGuard {
    fn drop(&mut self) {
        if self.armed {
            self.manager.abandon_sync(&self.approval_id);
        }
    }
}

impl ToolPermissionGate for DaemonApprovalGate {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        let tool_name = tool_name.to_string();
        let arguments_json = arguments_json.to_string();
        let manager = Arc::clone(&self.manager);
        let session_id = self.session_id.clone();
        let timeout = self.timeout;
        let cancellation = self.cancellation.clone();
        let shutdown = self.shutdown.clone();
        let actor = self.actor.clone();
        Box::pin(async move {
            if !requires_approval(&tool_name) {
                return ToolPermissionDecision::Allow;
            }
            let ticket = match manager
                .request(&actor, &session_id, &tool_name, &arguments_json)
                .await
            {
                Ok(ticket) => ticket,
                Err(reject) => return ToolPermissionDecision::Deny(reject.reason),
            };
            let approval_id = ticket.approval_id;
            let mut receiver = ticket.receiver;
            let mut guard = PendingApprovalGuard::new(Arc::clone(&manager), approval_id.clone());
            let deadline = tokio::time::Instant::now() + timeout;
            let resolution = tokio::select! {
                biased;
                received = &mut receiver => {
                    guard.disarm();
                    match received {
                        Ok(resolution) => resolution,
                        Err(_) => {
                            return ToolPermissionDecision::Deny(
                                "tool approval request cancelled".to_string(),
                            );
                        }
                    }
                }
                _ = cancellation.cancelled() => {
                    guard.disarm();
                    let reason = "tool approval cancelled: turn interrupted";
                    manager
                        .cancel(&approval_id, ApprovalDecision::Denied, reason)
                        .await;
                    return ToolPermissionDecision::Deny(reason.to_string());
                }
                _ = shutdown.cancelled() => {
                    guard.disarm();
                    let reason = "tool approval cancelled: daemon shutting down";
                    manager
                        .cancel(&approval_id, ApprovalDecision::Denied, reason)
                        .await;
                    return ToolPermissionDecision::Deny(reason.to_string());
                }
                _ = tokio::time::sleep_until(deadline) => {
                    guard.disarm();
                    let reason = format!(
                        "tool approval timed out after {}",
                        format_timeout(timeout)
                    );
                    manager
                        .cancel(&approval_id, ApprovalDecision::Expired, &reason)
                        .await;
                    return ToolPermissionDecision::Deny(reason);
                }
            };
            match resolution.decision {
                ApprovalDecision::Approved => ToolPermissionDecision::Allow,
                ApprovalDecision::Denied | ApprovalDecision::Expired => {
                    ToolPermissionDecision::Deny(resolution.reason)
                }
            }
        })
    }
}

fn format_timeout(timeout: Duration) -> String {
    if timeout.as_secs() > 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tacet_core::cancellation::CancellationToken;
    use tacet_core::permissions::ToolPermissionDecision;
    use tacet_store::Store;

    use super::*;
    use crate::api::EventHub;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempStore {
        path: std::path::PathBuf,
    }

    impl TempStore {
        fn new(label: &str) -> Self {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "tacet_approval_{label}_{}_{ts}_{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self {
                path: dir.join("store.sqlite"),
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    fn test_manager(
        timeout: Option<Duration>,
        max_pending: usize,
        clock_value: i64,
    ) -> (Arc<ApprovalManager>, Arc<AtomicI64>, TempStore) {
        let temp = TempStore::new("manager");
        let store = Arc::new(AsyncMutex::new(Store::open(&temp.path).unwrap()));
        let clock_value = Arc::new(AtomicI64::new(clock_value));
        let clock_handle = Arc::clone(&clock_value);
        let clock: Clock = Arc::new(move || clock_handle.load(Ordering::SeqCst));
        let events = Arc::new(EventHub::new(64, Arc::clone(&clock)));
        let manager = Arc::new(ApprovalManager::new(
            events,
            store,
            clock,
            timeout,
            max_pending,
        ));
        (manager, clock_value, temp)
    }

    async fn wait_for_pending(
        manager: &Arc<ApprovalManager>,
        count: usize,
    ) -> Vec<PendingApproval> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let pending = manager.list().await;
            if pending.len() >= count {
                return pending;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {count} pending approval(s)"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn audit_actions(manager: &Arc<ApprovalManager>) -> Vec<String> {
        let store = manager.store.lock().await;
        store
            .list_audit_events(100, None)
            .unwrap()
            .into_iter()
            .map(|event| event.action)
            .collect()
    }

    fn gate(manager: &Arc<ApprovalManager>, timeout: Duration) -> Arc<DaemonApprovalGate> {
        Arc::new(DaemonApprovalGate::new(
            Arc::clone(manager),
            "session-1".to_string(),
            timeout,
            CancellationToken::new(),
            CancellationToken::new(),
            "api".to_string(),
        ))
    }

    #[tokio::test]
    async fn approval_gate_allows_approved_mutating_tool_and_redacts_args() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let gate = gate(&manager, Duration::from_secs(5));
        assert_eq!(
            gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Allow
        );
        assert!(manager.list().await.is_empty());

        let secret = format!("sk-{}", "abcdefghijklmnopqrstuvwxyz012345");
        let args = format!(r#"{{"path":"a.txt","content":"{secret}"}}"#);
        let task = {
            let gate = Arc::clone(&gate);
            let args = args.clone();
            tokio::spawn(async move { gate.check("write_file", &args).await })
        };
        let pending = wait_for_pending(&manager, 1).await;
        assert_eq!(pending[0].session_id, "session-1");
        assert_eq!(pending[0].tool_name, "write_file");
        assert!(!pending[0].arguments_json.contains(&secret));
        assert!(pending[0].arguments_json.contains("[redacted]"));

        let resolved = manager
            .resolve(
                &pending[0].id,
                true,
                "panel",
                Some("panel-session-id".to_string()),
            )
            .await
            .unwrap();
        assert_eq!(resolved.resolution.decision, ApprovalDecision::Approved);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            ToolPermissionDecision::Allow
        );
        assert!(manager.list().await.is_empty());
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_requested".to_string()));
        assert!(actions.contains(&"tool_approval_approved".to_string()));
    }

    #[tokio::test]
    async fn approval_gate_denies_when_denied_by_panel() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let gate = gate(&manager, Duration::from_secs(5));
        let task = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { gate.check("run_shell", r#"{"command":"echo hi"}"#).await })
        };
        let pending = wait_for_pending(&manager, 1).await;
        let resolved = manager
            .resolve(
                &pending[0].id,
                false,
                "panel",
                Some("panel-session-id".to_string()),
            )
            .await
            .unwrap();
        assert_eq!(resolved.resolution.decision, ApprovalDecision::Denied);
        let decision = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(decision, ToolPermissionDecision::Deny(reason) if reason.contains("denied"))
        );
        assert!(manager.list().await.is_empty());
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_denied".to_string()));
    }

    #[tokio::test]
    async fn approval_gate_timeout_defaults_to_deny_and_cleans_up() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_millis(60)), 4, 1_000);
        let gate = gate(&manager, Duration::from_millis(60));
        let decision = tokio::time::timeout(
            Duration::from_secs(2),
            gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#),
        )
        .await
        .unwrap();
        assert!(
            matches!(decision, ToolPermissionDecision::Deny(ref reason) if reason.contains("timed out"))
        );
        assert!(manager.list().await.is_empty());
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_expired".to_string()));
    }

    #[tokio::test]
    async fn approval_manager_prunes_expired_entries_and_wakes_waiter() {
        let timeout = Duration::from_secs(60);
        let (manager, clock, _temp) = test_manager(Some(timeout), 4, 1_000);
        let approval_gate = gate(&manager, Duration::from_secs(30));
        let task = {
            let gate = Arc::clone(&approval_gate);
            tokio::spawn(async move {
                gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        assert_eq!(pending[0].expires_at, 1_060);
        // Advance the daemon clock beyond expiry and trigger cleanup via list.
        clock.store(1_061, Ordering::SeqCst);
        assert!(manager.list().await.is_empty());
        let decision = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(decision, ToolPermissionDecision::Deny(ref reason) if reason.contains("expired"))
        );
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_expired".to_string()));

        // A resolve on the already-expired id is structured, never a silent allow.
        assert_eq!(
            manager
                .resolve(&pending[0].id, true, "panel", None)
                .await
                .unwrap_err(),
            ApprovalResolveError::Expired
        );

        // A pending entry that expires before any decision is denied by
        // default on the next resolve/list and reported as expired.
        let approval_gate2 = gate(&manager, Duration::from_secs(30));
        let task2 = {
            let approval_gate2 = Arc::clone(&approval_gate2);
            tokio::spawn(async move {
                approval_gate2
                    .check("edit_file", r#"{"path":"b.txt"}"#)
                    .await
            })
        };
        let pending2 = wait_for_pending(&manager, 1).await;
        clock.store(1_200, Ordering::SeqCst);
        assert_eq!(
            manager
                .resolve(&pending2[0].id, true, "panel", None)
                .await
                .unwrap_err(),
            ApprovalResolveError::Expired
        );
        let decision2 = tokio::time::timeout(Duration::from_secs(2), task2)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(decision2, ToolPermissionDecision::Deny(ref reason) if reason.contains("expired"))
        );
    }

    #[tokio::test]
    async fn approval_manager_bounds_pending_requests() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 1, 1_000);
        let gate = gate(&manager, Duration::from_secs(5));
        let first = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        let second = gate.check("run_shell", r#"{"command":"echo hi"}"#).await;
        assert!(
            matches!(second, ToolPermissionDecision::Deny(ref reason) if reason.contains("queue is full"))
        );
        assert_eq!(manager.list().await.len(), 1);
        manager
            .resolve(&pending[0].id, true, "panel", None)
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), first)
                .await
                .unwrap()
                .unwrap(),
            ToolPermissionDecision::Allow
        );
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_denied".to_string()));
    }

    #[tokio::test]
    async fn approval_gate_cancellation_and_shutdown_default_to_deny() {
        // Turn cancellation token.
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let cancel = CancellationToken::new();
        let gate = Arc::new(DaemonApprovalGate::new(
            Arc::clone(&manager),
            "session-1".to_string(),
            Duration::from_secs(5),
            cancel.clone(),
            CancellationToken::new(),
            "api".to_string(),
        ));
        let task = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        cancel.cancel();
        let decision = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(decision, ToolPermissionDecision::Deny(ref reason) if reason.contains("interrupted"))
        );
        assert!(manager.list().await.is_empty());
        assert_eq!(
            manager
                .resolve(&pending[0].id, true, "panel", None)
                .await
                .unwrap_err(),
            ApprovalResolveError::AlreadyResolved
        );

        // Daemon shutdown token.
        let shutdown = CancellationToken::new();
        let gate = Arc::new(DaemonApprovalGate::new(
            Arc::clone(&manager),
            "session-1".to_string(),
            Duration::from_secs(5),
            CancellationToken::new(),
            shutdown.clone(),
            "api".to_string(),
        ));
        let task = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move { gate.check("run_shell", r#"{"command":"echo hi"}"#).await })
        };
        wait_for_pending(&manager, 1).await;
        shutdown.cancel();
        let decision = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(decision, ToolPermissionDecision::Deny(ref reason) if reason.contains("shutting down"))
        );
        assert!(manager.list().await.is_empty());
        let actions = audit_actions(&manager).await;
        assert!(actions.contains(&"tool_approval_denied".to_string()));
    }

    #[tokio::test]
    async fn approval_gate_dropped_waiter_is_denied_and_removed() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let gate = gate(&manager, Duration::from_secs(5));
        let task = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        task.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if manager.list().await.is_empty() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "dropped waiter pending approval was not cleaned up"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            manager
                .resolve(&pending[0].id, true, "panel", None)
                .await
                .unwrap_err(),
            ApprovalResolveError::AlreadyResolved
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let actions = audit_actions(&manager).await;
            if actions.contains(&"tool_approval_denied".to_string()) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "dropped waiter denial audit was not recorded"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn strict_agent_rules_run_before_interactive_approval() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let rules = tacet_core::permissions::PermissionRulesConfig::from_json(
            r#"{
                "allow": [{"tool": "write_file"}],
                "agents": {"dev-agent": {"allow": [{"tool": "write_file"}]}}
            }"#,
        )
        .unwrap();
        let inner = gate(&manager, Duration::from_secs(5));
        let undefined = crate::daemon::build_daemon_permission_gate_with_inner(
            Some(rules.clone()),
            Some(("ghost", Some("ops"))),
            Arc::clone(&inner) as Arc<dyn ToolPermissionGate>,
        );
        assert!(matches!(
            undefined.check("write_file", r#"{"path":"a.txt","content":"x"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("no permissions configured")
        ));
        assert!(manager.list().await.is_empty());

        let agent = crate::daemon::build_daemon_permission_gate_with_inner(
            Some(rules),
            Some(("dev-agent", Some("dev"))),
            inner as Arc<dyn ToolPermissionGate>,
        );
        assert!(matches!(
            agent.check("run_shell", r#"{"command":"echo hi"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("not allowed")
        ));
        assert!(manager.list().await.is_empty());

        let agent = Arc::new(agent);
        let task = {
            let agent = Arc::clone(&agent);
            tokio::spawn(async move {
                agent
                    .check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        assert_eq!(pending[0].tool_name, "write_file");
        manager
            .resolve(&pending[0].id, true, "panel", None)
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            ToolPermissionDecision::Allow
        );
    }

    #[tokio::test]
    async fn daemon_wide_allow_rule_still_requires_interactive_approval() {
        let (manager, _clock, _temp) = test_manager(Some(Duration::from_secs(5)), 4, 1_000);
        let rules = tacet_core::permissions::PermissionRulesConfig::from_json(
            r#"{"allow": [{"tool": "write_file"}, {"tool": "run_shell"}]}"#,
        )
        .unwrap();
        let inner = gate(&manager, Duration::from_secs(5));
        let gate = Arc::new(crate::daemon::build_daemon_permission_gate_with_inner(
            Some(rules),
            None,
            inner as Arc<dyn ToolPermissionGate>,
        ));
        let task = {
            let gate = Arc::clone(&gate);
            tokio::spawn(async move {
                gate.check("write_file", r#"{"path":"a.txt","content":"x"}"#)
                    .await
            })
        };
        let pending = wait_for_pending(&manager, 1).await;
        assert_eq!(pending[0].tool_name, "write_file");
        assert_eq!(pending[0].session_id, "session-1");
        manager
            .resolve(&pending[0].id, true, "panel", None)
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            ToolPermissionDecision::Allow
        );
    }
}
