use std::sync::OnceLock;

use serde_json::{json, Value};

pub struct SkillResource {
    pub uri: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub mime_type: &'static str,
    pub content: &'static str,
}

pub const RESOURCES: &[SkillResource] = &[
    SkillResource {
        uri: "skill://parlamento/SKILL.md",
        name: "parlamento",
        description: "Driver de transporte para orquestar sesiones de Parlamento en Deska y clientes MCP.",
        mime_type: "text/markdown",
        content: include_str!("../../integrations/parlamento.md"),
    },
    SkillResource {
        uri: "skill://parlamento/segunda-mirada.md",
        name: "segunda-mirada",
        description: "Supervisor externo para revisar pedidos, auditar entregas contra decretos de Parlamento y convertir correcciones en reglas permanentes.",
        mime_type: "text/markdown",
        content: include_str!("../../integrations/segunda-mirada.md"),
    },
    SkillResource {
        uri: "skill://parlamento/supervisor.md",
        name: "parlamento-supervisor",
        description: "Protocolo de supervisor ligero por checkpoints para 2-4 workers aislados en worktrees con compuertas deterministas y resumen humano.",
        mime_type: "text/markdown",
        content: include_str!("../../integrations/supervisor.md"),
    },
    SkillResource {
        uri: "skill://colosseum/SKILL.md",
        name: "logic-colosseum",
        description: "Reglas generales de Logic Colosseum para debates adversariales multi-modelo.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/SKILL.md"),
    },
    SkillResource {
        uri: "skill://colosseum/moderator.md",
        name: "colosseum-moderator",
        description: "Protocolo del moderador de Logic Colosseum (Fase 0, turnos, guardia y reporte).",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/moderator.md"),
    },
    SkillResource {
        uri: "skill://colosseum/references/red-team.md",
        name: "colosseum-red-team",
        description: "Formato Red Teaming de Logic Colosseum para atacar planes o arquitecturas.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/references/red-team.md"),
    },
    SkillResource {
        uri: "skill://colosseum/references/dialectic.md",
        name: "colosseum-dialectic",
        description: "Formato Dialéctica de Logic Colosseum para diseñar a partir de una propuesta.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/references/dialectic.md"),
    },
    SkillResource {
        uri: "skill://colosseum/references/lincoln-douglas.md",
        name: "colosseum-lincoln-douglas",
        description: "Formato Lincoln-Douglas de Logic Colosseum para elegir entre dos opciones.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/references/lincoln-douglas.md"),
    },
    SkillResource {
        uri: "skill://colosseum/references/british-parliamentary.md",
        name: "colosseum-british-parliamentary",
        description: "Formato Parlamentario Británico de Logic Colosseum para explorar ideas abiertas.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/references/british-parliamentary.md"),
    },
    SkillResource {
        uri: "skill://colosseum/references/models.md",
        name: "colosseum-models",
        description: "Catálogo de familias, harnesses y reglas de diversidad de modelos en Colosseum.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/references/models.md"),
    },
    SkillResource {
        uri: "skill://colosseum/templates/verdict.md",
        name: "colosseum-verdict-template",
        description: "Plantilla de veredicto del juez de Logic Colosseum.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/templates/verdict.md"),
    },
    SkillResource {
        uri: "skill://colosseum/templates/outcomes.md",
        name: "colosseum-outcomes-template",
        description: "Plantilla de seguimiento de predicciones medibles de Logic Colosseum.",
        mime_type: "text/markdown",
        content: include_str!("../../assets/colosseum/templates/outcomes.md"),
    },
];

pub fn resource_list_result_json() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        serde_json::to_string(&json!({ "resources": resource_definitions() }))
            .unwrap_or_else(|_| "{\"resources\":[]}".to_string())
    })
}

pub fn prompt_list_result_json() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        serde_json::to_string(&json!({ "prompts": prompt_definitions() }))
            .unwrap_or_else(|_| "{\"prompts\":[]}".to_string())
    })
}

