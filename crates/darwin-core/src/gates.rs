use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::Mode;
use crate::fitness::{aggregate_by_case, reject_sealed_runs, sanitize_unit, CaseAggregate, Run};
use crate::genome_v2::AgentGenome;
use crate::holdout::{CaseOrigin, HoldoutManifest};
use crate::mutate::Rng;
use crate::perturb::is_adversarial_case_id;
use crate::{Code, Fault, Res};

/// Minimum distinct clusters (repositories) required to declare statistical signal in `cluster_bootstrap_ci` (`L0-05`).
pub const CLUSTER_BOOTSTRAP_MIN_CLUSTERS: usize = 3;

/// Fail-closed check (`Plan 037` L0-06 + Senate R2 #1): a case counts toward `PLAN14_MIN_RUNS`
/// or `PROMOTE_MIN_CASES` ONLY if it is present in `manifest` and its origin is not `Synthetic`.
pub fn is_eligible_real_case(case_id: &str, manifest: Option<&HoldoutManifest>) -> bool {
    if is_adversarial_case_id(case_id) {
        return false;
    }
    match manifest {
        Some(m) => match m.cases.iter().find(|c| c.id == case_id) {
            Some(c) => c.origin != Some(CaseOrigin::Synthetic),
            None => false,
        },
        None => true,
    }
}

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

/// Evaluates whether evolutionary history satisfies `DK-02` + `Plan 037` L0-06:
/// - `Mode::Replay` and `synthetic:*` runs NEVER open Plan 014.
/// - Requires `>= 200` clean `Mode::Behavioral` runs with `>= 2` distinct `(ok, win)` outcomes.
pub fn check_plan14_gate(runs: &[Run]) -> Plan14GateStatus {
    check_plan14_gate_inner(runs, None)
}

/// Fail-closed variant of [`check_plan14_gate`] against a [`HoldoutManifest`] (`Plan 037` L0-06 + Senate R2 #1):
/// excludes `CaseOrigin::Synthetic`, `synthetic:*`, and any `case_id` absent from `manifest`.
pub fn check_plan14_gate_with_manifest(
    runs: &[Run],
    manifest: &HoldoutManifest,
) -> Plan14GateStatus {
    check_plan14_gate_inner(runs, Some(manifest))
}

fn check_plan14_gate_inner(runs: &[Run], manifest: Option<&HoldoutManifest>) -> Plan14GateStatus {
    let has_explicit_reps = runs.iter().any(|r| r.rep > 0);
    if has_explicit_reps {
        let aggs = aggregate_by_case(runs);
        let total_clean_runs = aggs.iter().filter(|a| a.el).count();
        let behavioral_clean: Vec<&CaseAggregate> = aggs
            .iter()
            .filter(|a| {
                a.m == Mode::Behavioral
                    && a.el
                    && is_eligible_real_case(&a.case, manifest)
            })
            .collect();
        let behavioral_clean_runs = behavioral_clean.len();
        let distinct_outcomes = behavioral_clean
            .iter()
            .map(|a| (a.ok, a.win_rate >= 0.5))
            .collect::<BTreeSet<_>>()
            .len();
        let missing_runs = PLAN14_MIN_RUNS.saturating_sub(behavioral_clean_runs);
        let ready = behavioral_clean_runs >= PLAN14_MIN_RUNS
            && distinct_outcomes >= PLAN14_MIN_DISTINCT_OUTCOMES;
        return Plan14GateStatus {
            ready,
            total_clean_runs,
            behavioral_clean_runs,
            distinct_outcomes,
            min_runs: PLAN14_MIN_RUNS,
            missing_runs,
        };
    }

    let total_clean_runs = runs.iter().filter(|r| r.is_clean()).count();
    let behavioral_clean: Vec<&Run> = runs
        .iter()
        .filter(|r| {
            r.m == Mode::Behavioral
                && r.is_clean()
                && is_eligible_real_case(&r.case, manifest)
        })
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

/// Maximum permitted drop in percentage points on any comparable `task_type` (`Plan 038` T6).
pub const MAX_TASK_TYPE_DROP_PP: f64 = 2.0;

/// Per-`task_type` regression finding (`Plan 038` T6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskTypeRegression {
    pub task_type: String,
    pub champion_score: f64,
    pub candidate_score: f64,
    pub drop_pp: f64,
    pub comparable_cases: usize,
}

/// Paired bootstrap 95% CI and promotion report (`Plan 023` DK-11 + `Plan 038` T6).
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_type_regressions: Vec<TaskTypeRegression>,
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

