use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use darwin_core::archive::MapElitesArchive;
use darwin_core::budget::Mode;
use darwin_core::fitness::{Fitness, Run};
use darwin_core::gates::{
    check_plan14_gate, check_plan14_gate_with_manifest, cluster_bootstrap_ci,
    evaluate_promotion_with_manifest, CLUSTER_BOOTSTRAP_MIN_CLUSTERS,
};
use darwin_core::genome::{Genome, Seat};
use darwin_core::genome_v2::{export_gbnf, AgentGenome};
use darwin_core::holdout::{CaseOrigin, CaseSplit, HoldoutCase, HoldoutManifest};
use darwin_core::mutate::{Op, Variant};
use darwin_core::store::{Fossil, GuardReject, RejectReason};
use darwin_core::surrogate::{
    extract_cultural_signals, genome_features_with_context, group_kfold_cv_cultural,
    propose_guided, ContextualBandit, FeatureRow, LinearStumpBaseline, Surrogate, FEATURE_DIM,
};
use darwin_core::trajectory::{
    format_dpo_records, format_sft_records, partition_trajectories, validate_disjoint_partitions,
    TrajectoryOutcome, TrajectoryPair, TrajectoryPartitions, SEALED_TEST_MIN_REPOS,
};
use darwin_core::Code;

