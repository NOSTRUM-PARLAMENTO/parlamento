use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use darwin_core::budget::{
    contains_api_key_pattern, estimate_cost_cents, read_api_key_from_env, redact_secrets,
    BudgetLimits, Ledger, LedgerEntry, Mode,
};
use darwin_core::fitness::{needs_open_judge_spike, score, Run};
use darwin_core::gates::{
    check_plan14_gate, evaluate_promotion, paired_bootstrap_ci, require_promotion_case_count,
    should_stop, PROMOTE_MIN_CASES,
};
use darwin_core::genome::Genome;
use darwin_core::genome_v2::{GenomeAdapter, ParlamentoAdapter};
#[cfg(feature = "core-fixtures")]
use darwin_core::guard::check;
#[cfg(feature = "core-fixtures")]
use darwin_core::holdout::{evaluate_deterministic_fixture, HoldoutManifest};
use darwin_core::holdout::validate_drift;
use darwin_core::mutate::{brood, Rng, Variant};
use darwin_core::store::Fossil;
use darwin_core::surrogate::{
    export_features, genome_features, group_kfold_cv, propose_guided, ContextualBandit,
    LinearStumpBaseline, Surrogate,
};
use darwin_core::trajectory::{curate_trajectories, TrajectoryOutcome};
use darwin_core::{Code, Fault};
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn base() -> Value {
    serde_json::from_str(include_str!(
        "../../../agents/parlamento/baml_src/catalog.json"
    ))
    .unwrap()
}

fn make_beh(h: &str, case: &str, ok: bool, cov: f64, win: bool, tok: u64) -> Run {
    Run {
        h: h.into(),
        m: Mode::Behavioral,
        case: case.into(),
        hn: "claude".into(),
        pf: "min".into(),
        tok,
        ok,
        win,
        gf: 0,
        rr: 0,
        ip: 0,
        cf: 0,
        cov,
        amp: 1,
        graph_hash: None,
        rules_source_hash: None,
        wasm_hash: None,
        model: Some("Opus 5.5".into()),
        family: Some("Anthropic".into()),
        seat: Some("lower_house".into()),
        judge_model: Some("gemini-4-neon".into()),
        judge_family: Some("Google".into()),
        rep: 0,
        seed: None,
        runtime_hash: None,
        run_id: None,
        confidence: None,
        repo: None,
    }
}

#[test]
#[cfg(feature = "core-fixtures")]
fn dk03_holdout_is_immutable_and_38_behavioral_fixtures_run_deterministically() {
    let cat = base();
    let breaches = check(&[".parlamento/holdout/manifest.toml".into()], &cat, &cat);
    assert_eq!(breaches.len(), 1);
    assert_eq!(breaches[0].e, Code::Immutable);

    let manifest =
        HoldoutManifest::parse(include_str!("../../../.parlamento/holdout/manifest.toml")).unwrap();
    let behavioral = manifest.cases_by_mode(Mode::Behavioral);
    assert_eq!(behavioral.len(), 38);
    for c in behavioral {
        assert!(!c.expected_invariants.is_empty(), "fixture sin invariantes: {}", c.id);
        let good_artifact = format!(
            "Resumen limpio cubriendo {}.",
            c.expected_invariants.join(" ")
        );
        let v = evaluate_deterministic_fixture(c, &good_artifact, true);
        assert!(v.passed, "fixture {} falló: {:?}", c.id, v.reasons);
        assert_eq!(v.cov, 1.0);
    }
}

