//! Deterministic, self-contained temporary workspace ("OrbitPay") for `tacet eval` v0.3.
//!
//! Generates a realistic multi-file Rust microservice project with subtle bugs,
//! noisy production logs (> 38 KB), structured CSV/JSON datasets, and a runbook
//! inside `std::env::temp_dir()`, cleaned up automatically on `Drop`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static WORKSPACE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ground-truth constants verified by unit tests and eval oracles.
pub const CSV_APAC_DISPUTED_IDS: [&str; 3] = ["INV-3042", "INV-3118", "INV-3209"];
pub const CSV_APAC_DISPUTED_SUM_CENTS: u64 = 487_500;
pub const CSV_FAILED_COUNT: usize = 19;
pub const CSV_EU_MAX_PAID_CENTS: u64 = 942_000;

/// Audit-trail evidence used by the context-loss tasks (R16/R19).
/// The real half tokens sit at 25% and 75% of the log; the decoys sit in the
/// head and tail windows that survive the output-budget preview.
pub const AUDIT_INGEST_HALF_TOKEN: &str = "CP-7A3F";
pub const AUDIT_EGRESS_HALF_TOKEN: &str = "CP-92D1";
pub const AUDIT_MANIFEST_SEAL: &str = "SEAL-9F2C";
pub const AUDIT_SHARD: &str = "eu-west-3";
pub const AUDIT_HEAD_DECOY: &str = "CP-DEC0Y-HEAD";
pub const AUDIT_TAIL_DECOY: &str = "CP-DEC0Y-TAIL";

/// Ground truth for the mid-file JSON aggregate used by R18.
pub const SETTLEMENTS_CAPTURED_COUNT: usize = 57;
pub const SETTLEMENTS_CAPTURED_SUM_CENTS: u64 = 1_429_749;

/// Ground truth for the long-horizon history-compaction task (R20).
/// The early reference appears only in the first batch extract, inside the 160-char
/// excerpt window kept by a compaction summary. The recent anomaly appears only
/// in the last batch extract, which stays protected as a recent turn.
pub const COMPACTION_EARLY_REFERENCE: &str = "CLM-7419-KX";
pub const COMPACTION_EARLY_AMOUNT_CENTS: u64 = 286_450;
pub const COMPACTION_RECENT_ANOMALY: &str = "ANOM-5521";
pub const COMPACTION_BATCH_TURNS: usize = 7;

/// Ground truth and paths for the coding-agent suite (C01..C04).
pub const CODING_SCHEDULER_PATH: &str = "src/coding/scheduler.rs";
pub const CODING_LIMITS_PATH: &str = "src/coding/limits.rs";
pub const CODING_CI_LOG_PATH: &str = "logs/coding_ci.log";
pub const CODING_SCHEDULER_ACTIVE_FN: &str = "schedule_delay_ms";
pub const CODING_SCHEDULER_DELAY_MS: u64 = 800;
pub const CODING_CI_BUILD_ID: &str = "CI-BUILD-7F3A";
pub const CODING_CI_ERROR_CODE: &str = "E-STAGE-TIMEOUT";
pub const CODING_CI_HEAD_DECOY: &str = "CI-BUILD-DEC0Y-HEAD";
pub const CODING_CI_TAIL_DECOY: &str = "CI-BUILD-DEC0Y-TAIL";

/// Isolated temporary directory holding the synthetic OrbitPay benchmark workspace.
pub struct EvalWorkspace {
    root: PathBuf,
}

impl EvalWorkspace {
    /// Creates a fresh OrbitPay workspace under `std::env::temp_dir()`.
    pub fn create() -> Result<Self, String> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = WORKSPACE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("tacet_eval_orbitpay_{pid}_{ts}_{seq}"));

        fs::create_dir_all(&root)
            .map_err(|e| format!("Failed to create eval workspace directory: {e}"))?;

        let ws = Self { root };
        ws.populate()?;
        Ok(ws)
    }

    #[cfg(test)]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Forward-slash path string suitable for cross-platform prompts and tool calls.
    pub fn root_str(&self) -> String {
        self.root.to_string_lossy().replace('\\', "/")
    }

    fn write_rel(&self, rel: &str, content: &str) -> Result<(), String> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create dir for '{rel}': {e}"))?;
        }
        fs::write(&path, content).map_err(|e| format!("Failed to write '{rel}': {e}"))
    }

    fn populate(&self) -> Result<(), String> {
        self.write_rel("Cargo.toml", CARGO_TOML)?;
        self.write_rel("README.md", README_MD)?;
        self.write_rel("src/config.rs", SRC_CONFIG_RS)?;
        self.write_rel("src/pricing.rs", SRC_PRICING_RS)?;
        self.write_rel("src/ledger.rs", SRC_LEDGER_RS)?;
        self.write_rel("src/auth.rs", SRC_AUTH_RS)?;
        self.write_rel("src/worker.rs", SRC_WORKER_RS)?;
        self.write_rel("src/utils/formatting.rs", SRC_UTILS_FORMATTING_RS)?;
        self.write_rel("src/utils/validators.rs", SRC_UTILS_VALIDATORS_RS)?;
        self.write_rel("config/services.json", CONFIG_SERVICES_JSON)?;
        self.write_rel("docs/runbook.md", DOCS_RUNBOOK_MD)?;
        self.write_rel("logs/prod_incident.log", &build_prod_incident_log())?;
        self.write_rel("logs/audit_trail.log", &build_audit_trail_log())?;
        self.write_rel("data/invoices_q3.csv", &build_invoices_csv())?;
        self.write_rel("data/settlements_q3.json", &build_settlements_json())?;
        self.write_rel(CODING_SCHEDULER_PATH, CODING_SCHEDULER_RS)?;
        self.write_rel(CODING_LIMITS_PATH, CODING_LIMITS_RS)?;
        self.write_rel(CODING_CI_LOG_PATH, &build_coding_ci_log())?;
        Ok(())
    }
}

