//! Synthetic simulation tests for `darwin_core::allocate` (`Plan 047` DN-02).
//! Calls the exact same public two-phase API (`fit_hierarchy` + `allocate::next_pair`)
//! used by `campaign::auto` and verifies <=60% total runs to match `round_robin` accuracy.

use std::collections::{BTreeMap, BTreeSet};

use darwin_core::allocate::{next_pair, required_reps, round_robin_jobs};
use darwin_core::budget::Mode;
use darwin_core::fitness::Run;
use darwin_core::hierarchy::fit_hierarchy;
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
        repo: Some("repo_sim".to_string()),
    }
}

fn uniform(rng: &mut Rng) -> f64 {
    (rng.step() >> 11) as f64 / ((1u64 << 53) as f64)
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

#[test]
fn dn02_required_reps_validates_inputs_and_scales_monotonically() {
    assert_eq!(required_reps(0.0, 0.5, 0.05, 0.8).unwrap_err().code, Code::Input);
    assert_eq!(required_reps(0.6, 0.5, 0.05, 0.8).unwrap_err().code, Code::Input);
    assert_eq!(required_reps(0.1, 0.5, 0.0, 0.8).unwrap_err().code, Code::Input);

    let n_large_effect = required_reps(0.20, 0.50, 0.05, 0.80).unwrap();
    let n_small_effect = required_reps(0.05, 0.50, 0.05, 0.80).unwrap();
    assert!(n_large_effect > 50 && n_large_effect < 150);
    assert!(n_small_effect > n_large_effect * 10);
}

#[test]
fn dn02_round_robin_job_order_is_bit_identical() {
    let cases = vec!["beh-dev-01".to_string(), "beh-dev-02".to_string()];
    let jobs = round_robin_jobs(&cases, 3);
    assert_eq!(
        jobs,
        vec![
            ("beh-dev-01".to_string(), 1),
            ("beh-dev-01".to_string(), 2),
            ("beh-dev-01".to_string(), 3),
            ("beh-dev-02".to_string(), 1),
            ("beh-dev-02".to_string(), 2),
            ("beh-dev-02".to_string(), 3),
        ]
    );
}

#[test]
fn dn02_active_two_phase_matches_round_robin_accuracy_within_60_percent_runs() {
    let sealed = BTreeSet::new();
    // 6 genomes (1 clear best, 1 runner-up, 4 weaker), 10 cases (6 saturated + 4 informative),
    // mirroring the structure of Darwin's kaggle island.
    let true_delta = [0.95, 0.25, -0.35, -0.60, -0.90, -1.20];
    let case_alpha = [-5.0, -4.5, -4.0, 4.0, 4.5, 5.0, -0.4, 0.0, 0.2, 0.5];
    let pool: Vec<String> = (0..true_delta.len()).map(|g| format!("g{g}")).collect();
    let cases: Vec<String> = (0..case_alpha.len()).map(|c| format!("beh-dev-{c:02}")).collect();

    let max_reps = 5u32;
    let rr_total_runs = pool.len() * cases.len() * max_reps as usize; // 300 runs
    let base_runs = pool.len() * cases.len(); // 60 runs (rep=1 base coverage)
    let active_budget = (rr_total_runs * 60) / 100; // 180 runs (<= 60% of round_robin)
    let extra_runs = active_budget - base_runs; // 120 active extra runs

    let worlds = 200usize;
    let mut active_hits = 0usize;
    let mut rr_hits = 0usize;

    for world in 0..worlds {
        let mut sim_rng_rr = Rng::new(100_000 + world as u64 * 31);
        let mut sim_rng_act = Rng::new(200_000 + world as u64 * 31);
        let mut alloc_rng = Rng::new(300_000 + world as u64 * 31);

        // 1) Uniform round_robin baseline (300 runs).
        let mut rr_ok = vec![0usize; pool.len()];
        for (g, &dg) in true_delta.iter().enumerate() {
            for &ac in &case_alpha {
                let p = sigmoid(ac + dg);
                for _ in 1..=max_reps {
                    if uniform(&mut sim_rng_rr) < p {
                        rr_ok[g] += 1;
                    }
                }
            }
        }
        let rr_best = (0..pool.len())
            .max_by(|&a, &b| rr_ok[a].cmp(&rr_ok[b]).then_with(|| b.cmp(&a)))
            .unwrap();
        if rr_best == 0 {
            rr_hits += 1;
        }

        // 2) Two-phase active allocation (180 runs = 60% of round_robin).
        let mut runs = Vec::with_capacity(active_budget);
        let mut counts: BTreeMap<(String, String), u32> = BTreeMap::new();

        // Phase 1: complete base rep=1 coverage over all cases for all genomes in pool.
        for (g, h) in pool.iter().enumerate() {
            for (c, case) in cases.iter().enumerate() {
                let ok = uniform(&mut sim_rng_act) < sigmoid(case_alpha[c] + true_delta[g]);
                runs.push(make_run(h, case, ok, 1));
                counts.insert((h.clone(), case.clone()), 1);
            }
        }

        // Phase 2: joint active round calling the exact same public API as campaign::auto.
        let mut fit = fit_hierarchy(&runs, &sealed).unwrap();
        for step in 0..extra_runs {
            if step > 0 && step % 6 == 0 {
                fit = fit_hierarchy(&runs, &sealed).unwrap();
            }
            let Some(choice) = next_pair(&fit, &pool, &cases, &counts, max_reps, &mut alloc_rng)
            else {
                break;
            };
            let g = pool.iter().position(|h| h == &choice.h).unwrap();
            let c = cases.iter().position(|cid| cid == &choice.case).unwrap();
            let ok = uniform(&mut sim_rng_act) < sigmoid(case_alpha[c] + true_delta[g]);
            runs.push(make_run(&choice.h, &choice.case, ok, choice.next_rep));
            *counts.entry((choice.h, choice.case)).or_insert(0) = choice.next_rep;
        }

        let final_fit = fit_hierarchy(&runs, &sealed).unwrap();
        if final_fit.report.champion.as_deref() == Some("g0") {
            active_hits += 1;
        }
    }

    let rr_acc = rr_hits as f64 / worlds as f64;
    let active_acc = active_hits as f64 / worlds as f64;
    assert!(
        active_acc >= rr_acc - 0.03,
        "active accuracy ({active_acc:.3} at 60% runs) trailed round_robin ({rr_acc:.3})"
    );
}
