use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use parlamento::interfaces::mcp::{handle_message, serve};
use parlamento::output::receipt;
use serde_json::{json, Value};
use uuid::Uuid;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("parlamento-mcp-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn call_tool(name: &str, arguments: Value) -> (bool, Value) {
    // Never read the census of the machine running the tests.
    std::env::set_var(
        parlamento::workspace::census::CENSUS_DIR_ENV,
        std::env::temp_dir().join("parlamento-tests-no-census"),
    );
    std::env::set_var(
        parlamento::workspace::gate::GATE_DIR_ENV,
        std::env::temp_dir().join("parlamento-tests-gates"),
    );
    let response = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    }))
    .expect("tools/call devuelve respuesta");

    let result = response.get("result").expect("result presente");
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text presente");
    let parsed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.into()));
    (is_error, parsed)
}

#[test]
fn mcp_handshake_lists_all_parlamento_tools() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n"
    );
    let mut output = Vec::new();
    serve(Cursor::new(input.as_bytes()), &mut output).unwrap();

    let lines: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    assert_eq!(lines.len(), 3, "notifications/initialized no emite respuesta");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "parlamento");

    assert_eq!(lines[1]["id"], 2);
    assert_eq!(lines[1]["result"], json!({}));

    let tools = lines[2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "parlamento_start",
            "parlamento_status",
            "parlamento_grill",
            "parlamento_prepare",
            "parlamento_accept",
            "parlamento_guard",
            "parlamento_promulgate",
            "parlamento_close",
            "darwin",
            "parlamento_context",
            "parlamento_check",
            "parlamento_prove",
            "parlamento_census",
            "parlamento_expand",
            "cervantes_check",
            "cervantes_rewrite"
        ]
    );
}

