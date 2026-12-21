//! GitHub polling trigger engine (Lot F): deduplication, bounded queue,
//! per-trigger budgets, action policy and structured audit. No webhooks.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(crate) const TRIGGER_STATE_PATH: &str = ".tacet/triggers-state.json";
pub(crate) const DEFAULT_CAPACITY: usize = 16;
pub(crate) const DEFAULT_MAX_CI_RETRIES: u32 = 2;
pub(crate) const DEFAULT_MAX_DISPATCHES: u32 = 4;
pub(crate) const DEFAULT_AUDIT_CAP: usize = 128;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventKind {
    IssueReady,
    PrComment,
    CiFailed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TriggerAction {
    ReadOnly,
    Comment,
    OpenPr,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentRole {
    Dev,
    Reviewer,
    Ops,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerRule {
    pub kind: EventKind,
    pub agent: String,
    pub role: AgentRole,
    pub allowed_action: TriggerAction,
    pub max_retries: u32,
    pub max_dispatches: u32,
}

impl TriggerRule {
    pub(crate) fn authorize(&self, requested: TriggerAction) -> Result<(), String> {
        if requested <= self.allowed_action {
            Ok(())
        } else {
            let (kind, allowed) = (self.kind, self.allowed_action);
            Err(format!(
                "action {requested:?} denied for {} on {kind:?} (allowed {allowed:?})",
                self.agent
            ))
        }
    }
}

#[rustfmt::skip]
fn rule(kind: EventKind, agent: &str, role: AgentRole, allowed: TriggerAction, retries: u32) -> TriggerRule {
    TriggerRule {
        kind,
        agent: agent.into(),
        role,
        allowed_action: allowed,
        max_retries: retries,
        max_dispatches: DEFAULT_MAX_DISPATCHES,
    }
}

pub(crate) fn default_rules() -> Vec<TriggerRule> {
    use AgentRole::{Dev, Reviewer};
    use EventKind::{CiFailed, IssueReady, PrComment};
    use TriggerAction::{Comment, OpenPr};
    vec![
        rule(IssueReady, "dev-agent", Dev, OpenPr, 0),
        rule(PrComment, "reviewer-agent", Reviewer, Comment, 0),
        rule(CiFailed, "dev-agent", Dev, OpenPr, DEFAULT_MAX_CI_RETRIES),
    ]
}

/// Synthetic poll snapshot. Tuples are `(pr_number, comment_id)` for comments
/// and `(pr_number, head_sha)` for red CI checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct PollSnapshot {
    pub repo: String,
    pub ready_issues: Vec<u64>,
    pub pr_comments: Vec<(u64, u64)>,
    pub ci_failures: Vec<(u64, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerEvent {
    pub kind: EventKind,
    pub repo: String,
    pub target: u64,
    pub dedup_key: String,
}

#[rustfmt::skip]
impl PollSnapshot {
    fn event(kind: EventKind, repo: &str, target: u64, key: String) -> TriggerEvent {
        TriggerEvent { kind, repo: repo.to_string(), target, dedup_key: key }
    }

    pub(crate) fn events(&self) -> Vec<TriggerEvent> {
        let mut out = Vec::new();
        for &n in &self.ready_issues {
            let key = format!("issue_ready:{}:{n}", self.repo);
            out.push(Self::event(EventKind::IssueReady, &self.repo, n, key));
        }
        for &(pr, cid) in &self.pr_comments {
            let key = format!("pr_comment:{}:{pr}:{cid}", self.repo);
            out.push(Self::event(EventKind::PrComment, &self.repo, pr, key));
        }
        for (pr, sha) in &self.ci_failures {
            let key = format!("ci_failed:{}:{pr}:{sha}", self.repo);
            out.push(Self::event(EventKind::CiFailed, &self.repo, *pr, key));
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct QueuedTrigger {
    pub dedup_key: String,
    pub kind: EventKind,
    pub repo: String,
    pub target: u64,
    pub agent: String,
    pub role: AgentRole,
    pub allowed_action: TriggerAction,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TriggerOutcome {
    Enqueued,
    Duplicate,
    QueueFull,
    RetryBudgetExhausted,
    TriggerBudgetExhausted,
    PolicyDenied,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct TriggerAuditRecord {
    pub timestamp: u64,
    pub dedup_key: String,
    pub kind: EventKind,
    pub outcome: TriggerOutcome,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct TriggerState {
    pub seen: BTreeSet<String>,
    pub queue: VecDeque<QueuedTrigger>,
    pub retries: BTreeMap<String, u32>,
    pub dispatches: BTreeMap<String, u32>,
    pub audit: Vec<TriggerAuditRecord>,
    pub dropped_overflow: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TriggerConfig {
    pub capacity: usize,
    pub audit_cap: usize,
}

impl Default for TriggerConfig {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_CAPACITY,
            audit_cap: DEFAULT_AUDIT_CAP,
        }
    }
}

pub(crate) struct TriggerEngine {
    state_path: PathBuf,
    config: TriggerConfig,
    rules: Vec<TriggerRule>,
    state: TriggerState,
}

#[rustfmt::skip]
impl TriggerEngine {
    pub(crate) fn open(path: impl Into<PathBuf>, config: TriggerConfig) -> Result<Self, String> {
        let state_path = path.into();
        let state = load_state(&state_path)?;
        Ok(Self { state_path, config, rules: default_rules(), state })
    }

    pub(crate) fn state(&self) -> &TriggerState {
        &self.state
    }

    pub(crate) fn save(&self) -> Result<(), String> {
        save_state(&self.state_path, &self.state)
    }

    fn emit(&mut self, e: &TriggerEvent, ts: u64, outcome: TriggerOutcome, detail: String, out: &mut Vec<TriggerAuditRecord>) {
        let record = TriggerAuditRecord {
            timestamp: ts,
            dedup_key: e.dedup_key.clone(),
            kind: e.kind,
            outcome,
            detail,
        };
        self.state.audit.push(record.clone());
        let cap = self.config.audit_cap.max(1);
        if self.state.audit.len() > cap {
            let excess = self.state.audit.len() - cap;
            self.state.audit.drain(0..excess);
        }
        out.push(record);
    }

    pub(crate) fn ingest_snapshot(&mut self, snapshot: &PollSnapshot, ts: u64) -> Vec<TriggerAuditRecord> {
        use TriggerOutcome::*;
        let mut emitted = Vec::new();
        for event in snapshot.events() {
            if !self.state.seen.insert(event.dedup_key.clone()) {
                self.emit(&event, ts, Duplicate, "seen".into(), &mut emitted);
                continue;
            }
            let Some(rule) = self.rules.iter().find(|r| r.kind == event.kind).cloned() else {
                continue;
            };
            let retry_key = format!("ci_retry:{}:{}", event.repo, event.target);
            if event.kind == EventKind::CiFailed {
                let used = self.state.retries.get(&retry_key).copied().unwrap_or(0);
                if used >= rule.max_retries {
                    let detail = format!("max_retries {} reached", rule.max_retries);
                    self.emit(&event, ts, RetryBudgetExhausted, detail, &mut emitted);
                    continue;
                }
            }
            let dispatch_key = format!("{:?}:{}:{}", event.kind, event.repo, event.target);
            let dispatched = self.state.dispatches.get(&dispatch_key).copied().unwrap_or(0);
            if dispatched >= rule.max_dispatches {
                let detail = format!("max_dispatches {} reached", rule.max_dispatches);
                self.emit(&event, ts, TriggerBudgetExhausted, detail, &mut emitted);
                continue;
            }
            if self.state.queue.len() >= self.config.capacity {
                self.state.dropped_overflow += 1;
                let detail = format!("capacity {} reached", self.config.capacity);
                self.emit(&event, ts, QueueFull, detail, &mut emitted);
                continue;
            }
            self.state.queue.push_back(QueuedTrigger {
                dedup_key: event.dedup_key.clone(),
                kind: event.kind,
                repo: event.repo.clone(),
                target: event.target,
                agent: rule.agent.clone(),
                role: rule.role,
                allowed_action: rule.allowed_action,
            });
            if event.kind == EventKind::CiFailed {
                *self.state.retries.entry(retry_key).or_insert(0) += 1;
            }
            *self.state.dispatches.entry(dispatch_key).or_insert(0) += 1;
            let detail = format!("agent={} role={:?} action={:?}", rule.agent, rule.role, rule.allowed_action);
            self.emit(&event, ts, Enqueued, detail, &mut emitted);
        }
        emitted
    }

    pub(crate) fn authorize_action(&mut self, kind: EventKind, requested: TriggerAction, ts: u64) -> Result<(), String> {
        let Some(rule) = self.rules.iter().find(|r| r.kind == kind).cloned() else {
            return Err(format!("no rule for {kind:?}"));
        };
        if let Err(reason) = rule.authorize(requested) {
            let event = TriggerEvent { kind, repo: String::new(), target: 0, dedup_key: format!("policy:{kind:?}") };
            let mut emitted = Vec::new();
            let detail = format!("requested={requested:?} {reason}");
            self.emit(&event, ts, TriggerOutcome::PolicyDenied, detail, &mut emitted);
            return Err(reason);
        }
        Ok(())
    }
}

pub(crate) fn load_state(path: &Path) -> Result<TriggerState, String> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("invalid trigger state: {e}")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(TriggerState::default()),
        Err(e) => Err(format!("read trigger state `{}`: {e}", path.display())),
    }
}

pub(crate) fn save_state(path: &Path, state: &TriggerState) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("create trigger dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, format!("{json}\n")).map_err(|e| e.to_string())?;
    fs::rename(&temp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use TriggerOutcome::*;

    fn temp_engine(label: &str, config: TriggerConfig) -> (TriggerEngine, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tacet_triggers_{label}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("triggers-state.json");
        (TriggerEngine::open(&path, config).unwrap(), dir)
    }
    fn snap() -> PollSnapshot {
        PollSnapshot { repo: "example/repo".into(), ..Default::default() }
    }
    fn outcomes(records: &[TriggerAuditRecord]) -> Vec<TriggerOutcome> {
        records.iter().map(|r| r.outcome).collect()
    }
    fn ingest(engine: &mut TriggerEngine, snapshot: &PollSnapshot, ts: u64) -> Vec<TriggerOutcome> {
        outcomes(&engine.ingest_snapshot(snapshot, ts))
    }
    #[test]
    fn deduplication_persists_across_reopen() {
        let (mut engine, dir) = temp_engine("dedup", TriggerConfig::default());
        let mut snapshot = snap();
        snapshot.ready_issues = vec![42];
        assert_eq!(ingest(&mut engine, &snapshot, 100), vec![Enqueued]);
        assert_eq!(ingest(&mut engine, &snapshot, 101), vec![Duplicate]);
        assert_eq!(engine.state().queue[0].agent, "dev-agent");
        engine.save().unwrap();
        let mut reopened = TriggerEngine::open(dir.join("triggers-state.json"), TriggerConfig::default()).unwrap();
        assert_eq!(ingest(&mut reopened, &snapshot, 102), vec![Duplicate]);
        assert_eq!((reopened.state().queue.len(), reopened.state().audit.len()), (1, 3));
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn bounded_queue_drops_overflow() {
        let (mut engine, dir) = temp_engine("bounded", TriggerConfig { capacity: 1, audit_cap: 10 });
        let mut snapshot = snap();
        snapshot.ready_issues = vec![1, 2, 3];
        assert_eq!(ingest(&mut engine, &snapshot, 200), vec![Enqueued, QueueFull, QueueFull]);
        assert_eq!((engine.state().queue.len(), engine.state().dropped_overflow), (1, 2));
        assert_eq!(engine.state().queue[0].target, 1);
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn ci_failed_retries_are_capped() {
        let (mut engine, dir) = temp_engine("ci", TriggerConfig::default());
        let mut seen = Vec::new();
        for (i, sha) in ["sha-1", "sha-2", "sha-3", "sha-4"].iter().enumerate() {
            let mut snapshot = snap();
            snapshot.ci_failures = vec![(7, (*sha).into())];
            seen.extend(ingest(&mut engine, &snapshot, 300 + i as u64));
        }
        let expected = [Enqueued, Enqueued, RetryBudgetExhausted, RetryBudgetExhausted];
        assert_eq!(seen, expected);
        assert_eq!(engine.state().queue.len(), 2);
        let retries = engine.state().retries.get("ci_retry:example/repo:7");
        assert_eq!(retries, Some(&DEFAULT_MAX_CI_RETRIES));
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn per_trigger_budget_and_action_policy_are_enforced() {
        let (mut engine, dir) = temp_engine("policy", TriggerConfig::default());
        let mut seen = Vec::new();
        for cid in 1..=5 {
            let mut snapshot = snap();
            snapshot.pr_comments = vec![(9, cid)];
            seen.extend(ingest(&mut engine, &snapshot, 400 + cid));
        }
        let expected = [Enqueued, Enqueued, Enqueued, Enqueued, TriggerBudgetExhausted];
        assert_eq!(seen, expected);
        assert_eq!(engine.state().queue.len(), 4);
        assert!(engine.authorize_action(EventKind::PrComment, TriggerAction::Comment, 500).is_ok());
        assert!(engine.authorize_action(EventKind::PrComment, TriggerAction::ReadOnly, 501).is_ok());
        assert!(engine.authorize_action(EventKind::PrComment, TriggerAction::OpenPr, 502).is_err());
        let last = engine.state().audit.last().unwrap();
        assert_eq!((last.kind, last.outcome), (EventKind::PrComment, PolicyDenied));
        let read_only = rule(EventKind::IssueReady, "observer", AgentRole::Ops, TriggerAction::ReadOnly, 0);
        assert!(read_only.authorize(TriggerAction::ReadOnly).is_ok());
        assert!(read_only.authorize(TriggerAction::Comment).is_err());
        assert!(read_only.authorize(TriggerAction::OpenPr).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
