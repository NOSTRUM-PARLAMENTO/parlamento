// Copia literal de crates/darwin-core/src/surrogate.rs en su variante v2 (previa a la optimización v3).
// Es el oráculo de equivalencia del sustituto: no editar salvo para seguir a la versión aprobada.
// Único cambio: `crate::` pasa a `darwin_core::`, porque aquí se compila como módulo de una prueba.
#![allow(dead_code)]

//! Lightweight CPU-only meta-learning surrogate (`Plan 014` Parte A: D14-01..D14-03).
//! Zero GPU, zero Python runtime, zero external ML crates, `< 50 ms` inference in pure Rust.
//! Full GBDT and Bayesian Optimization are deferred until `>= 200` real `Mode::Behavioral` runs.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::json;

use darwin_core::archive::MapElitesArchive;
use darwin_core::budget::{contains_api_key_pattern, Mode};
use darwin_core::fitness::{sanitize_unit, Fitness, Run};
use darwin_core::gates::require_plan14_gate;
use darwin_core::genome_v2::{AgentGenome, MIN_EPSILON};
use darwin_core::mutate::{Op, Rng, Variant};

fn op_tag(op: &Op) -> &'static str {
    match op {
        Op::Flip { .. } => "flip",
        Op::Swap { .. } => "swap",
        Op::Cross { .. } => "cross",
    }
}
use darwin_core::store::{Fossil, GuardReject};
use darwin_core::{Code, Fault, Res};

/// Unified feature dimension shared across `FeatureRow::to_vec`, `Surrogate`, `ContextualBandit`,
/// `LinearStumpBaseline`, `propose_guided`, and `genome_features` (`Plan 037` L0-04).
pub const FEATURE_DIM: usize = 8;

/// Read-only generational cultural signals aggregated exclusively from Dev history (`Plan 037` L1-01):
/// operator death rates, ancestor (`parent_id`) death rates, ancestor MAP-Elites cells, and
/// optional compact lessons (`ADR-0021` / `lessons.rs`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CulturalSignals {
    pub op_death_rate: BTreeMap<String, f64>,
    pub ancestor_death_rate: BTreeMap<String, f64>,
    pub ancestor_cell: BTreeMap<String, usize>,
    #[serde(default)]
    pub lessons: Vec<String>,
}

impl CulturalSignals {
    /// Pre-execution prior death rate for a candidate `(operator, parent_id)` in `[0.0, 1.0]`.
    pub fn prior_death_rate(&self, operator: &str, parent_id: Option<&str>) -> f64 {
        let op_rate = self.op_death_rate.get(operator).copied();
        let parent_rate = parent_id.and_then(|p| self.ancestor_death_rate.get(p).copied());
        match (op_rate, parent_rate) {
            (Some(a), Some(b)) => sanitize_unit(0.5 * (a + b)),
            (Some(a), None) => sanitize_unit(a),
            (None, Some(b)) => sanitize_unit(b),
            (None, None) => 0.0,
        }
    }
}