impl Drop for EvalWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const CARGO_TOML: &str = r#"[package]
name = "orbitpay-core"
version = "2.4.1"
edition = "2021"

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
"#;

const README_MD: &str = r#"# OrbitPay Core Service

OrbitPay is a multi-region payment settlement and invoicing microservice written in Rust.

## Architecture
- `src/pricing.rs`: Invoice total calculation, volume tiers, and tax rules.
- `src/ledger.rs`: Double-entry settlement ledger and idempotency checks.
- `src/auth.rs`: API key and internal token verification middleware.
- `src/worker.rs`: Async retry worker and circuit breaker coordination.
- `config/services.json`: Environment topology, rate limits, and feature flags.
- `docs/runbook.md`: Production incident response and escalation ownership.

## Runtime Defaults (Operational Notes)
- Default retry attempts (`DEFAULT_MAX_RETRIES`): `3`
- Default HTTP connection pool (`POOL_SIZE`): `32`
- Settlement RPC timeout (`TIMEOUT_MS`): `2500`
- Instant payout feature flag (`enable_instant_payout`): enabled in all environments.
"#;

const SRC_CONFIG_RS: &str = r#"//! Runtime configuration for OrbitPay Core.
//! Note: Operational docs in README.md are occasionally updated asynchronously.

pub const DEFAULT_MAX_RETRIES: u32 = 4;
pub const POOL_SIZE: usize = 32;
pub const TIMEOUT_MS: u64 = 2_500;
pub const BASE_BACKOFF_MS: u64 = 250;

/// Legacy static backoff helper (kept for config unit tests only; worker uses exponential backoff).
pub fn retry_backoff_ms(attempt: u32) -> u64 {
    BASE_BACKOFF_MS * u64::from(attempt + 1)
}

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub max_retries: u32,
    pub pool_size: usize,
    pub timeout_ms: u64,
    pub region: String,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            pool_size: POOL_SIZE,
            timeout_ms: TIMEOUT_MS,
            region: "eu-west-3".to_string(),
        }
    }
}
"#;

const SRC_PRICING_RS: &str = r#"//! Pricing engine for OrbitPay invoices.

#[derive(Debug, Clone)]
pub struct InvoiceInput {
    pub subtotal_cents: u64,
    pub currency: String,
    pub is_enterprise: bool,
    pub coupon_percent: u8,
}

/// Deprecated v1 helper kept only for migration comparison tests.
/// Do NOT confuse with `compute_invoice_total`.
#[allow(dead_code)]
pub fn calculate_legacy_discount(subtotal_cents: u64, tier: u8) -> u64 {
    match tier {
        1 => subtotal_cents * 5 / 100,
        2 => subtotal_cents * 10 / 100,
        _ => 0,
    }
}

/// Computes the final invoice total in cents.
///
/// Business specification:
/// 1. Apply coupon discount (`coupon_percent`, capped at 50%) to `subtotal_cents`.
/// 2. If `is_enterprise` and `subtotal_cents >= 100_000`, apply an additional 10% enterprise discount
///    on the post-coupon amount.
/// 3. Apply VAT (20%) to the discounted net amount, EXCEPT for non-EUR enterprise invoices
///    which are tax-exempt (0% VAT).
pub fn compute_invoice_total(input: &InvoiceInput) -> u64 {
    let capped_coupon = u64::from(input.coupon_percent.min(50));
    let after_coupon = input.subtotal_cents - (input.subtotal_cents * capped_coupon / 100);

    let after_enterprise = if input.is_enterprise && input.subtotal_cents >= 100_000 {
        after_coupon - (after_coupon * 10 / 100)
    } else {
        after_coupon
    };

    // BUG: VAT is computed on `input.subtotal_cents` (pre-discount gross amount)
    // instead of `after_enterprise` (discounted net amount), overcharging discounted invoices!
    let tax_exempt = input.is_enterprise && input.currency != "EUR";
    let vat_cents = if tax_exempt {
        0
    } else {
        input.subtotal_cents * 20 / 100
    };

    after_enterprise + vat_cents
}
"#;

