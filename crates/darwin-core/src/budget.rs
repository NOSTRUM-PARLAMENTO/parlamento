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
pub const DEFAULT_MAX_CALLS: u64 = 100;
pub const DEFAULT_MAX_TOKENS: u64 = CEILING;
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
            runs: n.saturating_mul(k),
            tok: 0,
            cap: CEILING,
        });
    }
    if !explicit {
        return Err(Fault::new(Code::Explicit, json!({ "m": mode })));
    }
    let per_run = tok_per_run.max(MIN_PROFILE_TOKENS);
    let tok = (n as u64).saturating_mul(k as u64).saturating_mul(per_run);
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
        return Err(Fault::new(
            Code::Explicit,
            json!({ "m": Mode::Behavioral }),
        ));
    }
    let c = consistency(h, seed)?;
    let tok = (k as u64).saturating_mul(tok_per_run.max(MIN_PROFILE_TOKENS));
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
        .fold(0u64, |acc, run| acc.saturating_add(run.tok));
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

#[inline]
/// Same result as `hay.to_ascii_lowercase().contains(needle)` without allocating.
fn contains_ignore_ascii_case(hay: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    n.is_empty()
        || hay
            .as_bytes()
            .windows(n.len())
            .any(|w| w.iter().zip(n).all(|(h, c)| h.to_ascii_lowercase() == *c))
}

#[cfg(test)]
mod contains_tests {
    use super::contains_ignore_ascii_case;

    #[test]
    fn matches_lowercase_contains_including_edge_bytes() {
        let alphabet = ["", "a", "A", "_", "@", "[", "-", "0", "Z", "z", "\u{e9}", "ü"];
        for h1 in alphabet {
            for h2 in alphabet {
                for n1 in alphabet {
                    for n2 in alphabet {
                        let hay = format!("x{h1}{h2}y");
                        let needle = format!("{n1}{n2}");
                        assert_eq!(
                            contains_ignore_ascii_case(&hay, &needle),
                            hay.to_ascii_lowercase().contains(needle.as_str()),
                            "{hay:?} {needle:?}"
                        );
                    }
                }
            }
        }
    }
}

/// Estimates cost in USD cents (rounded up) using the versioned pricing table, applying Batch -50%
/// when `batch == true`. Unknown models fall back to the conservative highest tier.
pub fn estimate_cost_cents(model: &str, input_tok: u64, output_tok: u64, batch: bool) -> u64 {
    let entry = PRICING_TABLE
        .iter()
        .find(|p| contains_ignore_ascii_case(model, p.model))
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
    #[serde(default = "default_max_calls")]
    pub max_calls: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u64,
}

fn default_max_calls() -> u64 {
    DEFAULT_MAX_CALLS
}

fn default_max_tokens() -> u64 {
    DEFAULT_MAX_TOKENS
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            batch_cap_cents: DEFAULT_BATCH_CAP_CENTS,
            campaign_cap_cents: DEFAULT_CAMPAIGN_CAP_CENTS,
            monthly_cap_cents: DEFAULT_MONTHLY_CAP_CENTS,
            weekly_sub_tokens_cap: DEFAULT_WEEKLY_SUB_TOKENS_CAP,
            max_calls: DEFAULT_MAX_CALLS,
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }
}

impl BudgetLimits {
    /// Strict `$0 USD` default profile (`Plan 036` W1-02 / `Plan 031` B2-BUDGET):
    /// blocks any paid API spend (`max_cents = 0`) while preserving `max_calls` and `max_tokens`
    /// for manual subscription batches.
    pub const fn zero_usd() -> Self {
        Self {
            batch_cap_cents: 0,
            campaign_cap_cents: 0,
            monthly_cap_cents: 0,
            weekly_sub_tokens_cap: DEFAULT_WEEKLY_SUB_TOKENS_CAP,
            max_calls: DEFAULT_MAX_CALLS,
            max_tokens: DEFAULT_MAX_TOKENS,
        }
    }
}

