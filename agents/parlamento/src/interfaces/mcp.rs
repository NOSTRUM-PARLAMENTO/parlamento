use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Value};

use crate::core::chambers::Committee;
use crate::core::evals::UsedModel;
use crate::core::workflow::assert_chamber;
use crate::engine::{acta, graph_ops};
use crate::interfaces::{agentic, cervantes, darwin, skills};
use crate::workspace::{census, gate};
use crate::interfaces::service::{
    self, build_feedback, close_session, ensure_open, guard_session, guard_standalone,
    load_session, parse_track, parse_track_fit, prepare, promulgate_session, session_status,
    today_utc_date, StartOptions,
};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

pub fn run_stdio() -> Result<i32, String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::with_capacity(64 * 1024, stdin.lock());
    let writer = BufWriter::with_capacity(64 * 1024, stdout.lock());
    serve(reader, writer)?;
    Ok(0)
}

fn tools_list_result_json() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        serde_json::to_string(&json!({ "tools": tool_definitions() }))
            .unwrap_or_else(|_| "{\"tools\":[]}".to_string())
    })
}

fn write_rpc_ok_raw<W: Write>(writer: &mut W, id: &Value, result_json: &str) -> Result<(), String> {
    writer
        .write_all(b"{\"id\":")
        .map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut *writer, id).map_err(|error| error.to_string())?;
    writer
        .write_all(b",\"jsonrpc\":\"2.0\",\"result\":")
        .map_err(|error| error.to_string())?;
    writer
        .write_all(result_json.as_bytes())
        .map_err(|error| error.to_string())?;
    writer
        .write_all(b"}\n")
        .map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())
}

