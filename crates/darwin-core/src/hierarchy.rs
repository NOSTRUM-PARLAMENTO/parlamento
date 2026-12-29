//! Hierarchical empirical-Bayes logistic-normal pooling (`Plan 047` DN-01).
//!
//! Separates dominant case difficulty (`alpha_c`) from genome effect (`delta_g`) in
//! `logit(p_gc) = mu + alpha_c + delta_g`, with bounded `tau_c` against 100% saturated
//! cases, exact analytical handling when `tau_g == 0`, and zero external ML crates.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::json;

use crate::fitness::Run;
use crate::store::dev_behavioral_runs;
use crate::{Code, Fault, Res};

pub const TAU_C_MIN: f64 = 1e-3;
pub const TAU_C_MAX: f64 = 6.0;
pub const TAU_G_MAX: f64 = 4.0;
const TAU_G_SNAP: f64 = 1e-3;
const SIGMA_MU: f64 = 4.0;
const NEWTON_MAX_ITERS: usize = 40;
const EM_MAX_ITERS: usize = 20;
const Z_95: f64 = 1.959_963_984_540_054;

#[inline]
pub(crate) fn sigmoid(x: f64) -> f64 {
    if x >= 0.0 {
        let e = (-x).exp();
        1.0 / (1.0 + e)
    } else {
        let e = x.exp();
        e / (1.0 + e)
    }
}