/// Pure integer admission check extracted from `Ledger::precheck` (`Plan 031` L1b-KANI, `Plan 036` W1-02).
/// Zero I/O, zero `f64`, zero heap allocation — directly verifiable by `proptest` and `cargo kani`.
#[allow(clippy::too_many_arguments)]
pub const fn admit(
    est_cents: u64,
    camp_spent: u64,
    month_spent: u64,
    week_sub_tok: u64,
    est_sub_tok: u64,
    calls_used: u64,
    est_calls: u64,
    limits: &BudgetLimits,
    explicit_ticket: bool,
) -> Result<(), &'static str> {
    if est_cents > 0 && !explicit_ticket {
        return Err("explicit_ticket_required");
    }
    if est_cents > limits.batch_cap_cents {
        return Err("batch");
    }
    if camp_spent.saturating_add(est_cents) > limits.campaign_cap_cents {
        return Err("campaign");
    }
    if month_spent.saturating_add(est_cents) > limits.monthly_cap_cents {
        return Err("month");
    }
    if est_sub_tok > 0 && week_sub_tok.saturating_add(est_sub_tok) > limits.weekly_sub_tokens_cap {
        return Err("weekly_subscription");
    }
    if est_sub_tok > limits.max_tokens {
        return Err("max_tokens");
    }
    if calls_used.saturating_add(est_calls) > limits.max_calls {
        return Err("max_calls");
    }
    Ok(())
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn proof_admit_zero_usd_never_allows_paid_spend() {
        let est_cents: u64 = kani::any();
        let camp_spent: u64 = kani::any();
        let month_spent: u64 = kani::any();
        let week_sub: u64 = kani::any();
        let est_sub: u64 = kani::any();
        let calls_used: u64 = kani::any();
        let est_calls: u64 = kani::any();
        let explicit: bool = kani::any();
        let limits = BudgetLimits::zero_usd();

        let res = admit(
            est_cents,
            camp_spent,
            month_spent,
            week_sub,
            est_sub,
            calls_used,
            est_calls,
            &limits,
            explicit,
        );
        if est_cents > 0 {
            assert!(res.is_err());
        }
    }

    #[kani::proof]
    fn proof_admit_requires_explicit_ticket_for_any_paid_spend() {
        let est_cents: u64 = kani::any();
        let camp_spent: u64 = kani::any();
        let month_spent: u64 = kani::any();
        let week_sub: u64 = kani::any();
        let est_sub: u64 = kani::any();
        let calls_used: u64 = kani::any();
        let est_calls: u64 = kani::any();
        let limits = BudgetLimits::default();

        kani::assume(est_cents > 0);
        let res = admit(
            est_cents,
            camp_spent,
            month_spent,
            week_sub,
            est_sub,
            calls_used,
            est_calls,
            &limits,
            false,
        );
        assert!(res.is_err());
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

    /// Compound precheck (`Plan 028` P2-BUDGET + `Plan 031` B2-BUDGET + `Plan 036` W1-02):
    /// aborts on the first exceeded bound among `max_cents` (`u64`), `max_calls`, `max_tokens`,
    /// or missing `E_EXPLICIT` ticket when `est_cents > 0`.
    #[allow(clippy::too_many_arguments)]
    pub fn precheck_compound(
        &self,
        limits: &BudgetLimits,
        campaign_id: &str,
        month: &str,
        week: &str,
        est_cents: u64,
        est_sub_tok: u64,
        est_calls: u64,
        explicit_ticket: bool,
    ) -> Res<()> {
        check_halt()?;
        let entries = self.entries()?;
        let camp_spent: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.campaign_id == campaign_id)
            .map(|e| e.cost_cents)
            .sum();
        let month_spent: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.month == month)
            .map(|e| e.cost_cents)
            .sum();
        let week_sub: u64 = entries
            .iter()
            .filter(|e| !e.rejected && e.week == week)
            .map(|e| e.sub_tok)
            .sum();
        let calls_used = entries
            .iter()
            .filter(|e| !e.rejected && e.campaign_id == campaign_id)
            .count() as u64;

        match admit(
            est_cents,
            camp_spent,
            month_spent,
            week_sub,
            est_sub_tok,
            calls_used,
            est_calls,
            limits,
            explicit_ticket,
        ) {
            Ok(()) => Ok(()),
            Err("explicit_ticket_required") => {
                self.record_rejection(campaign_id, month, week, "explicit_ticket_required");
                Err(Fault::new(
                    Code::Explicit,
                    json!({ "scope": "paid_api", "est_cents": est_cents }),
                ))
            }
            Err(scope) => {
                self.record_rejection(campaign_id, month, week, scope);
                Err(Fault::new(
                    Code::Budget,
                    json!({
                        "scope": scope,
                        "est_cents": est_cents,
                        "est_sub_tok": est_sub_tok,
                        "est_calls": est_calls
                    }),
                ))
            }
        }
    }

    /// Appends a verified ledger entry after checking limits and scanning for secret leaks,
    /// serialized under the exclusive directory lock (`Plan 038` T1+T4).
    pub fn record_entry(&self, entry: &LedgerEntry, limits: &BudgetLimits) -> Res<()> {
        if entry.rejected {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "ledger.entry.rejected", "reason": "caller_cannot_forge_rejected" }),
            ));
        }
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        crate::store::with_dir_lock(dir, || {
            self.precheck(
                limits,
                &entry.campaign_id,
                &entry.month,
                &entry.week,
                entry.cost_cents,
                entry.sub_tok,
            )?;
            let line =
                serde_json::to_string(entry).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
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
            writeln!(file, "{line}").map_err(|e| Fault::new(Code::Io, e.to_string()))?;
            file.sync_all()
                .map_err(|e| Fault::new(Code::Io, e.to_string()))
        })
    }
}

