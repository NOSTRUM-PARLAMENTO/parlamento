use parlamento::baml_client::sync_client::B;
use parlamento::baml_client::types::{Committee, Track};

const PARLAMENTO_BAML: &str = include_str!("../baml_src/parlamento.baml");

fn function_block<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("function {name}(");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("no se encontro {marker}"));
    let rest = &source[start..];
    let body = &rest[marker.len()..];
    match body.find("function ") {
        Some(offset) => &rest[..marker.len() + offset],
        None => rest,
    }
}

fn extract_messages(req: &baml::HTTPRequest) -> (String, String) {
    let body = req.body().json().expect("json body");
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 2, "esperaba system + user");
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[1]["role"], "user");
    let extract = |msg: &serde_json::Value| -> String {
        if let Some(s) = msg["content"].as_str() {
            s.to_string()
        } else if let Some(arr) = msg["content"].as_array() {
            arr.iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        } else {
            panic!("formato inesperado de content: {msg}");
        }
    };
    (extract(&messages[0]), extract(&messages[1]))
}

#[test]
fn c18_draft_bill_and_review_budget_explain_pass_and_findings() {
    for (name, next) in [
        ("DraftBill", "pasa el proyecto a la siguiente cámara del carril"),
        ("ReviewBudget", "camara siguiente"),
    ] {
        let block = function_block(PARLAMENTO_BAML, name);
        for required in ["PASS", "findings", "CHANGES_REQUESTED", next] {
            assert!(
                block.contains(required),
                "{name} no contiene {required}"
            );
        }
    }
}

#[test]
fn p16_05_prefix_is_identical_between_round_1_and_round_2() {
    let task = "Disenar cache determinista sin GPU";
    let artifact = "Expediente de prueba extenso con detalles del repositorio.";
    let artifact_hash = "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111";
    let ctx_r1 = "1111111111111111111111111111111111111111111111111111111111111111";
    let ctx_r2 = "2222222222222222222222222222222222222222222222222222222222222222";
    let prev_r1 = "[]";
    let prev_r2 = r#"[{"chamber":"lower_house","round":1,"verdict":"CHANGES_REQUESTED"}]"#;
    let skills = "### logic-colosseum\nProtocolo adversarial.";

    let pairs = [
        (
            "DraftBill",
            B.DraftBill
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    &Committee::TECH,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r1,
                    prev_r1,
                    skills,
                )
                .unwrap(),
            B.DraftBill
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    &Committee::TECH,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r2,
                    prev_r2,
                    skills,
                )
                .unwrap(),
        ),
        (
            "AuditBill",
            B.AuditBill
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    &Committee::TECH,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r1,
                    prev_r1,
                    skills,
                )
                .unwrap(),
            B.AuditBill
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    &Committee::TECH,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r2,
                    prev_r2,
                    skills,
                )
                .unwrap(),
        ),
        (
            "ReviewBudget",
            B.ReviewBudget
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r1,
                    prev_r1,
                    skills,
                )
                .unwrap(),
            B.ReviewBudget
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r2,
                    prev_r2,
                    skills,
                )
                .unwrap(),
        ),
        (
            "PromulgateDecree",
            B.PromulgateDecree
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r1,
                    prev_r1,
                    skills,
                )
                .unwrap(),
            B.PromulgateDecree
                .build_request(
                    &Track::PLENARY_COLOSSEUM,
                    200,
                    task,
                    artifact,
                    artifact_hash,
                    ctx_r2,
                    prev_r2,
                    skills,
                )
                .unwrap(),
        ),
    ];

    for (name, r1, r2) in pairs {
        let (sys1, usr1) = extract_messages(&r1);
        let (sys2, usr2) = extract_messages(&r2);

        assert_eq!(
            sys1, sys2,
            "{name}: el prefijo system debe ser idéntico entre Ronda 1 y Ronda 2"
        );
        assert!(
            !sys1.contains(artifact_hash) && !sys1.contains(ctx_r1),
            "{name}: el prefijo system no debe contener hashes dinámicos"
        );

        let split_marker = "context_hash:";
        let prefix1 = usr1
            .split(split_marker)
            .next()
            .expect("context_hash en usr1");
        let prefix2 = usr2
            .split(split_marker)
            .next()
            .expect("context_hash en usr2");
        assert_eq!(
            prefix1, prefix2,
            "{name}: el prefijo estable del mensaje user (Objetivo + Expediente + artifact_hash) debe coincidir entre rondas"
        );
        assert!(usr1.contains(ctx_r1) && usr2.contains(ctx_r2));
    }
}
