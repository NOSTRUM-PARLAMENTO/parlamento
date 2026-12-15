use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use cervantes_core::{
    lint_commit_message, lint_file, lint_markdown, Config, Profile, Report, Verdict,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::baml_client::types::CervantesRewrite;
use crate::baml_client::B;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeadlessBackend {
    Claude,
    Cursor,
}

impl HeadlessBackend {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(Self::Claude),
            "cursor" | "cursor-agent" => Ok(Self::Cursor),
            other => Err(format!(
                "Backend headless desconocido: `{other}`. Usa `claude` o `cursor`."
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckOutput {
    pub config_path: Option<String>,
    pub report: Report,
    pub compact: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookResult {
    pub exit_code: i32,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewriteOutput {
    pub path: String,
    pub backend: HeadlessBackend,
    pub applied: bool,
    pub before: Report,
    pub after: Report,
    pub changes_summary: Vec<String>,
    pub unresolved_data: Vec<String>,
    pub rewritten_markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallHooksReport {
    pub dry_run: bool,
    pub command: String,
    pub updated_files: Vec<String>,
    pub skipped_files: Vec<String>,
}

pub fn check_file_in_repo(repo_root: &Path, rel_path: &str) -> Result<CheckOutput, String> {
    let (config_path, config) = match Config::discover(repo_root)? {
        Some((path, cfg)) => (Some(path.to_string_lossy().into_owned()), cfg),
        None => (None, Config::default()),
    };
    let report = lint_file(repo_root, rel_path, &config)?;
    let compact = report.format_compact();
    Ok(CheckOutput {
        config_path,
        report,
        compact,
    })
}

pub fn check_commit_in_repo(repo_root: &Path, message: &str) -> Result<CheckOutput, String> {
    let (config_path, config) = match Config::discover(repo_root)? {
        Some((path, cfg)) => (Some(path.to_string_lossy().into_owned()), cfg),
        None => (None, Config::default()),
    };
    let report = lint_commit_message(message, &config);
    let compact = report.format_compact();
    Ok(CheckOutput {
        config_path,
        report,
        compact,
    })
}

/// Evaluates a Claude Code / Cursor PostToolUse hook JSON payload.
/// Silent exit 0 when no `.cervantes.toml` exists in the file's repo or when non-Markdown.
pub fn handle_post_tool_use_hook(stdin_payload: &str) -> Result<HookResult, String> {
    let trimmed = stdin_payload.trim();
    if trimmed.is_empty() {
        return Ok(HookResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
        });
    }
    let payload: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            return Ok(HookResult {
                exit_code: 0,
                stdout: None,
                stderr: None,
            })
        }
    };

    let Some(file_str) = extract_hook_file_path(&payload) else {
        return Ok(HookResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
        });
    };

    let file_path = PathBuf::from(&file_str);
    let is_md = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("mdx"))
        .unwrap_or(false);
    if !is_md || !file_path.is_file() {
        return Ok(HookResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
        });
    }

    let search_dir = file_path.parent().unwrap_or_else(|| Path::new("."));
    let Some((config_path, config)) = Config::discover(search_dir)? else {
        return Ok(HookResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
        });
    };

    let repo_root = config_path.parent().unwrap_or(search_dir);
    let rel = file_path
        .strip_prefix(repo_root)
        .unwrap_or(&file_path)
        .to_string_lossy()
        .into_owned();

    let report = lint_file(repo_root, &rel, &config)?;
    if report.profile == Profile::Off || report.findings.is_empty() {
        return Ok(HookResult {
            exit_code: 0,
            stdout: None,
            stderr: None,
        });
    }

    let compact = format!("[cervantes] {}", report.format_compact());
    if report.verdict == Verdict::Rejected {
        Ok(HookResult {
            exit_code: 2,
            stdout: None,
            stderr: Some(compact),
        })
    } else {
        Ok(HookResult {
            exit_code: 0,
            stdout: Some(compact),
            stderr: None,
        })
    }
}