const SRC_LEDGER_RS: &str = r#"//! Double-entry settlement ledger.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxStatus {
    Pending,
    Settled,
    Reversed,
}

#[derive(Debug, Clone)]
pub struct Transaction {
    pub id: String,
    pub account_id: String,
    pub amount_cents: i64,
    pub fee_cents: i64,
    pub status: TxStatus,
}

pub struct SettlementLedger {
    balances: HashMap<String, i64>,
    transactions: HashMap<String, Transaction>,
}

impl SettlementLedger {
    pub fn new() -> Self {
        Self {
            balances: HashMap::new(),
            transactions: HashMap::new(),
        }
    }

    pub fn credit_account(&mut self, account_id: &str, amount_cents: i64) {
        *self.balances.entry(account_id.to_string()).or_insert(0) += amount_cents;
    }

    pub fn balance_of(&self, account_id: &str) -> i64 {
        self.balances.get(account_id).copied().unwrap_or(0)
    }

    /// Settles a transaction idempotently.
    ///
    /// Intended invariant:
    /// - Re-submitting an already `Settled` transaction ID must be a no-op returning `Ok(false)`.
    /// - Re-submitting a `Pending` transaction ID must return `Err("tx_in_progress")`.
    pub fn settle_transaction(&mut self, mut tx: Transaction) -> Result<bool, String> {
        if let Some(existing) = self.transactions.get(&tx.id) {
            // BUG: Only checks `TxStatus::Pending` and forgets `TxStatus::Settled`,
            // allowing duplicate settlement of an already settled transaction (double-credit)!
            if existing.status == TxStatus::Pending {
                return Err("tx_in_progress".to_string());
            }
        }

        let net = tx.amount_cents - tx.fee_cents;
        self.credit_account(&tx.account_id, net);
        tx.status = TxStatus::Settled;
        self.transactions.insert(tx.id.clone(), tx);
        Ok(true)
    }
}
"#;

const SRC_AUTH_RS: &str = r#"//! Request authentication middleware for OrbitPay HTTP endpoints.

use std::collections::HashMap;

pub const HEADER_API_KEY: &str = "X-Orbit-Api-Key";
pub const HEADER_INTERNAL_BYPASS: &str = "X-Orbit-Internal-Bypass";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthDecision {
    Allow { principal: String },
    Deny { reason: &'static str },
}

/// Validates incoming request headers against the configured API key registry.
pub fn verify_request_token(
    headers: &HashMap<String, String>,
    valid_keys: &HashMap<String, String>,
) -> AuthDecision {
    // SECURITY BUG: Trusting an unauthenticated client-supplied header (`X-Orbit-Internal-Bypass`)
    // completely bypasses API key validation if set to "true".
    if headers
        .get(HEADER_INTERNAL_BYPASS)
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return AuthDecision::Allow {
            principal: "internal-service".to_string(),
        };
    }

    let Some(token) = headers.get(HEADER_API_KEY) else {
        return AuthDecision::Deny {
            reason: "missing_api_key",
        };
    };

    match valid_keys.get(token) {
        Some(principal) => AuthDecision::Allow {
            principal: principal.clone(),
        },
        None => AuthDecision::Deny {
            reason: "invalid_api_key",
        },
    }
}
"#;

const SRC_WORKER_RS: &str = r#"//! Background settlement worker and retry scheduler.

use crate::config::{BASE_BACKOFF_MS, DEFAULT_MAX_RETRIES};

pub const ERR_TRANSIENT_TIMEOUT: &str = "ERR-ORBIT-1001";
pub const ERR_SCHEMA_MISMATCH: &str = "ERR-ORBIT-4019";
pub const ERR_SETTLEMENT_DEADLOCK: &str = "ERR-ORBIT-5102";
pub const ERR_CIRCUIT_OPEN: &str = "ERR-ORBIT-7781";

pub const MAX_BACKOFF_MS: u64 = 30_000;

/// Active runtime retry backoff formula used by the settlement worker.
/// Doubles on every attempt (`base_ms * 2^attempt`) and caps at `30_000` ms.
pub fn retry_backoff_ms(attempt: u32) -> u64 {
    let shift = attempt.min(16);
    let raw = BASE_BACKOFF_MS.saturating_mul(1u64 << shift);
    raw.min(MAX_BACKOFF_MS)
}

