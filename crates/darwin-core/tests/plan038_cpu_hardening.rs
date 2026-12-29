use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;

use darwin_core::budget::Mode;
use darwin_core::fitness::{aggregate_by_case, consistency, score, Run};
use darwin_core::gates::{
    aurc, calibration_pairs_from_runs, check_no_regression_by_task_type, ece,
    evaluate_generation_split, evaluate_promotion_with_manifest, goodhart_breaker, should_stop,
    GenerationScore, MAX_TASK_TYPE_DROP_PP,
};
use darwin_core::genome::Genome;
use darwin_core::holdout::{CaseOrigin, CaseSplit, HoldoutCase, HoldoutManifest};
use darwin_core::mutate::{brood, Variant};
use darwin_core::store::Store;
use darwin_core::Code;
use serde_json::{json, Value};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "darwin-p38-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn base_catalog() -> Value {
    json!({
        "chambers": {
            "lower_house": { "harness": "claude", "model": "Opus 5.5", "family": "Anthropic" },
            "senate": { "harness": "antigravity", "model": "Gemini 4 Neon", "family": "Google" },
            "budget": { "harness": "antigravity", "model": "Gemini 4 Neon", "family": "Google" },
            "president": { "harness": "antigravity", "model": "Gemini 4 Carbon", "family": "Google" }
        },
        "skills": [{
            "name": "logic-colosseum",
            "roles": ["senate", "president"],
            "defaults": ["senate"],
            "origin": "plugin",
            "source": "agents/parlamento/assets/colosseum",
            "scripts": false
        }],
        "protocols": []
    })
}

fn mk_run(h: &str, m: Mode, case: &str, rep: u32, ok: bool, gf: u32) -> Run {
    Run {
        h: h.to_string(),
        m,
        case: case.to_string(),
        hn: "claude".to_string(),
        pf: "min".to_string(),
        tok: 3668,
        ok,
        win: ok,
        gf,
        rr: 0,
        ip: 0,
        cf: 0,
        cov: if ok { 1.0 } else { 0.0 },
        amp: 1,
        graph_hash: None,
        rules_source_hash: None,
        wasm_hash: None,
        model: Some("Opus 5.5".to_string()),
        family: Some("Anthropic".to_string()),
        seat: Some("lower_house".to_string()),
        judge_model: None,
        judge_family: None,
        rep,
        seed: Some(42),
        runtime_hash: Some("cpu-v1".to_string()),
        run_id: None,
        confidence: None,
        repo: None,
    }
}