/// Aggregates read-only cultural inheritance signals from Dev-only history (`Plan 037` L1-01).
/// Never reads any variant whose runs touch `sealed_cases`.
pub fn extract_cultural_signals(
    living: &[Variant],
    fossils: &[Fossil],
    rejects: &[GuardReject],
    archive: &MapElitesArchive,
    sealed_cases: &BTreeSet<String>,
    runs: &[Run],
    lessons: Vec<String>,
) -> CulturalSignals {
    let sealed_hashes: BTreeSet<&str> = runs
        .iter()
        .filter(|r| sealed_cases.contains(&r.case))
        .map(|r| r.h.as_str())
        .collect();

    let mut op_total: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut op_dead: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut parent_total: BTreeMap<String, u32> = BTreeMap::new();
    let mut parent_dead: BTreeMap<String, u32> = BTreeMap::new();

    for v in living {
        if sealed_hashes.contains(v.h.as_str()) {
            continue;
        }
        let op = v.o.first().map(op_tag).unwrap_or("genesis");
        *op_total.entry(op).or_insert(0) += 1;
        if let Some(p) = v.p.first() {
            *parent_total.entry(p.clone()).or_insert(0) += 1;
        }
    }
    for f in fossils {
        if sealed_hashes.contains(f.v.h.as_str()) {
            continue;
        }
        let op = f.v.o.first().map(op_tag).unwrap_or("genesis");
        *op_total.entry(op).or_insert(0) += 1;
        *op_dead.entry(op).or_insert(0) += 1;
        if let Some(p) = f.v.p.first() {
            *parent_total.entry(p.clone()).or_insert(0) += 1;
            *parent_dead.entry(p.clone()).or_insert(0) += 1;
        }
    }
    for rej in rejects {
        if sealed_hashes.contains(rej.h.as_str()) {
            continue;
        }
        if let Some(p) = &rej.parent_id {
            *parent_total.entry(p.clone()).or_insert(0) += 1;
            *parent_dead.entry(p.clone()).or_insert(0) += 1;
        }
    }

    let op_death_rate = op_total
        .into_iter()
        .map(|(k, tot)| {
            let dead = op_dead.get(k).copied().unwrap_or(0);
            (k.to_string(), sanitize_unit(dead as f64 / tot.max(1) as f64))
        })
        .collect();
    let ancestor_death_rate = parent_total
        .into_iter()
        .map(|(k, tot)| {
            let dead = parent_dead.get(&k).copied().unwrap_or(0);
            (k, sanitize_unit(dead as f64 / tot.max(1) as f64))
        })
        .collect();
    let mut ancestor_cell = BTreeMap::new();
    for e in archive.replay.values().chain(archive.behavioral.values()) {
        if !sealed_hashes.contains(e.h.as_str()) {
            ancestor_cell.insert(e.h.clone(), e.cell);
        }
    }

    CulturalSignals {
        op_death_rate,
        ancestor_death_rate,
        ancestor_cell,
        lessons,
    }
}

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
    /// Pre-execution historical death rate from cultural inheritance (`Plan 037` L0-04 / L1-01).
    #[serde(default)]
    pub prior_death_rate: f64,
    /// Optional repository hash for repo-grouped out-of-fold CV (`Plan 037` L1-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo_hash: Option<String>,
}

impl FeatureRow {
    /// Fixed-length numeric feature vector consumed by pure-Rust surrogates (`D14-02`, `L0-04`).
    /// Uses only pre-execution signals so train and serve (`genome_features_with_context`) match column-for-column.
    pub fn to_vec(&self) -> [f64; FEATURE_DIM] {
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
            sanitize_unit(self.risk_hint),
            sanitize_unit(self.prior_death_rate),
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
                    .map(op_tag)
                    .unwrap_or("genesis")
                    .to_string();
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
            prior_death_rate: 0.0,
            source_repo_hash: None,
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

/// FNV-1a hasher for short group/operator keys in CV interning.
#[derive(Default)]
struct FnvHasher(u64);

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }
}

type FnvMap<'a> = HashMap<&'a str, u32, BuildHasherDefault<FnvHasher>>;

/// Interns string keys and maps each to its lexicographical rank (identical to `BTreeSet<String>` order).
fn intern_ranked<'a>(keys: impl Iterator<Item = &'a str>, n: usize) -> (Vec<u32>, usize) {
    let mut map: FnvMap<'a> = FnvMap::default();
    let mut names: Vec<&'a str> = Vec::new();
    let mut ids = Vec::with_capacity(n);
    for k in keys {
        let next = names.len() as u32;
        let id = *map.entry(k).or_insert_with(|| {
            names.push(k);
            next
        });
        ids.push(id);
    }
    let mut order: Vec<u32> = (0..names.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| names[a as usize].cmp(names[b as usize]));
    let mut rank = vec![0u32; names.len()];
    for (r, &id) in order.iter().enumerate() {
        rank[id as usize] = r as u32;
    }
    for id in &mut ids {
        *id = rank[*id as usize];
    }
    (ids, names.len())
}

#[inline(always)]
fn row_y_score(r: &FeatureRow) -> f64 {
    if r.el {
        0.6 * r.a + 0.25 * r.cov + 0.15 * r.w
    } else {
        0.0
    }
}

struct PreparedRows {
    xs: Vec<[f64; FEATURE_DIM]>,
    ys: Vec<f64>,
    el: Vec<bool>,
    tok: Vec<u64>,
}

