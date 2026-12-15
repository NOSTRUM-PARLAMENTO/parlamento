use parlamento::baml_client::sync_client::B;
use parlamento::baml_client::types::{
    AdrProposal, BillDraft, BudgetAction, BudgetDecision, BudgetReview, HumanBrief,
    PresidentialDecree, RiskObjection, SenateReview, TaskProposal, Verdict,
};
use parlamento::core::chambers::{classify_track, Chamber, Committee, Track};
use parlamento::core::workflow::{
    accept_budget, accept_lower_house, accept_president, accept_senate, assert_chamber,
    chamber_spec, context, digest, load_skills, record_guard, status, Receipt,
    DEFAULT_SUMMARY_MAX_WORDS,
};

const TASK: &str = "Definir arquitectura de pagos";
const ARTIFACT: &str = "expediente base";

fn sample_task(reversible: bool, risk: i64) -> TaskProposal {
    TaskProposal {
        task_id: "T-1".into(),
        title: "Crear interfaz de pasarela".into(),
        deliverable: "Modulo aislado con pruebas".into(),
        dependencies: vec![],
        reversible,
        estimated_risk: risk,
        affected_paths: None,
    }
}

fn bill(track: Track, receipts: &[Receipt]) -> BillDraft {
    BillDraft {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::LowerHouse, track, ARTIFACT, TASK, receipts).hash,
        verdict: Verdict::PASS,
        summary: "Proyecto de ley inicial acotado".into(),
        tasks: vec![sample_task(true, 6)],
        findings: vec![],
    }
}

fn decree(track: Track, receipts: &[Receipt], with_adr: bool) -> PresidentialDecree {
    PresidentialDecree {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::President, track, ARTIFACT, TASK, receipts).hash,
        verdict: Verdict::PASS,
        summary: "Decreto final consolidado".into(),
        accepted_tasks: vec![sample_task(!with_adr, if with_adr { 12 } else { 4 })],
        applied_amendments: vec![],
        residual_risk_score: if with_adr { 8 } else { 4 },
        requires_adr: with_adr,
        adr: if with_adr {
            Some(AdrProposal {
                slug: "pasarela-pagos".into(),
                title: "Aislar pasarela de pagos".into(),
                context: "Evitar acoplamiento con el proveedor actual.".into(),
                thesis: "Adaptador propio con contrato estable.".into(),
                antithesis: "Riesgo de latencia extra si no se cachean tokens.".into(),
                decision: "Usar adaptador con cache en memoria de 5 minutos.".into(),
                positive_consequences: vec!["Cambio de proveedor sin tocar dominio".into()],
                tradeoffs: vec!["Mantenimiento de una capa extra".into()],
                residual_risk_score: 8,
                affected_paths: None,
            })
        } else {
            None
        },
        plan_slug: "pasarela-pagos".into(),
        plan_title: "Plan de pasarela de pagos".into(),
        goals_update: None,
        roadmap_update: None,
        findings: vec![],
        options: None,
        human_brief: if matches!(track, Track::Committee | Track::PlenaryColosseum) || with_adr {
            Some(HumanBrief {
                plain_summary: "Aislamos la pasarela tras un adaptador propio con cache corta para cambiar de proveedor sin reescribir el dominio.".into(),
                top_tradeoffs: vec![
                    "Adaptador propio vs. SDK directo: añade una capa mínima a cambio de portabilidad.".into(),
                ],
                what_you_decide: "Confirmar si el TTL de 5 minutos en memoria cubre tu ventana de cobro (recomendado: sí).".into(),
                ceiling_vs_floor: if track == Track::PlenaryColosseum || with_adr {
                    Some("Piso: adaptador simple para un proveedor. Techo: enrutamiento multi-proveedor con fallback automático.".into())
                } else {
                    None
                },
                next_level_hint: Some("En vez de fijar el proveedor, podrías pedir SLA de cobro y tolerancia a caídas.".into()),
            })
        } else {
            None
        },
    }
}

