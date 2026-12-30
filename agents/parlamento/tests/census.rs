use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use parlamento::core::chambers::{seated_spec, Chamber};
use parlamento::interfaces::mcp::handle_message;
use parlamento::workspace::census::{
    self, candidates, parse_nvidia, parse_ollama, propose, seat_warnings, HarnessFound, Machine,
    Seat, SeatRequest, CENSUS_DIR_ENV, E_CONSENT,
};
use serde_json::{json, Value};
use uuid::Uuid;

fn temp_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("parlamento-census-{label}-{}", Uuid::new_v4()))
}

fn harness(id: &str, models: &[&str]) -> HarnessFound {
    HarnessFound {
        id: id.into(),
        name: id.into(),
        source: "path".into(),
        version: None,
        configured: true,
        models: models.iter().map(|m| m.to_string()).collect(),
    }
}

fn roster_harness(id: &str) -> HarnessFound {
    let models: &[&str] = match id {
        "claude" => &["Opus 5.5", "Fable 5.2", "Sonnet 5.5", "Haiku 5.5"],
        "codex" => &["GPT-6 Astra", "Sol 6.2"],
        "antigravity" => &[
            "Gemini 4 Carbon",
            "Gemini 4 Neon",
            "Gemini 4 Argon",
            "Gemini 4 Hydrogen",
            "Gemini 3.8 Flash",
            "Opus 5.5",
            "Sonnet 5.5",
            "GPT-OSS 120B",
        ],
        _ => &[],
    };
    harness(id, models)
}

fn model_of(proposal: &census::Proposal, role: &str) -> String {
    proposal.seats[role].model.clone()
}

#[test]
fn three_families_reproduce_the_colosseum_defaults() {
    let pool = candidates(
        &[roster_harness("claude"), roster_harness("codex"), roster_harness("antigravity")],
        &[],
    );
    let proposal = propose(&pool, &BTreeMap::new());
    assert_eq!(model_of(&proposal, "lower_house"), "Opus 5.5");
    assert_eq!(model_of(&proposal, "senate"), "GPT-6 Astra");
    assert_eq!(model_of(&proposal, "budget"), "Gemini 4 Neon");
    assert_eq!(model_of(&proposal, "president"), "Gemini 4 Carbon");
    assert_eq!(model_of(&proposal, "colosseum.blue"), "Opus 5.5");
    assert_eq!(model_of(&proposal, "colosseum.red"), "GPT-6 Astra");
    assert_eq!(model_of(&proposal, "colosseum.judge"), "Gemini 4 Carbon");
    assert_eq!(model_of(&proposal, "colosseum.moderator"), "Gemini 4 Neon");
    assert_eq!(proposal.quorum.plenary, "completo");
    assert!(proposal.warnings.is_empty(), "{:?}", proposal.warnings);
    assert_eq!(
        proposal.seats["president"].slug.as_deref(),
        Some("gemini-4-carbon-medium"),
        "Antigravity necesita el sufijo de esfuerzo en task_start"
    );
    for role in census::CHAMBER_ROLES.iter().chain(census::COLOSSEUM_ROLES) {
        assert!(proposal.substitutes.contains_key(*role), "sin suplente: {role}");
    }
}

#[test]
fn without_codex_the_senate_moves_to_another_family() {
    let pool = candidates(&[roster_harness("claude"), roster_harness("antigravity")], &[]);
    let proposal = propose(&pool, &BTreeMap::new());
    let lower = &proposal.seats["lower_house"];
    let senate = &proposal.seats["senate"];
    assert_ne!(lower.family, senate.family);
    assert_ne!(proposal.seats["president"].model, lower.model);
    assert_ne!(proposal.seats["president"].model, senate.model);
    assert!(proposal.quorum.committee);
    assert!(proposal.warnings.is_empty(), "{:?}", proposal.warnings);
}

#[test]
fn a_local_model_of_another_family_rescues_the_red_team() {
    let machine = Machine {
        os: "linux".into(),
        arch: "x86_64".into(),
        cores: 16,
        ram_gb: Some(30.0),
        ram_free_gb: Some(24.0),
        aforo: 6,
        ..Machine::default()
    };
    let local = parse_ollama(
        "NAME              ID            SIZE      MODIFIED\n\
         qwen3:32b         abc123        19 GB     2 days ago\n\
         llama3.1:405b     def456        231 GB    3 weeks ago\n",
        &machine,
    );
    assert_eq!(local.len(), 2);
    assert_eq!(local[0].fit, "cpu");
    assert_eq!(local[0].family, "Alibaba");
    assert_eq!(local[1].fit, "no_cabe");

    let only_claude = propose(&candidates(&[roster_harness("claude")], &[]), &BTreeMap::new());
    assert_eq!(only_claude.quorum.plenary, "sin_quorum");
    assert!(only_claude.warnings.iter().any(|w| w.contains("comparten familia")));

    let rescued = propose(
        &candidates(&[roster_harness("claude")], &local),
        &BTreeMap::new(),
    );
    assert_eq!(rescued.seats["senate"].model, "qwen3:32b");
    assert_eq!(rescued.seats["senate"].harness, "ollama");
    assert!(rescued.seats["senate"].why.contains("traslado manual"));
    assert_eq!(rescued.quorum.plenary, "degradado");
}

