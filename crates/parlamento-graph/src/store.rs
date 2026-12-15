use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{
    hex_lower, Decision, Edge, Graph, Invariant, Manifest, ModuleNode, SCHEMA_VERSION,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    MissingManifest(String),
    InvalidManifest(String),
    GraphDrift { expected: String, actual: String },
    RulesStale { reason: String },
    Io(String),
    Parse(String),
}

impl GraphError {
    pub fn code(&self) -> &'static str {
        match self {
            GraphError::MissingManifest(_) => "E_MANIFEST_MISSING",
            GraphError::InvalidManifest(_) => "E_MANIFEST_INVALID",
            GraphError::GraphDrift { .. } => "E_GRAPH_DRIFT",
            GraphError::RulesStale { .. } => "E_RULES_STALE",
            GraphError::Io(_) => "E_IO",
            GraphError::Parse(_) => "E_PARSE",
        }
    }
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::MissingManifest(msg) => write!(f, "E_MANIFEST_MISSING: {msg}"),
            GraphError::InvalidManifest(msg) => write!(f, "E_MANIFEST_INVALID: {msg}"),
            GraphError::GraphDrift { expected, actual } => {
                write!(f, "E_GRAPH_DRIFT: manifest={expected}, actual={actual}")
            }
            GraphError::RulesStale { reason } => write!(f, "E_RULES_STALE: {reason}"),
            GraphError::Io(msg) => write!(f, "E_IO: {msg}"),
            GraphError::Parse(msg) => write!(f, "E_PARSE: {msg}"),
        }
    }
}

impl std::error::Error for GraphError {}

#[derive(Debug, Default, Serialize, Deserialize)]
struct EdgesFile {
    #[serde(default)]
    edges: Vec<Edge>,
}

pub fn parlamento_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".parlamento")
}

pub fn manifest_path(repo_root: &Path) -> PathBuf {
    parlamento_dir(repo_root).join("manifest.toml")
}

pub fn graph_dir(repo_root: &Path) -> PathBuf {
    parlamento_dir(repo_root).join("graph")
}

pub fn rules_dir(repo_root: &Path) -> PathBuf {
    parlamento_dir(repo_root).join("rules")
}

pub fn load_manifest(repo_root: &Path) -> Result<Manifest, GraphError> {
    let path = manifest_path(repo_root);
    if !path.is_file() {
        return Err(GraphError::MissingManifest(format!(
            "No existe {}",
            path.display()
        )));
    }
    let raw = fs::read_to_string(&path).map_err(|e| GraphError::Io(e.to_string()))?;
    let manifest: Manifest = toml::from_str(&raw).map_err(|e| GraphError::Parse(e.to_string()))?;
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(GraphError::InvalidManifest(format!(
            "schema_version {} no soportada (esperada {SCHEMA_VERSION})",
            manifest.schema_version
        )));
    }
    if manifest.rules_source_hash.trim().is_empty() {
        return Err(GraphError::InvalidManifest(
            "falta rules_source_hash en manifest.toml".into(),
        ));
    }
    if manifest.wasm_hash.trim().is_empty() {
        return Err(GraphError::InvalidManifest(
            "falta wasm_hash en manifest.toml".into(),
        ));
    }
    Ok(manifest)
}

pub fn save_manifest(repo_root: &Path, manifest: &Manifest) -> Result<(), GraphError> {
    let path = manifest_path(repo_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| GraphError::Io(e.to_string()))?;
    }
    let raw = toml::to_string_pretty(manifest)
        .map_err(|e| GraphError::Parse(e.to_string()))?
        .replace("\r\n", "\n");
    fs::write(&path, raw).map_err(|e| GraphError::Io(e.to_string()))
}