impl PreparedRows {
    fn new(rows: &[FeatureRow]) -> Self {
        let n = rows.len();
        let mut xs = Vec::with_capacity(n);
        let mut ys = Vec::with_capacity(n);
        let mut el = Vec::with_capacity(n);
        let mut tok = Vec::with_capacity(n);
        for r in rows {
            xs.push(r.to_vec());
            ys.push(row_y_score(r));
            el.push(r.el);
            tok.push(r.tok);
        }
        Self { xs, ys, el, tok }
    }
}

/// Lightweight CPU surrogate contract (`Plan 014` D14-02, Senate T14 amendment, `Plan 037` L0-04).
pub trait Surrogate {
    fn name(&self) -> &'static str;
    fn fit(&mut self, rows: &[FeatureRow]);
    fn predict(&self, features: &[f64; FEATURE_DIM]) -> Prediction;

    /// Internal fast path used by `group_kfold_cv*` to avoid cloning `FeatureRow` per fold.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    fn fit_masked(
        &mut self,
        rows: &[FeatureRow],
        xs: &[[f64; FEATURE_DIM]],
        _ys: &[f64],
        _el: &[bool],
        _tok: &[u64],
        fold_of: &[u32],
        skip_fold: u32,
        override_prior: bool,
    ) {
        let mut train = Vec::with_capacity(rows.len());
        for ((r, x), &fl) in rows.iter().zip(xs).zip(fold_of) {
            if fl != skip_fold {
                let mut cloned = r.clone();
                if override_prior {
                    cloned.prior_death_rate = x[7];
                }
                train.push(cloned);
            }
        }
        self.fit(&train);
    }
}

/// Contextual Bandit (diagonal LinUCB) surrogate in pure Rust (`D14-02`, `L0-04`).
/// Stateless in-memory refit from Dev history — zero persisted weights in `store.rs`.
#[derive(Debug, Clone)]
pub struct ContextualBandit {
    alpha: f64,
    weights_score: [f64; FEATURE_DIM],
    weights_el: [f64; FEATURE_DIM],
    diag_prec: [f64; FEATURE_DIM],
    mean_tok: f64,
}

impl ContextualBandit {
    pub fn new(alpha: f64) -> Self {
        let mut weights_score = [0.0; FEATURE_DIM];
        let mut weights_el = [0.0; FEATURE_DIM];
        weights_score[0] = 0.5;
        weights_el[0] = 0.5;
        Self {
            alpha: alpha.max(0.05),
            weights_score,
            weights_el,
            diag_prec: [1.0; FEATURE_DIM],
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
        let mut a_diag = [1.0f64; FEATURE_DIM];
        let mut b_score = [0.0f64; FEATURE_DIM];
        let mut b_el = [0.0f64; FEATURE_DIM];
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
            for i in 0..FEATURE_DIM {
                a_diag[i] += x[i] * x[i];
                b_score[i] += x[i] * y_score;
                b_el[i] += x[i] * y_el;
            }
        }
        for i in 0..FEATURE_DIM {
            self.diag_prec[i] = 1.0 / a_diag[i];
            self.weights_score[i] = b_score[i] / a_diag[i];
            self.weights_el[i] = b_el[i] / a_diag[i];
        }
        self.mean_tok = tok_sum / rows.len() as f64;
    }

    fn fit_masked(
        &mut self,
        _rows: &[FeatureRow],
        xs: &[[f64; FEATURE_DIM]],
        ys: &[f64],
        el: &[bool],
        tok: &[u64],
        fold_of: &[u32],
        skip_fold: u32,
        _override_prior: bool,
    ) {
        if xs.is_empty() {
            return;
        }
        let mut a_diag = [1.0f64; FEATURE_DIM];
        let mut b_score = [0.0f64; FEATURE_DIM];
        let mut b_el = [0.0f64; FEATURE_DIM];
        let mut tok_sum = 0.0f64;
        let mut n = 0usize;
        for ((((&x, &y_s), &is_el), &t), &fl) in xs
            .iter()
            .zip(ys)
            .zip(el)
            .zip(tok)
            .zip(fold_of)
        {
            if fl == skip_fold {
                continue;
            }
            n += 1;
            let y_el = if is_el { 1.0 } else { 0.0 };
            tok_sum += t as f64;
            for i in 0..FEATURE_DIM {
                a_diag[i] += x[i] * x[i];
                b_score[i] += x[i] * y_s;
                b_el[i] += x[i] * y_el;
            }
        }
        if n == 0 {
            return;
        }
        for i in 0..FEATURE_DIM {
            self.diag_prec[i] = 1.0 / a_diag[i];
            self.weights_score[i] = b_score[i] / a_diag[i];
            self.weights_el[i] = b_el[i] / a_diag[i];
        }
        self.mean_tok = tok_sum / n as f64;
    }