/// Standard normal CDF via Abramowitz & Stegun 7.1.26 (`|err| < 1.5e-7`).
#[inline]
pub(crate) fn normal_cdf(x: f64) -> f64 {
    if !x.is_finite() {
        return if x.is_sign_positive() { 1.0 } else { 0.0 };
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let z = x.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let erf = sign * (1.0 - poly * (-z * z).exp());
    (0.5 * (1.0 + erf)).clamp(0.0, 1.0)
}

/// Probit approximation of `E[sigmoid(Normal(mean, var))]` in `[0, 1]`.
#[inline]
pub(crate) fn logistic_normal_mean(mean: f64, var: f64) -> f64 {
    let scale = (1.0 + (std::f64::consts::PI / 8.0) * var.max(0.0)).sqrt();
    sigmoid(mean / scale)
}

#[derive(Debug, Clone, Serialize)]
pub struct GenomePosterior {
    pub h: String,
    pub p_mean: f64,
    pub lo: f64,
    pub hi: f64,
    pub n: usize,
    pub sep_vs_champion: f64,
    pub underpowered: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CasePosterior {
    pub case: String,
    pub p_mean: f64,
    pub n: usize,
    pub ok: usize,
    pub saturated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HierarchyReport {
    pub n_runs: usize,
    pub n_genomes: usize,
    pub n_cases: usize,
    pub mu: f64,
    pub tau_c: f64,
    pub tau_g: f64,
    pub underpowered: bool,
    pub champion: Option<String>,
    pub genomes: Vec<GenomePosterior>,
    pub cases: Vec<CasePosterior>,
}

/// Full Laplace fit retained internally for downstream active allocation (`DN-02`) and LOO.
#[derive(Debug, Clone)]
pub struct HierarchicalFit {
    pub report: HierarchyReport,
    pub genome_ids: Vec<String>,
    pub case_ids: Vec<String>,
    pub mu: f64,
    pub alpha: Vec<f64>,
    pub delta: Vec<f64>,
    /// Posterior covariance matrix over `[mu, alpha_0..alpha_{C-1}, delta_0..delta_{G-1}]`
    /// (when `tau_g == 0`, delta rows/cols are 0.0).
    pub cov: Vec<f64>,
    pub dim: usize,
    pub tau_c: f64,
    pub tau_g: f64,
    /// Per-(genome_idx, case_idx) observed `(ok, n)` counts.
    pub cell_counts: BTreeMap<(usize, usize), (usize, usize)>,
}

impl HierarchicalFit {
    /// Posterior `(mean, var)` on the logit scale for `(genome_idx, case_idx)`.
    pub fn logit_posterior(&self, g_idx: usize, c_idx: usize) -> (f64, f64) {
        let nc = self.case_ids.len();
        let i_mu = 0;
        let i_c = 1 + c_idx;
        let i_g = 1 + nc + g_idx;
        let mean = self.mu + self.alpha[c_idx] + self.delta[g_idx];
        let mut var = self.cov_at(i_mu, i_mu)
            + self.cov_at(i_c, i_c)
            + 2.0 * self.cov_at(i_mu, i_c);
        if self.tau_g > 0.0 {
            var += self.cov_at(i_g, i_g)
                + 2.0 * self.cov_at(i_mu, i_g)
                + 2.0 * self.cov_at(i_c, i_g);
        }
        (mean, var.max(0.0))
    }

    /// Posterior expected probability `E[p_gc]` in `[0, 1]` for a genome/case pair.
    pub fn predict_prob(&self, genome: &str, case: &str) -> f64 {
        let g_idx = self.genome_ids.binary_search_by(|s| s.as_str().cmp(genome)).ok();
        let c_idx = self.case_ids.binary_search_by(|s| s.as_str().cmp(case)).ok();
        match (g_idx, c_idx) {
            (Some(g), Some(c)) => {
                let (m, v) = self.logit_posterior(g, c);
                logistic_normal_mean(m, v)
            }
            (None, Some(c)) => {
                let i_mu = 0;
                let i_c = 1 + c;
                let m = self.mu + self.alpha[c];
                let v = (self.cov_at(i_mu, i_mu)
                    + self.cov_at(i_c, i_c)
                    + 2.0 * self.cov_at(i_mu, i_c)
                    + self.tau_g * self.tau_g)
                    .max(0.0);
                logistic_normal_mean(m, v)
            }
            (Some(g), None) => {
                let i_mu = 0;
                let i_g = 1 + self.case_ids.len() + g;
                let m = self.mu + self.delta[g];
                let v = (self.cov_at(i_mu, i_mu)
                    + if self.tau_g > 0.0 {
                        self.cov_at(i_g, i_g) + 2.0 * self.cov_at(i_mu, i_g)
                    } else {
                        0.0
                    }
                    + self.tau_c * self.tau_c)
                    .max(0.0);
                logistic_normal_mean(m, v)
            }
            (None, None) => {
                let v = self.cov_at(0, 0) + self.tau_c * self.tau_c + self.tau_g * self.tau_g;
                logistic_normal_mean(self.mu, v.max(0.0))
            }
        }
    }

    #[inline]
    fn cov_at(&self, r: usize, c: usize) -> f64 {
        if r < self.dim && c < self.dim {
            self.cov[r * self.dim + c]
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LooReport {
    pub n_runs: usize,
    pub hierarchical_loo: f64,
    pub case_baseline_loo: f64,
    pub global_baseline_loo: f64,
}

#[derive(Clone, Copy)]
struct ObsCell {
    g: usize,
    c: usize,
    ok: f64,
    n: f64,
}

struct LaplaceSolution {
    theta: Vec<f64>,
    cov: Vec<f64>,
    marginal_log_lik: f64,
}

/// Cholesky decomposition `L L^T = A` for symmetric positive-definite `d x d` matrix `a`.
fn cholesky(a: &[f64], d: usize) -> Option<Vec<f64>> {
    let mut l = vec![0.0; d * d];
    for i in 0..d {
        for j in 0..=i {
            let mut sum = a[i * d + j];
            for k in 0..j {
                sum -= l[i * d + k] * l[j * d + k];
            }
            if i == j {
                if !sum.is_finite() || sum <= 1e-15 {
                    return None;
                }
                l[i * d + j] = sum.sqrt();
            } else {
                l[i * d + j] = sum / l[j * d + j];
            }
        }
    }
    Some(l)
}

fn cholesky_solve(l: &[f64], b: &[f64], d: usize) -> Vec<f64> {
    let mut y = vec![0.0; d];
    for i in 0..d {
        let mut s = b[i];
        for k in 0..i {
            s -= l[i * d + k] * y[k];
        }
        y[i] = s / l[i * d + i];
    }
    let mut x = vec![0.0; d];
    for i in (0..d).rev() {
        let mut s = y[i];
        for k in (i + 1)..d {
            s -= l[k * d + i] * x[k];
        }
        x[i] = s / l[i * d + i];
    }
    x
}

fn cholesky_inverse(l: &[f64], d: usize) -> Vec<f64> {
    let mut inv = vec![0.0; d * d];
    let mut e = vec![0.0; d];
    for col in 0..d {
        e[col] = 1.0;
        let x = cholesky_solve(l, &e, d);
        for row in 0..d {
            inv[row * d + col] = x[row];
        }
        e[col] = 0.0;
    }
    inv
}

fn log_det_from_cholesky(l: &[f64], d: usize) -> f64 {
    let mut s = 0.0;
    for i in 0..d {
        s += l[i * d + i].ln();
    }
    2.0 * s
}

fn penalized_obj(
    cells: &[ObsCell],
    theta: &[f64],
    nc: usize,
    use_genome: bool,
    inv_var_mu: f64,
    inv_var_c: f64,
    inv_var_g: f64,
) -> f64 {
    let mu = theta[0];
    let mut ll = 0.0;
    for obs in cells {
        let eta = mu + theta[1 + obs.c] + if use_genome { theta[1 + nc + obs.g] } else { 0.0 };
        let softplus = if eta > 0.0 {
            eta + (-eta).exp().ln_1p()
        } else {
            eta.exp().ln_1p()
        };
        ll += obs.ok * eta - obs.n * softplus;
    }
    let mut pen = 0.5 * inv_var_mu * mu * mu;
    for c in 0..nc {
        pen += 0.5 * inv_var_c * theta[1 + c] * theta[1 + c];
    }
    if use_genome {
        for &dg in &theta[(1 + nc)..] {
            pen += 0.5 * inv_var_g * dg * dg;
        }
    }
    ll - pen
}

fn solve_laplace(
    cells: &[ObsCell],
    nc: usize,
    ng: usize,
    tau_c: f64,
    tau_g: f64,
) -> LaplaceSolution {
    let use_genome = tau_g > 0.0 && ng > 1;
    let d = if use_genome { 1 + nc + ng } else { 1 + nc };
    let inv_var_mu = 1.0 / (SIGMA_MU * SIGMA_MU);
    let inv_var_c = 1.0 / (tau_c * tau_c);
    let inv_var_g = if use_genome { 1.0 / (tau_g * tau_g) } else { 0.0 };

    let mut theta = vec![0.0; d];
    let mut obj = penalized_obj(cells, &theta, nc, use_genome, inv_var_mu, inv_var_c, inv_var_g);

    let mut h = vec![0.0; d * d];
    let mut grad = vec![0.0; d];
    for _ in 0..NEWTON_MAX_ITERS {
        grad.fill(0.0);
        h.fill(0.0);

        grad[0] = -inv_var_mu * theta[0];
        h[0] = inv_var_mu;
        for c in 0..nc {
            let idx = 1 + c;
            grad[idx] = -inv_var_c * theta[idx];
            h[idx * d + idx] = inv_var_c;
        }
        if use_genome {
            for g in 0..ng {
                let idx = 1 + nc + g;
                grad[idx] = -inv_var_g * theta[idx];
                h[idx * d + idx] = inv_var_g;
            }
        }

        for obs in cells {
            let ic = 1 + obs.c;
            let eta = theta[0] + theta[ic] + if use_genome { theta[1 + nc + obs.g] } else { 0.0 };
            let p = sigmoid(eta);
            let r = obs.ok - obs.n * p;
            let w = (obs.n * p * (1.0 - p)).max(1e-12);

            grad[0] += r;
            grad[ic] += r;
            h[0] += w;
            h[ic * d + ic] += w;
            h[ic] += w;
            h[ic * d] += w;

            if use_genome {
                let ig = 1 + nc + obs.g;
                grad[ig] += r;
                h[ig * d + ig] += w;
                h[ig] += w;
                h[ig * d] += w;
                h[ic * d + ig] += w;
                h[ig * d + ic] += w;
            }
        }

        let Some(chol) = cholesky(&h, d) else {
            break;
        };
        let step = cholesky_solve(&chol, &grad, d);
        let max_step = step.iter().fold(0.0_f64, |acc, v| acc.max(v.abs()));
        if max_step < 1e-8 {
            break;
        }

        // Damped Newton with backtracking line search.
        let mut alpha_ls = 1.0;
        let mut accepted = false;
        let mut cand = vec![0.0; d];
        for _ in 0..16 {
            for i in 0..d {
                cand[i] = theta[i] + alpha_ls * step[i];
            }
            let cand_obj =
                penalized_obj(cells, &cand, nc, use_genome, inv_var_mu, inv_var_c, inv_var_g);
            if cand_obj.is_finite() && cand_obj >= obj - 1e-12 {
                theta = cand;
                obj = cand_obj;
                accepted = true;
                break;
            }
            alpha_ls *= 0.5;
        }
        if !accepted {
            break;
        }
    }

    // Recompute Hessian at converged MAP for covariance & Laplace marginal log-likelihood.
    h.fill(0.0);
    h[0] = inv_var_mu;
    for c in 0..nc {
        let idx = 1 + c;
        h[idx * d + idx] = inv_var_c;
    }
    if use_genome {
        for g in 0..ng {
            let idx = 1 + nc + g;
            h[idx * d + idx] = inv_var_g;
        }
    }
    for obs in cells {
        let ic = 1 + obs.c;
        let eta = theta[0] + theta[ic] + if use_genome { theta[1 + nc + obs.g] } else { 0.0 };
        let p = sigmoid(eta);
        let w = (obs.n * p * (1.0 - p)).max(1e-12);
        h[0] += w;
        h[ic * d + ic] += w;
        h[ic] += w;
        h[ic * d] += w;
        if use_genome {
            let ig = 1 + nc + obs.g;
            h[ig * d + ig] += w;
            h[ig] += w;
            h[ig * d] += w;
            h[ic * d + ig] += w;
            h[ig * d + ic] += w;
        }
    }
    let chol = cholesky(&h, d).unwrap_or_else(|| {
        let mut diag = vec![0.0; d * d];
        for i in 0..d {
            diag[i * d + i] = h[i * d + i].max(1e-6).sqrt();
        }
        diag
    });
    let cov = cholesky_inverse(&chol, d);
    let log_det_h = log_det_from_cholesky(&chol, d);
    let log_det_prior = inv_var_mu.ln()
        + (nc as f64) * inv_var_c.ln()
        + if use_genome { (ng as f64) * inv_var_g.ln() } else { 0.0 };
    let marginal_log_lik = obj + 0.5 * (log_det_prior - log_det_h);

    LaplaceSolution {
        theta,
        cov,
        marginal_log_lik,
    }
}

/// Fits the hierarchical logistic-normal model directly on pre-filtered Dev behavioral runs.
/// Rejects empty inputs (`Code::Input`) and enforces the `DN-00` Dev boundary internally.
pub fn fit_hierarchy(runs: &[Run], sealed: &BTreeSet<String>) -> Res<HierarchicalFit> {
    let clean = dev_behavioral_runs(runs, sealed)?;
    fit_clean_runs(&clean)
}

/// Fits the hierarchical model on runs that already passed `dev_behavioral_runs`.
pub(crate) fn fit_clean_runs(clean: &[Run]) -> Res<HierarchicalFit> {
    if clean.is_empty() {
        return Err(Fault::new(Code::Input, json!({ "reason": "no_dev_runs" })));
    }

    let genome_ids: Vec<String> = clean
        .iter()
        .map(|r| r.h.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let case_ids: Vec<String> = clean
        .iter()
        .map(|r| r.case.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ng = genome_ids.len();
    let nc = case_ids.len();

    let g_map: BTreeMap<&str, usize> = genome_ids
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();
    let c_map: BTreeMap<&str, usize> = case_ids
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    let mut cell_counts: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
    let mut genome_n = vec![0usize; ng];
    let mut case_ok_n = vec![(0usize, 0usize); nc];
    for r in clean {
        let g = g_map[r.h.as_str()];
        let c = c_map[r.case.as_str()];
        let entry = cell_counts.entry((g, c)).or_insert((0, 0));
        if r.ok {
            entry.0 += 1;
            case_ok_n[c].0 += 1;
        }
        entry.1 += 1;
        genome_n[g] += 1;
        case_ok_n[c].1 += 1;
    }

    let cells: Vec<ObsCell> = cell_counts
        .iter()
        .map(|(&(g, c), &(ok, n))| ObsCell {
            g,
            c,
            ok: ok as f64,
            n: n as f64,
        })
        .collect();

    // Empirical-Bayes EM-Laplace estimation of (tau_c, tau_g).
    let mut tau_c = 1.5_f64.clamp(TAU_C_MIN, TAU_C_MAX);
    let mut tau_g = if ng > 1 { 0.5 } else { 0.0 };
    for _ in 0..EM_MAX_ITERS {
        let sol = solve_laplace(&cells, nc, ng, tau_c, tau_g);
        let d = sol.theta.len();
        let next_tau_c = if nc > 0 {
            let sum: f64 = (0..nc)
                .map(|c| {
                    let i = 1 + c;
                    sol.theta[i] * sol.theta[i] + sol.cov[i * d + i]
                })
                .sum();
            (sum / nc as f64).sqrt().clamp(TAU_C_MIN, TAU_C_MAX)
        } else {
            TAU_C_MIN
        };
        let next_tau_g = if ng > 1 && tau_g > 0.0 {
            let sum: f64 = (0..ng)
                .map(|g| {
                    let i = 1 + nc + g;
                    sol.theta[i] * sol.theta[i] + sol.cov[i * d + i]
                })
                .sum();
            let cand = (sum / ng as f64).sqrt().clamp(0.0, TAU_G_MAX);
            if cand < TAU_G_SNAP { 0.0 } else { cand }
        } else {
            0.0
        };
        let diff = (next_tau_c - tau_c).abs() + (next_tau_g - tau_g).abs();
        tau_c = next_tau_c;
        tau_g = next_tau_g;
        if diff < 1e-4 {
            break;
        }
    }

    // Compare marginal log-likelihood against the exact null model (tau_g == 0) to prevent
    // spurious genome variance in null worlds.
    let null_sol = solve_laplace(&cells, nc, ng, tau_c, 0.0);
    let (final_tau_g, sol) = if tau_g > 0.0 && ng > 1 {
        let full_sol = solve_laplace(&cells, nc, ng, tau_c, tau_g);
        if full_sol.marginal_log_lik > null_sol.marginal_log_lik + 1e-4 {
            (tau_g, full_sol)
        } else {
            (0.0, null_sol)
        }
    } else {
        (0.0, null_sol)
    };

    let full_dim = 1 + nc + ng;
    let mu = sol.theta[0];
    let alpha: Vec<f64> = (0..nc).map(|c| sol.theta[1 + c]).collect();
    let delta: Vec<f64> = if final_tau_g > 0.0 {
        (0..ng).map(|g| sol.theta[1 + nc + g]).collect()
    } else {
        vec![0.0; ng]
    };

    // Embed covariance into full_dim x full_dim (zeros for delta when tau_g == 0).
    let sol_dim = sol.theta.len();
    let mut full_cov = vec![0.0; full_dim * full_dim];
    for r in 0..sol_dim {
        for c in 0..sol_dim {
            full_cov[r * full_dim + c] = sol.cov[r * sol_dim + c];
        }
    }

    // Identify champion (highest delta, deterministic tie-break by hash).
    let champ_idx = (0..ng).max_by(|&a, &b| {
        delta[a]
            .total_cmp(&delta[b])
            .then_with(|| genome_ids[b].cmp(&genome_ids[a]))
    });

    let underpowered = final_tau_g == 0.0 || ng < 2;
    let mut genomes = Vec::with_capacity(ng);
    for g in 0..ng {
        let ig = 1 + nc + g;
        let dg = delta[g];
        let sd_g = if final_tau_g > 0.0 {
            full_cov[ig * full_dim + ig].max(0.0).sqrt()
        } else {
            0.0
        };
        let mut p_mean = 0.0;
        let mut lo = 0.0;
        let mut hi = 0.0;
        for c in 0..nc {
            let base = mu + alpha[c];
            p_mean += logistic_normal_mean(base + dg, sd_g * sd_g);
            lo += sigmoid(base + dg - Z_95 * sd_g);
            hi += sigmoid(base + dg + Z_95 * sd_g);
        }
        let inv_nc = 1.0 / (nc.max(1) as f64);
        p_mean = (p_mean * inv_nc).clamp(0.0, 1.0);
        lo = (lo * inv_nc).clamp(0.0, 1.0);
        hi = (hi * inv_nc).clamp(0.0, 1.0);

        let sep_vs_champion = match champ_idx {
            Some(ch) if ch == g || final_tau_g == 0.0 => 0.5,
            Some(ch) => {
                let ich = 1 + nc + ch;
                let diff_var = (full_cov[ig * full_dim + ig] + full_cov[ich * full_dim + ich]
                    - 2.0 * full_cov[ig * full_dim + ich])
                    .max(1e-12);
                normal_cdf((dg - delta[ch]) / diff_var.sqrt())
            }
            None => 0.5,
        };

        genomes.push(GenomePosterior {
            h: genome_ids[g].clone(),
            p_mean,
            lo,
            hi,
            n: genome_n[g],
            sep_vs_champion,
            underpowered,
        });
    }
    genomes.sort_by(|a, b| {
        b.p_mean
            .total_cmp(&a.p_mean)
            .then_with(|| a.h.cmp(&b.h))
    });

    let cases: Vec<CasePosterior> = (0..nc)
        .map(|c| {
            let (ok, n) = case_ok_n[c];
            let ic = 1 + c;
            let var_c = (full_cov[0] + full_cov[ic * full_dim + ic] + 2.0 * full_cov[ic]).max(0.0);
            CasePosterior {
                case: case_ids[c].clone(),
                p_mean: logistic_normal_mean(mu + alpha[c], var_c),
                n,
                ok,
                saturated: n >= 2 && (ok == 0 || ok == n),
            }
        })
        .collect();

    let champion = champ_idx.map(|i| genome_ids[i].clone());
    let report = HierarchyReport {
        n_runs: clean.len(),
        n_genomes: ng,
        n_cases: nc,
        mu,
        tau_c,
        tau_g: final_tau_g,
        underpowered,
        champion,
        genomes,
        cases,
    };

    Ok(HierarchicalFit {
        report,
        genome_ids,
        case_ids,
        mu,
        alpha,
        delta,
        cov: full_cov,
        dim: full_dim,
        tau_c,
        tau_g: final_tau_g,
        cell_counts,
    })
}

/// Computes exact Leave-One-Out (LOO) log-loss for the hierarchical model against the
/// smoothed per-case baseline and the global baseline (only on `dev_behavioral_runs`).
pub fn loo_log_loss(runs: &[Run], sealed: &BTreeSet<String>) -> Res<LooReport> {
    let clean = dev_behavioral_runs(runs, sealed)?;
    if clean.len() < 2 {
        return Err(Fault::new(Code::Input, json!({ "reason": "need_at_least_2_runs" })));
    }
    let eps = 1e-6_f64;
    let total_ok: usize = clean.iter().filter(|r| r.ok).count();
    let mut case_totals: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for r in &clean {
        let e = case_totals.entry(r.case.as_str()).or_insert((0, 0));
        if r.ok {
            e.0 += 1;
        }
        e.1 += 1;
    }

    let mut hier_sum = 0.0;
    let mut case_sum = 0.0;
    let mut glob_sum = 0.0;
    let mut train = Vec::with_capacity(clean.len() - 1);

    for i in 0..clean.len() {
        train.clear();
        train.extend_from_slice(&clean[..i]);
        train.extend_from_slice(&clean[(i + 1)..]);
        let fit = fit_clean_runs(&train)?;
        let y = if clean[i].ok { 1.0 } else { 0.0 };

        let p_h = fit.predict_prob(&clean[i].h, &clean[i].case).clamp(eps, 1.0 - eps);
        hier_sum += -(y * p_h.ln() + (1.0 - y) * (1.0 - p_h).ln());

        let (c_ok, c_n) = case_totals[clean[i].case.as_str()];
        let c_ok_loo = c_ok - usize::from(clean[i].ok);
        let c_n_loo = c_n - 1;
        let p_c = ((c_ok_loo as f64 + 1.0) / (c_n_loo as f64 + 2.0)).clamp(eps, 1.0 - eps);
        case_sum += -(y * p_c.ln() + (1.0 - y) * (1.0 - p_c).ln());

        let g_ok_loo = total_ok - usize::from(clean[i].ok);
        let g_n_loo = clean.len() - 1;
        let p_g = ((g_ok_loo as f64 + 1.0) / (g_n_loo as f64 + 2.0)).clamp(eps, 1.0 - eps);
        glob_sum += -(y * p_g.ln() + (1.0 - y) * (1.0 - p_g).ln());
    }

    let inv = 1.0 / (clean.len() as f64);
    Ok(LooReport {
        n_runs: clean.len(),
        hierarchical_loo: hier_sum * inv,
        case_baseline_loo: case_sum * inv,
        global_baseline_loo: glob_sum * inv,
    })
}
