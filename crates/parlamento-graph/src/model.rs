use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Module,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Module => "module",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraSection {
    pub heading: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub status: String,
    pub date: String,
    pub scope: Scope,
    pub deciders: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_metadata: Vec<String>,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub decision: String,
    #[serde(default)]
    pub alternatives_considered: String,
    #[serde(default)]
    pub consequences: String,
    #[serde(default)]
    pub references: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sections: Vec<ExtraSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_order: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl Decision {
    pub fn is_active(&self) -> bool {
        let s = self.status.trim();
        s.eq_ignore_ascii_case("aceptado")
            || s.eq_ignore_ascii_case("accepted")
            || s.eq_ignore_ascii_case("propuesto")
            || s.eq_ignore_ascii_case("proposed")
    }

    pub(crate) fn summary_slice(&self) -> (&str, bool) {
        let first = self
            .decision
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(&self.title);
        let trimmed = first.trim_start_matches("- ").trim();
        if trimmed.len() > 220 {
            let mut end = 220;
            while !trimmed.is_char_boundary(end) {
                end -= 1;
            }
            (&trimmed[..end], true)
        } else {
            (trimmed, false)
        }
    }

    pub fn summary_line(&self) -> String {
        let (slice, ellipsis) = self.summary_slice();
        if ellipsis {
            let mut out = String::with_capacity(slice.len() + 3);
            out.push_str(slice);
            out.push_str("...");
            out
        } else {
            slice.to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleNode {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invariant {
    pub id: String,
    pub title: String,
    pub scope: Scope,
    pub rule_id: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Supersedes,
    Constrains,
    Implements,
    DependsOn,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graph {
    #[serde(default)]
    pub decisions: BTreeMap<String, Decision>,
    #[serde(default)]
    pub modules: BTreeMap<String, ModuleNode>,
    #[serde(default)]
    pub invariants: BTreeMap<String, Invariant>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn canonicalize(&mut self) {
        for decision in self.decisions.values_mut() {
            sort_and_dedup_if_needed(&mut decision.tags);
        }
        for module in self.modules.values_mut() {
            sort_and_dedup_if_needed(&mut module.paths);
            sort_and_dedup_if_needed(&mut module.tags);
        }
        for inv in self.invariants.values_mut() {
            sort_and_dedup_if_needed(&mut inv.tags);
        }
        sort_and_dedup_if_needed(&mut self.edges);
    }

    pub fn canonical_toml(&self) -> Result<String, String> {
        let mut cloned = self.clone();
        cloned.canonicalize();
        let raw = toml::to_string(&cloned).map_err(|e| format!("TOML serialize error: {e}"))?;
        Ok(raw.replace("\r\n", "\n"))
    }

    pub fn graph_hash(&self) -> Result<String, String> {
        let canonical = self.canonical_toml()?;
        let mut hasher = Sha256::new();
        hasher.update(canonical.as_bytes());
        Ok(hex_lower(&hasher.finalize()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub graph_hash: String,
    pub rules_source_hash: String,
    pub wasm_hash: String,
    #[serde(default = "default_wasm_path")]
    pub wasm_path: String,
}

fn default_wasm_path() -> String {
    ".parlamento/rules.wasm".to_string()
}

pub(crate) fn sort_and_dedup_if_needed<T: Ord>(v: &mut Vec<T>) {
    if v.len() <= 1 || v.windows(2).all(|w| w[0] < w[1]) {
        return;
    }
    v.sort();
    v.dedup();
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