pub fn serve<R: BufRead, W: Write>(mut reader: R, mut writer: W) -> Result<(), String> {
    let mut line = String::with_capacity(4096);
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("Error leyendo stdin MCP: {error}"))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message = match serde_json::from_str::<Value>(trimmed) {
            Ok(message) => message,
            Err(error) => {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {error}")
                    }
                });
                serde_json::to_writer(&mut writer, &payload).map_err(|e| e.to_string())?;
                writer.write_all(b"\n").map_err(|e| e.to_string())?;
                writer.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };
        if let (Some(req_id), Some(method)) =
            (message.get("id"), message.get("method").and_then(Value::as_str))
        {
            match method {
                "ping" => {
                    write_rpc_ok_raw(&mut writer, req_id, "{}")?;
                    continue;
                }
                "tools/list" => {
                    write_rpc_ok_raw(&mut writer, req_id, tools_list_result_json())?;
                    continue;
                }
                "resources/list" => {
                    write_rpc_ok_raw(&mut writer, req_id, skills::resource_list_result_json())?;
                    continue;
                }
                "prompts/list" => {
                    write_rpc_ok_raw(&mut writer, req_id, skills::prompt_list_result_json())?;
                    continue;
                }
                "resources/read" => {
                    if let Some(uri) = message
                        .get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(Value::as_str)
                        .filter(|u| !u.trim().is_empty())
                    {
                        if let Ok(result_json) = skills::read_resource_result_json(uri) {
                            write_rpc_ok_raw(&mut writer, req_id, result_json)?;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(payload) = handle_message(&message) {
            serde_json::to_writer(&mut writer, &payload).map_err(|error| error.to_string())?;
            writer.write_all(b"\n").map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub fn handle_message(message: &Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = match message.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            return id.map(|req_id| {
                rpc_error(req_id, -32600, "Invalid Request: falta el campo method")
            });
        }
    };

    // Notificaciones (sin id): no emiten respuesta.
    let Some(req_id) = id else {
        return None;
    };

    // Igual que el original: params/arguments ausentes valen `{}` (Map::new no reserva).
    let empty = Value::Object(serde_json::Map::new());
    let params = message.get("params").unwrap_or(&empty);
    match method {
        "initialize" => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(rpc_ok(
                req_id,
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {},
                        "resources": {},
                        "prompts": {}
                    },
                    "serverInfo": {
                        "name": "parlamento",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ))
        }
        "ping" => Some(rpc_ok(req_id, json!({}))),
        "tools/list" => Some(rpc_ok(req_id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let name = match params.get("name").and_then(Value::as_str) {
                Some(name) => name,
                None => {
                    return Some(rpc_error(
                        req_id,
                        -32602,
                        "Invalid params: falta params.name",
                    ));
                }
            };
            let arguments = params.get("arguments").unwrap_or(&empty);
            Some(rpc_ok(req_id, call_tool(name, arguments)))
        }
        "resources/list" => Some(rpc_ok(
            req_id,
            json!({ "resources": skills::resource_definitions() }),
        )),
        "resources/read" => {
            let uri = match params.get("uri").and_then(Value::as_str) {
                Some(uri) if !uri.trim().is_empty() => uri,
                _ => {
                    return Some(rpc_error(
                        req_id,
                        -32602,
                        "Invalid params: falta params.uri",
                    ));
                }
            };
            match skills::read_resource(uri) {
                Ok(result) => Some(rpc_ok(req_id, result)),
                Err(message) => Some(rpc_error(req_id, -32602, &message)),
            }
        }
        "prompts/list" => Some(rpc_ok(
            req_id,
            json!({ "prompts": skills::prompt_definitions() }),
        )),
        "prompts/get" => {
            let name = match params.get("name").and_then(Value::as_str) {
                Some(name) if !name.trim().is_empty() => name,
                _ => {
                    return Some(rpc_error(
                        req_id,
                        -32602,
                        "Invalid params: falta params.name",
                    ));
                }
            };
            let arguments = params.get("arguments").unwrap_or(&empty);
            match skills::get_prompt(name, arguments) {
                Ok(result) => Some(rpc_ok(req_id, result)),
                Err(message) => Some(rpc_error(req_id, -32602, &message)),
            }
        }
        _ => Some(rpc_error(
            req_id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn tool_ok(value: impl serde::Serialize) -> Value {
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

/// El texto conserva el mensaje; `structuredContent` lleva `{e, why, fix?, retry, exit}`.
fn tool_err(message: impl Into<String>) -> Value {
    let message = message.into();
    let (mut fault, exit) = agentic::fault(&message);
    fault["exit"] = json!(exit);
    json!({
        "content": [{ "type": "text", "text": message }],
        "structuredContent": fault,
        "isError": true
    })
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("Falta el parámetro obligatorio `{key}`."))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn opt_u8(args: &Value, key: &str) -> Result<Option<u8>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let number = value
                .as_u64()
                .ok_or_else(|| format!("Valor inválido para `{key}`: se esperaba entero 1-5"))?;
            u8::try_from(number)
                .map(Some)
                .map_err(|_| format!("Valor fuera de rango para `{key}`: {number}"))
        }
    }
}

fn opt_u64(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Valor inválido para `{key}`: se esperaba un entero no negativo")),
    }
}

fn opt_string_vec(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("Todos los elementos de `{key}` deben ser texto."))
            })
            .collect(),
        Some(_) => Err(format!("`{key}` debe ser un arreglo de texto.")),
    }
}

fn parse_seat_overrides(args: &Value) -> Result<Vec<(String, census::SeatRequest)>, String> {
    match args.get("seats") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(role, value)| {
                serde_json::from_value(value.clone())
                    .map(|request| (role.clone(), request))
                    .map_err(|error| format!("Asiento inválido para {role}: {error}"))
            })
            .collect(),
        Some(_) => Err("`seats` debe ser un objeto rol → {harness, model, family?}.".into()),
    }
}

fn parse_feedback_args(args: &Value) -> Result<Option<crate::core::evals::UserFeedback>, String> {
    let rating = opt_u8(args, "rating")?;
    let track_fit = match opt_str(args, "track_fit") {
        Some(raw) => Some(parse_track_fit(raw)?),
        None => None,
    };
    let note = opt_str(args, "feedback").map(str::to_string);
    build_feedback(rating, track_fit, note)
}

