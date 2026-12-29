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

#[inline]
fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    let sb = s.as_bytes();
    let pb = prefix.as_bytes();
    sb.len() >= pb.len() && sb[..pb.len()].eq_ignore_ascii_case(pb)
}

#[inline]
pub(crate) fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if nb.len() > hb.len() {
        return false;
    }
    let first_lo = nb[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let limit = hb.len() - nb.len();
    let mut i = 0;
    while i <= limit {
        let b = hb[i];
        if (b == first_lo || b == first_hi)
            && hb[i + 1..i + nb.len()].eq_ignore_ascii_case(&nb[1..])
        {
            return true;
        }
        i += 1;
    }
    false
}

/// O(n) lexical scan of Rust/JS/TS source code for:
/// - Rule 21 (`P18-03`): narrative/slop comments (while preserving `SAFETY:`/`INVARIANT:`/`WHY:`/`ABI:`/`OS:`).
/// - Rule 22 (`P22-03`): `unsafe` block or `unsafe fn` without a preceding `// SAFETY:` or `// INVARIANT:` comment.
pub fn lint_code_comments(file: &str, source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut has_preceding_safety = false;

    for (idx, raw_line) in source.lines().enumerate() {
        let trimmed = raw_line.trim();
        let line_no = idx + 1;

        // 1. Check line comments (`// ...`, skipping doc comments `///` and `//!`).
        if let Some(comment) = trimmed.strip_prefix("//") {
            if !comment.starts_with('/') && !comment.starts_with('!') {
                let body = comment.trim();
                let is_invariant = INVARIANT_MARKERS
                    .iter()
                    .any(|m| starts_with_ascii_ci(body, m));
                if !is_invariant
                    && SLOP_PREFIXES
                        .iter()
                        .any(|p| starts_with_ascii_ci(body, p))
                {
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
            let after_slashes = comment.trim_start_matches('/').trim();
            if starts_with_ascii_ci(after_slashes, "SAFETY:")
                || starts_with_ascii_ci(after_slashes, "INVARIANT:")
            {
                has_preceding_safety = true;
            }
            continue;
        }

        // 2. Check `unsafe {` or `unsafe fn` (excluding comments/strings heuristically).
        if is_unsafe_declaration(trimmed) {
            if !has_preceding_safety {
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
            has_preceding_safety = false;
            continue;
        }

        if trimmed.is_empty() || trimmed.starts_with("#[") {
            continue;
        }
        has_preceding_safety = false;
    }
    findings
}

fn is_unsafe_declaration(trimmed: &str) -> bool {
    let stripped = trimmed
        .split("//")
        .next()
        .unwrap_or("")
        .trim();
    if stripped.as_bytes().contains(&b'"') {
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
    let entries: Vec<(&str, &str, String)> = glossary
        .forbidden
        .iter()
        .filter(|(term, _)| !term.is_empty())
        .map(|(term, pref)| (term.as_str(), pref.as_str(), term.to_ascii_lowercase()))
        .collect();
    if entries.is_empty() {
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
        for &(term, preferred, ref needle) in &entries {
            if contains_ascii_ci(line, needle) {
                let mut reason = String::with_capacity(28 + term.len());
                reason.push_str("Término fuera de glosario `");
                reason.push_str(term);
                reason.push_str("`.");
                let mut suggestion = String::with_capacity(28 + preferred.len());
                suggestion.push_str("Usa el término canónico `");
                suggestion.push_str(preferred);
                suggestion.push_str("`.");
                findings.push(Finding {
                    severity: Severity::Warning,
                    file: file.to_string(),
                    line: idx + 1,
                    rule: 24,
                    excerpt: term.to_string(),
                    reason,
                    suggestion,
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