#[test]
fn mcp_full_fast_track_session_roundtrip() {
    let project = temp_dir("project");
    let runs = temp_dir("runs");
    fs::write(project.join("README.md"), "# Demo\n").unwrap();

    // 1. Start session (fast_track)
    let (err, session) = call_tool(
        "parlamento_start",
        json!({
            "project_path": project.to_string_lossy(),
            "prompt": "Agregar endpoint de salud",
            "track": "fast_track",
            "runs_dir": runs.to_string_lossy()
        }),
    );
    assert!(!err, "start falló: {session}");
    let session_dir = session["directory"].as_str().unwrap().to_string();

    // 2. Status -> pending lower_house, guard, president
    let (err, st) = call_tool("parlamento_status", json!({ "session_dir": session_dir }));
    assert!(!err, "status falló: {st}");
    assert_eq!(st["pending"][0], "lower_house");

    // 3. Prepare lower_house
    let (err, prep_lh) = call_tool(
        "parlamento_prepare",
        json!({ "session_dir": session_dir, "chamber": "lower_house" }),
    );
    assert!(!err, "prepare lower_house falló: {prep_lh}");
    assert_eq!(prep_lh["chamber"]["harness"], "claude");
    assert_eq!(prep_lh["chamber"]["model"], "Opus 5.5");

    let artifact_hash = prep_lh["artifact_hash"].as_str().unwrap().to_string();
    let context_hash = prep_lh["context_hash"].as_str().unwrap().to_string();

    // 4. Accept lower_house with raw response_text
    let bill_json = json!({
        "artifact_hash": artifact_hash,
        "context_hash": context_hash,
        "verdict": "PASS",
        "summary": "Agregar endpoint GET /health con prueba unitaria.",
        "tasks": [{
            "task_id": "T-1",
            "title": "Crear endpoint /health",
            "deliverable": "Ruta GET /health y prueba",
            "dependencies": [],
            "reversible": true,
            "estimated_risk": 3
        }],
        "findings": []
    })
    .to_string();

    let (err, st_after_lh) = call_tool(
        "parlamento_accept",
        json!({
            "session_dir": session_dir,
            "chamber": "lower_house",
            "response_text": bill_json
        }),
    );
    assert!(!err, "accept lower_house falló: {st_after_lh}");
    assert_eq!(st_after_lh["pending"][0], "guard");
    assert!(PathBuf::from(&session_dir)
        .join("responses")
        .join("lower_house.txt")
        .is_file());

    // 5. Run guard in session
    let (err, guard_out) = call_tool(
        "parlamento_guard",
        json!({ "session_dir": session_dir }),
    );
    assert!(!err, "guard falló: {guard_out}");
    assert_eq!(guard_out["verdict"], "PASS");
    assert_eq!(guard_out["status"]["pending"][0], "president");

    // 6. Prepare president
    let (err, prep_pres) = call_tool(
        "parlamento_prepare",
        json!({ "session_dir": session_dir, "chamber": "president" }),
    );
    assert!(!err, "prepare president falló: {prep_pres}");
    let pres_artifact_hash = prep_pres["artifact_hash"].as_str().unwrap().to_string();
    let pres_context_hash = prep_pres["context_hash"].as_str().unwrap().to_string();

    // 7. Accept president
    let decree_json = json!({
        "artifact_hash": pres_artifact_hash,
        "context_hash": pres_context_hash,
        "verdict": "PASS",
        "summary": "Se aprueba crear el endpoint /health con prueba.",
        "accepted_tasks": [{
            "task_id": "T-1",
            "title": "Crear endpoint /health",
            "deliverable": "Ruta GET /health y prueba",
            "dependencies": [],
            "reversible": true,
            "estimated_risk": 3
        }],
        "applied_amendments": [],
        "residual_risk_score": 3,
        "requires_adr": false,
        "adr": null,
        "plan_slug": "endpoint-salud",
        "plan_title": "Plan de endpoint de salud",
        "goals_update": null,
        "roadmap_update": null,
        "findings": []
    })
    .to_string();

    let (err, st_after_pres) = call_tool(
        "parlamento_accept",
        json!({
            "session_dir": session_dir,
            "chamber": "president",
            "response_text": decree_json
        }),
    );
    assert!(!err, "accept president falló: {st_after_pres}");
    assert_eq!(st_after_pres["ready_for_promulgation"], true);

    // 8. Promulgate dry_run
    let (err, prom) = call_tool(
        "parlamento_promulgate",
        json!({
            "session_dir": session_dir,
            "dry_run": true,
            "date": "2026-11-28"
        }),
    );
    assert!(!err, "promulgate falló: {prom}");
    assert_eq!(prom["dry_run"], true);
    assert_eq!(prom["files"][0]["kind"], "plan");
    assert!(prom.get("receipt").is_none(), "dry_run never writes a receipt");

    let (err, real) = call_tool(
        "parlamento_promulgate",
        json!({ "session_dir": session_dir, "date": "2026-11-28" }),
    );
    assert!(!err, "promulgate falló: {real}");
    let receipt_path = PathBuf::from(real["receipt"].as_str().expect("receipt path"));
    assert_eq!(receipt_path, PathBuf::from(&session_dir).join("decree.receipt.json"));
    let receipt: Value = serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["verdicts"]["president"], "PASS");
    assert_eq!(receipt["verdicts"]["guard"], "PASS");
    assert!(receipt["files"]["docs/plans/001-endpoint-salud.md"].is_string());
    let key = std::env::var(receipt::RECEIPT_KEY_ENV).ok();
    let key = key.as_deref().map(str::as_bytes);
    assert_eq!(receipt::verify(&receipt_path, key).unwrap().files_checked, 1);
    fs::write(project.join("docs/plans/001-endpoint-salud.md"), "alterado").unwrap();
    assert!(receipt::verify(&receipt_path, key).unwrap_err().starts_with("E_RECEIPT"));

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