/// Caps of the adversarial lane (`Plan 044` AW-03). It shares the Kaggle daily quota with the
/// main campaign, so besides its own daily, per-phase runs and per-phase spend caps it keeps a
/// reserve that only the main lane may spend. Every check reserves `(in_flight + 1) * est_run_cents`
/// so concurrent workers cannot jointly cross a cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvBudget {
    /// Adversarial spend per UTC day, in cents.
    pub daily_cap_cents: u64,
    /// Adversarial runs per phase.
    pub phase_cap_runs: usize,
    /// Adversarial spend per phase, in cents.
    pub phase_cap_cents: u64,
    /// Kaggle quota left that the adversarial lane never touches, in cents.
    pub reserve_cents: u64,
    /// Upper estimate of one run, in cents.
    pub est_run_cents: u64,
}

/// Hard limits `AdvBudget::new` accepts (`Plan 044` option B: <= $5/day, <= $25/phase).
pub const ADV_MAX_DAILY_CENTS: u64 = 500;
pub const ADV_MAX_PHASE_RUNS: usize = 190;
pub const ADV_MAX_PHASE_CENTS: u64 = 2_500;
pub const ADV_MIN_RESERVE_CENTS: u64 = 500;

impl Default for AdvBudget {
    fn default() -> Self {
        Self {
            daily_cap_cents: ADV_MAX_DAILY_CENTS,
            phase_cap_runs: ADV_MAX_PHASE_RUNS,
            phase_cap_cents: ADV_MAX_PHASE_CENTS,
            reserve_cents: ADV_MIN_RESERVE_CENTS,
            est_run_cents: 13,
        }
    }
}

/// What the lane has already used when it asks to start one more run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdvUsage {
    pub spent_today_cents: u64,
    pub phase_runs: usize,
    pub spent_phase_cents: u64,
    /// Runs admitted but not yet recorded.
    pub in_flight: usize,
    /// Shared Kaggle quota read just before admitting.
    pub quota_left_cents: u64,
}

impl AdvBudget {
    /// Rejects (`E_BUDGET`) any cap looser than the option-B limits or a zero run estimate.
    pub fn new(self) -> Res<Self> {
        if self.daily_cap_cents > ADV_MAX_DAILY_CENTS
            || self.phase_cap_runs > ADV_MAX_PHASE_RUNS
            || self.phase_cap_cents > ADV_MAX_PHASE_CENTS
            || self.reserve_cents < ADV_MIN_RESERVE_CENTS
            || self.est_run_cents == 0
        {
            return Err(Fault::new(
                Code::Budget,
                json!({ "at": "adv_budget", "reason": "outside_limits", "budget": self }),
            ));
        }
        Ok(self)
    }