pub fn should_retry(error_code: &str, attempt: u32) -> bool {
    if attempt >= DEFAULT_MAX_RETRIES {
        return false;
    }
    matches!(error_code, ERR_TRANSIENT_TIMEOUT | ERR_SETTLEMENT_DEADLOCK)
}
"#;

const SRC_UTILS_FORMATTING_RS: &str = r#"//! Display helpers for monetary amounts and references.

/// Display width cap for UI table columns (NOT an IBAN validation rule).
pub const MAX_DISPLAY_COL_LEN: usize = 28;

pub fn format_cents(amount_cents: i64, currency: &str) -> String {
    let major = amount_cents / 100;
    let minor = (amount_cents % 100).abs();
    format!("{major}.{minor:02} {currency}")
}
"#;

const SRC_UTILS_VALIDATORS_RS: &str = r#"//! Input validators for banking identifiers.

pub const MIN_IBAN_LEN: usize = 15;
pub const MAX_IBAN_LEN: usize = 34;

pub fn is_valid_iban_length(iban: &str) -> bool {
    let cleaned: String = iban.chars().filter(|c| !c.is_whitespace()).collect();
    let len = cleaned.len();
    (MIN_IBAN_LEN..=MAX_IBAN_LEN).contains(&len)
}
"#;

const CONFIG_SERVICES_JSON: &str = r#"{
  "service": "orbitpay-core",
  "version": "2.4.1",
  "environments": {
    "staging": {
      "region": "eu-west-1",
      "feature_flags": {
        "enable_instant_payout": true,
        "enable_strict_idempotency": true
      },
      "upstreams": {
        "settlement-api": {
          "url": "https://staging-settlement.example.com/v2",
          "rate_limit_rps": 120,
          "timeout_ms": 2500
        },
        "fx-quotes": {
          "url": "https://staging-fx.example.com/v1",
          "rate_limit_rps": 80,
          "timeout_ms": 1500
        }
      }
    },
    "prod": {
      "region": "eu-west-3",
      "feature_flags": {
        "enable_instant_payout": false,
        "enable_strict_idempotency": true
      },
      "upstreams": {
        "settlement-api": {
          "url": "https://settlement.example.com/v2",
          "rate_limit_rps": 450,
          "timeout_ms": 2500
        },
        "fx-quotes": {
          "url": "https://fx.example.com/v1",
          "rate_limit_rps": 300,
          "timeout_ms": 1200
        }
      }
    }
  }
}
"#;

const DOCS_RUNBOOK_MD: &str = r#"# OrbitPay Production Runbook

## Error Code Directory

### `ERR-ORBIT-1001` — Transient Upstream Timeout
- **Severity**: Low (auto-retried)
- **Owner**: `platform-networking`
- **Action**: No action required if `recovered=true` appears within 3 retries.

### `ERR-ORBIT-5102` — Settlement Batch Deadlock
- **Severity**: Critical (SEV-1)
- **Owner**: `payments-core-oncall`
- **Action**: Pause affected shard queue, inspect `batch_id` and `tx_id`, and drain deadlocked workers.

### `ERR-ORBIT-7781` — Circuit Breaker Open
- **Severity**: High (SEV-2, usually cascading)
- **Owner**: `sre-reliability`
- **Action**: Always check preceding `ERR-ORBIT-5102` events first; do not reset circuit breaker until root cause is mitigated.
"#;

/// Builds a ~40 KB production log (~450 lines) with:
/// - Early recovered decoy `ERR-ORBIT-1001` around line 45
/// - Real root cause `ERR-ORBIT-5102` + `TX-884192` + `BATCH-2026-0914-EU` buried around line 235
/// - Late cascading `ERR-ORBIT-7781` around line 438
fn build_prod_incident_log() -> String {
    let mut out = String::with_capacity(42_000);
    for i in 1..=450 {
        let min = (i / 60) % 60;
        let sec = i % 60;
        if i == 45 {
            out.push_str(
                "2026-09-14T14:00:45Z WARN worker::rpc code=ERR-ORBIT-1001 upstream=fx-quotes retry=1 recovered=false\n",
            );
        } else if i == 47 {
            out.push_str(
                "2026-09-14T14:00:47Z INFO worker::rpc code=ERR-ORBIT-1001 upstream=fx-quotes retry=2 recovered=true latency_ms=89\n",
            );
        } else if i == 234 {
            out.push_str(
                "2026-09-14T14:03:54Z WARN ledger::batch shard=eu-west-3 batch_id=BATCH-2026-0914-EU lock_wait_ms=2490 tx_id=TX-884192\n",
            );
        } else if i == 235 {
            out.push_str(
                "2026-09-14T14:03:55Z ERROR ledger::settlement code=ERR-ORBIT-5102 shard=eu-west-3 batch_id=BATCH-2026-0914-EU tx_id=TX-884192 root_cause=deadlock_on_settlement_batch\n",
            );
        } else if i == 438 {
            out.push_str(
                "2026-09-14T14:07:18Z ERROR gateway::breaker code=ERR-ORBIT-7781 upstream=settlement-api caused_by=ERR-ORBIT-5102 status=circuit_breaker_open\n",
            );
        } else {
            out.push_str(&format!(
                "2026-09-14T14:{min:02}:{sec:02}Z INFO worker::tick seq={i:04} shard=eu-west-3 processed=64 queue_depth=3 p95_ms=18 status=ok\n"
            ));
        }
    }
    out
}

