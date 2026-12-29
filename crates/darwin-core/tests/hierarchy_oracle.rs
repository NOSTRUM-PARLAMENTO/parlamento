//! 100% synthetic oracle tests for `darwin_core::hierarchy` (`Plan 047` DN-01).
//! Never reads `~/.darwin-home` or real island data (CI/OSS safe).

use std::collections::{BTreeMap, BTreeSet};

use darwin_core::budget::Mode;
use darwin_core::fitness::Run;
use darwin_core::hierarchy::{fit_hierarchy, loo_log_loss, TAU_C_MAX, TAU_C_MIN};
use darwin_core::mutate::Rng;
use darwin_core::Code;

fn make_run(h: &str, case: &str, ok: bool, rep: u32) -> Run {
    Run {
        h: h.to_string(),
        m: Mode::Behavioral,
        case: case.to_string(),
        hn: "kaggle".to_string(),
        pf: "min".to_string(),
        tok: 4000,
        ok,
        win: ok,
        gf: 0,
        rr: 0,
        ip: 0,
        cf: 0,
        cov: if ok { 1.0 } else { 0.0 },
        amp: 1,
        graph_hash: None,
        rules_source_hash: None,
        wasm_hash: None,
        model: None,
        family: None,
        seat: None,
        judge_model: None,
        judge_family: None,
        rep,
        seed: None,
        runtime_hash: None,
        run_id: None,
        confidence: None,
        repo: Some("repo_syn".to_string()),
    }
}