fn call_tool(name: &str, args: &Value) -> Value {
    let result = match dispatch_tool(name, args) {
        Ok(result) => result,
        Err(message) => return tool_err(message),
    };
    match args.get("budget").and_then(Value::as_u64) {
        Some(budget) => fold_result(result, budget as usize),
        None => result,
    }
}

/// `budget`: re-emite el resultado plegado en `{tok, budget, v}` (ver `parlamento_expand`).
fn fold_result(result: Value, budget: usize) -> Value {
    let Some(text) = result["content"][0]["text"].as_str() else {
        return result;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return result;
    };
    match agentic::fold(&value, budget) {
        Ok(folded) => json!({
            "content": [{ "type": "text", "text": folded.to_string() }],
            "isError": false
        }),
        Err(message) => tool_err(message),
    }
}

/// Puerta humana para una operación del censo: sin `code` abre la solicitud y devuelve E_CONSENT.
fn gated(op: &str, args: &Value) -> Result<bool, String> {
    gate::check(op, opt_str(args, "code"), census::notice())?;
    Ok(true)
}

fn dispatch_tool(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "parlamento_start" => {
            let project = req_str(args, "project_path")?.to_string();
            let prompt = req_str(args, "prompt")?.to_string();
            let explicit_track = match opt_str(args, "track") {
                Some(raw) => Some(parse_track(raw)?),
                None => None,
            };
            let committee = match opt_str(args, "committee") {
                Some(raw) => Committee::parse(raw)
                    .ok_or_else(|| format!("Comisión desconocida: {raw}"))?,
                None => Committee::None,
            };
            let high_risk = opt_bool(args, "high_risk", false);
            let irreversible = opt_bool(args, "irreversible", false);
            let urgent = opt_bool(args, "urgent", false);
            let runs_dir = opt_str(args, "runs_dir").map(PathBuf::from);
            let overrides = parse_seat_overrides(args)?;

            let mut session = service::start(StartOptions {
                project,
                prompt,
                explicit_track,
                committee,
                high_risk,
                reversible: !irreversible,
                urgent,
                runs_dir,
            })?;
            let warnings = service::seat_session(&mut session, &overrides)?;
            let mut output = serde_json::to_value(&session).map_err(|error| error.to_string())?;
            output["census"] = census::start_note();
            if !warnings.is_empty() {
                output["seat_warnings"] = json!(warnings);
            }
            Ok(tool_ok(output))
        }
        "parlamento_census" => {
            let dir = census::census_dir()?;
            match opt_str(args, "op").unwrap_or("status") {
                "status" => census::status(&dir).map(tool_ok),
                "scan" => {
                    let declared: Vec<census::DeclaredHarness> = match args.get("harnesses") {
                        None | Some(Value::Null) => Vec::new(),
                        Some(value) => serde_json::from_value(value.clone())
                            .map_err(|error| format!("`harnesses` inválido: {error}"))?,
                    };
                    census::scan(&dir, gated("census.scan", args)?, &declared).map(tool_ok)
                }
                "adopt" => census::adopt(&dir, gated("census.adopt", args)?).map(tool_ok),
                "seat" => {
                    let request = census::SeatRequest {
                        harness: req_str(args, "harness")?.to_string(),
                        model: req_str(args, "model")?.to_string(),
                        family: opt_str(args, "family").map(str::to_string),
                    };
                    census::pin(&dir, req_str(args, "role")?, &request).map(tool_ok)
                }
                "unseat" => census::unpin(&dir, req_str(args, "role")?).map(tool_ok),
                "decline" => census::decline(&dir).map(tool_ok),
                "reset" => census::reset(&dir, gated("census.reset", args)?).map(tool_ok),
                other => Err(format!("Operación de censo desconocida: {other}")),
            }
        }
        "parlamento_status" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let session = load_session(session_dir)?;
            let current = session_status(&session)?;
            Ok(tool_ok(agentic::with_moves(&session, &current, &current)))
        }
        "parlamento_grill" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let mut session = load_session(session_dir)?;
            let answers = match args.get("answers") {
                None | Some(Value::Null) => Default::default(),
                Some(raw) => serde_json::from_value(raw.clone())
                    .map_err(|_| "answers debe ser un objeto {parte: texto}".to_string())?,
            };
            let output = service::grill(&mut session, &answers, opt_str(args, "skip_reason"))?;
            Ok(tool_ok(output))
        }
        "parlamento_prepare" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let chamber = req_str(args, "chamber")?;
            let skills = opt_string_vec(args, "skills")?;
            let session = load_session(session_dir)?;
            let output = prepare(&session, chamber, &skills)?;
            Ok(tool_ok(output))
        }
        "parlamento_accept" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let chamber = assert_chamber(req_str(args, "chamber")?)?.as_str();
            let used = UsedModel::declared(
                opt_str(args, "used_harness"),
                opt_str(args, "used_model"),
                opt_str(args, "used_family"),
                opt_u64(args, "used_tokens")?,
            )?;
            let mut session = load_session(session_dir)?;
            ensure_open(&session)?;

            let raw = if let Some(text) = args.get("response_text").and_then(Value::as_str) {
                let responses_dir = session_dir.join("responses");
                fs::create_dir_all(&responses_dir).map_err(|error| error.to_string())?;
                let file_path = responses_dir.join(format!("{chamber}.txt"));
                fs::write(&file_path, text).map_err(|error| error.to_string())?;
                text.to_string()
            } else if let Some(path) = opt_str(args, "response_file") {
                fs::read_to_string(path).map_err(|error| error.to_string())?
            } else {
                return Err(
                    "Proporciona `response_text` o `response_file` (recomendado).".to_string(),
                );
            };

            let next = service::accept_raw(&mut session, chamber, &raw, used)?;
            Ok(tool_ok(agentic::with_moves(&session, &next, &next)))
        }
        "parlamento_guard" => {
            let publish = opt_bool(args, "publish", false);
            let scan_path = opt_str(args, "scan_path").map(Path::new);
            if let Some(dir) = opt_str(args, "session_dir") {
                if scan_path.is_some() || publish {
                    return Err(service::SESSION_SCAN_ERROR.into());
                }
                let mut session = load_session(Path::new(dir))?;
                let output = guard_session(&mut session)?;
                Ok(tool_ok(agentic::with_moves(&session, &output.status, &output)))
            } else if let Some(path) = scan_path {
                let output = guard_standalone(path, publish)?;
                Ok(tool_ok(output))
            } else {
                Err("Proporciona `session_dir` o `scan_path`.".to_string())
            }
        }
        "parlamento_promulgate" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let mut session = load_session(session_dir)?;
            let target_dir = opt_str(args, "target_dir").map(Path::new);
            let date = opt_str(args, "date")
                .map(str::to_string)
                .unwrap_or_else(today_utc_date);
            let dry_run = opt_bool(args, "dry_run", false);
            let feedback = parse_feedback_args(args)?;
            let report =
                promulgate_session(&mut session, target_dir, &date, dry_run, opt_str(args, "chosen_option"), feedback)?;
            Ok(tool_ok(report))
        }
        "parlamento_close" => {
            let session_dir = Path::new(req_str(args, "session_dir")?);
            let mut session = load_session(session_dir)?;
            let feedback = parse_feedback_args(args)?;
            let record = close_session(&mut session, feedback)?;
            Ok(tool_ok(record))
        }
        "darwin" => darwin::dispatch(args)
            .map(tool_ok)
            .map_err(|fault| fault.to_json().to_string()),
        "parlamento_context" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let project = opt_str(args, "project_path").map(Path::new).unwrap_or(&cwd);
            let query = parlamento_graph::ContextQuery {
                paths: opt_string_vec(args, "paths")?,
                topics: opt_string_vec(args, "topics")?,
                id: opt_str(args, "id").map(String::from),
                max_bytes: args
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize),
                include_inactive: opt_bool(args, "include_inactive", false),
            };
            let result = graph_ops::query_project_context(project, &query)?;
            let mut payload = serde_json::to_value(&result).map_err(|e| e.to_string())?;
            if let Ok(Some(store)) = darwin_core::lessons::LessonStore::open_from_env() {
                if let Ok(matched) = store.match_context(&query.paths, &query.topics) {
                    payload["lessons"] = json!(matched);
                }
            }
            Ok(tool_ok(payload))
        }
        "parlamento_check" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let project = opt_str(args, "project_path").map(Path::new).unwrap_or(&cwd);
            let paths = opt_string_vec(args, "paths")?;
            let report = graph_ops::check_project(project, &paths)?;
            Ok(tool_ok(report))
        }
        "parlamento_prove" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let project = opt_str(args, "project_path").map(Path::new).unwrap_or(&cwd);
            let acta = acta::prove(project, opt_bool(args, "force", false))?;
            Ok(tool_ok(acta))
        }
        "cervantes_check" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let project = opt_str(args, "project_path").map(Path::new).unwrap_or(&cwd);
            if let Some(commit_msg) = opt_str(args, "commit_message") {
                let result = cervantes::check_commit_in_repo(project, commit_msg)?;
                Ok(tool_ok(result))
            } else {
                let file = req_str(args, "path")?;
                let result = cervantes::check_file_in_repo(project, file)?;
                Ok(tool_ok(result))
            }
        }
        "cervantes_rewrite" => {
            let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            let project = opt_str(args, "project_path").map(Path::new).unwrap_or(&cwd);
            let file = req_str(args, "path")?;
            let backend = match opt_str(args, "backend") {
                Some(raw) => cervantes::HeadlessBackend::parse(raw)?,
                None => cervantes::HeadlessBackend::Claude,
            };
            let apply = opt_bool(args, "apply", false);
            let result = cervantes::rewrite_file(project, file, backend, apply)?;
            Ok(tool_ok(result))
        }
        "parlamento_expand" => agentic::expand(req_str(args, "ref")?).map(tool_ok),
        other => Err(format!("Herramienta desconocida: {other}")),
    }
}

