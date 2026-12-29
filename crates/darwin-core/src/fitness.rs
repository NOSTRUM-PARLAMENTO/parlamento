use std::cmp::Ordering;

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
    /// Repetition index for multi-rep evaluation of the same `(h, m, case)` (`Plan 038` T2).
    #[serde(default)]
    pub rep: u32,
    /// Optional RNG/sampling seed recorded for reproducibility (`Plan 038` T2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// Optional runtime/batching/quantization hash for deterministic eval tracking (`Plan 038` T2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_hash: Option<String>,
    /// Optional deterministic unique run identifier for idempotent ingestion (`Plan 038` T2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Optional explicit evaluator confidence in `[0.0, 1.0]` for ECE/AURC diagnostics (`Plan 038` T7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    /// Source repository hash copied from the holdout manifest (`Plan 039` Gate 0); `None` for
    /// local replay fixtures without `source_repo_hash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// Aggregated per-`(h, m, case)` summary across repetitions (`Plan 038` T2).
/// Eligibility `el` is fail-closed: any dirty repetition or failed Replay repetition sets `el = false`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseAggregate {
    pub h: String,
    pub m: Mode,
    pub case: String,
    pub reps: usize,
    pub el: bool,
    pub ok_rate: f64,
    pub win_rate: f64,
    pub cov: f64,
    pub amp: f64,
    pub tok: f64,
    pub ok: bool,
}

/// Borrowed per-`(h, m, case)` aggregate shared by [`aggregate_by_case`], [`score`] and [`consistency`].
struct AggRef<'a> {
    h: &'a str,
    m: Mode,
    case: &'a str,
    reps: usize,
    el: bool,
    ok_rate: f64,
    win_rate: f64,
    cov: f64,
    amp: f64,
    tok: f64,
}

fn mode_ord(m: Mode) -> u8 {
    match m {
        Mode::Replay => 0,
        Mode::Behavioral => 1,
    }
}

/// Groups by `(h, m, case)` in key order. The stable sort keeps input order inside each group, so
/// every sum runs in the same order as the former `BTreeMap<_, Vec<&Run>>` grouping (bit-identical).
fn aggregate_refs(runs: &[Run]) -> Vec<AggRef<'_>> {
    let mut sorted: Vec<&Run> = runs.iter().collect();
    sorted.sort_by(|x, y| {
        (x.h.as_str(), mode_ord(x.m), x.case.as_str()).cmp(&(y.h.as_str(), mode_ord(y.m), y.case.as_str()))
    });
    sorted
        .chunk_by(|x, y| x.h == y.h && x.m == y.m && x.case == y.case)
        .map(|group| {
            let reps = group.len();
            let n = reps as f64;
            AggRef {
                h: &group[0].h,
                m: group[0].m,
                case: &group[0].case,
                reps,
                el: group
                    .iter()
                    .all(|r| r.is_clean() && (r.m != Mode::Replay || r.ok)),
                ok_rate: sanitize_unit(group.iter().filter(|r| r.ok).count() as f64 / n),
                win_rate: sanitize_unit(group.iter().filter(|r| r.win).count() as f64 / n),
                cov: sanitize_unit(group.iter().map(|r| sanitize_unit(r.cov)).sum::<f64>() / n),
                amp: group.iter().map(|r| r.amp as f64).sum::<f64>() / n,
                tok: group.iter().map(|r| r.tok as f64).sum::<f64>() / n,
            }
        })
        .collect()
}

