//! Copia literal de la puntuación de `fitness.rs` en `main` `dd87b65` (`Plan 038`: `aggregate_by_case`,
//! `sanitize_unit`, `consistency`, `score`, `compare_fitness`, `compare`). Solo cambian las rutas:
//! los tipos (`Run`, `Fitness`, `CaseAggregate`, `Consistency`) se importan del crate para que el
//! diferencial compare salidas del mismo tipo. No optimizar este archivo: es la referencia.
#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::BTreeMap;

use darwin_core::budget::{Mode, MAX_K};
use darwin_core::fitness::{CaseAggregate, Consistency, Fitness, Run, MIN_A};
use darwin_core::{Code, Fault, Res};
use serde_json::json;

fn is_clean(r: &Run) -> bool {
    r.gf == 0 && r.rr == 0 && r.ip == 0 && r.cf == 0
}

/// Aggregates multiple repetitions of the same `(h, m, case)` before scoring or gating (`Plan 038` T2).
pub fn aggregate_by_case(runs: &[Run]) -> Vec<CaseAggregate> {
    let mut groups: BTreeMap<(&str, u8, &str), Vec<&Run>> = BTreeMap::new();
    for run in runs {
        let mode_ord = match run.m {
            Mode::Replay => 0,
            Mode::Behavioral => 1,
        };
        groups
            .entry((run.h.as_str(), mode_ord, run.case.as_str()))
            .or_default()
            .push(run);
    }
    groups
        .into_iter()
        .map(|((h, mode_ord, case), group)| {
            let m = if mode_ord == 0 {
                Mode::Replay
            } else {
                Mode::Behavioral
            };
            let reps = group.len();
            let n = reps as f64;
            let el = group
                .iter()
                .all(|r| is_clean(r) && (r.m != Mode::Replay || r.ok));
            let ok_rate = sanitize_unit(group.iter().filter(|r| r.ok).count() as f64 / n);
            let win_rate = sanitize_unit(group.iter().filter(|r| r.win).count() as f64 / n);
            let cov = sanitize_unit(group.iter().map(|r| sanitize_unit(r.cov)).sum::<f64>() / n);
            let amp = group.iter().map(|r| r.amp as f64).sum::<f64>() / n;
            let tok = group.iter().map(|r| r.tok as f64).sum::<f64>() / n;
            CaseAggregate {
                h: h.to_string(),
                m,
                case: case.to_string(),
                reps,
                el,
                ok_rate,
                win_rate,
                cov,
                amp,
                tok,
                ok: ok_rate >= 0.5,
            }
        })
        .collect()
}

/// Sanitizes a unit-interval metric: non-finite values (`NaN`, `±Inf`) become `0.0`.
pub fn sanitize_unit(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Passes only with `MAX_K` distinct behavioral cases, no guard/rule/Inquisitor/check/replay failure and `a >= MIN_A`.
/// Repetitions of the same case are aggregated fail-closed via [`aggregate_by_case`] (`Plan 038` T2).
pub fn consistency(h: &str, runs: &[Run]) -> Res<Consistency> {
    darwin_core::fitness::same_variant(h, runs)?;
    let aggs = aggregate_by_case(runs);
    let replay_clean = aggs
        .iter()
        .filter(|agg| agg.m == Mode::Replay)
        .all(|agg| agg.el);
    let behavioral: Vec<&CaseAggregate> = aggs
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
    let aggs = aggregate_by_case(runs);
    let mut groups: BTreeMap<&str, Vec<&CaseAggregate>> = BTreeMap::new();
    for agg in &aggs {
        groups.entry(agg.h.as_str()).or_default().push(agg);
    }
    let mut out: Vec<Fitness> = groups
        .into_iter()
        .map(|(h, group)| {
            let el = group.iter().all(|agg| agg.el);
            let behavioral: Vec<&CaseAggregate> = group
                .iter()
                .copied()
                .filter(|agg| agg.m == Mode::Behavioral)
                .collect();
            let has_behavioral = !behavioral.is_empty();
            let quality = if has_behavioral {
                &behavioral
            } else {
                &group
            };
            let n = quality.len() as f64;
            let a = sanitize_unit(quality.iter().map(|agg| agg.ok_rate).sum::<f64>() / n);
            let cov = sanitize_unit(quality.iter().map(|agg| sanitize_unit(agg.cov)).sum::<f64>() / n);
            let w = sanitize_unit(quality.iter().map(|agg| agg.win_rate).sum::<f64>() / n);
            Fitness {
                h: h.to_string(),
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