fn seat(harness: &str, model: &str, family: &str) -> Seat {
    Seat {
        harness: harness.into(),
        model: model.into(),
        family: family.into(),
        slug: None,
        source: "pinned".into(),
        why: "pedido por el usuario".into(),
    }
}

#[test]
fn a_user_pin_wins_even_against_the_family_rules() {
    let pool = candidates(
        &[roster_harness("claude"), roster_harness("codex"), roster_harness("antigravity")],
        &[],
    );
    let pins = BTreeMap::from([("senate".to_string(), seat("claude", "Sonnet 5.5", "Anthropic"))]);
    let proposal = propose(&pool, &pins);
    assert_eq!(proposal.seats["senate"].model, "Sonnet 5.5");
    assert_eq!(proposal.seats["senate"].source, "pinned");
    // The solver moves the proposer out of the pinned family instead of breaking the pin.
    assert_ne!(proposal.seats["lower_house"].family, "Anthropic");
}

#[test]
fn warnings_name_every_broken_rule() {
    let seats: BTreeMap<String, Seat> = ["lower_house", "senate", "president"]
        .into_iter()
        .map(|role| (role.to_string(), seat("claude", "Opus 5.5", "Anthropic")))
        .collect();
    let warnings = seat_warnings(&seats);
    assert!(warnings.iter().any(|w| w.contains("lower_house y senate comparten familia")));
    assert!(warnings.iter().any(|w| w.contains("president repite el modelo de lower_house")));
    assert_eq!(SeatRequest::parse("claude:Sonnet 5.5").unwrap().family, None);
    assert!(SeatRequest::parse("claude").is_err());
}

#[test]
fn scan_adopt_and_reset_require_consent_and_write_nothing_without_it() {
    let dir = temp_dir("consent");
    for result in [
        census::scan(&dir, false, &[]),
        census::adopt(&dir, false),
        census::reset(&dir, false),
    ] {
        let error = result.unwrap_err();
        let fault: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(fault["e"], E_CONSENT);
        assert!(fault["d"]["notice"]["reads"].as_array().unwrap().len() >= 5);
    }
    assert!(!dir.exists(), "sin permiso no se escribe el perfil");
}

#[test]
fn pins_expand_roles_and_survive_until_unseated() {
    let dir = temp_dir("pins");
    let request = SeatRequest::parse("codex:GPT-6 Astra").unwrap();
    census::pin(&dir, "colosseum", &request).unwrap();
    let profile = census::load(&dir).unwrap().unwrap();
    assert_eq!(profile.pins.len(), census::COLOSSEUM_ROLES.len());
    assert_eq!(profile.pins["colosseum.red"].family, "OpenAI");

    let seats = census::effective_seats(&profile).unwrap().unwrap();
    assert_eq!(seats["lower_house"].source, "catalog");
    assert_eq!(seats["colosseum.judge"].model, "GPT-6 Astra");

    census::unpin(&dir, "red").unwrap();
    let profile = census::load(&dir).unwrap().unwrap();
    assert!(!profile.pins.contains_key("colosseum.red"));
    assert!(census::pin(&dir, "tesorería", &request).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn hardware_parsers_read_tool_output() {
    let gpus = parse_nvidia("NVIDIA GeForce RTX 4090, 24564\nNVIDIA A100-SXM4-80GB, 81920\n");
    assert_eq!(gpus.len(), 2);
    assert_eq!(gpus[0].vram_gb, 24.0);
    assert_eq!(gpus[1].vram_gb, 80.0);
    assert_eq!(census::infer_family("deepseek-r1:70b"), "DeepSeek");
    assert_eq!(census::infer_family("Opus 5.5"), "Anthropic");
}

#[test]
fn a_session_uses_the_seats_the_user_asked_for() {
    std::env::set_var(CENSUS_DIR_ENV, temp_dir("empty"));
    std::env::set_var(parlamento::workspace::gate::GATE_DIR_ENV, temp_dir("gates"));
    let project = temp_dir("project");
    let runs = temp_dir("runs");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("a.txt"), "ok").unwrap();
    let call = |name: &str, arguments: Value| -> Value {
        let response = handle_message(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(response["result"]["isError"], false, "{text}");
        serde_json::from_str(text).unwrap()
    };
    let started = call(
        "parlamento_start",
        json!({
            "project_path": project, "prompt": "Elegir la base de datos",
            "track": "plenary_colosseum", "runs_dir": runs,
            "seats": {
                "senate": { "harness": "codex", "model": "GPT-6 Astra" },
                "colosseum": { "harness": "cursor", "model": "grok-4.7" }
            }
        }),
    );
    assert_eq!(started["census"]["status"], "sin_censo");
    assert_eq!(started["seats"]["senate"]["source"], "session");
    assert!(started["seat_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("colosseum.blue y colosseum.red")));
    let session = started["directory"].as_str().unwrap().to_string();
    call(
        "parlamento_grill",
        json!({ "session_dir": session, "skip_reason": "prueba" }),
    );
    let lower = call(
        "parlamento_prepare",
        json!({ "session_dir": session, "chamber": "lower_house" }),
    );
    assert_eq!(lower["chamber"]["model"], "Opus 5.5");
    assert_eq!(lower["chamber"]["source"], "catalog");
    assert!(lower.get("colosseum_seats").is_none());
    let loaded = parlamento::interfaces::service::load_session(std::path::Path::new(&session)).unwrap();
    let senate = seated_spec(Chamber::Senate, loaded.seats.as_ref()).unwrap();
    assert_eq!((senate.model.as_str(), senate.source.as_str()), ("GPT-6 Astra", "session"));
    assert_eq!(loaded.seats.as_ref().unwrap()["colosseum.judge"].family, "xAI");

    let census_status = call("parlamento_census", json!({}));
    assert_eq!(census_status["status"], "sin_censo");
    let refused = handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "parlamento_census", "arguments": { "op": "scan" } }
    }))
    .unwrap();
    assert_eq!(refused["result"]["isError"], true);
    assert!(refused["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(E_CONSENT));
    let fault = &refused["result"]["structuredContent"];
    assert_eq!((fault["e"].as_str(), fault["exit"].as_i64()), (Some(E_CONSENT), Some(2)));
    assert!(fault["why"]["relay"].as_str().unwrap().contains("parlamento gate"));
    let forged = handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "parlamento_census", "arguments": { "op": "scan", "code": "AAAA-AAAA" } }
    }))
    .unwrap();
    assert_eq!(forged["result"]["isError"], true, "un código inventado no abre la puerta");
}