/// Cluster-resampled 95% bootstrap CI grouped by `source_repo_hash` (`Plan 037` L0-05).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusterBootstrapResult {
    pub ci_low: f64,
    pub mean_delta: f64,
    pub ci_high: f64,
    pub distinct_clusters: usize,
    pub has_signal: bool,
}

/// Deterministic cluster bootstrap 95% CI grouped by `source_repo_hash` (`Plan 037` L0-05).
/// Resamples whole clusters with replacement so multiple cases from the same repo do not inflate
/// sample size. Declares `has_signal = false` when `distinct_clusters < CLUSTER_BOOTSTRAP_MIN_CLUSTERS`.
pub fn cluster_bootstrap_ci(
    deltas_by_cluster: &[(&str, f64)],
    resamples: usize,
    seed: u64,
) -> Res<ClusterBootstrapResult> {
    if deltas_by_cluster.is_empty() || resamples < 20 {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "cluster_bootstrap_ci", "n": deltas_by_cluster.len(), "resamples": resamples }),
        ));
    }
    let mut grouped: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for &(cluster, delta) in deltas_by_cluster {
        let key = cluster.trim();
        if key.is_empty() {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "cluster_bootstrap_ci", "reason": "empty_cluster" }),
            ));
        }
        grouped.entry(key).or_default().push(delta);
    }
    let cluster_means: Vec<f64> = grouped
        .values()
        .map(|vals| vals.iter().sum::<f64>() / vals.len() as f64)
        .collect();
    let c = cluster_means.len();
    let mean_delta = cluster_means.iter().sum::<f64>() / c as f64;
    if c < CLUSTER_BOOTSTRAP_MIN_CLUSTERS {
        return Ok(ClusterBootstrapResult {
            ci_low: mean_delta,
            mean_delta,
            ci_high: mean_delta,
            distinct_clusters: c,
            has_signal: false,
        });
    }
    let mut rng = Rng::new(seed);
    let mut means = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        let mut sum = 0.0;
        for _ in 0..c {
            sum += cluster_means[rng.below(c)];
        }
        means.push(sum / c as f64);
    }
    means.sort_by(|a, b| a.total_cmp(b));
    let lo_idx = ((resamples as f64) * 0.025).floor() as usize;
    let hi_idx = (((resamples as f64) * 0.975).ceil() as usize).min(resamples - 1);
    Ok(ClusterBootstrapResult {
        ci_low: means[lo_idx],
        mean_delta,
        ci_high: means[hi_idx],
        distinct_clusters: c,
        has_signal: true,
    })
}

/// Evaluates whether `candidate_runs` beats `champion_runs` under `Plan 023` DK-11 + `Plan 037` L0-06:
/// - Hard block when paired non-synthetic cases `< PROMOTE_MIN_CASES` (30).
/// - Paired bootstrap 95% CI lower bound strictly `> 0.0`.
/// - Token overhead `<= +10%` (`MAX_TOKEN_DELTA_RATIO`).
/// - Zero `D1-GUARD`/rule/Inquisitor/check violations (`eligible == true`).
pub fn evaluate_promotion(
    champion_runs: &[Run],
    candidate_runs: &[Run],
    resamples: usize,
    seed: u64,
) -> Res<BootstrapReport> {
    evaluate_promotion_inner(champion_runs, candidate_runs, None, resamples, seed)
}

/// Fail-closed, cluster-bootstrapped promotion evaluation (`Plan 037` L0-05 + L0-06):
/// excludes `CaseOrigin::Synthetic`, `synthetic:*`, and cases absent from `manifest`, and uses
/// `cluster_bootstrap_ci` grouped by `source_repo_hash` whenever any repo has `> 1` case.
pub fn evaluate_promotion_with_manifest(
    champion_runs: &[Run],
    candidate_runs: &[Run],
    manifest: &HoldoutManifest,
    resamples: usize,
    seed: u64,
) -> Res<BootstrapReport> {
    evaluate_promotion_inner(champion_runs, candidate_runs, Some(manifest), resamples, seed)
}