fn make_run(h: &str, mode: Mode, case: &str, ok: bool, win: bool) -> Run {
    Run {
        h: h.to_string(),
        m: mode,
        case: case.to_string(),
        hn: "claude".to_string(),
        pf: "min".to_string(),
        tok: 3668,
        ok,
        win,
        gf: 0,
        rr: 0,
        ip: 0,
        cf: 0,
        graph_hash: None,
        rules_source_hash: None,
        wasm_hash: None,
        model: None,
        family: None,
        seat: None,
        cov: if ok { 1.0 } else { 0.0 },
        amp: 1,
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

fn sample_genome() -> AgentGenome {
    let mut seats = BTreeMap::new();
    seats.insert(
        "lower_house".to_string(),
        Seat {
            harness: "claude".to_string(),
            model: "Opus 5.5".to_string(),
            family: "Anthropic".to_string(),
        },
    );
    seats.insert(
        "senate".to_string(),
        Seat {
            harness: "antigravity".to_string(),
            model: "Gemini 4 Neon".to_string(),
            family: "Google".to_string(),
        },
    );
    seats.insert(
        "budget".to_string(),
        Seat {
            harness: "antigravity".to_string(),
            model: "Gemini 4 Neon".to_string(),
            family: "Google".to_string(),
        },
    );
    seats.insert(
        "president".to_string(),
        Seat {
            harness: "antigravity".to_string(),
            model: "Gemini 4 Carbon".to_string(),
            family: "Google".to_string(),
        },
    );
    let mut expr = BTreeMap::new();
    expr.insert("logic-colosseum".to_string(), BTreeSet::from(["senate".to_string()]));
    AgentGenome::from_v1(Genome { seats, expr })
}

#[test]
fn l0_02_and_l0_06_fallback_hashes_and_synthetic_isolation() {
    // 13 fallback "case:*" repos must NOT satisfy SEALED_TEST_MIN_REPOS.
    let fallback_pairs: Vec<TrajectoryPair> = (0..15)
        .map(|i| TrajectoryPair {
            agent_schema: "parlamento-v2".to_string(),
            case_id: Some(format!("beh-{i}")),
            source_repo_hash: format!("case:{i:016x}"),
            genome_before: "p0".to_string(),
            diff_op: "flip".to_string(),
            genome_after: format!("g{i}"),
            fitness_delta: 0.1,
            outcome: TrajectoryOutcome::Winner,
        })
        .collect();
    let err = partition_trajectories(&fallback_pairs, 42).unwrap_err();
    assert_eq!(err.code, Code::Case);

    // 14 real repos + 5 synthetic:* pairs -> synthetic confined strictly to dev_train.
    let mut pairs: Vec<TrajectoryPair> = (0..14)
        .map(|i| TrajectoryPair {
            agent_schema: "parlamento-v2".to_string(),
            case_id: Some(format!("real-{i}")),
            source_repo_hash: format!("repo_real_{i:02}"),
            genome_before: "p0".to_string(),
            diff_op: "flip".to_string(),
            genome_after: format!("g{i}"),
            fitness_delta: 0.2,
            outcome: TrajectoryOutcome::Winner,
        })
        .collect();
    for s in 0..5 {
        pairs.push(TrajectoryPair {
            agent_schema: "parlamento-v2".to_string(),
            case_id: Some(format!("synthetic:s{s}")),
            source_repo_hash: format!("synthetic:seed_{s}"),
            genome_before: "p0".to_string(),
            diff_op: "swap".to_string(),
            genome_after: format!("gs{s}"),
            fitness_delta: -0.1,
            outcome: TrajectoryOutcome::Fossil,
        });
    }
    let parts = partition_trajectories(&pairs, 7).unwrap();
    assert!(parts.sealed_test.len() >= SEALED_TEST_MIN_REPOS);
    assert!(parts
        .dev_cal
        .iter()
        .chain(parts.dev_select.iter())
        .chain(parts.sealed_test.iter())
        .all(|p| !p.source_repo_hash.starts_with("synthetic:")));
    assert!(parts
        .dev_train
        .iter()
        .any(|p| p.source_repo_hash.starts_with("synthetic:")));

    // Injecting synthetic into sealed_test must fail with Code::Leak.
    let mut tainted = TrajectoryPartitions::default();
    tainted.sealed_test.push(pairs.last().unwrap().clone());
    assert_eq!(
        validate_disjoint_partitions(&tainted, false).unwrap_err().code,
        Code::Leak
    );
}

#[test]
fn l0_06_fail_closed_synthetic_and_unknown_cases_never_open_gates() {
    // 250 synthetic behavioral runs -> gate must stay closed (E_CONSIST / ready=false).
    let synth_runs: Vec<Run> = (0..250)
        .map(|i| make_run("h1", Mode::Behavioral, &format!("synthetic:c{i}"), i % 2 == 0, i % 3 == 0))
        .collect();
    let status = check_plan14_gate(&synth_runs);
    assert!(!status.ready);
    assert_eq!(status.behavioral_clean_runs, 0);

    // Fail-closed against HoldoutManifest: case_id absent from manifest is excluded.
    let manifest = HoldoutManifest {
        schema_version: 1,
        genome_h: Some("g0".to_string()),
        cutoff_date: Some("2026-01-01".to_string()),
        canonical_models: BTreeMap::new(),
        cases: vec![HoldoutCase {
            id: "real-known-1".to_string(),
            mode: Mode::Behavioral,
            task_type: "security".to_string(),
            risk: 10,
            seed_k5: true,
            description: "known real case".to_string(),
            expected_track: None,
            max_summary_words: None,
            expected_invariants: vec![],
            split: Some(CaseSplit::Dev),
            source_repo_hash: Some("repo_a".to_string()),
            origin: Some(CaseOrigin::PrivateLocal),
            event_date: None,
            expected_verdict: None,
        }],
    };
    let unknown_runs: Vec<Run> = (0..250)
        .map(|i| make_run("h1", Mode::Behavioral, &format!("unlisted-case-{i}"), i % 2 == 0, false))
        .collect();
    let fc_status = check_plan14_gate_with_manifest(&unknown_runs, &manifest);
    assert!(!fc_status.ready);
    assert_eq!(fc_status.behavioral_clean_runs, 0);

    let promo = evaluate_promotion_with_manifest(&unknown_runs, &unknown_runs, &manifest, 50, 1).unwrap();
    assert!(!promo.promote_allowed);
    assert_eq!(promo.case_count, 0);
}

#[test]
fn l0_03_l0_05_sft_dpo_cluster_bootstrap_and_qd_score() {
    let pairs = vec![
        TrajectoryPair {
            agent_schema: "parlamento-v2".to_string(),
            case_id: Some("c1".to_string()),
            source_repo_hash: "repo_1".to_string(),
            genome_before: "p0".to_string(),
            diff_op: "flip".to_string(),
            genome_after: "w1".to_string(),
            fitness_delta: 0.25,
            outcome: TrajectoryOutcome::Winner,
        },
        TrajectoryPair {
            agent_schema: "parlamento-v2".to_string(),
            case_id: Some("c1".to_string()),
            source_repo_hash: "repo_1".to_string(),
            genome_before: "p0".to_string(),
            diff_op: "swap".to_string(),
            genome_after: "f1".to_string(),
            fitness_delta: -0.15,
            outcome: TrajectoryOutcome::Fossil,
        },
    ];
    let cells = BTreeMap::from([("p0".to_string(), 10u8), ("w1".to_string(), 12u8)]);
    let rejs = BTreeMap::from([("f1".to_string(), 2u32)]);
    let sft = format_sft_records(&pairs, &cells, &rejs).unwrap();
    let dpo = format_dpo_records(&pairs, &cells, &rejs).unwrap();
    assert_eq!(sft.len(), 1);
    assert_eq!(dpo.len(), 1);
    assert_eq!(dpo[0].guard_rejects, 2);

    // Cluster bootstrap: < 3 clusters -> has_signal = false.
    let small = cluster_bootstrap_ci(&[("r1", 0.2), ("r2", 0.3)], 100, 42).unwrap();
    assert_eq!(small.distinct_clusters, 2);
    assert!(!small.has_signal);

    // >= 3 positive clusters -> has_signal = true and ci_low > 0.
    let good = cluster_bootstrap_ci(
        &[("r1", 0.2), ("r1", 0.25), ("r2", 0.3), ("r3", 0.15), ("r4", 0.4)],
        200,
        42,
    )
    .unwrap();
    assert!(good.distinct_clusters >= CLUSTER_BOOTSTRAP_MIN_CLUSTERS);
    assert!(good.has_signal);
    assert!(good.ci_low > 0.0);

    // Archive QD-score > 0 when an eligible elite is inserted.
    let mut archive = MapElitesArchive::default();
    let g = sample_genome();
    let f = Fitness {
        h: g.hash(),
        n: 1,
        el: true,
        has_behavioral: false,
        a: 1.0,
        cov: 0.8,
        w: 0.5,
        ef: 0.9,
        amp: 1.0,
        tok: 0.0,
    };
    archive.insert_behavioral(g, f);
    assert!(archive.qd_score() > 0.5);
    assert!((archive.summary().qd_score - archive.qd_score()).abs() < 1e-9);
}

#[test]
fn l0_04_l1_01_l1_02_cultural_inheritance_parity_oof_and_replay_gate() {
    let g = sample_genome();
    let v_win = Variant {
        h: g.hash(),
        p: vec!["root".to_string()],
        g: 2,
        o: vec![Op::Flip {
            s: "logic-colosseum".to_string(),
            c: "senate".to_string(),
        }],
        z: g.to_v1(),
    };
    let v_dead = Variant {
        h: "dead_hash".to_string(),
        p: vec!["root".to_string()],
        g: 2,
        o: vec![Op::Swap {
            a: "lower_house".to_string(),
            b: "senate".to_string(),
        }],
        z: g.to_v1(),
    };
    let fossil = Fossil {
        v: v_dead.clone(),
        by: v_win.h.clone(),
        f: None,
        reg: vec![],
    };
    let reject = GuardReject {
        h: "sealed_hash".to_string(),
        parent_id: Some("sealed_parent".to_string()),
        reason: RejectReason::RegressionEl,
        at: Some("select".to_string()),
        rejected_diff: "[]".to_string(),
    };
    let runs = vec![
        make_run(&v_win.h, Mode::Replay, "dev-1", true, false),
        make_run("sealed_hash", Mode::Behavioral, "sealed-1", false, false),
    ];
    let sealed_cases = BTreeSet::from(["sealed-1".to_string()]);
    let archive = MapElitesArchive::default();
    let cultural = extract_cultural_signals(
        &[v_win.clone()],
        &[fossil],
        &[reject],
        &archive,
        &sealed_cases,
        &runs,
        vec![],
    );
    // Sealed reject must never leak into ancestor_death_rate.
    assert!(!cultural.ancestor_death_rate.contains_key("sealed_parent"));
    assert_eq!(cultural.op_death_rate.get("swap").copied(), Some(1.0));
    assert_eq!(cultural.op_death_rate.get("flip").copied(), Some(0.0));

    // L0-04: exact column-for-column parity between FeatureRow::to_vec() and genome_features_with_context().
    let prior = cultural.prior_death_rate("flip", Some("root"));
    let row = FeatureRow {
        agent: "parlamento".to_string(),
        h: v_win.h.clone(),
        case_id: "dev-1".to_string(),
        mode: Mode::Behavioral,
        generation: 2,
        operator: "flip".to_string(),
        parent_count: 1,
        seat_diversity: 0.5,
        active_defaults: 1,
        risk_hint: 0.4,
        el: true,
        a: 1.0,
        w: 1.0,
        cov: 1.0,
        tok: 3668,
        guard_reject_count: 0,
        reject_by_reason: BTreeMap::new(),
        prior_death_rate: prior,
        source_repo_hash: Some("repo_1".to_string()),
    };
    let serve_vec = genome_features_with_context(&g, 2, "flip", 1, 0.4, prior);
    assert_eq!(row.to_vec().len(), FEATURE_DIM);
    assert_eq!(row.to_vec(), serve_vec);

    // L1-01: propose_guided still enforces E_CONSIST on replay-only runs even with cultural signals.
    let bandit = ContextualBandit::default();
    let t0 = Instant::now();
    let _pred = bandit.predict(&serve_vec);
    assert!(t0.elapsed().as_millis() < 50);
    let err = propose_guided(&runs, &bandit, vec![(g.clone(), serve_vec)], 1, 0.15, 7).unwrap_err();
    assert_eq!(err.code, Code::Consist);

    // L1-02: strictly out-of-fold repo-grouped CV with & without cultural signals.
    let mut cv_rows = Vec::new();
    for i in 0..12 {
        let is_bad_op = i % 2 == 0;
        cv_rows.push(FeatureRow {
            agent: "parlamento".to_string(),
            h: format!("h{i}"),
            case_id: format!("c{i}"),
            mode: Mode::Behavioral,
            generation: 1,
            operator: if is_bad_op { "swap".into() } else { "flip".into() },
            parent_count: 1,
            seat_diversity: 0.5,
            active_defaults: 1,
            risk_hint: 0.3,
            el: !is_bad_op,
            a: if is_bad_op { 0.0 } else { 1.0 },
            w: if is_bad_op { 0.0 } else { 1.0 },
            cov: 1.0,
            tok: 3668,
            guard_reject_count: if is_bad_op { 1 } else { 0 },
            reject_by_reason: BTreeMap::new(),
            prior_death_rate: 0.0,
            source_repo_hash: Some(format!("repo_{}", i % 4)),
        });
    }
    let m_cult = group_kfold_cv_cultural::<ContextualBandit>(&cv_rows, 4, true).unwrap();
    let m_base = group_kfold_cv_cultural::<LinearStumpBaseline>(&cv_rows, 4, false).unwrap();
    assert!(m_cult.el_accuracy >= 0.5);
    assert_eq!(m_cult.folds, 4);
    assert_eq!(m_base.folds, 4);
}

#[test]
fn l2_01_export_gbnf_matches_agent_genome_schema() {
    let gbnf = export_gbnf();
    assert!(gbnf.contains("root ::="));
    assert!(gbnf.contains("\"\\\"lower_house\\\"\""));
    assert!(gbnf.contains("\"\\\"senate\\\"\""));
    assert!(gbnf.contains("\"\\\"budget\\\"\""));
    assert!(gbnf.contains("\"\\\"president\\\"\""));
    assert!(gbnf.contains("critique ::="));
    assert!(gbnf.contains("unit-float ::="));
}