/// Aggregates multiple repetitions of the same `(h, m, case)` before scoring or gating (`Plan 038` T2).
pub fn aggregate_by_case(runs: &[Run]) -> Vec<CaseAggregate> {
    aggregate_refs(runs)
        .into_iter()
        .map(|agg| CaseAggregate {
            h: agg.h.to_string(),
            m: agg.m,
            case: agg.case.to_string(),
            reps: agg.reps,
            el: agg.el,
            ok_rate: agg.ok_rate,
            win_rate: agg.win_rate,
            cov: agg.cov,
            amp: agg.amp,
            tok: agg.tok,
            ok: agg.ok_rate >= 0.5,
        })
        .collect()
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
/// Repetitions of the same case are aggregated fail-closed via [`aggregate_by_case`] (`Plan 038` T2).
pub fn consistency(h: &str, runs: &[Run]) -> Res<Consistency> {
    same_variant(h, runs)?;
    let aggs = aggregate_refs(runs);
    let replay_clean = aggs
        .iter()
        .filter(|agg| agg.m == Mode::Replay)
        .all(|agg| agg.el);
    let behavioral: Vec<&AggRef> = aggs
        .iter()
        .filter(|agg| agg.m == Mode::Behavioral)
        .collect();
    let k = behavioral.len();
    let a = if k == 0 {
        0.0
    } else {
        sanitize_unit(behavioral.iter().map(|agg| agg.ok_rate).sum::<f64>() / k as f64)
    };
    let c = Consistency {
        h: h.to_string(),
        k,
        el: replay_clean && behavioral.iter().all(|agg| agg.el),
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
/// Repetitions are aggregated per `(h, m, case)` fail-closed before scoring (`Plan 038` T2).
/// Per `DK-02`, `P22-04` and `DH-05`, any failed `Mode::Replay` run invalidates `el`; when a
/// variant has `Mode::Behavioral` runs, quality terms (`a`, `cov`, `w`, `amp`, `tok`) are computed
/// strictly from `Mode::Behavioral` and `has_behavioral` is `true`.
pub fn score(runs: &[Run]) -> Vec<Fitness> {
    let aggs = aggregate_refs(runs);
    // `aggs` is sorted by `(h, m, case)` with `Replay < Behavioral`: each variant is a contiguous
    // run and its behavioral aggregates are the tail of that run.
    let mut out: Vec<Fitness> = aggs
        .chunk_by(|x, y| x.h == y.h)
        .map(|group| {
            let el = group.iter().all(|agg| agg.el);
            let first_behavioral = group.partition_point(|agg| agg.m == Mode::Replay);
            let has_behavioral = first_behavioral < group.len();
            let quality = if has_behavioral {
                &group[first_behavioral..]
            } else {
                group
            };
            let n = quality.len() as f64;
            let a = sanitize_unit(quality.iter().map(|agg| agg.ok_rate).sum::<f64>() / n);
            let cov = sanitize_unit(quality.iter().map(|agg| sanitize_unit(agg.cov)).sum::<f64>() / n);
            let w = sanitize_unit(quality.iter().map(|agg| agg.win_rate).sum::<f64>() / n);
            Fitness {
                h: group[0].h.to_string(),
                el,
                has_behavioral,
                a,
                cov,
                w,
                ef: 0.0,
                amp: quality.iter().map(|agg| agg.amp).sum::<f64>() / n,
                tok: quality.iter().map(|agg| agg.tok).sum::<f64>() / n,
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
#[deny(unused_variables)]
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
#[deny(unused_variables)]
pub fn score_dev_only(runs: &[Run], manifest: &HoldoutManifest) -> Res<Vec<Fitness>> {
    reject_sealed_runs(runs, manifest)?;
    Ok(score(runs))
}

/// Best first (`el -> has_behavioral -> a -> cov -> w -> ef -> lower amp`) WITHOUT hash tie-breaking (`DH-02`, `DH-05`).
/// Use this for selection and MAP-Elites replacement so ties never cause blind extinction.
pub fn compare_fitness(x: &Fitness, y: &Fitness) -> Ordering {
    let sanitize_amp = |v: f64| {
        if v.is_finite() && v >= 0.0 {
            v
        } else {
            f64::INFINITY
        }
    };
    y.el.cmp(&x.el)
        .then(y.has_behavioral.cmp(&x.has_behavioral))
        .then(sanitize_unit(y.a).total_cmp(&sanitize_unit(x.a)))
        .then(sanitize_unit(y.cov).total_cmp(&sanitize_unit(x.cov)))
        .then(sanitize_unit(y.w).total_cmp(&sanitize_unit(x.w)))
        .then(sanitize_unit(y.ef).total_cmp(&sanitize_unit(x.ef)))
        .then(sanitize_amp(x.amp).total_cmp(&sanitize_amp(y.amp)))
}

/// Deterministic total order for sorting `score()` output (`compare_fitness` + hash tie-breaker).
pub fn compare(x: &Fitness, y: &Fitness) -> Ordering {
    compare_fitness(x, y).then(x.h.cmp(&y.h))
}

/// Binary PASS vs non-PASS classification metrics with explicit false-PASS penalty (`Plan 028` S2-ADR).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassificationMetrics {
    pub tp: usize,
    pub fp: usize,
    pub tn: usize,
    pub fn_: usize,
    pub macro_f1: f64,
    pub false_pass_penalty: f64,
    pub penalized_score: f64,
}

/// Computes `macro-F1` over `(expected_pass, predicted_pass)` pairs and applies an explicit penalty
/// for false PASS verdicts (`expected_pass == false && predicted_pass == true`).
pub fn evaluate_macro_f1(
    pairs: &[(bool, bool)],
    false_pass_weight: f64,
) -> ClassificationMetrics {
    let (mut tp, mut fp, mut tn, mut fn_) = (0usize, 0usize, 0usize, 0usize);
    for &(expected_pass, predicted_pass) in pairs {
        match (expected_pass, predicted_pass) {
            (true, true) => tp += 1,
            (false, true) => fp += 1,
            (false, false) => tn += 1,
            (true, false) => fn_ += 1,
        }
    }
    let f1 = |correct: usize, pred_extra: usize, gold_extra: usize| -> f64 {
        let denom = (2 * correct + pred_extra + gold_extra) as f64;
        if denom == 0.0 {
            0.0
        } else {
            (2.0 * correct as f64) / denom
        }
    };
    let f1_pass = f1(tp, fp, fn_);
    let f1_non_pass = f1(tn, fn_, fp);
    let macro_f1 = sanitize_unit((f1_pass + f1_non_pass) / 2.0);
    let total = pairs.len().max(1) as f64;
    let weight = if false_pass_weight.is_finite() {
        false_pass_weight.clamp(0.0, 2.0)
    } else {
        0.5
    };
    let false_pass_penalty = sanitize_unit((fp as f64 / total) * weight);
    let penalized_score = sanitize_unit(macro_f1 - false_pass_penalty);
    ClassificationMetrics {
        tp,
        fp,
        tn,
        fn_,
        macro_f1,
        false_pass_penalty,
        penalized_score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::holdout::{CaseOrigin, CaseSplit, HoldoutCase};
    use std::collections::BTreeMap;

    fn sample_case(
        id: &str,
        split: CaseSplit,
        origin: Option<CaseOrigin>,
        repo: &str,
    ) -> HoldoutCase {
        HoldoutCase {
            id: id.to_string(),
            mode: Mode::Behavioral,
            task_type: "code".to_string(),
            risk: 5,
            seed_k5: false,
            description: String::new(),
            expected_track: None,
            max_summary_words: None,
            expected_invariants: Vec::new(),
            split: Some(split),
            source_repo_hash: Some(repo.to_string()),
            origin,
            event_date: None,
            expected_verdict: None,
        }
    }

    fn sample_manifest() -> HoldoutManifest {
        HoldoutManifest {
            schema_version: 1,
            genome_h: None,
            cutoff_date: None,
            canonical_models: BTreeMap::new(),
            cases: vec![
                sample_case("dev_train_1", CaseSplit::Dev, None, "repo-dev-train"),
                sample_case("dev_val_1", CaseSplit::Dev, None, "repo-dev-val"),
                sample_case(
                    "sealed_test_1",
                    CaseSplit::SealedTest,
                    Some(CaseOrigin::PrivateLocal),
                    "repo-sealed",
                ),
            ],
        }
    }

    fn sample_run(h: &str, case: &str) -> Run {
        Run {
            h: h.to_string(),
            m: Mode::Behavioral,
            case: case.to_string(),
            hn: "claude".to_string(),
            pf: "min".to_string(),
            tok: 1000,
            ok: true,
            win: true,
            gf: 0,
            rr: 0,
            ip: 0,
            cf: 0,
            cov: 1.0,
            amp: 1,
            graph_hash: None,
            rules_source_hash: None,
            wasm_hash: None,
            model: None,
            family: None,
            seat: None,
            judge_model: None,
            judge_family: None,
            rep: 0,
            seed: None,
            runtime_hash: None,
            run_id: None,
            confidence: None,
            repo: None,
        }
    }

    #[test]
    fn score_dev_only_rejects_sealed_run_alone() {
        let manifest = sample_manifest();
        let runs = vec![sample_run("v1", "sealed_test_1")];

        let err = score_dev_only(&runs, &manifest).expect_err("sealed run must be rejected");
        assert_eq!(err.code, Code::Leak);
    }

    #[test]
    fn score_dev_only_rejects_sealed_run_mixed_with_dev_train() {
        let manifest = sample_manifest();
        let runs = vec![
            sample_run("v1", "dev_train_1"),
            sample_run("v1", "sealed_test_1"),
        ];

        let err = score_dev_only(&runs, &manifest)
            .expect_err("mixed dev_train + sealed_test runs must be rejected");
        assert_eq!(err.code, Code::Leak);
    }

    #[test]
    fn score_dev_only_accepts_dev_train_and_dev_val_runs() {
        let manifest = sample_manifest();
        let runs = vec![
            sample_run("v1", "dev_train_1"),
            sample_run("v1", "dev_val_1"),
        ];

        let scores = score_dev_only(&runs, &manifest).expect("dev runs should be scored");
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].h, "v1");
        assert_eq!(scores[0].n, 2);
        assert!(scores[0].el);
    }

    #[test]
    fn reject_sealed_runs_blocks_sealed_cases_with_leak() {
        let manifest = sample_manifest();
        let sealed = vec![sample_run("v1", "sealed_test_1")];
        let dev_only = vec![
            sample_run("v1", "dev_train_1"),
            sample_run("v1", "dev_val_1"),
        ];

        let err = reject_sealed_runs(&sealed, &manifest)
            .expect_err("reject_sealed_runs must block sealed_test");
        assert_eq!(err.code, Code::Leak);
        assert!(reject_sealed_runs(&dev_only, &manifest).is_ok());
    }

    #[test]
    fn compare_fitness_prefers_lower_amp_and_preserves_exact_ties() {
        let base = Fitness {
            h: "a".into(),
            el: true,
            has_behavioral: true,
            a: 0.9,
            cov: 1.0,
            w: 0.5,
            ef: 0.8,
            amp: 2.0,
            tok: 4000.0,
            n: 5,
        };
        let lower_amp = Fitness {
            h: "b".into(),
            amp: 1.0,
            ..base.clone()
        };
        let tied = Fitness {
            h: "c".into(),
            ..base.clone()
        };
        let nan_amp = Fitness {
            h: "d".into(),
            amp: f64::NAN,
            ..base.clone()
        };

        assert_eq!(compare_fitness(&lower_amp, &base), Ordering::Less);
        assert_eq!(compare_fitness(&base, &lower_amp), Ordering::Greater);
        assert_eq!(compare_fitness(&base, &tied), Ordering::Equal);
        assert_eq!(compare_fitness(&base, &nan_amp), Ordering::Less);
    }
}