fn evaluate_promotion_inner(
    champion_runs: &[Run],
    candidate_runs: &[Run],
    manifest: Option<&HoldoutManifest>,
    resamples: usize,
    seed: u64,
) -> Res<BootstrapReport> {
    let champ_aggs = aggregate_by_case(champion_runs);
    let cand_aggs = aggregate_by_case(candidate_runs);
    let eligible = cand_aggs.iter().all(|a| a.el);
    let mut champ_map: BTreeMap<&str, &CaseAggregate> = BTreeMap::new();
    for a in champ_aggs
        .iter()
        .filter(|a| a.m == Mode::Behavioral && is_eligible_real_case(&a.case, manifest))
    {
        champ_map.insert(a.case.as_str(), a);
    }
    let mut cand_map: BTreeMap<&str, &CaseAggregate> = BTreeMap::new();
    for a in cand_aggs
        .iter()
        .filter(|a| a.m == Mode::Behavioral && is_eligible_real_case(&a.case, manifest))
    {
        cand_map.insert(a.case.as_str(), a);
    }
    let mut champ_scores = Vec::new();
    let mut cand_scores = Vec::new();
    let mut cluster_deltas: Vec<(String, f64)> = Vec::new();
    let mut champ_tok = 0.0f64;
    let mut cand_tok = 0.0f64;
    for (case_id, a) in &cand_map {
        if let Some(ch) = champ_map.get(case_id) {
            let score_of = |agg: &CaseAggregate| -> f64 {
                agg.ok_rate + 0.1 * sanitize_unit(agg.cov) + 0.25 * agg.win_rate
            };
            let ch_s = score_of(ch);
            let ca_s = score_of(a);
            champ_scores.push(ch_s);
            cand_scores.push(ca_s);
            let cluster = manifest
                .and_then(|m| m.cases.iter().find(|c| c.id == *case_id))
                .and_then(|c| c.source_repo_hash.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| (*case_id).to_string());
            cluster_deltas.push((cluster, ca_s - ch_s));
            champ_tok += ch.tok;
            cand_tok += a.tok;
        }
    }
    let task_type_regressions = match manifest {
        Some(m) => check_no_regression_by_task_type(
            candidate_runs,
            champion_runs,
            m,
            MAX_TASK_TYPE_DROP_PP,
        ),
        None => Vec::new(),
    };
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
            task_type_regressions,
        });
    }
    let distinct_clusters: BTreeSet<&str> =
        cluster_deltas.iter().map(|(c, _)| c.as_str()).collect();
    let multi_case_repo = distinct_clusters.len() < case_count;
    let (ci_low, mean_delta, ci_high, has_signal) = if multi_case_repo {
        let refs: Vec<(&str, f64)> = cluster_deltas
            .iter()
            .map(|(c, d)| (c.as_str(), *d))
            .collect();
        let res = cluster_bootstrap_ci(&refs, resamples, seed)?;
        (res.ci_low, res.mean_delta, res.ci_high, res.has_signal)
    } else {
        let (lo, mean, hi) = paired_bootstrap_ci(&champ_scores, &cand_scores, resamples, seed)?;
        (lo, mean, hi, true)
    };
    let token_delta_ratio = if champ_tok <= 0.0 {
        if cand_tok <= 0.0 {
            0.0
        } else {
            f64::INFINITY
        }
    } else {
        (cand_tok - champ_tok) / champ_tok
    };
    let promote_allowed = case_count >= PROMOTE_MIN_CASES
        && eligible
        && has_signal
        && ci_low > 0.0
        && token_delta_ratio <= MAX_TOKEN_DELTA_RATIO
        && task_type_regressions.is_empty();
    Ok(BootstrapReport {
        ci_low,
        mean_delta,
        ci_high,
        token_delta_ratio,
        eligible,
        case_count,
        min_cases: PROMOTE_MIN_CASES,
        promote_allowed,
        task_type_regressions,
    })
}