fn extract_hook_file_path(payload: &Value) -> Option<String> {
    let candidates = [
        payload.pointer("/tool_input/file_path"),
        payload.pointer("/tool_input/path"),
        payload.pointer("/tool_input/target_file"),
        payload.get("file_path"),
        payload.get("path"),
    ];
    for c in candidates {
        if let Some(s) = c.and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// Builds the BAML rewrite prompt, invokes the requested headless CLI (zero paid APIs),
/// parses with `B.RewriteDocument.parse`, and re-validates deterministically with `cervantes-core`.
pub fn rewrite_file(
    repo_root: &Path,
    rel_path: &str,
    backend: HeadlessBackend,
    apply: bool,
) -> Result<RewriteOutput, String> {
    let (_, config) = match Config::discover(repo_root)? {
        Some(pair) => pair,
        None => (repo_root.join(cervantes_core::CONFIG_FILENAME), Config::default()),
    };
    let full_path = repo_root.join(rel_path);
    let original = fs::read_to_string(&full_path)
        .map_err(|e| format!("No se pudo leer {}: {e}", full_path.display()))?;
    let before = lint_markdown(rel_path, &original, &config);

    let prompt = build_baml_rewrite_prompt(rel_path, &before, &original)?;
    let raw_response = invoke_headless_cli(backend, &prompt)?;
    let parsed: CervantesRewrite = B
        .RewriteDocument
        .parse(&raw_response)
        .map_err(|e| format!("BAML parse falló para RewriteDocument: {e}"))?;

    let after = lint_markdown(rel_path, &parsed.rewritten_markdown, &config);
    let mut applied = false;
    if apply {
        if after.verdict == Verdict::Approved {
            fs::write(&full_path, &parsed.rewritten_markdown)
                .map_err(|e| format!("No se pudo escribir {}: {e}", full_path.display()))?;
            applied = true;
        } else {
            return Err(format!(
                "Reescritura rechazada por validación determinista (archivo sin modificar):\n{}",
                after.format_compact()
            ));
        }
    }

    Ok(RewriteOutput {
        path: rel_path.to_string(),
        backend,
        applied,
        before,
        after,
        changes_summary: parsed.changes_summary,
        unresolved_data: parsed.unresolved_data,
        rewritten_markdown: parsed.rewritten_markdown,
    })
}

pub fn build_baml_rewrite_prompt(
    rel_path: &str,
    before: &Report,
    document: &str,
) -> Result<String, String> {
    let lang = format!("{:?}", before.language);
    let profile = format!("{:?}", before.profile);
    let findings = before.format_compact();
    let request = B
        .RewriteDocument
        .build_request(rel_path, &lang, &profile, &findings, document)
        .map_err(|e| format!("BAML build_request falló: {e}"))?;
    let body: Value = request
        .body()
        .json()
        .map_err(|e| format!("No se pudo serializar body BAML: {e}"))?;
    extract_prompt_from_baml_body(&body)
}

fn extract_prompt_from_baml_body(body: &Value) -> Result<String, String> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| "Body BAML sin campo `messages`.".to_string())?;
    let mut parts = Vec::new();
    for msg in messages {
        if let Some(content) = msg.get("content") {
            if let Some(s) = content.as_str() {
                parts.push(s.to_string());
            } else if let Some(arr) = content.as_array() {
                for item in arr {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        return Err("Prompt BAML vacío.".into());
    }
    Ok(parts.join("\n\n"))
}

fn invoke_headless_cli(backend: HeadlessBackend, prompt: &str) -> Result<String, String> {
    match backend {
        HeadlessBackend::Claude => {
            let mut child = Command::new("claude")
                .args([
                    "-p",
                    "--tools",
                    "",
                    "--setting-sources",
                    "",
                    "--strict-mcp-config",
                    "--disable-slash-commands",
                    "--system-prompt",
                    "Devuelve solo el objeto JSON pedido por el esquema sin texto extra.",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("No se pudo lanzar `claude` headless: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(prompt.as_bytes())
                    .map_err(|e| format!("Error escribiendo prompt a `claude`: {e}"))?;
            }
            let output = child
                .wait_with_output()
                .map_err(|e| format!("Error esperando a `claude`: {e}"))?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(format!("`claude` falló ({}): {}", output.status, err.trim()));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        HeadlessBackend::Cursor => {
            // MEMORY.md: `cursor-agent` recibe prompt como argumento (no stdin).
            let output = Command::new("cursor-agent")
                .args(["-p", prompt])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(|e| format!("No se pudo lanzar `cursor-agent`: {e}"))?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "`cursor-agent` falló ({}): {}",
                    output.status,
                    err.trim()
                ));
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
    }
}

/// Idempotently registers the global PostToolUse hook in `~/.claude/settings.json`
/// and (when `~/.cursor` exists) in `~/.cursor/hooks.json`.
pub fn install_global_hooks(
    home_dir: &Path,
    parlamento_bin: &Path,
    dry_run: bool,
) -> Result<InstallHooksReport, String> {
    let bin_str = parlamento_bin.to_string_lossy().replace('\\', "/");
    let command = format!("\"{bin_str}\" cervantes hook");
    let mut updated_files = Vec::new();
    let mut skipped_files = Vec::new();

    // 1. Claude Code global settings: ~/.claude/settings.json
    let claude_settings = home_dir.join(".claude").join("settings.json");
    if register_claude_post_tool_hook(&claude_settings, &command, dry_run)? {
        updated_files.push(claude_settings.to_string_lossy().into_owned());
    } else {
        skipped_files.push(claude_settings.to_string_lossy().into_owned());
    }

    // 2. Cursor global hooks: ~/.cursor/hooks.json (only if ~/.cursor exists)
    let cursor_dir = home_dir.join(".cursor");
    if cursor_dir.is_dir() {
        let cursor_hooks = cursor_dir.join("hooks.json");
        if register_cursor_after_edit_hook(&cursor_hooks, &command, dry_run)? {
            updated_files.push(cursor_hooks.to_string_lossy().into_owned());
        } else {
            skipped_files.push(cursor_hooks.to_string_lossy().into_owned());
        }
    }

    Ok(InstallHooksReport {
        dry_run,
        command,
        updated_files,
        skipped_files,
    })
}

fn register_claude_post_tool_hook(
    settings_path: &Path,
    command: &str,
    dry_run: bool,
) -> Result<bool, String> {
    let mut root: Value = if settings_path.is_file() {
        let raw = fs::read_to_string(settings_path)
            .map_err(|e| format!("Error leyendo {}: {e}", settings_path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("JSON inválido en {}: {e}", settings_path.display()))?
    } else {
        json!({})
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("{} debe ser un objeto JSON.", settings_path.display()))?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "`hooks` en settings.json debe ser un objeto.".to_string())?;
    let post = hooks
        .entry("PostToolUse")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| "`hooks.PostToolUse` debe ser un arreglo.".to_string())?;

    let already = post.iter().any(|entry| {
        entry
            .get("hooks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .map(|c| c.contains("cervantes hook"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    });

    if already {
        return Ok(false);
    }

    post.push(json!({
        "matcher": "Edit|Write|MultiEdit",
        "hooks": [{
            "type": "command",
            "command": command
        }]
    }));

    if !dry_run {
        if let Some(parent) = settings_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let formatted = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        fs::write(settings_path, format!("{formatted}\n")).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn register_cursor_after_edit_hook(
    hooks_path: &Path,
    command: &str,
    dry_run: bool,
) -> Result<bool, String> {
    let mut root: Value = if hooks_path.is_file() {
        let raw = fs::read_to_string(hooks_path)
            .map_err(|e| format!("Error leyendo {}: {e}", hooks_path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("JSON inválido en {}: {e}", hooks_path.display()))?
    } else {
        json!({ "version": 1, "hooks": {} })
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("{} debe ser un objeto JSON.", hooks_path.display()))?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "`hooks` en hooks.json debe ser un objeto.".to_string())?;
    let after = hooks
        .entry("afterFileEdit")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| "`hooks.afterFileEdit` debe ser un arreglo.".to_string())?;

    let already = after.iter().any(|entry| {
        entry
            .get("command")
            .and_then(Value::as_str)
            .map(|c| c.contains("cervantes hook"))
            .unwrap_or(false)
    });
    if already {
        return Ok(false);
    }

    after.push(json!({ "command": command }));

    if !dry_run {
        let formatted = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        fs::write(hooks_path, format!("{formatted}\n")).map_err(|e| e.to_string())?;
    }
    Ok(true)
}
