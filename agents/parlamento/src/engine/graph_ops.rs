use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use parlamento_graph::{
    compute_graph_hash, compute_rules_source_hash, compute_wasm_hash, load_graph, load_manifest,
    migrate_adrs, query_context, render_decision, render_human_index, save_graph, save_manifest,
    validate_manifest, ContextQuery, ContextResult, Edge, EdgeKind, Graph, Invariant, Manifest,
    ModuleNode, Scope,
};
use serde::{Deserialize, Serialize};

use crate::engine::cache::{self, CheckCacheKey};
use crate::engine::wasm::{get_or_compile_wasm, run_compiled_wasm, RuleVerdict, WasmLimits};

const GRAPH_RAM_CACHE_CAP: usize = 4;

static GRAPH_CACHE: OnceLock<Mutex<Vec<(PathBuf, String, Graph)>>> = OnceLock::new();

fn graph_cache() -> &'static Mutex<Vec<(PathBuf, String, Graph)>> {
    GRAPH_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn graph_ram_cache_len() -> usize {
    graph_cache().lock().map(|g| g.len()).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReport {
    pub ok: bool,
    pub graph_hash: String,
    pub rules_source_hash: String,
    pub wasm_hash: String,
    pub passed: usize,
    pub failed: usize,
    pub verdicts: Vec<RuleVerdict>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cached: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RulesBuildReport {
    pub wasm_path: String,
    pub wasm_bytes: usize,
    pub graph_hash: String,
    pub rules_source_hash: String,
    pub wasm_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateReport {
    pub migrated: usize,
    pub total_decisions: usize,
    pub graph_hash: String,
    pub readme_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitGraphReport {
    pub manifest_path: String,
    pub rules_dir: String,
    pub graph_hash: String,
    pub rules_source_hash: String,
    pub wasm_hash: String,
}

const INIT_RULES_CARGO_TOML: &str = "[package]\nname = \"parlamento-rules\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[profile.release]\nopt-level = \"z\"\nlto = true\ncodegen-units = 1\npanic = \"abort\"\nstrip = true\n";

const INIT_RULES_LIB_RS: &str = "#![allow(clippy::missing_safety_doc)]\n\n#[no_mangle]\npub extern \"C\" fn alloc(len: i32) -> i32 {\n    if len <= 0 {\n        return 0;\n    }\n    let mut buf = Vec::<u8>::with_capacity(len as usize);\n    let ptr = buf.as_mut_ptr();\n    std::mem::forget(buf);\n    ptr as usize as i32\n}\n\n#[no_mangle]\npub unsafe extern \"C\" fn check(_gp: i32, _gl: i32, _cp: i32, _cl: i32) -> i64 {\n    let out = b\"[{\\\"rule_id\\\":\\\"inv-graph-init\\\",\\\"adr_id\\\":\\\"GLOBAL\\\",\\\"status\\\":\\\"PASS\\\",\\\"message\\\":\\\"Reglas WASM inicializadas.\\\"}]\";\n    let ptr = alloc(out.len() as i32);\n    std::ptr::copy_nonoverlapping(out.as_ptr(), ptr as usize as *mut u8, out.len());\n    ((ptr as u64) << 32 | (out.len() as u64)) as i64\n}\n";

pub fn init_graph(repo_root: &Path) -> Result<InitGraphReport, String> {
    let parlamento_dir = repo_root.join(".parlamento");
    let manifest_file = parlamento_dir.join("manifest.toml");
    if manifest_file.exists() {
        return Err(format!(
            "Ya existe {} (no se sobrescribe un grafo existente).",
            manifest_file.display()
        ));
    }

    let rules_dir = parlamento_dir.join("rules");
    let rules_src = rules_dir.join("src");
    fs::create_dir_all(&rules_src).map_err(|e| e.to_string())?;
    fs::write(rules_dir.join("Cargo.toml"), INIT_RULES_CARGO_TOML).map_err(|e| e.to_string())?;
    fs::write(rules_src.join("lib.rs"), INIT_RULES_LIB_RS).map_err(|e| e.to_string())?;
    fs::write(parlamento_dir.join(".gitignore"), "runs/\n").map_err(|e| e.to_string())?;

    let graph = Graph::default();
    let graph_hash = save_graph(repo_root, &graph).map_err(|e| e.to_string())?;
    let rules_source_hash = compute_rules_source_hash(&rules_dir).map_err(|e| e.to_string())?;
    let wasm_hash = "unbuilt".to_string();
    let manifest = Manifest {
        schema_version: 1,
        graph_hash: graph_hash.clone(),
        rules_source_hash: rules_source_hash.clone(),
        wasm_hash: wasm_hash.clone(),
        wasm_path: ".parlamento/rules.wasm".to_string(),
    };
    save_manifest(repo_root, &manifest).map_err(|e| e.to_string())?;

    Ok(InitGraphReport {
        manifest_path: manifest_file.display().to_string(),
        rules_dir: rules_dir.display().to_string(),
        graph_hash,
        rules_source_hash,
        wasm_hash,
    })
}

pub fn build_rules(repo_root: &Path) -> Result<RulesBuildReport, String> {
    let rules_dir = repo_root.join(".parlamento").join("rules");
    if !rules_dir.join("Cargo.toml").is_file() {
        return Err(format!(
            "No existe crate de reglas en {}",
            rules_dir.display()
        ));
    }

    let mut cmd = Command::new("cargo");
    cmd.current_dir(&rules_dir)
        .args([
            "build",
            "--release",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .env("CARGO_BUILD_JOBS", "2")
        .env(
            "RUSTFLAGS",
            format!("--remap-path-prefix={}=/parlamento-rules", rules_dir.display()),
        );
    if rules_dir.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }

    let output = cmd
        .output()
        .map_err(|e| format!("No se pudo invocar cargo para compilar reglas WASM: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("wasm32-unknown-unknown") {
            return Err(format!(
                "Falta el target wasm32-unknown-unknown (ejecuta `rustup target add wasm32-unknown-unknown`):\n{stderr}"
            ));
        }
        return Err(format!("Error compilando .parlamento/rules:\n{stderr}"));
    }

    let built_wasm = rules_dir
        .join("target")
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("parlamento_rules.wasm");
    if !built_wasm.is_file() {
        return Err(format!(
            "Compilación exitosa pero no se encontró {}",
            built_wasm.display()
        ));
    }

    let dest_wasm = repo_root.join(".parlamento").join("rules.wasm");
    let wasm_bytes = fs::read(&built_wasm).map_err(|e| e.to_string())?;
    fs::write(&dest_wasm, &wasm_bytes).map_err(|e| e.to_string())?;

    let graph = load_graph(repo_root).map_err(|e| e.to_string())?;
    let graph_hash = compute_graph_hash(&graph).map_err(|e| e.to_string())?;
    let rules_source_hash = compute_rules_source_hash(&rules_dir).map_err(|e| e.to_string())?;
    let wasm_hash = compute_wasm_hash(&dest_wasm).map_err(|e| e.to_string())?;

    let manifest = Manifest {
        schema_version: parlamento_graph::model::SCHEMA_VERSION,
        graph_hash: graph_hash.clone(),
        rules_source_hash: rules_source_hash.clone(),
        wasm_hash: wasm_hash.clone(),
        wasm_path: ".parlamento/rules.wasm".into(),
    };
    save_manifest(repo_root, &manifest).map_err(|e| e.to_string())?;

    Ok(RulesBuildReport {
        wasm_path: ".parlamento/rules.wasm".into(),
        wasm_bytes: wasm_bytes.len(),
        graph_hash,
        rules_source_hash,
        wasm_hash,
    })
}

pub fn check_project(repo_root: &Path, touched_paths: &[String]) -> Result<CheckReport, String> {
    let (manifest, graph) = validate_manifest(repo_root).map_err(|e| e.to_string())?;

    let cache_dir = cache::cache_dir_for_repo(repo_root);
    let cache_key = cache_dir
        .as_ref()
        .and_then(|_| parlamento_guard::git::full_tree_fingerprint(repo_root).ok())
        .map(|tree_hash| CheckCacheKey {
            graph_hash: manifest.graph_hash.clone(),
            rules_source_hash: manifest.rules_source_hash.clone(),
            wasm_hash: manifest.wasm_hash.clone(),
            tree_hash,
            touched_hash: cache::hash_touched_paths(touched_paths),
        });

    if let (Some(dir), Some(key)) = (&cache_dir, &cache_key) {
        if let Some(mut hit) = cache::lookup_check(dir, key) {
            hit.cached = true;
            return Ok(hit);
        }
    }

    let wasm_abs = repo_root.join(&manifest.wasm_path);
    let compiled = get_or_compile_wasm(&manifest.wasm_hash, &wasm_abs)?;

    let graph_json = serde_json::to_vec(&graph).map_err(|e| e.to_string())?;
    let changeset_json = build_changeset_json(repo_root, touched_paths)?;

    let verdicts = run_compiled_wasm(
        &compiled,
        &graph_json,
        &changeset_json,
        &WasmLimits::default(),
    )?;
    let passed = verdicts.iter().filter(|v| v.status == "PASS").count();
    let failed = verdicts.iter().filter(|v| v.status != "PASS").count();

    let report = CheckReport {
        ok: failed == 0,
        graph_hash: manifest.graph_hash,
        rules_source_hash: manifest.rules_source_hash,
        wasm_hash: manifest.wasm_hash,
        passed,
        failed,
        verdicts,
        cached: false,
    };

    if let (Some(dir), Some(key)) = (cache_dir, cache_key) {
        let _ = cache::store_check(&dir, key, report.clone());
    }

    Ok(report)
}

pub fn migrate_project_adrs(repo_root: &Path) -> Result<MigrateReport, String> {
    let mut graph = load_graph(repo_root).map_err(|e| e.to_string())?;
    let adr_dir = repo_root.join("docs").join("adr");
    let migrated = migrate_adrs(&adr_dir, &mut graph).map_err(|e| e.to_string())?;

    seed_default_modules_and_invariants(&mut graph);

    let graph_hash = save_graph(repo_root, &graph).map_err(|e| e.to_string())?;

    if let Ok(mut manifest) = load_manifest(repo_root) {
        manifest.graph_hash = graph_hash.clone();
        save_manifest(repo_root, &manifest).map_err(|e| e.to_string())?;
    }

    let readme_content = render_human_index(&graph);
    let readme_path = adr_dir.join("README.md");
    fs::create_dir_all(&adr_dir).map_err(|e| e.to_string())?;
    fs::write(&readme_path, readme_content).map_err(|e| e.to_string())?;

    Ok(MigrateReport {
        migrated,
        total_decisions: graph.decisions.len(),
        graph_hash,
        readme_path: "docs/adr/README.md".into(),
    })
}

pub fn render_adr(repo_root: &Path, id: &str) -> Result<String, String> {
    let graph = load_graph(repo_root).map_err(|e| e.to_string())?;
    let normalized = if id.to_ascii_uppercase().starts_with("ADR-") {
        id.to_ascii_uppercase()
    } else if id.chars().all(|c| c.is_ascii_digit()) {
        format!("ADR-{:04}", id.parse::<u32>().unwrap_or(0))
    } else {
        id.to_string()
    };
    let decision = graph
        .decisions
        .get(&normalized)
        .ok_or_else(|| format!("Decisión no encontrada en el grafo: {normalized}"))?;
    Ok(render_decision(decision))
}

fn graph_stat_signature(repo_root: &Path) -> String {
    let graph_dir = repo_root.join(".parlamento").join("graph");
    let mut entries = Vec::new();
    collect_graph_stats(&graph_dir, &graph_dir, &mut entries);
    entries.sort();
    cache::sha256_hex(entries.join("\n").as_bytes())
}

fn collect_graph_stats(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_graph_stats(base, &path, out);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if let Ok(meta) = entry.metadata() {
                let mtime_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                out.push(format!("{rel}:{}:{mtime_nanos}", meta.len()));
            }
        }
    }
}

pub fn load_graph_cached(repo_root: &Path) -> Result<Graph, String> {
    let key_root = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let sig = graph_stat_signature(&key_root);

    if let Ok(guard) = graph_cache().lock() {
        if let Some((_, cached_sig, graph)) = guard.iter().find(|(r, _, _)| r == &key_root) {
            if cached_sig == &sig {
                return Ok(graph.clone());
            }
        }
    }

    let graph = load_graph(repo_root).map_err(|e| e.to_string())?;
    if let Ok(mut guard) = graph_cache().lock() {
        guard.retain(|(r, _, _)| r != &key_root);
        if guard.len() >= GRAPH_RAM_CACHE_CAP {
            guard.remove(0);
        }
        guard.push((key_root, sig, graph.clone()));
    }
    Ok(graph)
}

pub fn query_project_context(
    repo_root: &Path,
    query: &ContextQuery,
) -> Result<ContextResult, String> {
    let graph = load_graph_cached(repo_root)?;
    query_context(&graph, query).map_err(|e| e.to_string())
}

/// Raw repository facts serialized into `rules.wasm` (`Plan 022` P22-02, Senate Deletion Test).
/// Threshold checks live exclusively inside `.parlamento/rules/src/lib.rs`, never precalculated here.
#[derive(Debug, Clone, Serialize)]
pub struct ChangesetSnapshot {
    pub touched_paths: Vec<String>,
    pub adr_markdown_files: Vec<String>,
    pub docs_required_present: bool,
    pub agents_lines: usize,
    pub memory_lines: usize,
    pub session_bytes: usize,
    pub claude_imports: Vec<String>,
    pub claude_mentions_logs: bool,
    pub routed_docs_max_bytes: usize,
    pub memory_max_item_chars: usize,
}

fn build_changeset_json(repo_root: &Path, touched_paths: &[String]) -> Result<Vec<u8>, String> {
    let adr_dir = repo_root.join("docs").join("adr");
    let mut adr_markdown_files = Vec::new();
    if adr_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&adr_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.ends_with(".md")
                    && s != "README.md"
                    && s.len() >= 5
                    && s.as_bytes()[..4].iter().all(|b| b.is_ascii_digit())
                {
                    adr_markdown_files.push(s.into_owned());
                }
            }
        }
    }
    adr_markdown_files.sort();

    let docs_required_present = ["CLAUDE.md", "AGENTS.md", "MEMORY.md", "logs.md"]
        .iter()
        .all(|name| repo_root.join(name).is_file());
    let line_count = |rel: &str| -> usize {
        fs::read_to_string(repo_root.join(rel))
            .map(|text| text.trim_end_matches('\n').lines().count())
            .unwrap_or(usize::MAX)
    };
    let agents_lines = line_count("AGENTS.md");
    let memory_lines = line_count("MEMORY.md");
    let session_bytes: usize = ["CLAUDE.md", "AGENTS.md", "MEMORY.md"]
        .iter()
        .map(|name| {
            fs::metadata(repo_root.join(name))
                .map(|m| m.len() as usize)
                .unwrap_or(usize::MAX / 4)
        })
        .sum();

    let (claude_imports, claude_mentions_logs) = fs::read_to_string(repo_root.join("CLAUDE.md"))
        .map(|text| {
            let mut imports = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix('@') {
                    let target = rest
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_start_matches("./");
                    if !target.is_empty() {
                        imports.push(target.to_string());
                    }
                }
            }
            (imports, text.contains("logs.md"))
        })
        .unwrap_or_else(|_| (Vec::new(), false));

    let routed_docs_max_bytes = measure_routed_docs_max_bytes(repo_root);
    let memory_max_item_chars = measure_memory_max_item_chars(repo_root);

    let snapshot = ChangesetSnapshot {
        touched_paths: touched_paths.to_vec(),
        adr_markdown_files,
        docs_required_present,
        agents_lines,
        memory_lines,
        session_bytes,
        claude_imports,
        claude_mentions_logs,
        routed_docs_max_bytes,
        memory_max_item_chars,
    };
    serde_json::to_vec(&snapshot).map_err(|e| e.to_string())
}

