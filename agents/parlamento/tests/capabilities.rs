use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use parlamento::baml_client::types::{GuardKind, Verdict};
use parlamento::core::chambers::{Chamber, Track};
use parlamento::core::workflow::record_guard;
use parlamento::security::guard;
use parlamento::workspace::catalog::{self, SkillOrigin};

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("parlamento-{label}-{nanos}"));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn catalog_assigns_colosseum_and_excludes_retired_plugin_skills() {
    let catalog = catalog::shipped_catalog().unwrap();
    let colosseum = catalog
        .skills
        .iter()
        .find(|skill| skill.name == "logic-colosseum")
        .unwrap();
    assert_eq!(colosseum.origin, SkillOrigin::Plugin);
    assert_eq!(colosseum.source, "agents/parlamento/assets/colosseum");
    assert!(colosseum.defaults.iter().any(|item| item == "senate"));

    // Cervantes, docs-init y docs-audit fueron migrados/retirados de plugins/.
    for retired in ["cervantes", "cervantes-review", "docs-init", "docs-audit"] {
        assert!(!catalog.skills.iter().any(|s| s.name == retired));
    }

    for chamber in Chamber::ALL {
        assert!(catalog::protocols_for(chamber.as_str())
            .unwrap()
            .iter()
            .all(|protocol| !protocol.enabled));
    }
}

#[test]
#[cfg(feature = "core-fixtures")]
fn install_copies_colosseum_assets_and_skips_unpinned() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let destination = scratch("install");
    let report = catalog::install(&repo, &destination).unwrap();
    assert!(destination.join("logic-colosseum").join("SKILL.md").is_file());
    assert!(!destination.join("better-ui").exists());
    assert!(report.copied.iter().any(|name| name == "logic-colosseum"));
    assert!(report
        .skipped
        .iter()
        .any(|skill| skill.name == "better-ui" && skill.reason == "Sin revisión fijada"));
    let _ = fs::remove_dir_all(destination);
}