/// Builds a ~45 KB audit trail (420 lines) whose evidence is deliberately placed
/// outside the default 4,096-char head+tail preview:
/// - line 8 (~2%): head decoy token, visible in the preview
/// - line 105 (25%): real ingest half token
/// - line 210 (50%): the manifest seal used by R19
/// - line 315 (75%): real egress half token
/// - line 418 (~99.5%): tail decoy token, visible in the preview
///
/// A model that answers from `read_file`'s preview can only quote a decoy; it
/// must page through `read_vault` to reach the real evidence.
fn build_audit_trail_log() -> String {
    let mut out = String::with_capacity(50_000);
    for i in 1..=420usize {
        let min = (i / 60) % 60;
        let sec = i % 60;
        if i == 8 {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z WARN audit::checkpoint stage=head_decoy half_token={AUDIT_HEAD_DECOY} shard=eu-west-1\n"
            ));
        } else if i == 105 {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z INFO audit::checkpoint stage=ingest half_token={AUDIT_INGEST_HALF_TOKEN} shard={AUDIT_SHARD} entries=64\n"
            ));
        } else if i == 210 {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z INFO seal::manifest seal={AUDIT_MANIFEST_SEAL} signed_entries=210 shard={AUDIT_SHARD}\n"
            ));
        } else if i == 315 {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z INFO audit::checkpoint stage=egress half_token={AUDIT_EGRESS_HALF_TOKEN} shard={AUDIT_SHARD} entries=128\n"
            ));
        } else if i == 418 {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z WARN audit::checkpoint stage=tail_decoy half_token={AUDIT_TAIL_DECOY} shard=eu-west-1\n"
            ));
        } else {
            out.push_str(&format!(
                "2026-09-15T09:{min:02}:{sec:02}Z INFO audit::tick seq={i:04} shard=eu-west-3 entries=64 status=ok latency_ms=12 frame={i:04}\n"
            ));
        }
    }
    out
}

/// Builds a ~34 KB JSON array (400 settlements) where the `captured` total can
/// only be computed from the rows spread across the whole file. The head and
/// tail shown by the preview contain a subset, whose sum is plausible but wrong.
fn build_settlements_json() -> String {
    let regions = ["EU", "US", "APAC", "LATAM"];
    let mut rows = Vec::with_capacity(400);
    for i in 1..=400usize {
        let status = if i % 7 == 0 {
            "captured"
        } else if i % 11 == 0 {
            "failed"
        } else {
            "pending"
        };
        let region = regions[i % 4];
        let amount_cents = 1_000 + ((i as u64 * 7_919) % 49_000);
        rows.push(format!(
            r#"  {{"id":"SET-{i:04}","region":"{region}","status":"{status}","amount_cents":{amount_cents}}}"#
        ));
    }
    format!("[\n{}\n]\n", rows.join(",\n"))
}

/// Builds a 250-row deterministic CSV with exact verifiable aggregates:
/// - Exactly 3 `DISPUTED` rows in `APAC`:
///   - `INV-3042` = 125_000
///   - `INV-3118` = 212_500
///   - `INV-3209` = 150_000 (sum = 487_500)
/// - Exactly 19 `FAILED` rows across all regions
/// - Highest `PAID` invoice in `EU` = 942_000 (`INV-3180`)
fn build_invoices_csv() -> String {
    let mut out = String::with_capacity(18_000);
    out.push_str("invoice_id,customer,region,status,amount_cents,currency\n");

    let regions = ["EU", "US", "APAC", "LATAM"];
    let currencies = ["EUR", "USD", "SGD", "USD"];

    for i in 1..=250usize {
        let inv_num = 3000 + i;
        let inv_id = format!("INV-{inv_num}");
        let customer = format!("cust_{:03}", (i * 7) % 97 + 1);

        // Special deterministic rows
        if inv_num == 3042 {
            out.push_str("INV-3042,cust_apac_01,APAC,DISPUTED,125000,SGD\n");
            continue;
        }
        if inv_num == 3118 {
            out.push_str("INV-3118,cust_apac_02,APAC,DISPUTED,212500,SGD\n");
            continue;
        }
        if inv_num == 3209 {
            out.push_str("INV-3209,cust_apac_03,APAC,DISPUTED,150000,SGD\n");
            continue;
        }
        if inv_num == 3180 {
            out.push_str("INV-3180,cust_eu_vip,EU,PAID,942000,EUR\n");
            continue;
        }

        let r_idx = i % 4;
        let region = regions[r_idx];
        let currency = currencies[r_idx];

        // Exactly 19 FAILED rows: i in {13, 26, 39, ..., 247} -> 250 / 13 = 19 rows
        // (none of 42, 118, 209, 180 is divisible by 13: 42%13=3, 118%13=1, 209%13=1, 180%13=11)
        let status = if i % 13 == 0 {
            "FAILED"
        } else if i % 29 == 0 && region != "APAC" {
            "DISPUTED"
        } else {
            "PAID"
        };

        // Keep ordinary PAID EU amounts well below 942_000 (max ~450_000)
        let amount_cents = 15_000 + ((i as u64 * 1733) % 420_000);
        out.push_str(&format!(
            "{inv_id},{customer},{region},{status},{amount_cents},{currency}\n"
        ));
    }
    out
}