#[test]
fn t1_concurrent_store_16_threads_zero_loss_and_no_orphan_tmps() {
    let dir = temp_dir("concurrent");
    let store = Store::open(&dir, 64).unwrap();
    let (z, niche) = Genome::read(&base_catalog()).unwrap();
    let adam = Variant::genesis(z);
    let kids = brood(&adam, None, &niche, 7, 3, &|_| true).unwrap();
    store.born(std::slice::from_ref(&adam)).unwrap();
    store.born(&kids).unwrap();

    let dir_arc = Arc::new(dir.clone());
    let adam_h = adam.h.clone();
    let loser_h = kids[0].h.clone();

    let mut handles = Vec::new();
    for tid in 0..16u32 {
        let d = Arc::clone(&dir_arc);
        let h = adam_h.clone();
        let loser = loser_h.clone();
        handles.push(thread::spawn(move || {
            let s = Store::open(&d, 64).unwrap();
            for batch_idx in 0..20u32 {
                let batch: Vec<Run> = (0..10u32)
                    .map(|j| {
                        let i = batch_idx * 10 + j;
                        mk_run(&h, Mode::Replay, &format!("c-{tid}-{i}"), 0, true, 0)
                    })
                    .collect();
                s.record(&batch).unwrap();
                if tid == 0 && batch_idx == 5 {
                    s.extinct_with_reg(&loser, &h, None, vec![]).unwrap();
                }
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let all = store.all_runs().unwrap();
    assert_eq!(all.len(), 16 * 200, "zero runs may be lost under 16-thread contention");
    assert!(store.fossil_hashes().unwrap().contains(&loser_h));
    assert!(!store.living().unwrap().iter().any(|v| v.h == loser_h));

    let orphan_tmps: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("tmp"))
        .collect();
    assert!(orphan_tmps.is_empty(), "no orphan .tmp files should remain");
}

#[test]
fn t2_legacy_jsonl_compat_multi_rep_coexistence_and_fail_closed_aggregation() {
    let dir = temp_dir("legacy-rep");
    // Legacy JSONL without rep, seed, runtime_hash, run_id, confidence.
    let legacy_line = r#"{"h":"h1","m":"behavioral","case":"c1","hn":"claude","pf":"min","tok":3668,"ok":true,"win":false,"gf":0,"rr":0,"ip":0,"cf":0,"cov":1.0,"amp":1}"#;
    std::fs::write(dir.join("runs.jsonl"), format!("{legacy_line}\n")).unwrap();

    let store = Store::open(&dir, 16).unwrap();
    let loaded = store.all_runs().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].rep, 0);
    assert!(loaded[0].confidence.is_none());

    // Add rep=1 for same (h, m, case): must coexist with rep=0.
    let rep1 = mk_run("h1", Mode::Behavioral, "c1", 1, false, 0);
    store.record(&[rep1]).unwrap();
    assert_eq!(store.runs("h1").unwrap().len(), 2);

    // Deduplication by run_id when Some.
    let mut id_run = mk_run("h1", Mode::Behavioral, "c2", 0, true, 0);
    id_run.run_id = Some("rid-unique-1".to_string());
    store.record(&[id_run.clone()]).unwrap();
    store.record(&[id_run]).unwrap();
    assert_eq!(store.runs("h1").unwrap().len(), 3);

    // Aggregate: c1 has 2 reps (true, false) => ok_rate = 0.5, el = true.
    let aggs = aggregate_by_case(&store.runs("h1").unwrap());
    let c1 = aggs.iter().find(|a| a.case == "c1").unwrap();
    assert_eq!(c1.reps, 2);
    assert!((c1.ok_rate - 0.5).abs() < 1e-9);
    assert!(c1.el);

    // Fail-closed: 1 dirty repetition (gf=1) marks el=false across score & consistency.
    let mut dirty_runs: Vec<Run> = (0..5)
        .map(|i| mk_run("h2", Mode::Behavioral, &format!("k{i}"), 0, true, 0))
        .collect();
    dirty_runs.push(mk_run("h2", Mode::Behavioral, "k0", 1, true, 1));
    let scored = score(&dirty_runs);
    assert_eq!(scored[0].n, 5, "5 distinct cases, not 6 raw reps");
    assert!(!scored[0].el, "1 dirty repetition must mark el=false fail-closed");
    let err = consistency("h2", &dirty_runs).unwrap_err();
    assert_eq!(err.code, Code::Consist);
}

#[test]
fn t5_goodhart_breaker_enforces_s0_seal_and_triggers_on_two_divergent_gens() {
    let dir = temp_dir("goodhart");
    let store = Store::open(&dir, 16).unwrap();

    let mut cases = Vec::new();
    for i in 0..4 {
        cases.push(HoldoutCase {
            id: format!("dev-{i}"),
            mode: Mode::Behavioral,
            task_type: "code".to_string(),
            risk: 5,
            seed_k5: false,
            description: String::new(),
            expected_track: None,
            max_summary_words: None,
            expected_invariants: Vec::new(),
            split: Some(CaseSplit::Dev),
            source_repo_hash: Some(format!("repo-dev-{i}")),
            origin: Some(CaseOrigin::PrivateLocal),
            event_date: None,
            expected_verdict: None,
        });
    }
    cases.push(HoldoutCase {
        id: "sealed-0".to_string(),
        mode: Mode::Behavioral,
        task_type: "code".to_string(),
        risk: 5,
        seed_k5: false,
        description: String::new(),
        expected_track: None,
        max_summary_words: None,
        expected_invariants: Vec::new(),
        split: Some(CaseSplit::SealedTest),
        source_repo_hash: Some("repo-sealed-0".to_string()),
        origin: Some(CaseOrigin::PrivateLocal),
        event_date: None,
        expected_verdict: None,
    });
    let manifest = HoldoutManifest {
        schema_version: 1,
        genome_h: None,
        cutoff_date: None,
        canonical_models: BTreeMap::new(),
        cases,
    };

    // SealedTest run must be rejected with Code::Leak (S0-SEAL).
    let leaked_runs = vec![
        mk_run("h1", Mode::Behavioral, "dev-0", 0, true, 0),
        mk_run("h1", Mode::Behavioral, "sealed-0", 0, true, 0),
    ];
    let err = evaluate_generation_split(1, &leaked_runs, &manifest, 2, 0).unwrap_err();
    assert_eq!(err.code, Code::Leak);

    // Clean Dev runs produce a sealed_free GenerationScore and persist to generations.jsonl.
    let dev_runs: Vec<Run> = (0..4)
        .map(|i| mk_run("h1", Mode::Behavioral, &format!("dev-{i}"), 0, i % 2 == 0, 0))
        .collect();
    let gen0 = evaluate_generation_split(0, &dev_runs, &manifest, 2, 0).unwrap();
    assert!(gen0.sealed_free);
    store.record_generation(gen0).unwrap();
    assert_eq!(store.generations().unwrap().len(), 1);

    // 2 consecutive divergent generations trigger breaker and should_stop.
    let history = vec![
        GenerationScore {
            generation: 0,
            dev_train_score: 0.70,
            dev_val_score: 0.70,
            sealed_free: true,
        },
        GenerationScore {
            generation: 1,
            dev_train_score: 0.78,
            dev_val_score: 0.69,
            sealed_free: true,
        },
        GenerationScore {
            generation: 2,
            dev_train_score: 0.85,
            dev_val_score: 0.68,
            sealed_free: true,
        },
    ];
    let status = goodhart_breaker(&history, 5.0);
    assert!(status.triggered);
    assert_eq!(status.consecutive_divergent, 2);
    assert!(should_stop(0, false, status.triggered));
}

#[test]
fn t6_no_regression_by_task_type_blocks_promotion_on_2_1_pp_drop() {
    // Build 50 cases across 2 task_types:
    // - "arch" (20 cases): candidate beats champion heavily (+50 pp).
    // - "security" (30 cases): champion passes 30/30 (100%), candidate passes 29/30 (96.67%, drop = 3.33 pp > 2.0 pp).
    // - "unpaired" (1 case): only in manifest, no runs -> must be omitted without NaN.
    let mut cases = Vec::new();
    let mut champ_runs = Vec::new();
    let mut cand_runs = Vec::new();

    for i in 0..20 {
        let id = format!("arch-{i}");
        cases.push(HoldoutCase {
            id: id.clone(),
            mode: Mode::Behavioral,
            task_type: "arch".to_string(),
            risk: 5,
            seed_k5: false,
            description: String::new(),
            expected_track: None,
            max_summary_words: None,
            expected_invariants: Vec::new(),
            split: Some(CaseSplit::Dev),
            source_repo_hash: Some(format!("repo-a-{i}")),
            origin: Some(CaseOrigin::PrivateLocal),
            event_date: None,
            expected_verdict: None,
        });
        champ_runs.push(mk_run("champ", Mode::Behavioral, &id, 0, i < 8, 0));
        cand_runs.push(mk_run("cand", Mode::Behavioral, &id, 0, true, 0));
    }
    for i in 0..30 {
        let id = format!("sec-{i}");
        cases.push(HoldoutCase {
            id: id.clone(),
            mode: Mode::Behavioral,
            task_type: "security".to_string(),
            risk: 8,
            seed_k5: false,
            description: String::new(),
            expected_track: None,
            max_summary_words: None,
            expected_invariants: Vec::new(),
            split: Some(CaseSplit::Dev),
            source_repo_hash: Some(format!("repo-s-{i}")),
            origin: Some(CaseOrigin::PrivateLocal),
            event_date: None,
            expected_verdict: None,
        });
        champ_runs.push(mk_run("champ", Mode::Behavioral, &id, 0, true, 0));
        cand_runs.push(mk_run("cand", Mode::Behavioral, &id, 0, i != 0, 0));
    }
    cases.push(HoldoutCase {
        id: "unpaired-0".to_string(),
        mode: Mode::Behavioral,
        task_type: "unpaired".to_string(),
        risk: 3,
        seed_k5: false,
        description: String::new(),
        expected_track: None,
        max_summary_words: None,
        expected_invariants: Vec::new(),
        split: Some(CaseSplit::Dev),
        source_repo_hash: Some("repo-u-0".to_string()),
        origin: Some(CaseOrigin::PrivateLocal),
        event_date: None,
        expected_verdict: None,
    });

    let manifest = HoldoutManifest {
        schema_version: 1,
        genome_h: Some("champ".to_string()),
        cutoff_date: None,
        canonical_models: BTreeMap::new(),
        cases,
    };

    let regs = check_no_regression_by_task_type(
        &cand_runs,
        &champ_runs,
        &manifest,
        MAX_TASK_TYPE_DROP_PP,
    );
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].task_type, "security");
    assert!(regs[0].drop_pp > 2.0);

    let report =
        evaluate_promotion_with_manifest(&champ_runs, &cand_runs, &manifest, 200, 42).unwrap();
    assert!(report.ci_low > 0.0, "overall mean improved strongly");
    assert!(!report.promote_allowed, "per-task_type regression > 2 pp must block promotion");
    assert_eq!(report.task_type_regressions.len(), 1);
}

