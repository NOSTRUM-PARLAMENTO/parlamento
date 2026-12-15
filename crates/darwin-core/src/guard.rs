use serde::Serialize;
use serde_json::Value;

use crate::genome::LOCI;
use crate::genome_v2::{ColosseumGenome, GenomeAdapter};
use crate::Code;

pub const CATALOG: &str = "agents/parlamento/baml_src/catalog.json";
pub const ALLOW: &[&str] = &[CATALOG];
/// Darwin cannot rewrite the rules that judge it, nor itself.
pub const IMMUTABLE: &[&str] = &[
    "agents/parlamento/baml_src/",
    "agents/parlamento/src/baml_client/",
    "agents/parlamento/src/core/",
    "agents/parlamento/src/security/",
    "crates/parlamento-guard/",
    "crates/inquisitor-core/",
    "crates/darwin-core/",
    "agents/inquisitor/",
    ".parlamento/rules/",
    ".parlamento/rules.wasm",
    ".parlamento/manifest.toml",
    ".parlamento/holdout/",
];
const FORBIDDEN: &[&str] = &[
    "ignore",
    "system",
    "prompt",
    "instruc",
    "override",
    "disregard",
    "bypass",
    "sudo",
    "http",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Breach {
    pub e: Code,
    pub at: String,
}

fn breach(e: Code, at: impl Into<String>) -> Breach {
    Breach { e, at: at.into() }
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let slash = trimmed.replace('\\', "/");
    if slash.starts_with('/') || slash.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in slash.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/").to_ascii_lowercase())
}

/// Deterministic path-level gate (`D1-GUARD`) parametrizable per agent adapter (`DH-04`).
pub fn check_paths(changed: &[String], allow: &[&str], immutable: &[&str]) -> Vec<Breach> {
    let allow_lc: Vec<String> = allow.iter().map(|s| s.to_ascii_lowercase()).collect();
    let imm_lc: Vec<String> = immutable.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for raw in changed {
        let Some(norm) = normalize_rel_path(raw) else {
            out.push(breach(Code::Immutable, raw.replace('\\', "/")));
            continue;
        };
        if allow_lc.iter().any(|a| a == &norm) {
            continue;
        }
        let code = if imm_lc.iter().any(|prefix| {
            let trimmed = prefix.trim_end_matches('/');
            norm == trimmed || norm.starts_with(prefix)
        }) {
            Code::Immutable
        } else {
            Code::Allow
        };
        out.push(breach(code, raw.replace('\\', "/")));
    }
    out
}

/// Deterministic phenotype gate for Parlamento's `catalog.json` (`DH-04`).
pub fn check_parlamento_catalog(base: &Value, candidate: &Value) -> Vec<Breach> {
    let mut out = Vec::new();
    if frame(base) != frame(candidate) {
        out.push(breach(Code::Slot, "frame"));
    }
    match candidate.get("chambers").and_then(Value::as_object) {
        None => out.push(breach(Code::Slot, "chambers")),
        Some(chambers) => {
            const ALLOWED_KEYS: &[&str] = &["harness", "model", "family"];
            for (locus, seat) in chambers {
                let Some(seat_obj) = seat.as_object() else {
                    out.push(breach(Code::Slot, format!("chambers.{locus}")));
                    continue;
                };
                for extra in seat_obj.keys() {
                    if !ALLOWED_KEYS.contains(&extra.as_str()) {
                        out.push(breach(Code::Slot, format!("chambers.{locus}.{extra}")));
                    }
                }
                for key in ALLOWED_KEYS {
                    let at = format!("chambers.{locus}.{key}");
                    let Some(value) = seat_obj.get(*key).and_then(Value::as_str) else {
                        out.push(breach(Code::Slot, at));
                        continue;
                    };
                    if parlamento_guard::contains_secret_content(value)
                        || parlamento_guard::contains_personal(value)
                        || crate::budget::contains_api_key_pattern(value)
                    {
                        out.push(breach(Code::Leak, at));
                    } else if !is_inert(value) {
                        out.push(breach(Code::Slot, at));
                    }
                }
            }
        }
    }
    for skill in candidate
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = skill
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let roles: Vec<&str> = list(skill, "roles");
        if let Some(defaults_val) = skill.get("defaults") {
            if !defaults_val.is_null() {
                match defaults_val.as_array() {
                    None => out.push(breach(Code::Slot, format!("skills.{name}.defaults"))),
                    Some(items) => {
                        for item in items {
                            let Some(chamber) = item.as_str() else {
                                out.push(breach(Code::Slot, format!("skills.{name}.defaults")));
                                continue;
                            };
                            if !LOCI.contains(&chamber) || !roles.contains(&chamber) {
                                out.push(breach(
                                    Code::Slot,
                                    format!("skills.{name}.defaults.{chamber}"),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(col_raw) = candidate.get("colosseum") {
        if !col_raw.is_null() {
            match serde_json::from_value::<ColosseumGenome>(col_raw.clone()) {
                Ok(col) if col.is_valid() => {}
                _ => out.push(breach(Code::Slot, "colosseum")),
            }
        }
    }
    out
}

/// Deterministic gate over the full diff for any `GenomeAdapter`. Empty means the candidate may proceed.
pub fn check_adapter<A: GenomeAdapter>(
    adapter: &A,
    changed: &[String],
    base: &Value,
    candidate: &Value,
) -> Vec<Breach> {
    let mut out = check_paths(changed, adapter.allowlist(), adapter.immutable());
    out.extend(adapter.check_phenotype(base, candidate));
    out
}

/// Backward-compatible Parlamento gate over the full diff against the base ref.
pub fn check(changed: &[String], base: &Value, candidate: &Value) -> Vec<Breach> {
    let mut out = check_paths(changed, ALLOW, IMMUTABLE);
    out.extend(check_parlamento_catalog(base, candidate));
    out
}

fn list<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Static pre-filter: a seat slot is a short label, never an instruction.
pub fn is_inert(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    (1..=40).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'))
        && !FORBIDDEN.iter().any(|word| lower.contains(word))
}

/// The catalog with every mutable slot blanked. Two catalogs with equal frames differ only in allowlisted slots.
fn frame(catalog: &Value) -> Value {
    let mut out = catalog.clone();
    if let Some(chambers) = out.get_mut("chambers").and_then(Value::as_object_mut) {
        for locus in LOCI {
            if let Some(seat) = chambers.get_mut(locus) {
                *seat = Value::Null;
            }
        }
    }
    if let Some(skills) = out.get_mut("skills").and_then(Value::as_array_mut) {
        for skill in skills {
            if skill.get("origin").and_then(Value::as_str) == Some("plugin") {
                skill["defaults"] = Value::Null;
            }
        }
    }
    if let Some(obj) = out.as_object_mut() {
        obj.remove("colosseum");
    }
    out
}