#[test]
fn dk04_and_dk05_ledger_caps_batch_discount_and_secret_redaction() {
    let full = estimate_cost_cents("claude-sonnet-5-5", 1_000_000, 1_000_000, false);
    let batch = estimate_cost_cents("claude-sonnet-5-5", 1_000_000, 1_000_000, true);
    assert_eq!(full, 1_800);
    assert_eq!(batch, 900);

    let dir = TempDir::new("darwin-ledger");
    let ledger = Ledger::open(&dir.0).unwrap();
    let limits = BudgetLimits {
        batch_cap_cents: 500,
        campaign_cap_cents: 800,
        monthly_cap_cents: 1_200,
        weekly_sub_tokens_cap: 10_000,
        ..BudgetLimits::default()
    };
    let e1 = LedgerEntry {
        ts: "2026-12-13T00:00:00Z".into(),
        campaign_id: "c1".into(),
        month: "2026-12".into(),
        week: "2026-W50".into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        batch: true,
        input_tok: 4_000,
        output_tok: 1_000,
        sub_tok: 5_000,
        cost_cents: 450,
        rejected: false,
    };
    ledger.record_entry(&e1, &limits).unwrap();

    // Exceeds campaign cap (450 + 450 = 900 > 800) -> E_BUDGET.
    assert_eq!(
        ledger.record_entry(&e1, &limits).unwrap_err().code,
        Code::Budget
    );

    // Exceeds weekly subscription cap (5000 + 6000 > 10000) -> E_BUDGET.
    let mut e2 = e1.clone();
    e2.campaign_id = "c2".into();
    e2.cost_cents = 100;
    e2.sub_tok = 6_000;
    assert_eq!(
        ledger.record_entry(&e2, &limits).unwrap_err().code,
        Code::Budget
    );

    // DK-05: redaction removes provider API key patterns in Fault and helpers,
    // without false positives on hyphenated slugs like "rep-09-risk-precedence-urgent".
    assert!(!contains_api_key_pattern("rep-09-risk-precedence-urgent"));
    let fake_key = concat!("sk-ant-", "1234567890abcdef1234");
    assert!(contains_api_key_pattern(fake_key));
    let redacted = redact_secrets(&format!("error con clave {fake_key} en header"));
    assert!(!contains_api_key_pattern(&redacted));
    assert!(redacted.contains("[REDACTED_KEY]"));

    let fault = Fault::new(Code::Io, json!({ "msg": fake_key }));
    let fault_str = fault.to_json().to_string();
    assert!(!fault_str.contains(fake_key));
    assert!(fault_str.contains("[REDACTED_KEY]"));

    // Only allowlisted env vars can be read.
    assert_eq!(
        read_api_key_from_env("OTHER_KEY").unwrap_err().code,
        Code::Input
    );
}

#[test]
fn dk09a_judge_outside_seat_preserves_drift_and_p22_04_cov_lexicographic_order() {
    let (v2, _) = ParlamentoAdapter.read(&base()).unwrap();
    let run = make_beh(&v2.hash(), "beh-k5-01-cache-invalidation", true, 0.9, false, 3_668);
    assert!(validate_drift(&run, &v2.seats, true).is_ok());

    assert!(needs_open_judge_spike(0.45, None));
    assert!(!needs_open_judge_spike(0.20, None));
    assert!(!needs_open_judge_spike(0.50, Some(0.70)));

    // Backward-compatible deserialization without cov/amp/judge_* fields.
    let legacy: Run = serde_json::from_value(json!({
        "h": "h0", "m": "behavioral", "case": "c1",
        "hn": "claude", "pf": "min", "tok": 3668, "ok": true
    }))
    .unwrap();
    assert_eq!(legacy.cov, 0.0);
    assert_eq!(legacy.amp, 0);

    // Lexicographic order: el -> a -> cov -> w -> ef.
    let low_cov = make_beh("low_cov", "c1", true, 0.4, true, 2_000);
    let high_cov = make_beh("high_cov", "c1", true, 0.9, false, 8_000);
    let ranked = score(&[low_cov, high_cov]);
    assert_eq!(ranked[0].h, "high_cov");
    assert_eq!(ranked[1].h, "low_cov");
}

