use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::chambers::{Chamber, Committee, Track};
use crate::core::workflow::DEFAULT_SUMMARY_MAX_WORDS;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionRules {
    pub track: Track,
    pub committee: Committee,
    pub max_debate_rounds: usize,
    pub max_words: usize,
}

impl SessionRules {
    pub fn for_track(track: Track, committee: Committee) -> Self {
        Self {
            track,
            committee,
            max_debate_rounds: track.max_debate_rounds(),
            max_words: DEFAULT_SUMMARY_MAX_WORDS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitStatus {
    pub status: GitAvailability,
    pub output: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GitAvailability {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectInventory {
    pub entries: Vec<Entry>,
    pub instructions: Vec<String>,
    pub manifests: Vec<String>,
    pub truncated: bool,
    pub git: GitStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChamberCounters {
    pub attempts: usize,
    pub parse_failures: usize,
    pub rule_rejections: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetrics {
    #[serde(default)]
    pub chambers: BTreeMap<String, ChamberCounters>,
    #[serde(default)]
    pub constructive_vote_rejections: usize,
    #[serde(default)]
    pub summary_word_limit_rejections: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub project_path: String,
    pub directory: String,
    pub task_path: String,
    pub artifact_path: String,
    pub session_path: String,
    pub state: String,
    pub rules: SessionRules,
    pub inventory: ProjectInventory,
    #[serde(default)]
    pub metrics: SessionMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grill: Option<Grill>,
    /// Cambios sin commit del proyecto al iniciar. Se guarda solo en `session.json`, no en el
    /// expediente que leen las cámaras.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<Checkpoint>,
    /// Asientos del censo al iniciar (`crate::workspace::census`). Sin censo ni pedido del
    /// usuario queda vacío y cada cámara usa `baml_src/catalog.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seats: Option<BTreeMap<String, crate::workspace::census::Seat>>,
}

/// Rutas sin commit (con untracked) al iniciar la sesión. Sin un commit previo, el diff del
/// agente se mezcla con estos cambios y no se puede revertir solo lo suyo.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Checkpoint {
    pub total: usize,
    /// Primeras `CHECKPOINT_LISTED` rutas.
    pub files: Vec<String>,
    pub hint: String,
}

pub const CHECKPOINT_LISTED: usize = 20;

fn checkpoint(project: &Path) -> Option<Checkpoint> {
    let status = git_status(project, true);
    if status.status != GitAvailability::Available {
        return None;
    }
    let files: Vec<String> = status
        .output
        .lines()
        .filter_map(|line| line.get(3..))
        .map(str::to_string)
        .collect();
    if files.is_empty() {
        return None;
    }
    Some(Checkpoint {
        total: files.len(),
        hint: format!(
            "{} ruta(s) sin commit. Haz commit (git_ship con files) antes de lanzar un agente: si no, su diff se mezcla con estos cambios.",
            files.len()
        ),
        files: files.into_iter().take(CHECKPOINT_LISTED).collect(),
    })
}

/// Outcome of the pre-hearing interview (`parlamento_grill`). A brief already present in the
/// task needs no record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Grill {
    Answered { answers_hash: String },
    Skipped { reason: String },
}

const INSTRUCTIONS: &[&str] = &["AGENTS.md", "CLAUDE.md", "MEMORY.md"];
const MANIFESTS: &[&str] = &[
    "package.json",
    "pyproject.toml",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "pubspec.yaml",
    "composer.json",
    "Gemfile",
    "CMakeLists.txt",
];
const ENTRY_LIMIT: usize = 200;
const SCOPE: &str = "Solo nombres de la raíz; sin contenido de archivos ni inventario recursivo. Git omite archivos sin seguimiento.";

pub fn start_session(
    project_path: &str,
    prompt: &str,
    output_root: &str,
    rules: SessionRules,
) -> Result<Session, String> {
    if prompt.trim().is_empty() {
        return Err("La petición no puede estar vacía".into());
    }
    let requested = PathBuf::from(project_path);
    let info = fs::symlink_metadata(&requested).map_err(|error| error.to_string())?;
    if info.file_type().is_symlink() || !info.is_dir() {
        return Err("El proyecto debe ser un directorio, no un enlace simbólico".into());
    }
    let project = canonical(&requested)?;
    let mut entries = Vec::new();
    let mut inspected = 0usize;
    let mut truncated = false;
    let directory = fs::read_dir(&project).map_err(|error| error.to_string())?;
    for entry in directory {
        if inspected == ENTRY_LIMIT {
            truncated = true;
            break;
        }
        inspected += 1;
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_symlink() {
            continue;
        }
        let kind = if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            continue;
        };
        entries.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            kind,
        });
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let instructions = entries
        .iter()
        .filter(|entry| {
            entry.kind == EntryKind::File && INSTRUCTIONS.contains(&entry.name.as_str())
        })
        .map(|entry| entry.name.clone())
        .collect();
    let manifests = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::File && MANIFESTS.contains(&entry.name.as_str()))
        .map(|entry| entry.name.clone())
        .collect();
    let inventory = ProjectInventory {
        entries,
        instructions,
        manifests,
        truncated,
        git: git_status(&project, false),
    };
    let id = Uuid::new_v4().to_string();
    let root = canonical_dir(output_root)?;
    let directory = root.join(&id);
    fs::create_dir(&directory).map_err(|error| error.to_string())?;
    let session = Session {
        id,
        project_path: project.to_string_lossy().into_owned(),
        directory: directory.to_string_lossy().into_owned(),
        task_path: directory.join("tarea.txt").to_string_lossy().into_owned(),
        artifact_path: directory
            .join("expediente.txt")
            .to_string_lossy()
            .into_owned(),
        session_path: directory
            .join("session.json")
            .to_string_lossy()
            .into_owned(),
        state: "awaiting_lower_house".into(),
        rules,
        inventory: inventory.clone(),
        metrics: SessionMetrics::default(),
        grill: None,
        checkpoint: checkpoint(&project),
        seats: None,
    };
    write_new(&session.task_path, prompt)?;
    let project_name = project
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "workspace".to_string());
    let artifact = serde_json::to_string_pretty(&serde_json::json!({
        "projectName": project_name,
        "scope": SCOPE,
        "rules": rules,
        "inventory": inventory,
    }))
    .map_err(|error| error.to_string())?;
    write_new(&session.artifact_path, &artifact)?;
    let persisted = serde_json::to_string_pretty(&session).map_err(|error| error.to_string())?;
    write_new(&session.session_path, &persisted)?;
    Ok(session)
}

pub fn save_session(session: &Session) -> Result<(), String> {
    let persisted = serde_json::to_string_pretty(session).map_err(|error| error.to_string())?;
    fs::write(&session.session_path, persisted).map_err(|error| error.to_string())
}

pub fn update_state(session: &mut Session, next_state: &str) -> Result<(), String> {
    session.state = next_state.to_string();
    save_session(session)
}

pub fn record_attempt(session: &mut Session, chamber: Chamber) -> Result<(), String> {
    let entry = session
        .metrics
        .chambers
        .entry(chamber.as_str().to_string())
        .or_default();
    entry.attempts += 1;
    save_session(session)
}

pub fn record_parse_failure(session: &mut Session, chamber: Chamber) -> Result<(), String> {
    let entry = session
        .metrics
        .chambers
        .entry(chamber.as_str().to_string())
        .or_default();
    entry.parse_failures += 1;
    save_session(session)
}

pub fn record_rule_rejection(
    session: &mut Session,
    chamber: Chamber,
    error: &str,
) -> Result<(), String> {
    let entry = session
        .metrics
        .chambers
        .entry(chamber.as_str().to_string())
        .or_default();
    entry.rule_rejections += 1;
    if error.contains("Voto constructivo incumplido") {
        session.metrics.constructive_vote_rejections += 1;
    }
    if error.contains("Guillotina de extensión:") {
        session.metrics.summary_word_limit_rejections += 1;
    }
    save_session(session)
}

pub fn canonical_project_path(path: &Path) -> Result<String, String> {
    let resolved = canonical(path)?;
    Ok(resolved.to_string_lossy().into_owned())
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    let resolved = fs::canonicalize(path).map_err(|error| error.to_string())?;
    Ok(strip_verbatim(&resolved))
}

fn canonical_dir(path: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(path).map_err(|error| error.to_string())?;
    canonical(Path::new(path))
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

fn write_new(path: &str, contents: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(contents.as_bytes())
        .map_err(|error| error.to_string())
}

/// `git status --porcelain=v1` del proyecto. El inventario de las cámaras omite los untracked.
fn git_status(project: &Path, untracked: bool) -> GitStatus {
    let mut command = Command::new("git");
    command
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            if untracked {
                "--untracked-files=all"
            } else {
                "--untracked-files=no"
            },
            "--",
            ".",
        ])
        .current_dir(project);
    match run_capped(&mut command, Duration::from_secs(5)) {
        Some(output) => GitStatus {
            status: GitAvailability::Available,
            output,
        },
        None => GitStatus {
            status: GitAvailability::Unavailable,
            output: String::new(),
        },
    }
}

/// Runs `command` without stdin or stderr, killing it after `timeout`. Returns its stdout (at most
/// 32 KiB) only when it exits successfully.
pub(crate) fn run_capped(command: &mut Command, timeout: Duration) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    };
    if !status.success() {
        return None;
    }
    child.stdout.take().and_then(|stdout| read_capped(stdout).ok())
}

fn read_capped(mut stdout: std::process::ChildStdout) -> Result<String, ()> {
    use std::io::Read;
    let mut output = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stdout.read(&mut buffer).map_err(|_| ())?;
        if read == 0 {
            break;
        }
        if output.len() + read > 32768 {
            return Err(());
        }
        output.extend_from_slice(&buffer[..read]);
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}