#[test]
fn a_gate_code_is_single_use_and_bound_to_its_operation() {
    use parlamento::workspace::gate;
    let dir = temp_dir("gate");
    let fault: Value = serde_json::from_str(&gate::ask(&dir, "census.adopt", json!({})).unwrap()).unwrap();
    assert_eq!(fault["e"], E_CONSENT);
    let id = fault["d"]["gate"].as_str().unwrap().to_string();
    assert_eq!(
        gate::ask(&dir, "census.adopt", json!({})).unwrap(),
        gate::ask(&dir, "census.adopt", json!({})).unwrap(),
        "repetir la petición reutiliza la solicitud abierta"
    );
    assert!(gate::redeem(&dir, "census.adopt", "AAAA-AAAA").is_err(), "sin aprobar no hay código válido");
    let code = gate::approve(&dir, &id).unwrap();
    assert!(gate::redeem(&dir, "census.reset", &code).is_err(), "el código es de otra operación");
    let stored = fs::read_to_string(dir.join(format!("{id}.json"))).unwrap();
    assert!(!stored.contains(&code), "solo se guarda el hash del código");
    gate::redeem(&dir, "census.adopt", &code.to_lowercase().replace('-', "")).unwrap();
    let reused: Value = serde_json::from_str(&gate::redeem(&dir, "census.adopt", &code).unwrap_err()).unwrap();
    assert_ne!(reused["d"]["gate"].as_str(), Some(id.as_str()), "el código vale una vez");
    let reopened: Vec<_> = gate::pending(&dir).unwrap().into_iter().filter(|r| r.op == "census.adopt").collect();
    assert!(reopened.len() == 1 && reopened[0].approved_at.is_none(), "queda una solicitud nueva para el humano");
}

#[test]
fn deska_models_resolve_through_aliases() {
    let pool = candidates(
        &[harness("deska", &["Grok 4.7 high", "GPT-6.3 Astra"]), roster_harness("claude")],
        &[],
    );
    let grok = pool.iter().find(|c| c.harness == "deska" && c.family == "xAI").unwrap();
    assert_eq!(grok.model, "grok-4.7");
    let proposal = propose(&pool, &BTreeMap::new());
    assert_eq!(model_of(&proposal, "senate"), "GPT-6.3 Astra");
    assert_eq!(proposal.quorum.plenary, "completo");
}

#[test]
fn the_same_model_sits_in_its_native_configured_harness() {
    let mut antigravity = roster_harness("antigravity");
    for configured in [true, false] {
        antigravity.configured = configured;
        let pool = candidates(
            &[roster_harness("claude"), roster_harness("codex"), antigravity.clone()],
            &[],
        );
        let proposal = propose(&pool, &BTreeMap::new());
        for role in ["lower_house", "colosseum.blue"] {
            let seat = &proposal.seats[role];
            assert_eq!(
                (seat.harness.as_str(), seat.model.as_str()),
                ("claude", "Opus 5.5"),
                "{role} con antigravity configurado={configured}"
            );
        }
        assert_eq!(proposal.seats["president"].harness, "antigravity", "Gemini solo está en Antigravity");
    }
}