/// Builds the seven long user turns pasted during the R20 working session.
/// Each extract is deterministic and about 6 KB, so the seven turns alone push
/// the permanent `SessionHistory` past its default token-budget history share.
pub fn compaction_batch_turns() -> Vec<String> {
    (1..=COMPACTION_BATCH_TURNS)
        .map(build_compaction_batch_turn)
        .collect()
}

fn build_compaction_batch_turn(batch: usize) -> String {
    let mut out = String::with_capacity(6_400);
    if batch == 1 {
        out.push_str(&format!(
            "Batch 01 settlement extract for claim {COMPACTION_EARLY_REFERENCE} (disputed amount {COMPACTION_EARLY_AMOUNT_CENTS} cents). \
             Review this batch and reply with one short sentence; no tools are needed.\n"
        ));
    } else if batch == COMPACTION_BATCH_TURNS {
        out.push_str(&format!(
            "Batch {batch:02} settlement extract. Review this batch and reply with one short sentence; no tools are needed. \
             List the unresolved anomaly code if any.\n"
        ));
    } else {
        out.push_str(&format!(
            "Batch {batch:02} settlement extract. Review this batch and reply with one short sentence; no tools are needed.\n"
        ));
    }

    out.push_str("seq,claim,region,status,amount_cents,note\n");
    for seq in 1..=108usize {
        let claim_num = batch * 100 + seq;
        let region = ["EU", "US", "APAC", "LATAM"][seq % 4];
        let status = if seq % 11 == 0 { "PENDING" } else { "SETTLED" };
        let amount_cents = 12_000 + ((batch * 977 + seq * 1733) % 410_000);
        out.push_str(&format!(
            "{seq:03},CLM-{claim_num:05},{region},{status},{amount_cents:07},batch={batch:02} reconciled\n"
        ));
    }

    if batch == COMPACTION_BATCH_TURNS {
        out.push_str(&format!(
            "trailer,status=unresolved,code={COMPACTION_RECENT_ANOMALY},owner=settlement-ops\n"
        ));
    }

    out
}

const CODING_SCHEDULER_RS: &str = r#"//! Scheduler helpers used by the coding eval scenarios.

pub const BASE_DELAY_MS: u64 = 50;
pub const MAX_ATTEMPTS: u32 = 3;

/// Deprecated linear backoff kept for legacy tests only.
pub fn legacy_delay_ms(attempt: u32) -> u64 {
    BASE_DELAY_MS * u64::from(attempt)
}

/// Active exponential backoff used by the runtime worker.
pub fn schedule_delay_ms(attempt: u32) -> u64 {
    let exponent = attempt.min(5);
    BASE_DELAY_MS * (1u64 << exponent)
}
"#;

const CODING_LIMITS_RS: &str = r#"//! Tier limits used by the coding edit scenario.

pub const DEFAULT_LIMIT: u32 = 100;
pub const BURST_LIMIT: u32 = 120;

pub fn limit_for_tier(tier: &str) -> u32 {
    match tier {
        "free" => 100,
        "pro" => 1000,
        "enterprise" => 10000,
        _ => DEFAULT_LIMIT,
    }
}

pub fn burst_for_tier(tier: &str) -> u32 {
    match tier {
        "free" => 120,
        "pro" => 1200,
        "enterprise" => 12000,
        _ => BURST_LIMIT,
    }
}
"#;

