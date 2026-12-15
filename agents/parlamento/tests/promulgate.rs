use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use parlamento::baml_client::types::{
    AdrProposal, HumanBrief, PresidentialDecree, TaskProposal, Verdict,
};
use parlamento::core::chambers::Track;
use parlamento::output::promulgate::{promulgate, Deliberation};

fn scratch(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("parlamento-{label}-{nanos}"));
    fs::create_dir_all(&path).unwrap();
    path
}

fn sample_decree(with_adr: bool, goals: Option<&str>, roadmap: Option<&str>) -> PresidentialDecree {
    PresidentialDecree {
        artifact_hash: "abc".into(),
        context_hash: "def".into(),
        verdict: Verdict::PASS,
        summary: "Consolidacion aprobada por Presidencia.".into(),
        accepted_tasks: vec![TaskProposal {
            task_id: "T-1".into(),
            title: "Crear modulo de auditoria".into(),
            deliverable: "Modulo Rust con pruebas".into(),
            dependencies: vec![],
            reversible: !with_adr,
            estimated_risk: 6,
            affected_paths: None,
        }],
        applied_amendments: vec!["T-1: agregar limite de 200 palabras".into()],
        residual_risk_score: 6,
        requires_adr: with_adr,
        adr: if with_adr {
            Some(AdrProposal {
                slug: "motor-parlamentario".into(),
                title: "Motor parlamentario en Rust".into(),
                context: "Evitar debates eternos y burocracia.".into(),
                thesis: "Reglas duras en Rust y contratos en BAML.".into(),
                antithesis: "Riesgo de rigidez en tareas urgentes.".into(),
                decision: "Incluir carril de Lectura Unica y Via Rapida.".into(),
                positive_consequences: vec!["Ejecucion rapida sin llamadas automaticas".into()],
                tradeoffs: vec!["Requiere protoc al compilar".into()],
                residual_risk_score: 6,
                affected_paths: None,
            })
        } else {
            None
        },
        plan_slug: "motor-parlamentario".into(),
        plan_title: "Plan del motor parlamentario".into(),
        goals_update: goals.map(str::to_string),
        roadmap_update: roadmap.map(str::to_string),
        findings: vec![],
        options: None,
        human_brief: if with_adr {
            Some(HumanBrief {
                plain_summary: "Consolidamos el motor en Rust con carriles rápidos para evitar burocracia.".into(),
                top_tradeoffs: vec![
                    "Reglas en Rust vs. solo prompts: exige compilar, pero garantiza cumplimiento determinista.".into(),
                ],
                what_you_decide: "Confirmar si el límite de 200 palabras por resumen encaja con tu flujo (recomendado: sí).".into(),
                ceiling_vs_floor: Some("Piso: solo Vía Rápida y guardia. Techo: 4 cámaras con Colosseum y Darwin.".into()),
                next_level_hint: Some("Pide métricas de calidad de decisión en lugar de solo número de rondas.".into()),
            })
        } else {
            None
        },
    }
}

