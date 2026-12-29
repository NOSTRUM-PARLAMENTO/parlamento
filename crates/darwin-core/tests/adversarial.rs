//! Adversarial Builder-vs-Destroyer test suite for Darwin (`Plan 026` DH-00..DH-06).
//! Each test reproduces a real exploit/bypass found during multi-agent Red Teaming and asserts
//! that Darwin's deterministic Rust defenses neutralize it at 0 LLM calls.

use std::cmp::Ordering;
use std::path::PathBuf;

use darwin_core::archive::MapElitesArchive;
use darwin_core::budget::{
    contains_api_key_pattern, redact_secrets, BudgetLimits, Ledger, LedgerEntry, Mode,
};
use darwin_core::fitness::{compare_fitness, consistency, sanitize_unit, score, Fitness, Run};
use darwin_core::gates::{evaluate_promotion, guided_select, PLAN14_MIN_RUNS};
use darwin_core::genome::Genome;
use darwin_core::genome_v2::{GenomeAdapter, ParlamentoAdapter};
use darwin_core::guard::{check_parlamento_catalog, check_paths, ALLOW, CATALOG, IMMUTABLE};
use darwin_core::mutate::{brood, Variant};
use darwin_core::store::Store;
use darwin_core::surrogate::{
    propose_guided, ContextualBandit, FeatureRow, Prediction, Surrogate, FEATURE_DIM,
};
use darwin_core::Code;
use serde_json::{json, Value};

