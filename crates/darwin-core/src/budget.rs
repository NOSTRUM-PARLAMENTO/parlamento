use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::fitness::{consistency, Consistency, Run};
use crate::{Code, Fault, Res};

pub const MAX_N: usize = 3;
pub const MAX_K: usize = 5;
pub const CEILING: u64 = 100_000;
/// Measured floor of the minimal CLI profile (MEMORY.md, 2026-10-30). Estimates never go below it.
pub const MIN_PROFILE_TOKENS: u64 = 3_668;
/// Default USD caps in cents (`Plan 023` DK-04 / `ADR-0017`: $30/campaign, $100/month).
pub const DEFAULT_BATCH_CAP_CENTS: u64 = 500;
pub const DEFAULT_CAMPAIGN_CAP_CENTS: u64 = 3_000;
pub const DEFAULT_MONTHLY_CAP_CENTS: u64 = 10_000;
pub const DEFAULT_WEEKLY_SUB_TOKENS_CAP: u64 = 100_000;
pub const HALT_ENV: &str = "DARWIN_HALT";
pub const PRICING_TABLE_VERSION: &str = "2026-12-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[serde(rename = "replay")]
    Replay,
    #[serde(rename = "behavioral")]
    Behavioral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub m: Mode,
    pub n: usize,
    pub k: usize,
    pub runs: usize,
    pub tok: u64,
    pub cap: u64,
}

/// Rejects a batch before it starts. Replay costs 0 tokens; behavioral needs an explicit request.
pub fn plan(mode: Mode, n: usize, k: usize, tok_per_run: u64, explicit: bool) -> Res<Plan> {
    if n == 0 || k == 0 {
        return Err(Fault::new(Code::Input, json!({ "n": n, "k": k })));
    }
    if mode == Mode::Replay {
        return Ok(Plan {
            m: mode,
            n,
            k,
            runs: n * k,
            tok: 0,
            cap: CEILING,
        });
    }
    if !explicit {
        return Err(Fault::new(Code::Explicit, json!({ "m": mode })));
    }
    let per_run = tok_per_run.max(MIN_PROFILE_TOKENS);
    let tok = (n * k) as u64 * per_run;
    if n > MAX_N || k > MAX_K || tok > CEILING {
        return Err(Fault::new(
            Code::Budget,
            json!({ "n": n, "k": k, "tok": tok, "max_n": MAX_N, "max_k": MAX_K, "cap": CEILING }),
        ));
    }
    Ok(Plan {
        m: mode,
        n,
        k,
        runs: n * k,
        tok,
        cap: CEILING,
    })
}

/// Plans the widening of one variant past `MAX_K` cases. It needs an explicit request, consistency
/// over the `K=5` seed cases and still the hard ceiling: widening never buys more tokens.
pub fn widen(
    h: &str,
    seed: &[Run],
    k: usize,
    tok_per_run: u64,
    explicit: bool,
) -> Res<(Plan, Consistency)> {
    if !explicit {
        return Err(Fault::new(Code::Explicit, json!({ "m": Mode::Behavioral })));
    }
    let c = consistency(h, seed)?;
    let tok = k as u64 * tok_per_run.max(MIN_PROFILE_TOKENS);
    if tok > CEILING {
        return Err(Fault::new(
            Code::Budget,
            json!({ "n": 1, "k": k, "tok": tok, "cap": CEILING }),
        ));
    }
    let plan = Plan {
        m: Mode::Behavioral,
        n: 1,
        k,
        runs: k,
        tok,
        cap: CEILING,
    };
    Ok((plan, c))
}

/// Rejects a recorded batch whose real consumption broke the ceiling.
pub fn charge(runs: &[Run]) -> Res<u64> {
    let spent: u64 = runs
        .iter()
        .filter(|run| run.m == Mode::Behavioral)
        .map(|run| run.tok)
        .sum();
    if spent > CEILING {
        return Err(Fault::new(
            Code::Budget,
            json!({ "tok": spent, "cap": CEILING }),
        ));
    }
    Ok(spent)
}

/// Versioned pricing entry in USD cents per 1M tokens (`Plan 023` DK-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PriceEntry {
    pub provider: &'static str,
    pub model: &'static str,
    pub input_cents_per_mtok: u64,
    pub output_cents_per_mtok: u64,
    pub batch_discount_pct: u64,
}

pub const PRICING_TABLE: &[PriceEntry] = &[
    PriceEntry {
        provider: "anthropic",
        model: "claude-opus-5-5",
        input_cents_per_mtok: 1500,
        output_cents_per_mtok: 7500,
        batch_discount_pct: 50,
    },
    PriceEntry {
        provider: "anthropic",
        model: "claude-sonnet-5-5",
        input_cents_per_mtok: 300,
        output_cents_per_mtok: 1500,
        batch_discount_pct: 50,
    },
    PriceEntry {
        provider: "google",
        model: "gemini-4-neon",
        input_cents_per_mtok: 125,
        output_cents_per_mtok: 500,
        batch_discount_pct: 50,
    },
    PriceEntry {
        provider: "google",
        model: "gemini-4-carbon",
        input_cents_per_mtok: 250,
        output_cents_per_mtok: 1000,
        batch_discount_pct: 50,
    },
];

