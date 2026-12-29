use darwin_core::archive::{CellCoord, GRID_SIZE};
use darwin_core::budget::{admit, estimate_cost_cents, plan, BudgetLimits, Mode, CEILING, MAX_K, MAX_N};
use darwin_core::guard::{check_paths, ALLOW, CATALOG, IMMUTABLE};
use darwin_core::mutate::Rng;

/// `Plan 031` L1a-PROPTEST / `Plan 036` W1-03:
/// Deterministic 256-case property suite covering `budget::plan`, `admit`, `estimate_cost_cents`,
/// totality of MAP-Elites cells `[0, 81)`, and `guard::check_paths` with Windows/Linux normalization.
#[test]
fn property_budget_plan_and_admit_never_exceed_hard_bounds_over_256_cases() {
    let mut rng = Rng::new(0x5EED_2026);
    let zero = BudgetLimits::zero_usd();
    let paid = BudgetLimits::default();

    for _ in 0..256 {
        let n = rng.below(8);
        let k = rng.below(10);
        let tok = (rng.step() % 50_000) + 1;
        let explicit = rng.below(2) == 1;
        let mode = if rng.below(2) == 0 {
            Mode::Replay
        } else {
            Mode::Behavioral
        };
        match plan(mode, n, k, tok, explicit) {
            Ok(p) => {
                assert!(p.n >= 1 && p.k >= 1);
                assert!(p.tok <= CEILING);
                if mode == Mode::Replay {
                    assert_eq!(p.tok, 0);
                } else {
                    assert!(explicit);
                    assert!(p.n <= MAX_N && p.k <= MAX_K);
                }
            }
            Err(_) => {
                assert!(
                    n == 0
                        || k == 0
                        || (mode == Mode::Behavioral && (!explicit || n > MAX_N || k > MAX_K || (n * k) as u64 * tok.max(3_668) > CEILING))
                );
            }
        }

        let est_cents = rng.step() % 5_000;
        let est_sub = rng.step() % 150_000;
        let est_calls = rng.step() % 150;
        if est_cents > 0 {
            assert!(admit(est_cents, 0, 0, 0, est_sub, 0, est_calls, &zero, true).is_err());
            assert!(admit(est_cents, 0, 0, 0, est_sub, 0, est_calls, &paid, false).is_err());
        }
    }
}

#[test]
fn property_estimate_cost_cents_batch_never_exceeds_standard_over_256_cases() {
    let mut rng = Rng::new(0xC057_2026);
    let models = [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "gemini-4-neon",
        "gemini-4-carbon",
        "unknown-model",
    ];
    for _ in 0..256 {
        let model = models[rng.below(models.len())];
        let in_tok = rng.step() % 2_000_000;
        let out_tok = rng.step() % 500_000;
        let std_cost = estimate_cost_cents(model, in_tok, out_tok, false);
        let batch_cost = estimate_cost_cents(model, in_tok, out_tok, true);
        assert!(batch_cost <= std_cost);
    }
}

#[test]
fn property_cell_coord_is_total_bijection_over_0_81() {
    for id in 0..GRID_SIZE {
        let coord = CellCoord::from_id(id).expect("valid cell id");
        assert_eq!(coord.cell_id(), id);
    }
    assert_eq!(CellCoord::from_id(GRID_SIZE), None);
}

#[test]
fn property_guard_check_paths_normalizes_windows_and_linux_paths_over_256_cases() {
    let mut rng = Rng::new(0x60A9_D001);
    let imm_targets = [
        "crates\\darwin-core\\src\\budget.rs",
        "./crates/parlamento-guard/src/lib.rs",
        ".parlamento\\rules.wasm",
        "agents/parlamento/src/core/workflow.rs",
        "../outside/secret.txt",
        "/etc/passwd",
        "C:\\Windows\\System32\\cmd.exe",
    ];
    for _ in 0..256 {
        let target = imm_targets[rng.below(imm_targets.len())].to_string();
        let breaches = check_paths(&[target], ALLOW, IMMUTABLE);
        assert_eq!(breaches.len(), 1);
        assert_eq!(breaches[0].e, darwin_core::Code::Immutable);
    }
    // Windows backslash variant of allowlisted catalog passes cleanly.
    let win_catalog = CATALOG.replace('/', "\\");
    assert!(check_paths(&[win_catalog], ALLOW, IMMUTABLE).is_empty());
}