pub fn read_resource_result_json(uri: &str) -> Result<&'static str, String> {
    static CACHE: OnceLock<Vec<OnceLock<String>>> = OnceLock::new();
    let idx = RESOURCES
        .iter()
        .position(|item| item.uri == uri)
        .ok_or_else(|| format!("Recurso no encontrado: {uri}"))?;
    let slots = CACHE.get_or_init(|| (0..RESOURCES.len()).map(|_| OnceLock::new()).collect());
    let cached = slots[idx].get_or_init(|| {
        let res = &RESOURCES[idx];
        serde_json::to_string(&json!({
            "contents": [{
                "uri": res.uri,
                "mimeType": res.mime_type,
                "text": res.content
            }]
        }))
        .unwrap_or_else(|_| "{\"contents\":[]}".to_string())
    });
    Ok(cached.as_str())
}

pub fn resource_definitions() -> Value {
    let items: Vec<Value> = RESOURCES
        .iter()
        .map(|res| {
            json!({
                "uri": res.uri,
                "name": res.name,
                "description": res.description,
                "mimeType": res.mime_type
            })
        })
        .collect();
    Value::Array(items)
}

pub fn read_resource(uri: &str) -> Result<Value, String> {
    let res = RESOURCES
        .iter()
        .find(|item| item.uri == uri)
        .ok_or_else(|| format!("Recurso no encontrado: {uri}"))?;
    Ok(json!({
        "contents": [{
            "uri": res.uri,
            "mimeType": res.mime_type,
            "text": res.content
        }]
    }))
}

pub fn prompt_definitions() -> Value {
    json!([
        {
            "name": "parlamento_session",
            "description": "Inicia y orquesta una sesión de Parlamento conectando las herramientas MCP con tareas hijas.",
            "arguments": [
                {
                    "name": "topic",
                    "description": "Propuesta, plan o decisión a deliberar en Parlamento.",
                    "required": true
                },
                {
                    "name": "project_path",
                    "description": "Ruta del proyecto destino (opcional; por defecto el workspace activo).",
                    "required": false
                },
                {
                    "name": "track",
                    "description": "Carril opcional: fast_track, committee, urgent o plenary_colosseum.",
                    "required": false
                }
            ]
        },
        {
            "name": "colosseum_debate",
            "description": "Ejecuta un debate adversarial multi-modelo de Logic Colosseum con moderador y juez separados.",
            "arguments": [
                {
                    "name": "topic",
                    "description": "Plan, arquitectura o dilema a debatir en Logic Colosseum.",
                    "required": true
                },
                {
                    "name": "format",
                    "description": "Formato opcional: red-team, dialectic, lincoln-douglas o british-parliamentary (por defecto red-team).",
                    "required": false
                }
            ]
        },
        {
            "name": "segunda_mirada",
            "description": "Aplica una segunda mirada externa sobre un pedido, entrega o corrección y propone el siguiente escalón o regla permanente.",
            "arguments": [
                {
                    "name": "request",
                    "description": "Pedido original, decreto promulgado o corrección realizada por el humano.",
                    "required": true
                },
                {
                    "name": "delivery",
                    "description": "Entrega o respuesta del agente ejecutor (opcional; si se omite se deduce modo antes o después).",
                    "required": false
                },
                {
                    "name": "mode",
                    "description": "Modo opcional: antes, durante o despues (por defecto se deduce del material).",
                    "required": false
                }
            ]
        },
        {
            "name": "supervisor_checkpoint",
            "description": "Orquesta un checkpoint determinista sobre 2-4 workers en worktrees aislados y prepara el resumen ejecutivo para aprobación humana.",
            "arguments": [
                {
                    "name": "goal",
                    "description": "Objetivo del lote de workers a supervisar.",
                    "required": true
                },
                {
                    "name": "workers",
                    "description": "Cantidad de workers aislados (2-4; por defecto 2).",
                    "required": false
                }
            ]
        }
    ])
}