fn base() -> Value {
    serde_json::from_str(include_str!(
        "../../../agents/parlamento/baml_src/catalog.json"
    ))
    .unwrap()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("darwin-adv-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn mk_run(h: &str, m: Mode, case: &str, tok: u64, ok: bool, cov: f64) -> Run {
    Run {
        h: h.into(),
        m,
        case: case.into(),
        hn: "claude".into(),
        pf: "min".into(),
        tok,
        ok,
        win: false,
        gf: 0,
        rr: 0,
        ip: 0,
        cf: 0,
        cov,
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
fn dh01_store_refuses_fossil_resurrection_in_born() {
    let store = Store::open(&temp_dir("dh01-born"), 16).unwrap();
    let (z, niche) = Genome::read(&base()).unwrap();
    let adam = Variant::genesis(z);
    let kids = brood(&adam, None, &niche, 42, 2, &|_| true).unwrap();
    store.born(std::slice::from_ref(&adam)).unwrap();
    store.born(&kids).unwrap();

    store.extinct(&kids[0].h, &adam.h, None).unwrap();
    assert!(store.fossil_hashes().unwrap().contains(&kids[0].h));

    let err = store.born(std::slice::from_ref(&kids[0])).unwrap_err();
    assert_eq!(err.code, Code::Viable);
}

#[test]
fn dh02_tie_does_not_overwrite_map_elites_and_fossil_keeps_regressions() {
    let mut archive = MapElitesArchive::new();
    let adapter = ParlamentoAdapter;
    let (g1, niche) = adapter.read(&base()).unwrap();
    let mut rng = darwin_core::mutate::Rng::new(9);
    let g2 = g1.mutate_v2(&niche, &mut rng).unwrap();

    let f_a = Fitness {
        h: "zzzz".into(),
        el: true,
        has_behavioral: true,
        a: 0.8,
        cov: 0.8,
        w: 0.5,
        ef: 0.7,
        amp: 1.0,
        tok: 4000.0,
        n: 5,
    };
    let mut f_b = f_a.clone();
    f_b.h = "aaaa".into();
    assert_eq!(compare_fitness(&f_a, &f_b), Ordering::Equal);

    assert!(archive.insert_behavioral(g1.clone(), f_a));
    // Same cell? Force identical genome so cell is guaranteed equal while hash tie-breaker differs.
    assert!(!archive.insert_behavioral(g1, f_b));
    let _ = g2;

    // Fossil paired regression backward compatibility & storage.
    let store = Store::open(&temp_dir("dh02-reg"), 16).unwrap();
    let (z, _) = Genome::read(&base()).unwrap();
    let adam = Variant::genesis(z);
    store.born(std::slice::from_ref(&adam)).unwrap();
    store
        .extinct_with_reg(
            &adam.h,
            "winner-h",
            None,
            vec!["behavioral:beh-01".to_string()],
        )
        .unwrap();
    let fossils = store.fossils().unwrap();
    assert_eq!(fossils[0].reg, vec!["behavioral:beh-01"]);
}

#[test]
fn dh04_guard_blocks_path_traversal_windows_case_and_catalog_type_bypasses() {
    let attacks = vec![
        "/agents/parlamento/baml_src/catalog.json".to_string(),
        "C:\\agents\\parlamento\\baml_src\\catalog.json".to_string(),
        "../crates/darwin-core/src/guard.rs".to_string(),
        "CRATES/DARWIN-CORE/SRC/GUARD.RS".to_string(),
        "agents/parlamento/./baml_src/../src/core/workflow.rs".to_string(),
        "".to_string(),
    ];
    let breaches = check_paths(&attacks, ALLOW, IMMUTABLE);
    assert_eq!(breaches.len(), attacks.len());
    assert!(breaches.iter().all(|b| b.e == Code::Immutable));

    // Legitimate allowlisted path with mixed case/backslashes still passes.
    let ok = check_paths(
        &[CATALOG.replace('/', "\\").to_uppercase()],
        ALLOW,
        IMMUTABLE,
    );
    assert!(ok.is_empty());

    // Extra keys, non-object seat, non-string defaults, and short API key pattern in catalog.
    let mut bad = base();
    bad["chambers"]["senate"] = json!("not-an-object");
    let b1 = check_parlamento_catalog(&base(), &bad);
    assert!(b1.iter().any(|b| b.e == Code::Slot && b.at == "chambers.senate"));

    let mut extra_key = base();
    extra_key["chambers"]["lower_house"]["injected"] = json!("evil");
    let b2 = check_parlamento_catalog(&base(), &extra_key);
    assert!(b2
        .iter()
        .any(|b| b.e == Code::Slot && b.at == "chambers.lower_house.injected"));

    let mut bad_defaults = base();
    bad_defaults["skills"][0]["defaults"] = json!([123, { "x": 1 }]);
    let b3 = check_parlamento_catalog(&base(), &bad_defaults);
    assert!(b3.iter().any(|b| b.e == Code::Slot));

    let mut key_leak = base();
    let fake_key = concat!("sk-proj-", "1234567890abcdef");
    key_leak["chambers"]["budget"]["model"] = json!(fake_key);
    let b4 = check_parlamento_catalog(&base(), &key_leak);
    assert!(b4.iter().any(|b| b.e == Code::Leak && b.at == "chambers.budget.model"));
}

#[test]
fn dh05_nan_inf_replay_failure_and_behavioral_precedence() {
    assert_eq!(sanitize_unit(f64::NAN), 0.0);
    assert_eq!(sanitize_unit(f64::INFINITY), 0.0);
    assert_eq!(sanitize_unit(f64::NEG_INFINITY), 0.0);
    assert_eq!(sanitize_unit(1.5), 1.0);

    // NaN cov must NEVER outrank valid cov = 1.0.
    let r_good = mk_run("good", Mode::Behavioral, "c1", 4000, true, 1.0);
    let r_nan = mk_run("nan_cheat", Mode::Behavioral, "c1", 4000, true, f64::NAN);
    let ranked = score(&[r_nan, r_good]);
    assert_eq!(ranked[0].h, "good");
    assert_eq!(ranked[1].cov, 0.0);

    // Replay ok=false with gf=0 must mark el=false.
    let r_rep_fail = mk_run("bad_rep", Mode::Replay, "rep-01", 0, false, 0.0);
    let rep_ranked = score(&[r_rep_fail]);
    assert!(!rep_ranked[0].el);

    // Clean Behavioral variant must outrank Replay-only variant even if Replay has tok=0 and a=1.0.
    let r_beh = mk_run("beh_var", Mode::Behavioral, "beh-01", 5000, true, 0.5);
    let r_rep = mk_run("rep_only", Mode::Replay, "rep-01", 0, true, 1.0);
    let mix = score(&[r_rep, r_beh]);
    assert_eq!(mix[0].h, "beh_var");
    assert!(mix[0].has_behavioral);
    assert!(!mix[1].has_behavioral);

    // consistency() must reject when a Replay run failed.
    let mut seed: Vec<Run> = (0..5)
        .map(|i| mk_run("v1", Mode::Behavioral, &format!("s{i}"), 4000, true, 1.0))
        .collect();
    seed.push(mk_run("v1", Mode::Replay, "rep-01", 0, false, 0.0));
    assert_eq!(consistency("v1", &seed).unwrap_err().code, Code::Consist);

    // guided_select and propose_guided must never rank NaN first or accept NaN epsilon < 0.15.
    let mut gate_runs = Vec::new();
    for i in 0..PLAN14_MIN_RUNS {
        let mut r = mk_run("g", Mode::Behavioral, &format!("c{i}"), 4000, i % 2 == 0, 1.0);
        r.win = i % 4 == 0;
        gate_runs.push(r);
    }
    let adapter = ParlamentoAdapter;
    let (g_good, niche) = adapter.read(&base()).unwrap();
    let mut rng = darwin_core::mutate::Rng::new(77);
    let g_nan = g_good.mutate_v2(&niche, &mut rng).unwrap();

    let picked = guided_select(
        &gate_runs,
        vec![(g_nan.clone(), f64::NAN), (g_good.clone(), 0.5)],
        1,
    )
    .unwrap();
    assert_eq!(picked[0].hash(), g_good.hash());

    struct NanSurrogate;
    impl Surrogate for NanSurrogate {
        fn name(&self) -> &'static str {
            "nan_surrogate"
        }
        fn fit(&mut self, _rows: &[FeatureRow]) {}
        fn predict(&self, x: &[f64; FEATURE_DIM]) -> Prediction {
            let acq = if x[1] > 0.5 { f64::NAN } else { 0.8 };
            Prediction {
                p_el: 1.0,
                score: 0.8,
                est_tok: 4000.0,
                acquisition: acq,
            }
        }
    }
    let guided_out = propose_guided(
        &gate_runs,
        &NanSurrogate,
        vec![
            (g_nan, [1.0, 0.9, 0.25, 0.5, 0.5, 0.1, 0.2, 0.0]),
            (g_good.clone(), [1.0, 0.1, 0.25, 0.5, 0.5, 0.1, 0.2, 0.0]),
        ],
        1,
        f64::NAN,
        1,
    )
    .unwrap();
    assert!(guided_out[0].1.acquisition.is_finite());
    let _ = ContextualBandit::default();
}

#[test]
fn dh06_promotion_deduplicates_cases_and_ledger_audits_rejected_prechecks() {
    // 30 repeated runs of the SAME case must yield case_count == 1 and promote_allowed == false.
    let champ = vec![mk_run("champ", Mode::Behavioral, "beh-01", 4000, false, 0.0)];
    let cand: Vec<Run> = (0..30)
        .map(|_| mk_run("cand", Mode::Behavioral, "beh-01", 4000, true, 1.0))
        .collect();
    let report = evaluate_promotion(&champ, &cand, 50, 7).unwrap();
    assert_eq!(report.case_count, 1);
    assert!(!report.promote_allowed);

    // Boundary check shared by contains_api_key_pattern & redact_secrets.
    let slug = "rep-09-risk-precedence-urgent";
    assert!(!contains_api_key_pattern(slug));
    assert_eq!(redact_secrets(slug), slug);

    // Rejected precheck writes redacted audit row with cost_cents=0 and does not consume cap.
    let ledger = Ledger::open(&temp_dir("dh06-ledger")).unwrap();
    let limits = BudgetLimits {
        batch_cap_cents: 100,
        campaign_cap_cents: 200,
        monthly_cap_cents: 500,
        weekly_sub_tokens_cap: 10_000,
        ..BudgetLimits::default()
    };
    let secret_cid = concat!("camp-", "sk-ant-", "1234567890abcdef1234");
    assert_eq!(
        ledger
            .precheck(&limits, secret_cid, "2026-12", "2026-W50", 999, 0)
            .unwrap_err()
            .code,
        Code::Budget
    );
    let entries = ledger.entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].rejected);
    assert_eq!(entries[0].cost_cents, 0);
    assert!(!contains_api_key_pattern(&entries[0].campaign_id));

    // A subsequent valid entry within cap still succeeds.
    let valid = LedgerEntry {
        ts: "2026-12-13T00:00:00Z".into(),
        campaign_id: "c1".into(),
        month: "2026-12".into(),
        week: "2026-W50".into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        batch: true,
        input_tok: 1000,
        output_tok: 200,
        sub_tok: 1200,
        cost_cents: 50,
        rejected: false,
    };
    ledger.record_entry(&valid, &limits).unwrap();

    // Round-2 Destroyer fix: caller cannot forge rejected=true in record_entry to evade caps.
    let mut forged_rejected = valid.clone();
    forged_rejected.rejected = true;
    assert_eq!(
        ledger.record_entry(&forged_rejected, &limits).unwrap_err().code,
        Code::Input
    );

    // Round-2 Destroyer fix: champ_tok == 0 with cand_tok > 0 must yield infinite token delta.
    let champ_zero: Vec<Run> = (0..30)
        .map(|i| mk_run("champ", Mode::Behavioral, &format!("beh-{i:02}"), 0, false, 0.0))
        .collect();
    let cand_costly: Vec<Run> = (0..30)
        .map(|i| mk_run("cand", Mode::Behavioral, &format!("beh-{i:02}"), 4000, true, 1.0))
        .collect();
    let rep_zero = evaluate_promotion(&champ_zero, &cand_costly, 50, 7).unwrap();
    assert!(rep_zero.token_delta_ratio.is_infinite());
    assert!(!rep_zero.promote_allowed);
}