fn measure_routed_docs_max_bytes(repo_root: &Path) -> usize {
    let Ok(agents) = fs::read_to_string(repo_root.join("AGENTS.md")) else {
        return usize::MAX;
    };
    let mut max_bytes = 0usize;
    for part in agents.split('`').skip(1).step_by(2) {
        let trimmed = part.trim();
        if trimmed.starts_with("docs/") && trimmed.ends_with(".md") {
            let path = repo_root.join(trimmed);
            if path.is_file() {
                let len = fs::metadata(&path)
                    .map(|m| m.len() as usize)
                    .unwrap_or(usize::MAX);
                if len > max_bytes {
                    max_bytes = len;
                }
            }
        }
    }
    max_bytes
}

fn measure_memory_max_item_chars(repo_root: &Path) -> usize {
    let Ok(memory) = fs::read_to_string(repo_root.join("MEMORY.md")) else {
        return usize::MAX;
    };
    let mut max_chars = 0usize;
    for line in memory.lines() {
        if line.starts_with("- ") {
            let count = line.chars().count();
            if count > max_chars {
                max_chars = count;
            }
        }
    }
    max_chars
}

fn seed_default_modules_and_invariants(graph: &mut parlamento_graph::Graph) {
    let modules = [
        (
            "mod-parlamento",
            "parlamento",
            vec!["agents/parlamento", "crates/parlamento-graph", "crates/parlamento-guard"],
            vec!["parlamento", "wasm", "graph", "mcp"],
            "Motor legislativo, grafo semántico y guardia en Rust.",
        ),
        (
            "mod-darwin",
            "darwin",
            vec!["crates/darwin-core", "agents/parlamento/src/interfaces/darwin.rs"],
            vec!["darwin", "evolution", "tokens"],
            "Evolución declarativa del catálogo a 0 tokens.",
        ),
        (
            "mod-inquisitor",
            "inquisitor",
            vec!["agents/inquisitor", "crates/inquisitor-core"],
            vec!["inquisitor", "git", "tokens"],
            "Agente Git determinista en Rust.",
        ),
        (
            "mod-cervantes",
            "cervantes",
            vec!["crates/cervantes-core", "agents/parlamento/src/interfaces/cervantes.rs"],
            vec!["cervantes", "prose", "tokens"],
            "Linter determinista de prosa técnica ES/EN a 0 tokens.",
        ),
    ];

    for (id, name, paths, tags, desc) in modules {
        graph.modules.entry(id.into()).or_insert_with(|| ModuleNode {
            id: id.into(),
            name: name.into(),
            paths: paths.into_iter().map(String::from).collect(),
            tags: tags.into_iter().map(String::from).collect(),
            description: desc.into(),
        });
    }

    let invariants = [
        (
            "INV-ADR-0014",
            "Grafo semántico sin ADRs Markdown",
            Scope::Global,
            "inv-adr-0014-no-adr-markdown",
            "error",
            vec!["graph", "wasm", "adr"],
            "ADR-0014 activo en .parlamento/graph/ y cero docs/adr/NNNN-*.md.",
        ),
    ];

    for (id, title, scope, rule_id, severity, tags, desc) in invariants {
        graph.invariants.entry(id.into()).or_insert_with(|| Invariant {
            id: id.into(),
            title: title.into(),
            scope,
            rule_id: rule_id.into(),
            severity: severity.into(),
            tags: tags.into_iter().map(String::from).collect(),
            description: desc.into(),
        });
    }

    graph.edges.push(Edge {
        from: "INV-ADR-0014".into(),
        to: "mod-parlamento".into(),
        kind: EdgeKind::Constrains,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(dir.join("docs")).unwrap();
        dir
    }

    #[test]
    fn p08_01_routed_docs_budget_checks_16kb_limit() {
        let dir = temp_dir("parlamento-routed-docs");
        fs::write(dir.join("AGENTS.md"), "| Arquitectura | `docs/arch.md` |\n").unwrap();
        fs::write(dir.join("docs/arch.md"), "a".repeat(16_384)).unwrap();
        assert_eq!(measure_routed_docs_max_bytes(&dir), 16_384);

        fs::write(dir.join("docs/arch.md"), "a".repeat(16_385)).unwrap();
        assert_eq!(measure_routed_docs_max_bytes(&dir), 16_385);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p08_01_memory_item_budget_checks_220_char_limit() {
        let dir = temp_dir("parlamento-memory-items");
        let ok_line = format!("- {}", "x".repeat(218));
        fs::write(dir.join("MEMORY.md"), format!("# Memory\n{ok_line}\n")).unwrap();
        assert_eq!(measure_memory_max_item_chars(&dir), 220);

        let bad_line = format!("- {}", "x".repeat(219));
        fs::write(dir.join("MEMORY.md"), format!("# Memory\n{bad_line}\n")).unwrap();
        assert_eq!(measure_memory_max_item_chars(&dir), 221);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p3_01_init_graph_scaffolds_minimal_manifest_and_rules_without_touching_docs() {
        let dir = temp_dir("parlamento-init-graph");
        fs::write(dir.join("README.md"), "# Existing\n").unwrap();

        let report = init_graph(&dir).unwrap();
        assert!(dir.join(".parlamento/manifest.toml").is_file());
        assert!(dir.join(".parlamento/rules/Cargo.toml").is_file());
        assert!(dir.join(".parlamento/rules/src/lib.rs").is_file());
        assert!(!dir.join(".parlamento/rules/rust-toolchain.toml").exists());
        assert_eq!(fs::read_to_string(dir.join("README.md")).unwrap(), "# Existing\n");
        assert!(!report.graph_hash.is_empty());
        assert!(!report.rules_source_hash.is_empty());
        assert_eq!(report.wasm_hash, "unbuilt");

        let manifest = load_manifest(&dir).unwrap();
        assert_eq!(manifest.rules_source_hash, report.rules_source_hash);
        // Must refuse to overwrite an existing graph.
        assert!(init_graph(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