/// Hard non-regression gate per `task_type` (`Plan 038` T6):
/// Aggregates repetitions by case, omits `task_type` buckets without comparable pairs (zero NaN),
/// and flags any bucket whose mean `ok_rate` drops by more than `max_drop_pp` percentage points.
pub fn check_no_regression_by_task_type(
    candidate_runs: &[Run],
    champion_runs: &[Run],
    manifest: &HoldoutManifest,
    max_drop_pp: f64,
) -> Vec<TaskTypeRegression> {
    let champ_aggs = aggregate_by_case(champion_runs);
    let cand_aggs = aggregate_by_case(candidate_runs);
    let champ_by_case: BTreeMap<&str, &CaseAggregate> = champ_aggs
        .iter()
        .filter(|a| a.m == Mode::Behavioral && is_eligible_real_case(&a.case, Some(manifest)))
        .map(|a| (a.case.as_str(), a))
        .collect();
    let cand_by_case: BTreeMap<&str, &CaseAggregate> = cand_aggs
        .iter()
        .filter(|a| a.m == Mode::Behavioral && is_eligible_real_case(&a.case, Some(manifest)))
        .map(|a| (a.case.as_str(), a))
        .collect();

    let mut by_type: BTreeMap<&str, Vec<(f64, f64)>> = BTreeMap::new();
    for case in &manifest.cases {
        if case.mode != Mode::Behavioral || !is_eligible_real_case(&case.id, Some(manifest)) {
            continue;
        }
        if let (Some(ch), Some(ca)) = (
            champ_by_case.get(case.id.as_str()),
            cand_by_case.get(case.id.as_str()),
        ) {
            by_type
                .entry(case.task_type.as_str())
                .or_default()
                .push((ch.ok_rate, ca.ok_rate));
        }
    }

    let threshold = if max_drop_pp.is_finite() && max_drop_pp >= 0.0 {
        max_drop_pp
    } else {
        MAX_TASK_TYPE_DROP_PP
    };
    let mut violations = Vec::new();
    for (task_type, pairs) in by_type {
        if pairs.is_empty() {
            continue;
        }
        let n = pairs.len() as f64;
        let champ_mean = sanitize_unit(pairs.iter().map(|(ch, _)| *ch).sum::<f64>() / n);
        let cand_mean = sanitize_unit(pairs.iter().map(|(_, ca)| *ca).sum::<f64>() / n);
        let drop_pp = (champ_mean - cand_mean) * 100.0;
        if drop_pp > threshold + 1e-9 {
            violations.push(TaskTypeRegression {
                task_type: task_type.to_string(),
                champion_score: champ_mean,
                candidate_score: cand_mean,
                drop_pp,
                comparable_cases: pairs.len(),
            });
        }
    }
    violations
}

/// Persisted per-generation score over deterministic `Dev` sub-splits (`Plan 038` T5).
/// Never includes `CaseSplit::SealedTest` (`S0-SEAL`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationScore {
    pub generation: u64,
    pub dev_train_score: f64,
    pub dev_val_score: f64,
    #[serde(default)]
    pub sealed_free: bool,
}

/// Status returned by [`goodhart_breaker`] (`Plan 038` T5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakerStatus {
    pub triggered: bool,
    pub consecutive_divergent: usize,
    pub last_gap_pp: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Evaluates `dev_train` vs `dev_val` scores for one generation using `rotating_dev_fold` (`Plan 038` T5).
/// Fails closed with `Code::Leak` if any run belongs to `CaseSplit::SealedTest` (`S0-SEAL`).
pub fn evaluate_generation_split(
    generation: u64,
    runs: &[Run],
    manifest: &HoldoutManifest,
    k_folds: usize,
    fold_idx: usize,
) -> Res<GenerationScore> {
    reject_sealed_runs(runs, manifest)?;
    let (train_cases, val_cases) =
        manifest.rotating_dev_fold(Mode::Behavioral, k_folds, fold_idx)?;
    let train_ids: BTreeSet<&str> = train_cases.iter().map(|c| c.id.as_str()).collect();
    let val_ids: BTreeSet<&str> = val_cases.iter().map(|c| c.id.as_str()).collect();
    let aggs = aggregate_by_case(runs);
    let mean_for = |ids: &BTreeSet<&str>| -> f64 {
        let matched: Vec<f64> = aggs
            .iter()
            .filter(|a| a.m == Mode::Behavioral && ids.contains(a.case.as_str()))
            .map(|a| a.ok_rate)
            .collect();
        if matched.is_empty() {
            0.0
        } else {
            sanitize_unit(matched.iter().sum::<f64>() / matched.len() as f64)
        }
    };
    Ok(GenerationScore {
        generation,
        dev_train_score: mean_for(&train_ids),
        dev_val_score: mean_for(&val_ids),
        sealed_free: true,
    })
}