#[test]
fn blind_judge_hides_model_identity_from_the_senate_but_not_the_lower_house_input() {
    let project = temp_dir("blind-project");
    let runs = temp_dir("blind-runs");
    fs::write(project.join("README.md"), "# Demo\n").unwrap();
    let (err, session) = call_tool(
        "parlamento_start",
        json!({
            "project_path": project.to_string_lossy(),
            "prompt": "Objetivo: elegir cache\nIntocable: sin red\nLibre: algoritmo\nVara: p99 < 5 ms\nEntrega: plan",
            "track": "committee",
            "runs_dir": runs.to_string_lossy()
        }),
    );
    assert!(!err, "start falló: {session}");
    let session_dir = session["directory"].as_str().unwrap().to_string();
    let (_, prep) = call_tool(
        "parlamento_prepare",
        json!({ "session_dir": session_dir, "chamber": "lower_house" }),
    );
    let bill = json!({
        "artifact_hash": prep["artifact_hash"],
        "context_hash": prep["context_hash"],
        "verdict": "PASS",
        "summary": "Como Claude Opus 5.5 de Anthropic propongo cache LRU; Gemini 4 Neon lo revisará.",
        "tasks": [{
            "task_id": "T-1", "title": "Cache LRU", "deliverable": "src/cache.rs",
            "dependencies": [], "reversible": true, "estimated_risk": 3
        }],
        "findings": []
    })
    .to_string();
    let (err, st) = call_tool(
        "parlamento_accept",
        json!({ "session_dir": session_dir, "chamber": "lower_house", "response_text": bill }),
    );
    assert!(!err, "accept falló: {st}");
    let (err, senate) = call_tool(
        "parlamento_prepare",
        json!({ "session_dir": session_dir, "chamber": "senate" }),
    );
    assert!(!err, "prepare senate falló: {senate}");
    let user = senate["request"]["messages"][1]["content"].as_str().unwrap();
    let previous = &user[user.find("Resultados anteriores vigentes:").expect("bloque previo")..];
    assert!(
        previous.contains("Como [modelo] [modelo] de [modelo] propongo cache LRU; [modelo] lo revisará."),
        "{previous}"
    );
    for name in ["Claude", "Opus 5.5", "Anthropic", "Gemini 4 Neon"] {
        assert!(!previous.contains(name), "{name} visible para el Senado");
    }
    assert!(previous.contains("\"chamber\":\"lower_house\""), "el rol de la cámara sigue visible");

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

fn committee_session(label: &str, prompt: &str) -> (PathBuf, PathBuf, String) {
    let project = temp_dir(&format!("{label}-project"));
    let runs = temp_dir(&format!("{label}-runs"));
    fs::write(project.join("README.md"), "# Demo\n").unwrap();
    let (err, session) = call_tool(
        "parlamento_start",
        json!({
            "project_path": project.to_string_lossy(),
            "prompt": prompt,
            "track": "committee",
            "runs_dir": runs.to_string_lossy()
        }),
    );
    assert!(!err, "start falló: {session}");
    let dir = session["directory"].as_str().unwrap().to_string();
    (project, runs, dir)
}

#[test]
fn grill_gates_the_lower_house_until_the_brief_is_answered_or_skipped() {
    let (project, runs, dir) = committee_session("grill", "Elegir cache");
    let prepare = || call_tool("parlamento_prepare", json!({ "session_dir": dir, "chamber": "lower_house" }));
    let (err, blocked) = prepare();
    assert!(err);
    assert!(blocked.as_str().unwrap().starts_with("E_GRILL: falta la Audiencia Previa (objetivo, intocable, libre, vara, entrega)"));

    let (err, questions) = call_tool("parlamento_grill", json!({ "session_dir": dir }));
    assert!(!err, "{questions}");
    assert_eq!(questions["required"], true);
    assert_eq!(questions["pending"][0], json!({ "part": "objetivo", "question": "¿Qué debe lograr el resultado?" }));
    assert_eq!(questions["pending"].as_array().unwrap().len(), 5);

    let (err, unknown) = call_tool("parlamento_grill", json!({ "session_dir": dir, "answers": { "plazo": "mañana" } }));
    assert!(err);
    assert_eq!(unknown, json!("E_GRILL: parte desconocida `plazo`."));

    let task_path = PathBuf::from(&dir).join("tarea.txt");
    let (_, partial) = call_tool("parlamento_grill", json!({ "session_dir": dir, "answers": { "objetivo": "cache local" } }));
    assert_eq!(partial["pending"].as_array().unwrap().len(), 4);
    assert_eq!(partial["grill"], Value::Null);
    assert_eq!(fs::read_to_string(&task_path).unwrap(), "Elegir cache");

    let answers = json!({
        "objetivo": "cache local", "intocable": "sin red", "libre": "algoritmo",
        "vara": "p99 < 5 ms", "entrega": "plan"
    });
    let (err, done) = call_tool("parlamento_grill", json!({ "session_dir": dir, "answers": answers }));
    assert!(!err, "{done}");
    assert_eq!(done["pending"], json!([]));
    assert_eq!(done["grill"]["kind"], "answered");
    assert_eq!(
        fs::read_to_string(&task_path).unwrap(),
        "Elegir cache\n\nAudiencia Previa:\nObjetivo: cache local\nIntocable: sin red\nLibre: algoritmo\nVara: p99 < 5 ms\nEntrega: plan\n"
    );
    let (err, prepared) = prepare();
    assert!(!err, "{prepared}");
    assert!(prepared["request"]["messages"][1]["content"].as_str().unwrap().contains("Vara: p99 < 5 ms"));

    let (_, _, skipped) = committee_session("grill-skip", "Elegir cache");
    let (err, skip) = call_tool("parlamento_grill", json!({ "session_dir": skipped, "skip_reason": "el usuario ya decidió" }));
    assert!(!err, "{skip}");
    assert_eq!(skip["grill"], json!({ "kind": "skipped", "reason": "el usuario ya decidió" }));
    let saved = fs::read_to_string(PathBuf::from(&skipped).join("session.json")).unwrap();
    assert!(saved.contains("el usuario ya decidió"));
    let (err, _) = call_tool("parlamento_prepare", json!({ "session_dir": skipped, "chamber": "lower_house" }));
    assert!(!err);

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

fn fast_track_ready_for_president(label: &str) -> (PathBuf, PathBuf, String) {
    let project = temp_dir(&format!("{label}-project"));
    let runs = temp_dir(&format!("{label}-runs"));
    fs::write(project.join("README.md"), "# Demo\n").unwrap();
    let (_, session) = call_tool(
        "parlamento_start",
        json!({
            "project_path": project.to_string_lossy(),
            "prompt": "Elegir formato de logs",
            "track": "fast_track",
            "runs_dir": runs.to_string_lossy()
        }),
    );
    let dir = session["directory"].as_str().unwrap().to_string();
    let (_, prep) = call_tool("parlamento_prepare", json!({ "session_dir": dir, "chamber": "lower_house" }));
    let bill = json!({
        "artifact_hash": prep["artifact_hash"], "context_hash": prep["context_hash"],
        "verdict": "PASS", "summary": "Logs estructurados.",
        "tasks": [{ "task_id": "T-1", "title": "Logs", "deliverable": "src/log.rs",
                    "dependencies": [], "reversible": true, "estimated_risk": 2 }],
        "findings": []
    });
    let (err, st) = call_tool("parlamento_accept", json!({ "session_dir": dir, "chamber": "lower_house", "response_text": bill.to_string() }));
    assert!(!err, "{st}");
    let (err, st) = call_tool("parlamento_guard", json!({ "session_dir": dir }));
    assert!(!err, "{st}");
    (project, runs, dir)
}

fn decree_with(dir: &str, options: Value) -> (bool, Value) {
    let (_, prep) = call_tool("parlamento_prepare", json!({ "session_dir": dir, "chamber": "president" }));
    let decree = json!({
        "artifact_hash": prep["artifact_hash"], "context_hash": prep["context_hash"],
        "verdict": "PASS", "summary": "Se elige formato de logs.",
        "accepted_tasks": [{ "task_id": "T-1", "title": "Logs", "deliverable": "src/log.rs",
                             "dependencies": [], "reversible": true, "estimated_risk": 2 }],
        "applied_amendments": [], "residual_risk_score": 2, "requires_adr": false, "adr": null,
        "options": options,
        "plan_slug": "formato-logs", "plan_title": "Formato de logs",
        "goals_update": null, "roadmap_update": null, "findings": []
    });
    call_tool("parlamento_accept", json!({ "session_dir": dir, "chamber": "president", "response_text": decree.to_string() }))
}

#[test]
fn options_menu_is_shown_in_dry_run_and_the_human_pick_is_required_and_recorded() {
    let (project, runs, dir) = fast_track_ready_for_president("options");
    let menu = json!([
        { "id": "A", "label": "JSON por línea.", "tradeoff": "Fácil de parsear, menos legible.", "recommended": true },
        { "id": "B", "label": "Texto plano.", "tradeoff": "Legible, difícil de filtrar.", "recommended": false }
    ]);
    let (err, rejected) = decree_with(&dir, json!([menu[0], menu[0]]));
    assert!(err);
    assert!(rejected.as_str().unwrap().contains("E_CHOICE: cada opción necesita id único"), "{rejected}");
    let (err, st) = decree_with(&dir, menu.clone());
    assert!(!err, "{st}");

    let promulgate = |extra: Value| {
        let mut args = json!({ "session_dir": dir, "date": "2026-12-14" });
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        call_tool("parlamento_promulgate", args)
    };
    let (err, preview) = promulgate(json!({ "dry_run": true }));
    assert!(!err, "{preview}");
    assert_eq!(preview["options"], menu);
    assert!(preview.get("chosen_option").is_none());

    let (err, missing) = promulgate(json!({}));
    assert!(err);
    assert_eq!(missing, json!("E_CHOICE: elige una opción antes de promulgar (A, B)."));
    let (err, wrong) = promulgate(json!({ "chosen_option": "Z" }));
    assert!(err);
    assert_eq!(wrong, json!("E_CHOICE: `Z` no está entre las opciones (A, B)."));
    assert!(!project.join("docs/plans/001-formato-logs.md").exists());

    let (err, done) = promulgate(json!({ "chosen_option": "B" }));
    assert!(!err, "{done}");
    assert_eq!(done["chosen_option"], "B");
    let plan = fs::read_to_string(project.join("docs/plans/001-formato-logs.md")).unwrap();
    assert!(plan.contains(
        "## Options\n\n- **A** (descartada, recomendada): JSON por línea. Trade-off: Fácil de parsear, menos legible.\n- **B** (elegida): Texto plano. Trade-off: Legible, difícil de filtrar.\n"
    ), "{plan}");
    let receipt: Value = serde_json::from_str(
        &fs::read_to_string(PathBuf::from(&dir).join("decree.receipt.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(receipt["chosen_option"], "B");

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

/// Regression: an option without `recommended` was silently dropped by the BAML parse, so a
/// 2-option decree failed with a misleading `E_CHOICE: ... trae 1`. Omitted now means `false`.
#[test]
fn option_without_recommended_is_kept_not_dropped() {
    let (project, runs, dir) = fast_track_ready_for_president("options-omitted");
    let menu = json!([
        { "id": "A", "label": "Fusionar ahora.", "tradeoff": "Rápido, sin ensayo.", "recommended": true },
        { "id": "B", "label": "Ensayar antes.", "tradeoff": "Seguro, más lento." }
    ]);
    let (err, st) = decree_with(&dir, menu);
    assert!(!err, "{st}");

    let (err, preview) = call_tool(
        "parlamento_promulgate",
        json!({ "session_dir": dir, "date": "2026-12-23", "dry_run": true }),
    );
    assert!(!err, "{preview}");
    let options = preview["options"].as_array().expect("options menu");
    assert_eq!(options.len(), 2, "{preview}");
    assert_eq!(options[1]["id"], "B");
    assert_ne!(options[1]["recommended"], json!(true));

    let (err, done) = call_tool(
        "parlamento_promulgate",
        json!({ "session_dir": dir, "date": "2026-12-23", "chosen_option": "B" }),
    );
    assert!(!err, "{done}");
    let plan = fs::read_to_string(project.join("docs/plans/001-formato-logs.md")).unwrap();
    assert!(plan.contains("- **A** (descartada, recomendada): Fusionar ahora."), "{plan}");
    assert!(plan.contains("- **B** (elegida): Ensayar antes."), "{plan}");

    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&runs);
}

#[test]
fn mcp_reports_tool_errors_cleanly() {
    let (err, msg) = call_tool("herramienta_inexistente", json!({}));
    assert!(err);
    assert!(msg.as_str().unwrap().contains("desconocida"));

    let (err, msg) = call_tool("parlamento_start", json!({ "project_path": "C:/x" }));
    assert!(err);
    assert!(msg.as_str().unwrap().contains("prompt"));
}

#[test]
fn mcp_context_returns_globals_and_truncation_metadata() {
    let project = temp_dir("graph-ctx");
    let mut graph = parlamento_graph::Graph::default();
    let make = |id: &str, scope: parlamento_graph::Scope, tag: &str| parlamento_graph::Decision {
        id: id.into(),
        slug: id.to_ascii_lowercase(),
        title: format!("Decision {id}"),
        status: "Aceptado".into(),
        date: "2026-12-07".into(),
        scope,
        deciders: "Parlamento".into(),
        extra_metadata: Vec::new(),
        context: "Ctx".into(),
        decision: "Dec".into(),
        alternatives_considered: String::new(),
        consequences: String::new(),
        references: String::new(),
        extra_sections: Vec::new(),
        section_order: vec!["Context".into(), "Decision".into()],
        tags: vec![tag.into()],
    };
    graph.decisions.insert("ADR-0001".into(), make("ADR-0001", parlamento_graph::Scope::Global, "core"));
    graph.decisions.insert("ADR-0002".into(), make("ADR-0002", parlamento_graph::Scope::Module, "ui"));
    graph.decisions.insert("ADR-0003".into(), make("ADR-0003", parlamento_graph::Scope::Module, "ui"));
    parlamento_graph::save_graph(&project, &graph).unwrap();

    // 1. Unlinked path still includes global ADR-0001
    let (err, res) = call_tool(
        "parlamento_context",
        json!({
            "project_path": project.to_string_lossy(),
            "paths": ["unlinked/file.rs"]
        }),
    );
    assert!(!err, "parlamento_context falló: {res}");
    assert_eq!(res["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(res["nodes"][0]["id"], "ADR-0001");
    assert_eq!(res["truncated"], false);

    // 2. Tight budget triggers truncated=true + sorted omitted_ids
    let (err, full) = call_tool(
        "parlamento_context",
        json!({
            "project_path": project.to_string_lossy(),
            "topics": ["ui"]
        }),
    );
    assert!(!err);
    let full_bytes = full["bytes_used"].as_u64().unwrap();
    let (err, tight) = call_tool(
        "parlamento_context",
        json!({
            "project_path": project.to_string_lossy(),
            "topics": ["ui"],
            "max_bytes": full_bytes - 20
        }),
    );
    assert!(!err, "tight context falló: {tight}");
    assert_eq!(tight["truncated"], true);
    assert_eq!(tight["total_matched"], 3);
    assert_eq!(tight["omitted_ids"], json!(["ADR-0003"]));

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn mcp_exposes_skill_resources_and_prompts() {
    let init = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "initialize",
        "params": { "protocolVersion": "2025-03-26" }
    }))
    .expect("initialize responde");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["resources"].is_object());
    assert!(init["result"]["capabilities"]["prompts"].is_object());

    let res_list = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "resources/list"
    }))
    .expect("resources/list responde");
    let resources = res_list["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 12);
    let uris: Vec<&str> = resources
        .iter()
        .map(|item| item["uri"].as_str().unwrap())
        .collect();
    assert!(uris.contains(&"skill://parlamento/SKILL.md"));
    assert!(uris.contains(&"skill://parlamento/segunda-mirada.md"));
    assert!(uris.contains(&"skill://parlamento/supervisor.md"));
    assert!(uris.contains(&"skill://colosseum/SKILL.md"));
    assert!(uris.contains(&"skill://colosseum/moderator.md"));
    assert!(uris.contains(&"skill://colosseum/references/red-team.md"));

    let read_ok = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "resources/read",
        "params": { "uri": "skill://parlamento/SKILL.md" }
    }))
    .expect("resources/read responde");
    let text = read_ok["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.contains("parlamento_start"));
    assert_eq!(read_ok["result"]["contents"][0]["mimeType"], "text/markdown");

    let read_missing = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 13,
        "method": "resources/read",
        "params": { "uri": "skill://inexistente/SKILL.md" }
    }))
    .expect("resources/read error responde");
    assert_eq!(read_missing["error"]["code"], -32602);

    let prompts_list = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 14,
        "method": "prompts/list"
    }))
    .expect("prompts/list responde");
    let prompt_names: Vec<&str> = prompts_list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        prompt_names,
        vec![
            "parlamento_session",
            "colosseum_debate",
            "segunda_mirada",
            "supervisor_checkpoint"
        ]
    );

    let prompt_sm = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 141,
        "method": "prompts/get",
        "params": {
            "name": "segunda_mirada",
            "arguments": {
                "request": "Pedido original de prueba",
                "delivery": "Entrega parcial",
                "mode": "durante"
            }
        }
    }))
    .expect("prompts/get segunda_mirada responde");
    let sm_msg = prompt_sm["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(sm_msg.contains("Pedido original de prueba"));
    assert!(sm_msg.contains("Entrega parcial"));
    assert!(sm_msg.contains("Segunda mirada (Parlamento)"));

    let prompt_ok = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 15,
        "method": "prompts/get",
        "params": {
            "name": "colosseum_debate",
            "arguments": { "topic": "Evaluar arquitectura", "format": "dialectic" }
        }
    }))
    .expect("prompts/get responde");
    let msg = prompt_ok["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(msg.contains("Evaluar arquitectura"));
    assert!(msg.contains("Colosseum Moderator"));

    let prompt_missing_arg = handle_message(&json!({
        "jsonrpc": "2.0",
        "id": 16,
        "method": "prompts/get",
        "params": { "name": "parlamento_session", "arguments": {} }
    }))
    .expect("prompts/get error responde");
    assert_eq!(prompt_missing_arg["error"]["code"], -32602);
}

#[test]
fn missing_params_and_arguments_behave_like_empty_objects() {
    for (method, name) in [("tools/call", "parlamento_status"), ("prompts/get", "parlamento_session")] {
        let omitted = handle_message(&json!({
            "jsonrpc": "2.0", "id": 7, "method": method, "params": { "name": name }
        }));
        let empty = handle_message(&json!({
            "jsonrpc": "2.0", "id": 7, "method": method,
            "params": { "name": name, "arguments": {} }
        }));
        assert_eq!(omitted, empty, "{method} sin `arguments` debe equivaler a `{{}}`");
    }
    let omitted = handle_message(&json!({ "jsonrpc": "2.0", "id": 8, "method": "initialize" }));
    let empty = handle_message(&json!({
        "jsonrpc": "2.0", "id": 8, "method": "initialize", "params": {}
    }));
    assert_eq!(omitted, empty);
}