pub fn load_graph(repo_root: &Path) -> Result<Graph, GraphError> {
    let base = graph_dir(repo_root);
    let mut graph = Graph::default();

    let decisions_dir = base.join("nodes").join("decisions");
    if decisions_dir.is_dir() {
        for path in sorted_toml_files(&decisions_dir)? {
            let raw = fs::read_to_string(&path).map_err(|e| GraphError::Io(e.to_string()))?;
            let node: Decision = toml::from_str(&raw)
                .map_err(|e| GraphError::Parse(format!("{}: {e}", path.display())))?;
            graph.decisions.insert(node.id.clone(), node);
        }
    }

    let modules_dir = base.join("nodes").join("modules");
    if modules_dir.is_dir() {
        for path in sorted_toml_files(&modules_dir)? {
            let raw = fs::read_to_string(&path).map_err(|e| GraphError::Io(e.to_string()))?;
            let node: ModuleNode = toml::from_str(&raw)
                .map_err(|e| GraphError::Parse(format!("{}: {e}", path.display())))?;
            graph.modules.insert(node.id.clone(), node);
        }
    }

    let invariants_dir = base.join("nodes").join("invariants");
    if invariants_dir.is_dir() {
        for path in sorted_toml_files(&invariants_dir)? {
            let raw = fs::read_to_string(&path).map_err(|e| GraphError::Io(e.to_string()))?;
            let node: Invariant = toml::from_str(&raw)
                .map_err(|e| GraphError::Parse(format!("{}: {e}", path.display())))?;
            graph.invariants.insert(node.id.clone(), node);
        }
    }

    let edges_file = base.join("edges").join("edges.toml");
    if edges_file.is_file() {
        let raw = fs::read_to_string(&edges_file).map_err(|e| GraphError::Io(e.to_string()))?;
        let parsed: EdgesFile = toml::from_str(&raw)
            .map_err(|e| GraphError::Parse(format!("{}: {e}", edges_file.display())))?;
        graph.edges = parsed.edges;
    }

    graph.canonicalize();
    Ok(graph)
}

pub fn save_graph(repo_root: &Path, graph: &Graph) -> Result<String, GraphError> {
    let mut canonical = graph.clone();
    canonical.canonicalize();

    let base = graph_dir(repo_root);
    let decisions_dir = base.join("nodes").join("decisions");
    let modules_dir = base.join("nodes").join("modules");
    let invariants_dir = base.join("nodes").join("invariants");
    let edges_dir = base.join("edges");

    for dir in [&decisions_dir, &modules_dir, &invariants_dir, &edges_dir] {
        fs::create_dir_all(dir).map_err(|e| GraphError::Io(e.to_string()))?;
    }

    write_node_dir(&decisions_dir, &canonical.decisions)?;
    write_node_dir(&modules_dir, &canonical.modules)?;
    write_node_dir(&invariants_dir, &canonical.invariants)?;

    let edges_payload = EdgesFile {
        edges: canonical.edges.clone(),
    };
    let edges_toml = toml::to_string_pretty(&edges_payload)
        .map_err(|e| GraphError::Parse(e.to_string()))?
        .replace("\r\n", "\n");
    fs::write(edges_dir.join("edges.toml"), edges_toml)
        .map_err(|e| GraphError::Io(e.to_string()))?;

    compute_graph_hash(&canonical)
}

fn write_node_dir<T: Serialize>(dir: &Path, nodes: &BTreeMap<String, T>) -> Result<(), GraphError> {
    let expected: std::collections::BTreeSet<String> = nodes
        .keys()
        .map(|id| format!("{}.toml", sanitize_filename(id)))
        .collect();

    for existing in sorted_toml_files(dir)? {
        if let Some(name) = existing.file_name().and_then(|s| s.to_str()) {
            if !expected.contains(name) {
                fs::remove_file(&existing).map_err(|e| GraphError::Io(e.to_string()))?;
            }
        }
    }

    for (id, node) in nodes {
        let filename = format!("{}.toml", sanitize_filename(id));
        let raw = toml::to_string_pretty(node)
            .map_err(|e| GraphError::Parse(e.to_string()))?
            .replace("\r\n", "\n");
        fs::write(dir.join(filename), raw).map_err(|e| GraphError::Io(e.to_string()))?;
    }
    Ok(())
}