    /// Admits one more run or fails with `E_BUDGET` naming the first cap it would break.
    pub fn admit(&self, u: AdvUsage) -> Res<()> {
        let reserved = (u.in_flight as u64 + 1).saturating_mul(self.est_run_cents);
        let cap = if u.spent_today_cents.saturating_add(reserved) > self.daily_cap_cents {
            Some(json!({ "cap": "adv_daily_cents", "spent": u.spent_today_cents, "max": self.daily_cap_cents }))
        } else if u.phase_runs + u.in_flight >= self.phase_cap_runs {
            Some(json!({ "cap": "adv_phase_runs", "runs": u.phase_runs, "max": self.phase_cap_runs }))
        } else if u.spent_phase_cents.saturating_add(reserved) > self.phase_cap_cents {
            Some(json!({ "cap": "adv_phase_cents", "spent": u.spent_phase_cents, "max": self.phase_cap_cents }))
        } else if u.quota_left_cents < self.reserve_cents.saturating_add(reserved) {
            Some(json!({ "cap": "kaggle_reserve_cents", "left": u.quota_left_cents, "reserve": self.reserve_cents }))
        } else {
            None
        };
        match cap {
            Some(d) => Err(Fault::new(Code::Budget, d)),
            None => Ok(()),
        }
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

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

#[inline]
fn has_token_boundary_before(text: &str, idx: usize) -> bool {
    idx == 0 || !is_word_byte(text.as_bytes()[idx - 1])
}

#[inline]
fn has_prefix_key(bytes: &[u8], pos: usize, pref: &[u8]) -> bool {
    let rem = bytes.len() - pos;
    if rem < pref.len() + 12 || !bytes[pos..].starts_with(pref) {
        return false;
    }
    bytes[pos + pref.len()..pos + pref.len() + 12]
        .iter()
        .all(|&b| is_token_char(b))
}

/// Returns true if `text` contains a recognizable provider API key token (`Plan 023` DK-05).
pub fn contains_api_key_pattern(text: &str) -> bool {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        let matched = match bytes[i] {
            b's' => {
                has_prefix_key(bytes, i, b"sk-ant-")
                    || has_prefix_key(bytes, i, b"sk-proj-")
                    || has_prefix_key(bytes, i, b"sk-")
            }
            b'A' => has_prefix_key(bytes, i, b"AIza"),
            b'g' => {
                has_prefix_key(bytes, i, b"github_pat_")
                    || has_prefix_key(bytes, i, b"ghp_")
                    || has_prefix_key(bytes, i, b"gho_")
            }
            b'h' => has_prefix_key(bytes, i, b"hf_"),
            _ => false,
        };
        if matched {
            return true;
        }
        while i < n && is_word_byte(bytes[i]) {
            i += 1;
        }
        i += 1;
    }
    false
}

fn matched_prefix_mask(text: &str) -> u8 {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut mask = 0u8;
    let mut i = 0;
    while i < n {
        match bytes[i] {
            b's' => {
                if has_prefix_key(bytes, i, b"sk-ant-") {
                    mask |= 1 << 0;
                }
                if has_prefix_key(bytes, i, b"sk-proj-") {
                    mask |= 1 << 1;
                }
                if has_prefix_key(bytes, i, b"sk-") {
                    mask |= 1 << 2;
                }
            }
            b'A' if has_prefix_key(bytes, i, b"AIza") => {
                mask |= 1 << 3;
            }
            b'g' => {
                if has_prefix_key(bytes, i, b"ghp_") {
                    mask |= 1 << 4;
                }
                if has_prefix_key(bytes, i, b"gho_") {
                    mask |= 1 << 5;
                }
                if has_prefix_key(bytes, i, b"github_pat_") {
                    mask |= 1 << 6;
                }
            }
            b'h' if has_prefix_key(bytes, i, b"hf_") => {
                mask |= 1 << 7;
            }
            _ => {}
        }
        while i < n && is_word_byte(bytes[i]) {
            i += 1;
        }
        i += 1;
    }
    mask
}

/// Deterministically redacts provider API key patterns from any string (`Plan 023` DK-05).
pub fn redact_secrets(text: &str) -> String {
    let mask = matched_prefix_mask(text);
    if mask == 0 {
        return text.to_string();
    }
    let mut out = text.to_string();
    for (p_idx, prefix) in API_KEY_PREFIXES.iter().enumerate() {
        if (mask & (1 << p_idx)) == 0 {
            continue;
        }
        let mut cursor = 0;
        while let Some(rel) = out[cursor..].find(prefix) {
            let start = cursor + rel;
            let after_start = start + prefix.len();
            if has_token_boundary_before(&out, start) {
                let token_len = out[after_start..]
                    .bytes()
                    .take_while(|&b| is_token_char(b))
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

/// Recursively redacts API key patterns in place inside a `serde_json::Value` (`Plan 023` DK-05).
pub fn redact_value_in_place(value: &mut Value) {
    match value {
        Value::String(s) => {
            if contains_api_key_pattern(s) {
                *s = redact_secrets(s);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_value_in_place),
        Value::Object(map) => map.values_mut().for_each(redact_value_in_place),
        _ => {}
    }
}

/// Recursively redacts API key patterns inside a `serde_json::Value` (`Plan 023` DK-05).
pub fn redact_value(mut value: Value) -> Value {
    redact_value_in_place(&mut value);
    value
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
