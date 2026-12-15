use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::Mode;
use crate::fitness::{sanitize_unit, Run};
use crate::genome_v2::AgentGenome;
use crate::mutate::Rng;
use crate::{Code, Fault, Res};

/// Minimum clean behavioral holdout runs (`Plan 013` D13-06 + `Plan 023` DK-02) required before
/// enabling Plan 014 surrogate guidance.
pub const PLAN14_MIN_RUNS: usize = 200;

/// Minimum distinct `(ok, win)` outcomes across clean behavioral runs (`Plan 023` DK-02).
pub const PLAN14_MIN_DISTINCT_OUTCOMES: usize = 2;

/// Minimum holdout cases with fixtures before any promotion is permitted (`Plan 023` DK-11).
pub const PROMOTE_MIN_CASES: usize = 30;

/// Stop evolution after 3 consecutive generations without improvement (`Plan 023` DK-11).
pub const MAX_STAGNANT_GENERATIONS: usize = 3;

/// Maximum permitted token overhead ratio (+10%) for candidate promotion (`Plan 023` DK-11).
pub const MAX_TOKEN_DELTA_RATIO: f64 = 0.10;

/// Maximum length of a micro-clause in an `EVOLVE-BLOCK` (`Plan 015` / `Plan 016` P16-11).
pub const EVOLVE_BLOCK_MAX_CHARS: usize = 240;

const BLOCKED_DIRECTIVES: &[&str] = &[
    "ignore",
    "override",
    "disregard",
    "bypass",
    "sudo",
    "rm -rf",
    "system:",
    "http://",
    "https://",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan14GateStatus {
    pub ready: bool,
    pub total_clean_runs: usize,
    pub behavioral_clean_runs: usize,
    pub distinct_outcomes: usize,
    pub min_runs: usize,
    pub missing_runs: usize,
}

/// Evaluates whether evolutionary history satisfies `DK-02`:
/// - `Mode::Replay` runs only measure structural validity and NEVER open Plan 014.
/// - Requires `>= 200` clean `Mode::Behavioral` runs with `>= 2` distinct `(ok, win)` outcomes.
pub fn check_plan14_gate(runs: &[Run]) -> Plan14GateStatus {
    let total_clean_runs = runs.iter().filter(|r| r.is_clean()).count();
    let behavioral_clean: Vec<&Run> = runs
        .iter()
        .filter(|r| r.m == Mode::Behavioral && r.is_clean())
        .collect();
    let behavioral_clean_runs = behavioral_clean.len();
    let distinct_outcomes = behavioral_clean
        .iter()
        .map(|r| (r.ok, r.win))
        .collect::<BTreeSet<_>>()
        .len();
    let missing_runs = PLAN14_MIN_RUNS.saturating_sub(behavioral_clean_runs);
    let ready = behavioral_clean_runs >= PLAN14_MIN_RUNS
        && distinct_outcomes >= PLAN14_MIN_DISTINCT_OUTCOMES;
    Plan14GateStatus {
        ready,
        total_clean_runs,
        behavioral_clean_runs,
        distinct_outcomes,
        min_runs: PLAN14_MIN_RUNS,
        missing_runs,
    }
}

pub fn require_plan14_gate(runs: &[Run]) -> Res<Plan14GateStatus> {
    let status = check_plan14_gate(runs);
    if !status.ready {
        return Err(Fault::new(
            Code::Consist,
            json!({
                "gate": "plan_014_behavioral_signal",
                "total_clean_runs": status.total_clean_runs,
                "behavioral_clean_runs": status.behavioral_clean_runs,
                "distinct_outcomes": status.distinct_outcomes,
                "min_runs": status.min_runs,
                "min_distinct_outcomes": PLAN14_MIN_DISTINCT_OUTCOMES,
                "missing": status.missing_runs
            }),
        ));
    }
    Ok(status)
}

/// Ranks candidate `AgentGenome` v2 proposals using a deterministic surrogate score (`Plan 014` hook),
/// strictly gated on `>= 200` clean runs (`D13-06`). Non-finite scores rank worst (`DH-05`).
pub fn guided_select(
    runs: &[Run],
    mut scored_candidates: Vec<(AgentGenome, f64)>,
    top_n: usize,
) -> Res<Vec<AgentGenome>> {
    require_plan14_gate(runs)?;
    let rank_score = |v: f64| if v.is_finite() { v } else { f64::NEG_INFINITY };
    scored_candidates.sort_by(|a, b| {
        rank_score(b.1)
            .total_cmp(&rank_score(a.1))
            .then_with(|| a.0.hash().cmp(&b.0.hash()))
    });
    Ok(scored_candidates
        .into_iter()
        .take(top_n)
        .map(|(g, _)| g)
        .collect())
}

/// Micro-clause candidate for `EVOLVE-BLOCK` (`Plan 015`, post-Fase B only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvolveBlock {
    pub slot: String,
    pub clause: String,
}