fn sanitize_filename(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn sorted_toml_files(dir: &Path) -> Result<Vec<PathBuf>, GraphError> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| GraphError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| GraphError::Io(e.to_string()))?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("toml") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

pub fn compute_graph_hash(graph: &Graph) -> Result<String, GraphError> {
    graph.graph_hash().map_err(GraphError::Parse)
}

pub fn compute_rules_source_hash(rules_root: &Path) -> Result<String, GraphError> {
    if !rules_root.is_dir() {
        return Err(GraphError::RulesStale {
            reason: format!("No existe el directorio de reglas {}", rules_root.display()),
        });
    }
    let mut rel_files: Vec<String> = Vec::new();
    for top in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        if rules_root.join(top).is_file() {
            rel_files.push(top.to_string());
        }
    }
    let src_dir = rules_root.join("src");
    if src_dir.is_dir() {
        collect_rs_files(&src_dir, rules_root, &mut rel_files)?;
    }
    rel_files.sort();
    rel_files.dedup();
    if rel_files.is_empty() {
        return Err(GraphError::RulesStale {
            reason: "No hay archivos fuente en .parlamento/rules/".into(),
        });
    }

    let mut hasher = Sha256::new();
    for rel in &rel_files {
        let abs = rules_root.join(rel);
        let raw = fs::read(&abs).map_err(|e| GraphError::Io(e.to_string()))?;
        let normalized = String::from_utf8_lossy(&raw).replace("\r\n", "\n");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(normalized.as_bytes());
        hasher.update(b"\0");
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn collect_rs_files(dir: &Path, root: &Path, out: &mut Vec<String>) -> Result<(), GraphError> {
    for entry in fs::read_dir(dir).map_err(|e| GraphError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| GraphError::Io(e.to_string()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, root, out)?;
        } else if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| GraphError::Io(e.to_string()))?;
            let normalized = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(normalized);
        }
    }
    Ok(())
}

pub fn compute_wasm_hash(wasm_file: &Path) -> Result<String, GraphError> {
    if !wasm_file.is_file() {
        return Err(GraphError::RulesStale {
            reason: format!("No existe el binario WASM {}", wasm_file.display()),
        });
    }
    let bytes = fs::read(wasm_file).map_err(|e| GraphError::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex_lower(&hasher.finalize()))
}

pub fn validate_manifest(repo_root: &Path) -> Result<(Manifest, Graph), GraphError> {
    let manifest = load_manifest(repo_root)?;
    let graph = load_graph(repo_root)?;
    let actual_graph_hash = compute_graph_hash(&graph)?;
    if manifest.graph_hash != actual_graph_hash {
        return Err(GraphError::GraphDrift {
            expected: manifest.graph_hash,
            actual: actual_graph_hash,
        });
    }

    let actual_rules_hash = compute_rules_source_hash(&rules_dir(repo_root))?;
    if manifest.rules_source_hash != actual_rules_hash {
        return Err(GraphError::RulesStale {
            reason: format!(
                "fuentes de reglas modificadas (manifest={}, disco={}); ejecuta `parlamento rules build`",
                &manifest.rules_source_hash[..manifest.rules_source_hash.len().min(12)],
                &actual_rules_hash[..actual_rules_hash.len().min(12)]
            ),
        });
    }

    let wasm_abs = repo_root.join(&manifest.wasm_path);
    let actual_wasm_hash = compute_wasm_hash(&wasm_abs)?;
    if manifest.wasm_hash != actual_wasm_hash {
        return Err(GraphError::RulesStale {
            reason: format!(
                "binario WASM alterado o desfasado (manifest={}, disco={}); ejecuta `parlamento rules build`",
                &manifest.wasm_hash[..manifest.wasm_hash.len().min(12)],
                &actual_wasm_hash[..actual_wasm_hash.len().min(12)]
            ),
        });
    }

    Ok((manifest, graph))
}