pub(crate) fn tool_definitions() -> Value {
    json!([
        {
            "name": "parlamento_start",
            "description": "Inicia una sesión legislativa de Parlamento para un proyecto y una petición. Clasifica el carril por riesgo y crea el expediente de sesión.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Ruta absoluta del proyecto destino."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Petición o decisión que debe deliberar Parlamento."
                    },
                    "track": {
                        "type": "string",
                        "enum": ["fast_track", "committee", "urgent", "plenary_colosseum"],
                        "description": "Carril explícito (opcional; si se omite, Rust clasifica según riesgo, reversibilidad, urgencia y comisión)."
                    },
                    "committee": {
                        "type": "string",
                        "enum": ["none", "tech", "strategy", "ui", "writing"],
                        "description": "Comisión especializada (opcional)."
                    },
                    "high_risk": {
                        "type": "boolean",
                        "description": "Marca la tarea como de alto riesgo."
                    },
                    "irreversible": {
                        "type": "boolean",
                        "description": "Marca la decisión como irreversible (exige pleno con Colosseum, aunque sea urgente)."
                    },
                    "urgent": {
                        "type": "boolean",
                        "description": "Marca la petición como urgente (carril Lectura Única)."
                    },
                    "runs_dir": {
                        "type": "string",
                        "description": "Carpeta base opcional donde guardar las sesiones."
                    },
                    "seats": {
                        "type": "object",
                        "description": "Solo para esta sesión, lo que el usuario pidió ('usa parlamento con <modelo> de <harness>'): rol (lower_house, senate, budget, president, colosseum.blue|red|judge|moderator, colosseum o all) → {harness, model, family?}. Se usa tal cual; las reglas de familias quedan como avisos.",
                        "additionalProperties": {
                            "type": "object",
                            "properties": {
                                "harness": { "type": "string" },
                                "model": { "type": "string" },
                                "family": { "type": "string" }
                            },
                            "required": ["harness", "model"]
                        }
                    }
                },
                "required": ["project_path", "prompt"]
            }
        },
        {
            "name": "parlamento_status",
            "description": "Devuelve el estado actual de una sesión de Parlamento: cámaras pendientes, rondas de debate usadas y si está lista para promulgar.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión devuelta por parlamento_start."
                    }
                },
                "required": ["session_dir"]
            }
        },
        {
            "name": "parlamento_grill",
            "description": "Audiencia Previa determinista (sin LLM): sin respuestas lista las partes del brief que faltan (objetivo, intocable, libre, vara, entrega); con respuestas las añade a la tarea. En committee y plenary_colosseum la cámara baja exige este paso, un brief completo en la petición o skip_reason.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión."
                    },
                    "answers": {
                        "type": "object",
                        "description": "Respuestas del humano por parte del brief.",
                        "properties": {
                            "objetivo": { "type": "string" },
                            "intocable": { "type": "string" },
                            "libre": { "type": "string" },
                            "vara": { "type": "string" },
                            "entrega": { "type": "string" }
                        },
                        "additionalProperties": false
                    },
                    "skip_reason": {
                        "type": "string",
                        "description": "Motivo explícito para omitir la entrevista; queda registrado en session.json."
                    }
                },
                "required": ["session_dir"]
            }
        },
        {
            "name": "parlamento_prepare",
            "description": "Prepara el prompt BAML, la especificación de cámara (harness, modelo, familia), las skills y las reglas para ejecutar una cámara en Deska.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión."
                    },
                    "chamber": {
                        "type": "string",
                        "enum": ["lower_house", "senate", "budget", "president"],
                        "description": "Cámara a preparar."
                    },
                    "skills": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Lista opcional de skills permitidas para sobrescribir las default de la cámara."
                    }
                },
                "required": ["session_dir", "chamber"]
            }
        },
        {
            "name": "parlamento_accept",
            "description": "Valida y acepta la respuesta cruda de una cámara mediante BAML y las 6 reglas parlamentarias en Rust. Rechaza vetos sin alternativa constructiva, resúmenes fuera de límite o hashes inválidos.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión."
                    },
                    "chamber": {
                        "type": "string",
                        "enum": ["lower_house", "senate", "budget", "president"],
                        "description": "Cámara que produjo la respuesta."
                    },
                    "response_text": {
                        "type": "string",
                        "description": "Texto crudo devuelto por el modelo de la cámara."
                    },
                    "response_file": {
                        "type": "string",
                        "description": "Ruta de un archivo con la respuesta del modelo (recomendado: no se recorta)."
                    },
                    "used_harness": {
                        "type": "string",
                        "description": "Harness que respondió, si se conoce."
                    },
                    "used_model": {
                        "type": "string",
                        "description": "Modelo que respondió, aunque no sea el asignado."
                    },
                    "used_family": {
                        "type": "string",
                        "description": "Familia del modelo que respondió."
                    },
                    "used_tokens": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Tokens totales que reporta tu cliente para esta cámara (input+output). Opcional; alimenta Ordalía y la telemetría"
                    }
                },
                "required": ["session_dir", "chamber"]
            }
        },
        {
            "name": "parlamento_guard",
            "description": "Ejecuta el guardia determinista en Rust (crates/parlamento-guard) para detectar secretos y datos personales. Dentro de una sesión escanea solo la tarea y el artefacto; sin sesión, el directorio indicado, respetando .gitignore.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Carpeta de sesión (opcional). Si se indica, registra el recibo del guardia en la sesión."
                    },
                    "scan_path": {
                        "type": "string",
                        "description": "Directorio a escanear sin sesión. Con session_dir se rechaza."
                    },
                    "publish": {
                        "type": "boolean",
                        "description": "Activa las comprobaciones estrictas previas a publicación. Solo con scan_path."
                    }
                }
            }
        },
        {
            "name": "parlamento_promulgate",
            "description": "Compila el PresidentialDecree validado a archivos Markdown (docs/plans/, docs/adr/, parches en docs/00-goals.md y docs/01-roadmap.md) tras verificar que no haya secretos ni datos personales.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión."
                    },
                    "target_dir": {
                        "type": "string",
                        "description": "Directorio destino opcional (por defecto, project_path de la sesión)."
                    },
                    "date": {
                        "type": "string",
                        "description": "Fecha YYYY-MM-DD para los documentos promulgados (por defecto, fecha UTC actual)."
                    },
                    "chosen_option": {
                        "type": "string",
                        "description": "Id de la opción que eligió el humano. Obligatorio en la promulgación real cuando el Decreto trae options; dry_run devuelve el menú."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "Simula la promulgación sin escribir archivos."
                    },
                    "rating": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5,
                        "description": "Valoración opcional del usuario (1 a 5)."
                    },
                    "track_fit": {
                        "type": "string",
                        "enum": ["too_light", "right", "too_heavy"],
                        "description": "Evaluación opcional de si el carril fue adecuado."
                    },
                    "feedback": {
                        "type": "string",
                        "description": "Nota breve opcional del usuario."
                    }
                },
                "required": ["session_dir"]
            }
        },
        {
            "name": "parlamento_close",
            "description": "Cierra o aborta una sesión de Parlamento registrando su evaluación en evals.jsonl.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_dir": {
                        "type": "string",
                        "description": "Ruta de la carpeta de sesión."
                    },
                    "rating": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5,
                        "description": "Valoración opcional (1 a 5)."
                    },
                    "track_fit": {
                        "type": "string",
                        "enum": ["too_light", "right", "too_heavy"],
                        "description": "Evaluación opcional del carril."
                    },
                    "feedback": {
                        "type": "string",
                        "description": "Motivo de cierre o nota opcional."
                    }
                },
                "required": ["session_dir"]
            }
        },
        {
            "name": "darwin",
            "description": "Agent-to-agent evolution of the Parliament catalog genome. 0 LLM calls. Compact JSON in/out; faults as {e,d}. plan with h and k>5 widens one variant only after K=5 consistency (E_CONSIST). Optional repo overrides the working directory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["genesis", "propose", "plan", "evaluate", "select", "express", "guard", "promote", "replay", "archive", "campaign", "auto", "traces", "variance", "auto-adv", "adv-report", "cave", "challenge", "ratchet", "score", "posterior", "export-features", "curate-trajectories", "ledger", "verify-lineage", "export-gbnf", "rejects", "fossils"]
                    }
                },
                "required": ["op"],
                "additionalProperties": true
            }
        },
        {
            "name": "parlamento_context",
            "description": "Consulta el grafo semántico (.parlamento/graph/) filtrado por rutas, temas o ID. Incluye siempre decisiones globales activas con tope de bytes y metadatos de truncado.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Ruta del proyecto (por defecto directorio actual)."
                    },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Rutas tocadas para incluir decisiones ligadas por aristas Module."
                    },
                    "topics": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Etiquetas o temas a consultar."
                    },
                    "id": {
                        "type": "string",
                        "description": "ID exacto (ej. ADR-0014) para leer una decisión específica."
                    },
                    "max_bytes": {
                        "type": "integer",
                        "description": "Tope máximo de bytes de la respuesta."
                    },
                    "include_inactive": {
                        "type": "boolean",
                        "description": "Incluir decisiones superadas o deprecadas."
                    }
                }
            }
        },
        {
            "name": "parlamento_check",
            "description": "Valida el proyecto contra .parlamento/manifest.toml y el módulo WASM compilado a 0 tokens (sin invocar cargo). Falla con E_RULES_STALE si cambiaron las fuentes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Ruta del proyecto (por defecto directorio actual)."
                    },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Rutas modificadas opcionales."
                    }
                }
            }
        },
        {
            "name": "parlamento_prove",
            "description": "El único comando de prueba (Acta). Corre en orden fijo los pasos de .parlamento/prove.toml, se detiene en el primer fallo y devuelve `line`: una línea PASS/FAIL, y en FAIL `archivo:línea` de cada fallo y la ruta del log. Lo que no cambió queda sellado y no se repite; por eso volver a llamarlo sin cambios es instantáneo. Lee `line` y actúa: no abras el log salvo que `line` no baste.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Raíz del proyecto (por defecto directorio actual)."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Ignora los sellos y corre todo. Casi nunca hace falta."
                    }
                }
            }
        },
        {
            "name": "parlamento_census",
            "description": "Censo de la máquina: harnesses, modelos y equipo, y la investidura de cada cámara y rol de logic-colosseum (Rust determinista, 0 tokens). `scan`, `adopt` y `reset` pasan por la puerta humana: sin `code` devuelven E_CONSENT con un `relay` que le das al usuario tal cual; él ejecuta `parlamento gate` en su terminal y te dice el código, que vale una vez. Nunca inventes ni reutilices un código. `seat`/`unseat` fijan lo que el usuario pide ('usa parlamento con <modelo> de <harness>') y se usan tal cual. `decline` registra que el usuario no quiere censo.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["status", "scan", "adopt", "seat", "unseat", "decline", "reset"],
                        "description": "Operación (por defecto status)."
                    },
                    "code": {
                        "type": "string",
                        "description": "scan/adopt/reset: código de un solo uso que el usuario obtuvo con `parlamento gate`."
                    },
                    "harnesses": {
                        "type": "array",
                        "description": "Harnesses que `tasks_list` de Deska ofrece, aunque su binario no esté en el PATH.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "harness": { "type": "string" },
                                "models": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["harness"]
                        }
                    },
                    "role": {
                        "type": "string",
                        "description": "seat/unseat: lower_house, senate, budget, president, colosseum.blue|red|judge|moderator, colosseum o all."
                    },
                    "harness": { "type": "string", "description": "seat: harness (claude, codex, antigravity, cursor, ollama…)." },
                    "model": { "type": "string", "description": "seat: modelo tal como lo nombra el usuario." },
                    "family": { "type": "string", "description": "seat: familia (opcional; se infiere del nombre)." }
                }
            }
        },
        {
            "name": "parlamento_expand",
            "description": "Devuelve completo un nodo plegado por `budget` (`@vista#/puntero`). Toda herramienta acepta `budget` (tokens aproximados) y entonces responde {tok, budget, v}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ref": { "type": "string", "description": "Referencia `@vista#/puntero` tal como aparece en `v`." }
                },
                "required": ["ref"]
            }
        },
        {
            "name": "cervantes_check",
            "description": "Valida un archivo Markdown o un mensaje de commit contra las reglas deterministas ES/EN de Cervantes a 0 tokens usando `.cervantes.toml`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Ruta del proyecto (por defecto directorio actual)."
                    },
                    "path": {
                        "type": "string",
                        "description": "Ruta relativa del archivo Markdown a validar."
                    },
                    "commit_message": {
                        "type": "string",
                        "description": "Mensaje de commit a validar (alternativa a `path`)."
                    }
                }
            }
        },
        {
            "name": "cervantes_rewrite",
            "description": "Reescribe y comprime un documento Markdown (ES/EN) bajo pedido explícito del usuario usando contrato BAML + CLI headless (claude o cursor-agent) y re-validación determinista en Rust.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_path": {
                        "type": "string",
                        "description": "Ruta del proyecto (por defecto directorio actual)."
                    },
                    "path": {
                        "type": "string",
                        "description": "Ruta relativa del archivo Markdown a reescribir."
                    },
                    "backend": {
                        "type": "string",
                        "enum": ["claude", "cursor"],
                        "description": "CLI headless a invocar (por defecto `claude`)."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "Si es true, sobrescribe el archivo solo si pasa la re-validación determinista."
                    }
                },
                "required": ["path"]
            }
        }
    ])
}