/// Anti-Goodhart / Winner's Curse circuit breaker (`Plan 038` T5):
/// Triggers when `dev_train` rises while `dev_val` stagnates/drops, OR when `(dev_train - dev_val)`
/// exceeds `threshold_pp` percentage points, for 2 consecutive generations.
pub fn goodhart_breaker(history: &[GenerationScore], threshold_pp: f64) -> BreakerStatus {
    if history.is_empty() {
        return BreakerStatus {
            triggered: false,
            consecutive_divergent: 0,
            last_gap_pp: 0.0,
            reason: None,
        };
    }
    let thr = if threshold_pp.is_finite() && threshold_pp >= 0.0 {
        threshold_pp
    } else {
        5.0
    };
    let mut consecutive = 0usize;
    let mut last_gap_pp = 0.0f64;
    let mut last_reason: Option<String> = None;
    for idx in 0..history.len() {
        let curr = &history[idx];
        let gap_pp = (sanitize_unit(curr.dev_train_score) - sanitize_unit(curr.dev_val_score)) * 100.0;
        last_gap_pp = gap_pp;
        let gap_exceeded = gap_pp > thr + 1e-9;
        let diverged_from_prev = if idx > 0 {
            let prev = &history[idx - 1];
            sanitize_unit(curr.dev_train_score) > sanitize_unit(prev.dev_train_score) + 1e-9
                && sanitize_unit(curr.dev_val_score) <= sanitize_unit(prev.dev_val_score) + 1e-9
        } else {
            false
        };
        if diverged_from_prev || gap_exceeded {
            consecutive += 1;
            last_reason = Some(if diverged_from_prev {
                "dev_train_up_dev_val_stagnant_or_down".to_string()
            } else {
                format!("selection_gap_exceeded:{gap_pp:.2}pp>{thr:.2}pp")
            });
        } else {
            consecutive = 0;
            last_reason = None;
        }
    }
    let triggered = consecutive >= 2;
    BreakerStatus {
        triggered,
        consecutive_divergent: consecutive,
        last_gap_pp,
        reason: if triggered { last_reason } else { None },
    }
}

/// Extracts explicit `(confidence, correct)` calibration pairs from runs (`Plan 038` T7).
/// Never fabricates confidence from `ok_rate` or `mean_ok`.
pub fn calibration_pairs_from_runs(runs: &[Run]) -> Vec<(f64, bool)> {
    runs.iter()
        .filter_map(|r| {
            r.confidence
                .filter(|c| c.is_finite())
                .map(|c| (sanitize_unit(c), r.ok))
        })
        .collect()
}

/// Deterministic Expected Calibration Error (ECE) over explicit `(confidence, correct)` pairs (`Plan 038` T7).
/// Returns `None` when fewer than 2 valid finite pairs exist or `bins == 0`.
pub fn ece(pairs: &[(f64, bool)], bins: usize) -> Option<f64> {
    if bins == 0 {
        return None;
    }
    let valid: Vec<(f64, bool)> = pairs
        .iter()
        .copied()
        .filter(|(c, _)| c.is_finite())
        .map(|(c, ok)| (sanitize_unit(c), ok))
        .collect();
    if valid.len() < 2 {
        return None;
    }
    let mut counts = vec![0usize; bins];
    let mut sum_conf = vec![0.0f64; bins];
    let mut sum_acc = vec![0.0f64; bins];
    for (conf, ok) in &valid {
        let mut idx = (*conf * bins as f64).floor() as usize;
        if idx >= bins {
            idx = bins - 1;
        }
        counts[idx] += 1;
        sum_conf[idx] += *conf;
        if *ok {
            sum_acc[idx] += 1.0;
        }
    }
    let n = valid.len() as f64;
    let mut err = 0.0f64;
    for b in 0..bins {
        if counts[b] > 0 {
            let nb = counts[b] as f64;
            let avg_conf = sum_conf[b] / nb;
            let avg_acc = sum_acc[b] / nb;
            err += (nb / n) * (avg_acc - avg_conf).abs();
        }
    }
    Some(sanitize_unit(err))
}

/// Deterministic Area Under the Risk-Coverage Curve (AURC) over explicit `(confidence, correct)` pairs (`Plan 038` T7).
/// Uses stable descending confidence order with conservative tie-breaking (errors first on equal confidence).
/// Returns `None` when fewer than 2 valid finite pairs exist.
pub fn aurc(pairs: &[(f64, bool)]) -> Option<f64> {
    let mut valid: Vec<(f64, bool)> = pairs
        .iter()
        .copied()
        .filter(|(c, _)| c.is_finite())
        .map(|(c, ok)| (sanitize_unit(c), ok))
        .collect();
    if valid.len() < 2 {
        return None;
    }
    valid.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let n = valid.len() as f64;
    let mut errors = 0usize;
    let mut risk_sum = 0.0f64;
    for (idx, (_, ok)) in valid.iter().enumerate() {
        if !ok {
            errors += 1;
        }
        let coverage_k = (idx + 1) as f64;
        risk_sum += (errors as f64) / coverage_k;
    }
    Some(sanitize_unit(risk_sum / n))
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
