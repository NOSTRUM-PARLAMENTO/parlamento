//! Deterministic O(n) lexical hygiene scanners (`Plan 018` P18-03 + `Plan 022` P22-03).
//! Zero AST parser dependencies, 0 tokens:
//! - Anti-slop narrative comments filter preserving invariant markers (`SAFETY:`, `INVARIANT:`, `WHY:`, `ABI:`, `OS:`).
//! - Mandatory `// SAFETY:` or `// INVARIANT:` directly above `unsafe` blocks/functions.
//! - Dead local Markdown references in docs.
//! - `[glossary]` forbidden term checks from `.cervantes.toml`.

use std::path::Path;

use crate::config::Glossary;
use crate::lint::{Finding, Severity};

/// Preserved invariant comment prefixes (never flagged as narrative slop).
const INVARIANT_MARKERS: &[&str] = &[
    "SAFETY:",
    "INVARIANT:",
    "WHY:",
    "ABI:",
    "OS:",
    "SECURITY:",
    "NOTE:",
    "TODO(",
];

/// High-precision narrative/slop comment patterns that merely restate the next line of code.
const SLOP_PREFIXES: &[&str] = &[
    "increment ",
    "decrement ",
    "return the ",
    "return result",
    "loop through ",
    "iterate over ",
    "set the ",
    "initialize ",
    "create a new ",
    "check if ",
    "this function ",
    "this method ",
    "helper function to ",
    "incrementa ",
    "retorna el ",
    "devuelve el ",
    "itera sobre ",
    "crea un nuevo ",
    "verifica si ",
    "esta funcion ",
    "esta función ",
];

/// O(n) lexical scan of Rust/JS/TS source code for:
/// - Rule 21 (`P18-03`): narrative/slop comments (while preserving `SAFETY:`/`INVARIANT:`/`WHY:`/`ABI:`/`OS:`).
/// - Rule 22 (`P22-03`): `unsafe` block or `unsafe fn` without a preceding `// SAFETY:` or `// INVARIANT:` comment.
pub fn lint_code_comments(file: &str, source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        let line_no = idx + 1;

        // 1. Check line comments (`// ...`, skipping doc comments `///` and `//!`).
        if let Some(comment) = trimmed.strip_prefix("//") {
            if !comment.starts_with('/') && !comment.starts_with('!') {
                let body = comment.trim();
                let upper = body.to_ascii_uppercase();
                let is_invariant = INVARIANT_MARKERS.iter().any(|m| upper.starts_with(m));
                if !is_invariant {
                    let lower = body.to_ascii_lowercase();
                    if SLOP_PREFIXES.iter().any(|p| lower.starts_with(p)) {
                        findings.push(Finding {
                            severity: Severity::Warning,
                            file: file.to_string(),
                            line: line_no,
                            rule: 21,
                            excerpt: trimmed.to_string(),
                            reason: "Comentario narrativo/slop que repite lo que ya expresa el código.".into(),
                            suggestion: "Elimina el comentario o documenta una invariante no tipable (`// INVARIANT:` / `// WHY:` / `// SAFETY:`).".into(),
                        });
                    }
                }
            }
        }

        // 2. Check `unsafe {` or `unsafe fn` (excluding comments/strings heuristically).
        if !trimmed.starts_with("//") && is_unsafe_declaration(trimmed) {
            let has_safety = has_preceding_safety_comment(&lines, idx);
            if !has_safety {
                findings.push(Finding {
                    severity: Severity::Error,
                    file: file.to_string(),
                    line: line_no,
                    rule: 22,
                    excerpt: trimmed.to_string(),
                    reason: "Bloque o función `unsafe` sin comentario `// SAFETY:` o `// INVARIANT:` inmediato.".into(),
                    suggestion: "Añade `// SAFETY: <invariante>` o `// INVARIANT: <contrato>` justo encima de `unsafe`.".into(),
                });
            }
        }
    }
    findings
}

fn is_unsafe_declaration(trimmed: &str) -> bool {
    let stripped = trimmed
        .split("//")
        .next()
        .unwrap_or("")
        .trim();
    if stripped.contains('"') {
        return false;
    }
    stripped.starts_with("unsafe {")
        || stripped.starts_with("unsafe fn ")
        || stripped.starts_with("pub unsafe fn ")
        || stripped.starts_with("pub(crate) unsafe fn ")
        || stripped.starts_with("unsafe extern ")
        || stripped.starts_with("pub unsafe extern ")
        || stripped.contains("= unsafe {")
}

