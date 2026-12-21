use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::{Mode, MAX_K};
use crate::holdout::HoldoutManifest;
use crate::{Code, Fault, Res};

/// One holdout case run by one variant. Never built from operative `evals.jsonl` sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub h: String,
    pub m: Mode,
    pub case: String,
    /// Harness and CLI flag profile that produced the run, e.g. `claude` + `min`.
    pub hn: String,
    pub pf: String,
    pub tok: u64,
    /// Parliament approved the decree.
    pub ok: bool,
    #[serde(default)]
    pub win: bool,
    #[serde(default)]
    pub gf: u32,
    #[serde(default)]
    pub rr: u32,
    #[serde(default)]
    pub ip: u32,
    /// Failures from `parlamento check` or `E_RULES_STALE` (`P2-01`).
    #[serde(default)]
    pub cf: u32,
    /// Graph invariant coverage in `[0.0, 1.0]` (`Plan 022` P22-04).
    #[serde(default)]
    pub cov: f64,
    /// Change amplification: number of modules touched (`Plan 022` P22-04).
    #[serde(default)]
    pub amp: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_source_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_hash: Option<String>,
    /// Reported model identifier for drift detection (`E_DRIFT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reported model family for drift detection (`E_DRIFT`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Optional chamber/slot identifier for exact per-seat drift verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<String>,
    /// External judge model recorded outside candidate seat to preserve `E_DRIFT` (`DK-09a`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    /// External judge family recorded outside candidate seat (`DK-09a`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_family: Option<String>,
}

impl Run {
    pub fn is_clean(&self) -> bool {
        self.gf == 0 && self.rr == 0 && self.ip == 0 && self.cf == 0
    }
}

/// Sanitizes a unit-interval metric: non-finite values (`NaN`, `±Inf`) become `0.0`.
pub fn sanitize_unit(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Lexicographic fitness: `el` -> `has_behavioral` -> `a` -> `cov` -> `w` -> `ef` (`Plan 022` / `Plan 026`).
/// All continuous terms live in [0.0, 1.0].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fitness {
    pub h: String,
    pub el: bool,
    #[serde(default)]
    pub has_behavioral: bool,
    pub a: f64,
    #[serde(default)]
    pub cov: f64,
    pub w: f64,
    pub ef: f64,
    #[serde(default)]
    pub amp: f64,
    pub tok: f64,
    pub n: usize,
}

/// Conditional open-weights judge spike thresholds (`Plan 023` DK-09a).
pub const OPEN_JUDGE_TIE_THRESHOLD: f64 = 0.40;
pub const OPEN_JUDGE_MIN_KAPPA: f64 = 0.60;

/// Returns true only when deterministic checks tie in >= 40% of comparisons and human agreement
/// is below `0.60` (or unmeasured), gating the conditional `DK-09a` spike.
pub fn needs_open_judge_spike(deterministic_tie_rate: f64, human_kappa: Option<f64>) -> bool {
    deterministic_tie_rate >= OPEN_JUDGE_TIE_THRESHOLD
        && human_kappa.is_none_or(|k| k < OPEN_JUDGE_MIN_KAPPA)
}

pub fn same_variant(h: &str, runs: &[Run]) -> Res<()> {
    match runs.iter().find(|run| run.h != h) {
        Some(foreign) => Err(Fault::new(
            Code::Hash,
            json!({ "want": h, "got": foreign.h, "case": foreign.case }),
        )),
        None => Ok(()),
    }
}

/// Approval rate a variant must hold over the `K=5` seed cases before Darwin widens it to the holdout.
pub const MIN_A: f64 = 0.8;

/// Behavioral evidence over the seed cases: distinct cases `k`, eligibility `el`, approval rate `a`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Consistency {
    pub h: String,
    pub k: usize,
    pub el: bool,
    pub a: f64,
}

/// Passes only with `MAX_K` distinct behavioral cases, no guard/rule/Inquisitor/check/replay failure and `a >= MIN_A`.
/// A rerun of the same case counts once: the last record wins, as in `Store::record`.
pub fn consistency(h: &str, runs: &[Run]) -> Res<Consistency> {
    same_variant(h, runs)?;
    let replay_clean = runs
        .iter()
        .filter(|run| run.m == Mode::Replay)
        .all(|run| run.is_clean() && run.ok);
    let mut cases: BTreeMap<&str, &Run> = BTreeMap::new();
    for run in runs.iter().filter(|run| run.m == Mode::Behavioral) {
        cases.insert(run.case.as_str(), run);
    }
    let k = cases.len();
    let passed = cases.values().filter(|run| run.ok).count();
    let a = if k == 0 {
        0.0
    } else {
        sanitize_unit(passed as f64 / k as f64)
    };
    let c = Consistency {
        h: h.to_string(),
        k,
        el: replay_clean && cases.values().all(|run| run.is_clean()),
        a,
    };
    if k < MAX_K || !c.el || !c.a.is_finite() || c.a < MIN_A {
        return Err(Fault::new(
            Code::Consist,
            json!({ "h": h, "k": k, "el": c.el, "a": c.a, "min_k": MAX_K, "min_a": MIN_A }),
        ));
    }
    Ok(c)
}