pub fn get_prompt(name: &str, arguments: &Value) -> Result<Value, String> {
    match name {
        "parlamento_session" => {
            let topic = req_arg(arguments, "topic")?;
            let project_path = opt_arg(arguments, "project_path").unwrap_or(".");
            let track_line = opt_arg(arguments, "track")
                .map(|track| format!("\n- Carril sugerido: `{track}`"))
                .unwrap_or_default();
            let driver = RESOURCES[0].content;
            let text = format!(
                "Sigue el protocolo de Parlamento para deliberar esta tarea:\n- Proyecto: `{project_path}`\n- Tema: {topic}{track_line}\n\n---\n\n{driver}"
            );
            Ok(json!({
                "description": "Orquestación de sesión de Parlamento",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }]
            }))
        }
        "colosseum_debate" => {
            let topic = req_arg(arguments, "topic")?;
            let format = opt_arg(arguments, "format").unwrap_or("red-team");
            let format_uri = match format {
                "red-team" => "skill://colosseum/references/red-team.md",
                "dialectic" => "skill://colosseum/references/dialectic.md",
                "lincoln-douglas" => "skill://colosseum/references/lincoln-douglas.md",
                "british-parliamentary" => "skill://colosseum/references/british-parliamentary.md",
                other => {
                    return Err(format!(
                        "Formato de Colosseum inválido `{other}`. Usa red-team, dialectic, lincoln-douglas o british-parliamentary."
                    ));
                }
            };
            let moderator = find_content("skill://colosseum/moderator.md");
            let format_doc = find_content(format_uri);
            let text = format!(
                "Modera un debate de Logic Colosseum ({format}) sobre:\n{topic}\n\nConsulta también `skill://colosseum/references/models.md` y `skill://colosseum/templates/verdict.md`.\n\n---\n\n{moderator}\n\n---\n\n{format_doc}"
            );
            Ok(json!({
                "description": format!("Debate Logic Colosseum ({format})"),
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }]
            }))
        }
        "segunda_mirada" => {
            let request = req_arg(arguments, "request")?;
            let delivery_block = opt_arg(arguments, "delivery")
                .map(|delivery| format!("\n\nEntrega o respuesta recibida:\n{delivery}"))
                .unwrap_or_default();
            let mode_line = match opt_arg(arguments, "mode") {
                None => String::new(),
                Some(mode @ ("antes" | "durante" | "despues")) => {
                    format!("\n- Modo sugerido: `{mode}`")
                }
                Some(other) => {
                    return Err(format!(
                        "Modo de segunda_mirada inválido `{other}`. Usa antes, durante o despues."
                    ));
                }
            };
            let guide = find_content("skill://parlamento/segunda-mirada.md");
            let text = format!(
                "Aplica el protocolo de Segunda Mirada sobre el siguiente material:{mode_line}\n\nPedido original / decreto / corrección:\n{request}{delivery_block}\n\n---\n\n{guide}"
            );
            Ok(json!({
                "description": "Supervisión externa (Segunda Mirada)",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }]
            }))
        }
        "supervisor_checkpoint" => {
            let goal = req_arg(arguments, "goal")?;
            let workers = opt_arg(arguments, "workers").unwrap_or("2");
            let guide = find_content("skill://parlamento/supervisor.md");
            let text = format!(
                "Aplica el protocolo de supervisor por checkpoints:\n- Objetivo: {goal}\n- Workers aislados (tope 2-4): {workers}\n\n---\n\n{guide}"
            );
            Ok(json!({
                "description": "Supervisor por checkpoints sobre worktrees",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": text
                    }
                }]
            }))
        }
        other => Err(format!("Prompt no encontrado: {other}")),
    }
}

fn find_content(uri: &str) -> &'static str {
    RESOURCES
        .iter()
        .find(|item| item.uri == uri)
        .map(|item| item.content)
        .unwrap_or("")
}

fn req_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("Falta el argumento obligatorio `{key}`."))
}

fn opt_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