#[test]
fn fast_track_promulgates_plan_only_without_adr() {
    let root = scratch("fast-track");
    let report = promulgate(
        &root,
        &sample_decree(false, None, None),
        Track::FastTrack,
        "2026-11-28",
        false, Deliberation::default()
    )
    .unwrap();
    assert!(!report.adr_created);
    assert!(root.join("docs/plans/001-motor-parlamentario.md").is_file());
    assert!(!root.join("docs/adr").exists());
    let plan = fs::read_to_string(root.join("docs/plans/001-motor-parlamentario.md")).unwrap();
    assert!(plan.contains("track: fast_track"));
    assert!(plan.contains("adr_ref: none"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn plenary_promulgates_docs_audit_compliant_adr_and_updates_index() {
    let root = scratch("plenary");
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/00-goals.md"), "# Project goals\n\n- Meta inicial.\n").unwrap();

    let report = promulgate(
        &root,
        &sample_decree(
            true,
            Some("- Reducir debates largos a 2 rondas."),
            Some("- Fase 1: motor Rust."),
        ),
        Track::PlenaryColosseum,
        "2026-11-28",
        false, Deliberation::default()
    )
    .unwrap();
    assert!(report.adr_created);
    let adr_path = root.join("docs/adr/0001-motor-parlamentario.md");
    let index_path = root.join("docs/adr/README.md");
    assert!(adr_path.is_file());
    assert!(index_path.is_file());
    assert!(root.join("docs/plans/001-motor-parlamentario.md").is_file());
    assert!(root.join("docs/01-roadmap.md").is_file());

    let adr = fs::read_to_string(&adr_path).unwrap();
    assert!(adr.starts_with("# ADR-0001: Motor parlamentario en Rust"));
    assert!(adr.contains("**Status:** Aceptado\n"));
    assert!(adr.contains("**Deciders:** Parlamento (Presidencia)"));
    assert!(adr.contains("## References"));
    assert!(adr.lines().count() <= 80);

    let index = fs::read_to_string(&index_path).unwrap();
    assert!(index.contains("[0001](0001-motor-parlamentario.md)"));

    let goals = fs::read_to_string(root.join("docs/00-goals.md")).unwrap();
    assert!(goals.contains("Meta inicial."));
    assert!(goals.contains("Reducir debates largos a 2 rondas."));

    let plan = fs::read_to_string(root.join("docs/plans/001-motor-parlamentario.md")).unwrap();
    assert!(plan.contains("## Human brief"));
    assert!(plan.contains("**Techo vs. Piso:**"));
    assert!(plan.contains("**Qué decides tú:**"));
    assert!(plan.contains("**Siguiente escalón:**"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn dissent_is_rendered_in_plan_and_adr_and_survives_the_graph_round_trip() {
    let root = scratch("dissent");
    let dissent = vec![
        "senate `T6`: anonimizar no cambia nada real".to_string(),
        "budget recorte de alcance".to_string(),
    ];
    promulgate(
        &root,
        &sample_decree(true, None, None),
        Track::PlenaryColosseum,
        "2026-11-28",
        false,
        Deliberation { dissent: &dissent, chosen: None },
    )
    .unwrap();
    let expected = "## Dissent\n\n- senate `T6`: anonimizar no cambia nada real\n- budget recorte de alcance\n";
    let adr = fs::read_to_string(root.join("docs/adr/0001-motor-parlamentario.md")).unwrap();
    assert!(adr.contains(expected), "{adr}");
    assert!(adr.find("## Dissent").unwrap() < adr.find("## References").unwrap());
    assert!(adr.lines().count() <= 80);
    let plan = fs::read_to_string(root.join("docs/plans/001-motor-parlamentario.md")).unwrap();
    assert!(plan.ends_with(&format!("\n{expected}")), "{plan}");

    let (node, _) = parlamento_graph::parse_adr_markdown("0001-motor-parlamentario.md", &adr).unwrap();
    assert!(parlamento_graph::render_decision(&node).contains(expected));

    let quiet = scratch("no-dissent");
    promulgate(&quiet, &sample_decree(false, None, None), Track::FastTrack, "2026-11-28", false, Deliberation::default())
        .unwrap();
    let plan = fs::read_to_string(quiet.join("docs/plans/001-motor-parlamentario.md")).unwrap();
    assert!(!plan.contains("## Dissent"));
    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(quiet);
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut tree = BTreeMap::new();
    collect_tree(root, root, &mut tree);
    tree
}

fn collect_tree(base: &Path, current: &Path, tree: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(base).unwrap().to_path_buf();
        let file_type = entry.file_type().unwrap();
        if file_type.is_dir() {
            tree.insert(rel, None);
            collect_tree(base, &path, tree);
        } else {
            tree.insert(rel, Some(fs::read(&path).unwrap()));
        }
    }
}

#[test]
fn rejected_patch_leaves_docs_unchanged_in_real_and_dry_run() {
    let root = scratch("rejected-patch");
    let docs = root.join("docs");
    fs::create_dir_all(docs.join("adr")).unwrap();
    fs::write(docs.join("00-goals.md"), "# Project goals\n\n- Meta inicial.\n").unwrap();
    fs::write(docs.join("01-roadmap.md"), "# Project roadmap\n\n- Hito inicial.\n").unwrap();
    fs::write(
        docs.join("adr/README.md"),
        "# Architecture decision records\n\n| # | Decisión | Estado | Fecha |\n| --- | --- | --- | --- |\n",
    )
    .unwrap();
    let before = snapshot_tree(&docs);

    let cases = [
        sample_decree(
            true,
            Some("- Meta valida."),
            Some(concat!("- Escribir a persona", "@", "ejemplo.com")),
        ),
        sample_decree(
            true,
            Some(concat!("- Ruta /ho", "me/alguien/x")),
            Some("- Hito valido."),
        ),
    ];

    for decree in &cases {
        let real_err =
            promulgate(&root, decree, Track::PlenaryColosseum, "2026-11-28", false, Deliberation::default()).unwrap_err();
        assert_eq!(snapshot_tree(&docs), before);

        let dry_err =
            promulgate(&root, decree, Track::PlenaryColosseum, "2026-11-28", true, Deliberation::default()).unwrap_err();
        assert_eq!(dry_err, real_err);
        assert_eq!(snapshot_tree(&docs), before);
    }

    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn rollback_removes_new_files_when_midway_write_fails() {
    use std::os::unix::fs::PermissionsExt;

    let root = scratch("midway-rollback");
    let docs = root.join("docs");
    let adr_dir = docs.join("adr");
    let plans_dir = docs.join("plans");
    fs::create_dir_all(&plans_dir).unwrap();
    let original_goals = "# Project goals\n\n- Original.\n";
    fs::write(docs.join("00-goals.md"), original_goals).unwrap();

    fs::set_permissions(&plans_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let probe = plans_dir.join(".probe");
    if fs::write(&probe, "x").is_ok() {
        let _ = fs::remove_file(&probe);
        let _ = fs::set_permissions(&plans_dir, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&root);
        return;
    }

    let decree = sample_decree(true, Some("- Meta nueva."), None);
    let result = promulgate(&root, &decree, Track::PlenaryColosseum, "2026-11-28", false, Deliberation::default());

    let _ = fs::set_permissions(&plans_dir, fs::Permissions::from_mode(0o755));

    assert!(result.is_err());
    assert!(!adr_dir.exists());
    assert!(plans_dir.is_dir());
    assert!(docs.is_dir());
    assert!(!adr_dir.join("0001-motor-parlamentario.md").exists());
    assert!(!adr_dir.join("README.md").exists());
    assert!(!plans_dir.join("001-motor-parlamentario.md").exists());
    assert_eq!(
        fs::read_to_string(docs.join("00-goals.md")).unwrap(),
        original_goals
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn rollback_removes_new_empty_directories_for_adr_and_plans() {
    let root = scratch("rollback-empty-dirs");
    let docs = root.join("docs");
    // El destino del roadmap es una carpeta: la escritura posterior falla.
    fs::create_dir_all(docs.join("01-roadmap.md")).unwrap();

    let decree = sample_decree(true, None, Some("- Fase."));
    let result = promulgate(&root, &decree, Track::PlenaryColosseum, "2026-11-28", false, Deliberation::default());

    assert!(result.is_err());
    assert!(!docs.join("adr").exists());
    assert!(!docs.join("plans").exists());
    assert!(docs.is_dir());
    assert!(docs.join("01-roadmap.md").is_dir());
    assert!(!docs.join("adr/0001-motor-parlamentario.md").exists());
    assert!(!docs.join("plans/001-motor-parlamentario.md").exists());

    let _ = fs::remove_dir_all(root);
}