#[test]
fn chambers_align_with_colosseum_harnesses_and_limits() {
    assert_eq!(chamber_spec(Chamber::LowerHouse).unwrap().model, "Opus 5.5");
    assert_eq!(chamber_spec(Chamber::Senate).unwrap().model, "Gemini 4 Neon");
    assert_eq!(chamber_spec(Chamber::Budget).unwrap().model, "Gemini 4 Neon");
    assert_eq!(
        chamber_spec(Chamber::President).unwrap().model,
        "Gemini 4 Carbon"
    );

    assert!(Track::FastTrack.colosseum_spec().is_none());
    let colosseum = Track::PlenaryColosseum.colosseum_spec().unwrap();
    assert_eq!(colosseum.attack_max_words, 60);
    assert_eq!(colosseum.reply_max_words, 400);
    assert_eq!(colosseum.proposal_max_words, 900);
}

#[test]
fn fast_track_skips_senate_and_budget() {
    let track = classify_track(true, false, false, Committee::None);
    assert_eq!(track, Track::FastTrack);
    assert!(!track.activates_colosseum());

    let mut receipts = Vec::new();
    receipts.push(
        accept_lower_house(
            &bill(track, &receipts),
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );
    let senate_attempt = SenateReview {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
        verdict: Verdict::PASS,
        summary: "Intento indebido".into(),
        objections: vec![],
        findings: vec![],
    };
    assert!(accept_senate(
        &senate_attempt,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts
    )
    .is_err());

    receipts.push(record_guard(track, ARTIFACT, TASK, &receipts, &[]).unwrap());
    receipts.push(
        accept_president(
            &decree(track, &receipts, false),
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );
    let current = status(&receipts, track, ARTIFACT, TASK);
    assert!(current.ready_for_promulgation);
    assert!(!current.publication_authorized);
}

#[test]
fn constructive_veto_and_positive_silence_rules() {
    let track = classify_track(true, false, false, Committee::Tech);
    assert_eq!(track, Track::Committee);

    let mut receipts = Vec::new();
    receipts.push(
        accept_lower_house(
            &bill(track, &receipts),
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );

    let empty_veto = SenateReview {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
        verdict: Verdict::CHANGES_REQUESTED,
        summary: "Rechazo sin alternativa".into(),
        objections: vec![RiskObjection {
            task_id: "T-1".into(),
            probability: 4,
            impact: 4,
            defect: "Falta idempotencia".into(),
            constructive_alternative: "".into(),
            unblock_criteria: "".into(),
        }],
        findings: vec!["Falta idempotencia".into()],
    };
    assert!(accept_senate(
        &empty_veto,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts
    )
    .unwrap_err()
    .contains("Voto constructivo"));

    let low_risk = SenateReview {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
        verdict: Verdict::CHANGES_REQUESTED,
        summary: "Riesgo menor detectado".into(),
        objections: vec![RiskObjection {
            task_id: "T-1".into(),
            probability: 2,
            impact: 3,
            defect: "Log poco detallado".into(),
            constructive_alternative: "Agregar campo request_id".into(),
            unblock_criteria: "Log incluye request_id".into(),
        }],
        findings: vec!["Log poco detallado".into()],
    };
    let senate_receipt = accept_senate(
        &low_risk,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .unwrap();
    assert!(senate_receipt.positive_silence);
    assert_eq!(senate_receipt.verdict, "PASS");
}

#[test]
fn guillotine_caps_plenary_rounds_and_forces_presidential_close() {
    let track = classify_track(false, true, false, Committee::None);
    assert_eq!(track, Track::PlenaryColosseum);
    assert!(track.activates_colosseum());
    assert_eq!(track.max_debate_rounds(), 2);

    let mut receipts = Vec::new();
    receipts.push(
        accept_lower_house(
            &bill(track, &receipts),
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );

    for round in 1..=2 {
        let review = SenateReview {
            artifact_hash: digest(ARTIFACT),
            context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
            verdict: Verdict::CHANGES_REQUESTED,
            summary: format!("Ronda {round} con objecion constructiva"),
            objections: vec![RiskObjection {
                task_id: "T-1".into(),
                probability: 4,
                impact: 4,
                defect: "Sin estrategia de rollback".into(),
                constructive_alternative: "Agregar migracion reversible con feature flag".into(),
                unblock_criteria: "Prueba de rollback en CI".into(),
            }],
            findings: vec!["Sin rollback".into()],
        };
        let accepted = accept_senate(
            &review,
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap();
        assert_eq!(accepted.round, round);
        receipts.push(accepted);
    }

    let round_three = SenateReview {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
        verdict: Verdict::PASS,
        summary: "Ronda extra".into(),
        objections: vec![],
        findings: vec![],
    };
    assert!(accept_senate(
        &round_three,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts
    )
    .unwrap_err()
    .contains("Guillotina"));

    let budget_review = BudgetReview {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::Budget, track, ARTIFACT, TASK, &receipts).hash,
        verdict: Verdict::PASS,
        summary: "Costo dentro del margen".into(),
        decisions: vec![BudgetDecision {
            task_id: "T-1".into(),
            action: BudgetAction::KEEP,
            rationale: "Alto valor".into(),
        }],
        findings: vec![],
    };
    receipts.push(
        accept_budget(
            &budget_review,
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );
    receipts.push(record_guard(track, ARTIFACT, TASK, &receipts, &[]).unwrap());

    assert!(accept_president(
        &decree(track, &receipts, false),
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .is_err());

    let final_receipt = accept_president(
        &decree(track, &receipts, true),
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .unwrap();
    assert!(final_receipt.guillotine_triggered);
    receipts.push(final_receipt);

    let current = status(&receipts, track, ARTIFACT, TASK);
    assert!(current.guillotine_triggered);
    assert!(current.ready_for_promulgation);
}

#[test]
fn word_limit_guillotine_and_unknown_chamber() {
    assert!(assert_chamber("root").is_err());
    assert!(load_skills(&["../private".into()], &[]).is_err());

    let track = Track::FastTrack;
    let mut long_bill = bill(track, &[]);
    long_bill.summary = vec!["palabra"; 205].join(" ");
    assert!(accept_lower_house(&long_bill, track, 200, ARTIFACT, TASK, &[])
        .unwrap_err()
        .contains("Guillotina de extensión"));
}

#[test]
fn baml_prepares_and_parses_all_four_chambers_offline() {
    let track = Track::PlenaryColosseum;
    let baml_track = track.to_baml();
    let baml_committee = Committee::Tech.to_baml();
    let art_hash = digest(ARTIFACT);
    let ctx_hash = context(Chamber::LowerHouse, track, ARTIFACT, TASK, &[]).hash;

    let req = B
        .DraftBill
        .build_request(
            &baml_track,
            &baml_committee,
            200,
            TASK,
            ARTIFACT,
            &art_hash,
            &ctx_hash,
            "[]",
            "",
        )
        .unwrap();
    assert!(req.body().json().unwrap().is_object());

    let parsed_bill = B
        .DraftBill
        .parse(&serde_json::to_string(&bill(track, &[])).unwrap())
        .unwrap();
    assert_eq!(parsed_bill.verdict, Verdict::PASS);
    assert_eq!(parsed_bill.tasks.len(), 1);

    let req_senate = B
        .AuditBill
        .build_request(
            &baml_track,
            &baml_committee,
            200,
            TASK,
            ARTIFACT,
            &art_hash,
            &ctx_hash,
            "[]",
            "",
        )
        .unwrap();
    assert!(req_senate.body().json().unwrap().is_object());

    let req_budget = B
        .ReviewBudget
        .build_request(&baml_track, 200, TASK, ARTIFACT, &art_hash, &ctx_hash, "[]", "")
        .unwrap();
    assert!(req_budget.body().json().unwrap().is_object());

    let req_president = B
        .PromulgateDecree
        .build_request(&baml_track, 200, TASK, ARTIFACT, &art_hash, &ctx_hash, "[]", "")
        .unwrap();
    assert!(req_president.body().json().unwrap().is_object());

    let parsed_decree = B
        .PromulgateDecree
        .parse(&serde_json::to_string(&decree(track, &[], true)).unwrap())
        .unwrap();
    assert!(parsed_decree.requires_adr);
    assert!(parsed_decree.human_brief.is_some());
    assert!(B.DraftBill.parse("respuesta sin estructura").is_err());
}

#[test]
fn human_brief_rules_enforced_in_rust() {
    let track = Track::PlenaryColosseum;
    let mut receipts = vec![accept_lower_house(
        &bill(track, &[]),
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &[],
    )
    .unwrap()];
    receipts.push(
        accept_senate(
            &SenateReview {
                artifact_hash: digest(ARTIFACT),
                context_hash: context(Chamber::Senate, track, ARTIFACT, TASK, &receipts).hash,
                verdict: Verdict::PASS,
                summary: "Sin riesgos mayores".into(),
                objections: vec![],
                findings: vec![],
            },
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );
    receipts.push(
        accept_budget(
            &BudgetReview {
                artifact_hash: digest(ARTIFACT),
                context_hash: context(Chamber::Budget, track, ARTIFACT, TASK, &receipts).hash,
                verdict: Verdict::PASS,
                summary: "Presupuesto acotado".into(),
                decisions: vec![BudgetDecision {
                    task_id: "T-1".into(),
                    action: BudgetAction::KEEP,
                    rationale: "Esencial".into(),
                }],
                findings: vec![],
            },
            track,
            DEFAULT_SUMMARY_MAX_WORDS,
            ARTIFACT,
            TASK,
            &receipts,
        )
        .unwrap(),
    );
    receipts.push(record_guard(track, ARTIFACT, TASK, &receipts, &[]).unwrap());

    // 1. Missing human_brief in PlenaryColosseum is rejected
    let mut missing = decree(track, &receipts, true);
    missing.human_brief = None;
    let err = accept_president(&missing, track, DEFAULT_SUMMARY_MAX_WORDS, ARTIFACT, TASK, &receipts)
        .unwrap_err();
    assert!(err.contains("human_brief"));

    // 2. Missing ceiling_vs_floor in PlenaryColosseum is rejected
    let mut no_contrast = decree(track, &receipts, true);
    no_contrast.human_brief.as_mut().unwrap().ceiling_vs_floor = None;
    let err = accept_president(
        &no_contrast,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .unwrap_err();
    assert!(err.contains("ceiling_vs_floor"));

    // 3. Too many trade-offs (>3) is rejected
    let mut too_many = decree(track, &receipts, true);
    too_many.human_brief.as_mut().unwrap().top_tradeoffs = vec![
        "a".into(),
        "b".into(),
        "c".into(),
        "d".into(),
    ];
    let err = accept_president(
        &too_many,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .unwrap_err();
    assert!(err.contains("top_tradeoffs"));

    // 4. Plain summary exceeding 80 words is rejected
    let mut verbose = decree(track, &receipts, true);
    verbose.human_brief.as_mut().unwrap().plain_summary = vec!["palabra"; 81].join(" ");
    let err = accept_president(
        &verbose,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &receipts,
    )
    .unwrap_err();
    assert!(err.contains("plain_summary"));
}

#[test]
fn p22_01_fast_track_blocks_three_or_more_distinct_modules() {
    let mut wide = bill(Track::FastTrack, &[]);
    wide.tasks[0].affected_paths = Some(vec![
        "crates/darwin-core/src/fitness.rs".into(),
        "crates/cervantes-core/src/lint.rs".into(),
        "agents/parlamento/src/core/workflow.rs".into(),
    ]);
    let err = accept_lower_house(
        &wide,
        Track::FastTrack,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &[],
    )
    .unwrap_err();
    assert!(err.contains("FAST_TRACK bloqueado"));

    // 2 modules remain allowed in FAST_TRACK.
    let mut narrow = bill(Track::FastTrack, &[]);
    narrow.tasks[0].affected_paths = Some(vec![
        "crates/darwin-core/src/fitness.rs".into(),
        "agents/parlamento/src/interfaces/darwin.rs".into(),
    ]);
    assert!(accept_lower_house(
        &narrow,
        Track::FastTrack,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &[],
    )
    .is_ok());
}
