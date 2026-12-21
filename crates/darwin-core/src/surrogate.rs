//! Lightweight CPU-only meta-learning surrogate (`Plan 014` Parte A: D14-01..D14-03).
//! Zero GPU, zero Python runtime, zero external ML crates, `< 50 ms` inference in pure Rust.
//! Full GBDT and Bayesian Optimization are deferred until `>= 200` real `Mode::Behavioral` runs.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::{contains_api_key_pattern, Mode};
use crate::fitness::{sanitize_unit, Fitness, Run};
use crate::gates::require_plan14_gate;
use crate::genome_v2::{AgentGenome, MIN_EPSILON};
use crate::mutate::{Rng, Variant};
use crate::store::{Fossil, GuardReject};
use crate::{Code, Fault, Res};

/// Deterministic tabular feature row extracted from `lineage.jsonl`, `runs.jsonl`, and `fossils.jsonl` (`D14-01`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureRow {
    pub agent: String,
    pub h: String,
    pub case_id: String,
    pub mode: Mode,
    pub generation: u32,
    pub operator: String,
    pub parent_count: usize,
    pub seat_diversity: f64,
    pub active_defaults: usize,
    pub risk_hint: f64,
    /// Target labels: eligibility, approval, win, coverage, tokens.
    pub el: bool,
    pub a: f64,
    pub w: f64,
    pub cov: f64,
    pub tok: u64,
    /// Deterministic D1-GUARD / fossil rejection counts for this variant (`Plan 035` MC-B2).
    #[serde(default)]
    pub guard_reject_count: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reject_by_reason: BTreeMap<String, u32>,
}

impl FeatureRow {
    /// Fixed-length numeric feature vector consumed by pure-Rust surrogates (`D14-02`).
    pub fn to_vec(&self) -> [f64; 6] {
        let op_code = match self.operator.as_str() {
            "flip" => 0.25,
            "swap" => 0.50,
            "cross" => 0.75,
            "genesis" => 1.0,
            _ => 0.0,
        };
        [
            1.0,
            (self.generation as f64 / 10.0).min(1.0),
            op_code,
            (self.parent_count as f64 / 2.0).min(1.0),
            sanitize_unit(self.seat_diversity),
            (self.active_defaults as f64 / 12.0).min(1.0),
        ]
    }
}

/// Extracts deterministic tabular features from evolutionary history and verifies `parlamento-guard` (`D14-01`).
pub fn export_features(
    agent: &str,
    living: &[Variant],
    fossils: &[Fossil],
    runs: &[Run],
) -> Res<Vec<FeatureRow>> {
    export_features_with_rejects(agent, living, fossils, runs, &[])
}

/// Extracts deterministic tabular features including `guard_rejects.jsonl` counts per variant (`Plan 035` MC-B2).
pub fn export_features_with_rejects(
    agent: &str,
    living: &[Variant],
    fossils: &[Fossil],
    runs: &[Run],
    rejects: &[GuardReject],
) -> Res<Vec<FeatureRow>> {
    let mut by_hash: BTreeMap<&str, &Variant> = BTreeMap::new();
    for v in living {
        by_hash.insert(v.h.as_str(), v);
    }
    for f in fossils {
        by_hash.entry(f.v.h.as_str()).or_insert(&f.v);
    }
    let mut rejects_by_h: BTreeMap<&str, (u32, BTreeMap<String, u32>)> = BTreeMap::new();
    for rej in rejects {
        let entry = rejects_by_h.entry(rej.h.as_str()).or_default();
        entry.0 = entry.0.saturating_add(1);
        *entry
            .1
            .entry(rej.reason.as_str().to_string())
            .or_insert(0) += 1;
    }
    let mut rows = Vec::with_capacity(runs.len());
    for run in runs {
        let (generation, operator, parent_count, seat_diversity, active_defaults) =
            if let Some(var) = by_hash.get(run.h.as_str()) {
                let families: BTreeSet<&str> =
                    var.z.seats.values().map(|s| s.family.as_str()).collect();
                let diversity = if var.z.seats.is_empty() {
                    0.0
                } else {
                    families.len() as f64 / var.z.seats.len() as f64
                };
                let defaults: usize = var.z.expr.values().map(BTreeSet::len).sum();
                let op = var
                    .o
                    .first()
                    .map(|op| format!("{op:?}").to_ascii_lowercase())
                    .unwrap_or_else(|| "genesis".to_string());
                (var.g, op, var.p.len(), diversity, defaults)
            } else {
                (0, "unknown".to_string(), 0, 0.0, 0)
            };
        let (guard_reject_count, reject_by_reason) = rejects_by_h
            .get(run.h.as_str())
            .cloned()
            .unwrap_or_default();
        let row = FeatureRow {
            agent: agent.to_string(),
            h: run.h.clone(),
            case_id: run.case.clone(),
            mode: run.m,
            generation,
            operator,
            parent_count,
            seat_diversity,
            active_defaults,
            risk_hint: if run.amp > 0 {
                (run.amp as f64 / 5.0).min(1.0)
            } else {
                0.2
            },
            el: run.is_clean(),
            a: if run.ok { 1.0 } else { 0.0 },
            w: if run.win { 1.0 } else { 0.0 },
            cov: sanitize_unit(run.cov),
            tok: run.tok,
            guard_reject_count,
            reject_by_reason,
        };
        let line = serde_json::to_string(&row).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(Code::Leak, json!({ "at": "export_features" })));
        }
        rows.push(row);
    }
    Ok(rows)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Prediction {
    /// Predicted eligibility probability in `[0.0, 1.0]`.
    pub p_el: f64,
    /// Predicted quality score in `[0.0, 1.0]`.
    pub score: f64,
    /// Predicted token cost.
    pub est_tok: f64,
    /// Upper confidence / acquisition bonus.
    pub acquisition: f64,
}

