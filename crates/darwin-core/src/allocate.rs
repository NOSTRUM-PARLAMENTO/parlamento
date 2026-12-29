//! Active execution allocation and statistical power sizing (`Plan 047` DN-02).
//!
//! Uses posteriors from [`crate::hierarchy::HierarchicalFit`] and reuses
//! [`crate::mutate::Rng`] (SplitMix64) with a single Marsaglia-Tsang Gamma/Beta sampler.
//! Designed for the two-phase protocol in `campaign::auto` (`reps > 1`):
//! 1. Base `rep = 1` coverage over all Dev cases for `{parent} ∪ kids`.
//! 2. Joint active round choosing `(genome, case, next_rep)` via Top-Two Thompson
//!    sampling on genomes paired with information-weighted non-saturated case selection.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::json;

use crate::hierarchy::{sigmoid, HierarchicalFit};
use crate::mutate::Rng;
use crate::{Code, Fault, Res};

/// Next `(genome, case, rep)` selected by [`next_pair`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AllocationChoice {
    pub h: String,
    pub case: String,
    pub next_rep: u32,
    pub score: f64,
}

#[inline]
fn uniform_open(rng: &mut Rng) -> f64 {
    // Strictly in (0, 1) to keep ln() finite.
    let u = ((rng.step() >> 11) as f64 + 0.5) / ((1u64 << 53) as f64);
    u.clamp(1e-12, 1.0 - 1e-12)
}

/// Standard normal draw via Box-Muller using [`Rng`].
pub fn sample_normal(rng: &mut Rng) -> f64 {
    let u1 = uniform_open(rng);
    let u2 = uniform_open(rng);
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// Single Marsaglia-Tsang Gamma(shape, 1) sampler reusing [`Rng`].
pub fn sample_gamma(shape: f64, rng: &mut Rng) -> f64 {
    if !shape.is_finite() || shape <= 0.0 {
        return 0.0;
    }
    if shape < 1.0 {
        let g = sample_gamma(shape + 1.0, rng);
        return g * uniform_open(rng).powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = sample_normal(rng);
        let v = 1.0 + c * x;
        if v <= 0.0 {
            continue;
        }
        let v3 = v * v * v;
        let u = uniform_open(rng);
        if u < 1.0 - 0.0331 * (x * x) * (x * x) {
            return d * v3;
        }
        if u.ln() < 0.5 * x * x + d * (1.0 - v3 + v3.ln()) {
            return d * v3;
        }
    }
}

/// Single Beta(alpha, beta) sampler built on [`sample_gamma`].
pub fn sample_beta(alpha: f64, beta: f64, rng: &mut Rng) -> f64 {
    let x = sample_gamma(alpha.max(1e-3), rng);
    let y = sample_gamma(beta.max(1e-3), rng);
    let sum = x + y;
    if sum <= 0.0 || !sum.is_finite() {
        0.5
    } else {
        (x / sum).clamp(0.0, 1.0)
    }
}

/// Rational approximation of the inverse standard normal CDF (Acklam's algorithm).
fn normal_inv_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969_683_028_665_376e1,
        2.209_460_984_245_205e2,
        -2.759_285_104_469_687e2,
        1.383_577_518_672_690e2,
        -3.066_479_806_614_716e1,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e1,
        1.615_858_368_580_409e2,
        -1.556_989_798_598_866e2,
        6.680_131_188_771_972e1,
        -1.328_068_155_288_572e1,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -3.223_964_580_411_365e-1,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        3.224_671_290_700_398e-1,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];
    let p_low = 0.02425;
    let p_high = 1.0 - p_low;
    if p < p_low {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= p_high {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

/// Estimates the per-arm sample size (repetitions) needed to detect an effect `delta_p`
/// above baseline `p0` at two-sided significance `alpha` and statistical `power`.
pub fn required_reps(delta_p: f64, p0: f64, alpha: f64, power: f64) -> Res<u32> {
    if !delta_p.is_finite()
        || !p0.is_finite()
        || !alpha.is_finite()
        || !power.is_finite()
        || delta_p <= 0.0
        || delta_p >= 1.0
        || p0 <= 0.0
        || p0 >= 1.0
        || p0 + delta_p >= 1.0
        || alpha <= 0.0
        || alpha >= 1.0
        || power <= 0.0
        || power >= 1.0
    {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "required_reps", "delta_p": delta_p, "p0": p0, "alpha": alpha, "power": power }),
        ));
    }
    let p1 = p0 + delta_p;
    let p_bar = 0.5 * (p0 + p1);
    let z_alpha = normal_inv_cdf(1.0 - 0.5 * alpha);
    let z_beta = normal_inv_cdf(power);
    let num = z_alpha * (2.0 * p_bar * (1.0 - p_bar)).sqrt()
        + z_beta * (p0 * (1.0 - p0) + p1 * (1.0 - p1)).sqrt();
    let n = (num * num / (delta_p * delta_p)).ceil();
    Ok((n as u64).clamp(1, u32::MAX as u64) as u32)
}

