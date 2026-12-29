use std::fs;
use std::path::PathBuf;

use parlamento::baml_client::types::{
    BillDraft, RiskObjection, SenateReview, TaskProposal, Verdict,
};
use parlamento::core::chambers::{Chamber, Committee, Track};
use parlamento::core::evals::{
    hash_project, EvalOutcome, PreferenceRule, PreferenceScope, PromulgatedKind, TrackFit,
    UserFeedback, UserPreferences, EVAL_SCHEMA_VERSION,
};
use parlamento::core::workflow::{
    accept_lower_house, accept_senate, context, digest, record_guard,
};
use parlamento::interfaces::service::prepare;
use parlamento::output::promulgate::{PromulgatedFile, PromulgationReport};
use parlamento::workspace::evals_store::{
    append_eval_record, build_eval_record, load_preferences, promulgated_kinds, read_eval_records,
    resolve_evals_path,
};
use parlamento::workspace::project::{
    record_attempt, record_parse_failure, record_rule_rejection, start_session, SessionRules,
};
use uuid::Uuid;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("parlamento-evals-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn captures_session_metrics_and_writes_anonymized_jsonl() {
    let project = temp_dir("project");
    let runs = temp_dir("runs");
    fs::write(project.join("README.md"), "# Demo\n").expect("write readme");

    let prompt = "Rediseñar barra lateral con acceso rápido";
    let rules = SessionRules::for_track(Track::Committee, Committee::Ui);
    let mut session = start_session(
        &project.to_string_lossy(),
        prompt,
        &runs.to_string_lossy(),
        rules,
    )
    .expect("start session");

    let artifact = fs::read_to_string(&session.artifact_path).expect("artifact");
    let task = fs::read_to_string(&session.task_path).expect("task");
    let mut receipts = Vec::new();

    // Lower house: 1 parse failure, then valid attempt
    record_attempt(&mut session, Chamber::LowerHouse).expect("attempt 1");
    record_parse_failure(&mut session, Chamber::LowerHouse).expect("parse failure");
    record_attempt(&mut session, Chamber::LowerHouse).expect("attempt 2");

    let lh_ctx = context(Chamber::LowerHouse, Track::Committee, &artifact, &task, &receipts);
    let bill = BillDraft {
        artifact_hash: digest(&artifact),
        context_hash: lh_ctx.hash,
        verdict: Verdict::PASS,
        summary: "Propuesta compacta para barra lateral.".into(),
        findings: vec![],
        tasks: vec![TaskProposal {
            task_id: "T1".into(),
            title: "Actualizar navegación".into(),
            deliverable: "Barra lateral con acceso rápido".into(),
            dependencies: vec![],
            reversible: true,
            estimated_risk: 4,
            affected_paths: None,
        }],
    };
    receipts.push(
        accept_lower_house(&bill, Track::Committee, 200, &artifact, &task, &receipts)
            .expect("accept lower house"),
    );

    // Senate: 1 constructive vote rejection, then positive silence pass
    record_attempt(&mut session, Chamber::Senate).expect("senate attempt 1");
    record_rule_rejection(
        &mut session,
        Chamber::Senate,
        "Voto constructivo incumplido en T1: todo veto exige constructive_alternative",
    )
    .expect("constructive vote rejection");
    record_attempt(&mut session, Chamber::Senate).expect("senate attempt 2");

    let senate_ctx = context(Chamber::Senate, Track::Committee, &artifact, &task, &receipts);
    let review = SenateReview {
        artifact_hash: digest(&artifact),
        context_hash: senate_ctx.hash,
        verdict: Verdict::PASS,
        summary: "Riesgo bajo y reversible.".into(),
        findings: vec![],
        objections: vec![RiskObjection {
            task_id: "T1".into(),
            probability: 2,
            impact: 3,
            defect: "Ajuste menor de CSS".into(),
            constructive_alternative: String::new(),
            unblock_criteria: String::new(),
        }],
    };
    receipts.push(
        accept_senate(&review, Track::Committee, 200, &artifact, &task, &receipts)
            .expect("accept senate"),
    );

    // Guard blocks with 1 finding
    record_attempt(&mut session, Chamber::Guard).expect("guard attempt");
    receipts.push(
        record_guard(
            Track::Committee,
            &artifact,
            &task,
            &receipts,
            &["SECRET .env: archivo sensible por nombre".into()],
        )
        .expect("record guard"),
    );

    let report = PromulgationReport {
        dry_run: false,
        track: Track::Committee,
        adr_created: false,
        files: vec![
            PromulgatedFile {
                kind: "plan".into(),
                path: "docs/plans/001-barra.md".into(),
                mode: "create".into(),
            },
            PromulgatedFile {
                kind: "adr_index".into(),
                path: "docs/adr/README.md".into(),
                mode: "update".into(),
            },
        ],
        options: Vec::new(),
        chosen_option: None,
        receipt: None,
        publish_with: None,
    };
    assert_eq!(promulgated_kinds(&report), vec![PromulgatedKind::Plan]);

    let record = build_eval_record(
        &session,
        &receipts,
        &artifact,
        &task,
        EvalOutcome::BlockedByGuard,
        Vec::new(),
        Some(UserFeedback {
            rating: Some(4),
            track_fit: Some(TrackFit::TooHeavy),
            note: Some("Con fast_track bastaba".into()),
        }),
        "2026-11-28T18:45:00Z".into(),
    )
    .expect("build eval record");

    let evals_path = resolve_evals_path(std::path::Path::new(&session.directory));
    assert_eq!(evals_path, runs.join("evals.jsonl"));
    append_eval_record(&evals_path, &record).expect("append eval record");

    let raw_jsonl = fs::read_to_string(&evals_path).expect("read raw jsonl");
    assert!(!raw_jsonl.contains(&session.project_path));
    assert!(!raw_jsonl.contains(prompt));

    let records = read_eval_records(&evals_path).expect("read eval records");
    assert_eq!(records.len(), 1);
    let saved = &records[0];
    assert_eq!(saved.project_hash, hash_project(&session.project_path));
    assert_eq!(saved.outcome, EvalOutcome::BlockedByGuard);
    assert_eq!(saved.rules.constructive_vote_rejections, 1);
    assert_eq!(saved.rules.guard_findings_count, 1);
    assert!(saved.rules.positive_silence);

    let lh = saved
        .chambers
        .iter()
        .find(|item| item.chamber == Chamber::LowerHouse)
        .expect("lower house eval");
    assert_eq!(lh.attempts, 2);
    assert_eq!(lh.parse_failures, 1);

    let senate = saved
        .chambers
        .iter()
        .find(|item| item.chamber == Chamber::Senate)
        .expect("senate eval");
    assert_eq!(senate.attempts, 2);
    assert_eq!(senate.rule_rejections, 1);
    assert_eq!(senate.max_risk_score, Some(6));

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

#[test]
fn prepare_injects_preferences_only_in_lower_house_and_president_never_senate_or_guard() {
    let project = temp_dir("prefs-project");
    let runs = temp_dir("prefs-runs");
    fs::write(project.join("README.md"), "# Demo\n").expect("write readme");

    let rules = SessionRules::for_track(Track::PlenaryColosseum, Committee::None);
    let session = start_session(
        &project.to_string_lossy(),
        "Objetivo: Definir estrategia de caché local\nIntocable: sin red\nLibre: algoritmo\nVara: pruebas verdes\nEntrega: plan",
        &runs.to_string_lossy(),
        rules,
    )
    .expect("start session");

    let project_hash = hash_project(&session.project_path);
    let other_hash = hash_project("C:/proyectos/otro-proyecto");
    let global_rule = "Preferir soluciones locales sin APIs pagas";
    let project_rule = "Evitar dependencias externas nuevas en caché";
    let other_rule = "Regla exclusiva de otro proyecto";

    let prefs = UserPreferences {
        schema_version: EVAL_SCHEMA_VERSION,
        rules: vec![
            PreferenceRule {
                id: "local-only".into(),
                scope: PreferenceScope::Global,
                rule: global_rule.into(),
                approved_at: "2026-11-28".into(),
            },
            PreferenceRule {
                id: "proj-cache".into(),
                scope: PreferenceScope::ProjectHash(project_hash),
                rule: project_rule.into(),
                approved_at: "2026-11-28".into(),
            },
            PreferenceRule {
                id: "other-only".into(),
                scope: PreferenceScope::ProjectHash(other_hash),
                rule: other_rule.into(),
                approved_at: "2026-11-28".into(),
            },
        ],
    };
    let prefs_path = runs.join("preferences.json");
    fs::write(
        &prefs_path,
        serde_json::to_string_pretty(&prefs).expect("serialize prefs"),
    )
    .expect("write prefs");

    let lh = prepare(&session, "lower_house", &[]).expect("prepare lower_house");
    let lh_json = serde_json::to_string(&lh.request).expect("lh json");
    assert_eq!(lh.applied_preferences, vec!["local-only", "proj-cache"]);
    assert!(lh_json.contains(global_rule));
    assert!(lh_json.contains(project_rule));
    assert!(!lh_json.contains(other_rule));

    let pres = prepare(&session, "president", &[]).expect("prepare president");
    let pres_json = serde_json::to_string(&pres.request).expect("president json");
    assert_eq!(pres.applied_preferences, vec!["local-only", "proj-cache"]);
    assert!(pres_json.contains(global_rule));
    assert!(pres_json.contains(project_rule));
    assert!(!pres_json.contains(other_rule));

    let senate = prepare(&session, "senate", &[]).expect("prepare senate");
    let senate_json = serde_json::to_string(&senate.request).expect("senate json");
    assert!(senate.applied_preferences.is_empty());
    assert!(!senate_json.contains(global_rule));
    assert!(!senate_json.contains(project_rule));
    assert!(!senate_json.contains("Preferencias aprobadas del usuario"));

    let budget = prepare(&session, "budget", &[]).expect("prepare budget");
    let budget_json = serde_json::to_string(&budget.request).expect("budget json");
    assert!(budget.applied_preferences.is_empty());
    assert!(!budget_json.contains(global_rule));
    assert!(!budget_json.contains(project_rule));

    assert!(prepare(&session, "guard", &[]).is_err());

    // Guard check: preferences.json with a secret must fail validation on load.
    let bad_prefs_path = runs.join("bad-preferences.json");
    let bad_prefs = UserPreferences {
        schema_version: EVAL_SCHEMA_VERSION,
        rules: vec![PreferenceRule {
            id: "bad".into(),
            scope: PreferenceScope::Global,
            rule: concat!("Usar clave gh", "p_1234567890abcdef").into(),
            approved_at: "2026-11-28".into(),
        }],
    };
    fs::write(
        &bad_prefs_path,
        serde_json::to_string_pretty(&bad_prefs).expect("serialize bad prefs"),
    )
    .expect("write bad prefs");
    assert!(load_preferences(&bad_prefs_path).is_err());

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}