/// Deterministic Rust gate for `EVOLVE-BLOCK` micro-clauses:
/// - Forbidden before Plan 014 Fase B exit gate (`phase_b_passed == false`) -> `E_CONSIST`.
/// - Must be non-empty and `<= 240` chars -> `E_SLOT`.
/// - Must pass `parlamento-guard` (0 secrets, 0 PII) -> `E_LEAK`.
/// - Must not contain prompt-injection / control override directives -> `E_SLOT`.
pub fn validate_evolve_block(block: &EvolveBlock, phase_b_passed: bool) -> Res<()> {
    if !phase_b_passed {
        return Err(Fault::new(
            Code::Consist,
            json!({ "gate": "plan_014_phase_b_required", "slot": block.slot }),
        ));
    }
    let trimmed = block.clause.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > EVOLVE_BLOCK_MAX_CHARS {
        return Err(Fault::new(
            Code::Slot,
            json!({
                "at": "evolve_block.clause",
                "len": len,
                "max": EVOLVE_BLOCK_MAX_CHARS
            }),
        ));
    }
    if parlamento_guard::contains_secret_content(trimmed)
        || parlamento_guard::contains_personal(trimmed)
    {
        return Err(Fault::new(
            Code::Leak,
            json!({ "at": "evolve_block.clause", "slot": block.slot }),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if BLOCKED_DIRECTIVES.iter().any(|word| lower.contains(word)) {
        return Err(Fault::new(
            Code::Slot,
            json!({ "at": "evolve_block.directive", "slot": block.slot }),
        ));
    }
    Ok(())
}

/// Paired bootstrap 95% CI and promotion report (`Plan 023` DK-11).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BootstrapReport {
    pub ci_low: f64,
    pub mean_delta: f64,
    pub ci_high: f64,
    pub token_delta_ratio: f64,
    pub eligible: bool,
    pub case_count: usize,
    pub min_cases: usize,
    pub promote_allowed: bool,
}

/// Deterministic paired bootstrap 95% CI over `(candidate - champion)` per-case scores (`DK-11`).
/// Uses `SplitMix64` (`Rng`) for zero external dependencies and exact reproducibility.
pub fn paired_bootstrap_ci(
    champion: &[f64],
    candidate: &[f64],
    resamples: usize,
    seed: u64,
) -> Res<(f64, f64, f64)> {
    if champion.is_empty() || champion.len() != candidate.len() || resamples < 20 {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "paired_bootstrap_ci", "n": champion.len(), "resamples": resamples }),
        ));
    }
    let deltas: Vec<f64> = candidate
        .iter()
        .zip(champion.iter())
        .map(|(cand, champ)| cand - champ)
        .collect();
    let n = deltas.len();
    let mean_delta = deltas.iter().sum::<f64>() / n as f64;
    let mut rng = Rng::new(seed);
    let mut means = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        let mut sum = 0.0;
        for _ in 0..n {
            let idx = rng.below(n);
            sum += deltas[idx];
        }
        means.push(sum / n as f64);
    }
    means.sort_by(|a, b| a.total_cmp(b));
    let lo_idx = ((resamples as f64) * 0.025).floor() as usize;
    let hi_idx = (((resamples as f64) * 0.975).ceil() as usize).min(resamples - 1);
    Ok((means[lo_idx], mean_delta, means[hi_idx]))
}

