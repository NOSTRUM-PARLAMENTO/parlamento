//! Puerta humana: permisos que el agente no puede concederse a sí mismo.
//!
//! 1. Un agente pide una operación con puerta (`census scan`, `adopt`, `reset`) y recibe
//!    `E_CONSENT` con un `relay` para el humano y el id de la solicitud.
//! 2. El humano ejecuta `parlamento gate` en su terminal. El comando se niega sin TTY, muestra la
//!    solicitud y, si el humano la aprueba, imprime un código de un solo uso.
//! 3. El agente repite la operación con ese código. Rust compara su SHA-256 y borra la solicitud.
//!
//! Solo se guarda el hash del código, nunca el código. Modelo de amenaza: frena a un agente que
//! decide por su cuenta que tiene permiso. No frena a un proceso con los permisos del usuario que
//! simule una terminal o edite estos archivos.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const GATE_DIR_ENV: &str = "PARLAMENTO_GATE_DIR";
const TTL_SECS: u64 = 600;
const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub op: String,
    pub detail: Value,
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<u64>,
}

pub fn gate_dir() -> Result<PathBuf, String> {
    super::user_config_dir(GATE_DIR_ENV, "gates")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha(id: &str, code: &str) -> String {
    crate::engine::cache::sha256_hex(format!("{id}:{}", normalize(code)).as_bytes())
}

fn normalize(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Solicitudes vigentes (las vencidas se borran al leer).
pub fn pending(dir: &Path) -> Result<Vec<Request>, String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(request) = serde_json::from_str::<Request>(&text) else { continue };
        if now().saturating_sub(request.created) > TTL_SECS {
            let _ = fs::remove_file(&path);
            continue;
        }
        out.push(request);
    }
    out.sort_by_key(|r| r.created);
    Ok(out)
}

fn save(dir: &Path, request: &Request) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(request).map_err(|e| e.to_string())?;
    fs::write(dir.join(format!("{}.json", request.id)), text).map_err(|e| e.to_string())
}

/// Abre (o reutiliza) la solicitud de `op` y devuelve el error `E_CONSENT` para el agente.
pub fn ask(dir: &Path, op: &str, detail: Value) -> Result<String, String> {
    let existing = pending(dir)?.into_iter().find(|r| r.op == op);
    let request = match existing {
        Some(request) => request,
        None => {
            let request = Request {
                id: uuid::Uuid::new_v4().simple().to_string()[..8].to_string(),
                op: op.into(),
                detail: detail.clone(),
                created: now(),
                code_sha256: None,
                approved_at: None,
            };
            save(dir, &request)?;
            request
        }
    };
    Ok(json!({
        "e": "E_CONSENT",
        "d": {
            "op": op,
            "gate": request.id,
            "relay": format!(
                "Parlamento necesita tu permiso para `{op}`. Si estás de acuerdo, ejecuta `parlamento gate` en tu terminal y dime el código que te muestre."
            ),
            "detail": detail,
            "then": "repite la operación con el código: `--code <código>` (MCP: `code`)",
            "expires_in_s": TTL_SECS.saturating_sub(now().saturating_sub(request.created)),
        }
    })
    .to_string())
}

/// Genera el código de una solicitud aprobada. Solo lo llama `parlamento gate` con TTY.
pub fn approve(dir: &Path, id: &str) -> Result<String, String> {
    let mut request = pending(dir)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| format!("Solicitud {id} inexistente o vencida."))?;
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let raw: String = bytes
        .iter()
        .take(8)
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect();
    let code = format!("{}-{}", &raw[..4], &raw[4..]);
    request.code_sha256 = Some(sha(&request.id, &code));
    request.approved_at = Some(now());
    save(dir, &request)?;
    Ok(code)
}

pub fn deny(dir: &Path, id: &str) -> Result<(), String> {
    match fs::remove_file(dir.join(format!("{id}.json"))) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Consume el código: válido una sola vez, solo para `op` y antes de vencer.
pub fn redeem(dir: &Path, op: &str, code: &str) -> Result<(), String> {
    let found = pending(dir)?.into_iter().find(|r| {
        r.op == op && r.code_sha256.as_deref() == Some(sha(&r.id, code).as_str())
    });
    match found {
        Some(request) => deny(dir, &request.id),
        None => {
            // Deja abierta una solicitud para que el humano pueda aprobar de nuevo.
            let gate = ask(dir, op, json!({}))?;
            let id = serde_json::from_str::<Value>(&gate).ok().and_then(|v| v["d"]["gate"].as_str().map(String::from));
            Err(json!({
            "e": "E_CONSENT",
            "d": {
                "op": op,
                "why": "código inválido, vencido o de otra operación",
                "gate": id,
                "relay": format!("El código no sirve para `{op}`. Ejecuta `parlamento gate` de nuevo y dime el código nuevo."),
            }
        })
        .to_string())
        }
    }
}

/// `consent` del agente: `None` abre la solicitud; `Some(code)` la canjea.
pub fn check(op: &str, code: Option<&str>, detail: Value) -> Result<(), String> {
    let dir = gate_dir()?;
    match code {
        Some(code) => redeem(&dir, op, code),
        None => Err(ask(&dir, op, detail)?),
    }
}