/// Lightweight CPU surrogate contract (`Plan 014` D14-02, Senate T14 amendment).
pub trait Surrogate {
    fn name(&self) -> &'static str;
    fn fit(&mut self, rows: &[FeatureRow]);
    fn predict(&self, features: &[f64; 6]) -> Prediction;
}

/// Contextual Bandit (diagonal LinUCB) surrogate in pure Rust (`D14-02`).
#[derive(Debug, Clone)]
pub struct ContextualBandit {
    alpha: f64,
    weights_score: [f64; 6],
    weights_el: [f64; 6],
    diag_prec: [f64; 6],
    mean_tok: f64,
}

impl ContextualBandit {
    pub fn new(alpha: f64) -> Self {
        Self {
            alpha: alpha.max(0.05),
            weights_score: [0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
            weights_el: [0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
            diag_prec: [1.0; 6],
            mean_tok: 3_668.0,
        }
    }
}

impl Default for ContextualBandit {
    fn default() -> Self {
        Self::new(0.35)
    }
}

impl Surrogate for ContextualBandit {
    fn name(&self) -> &'static str {
        "contextual_bandit_linucb"
    }

    fn fit(&mut self, rows: &[FeatureRow]) {
        if rows.is_empty() {
            return;
        }
        let mut a_diag = [1.0f64; 6];
        let mut b_score = [0.0f64; 6];
        let mut b_el = [0.0f64; 6];
        let mut tok_sum = 0.0f64;
        for row in rows {
            let x = row.to_vec();
            let y_el = if row.el { 1.0 } else { 0.0 };
            let y_score = if row.el {
                0.6 * row.a + 0.25 * row.cov + 0.15 * row.w
            } else {
                0.0
            };
            tok_sum += row.tok as f64;
            for i in 0..6 {
                a_diag[i] += x[i] * x[i];
                b_score[i] += x[i] * y_score;
                b_el[i] += x[i] * y_el;
            }
        }
        for i in 0..6 {
            self.diag_prec[i] = 1.0 / a_diag[i];
            self.weights_score[i] = b_score[i] / a_diag[i];
            self.weights_el[i] = b_el[i] / a_diag[i];
        }
        self.mean_tok = tok_sum / rows.len() as f64;
    }

    fn predict(&self, x: &[f64; 6]) -> Prediction {
        let mut raw_score = 0.0;
        let mut raw_el = 0.0;
        let mut var = 0.0;
        for i in 0..6 {
            raw_score += self.weights_score[i] * x[i];
            raw_el += self.weights_el[i] * x[i];
            var += x[i] * x[i] * self.diag_prec[i];
        }
        let score = raw_score.clamp(0.0, 1.0);
        let p_el = raw_el.clamp(0.0, 1.0);
        let bonus = self.alpha * var.sqrt();
        Prediction {
            p_el,
            score,
            est_tok: self.mean_tok,
            acquisition: (p_el * score + bonus).clamp(0.0, 2.0),
        }
    }
}

/// Deterministic decision stump / linear baseline in pure Rust (`D14-02`).
#[derive(Debug, Clone)]
pub struct LinearStumpBaseline {
    feature_idx: usize,
    threshold: f64,
    lo_score: f64,
    hi_score: f64,
    lo_el: f64,
    hi_el: f64,
    mean_tok: f64,
}

impl Default for LinearStumpBaseline {
    fn default() -> Self {
        Self {
            feature_idx: 4,
            threshold: 0.5,
            lo_score: 0.5,
            hi_score: 0.5,
            lo_el: 0.5,
            hi_el: 0.5,
            mean_tok: 3_668.0,
        }
    }
}

impl Surrogate for LinearStumpBaseline {
    fn name(&self) -> &'static str {
        "linear_stump_baseline"
    }