    fn predict(&self, x: &[f64; FEATURE_DIM]) -> Prediction {
        let mut raw_score = 0.0;
        let mut raw_el = 0.0;
        let mut var = 0.0;
        for i in 0..FEATURE_DIM {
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

const STUMP_THR: [f64; 3] = [0.25, 0.5, 0.75];
const STUMP_NC: usize = (FEATURE_DIM - 1) * 3;

impl LinearStumpBaseline {
    fn fit_soa<const MASKED: bool>(
        &mut self,
        xs: &[[f64; FEATURE_DIM]],
        ys: &[f64],
        el: &[bool],
        tok: &[u64],
        fold_of: &[u32],
        skip_fold: u32,
    ) {
        if xs.is_empty() {
            return;
        }
        let mut tok_sum = -0.0f64;
        let mut lo_s = [0.0f64; STUMP_NC];
        let mut lo_e = [0.0f64; STUMP_NC];
        let mut hi_s = [0.0f64; STUMP_NC];
        let mut hi_e = [0.0f64; STUMP_NC];
        let mut lo_n = [0u32; STUMP_NC];
        let mut n = 0usize;
        if MASKED {
            for ((((&x, &y_s), &is_el), &t), &fl) in
                xs.iter().zip(ys).zip(el).zip(tok).zip(fold_of)
            {
                if fl == skip_fold {
                    continue;
                }
                n += 1;
                tok_sum += t as f64;
                let y_e = if is_el { 1.0 } else { 0.0 };
                for f in 0..FEATURE_DIM - 1 {
                    let v = x[f + 1];
                    for (ti, &thr) in STUMP_THR.iter().enumerate() {
                        let c = f * 3 + ti;
                        let lo = v < thr;
                        lo_s[c] += if lo { y_s } else { 0.0 };
                        lo_e[c] += if lo { y_e } else { 0.0 };
                        hi_s[c] += if lo { 0.0 } else { y_s };
                        hi_e[c] += if lo { 0.0 } else { y_e };
                        lo_n[c] += u32::from(lo);
                    }
                }
            }
        } else {
            n = xs.len();
            for (((&x, &y_s), &is_el), &t) in xs.iter().zip(ys).zip(el).zip(tok) {
                tok_sum += t as f64;
                let y_e = if is_el { 1.0 } else { 0.0 };
                for f in 0..FEATURE_DIM - 1 {
                    let v = x[f + 1];
                    for (ti, &thr) in STUMP_THR.iter().enumerate() {
                        let c = f * 3 + ti;
                        let lo = v < thr;
                        lo_s[c] += if lo { y_s } else { 0.0 };
                        lo_e[c] += if lo { y_e } else { 0.0 };
                        hi_s[c] += if lo { 0.0 } else { y_s };
                        hi_e[c] += if lo { 0.0 } else { y_e };
                        lo_n[c] += u32::from(lo);
                    }
                }
            }
        }
        if n == 0 {
            return;
        }
        self.mean_tok = tok_sum / n as f64;
        let mut lo_ms = [0.5f64; STUMP_NC];
        let mut hi_ms = [0.5f64; STUMP_NC];
        let mut lo_me = [0.5f64; STUMP_NC];
        let mut hi_me = [0.5f64; STUMP_NC];
        for c in 0..STUMP_NC {
            let ln = f64::from(lo_n[c]);
            let hn = (n - lo_n[c] as usize) as f64;
            if ln > 0.0 {
                lo_ms[c] = lo_s[c] / ln;
                lo_me[c] = lo_e[c] / ln;
            }
            if hn > 0.0 {
                hi_ms[c] = hi_s[c] / hn;
                hi_me[c] = hi_e[c] / hn;
            }
        }
        let mut loss = [0.0f64; STUMP_NC];
        if MASKED {
            for ((&x, &y_s), &fl) in xs.iter().zip(ys).zip(fold_of) {
                if fl == skip_fold {
                    continue;
                }
                for f in 0..FEATURE_DIM - 1 {
                    let v = x[f + 1];
                    for (ti, &thr) in STUMP_THR.iter().enumerate() {
                        let c = f * 3 + ti;
                        let pred = if v < thr { lo_ms[c] } else { hi_ms[c] };
                        let d = y_s - pred;
                        loss[c] += d * d;
                    }
                }
            }
        } else {
            for (&x, &y_s) in xs.iter().zip(ys) {
                for f in 0..FEATURE_DIM - 1 {
                    let v = x[f + 1];
                    for (ti, &thr) in STUMP_THR.iter().enumerate() {
                        let c = f * 3 + ti;
                        let pred = if v < thr { lo_ms[c] } else { hi_ms[c] };
                        let d = y_s - pred;
                        loss[c] += d * d;
                    }
                }
            }
        }
        let mut best_loss = f64::INFINITY;
        for c in 0..STUMP_NC {
            if loss[c] < best_loss {
                best_loss = loss[c];
                self.feature_idx = c / 3 + 1;
                self.threshold = STUMP_THR[c % 3];
                self.lo_score = lo_ms[c];
                self.hi_score = hi_ms[c];
                self.lo_el = lo_me[c];
                self.hi_el = hi_me[c];
            }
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
        let p = PreparedRows::new(rows);
        self.fit_soa::<false>(&p.xs, &p.ys, &p.el, &p.tok, &[], u32::MAX);
    }

    fn fit_masked(
        &mut self,
        _rows: &[FeatureRow],
        xs: &[[f64; FEATURE_DIM]],
        ys: &[f64],
        el: &[bool],
        tok: &[u64],
        fold_of: &[u32],
        skip_fold: u32,
        _override_prior: bool,
    ) {
        self.fit_soa::<true>(xs, ys, el, tok, fold_of, skip_fold);
    }

    fn predict(&self, x: &[f64; FEATURE_DIM]) -> Prediction {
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

#[derive(Clone, Copy, PartialEq)]
enum CvPrior {
    Row,
    Zero,
    Cultural,
}

fn cv_core<S: Surrogate + Default>(
    rows: &[FeatureRow],
    groups: &[u32],
    n_groups: usize,
    k_folds: usize,
    prior: CvPrior,
    at: &str,
    count_field: &str,
) -> Res<CvMetrics> {
    let folds = k_folds.clamp(2, n_groups.max(2));
    if n_groups < 2 {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": at, count_field: n_groups }),
        ));
    }
    let mut p = PreparedRows::new(rows);
    if prior == CvPrior::Zero {
        for x in &mut p.xs {
            x[7] = 0.0;
        }
    }
    let (ops, n_ops) = if prior == CvPrior::Cultural {
        intern_ranked(rows.iter().map(|r| r.operator.as_str()), rows.len())
    } else {
        (Vec::new(), 0)
    };
    let dead: Vec<bool> = if prior == CvPrior::Cultural {
        rows.iter()
            .map(|r| !r.el || r.guard_reject_count > 0)
            .collect()
    } else {
        Vec::new()
    };
    let fold_of: Vec<u32> = groups.iter().map(|&g| g % folds as u32).collect();
    let mut fold_counts = vec![0usize; folds];
    for &f in &fold_of {
        fold_counts[f as usize] += 1;
    }
    let mut rate = vec![0.0f64; n_ops];
    let mut tot = vec![0u32; n_ops];
    let mut dd = vec![0u32; n_ops];
    let mut sq_err = 0.0;
    let mut el_ok = 0usize;
    let mut tok_err = 0.0;
    let mut count = 0usize;
    let override_prior = prior != CvPrior::Row;
    for fold in 0..folds as u32 {
        let test_n = fold_counts[fold as usize];
        let train_n = rows.len() - test_n;
        if train_n == 0 || test_n == 0 {
            continue;
        }
        if prior == CvPrior::Cultural {
            tot.fill(0);
            dd.fill(0);
            for ((&fl, &o), &d) in fold_of.iter().zip(&ops).zip(&dead) {
                if fl != fold {
                    let o = o as usize;
                    tot[o] += 1;
                    dd[o] += u32::from(d);
                }
            }
            for o in 0..n_ops {
                rate[o] = if tot[o] == 0 {
                    0.0
                } else {
                    sanitize_unit(f64::from(dd[o]) / f64::from(tot[o]))
                };
            }
            for (x, &o) in p.xs.iter_mut().zip(&ops) {
                x[7] = rate[o as usize];
            }
        }
        let mut model = S::default();
        model.fit_masked(
            rows,
            &p.xs,
            &p.ys,
            &p.el,
            &p.tok,
            &fold_of,
            fold,
            override_prior,
        );
        for ((((&x, &y_s), &is_el), &t), &fl) in p
            .xs
            .iter()
            .zip(&p.ys)
            .zip(&p.el)
            .zip(&p.tok)
            .zip(&fold_of)
        {
            if fl != fold {
                continue;
            }
            let pred = model.predict(&x);
            let d = y_s - pred.score;
            sq_err += d * d;
            if (pred.p_el >= 0.5) == is_el {
                el_ok += 1;
            }
            tok_err += (t as f64 - pred.est_tok).abs();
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

/// Group k-fold cross-validation grouped by `case_id` to prevent case leakage (`D14-02`).
pub fn group_kfold_cv<S: Surrogate + Default>(rows: &[FeatureRow], k_folds: usize) -> Res<CvMetrics> {
    let (groups, n_groups) = intern_ranked(rows.iter().map(|r| r.case_id.as_str()), rows.len());
    cv_core::<S>(
        rows,
        &groups,
        n_groups,
        k_folds,
        CvPrior::Row,
        "group_kfold_cv",
        "distinct_cases",
    )
}

/// Group k-fold cross-validation grouped by `source_repo_hash` (fallback `case_id`) with
/// strictly out-of-fold calculation of `prior_death_rate` (`Plan 037` L1-02 + Senate R2 #2).
/// When `use_cultural` is true, operator death rates are computed exclusively inside each fold's
/// training split and projected onto both train and validation rows, preventing label leakage.
pub fn group_kfold_cv_cultural<S: Surrogate + Default>(
    rows: &[FeatureRow],
    k_folds: usize,
    use_cultural: bool,
) -> Res<CvMetrics> {
    fn group_key(r: &FeatureRow) -> &str {
        r.source_repo_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(r.case_id.as_str())
    }
    let (groups, n_groups) = intern_ranked(rows.iter().map(group_key), rows.len());
    let prior = if use_cultural {
        CvPrior::Cultural
    } else {
        CvPrior::Zero
    };
    cv_core::<S>(
        rows,
        &groups,
        n_groups,
        k_folds,
        prior,
        "group_kfold_cv_cultural",
        "distinct_groups",
    )
}

/// Scores candidate `AgentGenome` proposals with a fitted `Surrogate` while strictly enforcing
/// `require_plan14_gate(runs)` (`E_CONSIST` on replay-only histories) and `epsilon` exploration (`D14-03`, `L0-04`).
pub fn propose_guided<S: Surrogate>(
    runs: &[Run],
    surrogate: &S,
    candidates: Vec<(AgentGenome, [f64; FEATURE_DIM])>,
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

/// Helper to build a pre-execution feature vector for an `AgentGenome` candidate (`L0-04`).
/// Matches `FeatureRow::to_vec()` column-for-column with zero train/serve skew.
pub fn genome_features_with_context(
    genome: &AgentGenome,
    generation: u32,
    operator: &str,
    parent_count: usize,
    risk_hint: f64,
    prior_death_rate: f64,
) -> [f64; FEATURE_DIM] {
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
        "genesis" => 1.0,
        _ => 0.0,
    };
    [
        1.0,
        (generation as f64 / 10.0).min(1.0),
        op_code,
        (parent_count as f64 / 2.0).min(1.0),
        sanitize_unit(diversity),
        (defaults as f64 / 12.0).min(1.0),
        sanitize_unit(risk_hint),
        sanitize_unit(prior_death_rate),
    ]
}

/// Convenience wrapper for `genome_features_with_context` with default pre-execution context (`parent_count=1`, `risk_hint=0.2`, `prior_death_rate=0.0`).
pub fn genome_features(genome: &AgentGenome, generation: u32, operator: &str) -> [f64; FEATURE_DIM] {
    genome_features_with_context(genome, generation, operator, 1, 0.2, 0.0)
}

/// Summarizes a fitness vector for trajectory export and diagnostics.
pub fn scalar_fitness(f: &Fitness) -> f64 {
    if !f.el {
        return 0.0;
    }
    0.55 * f.a + 0.20 * f.cov + 0.15 * f.w + 0.10 * f.ef
}