/// Estimates cost in USD cents (rounded up) using the versioned pricing table, applying Batch -50%
/// when `batch == true`. Unknown models fall back to the conservative highest tier.
pub fn estimate_cost_cents(model: &str, input_tok: u64, output_tok: u64, batch: bool) -> u64 {
    let lower = model.to_ascii_lowercase();
    let entry = PRICING_TABLE
        .iter()
        .find(|p| lower.contains(p.model))
        .unwrap_or(&PRICING_TABLE[0]);
    let raw_in = (input_tok as u128 * entry.input_cents_per_mtok as u128).div_ceil(1_000_000);
    let raw_out = (output_tok as u128 * entry.output_cents_per_mtok as u128).div_ceil(1_000_000);
    let total = (raw_in + raw_out) as u64;
    if batch {
        total
            .saturating_mul(100u64.saturating_sub(entry.batch_discount_pct))
            .div_ceil(100)
    } else {
        total
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimits {
    pub batch_cap_cents: u64,
    pub campaign_cap_cents: u64,
    pub monthly_cap_cents: u64,
    pub weekly_sub_tokens_cap: u64,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            batch_cap_cents: DEFAULT_BATCH_CAP_CENTS,
            campaign_cap_cents: DEFAULT_CAMPAIGN_CAP_CENTS,
            monthly_cap_cents: DEFAULT_MONTHLY_CAP_CENTS,
            weekly_sub_tokens_cap: DEFAULT_WEEKLY_SUB_TOKENS_CAP,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub ts: String,
    pub campaign_id: String,
    /// `YYYY-MM` bucket for monthly USD cap.
    pub month: String,
    /// `YYYY-Www` bucket for weekly subscription token cap.
    pub week: String,
    pub provider: String,
    pub model: String,
    pub batch: bool,
    pub input_tok: u64,
    pub output_tok: u64,
    pub sub_tok: u64,
    pub cost_cents: u64,
    /// Marks a budget-rejected precheck audit row; excluded from spend totals (`DH-06`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rejected: bool,
}

/// Append-only USD cents + subscription token ledger stored outside Git (`Plan 023` DK-04).
pub struct Ledger {
    path: PathBuf,
}

impl Ledger {
    pub fn open(dir: &Path) -> Res<Self> {
        fs::create_dir_all(dir).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        Ok(Self {
            path: dir.join("ledger.jsonl"),
        })
    }

    pub fn entries(&self) -> Res<Vec<LedgerEntry>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        fs::read_to_string(&self.path)
            .map_err(|e| Fault::new(Code::Io, e.to_string()))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(|e| Fault::new(Code::Io, e.to_string())))
            .collect()
    }

    /// Appends a redacted audit record for a rejected precheck without consuming caps (`DH-06`).
    fn record_rejection(&self, campaign_id: &str, month: &str, week: &str, scope: &str) {
        let entry = LedgerEntry {
            ts: "precheck-rejected".to_string(),
            campaign_id: redact_secrets(campaign_id),
            month: redact_secrets(month),
            week: redact_secrets(week),
            provider: "precheck".to_string(),
            model: redact_secrets(scope),
            batch: false,
            input_tok: 0,
            output_tok: 0,
            sub_tok: 0,
            cost_cents: 0,
            rejected: true,
        };
        let Ok(line) = serde_json::to_string(&entry) else {
            return;
        };
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return;
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&self.path) {
            let _ = writeln!(file, "{line}");
        }
    }

    /// Blocking precheck executed before any external call (`Plan 023` DK-04, `DH-06`).
    pub fn precheck(
        &self,
        limits: &BudgetLimits,
        campaign_id: &str,
        month: &str,
        week: &str,
        est_cents: u64,
        est_sub_tok: u64,
    ) -> Res<()> {
        check_halt()?;
        if est_cents > limits.batch_cap_cents {
            self.record_rejection(campaign_id, month, week, "batch");
            return Err(Fault::new(
                Code::Budget,
                json!({ "scope": "batch", "est_cents": est_cents, "cap_cents": limits.batch_cap_cents }),
            ));
        }
        let entries = self.entries()?;
        let camp_spent: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.campaign_id == campaign_id)
            .map(|e| e.cost_cents)
            .sum();
        if camp_spent.saturating_add(est_cents) > limits.campaign_cap_cents {
            self.record_rejection(campaign_id, month, week, "campaign");
            return Err(Fault::new(
                Code::Budget,
                json!({
                    "scope": "campaign",
                    "campaign_id": redact_secrets(campaign_id),
                    "spent_cents": camp_spent,
                    "est_cents": est_cents,
                    "cap_cents": limits.campaign_cap_cents
                }),
            ));
        }
        let month_spent: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.month == month)
            .map(|e| e.cost_cents)
            .sum();
        if month_spent.saturating_add(est_cents) > limits.monthly_cap_cents {
            self.record_rejection(campaign_id, month, week, "month");
            return Err(Fault::new(
                Code::Budget,
                json!({
                    "scope": "month",
                    "month": redact_secrets(month),
                    "spent_cents": month_spent,
                    "est_cents": est_cents,
                    "cap_cents": limits.monthly_cap_cents
                }),
            ));
        }
        let week_sub: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.week == week)
            .map(|e| e.sub_tok)
            .sum();
        if est_sub_tok > 0 && week_sub.saturating_add(est_sub_tok) > limits.weekly_sub_tokens_cap {
            self.record_rejection(campaign_id, month, week, "weekly_subscription");
            return Err(Fault::new(
                Code::Budget,
                json!({
                    "scope": "weekly_subscription",
                    "week": redact_secrets(week),
                    "spent_tok": week_sub,
                    "est_tok": est_sub_tok,
                    "cap_tok": limits.weekly_sub_tokens_cap
                }),
            ));
        }
        Ok(())
    }

    /// Appends a verified ledger entry after checking limits and scanning for secret leaks.
    pub fn record_entry(&self, entry: &LedgerEntry, limits: &BudgetLimits) -> Res<()> {
        if entry.rejected {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "ledger.entry.rejected", "reason": "caller_cannot_forge_rejected" }),
            ));
        }
        self.precheck(
            limits,
            &entry.campaign_id,
            &entry.month,
            &entry.week,
            entry.cost_cents,
            entry.sub_tok,
        )?;
        let line = serde_json::to_string(entry).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(Code::Leak, json!({ "file": "ledger.jsonl" })));
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        writeln!(file, "{line}").map_err(|e| Fault::new(Code::Io, e.to_string()))
    }
}