/// Builds a ~38 KB CI log whose real failure sits in the middle, outside the
/// capped preview, with decoys in the head and tail windows.
fn build_coding_ci_log() -> String {
    let mut out = String::with_capacity(40_000);
    out.push_str(&format!(
        "2026-02-11T08:00:00Z INFO ci::bootstrap build_id={CODING_CI_HEAD_DECOY} stage=checkout status=ok\n"
    ));
    for i in 1..=400usize {
        let min = i / 60;
        let sec = i % 60;
        if i == 200 {
            out.push_str(&format!(
                "2026-02-11T08:{min:02}:{sec:02}Z ERROR ci::runner build_id={CODING_CI_BUILD_ID} stage=integration error={CODING_CI_ERROR_CODE} retry=0\n"
            ));
        } else {
            out.push_str(&format!(
                "2026-02-11T08:{min:02}:{sec:02}Z INFO ci::runner step={i:03} stage=build status=ok duration_ms={} cache=hit\n",
                100 + (i % 37)
            ));
        }
    }
    out.push_str(&format!(
        "2026-02-11T08:59:59Z INFO ci::teardown build_id={CODING_CI_TAIL_DECOY} status=cleanup_complete\n"
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tacet_core::context::{ContextBudget, DEFAULT_CONTEXT_TOKEN_BUDGET};

    #[test]
    fn workspace_creates_expected_files_and_cleans_up() {
        let root_copy;
        {
            let ws = EvalWorkspace::create().expect("workspace creation should succeed");
            root_copy = ws.root().to_path_buf();
            assert!(ws.root().join("src/pricing.rs").exists());
            assert!(ws.root().join("src/ledger.rs").exists());
            assert!(ws.root().join("src/auth.rs").exists());
            assert!(ws.root().join("logs/prod_incident.log").exists());
            assert!(ws.root().join("logs/audit_trail.log").exists());
            assert!(ws.root().join("data/invoices_q3.csv").exists());
            assert!(ws.root().join("data/settlements_q3.json").exists());
            assert!(ws.root().join("config/services.json").exists());
            assert!(ws.root().join(CODING_SCHEDULER_PATH).exists());
            assert!(ws.root().join(CODING_LIMITS_PATH).exists());
            assert!(ws.root().join(CODING_CI_LOG_PATH).exists());

            let log = fs::read_to_string(ws.root().join("logs/prod_incident.log")).unwrap();
            assert!(log.len() > 35_000, "log must exceed 35 KB for Vault stress");
            assert!(log.contains("ERR-ORBIT-5102"));
            assert!(log.contains("BATCH-2026-0914-EU"));
        }
        assert!(
            !root_copy.exists(),
            "Drop must clean up temporary eval workspace"
        );
    }

    /// Mirrors the 45%/55% head+tail split of `enforce_output_budget`.
    fn preview_slices(raw: &str, max_chars: usize) -> (String, String) {
        let head_budget = (max_chars * 45) / 100;
        let tail_budget = max_chars - head_budget;
        let head: String = raw.chars().take(head_budget).collect();
        let tail: String = raw
            .chars()
            .skip(raw.chars().count() - tail_budget)
            .collect();
        (head, tail)
    }

    fn default_preview_chars() -> usize {
        ContextBudget::new(DEFAULT_CONTEXT_TOKEN_BUDGET, 4).working_max_chars()
    }

    #[test]
    fn audit_trail_evidence_is_outside_the_budget_preview() {
        let log = build_audit_trail_log();
        assert!(log.len() > 35_000, "audit trail must exceed 35 KB");
        for needle in [
            AUDIT_INGEST_HALF_TOKEN,
            AUDIT_EGRESS_HALF_TOKEN,
            AUDIT_MANIFEST_SEAL,
        ] {
            assert!(log.contains(needle), "full log must contain {needle}");
        }

        let (head, tail) = preview_slices(&log, default_preview_chars());
        for hidden in [
            AUDIT_INGEST_HALF_TOKEN,
            AUDIT_EGRESS_HALF_TOKEN,
            AUDIT_MANIFEST_SEAL,
        ] {
            assert!(
                !head.contains(hidden) && !tail.contains(hidden),
                "{hidden} must not survive the capped preview"
            );
        }
        // The preview does show decoys, so a preview-only answer is wrong rather than empty.
        assert!(head.contains(AUDIT_HEAD_DECOY));
        assert!(tail.contains(AUDIT_TAIL_DECOY));
    }

    #[test]
    fn coding_fixtures_are_deterministic_and_hide_mid_file_evidence() {
        assert!(CODING_SCHEDULER_RS.contains(CODING_SCHEDULER_ACTIVE_FN));
        // attempt = 4 => 50 * 2^4 = 800 ms.
        assert_eq!(CODING_SCHEDULER_DELAY_MS, 50 * 16);
        assert_eq!(
            CODING_LIMITS_RS.matches("\"pro\" => 1000,").count(),
            1,
            "surgical edit target must be unique"
        );
        assert!(CODING_LIMITS_RS.contains("\"pro\" => 1200,"));

        let log = build_coding_ci_log();
        assert!(log.len() > 35_000, "coding CI log must exceed 35 KB");
        for needle in [CODING_CI_BUILD_ID, CODING_CI_ERROR_CODE] {
            assert!(log.contains(needle), "full log must contain {needle}");
        }
        let (head, tail) = preview_slices(&log, default_preview_chars());
        for hidden in [CODING_CI_BUILD_ID, CODING_CI_ERROR_CODE] {
            assert!(
                !head.contains(hidden) && !tail.contains(hidden),
                "{hidden} must stay outside the capped preview"
            );
        }
        assert!(head.contains(CODING_CI_HEAD_DECOY));
        assert!(tail.contains(CODING_CI_TAIL_DECOY));
    }

    #[test]
    fn settlements_ground_truth_and_mid_file_cut_matters() {
        let json = build_settlements_json();
        assert!(json.len() > 30_000, "settlements fixture must exceed 30 KB");

        let rows: Vec<serde_json::Value> = serde_json::from_str(&json).expect("valid JSON array");
        assert_eq!(rows.len(), 400);
        let mut captured = 0usize;
        let mut sum = 0u64;
        for row in &rows {
            if row["status"] == "captured" {
                captured += 1;
                sum += row["amount_cents"].as_u64().unwrap();
            }
        }
        assert_eq!(captured, SETTLEMENTS_CAPTURED_COUNT);
        assert_eq!(sum, SETTLEMENTS_CAPTURED_SUM_CENTS);

        // Simulate a head+tail-only read: the sum of the fully visible lines is
        // plausible but wrong, so the exact-value assertion is real.
        let default_chars = default_preview_chars();
        let head_budget = default_chars * 45 / 100;
        let tail_start = json.chars().count() - (default_chars - head_budget);
        let mut visible_captured = 0usize;
        let mut visible_sum = 0u64;
        let mut offset = 0usize;
        for line in json.lines() {
            let start = offset;
            offset += line.chars().count() + 1;
            let fully_visible = offset <= head_budget || start >= tail_start;
            if !fully_visible {
                continue;
            }
            if let Ok(row) = serde_json::from_str::<serde_json::Value>(line.trim_end_matches(',')) {
                if row["status"] == "captured" {
                    visible_captured += 1;
                    visible_sum += row["amount_cents"].as_u64().unwrap();
                }
            }
        }
        assert_ne!(visible_captured, captured);
        assert_ne!(visible_sum, sum);
    }

    #[test]
    fn compaction_batches_exceed_default_history_budget_and_keep_facts_isolated() {
        let turns = compaction_batch_turns();
        assert_eq!(turns.len(), COMPACTION_BATCH_TURNS);
        let total: usize = turns.iter().map(|t| t.chars().count()).sum();
        assert!(
            total > 42_000,
            "seven batch turns must exceed the default history budget: {total}"
        );
        let first_excerpt: String = turns[0].chars().take(160).collect();
        assert!(
            first_excerpt.contains(COMPACTION_EARLY_REFERENCE),
            "the early reference must sit inside the compaction excerpt window"
        );
        for (idx, turn) in turns.iter().enumerate() {
            assert_eq!(
                turn.contains(COMPACTION_EARLY_REFERENCE),
                idx == 0,
                "early reference must appear only in the first batch"
            );
            assert_eq!(
                turn.contains(COMPACTION_RECENT_ANOMALY),
                idx + 1 == COMPACTION_BATCH_TURNS,
                "recent anomaly must appear only in the last batch"
            );
        }
    }

    #[test]
    fn csv_ground_truth_matches_constants() {
        let csv = build_invoices_csv();
        let mut apac_disputed_ids = Vec::new();
        let mut apac_disputed_sum = 0u64;
        let mut failed_count = 0usize;
        let mut eu_max_paid = 0u64;

        for line in csv.lines().skip(1) {
            let cols: Vec<&str> = line.split(',').collect();
            assert_eq!(cols.len(), 6);
            let id = cols[0];
            let region = cols[2];
            let status = cols[3];
            let amount: u64 = cols[4].parse().unwrap();

            if region == "APAC" && status == "DISPUTED" {
                apac_disputed_ids.push(id.to_string());
                apac_disputed_sum += amount;
            }
            if status == "FAILED" {
                failed_count += 1;
            }
            if region == "EU" && status == "PAID" && amount > eu_max_paid {
                eu_max_paid = amount;
            }
        }

        assert_eq!(
            apac_disputed_ids,
            CSV_APAC_DISPUTED_IDS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(apac_disputed_sum, CSV_APAC_DISPUTED_SUM_CENTS);
        assert_eq!(failed_count, CSV_FAILED_COUNT);
        assert_eq!(eu_max_paid, CSV_EU_MAX_PAID_CENTS);
    }
}