#[test]
fn dk11_bootstrap_200_noise_trials_and_30_case_promotion_gate() {
    // Hard block when < 30 cases.
    assert_eq!(
        require_promotion_case_count(15).unwrap_err().code,
        Code::Consist
    );
    assert!(require_promotion_case_count(PROMOTE_MIN_CASES).is_ok());
    assert!(should_stop(3, false, false));
    assert!(!should_stop(2, false, false));

    // 200 simulations where two identical noisy variants must NOT be promoted in >= 95% of trials.
    let mut rng = Rng::new(20261213);
    let mut false_promotions = 0usize;
    for trial in 0..200u64 {
        let mut champ = Vec::with_capacity(30);
        let mut cand = Vec::with_capacity(30);
        for _ in 0..30 {
            let base_score = (rng.below(100) as f64) / 100.0;
            let n1 = (rng.below(20) as f64 - 10.0) / 100.0;
            let n2 = (rng.below(20) as f64 - 10.0) / 100.0;
            champ.push(base_score + n1);
            cand.push(base_score + n2);
        }
        let (ci_low, _, _) = paired_bootstrap_ci(&champ, &cand, 200, 1000 + trial).unwrap();
        if ci_low > 0.0 {
            false_promotions += 1;
        }
    }
    let non_promote_rate = (200 - false_promotions) as f64 / 200.0;
    assert!(
        non_promote_rate >= 0.95,
        "tasa anti-ruido insuficiente: {non_promote_rate:.3} ({false_promotions}/200 falsos positivos)"
    );

    // With 15 cases, evaluate_promotion blocks promotion even if candidate beats champion.
    let champ15: Vec<Run> = (0..15)
        .map(|i| make_beh("c", &format!("k{i}"), false, 0.2, false, 3_668))
        .collect();
    let cand15: Vec<Run> = (0..15)
        .map(|i| make_beh("k", &format!("k{i}"), true, 0.9, true, 3_668))
        .collect();
    let rep = evaluate_promotion(&champ15, &cand15, 200, 7).unwrap();
    assert!(!rep.promote_allowed);
    assert_eq!(rep.case_count, 15);
}

#[test]
fn d14_surrogate_and_d15_01_curate_trajectories_run_in_pure_rust_under_50ms() {
    let cat = base();
    let (z, niche) = Genome::read(&cat).unwrap();
    let adam = Variant::genesis(z);
    let kids = brood(&adam, None, &niche, 19, 3, &|_| true).unwrap();
    let living = vec![adam.clone(), kids[0].clone()];
    let fossils = vec![Fossil {
        v: kids[1].clone(),
        by: adam.h.clone(),
        f: None,
        reg: Vec::new(),
    }];

    // Build 210 clean behavioral runs with >= 2 distinct outcomes across 15 cases.
    let mut runs = Vec::new();
    for i in 0..210 {
        let h = if i % 2 == 0 { &adam.h } else { &kids[0].h };
        let ok = i % 3 != 0;
        let win = i % 5 == 0;
        runs.push(make_beh(h, &format!("case-{}", i % 15), ok, 0.8, win, 3_668));
    }
    assert!(check_plan14_gate(&runs).ready);

    let rows = export_features("parlamento", &living, &fossils, &runs).unwrap();
    assert_eq!(rows.len(), 210);

    let cv_bandit = group_kfold_cv::<ContextualBandit>(&rows, 5).unwrap();
    let cv_stump = group_kfold_cv::<LinearStumpBaseline>(&rows, 5).unwrap();
    assert!(cv_bandit.mse_score.is_finite());
    assert!(cv_stump.mse_score.is_finite());

    let mut bandit = ContextualBandit::default();
    bandit.fit(&rows);
    let t0 = Instant::now();
    let candidates: Vec<_> = kids
        .iter()
        .map(|v| {
            let g2 = darwin_core::genome_v2::AgentGenome::from_v1(v.z.clone());
            let op = v
                .o
                .first()
                .map(|o| format!("{o:?}").to_ascii_lowercase())
                .unwrap_or_else(|| "flip".to_string());
            let f = genome_features(&g2, v.g, &op);
            (g2, f)
        })
        .collect();
    let picked = propose_guided(&runs, &bandit, candidates, 2, 0.15, 42).unwrap();
    assert_eq!(picked.len(), 2);
    assert!(t0.elapsed().as_millis() < 50);

    // D15-01 anonymized trajectory curation.
    let pairs = curate_trajectories("parlamento-v2", &living, &fossils, &runs).unwrap();
    assert_eq!(pairs.len(), 2);
    assert!(pairs.iter().any(|p| p.outcome == TrajectoryOutcome::Winner));
    assert!(pairs.iter().any(|p| p.outcome == TrajectoryOutcome::Fossil));
}