fn has_preceding_safety_comment(lines: &[&str], idx: usize) -> bool {
    let mut cursor = idx;
    while cursor > 0 {
        cursor -= 1;
        let prev = lines[cursor].trim();
        if prev.is_empty() || prev.starts_with("#[") {
            continue;
        }
        if let Some(comment) = prev.strip_prefix("//") {
            let upper = comment.trim_start_matches('/').trim().to_ascii_uppercase();
            if upper.starts_with("SAFETY:") || upper.starts_with("INVARIANT:") {
                return true;
            }
            continue;
        }
        break;
    }
    false
}

/// O(n) scan of Markdown links `[label](relative/path)` for dead local file references (`P22-03`, Rule 23).
pub fn lint_dead_doc_references(repo_root: &Path, rel_file: &str, markdown: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let base_dir = repo_root
        .join(rel_file)
        .parent()
        .unwrap_or(repo_root)
        .to_path_buf();
    let mut in_fence = false;

    for (idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut cursor = 0;
        while let Some(open) = line[cursor..].find("](") {
            let target_start = cursor + open + 2;
            let Some(close_rel) = line[target_start..].find(')') else {
                break;
            };
            let raw_target = line[target_start..target_start + close_rel].trim();
            cursor = target_start + close_rel + 1;
            if raw_target.is_empty()
                || raw_target.starts_with("http://")
                || raw_target.starts_with("https://")
                || raw_target.starts_with("mailto:")
                || raw_target.starts_with("skill://")
                || raw_target.starts_with('#')
            {
                continue;
            }
            let clean = raw_target.split('#').next().unwrap_or(raw_target).trim();
            if clean.is_empty() {
                continue;
            }
            let resolved = base_dir.join(clean);
            if !resolved.exists() {
                findings.push(Finding {
                    severity: Severity::Error,
                    file: rel_file.to_string(),
                    line: idx + 1,
                    rule: 23,
                    excerpt: raw_target.to_string(),
                    reason: format!("Referencia local inexistente en documentación: `{clean}`."),
                    suggestion: "Actualiza la ruta o elimina el enlace muerto.".into(),
                });
            }
        }
    }
    findings
}

/// O(n) scan enforcing `[glossary]` forbidden terms from `.cervantes.toml` (`P22-03`, Rule 24).
pub fn lint_glossary(file: &str, text: &str, glossary: &Glossary) -> Vec<Finding> {
    if glossary.forbidden.is_empty() {
        return Vec::new();
    }
    let mut findings = Vec::new();
    let mut in_fence = false;
    for (idx, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        for (term, preferred) in &glossary.forbidden {
            let needle = term.to_ascii_lowercase();
            if !needle.is_empty() && lower.contains(&needle) {
                findings.push(Finding {
                    severity: Severity::Warning,
                    file: file.to_string(),
                    line: idx + 1,
                    rule: 24,
                    excerpt: term.clone(),
                    reason: format!("Término fuera de glosario `{term}`."),
                    suggestion: format!("Usa el término canónico `{preferred}`."),
                });
            }
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn p18_03_flags_narrative_slop_but_preserves_invariants() {
        let code = r#"
// increment counter by one
let x = 1;
// SAFETY: pointer is aligned and non-null from host allocator
// INVARIANT: graph_hash matches rules_source_hash
// ABI: Windows PATHEXT lookup order
// WHY: avoids Windows file lock on target/debug
let y = 2;
"#;
        let findings = lint_code_comments("src/sample.rs", code);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule, 21);
        assert_eq!(findings[0].line, 2);
    }

    #[test]
    fn p22_03_requires_safety_or_invariant_comment_on_unsafe() {
        let bad = "pub unsafe fn danger() {}\n";
        let bad_findings = lint_code_comments("src/lib.rs", bad);
        assert_eq!(bad_findings.len(), 1);
        assert_eq!(bad_findings[0].rule, 22);
        assert_eq!(bad_findings[0].severity, Severity::Error);

        let good = "// SAFETY: caller guarantees valid UTF-8 pointer\n#[no_mangle]\npub unsafe fn safe_entry() {}\n";
        assert!(lint_code_comments("src/lib.rs", good).is_empty());
    }

    #[test]
    fn p22_03_detects_dead_doc_references_and_glossary_violations() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("ok.md"), "# ok\n").unwrap();
        let md = "Ver [bien](ok.md) y [roto](missing.md) y [web](https://example.com).\n";
        let dead = lint_dead_doc_references(dir.path(), "README.md", md);
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].rule, 23);
        assert_eq!(dead[0].excerpt, "missing.md");

        let mut glossary = Glossary::default();
        glossary
            .forbidden
            .insert("guardian-git".into(), "inquisitor".into());
        let g_findings = lint_glossary("docs/a.md", "Usamos guardian-git en CI.\n", &glossary);
        assert_eq!(g_findings.len(), 1);
        assert_eq!(g_findings[0].rule, 24);
        assert!(g_findings[0].suggestion.contains("inquisitor"));
    }
}