    fn fit(&mut self, rows: &[FeatureRow]) {
        if rows.is_empty() {
            return;
        }
        self.mean_tok = rows.iter().map(|r| r.tok as f64).sum::<f64>() / rows.len() as f64;
        let mut best_loss = f64::INFINITY;
        let thresholds = [0.25, 0.5, 0.75];
        for idx in 1..6 {
            for &thr in &thresholds {
                let (mut lo_s, mut lo_e, mut lo_n) = (0.0, 0.0, 0.0);
                let (mut hi_s, mut hi_e, mut hi_n) = (0.0, 0.0, 0.0);
                for r in rows {
                    let v = r.to_vec()[idx];
                    let y_e = if r.el { 1.0 } else { 0.0 };
                    let y_s = if r.el {
                        0.6 * r.a + 0.25 * r.cov + 0.15 * r.w
                    } else {
                        0.0
                    };
                    if v < thr {
                        lo_s += y_s;
                        lo_e += y_e;
                        lo_n += 1.0;
                    } else {
                        hi_s += y_s;
                        hi_e += y_e;
                        hi_n += 1.0;
                    }
                }
                let lo_ms = if lo_n > 0.0 { lo_s / lo_n } else { 0.5 };
                let hi_ms = if hi_n > 0.0 { hi_s / hi_n } else { 0.5 };
                let lo_me = if lo_n > 0.0 { lo_e / lo_n } else { 0.5 };
                let hi_me = if hi_n > 0.0 { hi_e / hi_n } else { 0.5 };
                let mut loss = 0.0;
                for r in rows {
                    let v = r.to_vec()[idx];
                    let y_s = if r.el {
                        0.6 * r.a + 0.25 * r.cov + 0.15 * r.w
                    } else {
                        0.0
                    };
                    let pred = if v < thr { lo_ms } else { hi_ms };
                    loss += (y_s - pred).powi(2);
                }
                if loss < best_loss {
                    best_loss = loss;
                    self.feature_idx = idx;
                    self.threshold = thr;
                    self.lo_score = lo_ms;
                    self.hi_score = hi_ms;
                    self.lo_el = lo_me;
                    self.hi_el = hi_me;
                }
            }
        }
    }

