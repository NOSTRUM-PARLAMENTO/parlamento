use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub(crate) const CATALOG_JSON: &str = include_str!("../../baml_src/catalog.json");
const CHAMBERS: &[&str] = &["lower_house", "senate", "budget", "president", "guard"];
const MODEL_CHAMBERS: &[&str] = &["lower_house", "senate", "budget", "president"];

static CACHED_CATALOG: OnceLock<Result<CapabilityCatalog, String>> = OnceLock::new();

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SkillOrigin {
    Plugin,
    Unpinned,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SkillPackage {
    pub name: String,
    pub roles: Vec<String>,
    pub defaults: Vec<String>,
    pub origin: SkillOrigin,
    pub source: String,
    pub scripts: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProtocolEndpoint {
    pub kind: String,
    pub name: String,
    pub roles: Vec<String>,
    pub enabled: bool,
    pub locator: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ChamberModel {
    pub harness: String,
    pub model: String,
    pub family: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CapabilityCatalog {
    pub chambers: BTreeMap<String, ChamberModel>,
    pub skills: Vec<SkillPackage>,
    pub protocols: Vec<ProtocolEndpoint>,
    /// Expressed by Darwin (`ParlamentoAdapter`); absent means the safe defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colosseum: Option<darwin_core::genome_v2::ColosseumGenome>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkippedSkill {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstallReport {
    pub copied: Vec<String>,
    pub skipped: Vec<SkippedSkill>,
    pub protocols: Vec<ProtocolEndpoint>,
}

pub fn parse_catalog(text: &str) -> Result<CapabilityCatalog, String> {
    let catalog: CapabilityCatalog =
        serde_json::from_str(text).map_err(|error| format!("Catálogo inválido: {error}"))?;
    validate(&catalog)?;
    Ok(catalog)
}

pub fn shipped_catalog() -> Result<CapabilityCatalog, String> {
    CACHED_CATALOG
        .get_or_init(|| parse_catalog(CATALOG_JSON))
        .clone()
}

/// `blind_judge` defaults to `true` until a behavioral campaign proves otherwise.
pub fn blind_judge() -> Result<bool, String> {
    Ok(shipped_catalog()?
        .colosseum
        .is_none_or(|colosseum| colosseum.blind_judge))
}

/// Model, family and brand names that a blind reviewer must not see.
pub fn identity_tokens() -> Result<Vec<String>, String> {
    let catalog = shipped_catalog()?;
    let mut tokens: Vec<String> = catalog
        .chambers
        .values()
        .flat_map(|seat| [seat.model.clone(), seat.family.clone()])
        .chain(BRANDS.iter().map(|brand| brand.to_string()))
        .collect();
    tokens.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    tokens.dedup();
    Ok(tokens)
}

const BRANDS: &[&str] = &[
    "Anthropic", "OpenAI", "Google", "Moonshot", "Claude", "Opus", "Sonnet", "Haiku", "Fable",
    "Gemini", "GPT", "Codex", "Kimi", "Grok", "Cursor",
];

/// Model assignment for an LLM chamber. `guard` is Rust code and has no entry.
pub fn chamber_model(chamber: &str) -> Result<ChamberModel, String> {
    shipped_catalog()?
        .chambers
        .remove(chamber)
        .ok_or_else(|| format!("Cámara sin modelo en el catálogo: {chamber}"))
}

pub fn default_names(chamber: &str) -> Result<Vec<String>, String> {
    let catalog = shipped_catalog()?;
    Ok(catalog
        .skills
        .iter()
        .filter(|skill| skill.defaults.iter().any(|item| item == chamber))
        .map(|skill| skill.name.clone())
        .collect())
}

pub fn assigned_names(chamber: &str) -> Result<Vec<String>, String> {
    let catalog = shipped_catalog()?;
    Ok(catalog
        .skills
        .iter()
        .filter(|skill| skill.roles.iter().any(|item| item == chamber))
        .map(|skill| skill.name.clone())
        .collect())
}

pub fn select_names(chamber: &str, requested: &[String]) -> Result<Vec<String>, String> {
    let assigned = assigned_names(chamber)?;
    let mut selected = Vec::new();
    for name in requested {
        if !assigned.iter().any(|item| item == name) {
            return Err(format!("Skill fuera de la cámara {chamber}: {name}"));
        }
        if !selected.iter().any(|item| item == name) {
            selected.push(name.clone());
        }
    }
    Ok(selected)
}

pub fn protocols_for(chamber: &str) -> Result<Vec<ProtocolEndpoint>, String> {
    let catalog = shipped_catalog()?;
    Ok(catalog
        .protocols
        .into_iter()
        .filter(|protocol| protocol.roles.iter().any(|item| item == chamber))
        .collect())
}

pub fn preamble(chamber: &str) -> Result<String, String> {
    let active = protocols_for(chamber)?
        .into_iter()
        .filter(|protocol| protocol.enabled)
        .map(|protocol| format!("{}:{}", protocol.kind, protocol.name))
        .collect::<Vec<_>>();
    let line = if active.is_empty() {
        "Protocolos MCP, A2A y ACP activos para esta cámara: ninguno.".to_string()
    } else {
        format!(
            "Protocolos MCP, A2A y ACP activos para esta cámara: {}.",
            active.join(", ")
        )
    };
    Ok(format!("{line}\n\n"))
}

pub fn find_repo(start: &Path) -> Result<PathBuf, String> {
    let mut dir = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    loop {
        let cargo = dir.join("Cargo.toml");
        let app = dir.join("agents").join("parlamento");
        if cargo.is_file() && app.is_dir() {
            return Ok(dir);
        }
        if !dir.pop() {
            return Err("No encuentro la raíz del repositorio.".into());
        }
    }
}

pub fn install(repo: &Path, destination: &Path) -> Result<InstallReport, String> {
    let catalog = shipped_catalog()?;
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    let mut copied = Vec::new();
    let mut skipped = Vec::new();
    for skill in &catalog.skills {
        match skill.origin {
            SkillOrigin::Unpinned => skipped.push(SkippedSkill {
                name: skill.name.clone(),
                reason: "Sin revisión fijada".into(),
            }),
            SkillOrigin::Plugin => {
                let source = repo_join(repo, &skill.source)?;
                let target = destination.join(&skill.name);
                if target.exists() {
                    fs::remove_dir_all(&target).map_err(|error| error.to_string())?;
                }
                copy_skill(&source, &target)?;
                let report = crate::security::guard::scan(&target, false)?;
                if report.findings.is_empty() {
                    copied.push(skill.name.clone());
                } else {
                    fs::remove_dir_all(&target).map_err(|error| error.to_string())?;
                    skipped.push(SkippedSkill {
                        name: skill.name.clone(),
                        reason: "El guardia bloqueó la copia".into(),
                    });
                }
            }
        }
    }
    Ok(InstallReport {
        copied,
        skipped,
        protocols: catalog.protocols,
    })
}

pub fn copy_skill(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("La skill de origen debe ser un directorio, no un enlace.".into());
    }
    fs::create_dir_all(destination).map_err(|error| error.to_string())?;
    copy_children(source, destination)
}

fn copy_children(source: &Path, destination: &Path) -> Result<(), String> {
    let entries = fs::read_dir(source).map_err(|error| error.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text == ".git" || name_text == "node_modules" || name_text == "target" {
            continue;
        }
        if crate::security::guard::is_secret_name(&name_text) {
            continue;
        }
        let target = destination.join(&name);
        if file_type.is_dir() {
            fs::create_dir_all(&target).map_err(|error| error.to_string())?;
            copy_children(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn validate(catalog: &CapabilityCatalog) -> Result<(), String> {
    validate_chambers(&catalog.chambers)?;
    let mut names = Vec::new();
    for skill in &catalog.skills {
        if !valid_skill_name(&skill.name) {
            return Err(format!("Nombre de skill inválido: {}", skill.name));
        }
        if names.iter().any(|item| item == &skill.name) {
            return Err(format!("Skill repetida: {}", skill.name));
        }
        names.push(skill.name.clone());
        if skill.roles.is_empty() {
            return Err(format!("Skill sin cámara: {}", skill.name));
        }
        for chamber in skill.roles.iter().chain(skill.defaults.iter()) {
            if !CHAMBERS.contains(&chamber.as_str()) {
                return Err(format!("Cámara desconocida en {}: {chamber}", skill.name));
            }
        }
        for chamber in &skill.defaults {
            if !skill.roles.iter().any(|item| item == chamber) {
                return Err(format!(
                    "Default fuera de la asignación de {}: {chamber}",
                    skill.name
                ));
            }
        }
        if !skill.defaults.is_empty() && skill.origin != SkillOrigin::Plugin {
            return Err(format!(
                "Una skill sin revisión fijada no puede ser default: {}",
                skill.name
            ));
        }
        validate_source(&skill.name, &skill.origin, &skill.source)?;
    }
    let mut protocols = Vec::new();
    for protocol in &catalog.protocols {
        if !matches!(protocol.kind.as_str(), "mcp" | "a2a" | "acp") {
            return Err(format!("Protocolo desconocido: {}", protocol.kind));
        }
        let key = format!("{}:{}", protocol.kind, protocol.name);
        if protocols.iter().any(|item| item == &key) {
            return Err(format!("Protocolo repetido: {key}"));
        }
        protocols.push(key);
        for chamber in &protocol.roles {
            if !CHAMBERS.contains(&chamber.as_str()) || chamber == "guard" {
                return Err(format!(
                    "Cámara inválida en {} {}: {chamber}",
                    protocol.kind, protocol.name
                ));
            }
        }
        if protocol.locator.contains("..") || Path::new(&protocol.locator).is_absolute() {
            return Err(format!(
                "Localizador inválido: {} {}",
                protocol.kind, protocol.name
            ));
        }
    }
    Ok(())
}

fn validate_chambers(chambers: &BTreeMap<String, ChamberModel>) -> Result<(), String> {
    for name in chambers.keys() {
        if !MODEL_CHAMBERS.contains(&name.as_str()) {
            return Err(format!("Cámara sin modelo configurable: {name}"));
        }
    }
    let get = |name: &str| {
        chambers
            .get(name)
            .ok_or_else(|| format!("Falta el modelo de la cámara {name}"))
    };
    for name in MODEL_CHAMBERS {
        let entry = get(name)?;
        if [&entry.harness, &entry.model, &entry.family]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(format!("Modelo incompleto en la cámara {name}"));
        }
    }
    let (lower, senate, president) = (get("lower_house")?, get("senate")?, get("president")?);
    if lower.family.eq_ignore_ascii_case(&senate.family) {
        return Err(format!(
            "lower_house y senate comparten familia ({}): el Red Team debe ser de otra familia.",
            lower.family
        ));
    }
    for rival in [lower, senate] {
        if president.model.eq_ignore_ascii_case(&rival.model) {
            return Err(format!(
                "president repite el modelo de un rival: {}",
                president.model
            ));
        }
    }
    Ok(())
}

fn validate_source(name: &str, origin: &SkillOrigin, source: &str) -> Result<(), String> {
    if source.is_empty()
        || source.contains('\\')
        || source.contains("..")
        || source.to_ascii_lowercase().contains("users/")
        || source.contains('@')
    {
        return Err(format!("Origen inválido: {name}"));
    }
    match origin {
        SkillOrigin::Plugin => {
            if Path::new(source).is_absolute()
                || !(source.starts_with("agents/parlamento/assets/")
                    || source.starts_with("plugins/"))
            {
                return Err(format!("La skill del plugin usa una ruta relativa: {name}"));
            }
        }
        SkillOrigin::Unpinned => {
            if source.contains(':') {
                return Err(format!("Origen inválido: {name}"));
            }
        }
    }
    Ok(())
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn repo_join(repo: &Path, source: &str) -> Result<PathBuf, String> {
    if Path::new(source).is_absolute() || source.contains("..") {
        return Err(format!("Ruta de skill rechazada: {source}"));
    }
    let path = repo.join(source);
    let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(format!("No está la skill del plugin: {source}"));
    }
    Ok(path)
}