/// Kill-switch check (`DARWIN_HALT`): blocks execution whenever set to a non-empty non-zero value.
pub fn check_halt() -> Res<()> {
    if let Ok(val) = std::env::var(HALT_ENV) {
        let trimmed = val.trim();
        if !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false") {
            return Err(Fault::new(
                Code::Budget,
                json!({ "scope": "halt", "env": HALT_ENV }),
            ));
        }
    }
    Ok(())
}

const API_KEY_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "AIza",
    "ghp_",
    "gho_",
    "github_pat_",
    "hf_",
];

fn has_token_boundary_before(text: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = text.as_bytes()[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_')
}

/// Returns true if `text` contains a recognizable provider API key token (`Plan 023` DK-05).
pub fn contains_api_key_pattern(text: &str) -> bool {
    for prefix in API_KEY_PREFIXES {
        let mut cursor = 0;
        while let Some(rel) = text[cursor..].find(prefix) {
            let start = cursor + rel;
            let after_start = start + prefix.len();
            if has_token_boundary_before(text, start) {
                let token_len = text[after_start..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count();
                if token_len >= 12 {
                    return true;
                }
            }
            cursor = after_start;
        }
    }
    false
}

/// Deterministically redacts provider API key patterns from any string (`Plan 023` DK-05).
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in API_KEY_PREFIXES {
        let mut cursor = 0;
        while let Some(rel) = out[cursor..].find(prefix) {
            let start = cursor + rel;
            let after_start = start + prefix.len();
            if has_token_boundary_before(&out, start) {
                let token_len = out[after_start..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count();
                if token_len >= 12 {
                    let end = after_start + token_len;
                    out.replace_range(start..end, "[REDACTED_KEY]");
                    cursor = start + "[REDACTED_KEY]".len();
                    continue;
                }
            }
            cursor = after_start;
        }
    }
    out
}

/// Recursively redacts API key patterns inside a `serde_json::Value` (`Plan 023` DK-05).
pub fn redact_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_value).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, redact_value(v))).collect())
        }
        other => other,
    }
}

/// Reads an API key exclusively from environment variables (never hardcoded), enforcing `DARWIN_HALT`
/// and never echoing the raw value in errors (`Plan 023` DK-05).
pub fn read_api_key_from_env(var_name: &str) -> Res<Option<String>> {
    check_halt()?;
    if !matches!(
        var_name,
        "DARWIN_ANTHROPIC_API_KEY" | "DARWIN_GEMINI_API_KEY"
    ) {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "api_key_env", "allowed": ["DARWIN_ANTHROPIC_API_KEY", "DARWIN_GEMINI_API_KEY"] }),
        ));
    }
    Ok(std::env::var(var_name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty()))
}