    fn predict(&self, x: &[f64; 6]) -> Prediction {
        let (score, p_el) = if x[self.feature_idx] < self.threshold {
            (self.lo_score, self.lo_el)
        } else {
            (self.hi_score, self.hi_el)
        };
        Prediction {
            p_el: p_el.clamp(0.0, 1.0),
            score: score.clamp(0.0, 1.0),
            est_tok: self.mean_tok,
            acquisition: (p_el * score).clamp(0.0, 1.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CvMetrics {
    pub model: String,
    pub folds: usize,
    pub mse_score: f64,
    pub el_accuracy: f64,
    pub tok_mae: f64,
}

/// Group k-fold cross-validation grouped by `case_id` to prevent case leakage (`D14-02`).
pub fn group_kfold_cv<S: Surrogate + Default>(rows: &[FeatureRow], k_folds: usize) -> Res<CvMetrics> {
    let cases: Vec<String> = rows
        .iter()
        .map(|r| r.case_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let folds = k_folds.clamp(2, cases.len().max(2));
    if cases.len() < 2 {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "group_kfold_cv", "distinct_cases": cases.len() }),
        ));
    }
    let mut sq_err = 0.0;
    let mut el_ok = 0usize;
    let mut tok_err = 0.0;
    let mut count = 0usize;
    for fold in 0..folds {
        let test_cases: BTreeSet<&str> = cases
            .iter()
            .enumerate()
            .filter(|(idx, _)| idx % folds == fold)
            .map(|(_, c)| c.as_str())
            .collect();
        let train: Vec<FeatureRow> = rows
            .iter()
            .filter(|r| !test_cases.contains(r.case_id.as_str()))
            .cloned()
            .collect();
        let test: Vec<&FeatureRow> = rows
            .iter()
            .filter(|r| test_cases.contains(r.case_id.as_str()))
            .collect();
        if train.is_empty() || test.is_empty() {
            continue;
        }
        let mut model = S::default();
        model.fit(&train);
        for row in test {
            let pred = model.predict(&row.to_vec());
            let y_s = if row.el {
                0.6 * row.a + 0.25 * row.cov + 0.15 * row.w
            } else {
                0.0
            };
            sq_err += (y_s - pred.score).powi(2);
            if (pred.p_el >= 0.5) == row.el {
                el_ok += 1;
            }
            tok_err += (row.tok as f64 - pred.est_tok).abs();
            count += 1;
        }
    }
    let denom = count.max(1) as f64;
    Ok(CvMetrics {
        model: S::default().name().to_string(),
        folds,
        mse_score: sq_err / denom,
        el_accuracy: el_ok as f64 / denom,
        tok_mae: tok_err / denom,
    })
}

/// Scores candidate `AgentGenome` proposals with a fitted `Surrogate` while strictly enforcing
/// `require_plan14_gate(runs)` (`E_CONSIST` on replay-only histories) and `epsilon` exploration (`D14-03`).
pub fn propose_guided<S: Surrogate>(
    runs: &[Run],
    surrogate: &S,
    candidates: Vec<(AgentGenome, [f64; 6])>,
    top_n: usize,
    epsilon: f64,
    seed: u64,
) -> Res<Vec<(AgentGenome, Prediction)>> {
    require_plan14_gate(runs)?;
    if candidates.is_empty() || top_n == 0 {
        return Err(Fault::new(Code::Input, json!({ "at": "propose_guided" })));
    }
    let mut scored: Vec<(AgentGenome, Prediction)> = candidates
        .into_iter()
        .map(|(g, x)| {
            let mut p = surrogate.predict(&x);
            if !p.acquisition.is_finite() {
                p.acquisition = 0.0;
            }
            (g, p)
        })
        .collect();
    let rank_acq = |v: f64| if v.is_finite() { v } else { f64::NEG_INFINITY };
    scored.sort_by(|a, b| {
        rank_acq(b.1.acquisition)
            .total_cmp(&rank_acq(a.1.acquisition))
            .then_with(|| a.0.hash().cmp(&b.0.hash()))
    });
    let mut rng = Rng::new(seed);
    let eps = if epsilon.is_finite() {
        epsilon.clamp(MIN_EPSILON, 1.0)
    } else {
        MIN_EPSILON
    };
    let mut selected = Vec::with_capacity(top_n.min(scored.len()));
    while selected.len() < top_n && !scored.is_empty() {
        let roll = (rng.below(1000) as f64) / 1000.0;
        let pick_idx = if roll < eps && scored.len() > 1 {
            rng.below(scored.len())
        } else {
            0
        };
        selected.push(scored.remove(pick_idx));
    }
    Ok(selected)
}

/// Helper to build a feature vector for an `AgentGenome` candidate during `propose --guided`.
pub fn genome_features(genome: &AgentGenome, generation: u32, operator: &str) -> [f64; 6] {
    let families: BTreeSet<&str> = genome.seats.values().map(|s| s.family.as_str()).collect();
    let diversity = if genome.seats.is_empty() {
        0.0
    } else {
        families.len() as f64 / genome.seats.len() as f64
    };
    let defaults: usize = genome.expr.values().map(BTreeSet::len).sum();
    let op_code = match operator {
        "flip" => 0.25,
        "swap" => 0.50,
        "cross" => 0.75,
        _ => 0.0,
    };
    [
        1.0,
        (generation as f64 / 10.0).min(1.0),
        op_code,
        0.5,
        diversity.clamp(0.0, 1.0),
        (defaults as f64 / 12.0).min(1.0),
    ]
}

/// Summarizes a fitness vector for trajectory export and diagnostics.
pub fn scalar_fitness(f: &Fitness) -> f64 {
    if !f.el {
        return 0.0;
    }
    0.55 * f.a + 0.20 * f.cov + 0.15 * f.w + 0.10 * f.ef
}