#[test]
fn guard_blocks_secret_names_secret_content_personal_data_and_publish_context() {
    let root = scratch("guard");
    fs::write(root.join(".env"), "TOKEN=1").unwrap();
    fs::write(
        root.join("leaked.md"),
        concat!("clave temporal: gh", "p_1234567890abcdef123456"),
    )
    .unwrap();
    fs::write(
        root.join("nota.txt"),
        concat!("escribe a persona", "@ejemplo.com en C:", "\\Users\\ejemplo\\app"),
    )
    .unwrap();
    fs::write(root.join("AGENTS.md"), "@AGENTS.md\nC:/proyectos/mi-app").unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join("docs").join("a.md"), "texto").unwrap();

    let normal = guard::scan(&root, false).unwrap();
    assert_eq!(normal.verdict, Verdict::BLOCKED);
    assert!(normal
        .findings
        .iter()
        .any(|f| f.kind == GuardKind::SECRET && f.path == ".env"));
    assert!(normal
        .findings
        .iter()
        .any(|f| f.kind == GuardKind::SECRET && f.path == "leaked.md"));
    assert!(normal
        .findings
        .iter()
        .any(|f| f.kind == GuardKind::PERSONAL && f.path == "nota.txt"));

    let publish = guard::scan(&root, true).unwrap();
    assert!(publish.findings.iter().any(|f| f.path == "AGENTS.md"));
    assert!(publish.findings.iter().any(|f| f.path == "docs"));
    let lines = guard::finding_lines(&publish.findings);
    assert!(lines
        .iter()
        .all(|line| !line.contains('@') && !line.contains("ghp_") && !line.contains("Users")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn guard_receipt_requires_lower_house_and_blocks_president_when_findings_exist() {
    use parlamento::baml_client::types::{BillDraft, TaskProposal};
    use parlamento::core::workflow::{
        accept_lower_house, context, digest, status, DEFAULT_SUMMARY_MAX_WORDS,
    };

    const TASK: &str = "Revisar el cambio";
    const ARTIFACT: &str = "diff completo";
    let track = Track::FastTrack;
    let draft = BillDraft {
        artifact_hash: digest(ARTIFACT),
        context_hash: context(Chamber::LowerHouse, track, ARTIFACT, TASK, &[]).hash,
        verdict: Verdict::PASS,
        summary: "Plan simple".into(),
        tasks: vec![TaskProposal {
            task_id: "T-1".into(),
            title: "Tarea".into(),
            deliverable: "Archivo".into(),
            dependencies: vec![],
            reversible: true,
            estimated_risk: 2,
            affected_paths: None,
        }],
        findings: vec![],
    };
    let mut receipts = vec![accept_lower_house(
        &draft,
        track,
        DEFAULT_SUMMARY_MAX_WORDS,
        ARTIFACT,
        TASK,
        &[],
    )
    .unwrap()];
    receipts.push(record_guard(track, ARTIFACT, TASK, &receipts, &["secreto: .env".into()]).unwrap());
    assert_eq!(receipts.last().unwrap().verdict, "BLOCKED");
    assert!(!status(&receipts, track, ARTIFACT, TASK).ready_for_promulgation);
}

fn catalog_with_chambers(chambers: serde_json::Value) -> String {
    let mut value: serde_json::Value =
        serde_json::to_value(catalog::shipped_catalog().unwrap()).unwrap();
    value["chambers"] = chambers;
    value.to_string()
}

fn chambers(lower: (&str, &str), senate: (&str, &str), president: (&str, &str)) -> serde_json::Value {
    let entry = |(model, family): (&str, &str)| {
        serde_json::json!({ "harness": "h", "model": model, "family": family })
    };
    serde_json::json!({
        "lower_house": entry(lower),
        "senate": entry(senate),
        "budget": entry(("Gemini 4 Neon", "Google")),
        "president": entry(president),
    })
}

#[test]
fn chamber_models_come_from_the_catalog() {
    let lower = catalog::chamber_model("lower_house").unwrap();
    assert_eq!((lower.harness.as_str(), lower.family.as_str()), ("claude", "Anthropic"));
    assert!(catalog::chamber_model("guard").is_err());
}

#[test]
fn catalog_rejects_rivals_of_the_same_family() {
    let text = catalog_with_chambers(chambers(
        ("Opus 5.5", "Anthropic"),
        ("Haiku 5.5", "anthropic"),
        ("Gemini 4 Carbon", "Google"),
    ));
    assert!(catalog::parse_catalog(&text).unwrap_err().contains("familia"));
}

#[test]
fn catalog_rejects_president_repeating_a_rival_model() {
    let text = catalog_with_chambers(chambers(
        ("Opus 5.5", "Anthropic"),
        ("GPT-6 Astra", "OpenAI"),
        ("Opus 5.5", "Anthropic"),
    ));
    assert!(catalog::parse_catalog(&text).unwrap_err().contains("president"));
}

#[test]
fn catalog_rejects_guard_override_and_missing_or_empty_models() {
    let mut with_guard = chambers(
        ("Opus 5.5", "Anthropic"),
        ("GPT-6 Astra", "OpenAI"),
        ("Gemini 4 Carbon", "Google"),
    );
    with_guard["guard"] = serde_json::json!({ "harness": "x", "model": "y", "family": "z" });
    assert!(catalog::parse_catalog(&catalog_with_chambers(with_guard)).is_err());

    let mut missing = chambers(
        ("Opus 5.5", "Anthropic"),
        ("GPT-6 Astra", "OpenAI"),
        ("Gemini 4 Carbon", "Google"),
    );
    missing.as_object_mut().unwrap().remove("budget");
    assert!(catalog::parse_catalog(&catalog_with_chambers(missing)).is_err());

    let empty = chambers(
        ("Opus 5.5", "Anthropic"),
        ("GPT-6 Astra", " "),
        ("Gemini 4 Carbon", "Google"),
    );
    assert!(catalog::parse_catalog(&catalog_with_chambers(empty)).is_err());
}

#[test]
fn shipped_catalog_uses_antigravity_senate_without_codex() {
    let from_repo = catalog::parse_catalog(include_str!("../baml_src/catalog.json")).unwrap();
    let shipped = catalog::shipped_catalog().unwrap();
    for catalog in [&from_repo, &shipped] {
        assert!(catalog
            .chambers
            .values()
            .all(|entry| !entry.harness.eq_ignore_ascii_case("codex")));
        let lower = catalog.chambers.get("lower_house").unwrap();
        let senate = catalog.chambers.get("senate").unwrap();
        assert_eq!(lower.harness, "claude");
        assert_eq!(lower.family, "Anthropic");
        assert_eq!(senate.harness, "antigravity");
        assert_eq!(senate.model, "Gemini 4 Neon");
        assert_eq!(senate.family, "Google");
        assert!(!senate.family.eq_ignore_ascii_case(&lower.family));
    }
}
