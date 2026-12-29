//! Regresión permanente del guardia de sesión (`service::guard_session`).
//!
//! Un expediente legacy que guardó el `projectPath` de la propia sesión no debe bloquearse, pero
//! cualquier otra ruta personal (un `projectPath` distinto o una ruta en `tarea.txt`) sí.

use std::fs;
use std::path::{Path, PathBuf};

use parlamento::baml_client::types::{BillDraft, TaskProposal, Verdict};
use parlamento::core::chambers::{Chamber, Committee, Track};
use parlamento::core::workflow::{accept_lower_house, context, digest, DEFAULT_SUMMARY_MAX_WORDS};
use parlamento::interfaces::service::{guard_session, GuardSessionOutput};
use parlamento::workspace::evals_store::EVALS_PATH_ENV;
use parlamento::workspace::project::{start_session, SessionRules};
use parlamento::workspace::telemetry::TELEMETRY_DIR_ENV;

const SESSION_PROJECT: &str = concat!("/ho", "me/dev/core");
const TRACK: Track = Track::FastTrack;

fn legacy_artifact(project_path: &str) -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "projectName": "core",
        "projectPath": project_path,
        "scope": "root"
    }))
    .unwrap()
}

/// Crea una sesión fast_track con `tarea.txt` y `expediente.txt` dados, aprueba `lower_house`
/// sobre ese contenido y ejecuta `service::guard_session`.
fn run_guard(root: &Path, case: &str, task: &str, artifact: &str) -> GuardSessionOutput {
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    let mut session = start_session(
        project.to_str().unwrap(),
        "Evaluar idea de radar",
        root.join(format!("sessions-{case}")).to_str().unwrap(),
        SessionRules::for_track(TRACK, Committee::Strategy),
    )
    .unwrap();
    // Simula una sesión cuyo proyecto vive bajo una ruta personal.
    session.project_path = SESSION_PROJECT.to_string();
    fs::write(&session.task_path, task).unwrap();
    fs::write(&session.artifact_path, artifact).unwrap();

    let draft = BillDraft {
        artifact_hash: digest(artifact),
        context_hash: context(Chamber::LowerHouse, TRACK, artifact, task, &[]).hash,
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
    let lower =
        accept_lower_house(&draft, TRACK, DEFAULT_SUMMARY_MAX_WORDS, artifact, task, &[]).unwrap();
    fs::write(
        format!("{}.receipts.json", session.artifact_path),
        serde_json::to_string_pretty(&vec![lower]).unwrap(),
    )
    .unwrap();

    guard_session(&mut session).unwrap()
}

#[test]
fn guard_session_accepts_own_legacy_project_path_and_blocks_foreign_paths() {
    let root: PathBuf =
        std::env::temp_dir().join(format!("parlamento-guard-regression-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    // Aísla telemetría y evals del entorno real: este binario de prueba solo tiene este test.
    std::env::set_var(TELEMETRY_DIR_ENV, root.join("telemetry"));
    std::env::set_var(EVALS_PATH_ENV, root.join("evals.jsonl"));

    // Expediente legacy con `projectPath == session.project_path`: pasa.
    let own = run_guard(&root, "own", "Evaluar idea de radar", &legacy_artifact(SESSION_PROJECT));
    assert_eq!(own.verdict, "PASS", "hallazgos: {:?}", own.findings);
    assert!(own.findings.is_empty());

    // `projectPath` distinto (otro proyecto o subruta del propio): BLOCKED.
    for (case, foreign) in [
        ("other", concat!("/ho", "me/other/core")),
        ("subdir", concat!("/ho", "me/dev/core/subdir")),
    ] {
        let output = run_guard(&root, case, "Evaluar idea de radar", &legacy_artifact(foreign));
        assert_eq!(output.verdict, "BLOCKED", "projectPath ajeno: {foreign}");
        assert!(
            output.findings.iter().any(|line| line.starts_with("personal: artifact")),
            "hallazgos: {:?}",
            output.findings
        );
    }

    // Ruta personal en `tarea.txt`, con expediente legítimo: BLOCKED.
    let leaked = run_guard(
        &root,
        "task",
        concat!("Revisar /ho", "me/dev/core/README.md"),
        &legacy_artifact(SESSION_PROJECT),
    );
    assert_eq!(leaked.verdict, "BLOCKED");
    assert!(
        leaked.findings.iter().any(|line| line.starts_with("personal: task")),
        "hallazgos: {:?}",
        leaked.findings
    );

    let _ = fs::remove_dir_all(&root);
}