/// Selects the next `(genome, case, next_rep)` in the joint active round (`reps > 1`)
/// using Top-Two Thompson sampling over `pool` and information-weighted non-saturated
/// case selection over `cases`. Returns `None` when every eligible pair reached `max_reps`.
pub fn next_pair(
    fit: &HierarchicalFit,
    pool: &[String],
    cases: &[String],
    counts: &BTreeMap<(String, String), u32>,
    max_reps: u32,
    rng: &mut Rng,
) -> Option<AllocationChoice> {
    if pool.is_empty() || cases.is_empty() || max_reps == 0 {
        return None;
    }

    // Eligible genomes (at least one case with count < max_reps).
    let eligible: Vec<&String> = pool
        .iter()
        .filter(|h| {
            cases
                .iter()
                .any(|c| counts.get(&((*h).clone(), c.clone())).copied().unwrap_or(0) < max_reps)
        })
        .collect();
    if eligible.is_empty() {
        return None;
    }

    let g_index: BTreeMap<&str, usize> = fit
        .genome_ids
        .iter()
        .enumerate()
        .map(|(i, h)| (h.as_str(), i))
        .collect();
    let c_index: BTreeMap<&str, usize> = fit
        .case_ids
        .iter()
        .enumerate()
        .map(|(i, c)| (c.as_str(), i))
        .collect();
    let case_sat: BTreeMap<&str, bool> = fit
        .report
        .cases
        .iter()
        .map(|c| (c.case.as_str(), c.saturated))
        .collect();

    // Per-genome raw (ok, n) fallback counts on non-saturated cases for early rounds when tau_g == 0.
    let mut g_ok_n: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    for (&(gi, ci), &(ok, n)) in &fit.cell_counts {
        let c_id = fit.case_ids[ci].as_str();
        if case_sat.get(c_id).copied().unwrap_or(false) {
            continue;
        }
        let e = g_ok_n.entry(fit.genome_ids[gi].as_str()).or_insert((0.0, 0.0));
        e.0 += ok as f64;
        e.1 += n as f64;
    }

    let nc = fit.case_ids.len();
    let sample_genome_score = |h: &str, rng: &mut Rng| -> f64 {
        if fit.tau_g > 0.0 {
            if let Some(&gi) = g_index.get(h) {
                let ig = 1 + nc + gi;
                let sd = fit.cov[ig * fit.dim + ig].max(1e-6).sqrt();
                return sigmoid(fit.mu + fit.delta[gi] + sd * sample_normal(rng));
            }
        }
        // When tau_g == 0 (early/underpowered), fall back to Beta posterior on non-saturated cases.
        let (ok, n) = g_ok_n.get(h).copied().unwrap_or((0.0, 0.0));
        sample_beta(1.0 + ok, 1.0 + (n - ok).max(0.0), rng)
    };

    // Top-Two Thompson Sampling over eligible genomes.
    let chosen_h: &String = if eligible.len() == 1 {
        eligible[0]
    } else {
        let mut draw1: Vec<(usize, f64)> = eligible
            .iter()
            .enumerate()
            .map(|(i, h)| (i, sample_genome_score(h, rng)))
            .collect();
        draw1.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let leader = draw1[0].0;
        let mut challenger = draw1[1].0;
        for _ in 0..8 {
            let best2 = eligible
                .iter()
                .enumerate()
                .map(|(i, h)| (i, sample_genome_score(h, rng)))
                .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(i, _)| i)
                .unwrap_or(leader);
            if best2 != leader {
                challenger = best2;
                break;
            }
        }
        // Allocate to whichever of (leader, challenger) has fewer total runs so far.
        let total_for = |h: &str| -> u32 {
            cases
                .iter()
                .map(|c| counts.get(&(h.to_string(), c.clone())).copied().unwrap_or(0))
                .sum()
        };
        if total_for(eligible[leader]) <= total_for(eligible[challenger]) {
            eligible[leader]
        } else {
            eligible[challenger]
        }
    };

    // Pick the most informative non-saturated case for `chosen_h`.
    let mut best_choice: Option<AllocationChoice> = None;
    for case in cases {
        let cur = counts
            .get(&(chosen_h.clone(), case.clone()))
            .copied()
            .unwrap_or(0);
        if cur >= max_reps {
            continue;
        }
        let p_c = c_index
            .get(case.as_str())
            .map(|&ci| sigmoid(fit.mu + fit.alpha[ci]))
            .unwrap_or(0.5);
        // Bernoulli variance p*(1-p) peaks at 0.25 for p=0.5 and vanishes near 0 or 1.
        let info = (p_c * (1.0 - p_c)).max(1e-4);
        let sat_penalty = if case_sat.get(case.as_str()).copied().unwrap_or(false) {
            0.05
        } else {
            1.0
        };
        let jitter = 0.95 + 0.10 * sample_beta(2.0, 2.0, rng);
        let score = (info * sat_penalty * jitter) / (1.0 + cur as f64);

        let better = match &best_choice {
            None => true,
            Some(prev) => {
                score > prev.score
                    || ((score - prev.score).abs() <= 1e-12 && case.as_str() < prev.case.as_str())
            }
        };
        if better {
            best_choice = Some(AllocationChoice {
                h: chosen_h.clone(),
                case: case.clone(),
                next_rep: cur + 1,
                score,
            });
        }
    }

    best_choice
}

/// Deterministic job list for `round_robin` evaluation (used to verify bit-identical default order).
pub fn round_robin_jobs(cases: &[String], reps: u32) -> Vec<(String, u32)> {
    cases
        .iter()
        .flat_map(|c| (1..=reps).map(move |rep| (c.clone(), rep)))
        .collect()
}