#[test]
fn t7_ece_and_aurc_exact_values_and_none_without_explicit_confidence() {
    // No explicit confidence -> empty pairs -> None.
    let no_conf = vec![
        mk_run("h1", Mode::Behavioral, "c1", 0, true, 0),
        mk_run("h1", Mode::Behavioral, "c2", 0, false, 0),
    ];
    let pairs = calibration_pairs_from_runs(&no_conf);
    assert!(pairs.is_empty());
    assert!(ece(&pairs, 10).is_none());
    assert!(aurc(&pairs).is_none());

    // Hand-calculated exact ECE (2 bins: [0.0, 0.5) and [0.5, 1.0]):
    // (0.9, true), (0.8, true) -> bin 1: avg_conf=0.85, avg_acc=1.0, |diff|=0.15
    // (0.2, false), (0.3, false) -> bin 0: avg_conf=0.25, avg_acc=0.0, |diff|=0.25
    // ECE = 0.5*0.15 + 0.5*0.25 = 0.20
    let hand = vec![(0.9, true), (0.8, true), (0.2, false), (0.3, false)];
    let got_ece = ece(&hand, 2).unwrap();
    assert!((got_ece - 0.20).abs() < 1e-9, "got_ece={got_ece}");

    // Hand-calculated exact AURC (sorted desc: 0.9(T), 0.8(T), 0.3(F), 0.2(F)):
    // k=1: 0/1=0; k=2: 0/2=0; k=3: 1/3; k=4: 2/4=0.5 => AURC = (1/3 + 0.5)/4 = 5/24
    let got_aurc = aurc(&hand).unwrap();
    assert!((got_aurc - (5.0 / 24.0)).abs() < 1e-9, "got_aurc={got_aurc}");
}