/// Scores every variant present in `runs`. Efficiency is min-max normalized across that pool.
/// Per `DK-02`, `P22-04` and `DH-05`, any failed `Mode::Replay` run invalidates `el`; when a
/// variant has `Mode::Behavioral` runs, quality terms (`a`, `cov`, `w`, `amp`, `tok`) are computed
/// strictly from `Mode::Behavioral` and `has_behavioral` is `true`.
pub fn score(runs: &[Run]) -> Vec<Fitness> {
    let mut groups: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for run in runs {
        groups.entry(run.h.as_str()).or_default().push(run);
    }
    let mut out: Vec<Fitness> = groups
        .into_iter()
        .map(|(h, group)| {
            let el = group
                .iter()
                .all(|run| run.is_clean() && (run.m != Mode::Replay || run.ok));
            let behavioral: Vec<&Run> = group
                .iter()
                .copied()
                .filter(|r| r.m == Mode::Behavioral)
                .collect();
            let has_behavioral = !behavioral.is_empty();
            let quality = if has_behavioral {
                &behavioral
            } else {
                &group
            };
            let n = quality.len() as f64;
            let rate = |pick: fn(&Run) -> bool| {
                sanitize_unit(quality.iter().filter(|run| pick(run)).count() as f64 / n)
            };
            let cov = sanitize_unit(
                quality.iter().map(|run| sanitize_unit(run.cov)).sum::<f64>() / n,
            );
            Fitness {
                h: h.to_string(),
                el,
                has_behavioral,
                a: rate(|run| run.ok),
                cov,
                w: rate(|run| run.win),
                ef: 0.0,
                amp: quality.iter().map(|run| run.amp as f64).sum::<f64>() / n,
                tok: quality.iter().map(|run| run.tok as f64).sum::<f64>() / n,
                n: quality.len(),
            }
        })
        .collect();
    let lo = out.iter().map(|f| f.tok).fold(f64::INFINITY, f64::min);
    let hi = out.iter().map(|f| f.tok).fold(f64::NEG_INFINITY, f64::max);
    for fitness in &mut out {
        fitness.ef = if hi > lo && hi.is_finite() && lo.is_finite() {
            sanitize_unit((hi - fitness.tok) / (hi - lo))
        } else {
            1.0
        };
    }
    out.sort_by(compare);
    out
}

/// Rejects any run belonging to `sealed_test` so optimization/fitness never reads sealed cases (`Plan 028` S0-SEAL).
pub fn reject_sealed_runs(runs: &[Run], manifest: &HoldoutManifest) -> Res<()> {
    if let Some(leaked) = runs.iter().find(|r| manifest.is_sealed_case(&r.case)) {
        return Err(Fault::new(
            Code::Leak,
            json!({
                "at": "fitness.sealed_test",
                "case": leaked.case,
                "h": leaked.h
            }),
        ));
    }
    Ok(())
}

/// Scores variants strictly on `dev` cases, aborting with `Code::Leak` if any `sealed_test` run is present (`S0-SEAL`).
pub fn score_dev_only(runs: &[Run], manifest: &HoldoutManifest) -> Res<Vec<Fitness>> {
    reject_sealed_runs(runs, manifest)?;
    Ok(score(runs))
}

/// Best first (`el -> has_behavioral -> a -> cov -> w -> ef`) WITHOUT hash tie-breaking (`DH-02`, `DH-05`).
/// Use this for selection and MAP-Elites replacement so ties never cause blind extinction.
pub fn compare_fitness(x: &Fitness, y: &Fitness) -> Ordering {
    y.el.cmp(&x.el)
        .then(y.has_behavioral.cmp(&x.has_behavioral))
        .then(sanitize_unit(y.a).total_cmp(&sanitize_unit(x.a)))
        .then(sanitize_unit(y.cov).total_cmp(&sanitize_unit(x.cov)))
        .then(sanitize_unit(y.w).total_cmp(&sanitize_unit(x.w)))
        .then(sanitize_unit(y.ef).total_cmp(&sanitize_unit(x.ef)))
}

/// Deterministic total order for sorting `score()` output (`compare_fitness` + hash tie-breaker).
pub fn compare(x: &Fitness, y: &Fitness) -> Ordering {
    compare_fitness(x, y).then(x.h.cmp(&y.h))
}