fn uniform(rng: &mut Rng) -> f64 {
    (rng.step() >> 11) as f64 / ((1u64 << 53) as f64)
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

fn spearman(xs: &[f64], ys: &[f64]) -> f64 {
    let rank = |vals: &[f64]| -> Vec<f64> {
        let mut idx: Vec<usize> = (0..vals.len()).collect();
        idx.sort_by(|&a, &b| vals[a].total_cmp(&vals[b]));
        let mut r = vec![0.0; vals.len()];
        for (pos, &i) in idx.iter().enumerate() {
            r[i] = pos as f64;
        }
        r
    };
    let rx = rank(xs);
    let ry = rank(ys);
    let n = xs.len() as f64;
    let mx = rx.iter().sum::<f64>() / n;
    let my = ry.iter().sum::<f64>() / n;
    let mut num = 0.0;
    let mut dx = 0.0;
    let mut dy = 0.0;
    for i in 0..xs.len() {
        let a = rx[i] - mx;
        let b = ry[i] - my;
        num += a * b;
        dx += a * a;
        dy += b * b;
    }
    if dx == 0.0 || dy == 0.0 {
        0.0
    } else {
        num / (dx * dy).sqrt()
    }
}

#[test]
fn dn01_null_world_shrinks_genome_effects_and_avoids_false_positives() {
    let sealed = BTreeSet::new();
    let case_effects = [-3.0, -2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 3.0, 4.0];
    let mut false_positive_worlds = 0usize;
    let worlds = 20usize;

    for seed in 1..=(worlds as u64) {
        let mut rng = Rng::new(seed * 997 + 13);
        let mut runs = Vec::new();
        for g in 0..8 {
            let h = format!("g{g}");
            for (c, &ac) in case_effects.iter().enumerate() {
                let case = format!("beh-dev-{c:02}");
                for rep in 1..=2 {
                    let ok = uniform(&mut rng) < sigmoid(ac);
                    runs.push(make_run(&h, &case, ok, rep));
                }
            }
        }
        let fit = fit_hierarchy(&runs, &sealed).unwrap();
        assert!(fit.tau_c >= TAU_C_MIN && fit.tau_c <= TAU_C_MAX);
        assert!(fit.tau_g.is_finite());
        for gp in &fit.report.genomes {
            assert!((0.0..=1.0).contains(&gp.p_mean));
            assert!((0.0..=1.0).contains(&gp.lo));
            assert!((0.0..=1.0).contains(&gp.hi));
            assert!(gp.lo <= gp.p_mean + 1e-9 && gp.p_mean <= gp.hi + 1e-9);
            assert!((0.0..=1.0).contains(&gp.sep_vs_champion));
        }
        // In a null world, genome separation should rarely exceed 95% confidence.
        let any_strong = fit.report.genomes.iter().any(|g| g.sep_vs_champion < 0.025);
        if any_strong {
            false_positive_worlds += 1;
        }
    }
    assert!(
        false_positive_worlds <= 3,
        "too many false positive null worlds: {false_positive_worlds}/{worlds}"
    );
}

#[test]
fn dn01_real_genome_effect_beats_raw_averages_in_spearman_under_imbalanced_cases() {
    let sealed = BTreeSet::new();
    // True genome effects spanning ~15% probability range; imbalanced hard/easy case exposure
    // where raw averages are confounded by case difficulty.
    let true_delta = [-1.2, -0.8, -0.4, 0.0, 0.4, 0.8, 1.2, 1.5];
    let case_effects = [-3.2, -2.4, -1.6, -0.8, 0.0, 0.8, 1.6, 2.4, 3.2, 3.8];

    let mut sum_hier = 0.0;
    let mut sum_raw = 0.0;
    let trials = 25usize;

    for seed in 1..=(trials as u64) {
        let mut rng = Rng::new(seed * 7919 + 42);
        let mut runs = Vec::new();
        let mut raw_ok = vec![0usize; true_delta.len()];
        let mut raw_n = vec![0usize; true_delta.len()];

        for (g, &dg) in true_delta.iter().enumerate() {
            let h = format!("g{g}");
            for (c, &ac) in case_effects.iter().enumerate() {
                // Confound raw averages: better genomes get more hard cases, worse get more easy cases.
                let reps = if (g >= 4 && c < 5) || (g < 4 && c >= 5) { 3 } else { 1 };
                let case = format!("beh-dev-{c:02}");
                for rep in 1..=reps {
                    let ok = uniform(&mut rng) < sigmoid(ac + dg);
                    if ok {
                        raw_ok[g] += 1;
                    }
                    raw_n[g] += 1;
                    runs.push(make_run(&h, &case, ok, rep));
                }
            }
        }
        let fit = fit_hierarchy(&runs, &sealed).unwrap();
        let est_map: BTreeMap<&str, f64> = fit
            .report
            .genomes
            .iter()
            .map(|gp| (gp.h.as_str(), gp.p_mean))
            .collect();
        let est: Vec<f64> = (0..true_delta.len())
            .map(|g| est_map[format!("g{g}").as_str()])
            .collect();
        let raw: Vec<f64> = (0..true_delta.len())
            .map(|g| raw_ok[g] as f64 / raw_n[g] as f64)
            .collect();
        sum_hier += spearman(&true_delta, &est);
        sum_raw += spearman(&true_delta, &raw);
    }

    let mean_hier = sum_hier / trials as f64;
    let mean_raw = sum_raw / trials as f64;
    assert!(
        mean_hier > mean_raw + 0.30 && mean_hier > 0.70,
        "expected hierarchical Spearman ({mean_hier:.3}) > raw ({mean_raw:.3})"
    );
}

#[test]
fn dn01_handles_100_percent_saturated_cases_and_exact_zero_tau_g_without_nan() {
    let sealed = BTreeSet::new();
    let mut runs = Vec::new();
    // Every case is 100% saturated (identical across all genomes), forcing tau_g == 0.
    for g in 0..5 {
        let h = format!("g{g}");
        for c in 0..6 {
            let ok = c % 2 == 0;
            runs.push(make_run(&h, &format!("beh-dev-{c:02}"), ok, 1));
            runs.push(make_run(&h, &format!("beh-dev-{c:02}"), ok, 2));
        }
    }
    let fit = fit_hierarchy(&runs, &sealed).unwrap();
    assert_eq!(fit.tau_g, 0.0);
    assert!(fit.report.underpowered);
    assert!(fit.tau_c >= TAU_C_MIN && fit.tau_c <= TAU_C_MAX);
    assert!(fit.mu.is_finite());
    for gp in &fit.report.genomes {
        assert!(gp.p_mean.is_finite());
        assert!((gp.lo - gp.p_mean).abs() < 1e-12);
        assert!((gp.hi - gp.p_mean).abs() < 1e-12);
        assert_eq!(gp.sep_vs_champion, 0.5);
        assert!(gp.underpowered);
    }
    let loo = loo_log_loss(&runs, &sealed).unwrap();
    assert!(loo.hierarchical_loo.is_finite());
    assert!(loo.hierarchical_loo <= loo.case_baseline_loo + 1e-3);
}

#[test]
fn dn01_rejects_adversarial_leak_with_code_leak() {
    let sealed = BTreeSet::new();
    let runs = vec![
        make_run("g1", "beh-dev-01", true, 1),
        make_run("g1", "adv-inj-17", false, 1),
    ];
    let err = fit_hierarchy(&runs, &sealed).unwrap_err();
    assert_eq!(err.code, Code::Leak);
}