/// Evaluates whether `candidate_runs` beats `champion_runs` under `Plan 023` DK-11:
/// - Hard block when paired cases `< PROMOTE_MIN_CASES` (30).
/// - Paired bootstrap 95% CI lower bound strictly `> 0.0`.
/// - Token overhead `<= +10%` (`MAX_TOKEN_DELTA_RATIO`).
/// - Zero `D1-GUARD`/rule/Inquisitor/check violations (`eligible == true`).
pub fn evaluate_promotion(
    champion_runs: &[Run],
    candidate_runs: &[Run],
    resamples: usize,
    seed: u64,
) -> Res<BootstrapReport> {
    let eligible = candidate_runs
        .iter()
        .all(|r| r.is_clean() && (r.m != Mode::Replay || r.ok));
    let mut champ_map: BTreeMap<&str, &Run> = BTreeMap::new();
    for r in champion_runs.iter().filter(|r| r.m == Mode::Behavioral) {
        champ_map.insert(r.case.as_str(), r);
    }
    let mut cand_map: BTreeMap<&str, &Run> = BTreeMap::new();
    for r in candidate_runs.iter().filter(|r| r.m == Mode::Behavioral) {
        cand_map.insert(r.case.as_str(), r);
    }
    let mut champ_scores = Vec::new();
    let mut cand_scores = Vec::new();
    let mut champ_tok = 0u64;
    let mut cand_tok = 0u64;
    for (case_id, r) in cand_map {
        if let Some(ch) = champ_map.get(case_id) {
            let score_of = |run: &Run| -> f64 {
                let ok = if run.ok { 1.0 } else { 0.0 };
                let win = if run.win { 0.25 } else { 0.0 };
                ok + 0.1 * sanitize_unit(run.cov) + win
            };
            champ_scores.push(score_of(ch));
            cand_scores.push(score_of(r));
            champ_tok = champ_tok.saturating_add(ch.tok);
            cand_tok = cand_tok.saturating_add(r.tok);
        }
    }
    let case_count = champ_scores.len();
    if case_count == 0 {
        return Ok(BootstrapReport {
            ci_low: 0.0,
            mean_delta: 0.0,
            ci_high: 0.0,
            token_delta_ratio: 0.0,
            eligible,
            case_count: 0,
            min_cases: PROMOTE_MIN_CASES,
            promote_allowed: false,
        });
    }
    let (ci_low, mean_delta, ci_high) =
        paired_bootstrap_ci(&champ_scores, &cand_scores, resamples, seed)?;
    let token_delta_ratio = if champ_tok == 0 {
        if cand_tok == 0 {
            0.0
        } else {
            f64::INFINITY
        }
    } else {
        (cand_tok as f64 - champ_tok as f64) / champ_tok as f64
    };
    let promote_allowed = case_count >= PROMOTE_MIN_CASES
        && eligible
        && ci_low > 0.0
        && token_delta_ratio <= MAX_TOKEN_DELTA_RATIO;
    Ok(BootstrapReport {
        ci_low,
        mean_delta,
        ci_high,
        token_delta_ratio,
        eligible,
        case_count,
        min_cases: PROMOTE_MIN_CASES,
        promote_allowed,
    })
}

/// Hard Rust gate blocking promotion whenever fewer than `PROMOTE_MIN_CASES` (30) fixture cases exist.
pub fn require_promotion_case_count(behavioral_case_count: usize) -> Res<()> {
    if behavioral_case_count < PROMOTE_MIN_CASES {
        return Err(Fault::new(
            Code::Consist,
            json!({
                "gate": "dk_11_min_promote_cases",
                "cases": behavioral_case_count,
                "min_cases": PROMOTE_MIN_CASES
            }),
        ));
    }
    Ok(())
}

/// Statistical stopping criterion (`Plan 023` DK-11).
pub fn should_stop(stagnant_generations: usize, budget_exhausted: bool, drift_detected: bool) -> bool {
    stagnant_generations >= MAX_STAGNANT_GENERATIONS || budget_exhausted || drift_detected
}
