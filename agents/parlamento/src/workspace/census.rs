//! Censo: qué harnesses y modelos puede sentar esta máquina en Parlamento.
//!
//! - Nada se inspecciona sin permiso explícito del usuario (`consent`), en cada escaneo: lo da el
//!   humano en su terminal o con un código de un solo uso de `parlamento gate`.
//! - El escaneo solo mira: binarios de harness en el `PATH` (y su `--version`), si existen sus
//!   carpetas de configuración (nunca su contenido), CPU y RAM, `nvidia-smi` y `ollama list`.
//! - El perfil vive fuera de todo repositorio (`user_config_dir`) y no guarda rutas.
//! - Elegir asientos es Rust determinista sobre `baml_src/roster.json`: no llama a ningún modelo.
//! - Lo que el usuario pide a mano (`pin` o `seats` en una sesión) gana siempre; si rompe una
//!   regla de familias, queda como aviso, no como error.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::workspace::catalog;
use crate::workspace::evals_store::utc_timestamp_now;
use crate::workspace::project::run_capped;

pub const CENSUS_DIR_ENV: &str = "PARLAMENTO_CENSUS_DIR";
const PROFILE_FILE: &str = "census.json";
const SCHEMA: u16 = 1;
const ROSTER_JSON: &str = include_str!("../../baml_src/roster.json");
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

pub const CHAMBER_ROLES: &[&str] = &["lower_house", "senate", "budget", "president"];
pub const COLOSSEUM_ROLES: &[&str] = &[
    "colosseum.blue",
    "colosseum.red",
    "colosseum.judge",
    "colosseum.moderator",
];

pub const E_CONSENT: &str = "E_CONSENT";

// ---------------------------------------------------------------------------------------------
// Roster

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Aptitudes {
    pub design: u8,
    pub critique: u8,
    pub judgment: u8,
    pub thrift: u8,
    pub protocol: u8,
}

#[derive(Debug, Deserialize)]
struct HarnessEntry {
    id: String,
    name: String,
    bins: Vec<String>,
    config: Vec<String>,
    models: Vec<String>,
    #[serde(default)]
    slugs: BTreeMap<String, String>,
    #[serde(default)]
    local: bool,
    /// Familia cuyos modelos sirve este harness de primera mano (Claude Code → Anthropic).
    #[serde(default)]
    home: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
    family: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(flatten)]
    apt: Aptitudes,
}

#[derive(Debug, Deserialize)]
struct Roster {
    harnesses: Vec<HarnessEntry>,
    models: Vec<ModelEntry>,
}

fn roster() -> &'static Roster {
    static ROSTER: OnceLock<Roster> = OnceLock::new();
    ROSTER.get_or_init(|| serde_json::from_str(ROSTER_JSON).expect("baml_src/roster.json válido"))
}

fn roster_model(model: &str) -> Option<&'static ModelEntry> {
    let model = model.trim();
    roster().models.iter().find(|entry| {
        std::iter::once(&entry.id)
            .chain(&entry.aliases)
            .any(|name| name.eq_ignore_ascii_case(model))
    })
}

fn roster_harness(id: &str) -> Option<&'static HarnessEntry> {
    roster()
        .harnesses
        .iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(id.trim()))
}

/// Familia de un modelo: la del padrón o, si no está, la que sugiere su nombre.
pub fn infer_family(model: &str) -> String {
    if let Some(entry) = roster_model(model) {
        return entry.family.clone();
    }
    let lower = model.to_ascii_lowercase();
    const HINTS: &[(&[&str], &str)] = &[
        (&["claude", "opus", "sonnet", "haiku", "fable"], "Anthropic"),
        (&["gpt", "codex", "sol-", "sol "], "OpenAI"),
        (&["gemini", "gemma"], "Google"),
        (&["grok"], "xAI"),
        (&["composer"], "Cursor"),
        (&["kimi"], "Moonshot"),
        (&["qwen"], "Alibaba"),
        (&["llama"], "Meta"),
        (&["deepseek"], "DeepSeek"),
        (&["mistral", "mixtral", "devstral", "codestral"], "Mistral"),
        (&["phi"], "Microsoft"),
    ];
    HINTS
        .iter()
        .find(|(needles, _)| needles.iter().any(|needle| lower.contains(needle)))
        .map(|(_, family)| family.to_string())
        .unwrap_or_else(|| "Other".into())
}

// ---------------------------------------------------------------------------------------------
// Roles

#[derive(Debug, Clone, Copy)]
enum Axis {
    Design,
    Critique,
    /// Presupuesto: recorta costes con criterio, no solo barato (media de crítica y austeridad).
    Budget,
    Judgment,
    Protocol,
}

impl Axis {
    fn of(self, apt: &Aptitudes) -> u8 {
        match self {
            Self::Design => apt.design,
            Self::Critique => apt.critique,
            Self::Budget => (apt.critique + apt.thrift).div_ceil(2),
            Self::Judgment => apt.judgment,
            Self::Protocol => apt.protocol,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Design => "diseño",
            Self::Critique => "crítica",
            Self::Budget => "austeridad crítica",
            Self::Judgment => "juicio",
            Self::Protocol => "protocolo",
        }
    }
}

fn axis(role: &str) -> Option<Axis> {
    Some(match role {
        "lower_house" | "colosseum.blue" => Axis::Design,
        "senate" | "colosseum.red" => Axis::Critique,
        "budget" => Axis::Budget,
        "president" | "colosseum.judge" => Axis::Judgment,
        "colosseum.moderator" => Axis::Protocol,
        _ => return None,
    })
}

/// `all` expande a todas las cámaras con modelo y a los roles de `logic-colosseum`.
pub fn expand_role(role: &str) -> Result<Vec<&'static str>, String> {
    let role = role.trim();
    if role.eq_ignore_ascii_case("all") || role.eq_ignore_ascii_case("todas") {
        return Ok(CHAMBER_ROLES.iter().chain(COLOSSEUM_ROLES).copied().collect());
    }
    if role.eq_ignore_ascii_case("colosseum") {
        return Ok(COLOSSEUM_ROLES.to_vec());
    }
    let short = format!("colosseum.{role}");
    CHAMBER_ROLES
        .iter()
        .chain(COLOSSEUM_ROLES)
        .find(|known| known.eq_ignore_ascii_case(role) || known.eq_ignore_ascii_case(&short))
        .map(|known| vec![*known])
        .ok_or_else(|| {
            format!(
                "Rol desconocido: {role}. Usa una cámara ({}), un rol de colosseum (blue, red, judge, moderator), colosseum o all.",
                CHAMBER_ROLES.join(", ")
            )
        })
}

// ---------------------------------------------------------------------------------------------
// Profile

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Seat {
    pub harness: String,
    pub model: String,
    pub family: String,
    /// Identificador que espera `task_start` cuando difiere del nombre (p. ej. Antigravity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// `recommended`, `pinned`, `session` o `catalog`.
    pub source: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// Asientos por rol (`lower_house`, …, `colosseum.moderator`).
pub type Seats = BTreeMap<String, Seat>;

/// Lo que el usuario pide: "usa parlamento con <modelo> de <harness>".
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SeatRequest {
    pub harness: String,
    pub model: String,
    #[serde(default)]
    pub family: Option<String>,
}

impl SeatRequest {
    /// `harness:modelo[:familia]`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut parts = raw.splitn(3, ':').map(str::trim);
        let (Some(harness), Some(model)) = (parts.next(), parts.next()) else {
            return Err(format!("Asiento inválido `{raw}`: usa harness:modelo[:familia]"));
        };
        if harness.is_empty() || model.is_empty() {
            return Err(format!("Asiento inválido `{raw}`: usa harness:modelo[:familia]"));
        }
        Ok(Self {
            harness: harness.into(),
            model: model.into(),
            family: parts.next().filter(|f| !f.is_empty()).map(str::to_string),
        })
    }

    fn seat(&self, source: &str) -> Seat {
        let family = self
            .family
            .clone()
            .unwrap_or_else(|| infer_family(&self.model));
        let slug = roster_harness(&self.harness).and_then(|entry| entry.slugs.get(&self.model).cloned());
        Seat {
            harness: self.harness.clone(),
            model: self.model.clone(),
            family,
            slug,
            source: source.into(),
            why: "pedido por el usuario".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub vram_gb: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Machine {
    pub os: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    pub cores: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_free_gb: Option<f64>,
    #[serde(default)]
    pub gpus: Vec<Gpu>,
    /// Aforo: tareas hijas de cámara que conviene correr en paralelo en esta máquina.
    pub aforo: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessFound {
    pub id: String,
    pub name: String,
    /// `path` (binario encontrado) o `deska` (declarado por `tasks_list`).
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub configured: bool,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModel {
    pub name: String,
    pub size_gb: f64,
    pub family: String,
    /// `gpu`, `cpu` (lento) o `no_cabe`.
    pub fit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quorum {
    pub families: Vec<String>,
    /// `completo` (3+ familias), `degradado` (2: el juez repite familia) o `sin_quorum` (1).
    pub plenary: String,
    /// Comisión y Lectura Única necesitan 2 familias para separar Cámara Baja y Senado.
    pub committee: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposal {
    pub seats: BTreeMap<String, Seat>,
    /// Suplente de cada rol, de la misma familia si existe, para cuando el titular falla.
    pub substitutes: BTreeMap<String, Seat>,
    pub quorum: Quorum,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Adopted {
    pub at: String,
    pub seats: BTreeMap<String, Seat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub schema: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scanned_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    #[serde(default)]
    pub harnesses: Vec<HarnessFound>,
    #[serde(default)]
    pub local_models: Vec<LocalModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<Adopted>,
    #[serde(default)]
    pub pins: BTreeMap<String, Seat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined_at: Option<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            scanned_at: None,
            machine: None,
            harnesses: Vec::new(),
            local_models: Vec::new(),
            proposal: None,
            adopted: None,
            pins: BTreeMap::new(),
            declined_at: None,
        }
    }
}

pub fn census_dir() -> Result<PathBuf, String> {
    super::user_config_dir(CENSUS_DIR_ENV, "census")
}

pub fn load(dir: &Path) -> Result<Option<Profile>, String> {
    let path = dir.join(PROFILE_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("Censo ilegible ({}): {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn save(dir: &Path, profile: &Profile) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(profile).map_err(|error| error.to_string())?;
    fs::write(dir.join(PROFILE_FILE), text + "\n").map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------------------------
// Consent

/// Lo que inspecciona un escaneo, para mostrarlo al usuario antes de pedir permiso.
pub fn notice() -> Value {
    let bins: Vec<String> = roster()
        .harnesses
        .iter()
        .flat_map(|entry| entry.bins.iter().cloned())
        .collect();
    json!({
        "reads": [
            format!("binarios en el PATH: {}", bins.join(", ")),
            "`--version` de cada harness encontrado (máx. 4 s)",
            "si existen sus carpetas de configuración (nunca su contenido)",
            "CPU, núcleos y RAM del sistema",
            "GPU con `nvidia-smi`, si está instalado",
            "modelos locales con `ollama list`, si está instalado",
        ],
        "never": [
            "no lee credenciales, historiales ni archivos de proyecto",
            "no llama a ningún modelo ni a la red",
            "no guarda rutas; el perfil queda fuera de todo repositorio",
        ],
        "writes": census_dir().map(|dir| dir.join(PROFILE_FILE).display().to_string()).unwrap_or_default(),
    })
}

fn consent_error(action: &str) -> String {
    json!({
        "e": E_CONSENT,
        "d": {
            "action": action,
            "hint": "Solo el humano concede este permiso: pídele que ejecute `parlamento gate` y repite con el código que te dé.",
            "notice": notice(),
        }
    })
    .to_string()
}

// ---------------------------------------------------------------------------------------------
// Scan

/// Harness que Deska declara en `tasks_list` aunque su binario no esté en el `PATH`.
#[derive(Debug, Clone, Deserialize)]
pub struct DeclaredHarness {
    pub harness: String,
    #[serde(default)]
    pub models: Vec<String>,
}

pub fn scan(dir: &Path, consent: bool, declared: &[DeclaredHarness]) -> Result<Value, String> {
    if !consent {
        return Err(consent_error("scan"));
    }
    let machine = probe_machine();
    let mut harnesses = probe_harnesses();
    merge_declared(&mut harnesses, declared);
    let local_models = if harnesses.iter().any(|h| h.id == "ollama") {
        probe_ollama(&machine)
    } else {
        Vec::new()
    };
    let mut profile = load(dir)?.unwrap_or_default();
    let pool = candidates(&harnesses, &local_models);
    let proposal = propose(&pool, &profile.pins);
    profile.schema = SCHEMA;
    profile.scanned_at = Some(utc_timestamp_now());
    profile.machine = Some(machine);
    profile.harnesses = harnesses;
    profile.local_models = local_models;
    profile.proposal = Some(proposal);
    save(dir, &profile)?;
    Ok(json!({
        "profile": profile,
        "next": "Muestra la propuesta al usuario. Para adoptarla hace falta otro código de `parlamento gate` (op=adopt, code).",
    }))
}

fn merge_declared(found: &mut Vec<HarnessFound>, declared: &[DeclaredHarness]) {
    for item in declared {
        let id = item.harness.trim();
        if id.is_empty() {
            continue;
        }
        let known = roster_harness(id);
        let models = if item.models.is_empty() {
            known.map(|entry| entry.models.clone()).unwrap_or_default()
        } else {
            item.models.clone()
        };
        if let Some(existing) = found.iter_mut().find(|h| h.id.eq_ignore_ascii_case(id)) {
            for model in models {
                if !existing.models.iter().any(|m| m.eq_ignore_ascii_case(&model)) {
                    existing.models.push(model);
                }
            }
            continue;
        }
        found.push(HarnessFound {
            id: known.map(|entry| entry.id.clone()).unwrap_or_else(|| id.to_string()),
            name: known.map(|entry| entry.name.clone()).unwrap_or_else(|| id.to_string()),
            source: "deska".into(),
            version: None,
            configured: true,
            models,
        });
    }
}

fn probe_machine() -> Machine {
    let cores = std::thread::available_parallelism().map(usize::from).unwrap_or(1);
    let (ram_gb, ram_free_gb) = probe_ram();
    let mut gpus = probe_nvidia();
    if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        if let Some(ram) = ram_gb {
            gpus.push(Gpu {
                name: "Apple Silicon (memoria unificada)".into(),
                vram_gb: round1(ram * 0.66),
            });
        }
    }
    Machine {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        cpu: probe_cpu(),
        cores,
        ram_gb,
        ram_free_gb,
        gpus,
        aforo: aforo(cores, ram_free_gb.or(ram_gb)),
    }
}

/// Cada tarea hija de un harness ocupa ~1,5 GiB y un par de núcleos; nunca más de 6 a la vez.
fn aforo(cores: usize, ram_free_gb: Option<f64>) -> usize {
    let by_cpu = (cores / 2).max(1);
    let by_ram = ram_free_gb.map_or(by_cpu, |ram| (ram / 1.5) as usize);
    by_cpu.min(by_ram).clamp(1, 6)
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn probe_cpu() -> Option<String> {
    let raw = if cfg!(target_os = "linux") {
        fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("model name"))
                .and_then(|line| line.split_once(':'))
                .map(|(_, value)| value.to_string())
        })
    } else if cfg!(target_os = "macos") {
        run_capped(
            Command::new("sysctl").args(["-n", "machdep.cpu.brand_string"]),
            PROBE_TIMEOUT,
        )
    } else {
        std::env::var("PROCESSOR_IDENTIFIER").ok()
    };
    raw.map(|value| value.trim().chars().take(80).collect::<String>())
        .filter(|value| !value.is_empty())
}

fn probe_ram() -> (Option<f64>, Option<f64>) {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if cfg!(target_os = "linux") {
        let Ok(text) = fs::read_to_string("/proc/meminfo") else {
            return (None, None);
        };
        let field = |name: &str| {
            text.lines()
                .find(|line| line.starts_with(name))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<f64>().ok())
                .map(|kb| round1(kb * 1024.0 / GIB))
        };
        return (field("MemTotal:"), field("MemAvailable:"));
    }
    let bytes = if cfg!(target_os = "macos") {
        run_capped(Command::new("sysctl").args(["-n", "hw.memsize"]), PROBE_TIMEOUT)
    } else if cfg!(windows) {
        run_capped(
            Command::new("powershell").args([
                "-NoProfile",
                "-Command",
                "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory",
            ]),
            PROBE_TIMEOUT,
        )
    } else {
        None
    };
    let total = bytes
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .map(|value| round1(value / GIB));
    (total, None)
}

fn probe_nvidia() -> Vec<Gpu> {
    let Some(path) = which("nvidia-smi") else {
        return Vec::new();
    };
    let output = run_capped(
        Command::new(path).args([
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ]),
        PROBE_TIMEOUT,
    )
    .unwrap_or_default();
    parse_nvidia(&output)
}

pub fn parse_nvidia(output: &str) -> Vec<Gpu> {
    output
        .lines()
        .filter_map(|line| {
            let (name, mib) = line.rsplit_once(',')?;
            let mib = mib.trim().parse::<f64>().ok()?;
            Some(Gpu {
                name: name.trim().chars().take(60).collect(),
                vram_gb: round1(mib / 1024.0),
            })
        })
        .collect()
}

fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter()
            .map(|ext| dir.join(format!("{bin}{ext}")))
            .find(|candidate| candidate.is_file())
    })
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn probe_harnesses() -> Vec<HarnessFound> {
    let home = home_dir();
    roster()
        .harnesses
        .iter()
        .filter_map(|entry| {
            let path = entry.bins.iter().find_map(|bin| which(bin))?;
            let version = run_capped(Command::new(&path).arg("--version"), PROBE_TIMEOUT)
                .and_then(|out| out.lines().next().map(str::trim).map(str::to_string))
                .filter(|line| !line.is_empty())
                .map(|line| line.chars().take(60).collect());
            let configured = home.as_ref().is_some_and(|home| {
                entry.config.iter().any(|rel| home.join(rel).exists())
            });
            Some(HarnessFound {
                id: entry.id.clone(),
                name: entry.name.clone(),
                source: "path".into(),
                version,
                configured,
                models: entry.models.clone(),
            })
        })
        .collect()
}

fn probe_ollama(machine: &Machine) -> Vec<LocalModel> {
    let Some(path) = which("ollama") else {
        return Vec::new();
    };
    let output = run_capped(Command::new(path).arg("list"), PROBE_TIMEOUT).unwrap_or_default();
    parse_ollama(&output, machine)
}

/// `ollama list`: `NAME  ID  SIZE  MODIFIED`, con `SIZE` como `19 GB` o `830 MB`.
pub fn parse_ollama(output: &str, machine: &Machine) -> Vec<LocalModel> {
    let vram = machine.gpus.iter().map(|gpu| gpu.vram_gb).fold(0.0, f64::max);
    let ram = machine.ram_free_gb.or(machine.ram_gb).unwrap_or(0.0);
    output
        .lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let name = cols.first()?.to_string();
            let unit_at = cols.iter().position(|col| matches!(*col, "GB" | "MB" | "KB"))?;
            let number = cols.get(unit_at.checked_sub(1)?)?.parse::<f64>().ok()?;
            let size_gb = match cols[unit_at] {
                "GB" => number,
                "MB" => number / 1024.0,
                _ => number / (1024.0 * 1024.0),
            };
            let need = size_gb * 1.2;
            let fit = if vram >= need {
                "gpu"
            } else if ram >= need {
                "cpu"
            } else {
                "no_cabe"
            };
            Some(LocalModel {
                family: infer_family(&name),
                name,
                size_gb: round1(size_gb),
                fit: fit.into(),
            })
        })
        .collect()
}

/// Aptitud de un modelo local por su tamaño (`:32b`, o ~2 B de parámetros por GB en Q4).
fn local_aptitudes(model: &LocalModel) -> Aptitudes {
    let params = model
        .name
        .rsplit(':')
        .next()
        .and_then(|tag| {
            let digits: String = tag
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let rest = tag.to_ascii_lowercase();
            (rest.contains('b') && !digits.is_empty())
                .then(|| digits.parse::<f64>().ok())
                .flatten()
        })
        .unwrap_or(model.size_gb * 2.0);
    let tier: u8 = match params {
        p if p >= 100.0 => 7,
        p if p >= 60.0 => 6,
        p if p >= 25.0 => 5,
        p if p >= 12.0 => 4,
        p if p >= 6.0 => 3,
        _ => 2,
    };
    Aptitudes {
        design: tier,
        critique: tier,
        judgment: tier.saturating_sub(1),
        thrift: if model.fit == "gpu" { 10 } else { 6 },
        protocol: (tier + 1).min(10),
    }
}

// ---------------------------------------------------------------------------------------------
// Investidura (seat selection)

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub harness: String,
    pub model: String,
    pub family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub apt: Aptitudes,
    /// Local (Ollama): sin tarea hija de Deska; el prompt se traslada a mano.
    pub local: bool,
    /// El harness es el de la familia del modelo (Opus en Claude Code, no en Antigravity).
    #[serde(skip)]
    pub native: bool,
    /// Se encontró la configuración del harness: hay sesión iniciada o al menos un uso previo.
    #[serde(skip)]
    pub configured: bool,
}

pub fn candidates(harnesses: &[HarnessFound], local: &[LocalModel]) -> Vec<Candidate> {
    let mut pool = Vec::new();
    for harness in harnesses {
        let entry = roster_harness(&harness.id);
        if entry.is_some_and(|entry| entry.local) {
            continue;
        }
        for model in &harness.models {
            let known = roster_model(model);
            let family = known
                .map(|m| m.family.clone())
                .unwrap_or_else(|| infer_family(model));
            let native = entry
                .and_then(|entry| entry.home.as_deref())
                .is_some_and(|home| home.eq_ignore_ascii_case(&family));
            pool.push(Candidate {
                harness: harness.id.clone(),
                model: known.map(|m| m.id.clone()).unwrap_or_else(|| model.clone()),
                family,
                slug: entry.and_then(|entry| entry.slugs.get(model).cloned()),
                apt: known.map(|m| m.apt).unwrap_or(Aptitudes {
                    design: 5,
                    critique: 5,
                    judgment: 5,
                    thrift: 5,
                    protocol: 5,
                }),
                local: false,
                native,
                configured: harness.configured,
            });
        }
    }
    for model in local.iter().filter(|model| model.fit != "no_cabe") {
        pool.push(Candidate {
            harness: "ollama".into(),
            model: model.name.clone(),
            family: model.family.clone(),
            slug: None,
            apt: local_aptitudes(model),
            local: true,
            native: false,
            configured: true,
        });
    }
    pool.sort_by(|a, b| (&a.harness, &a.model).cmp(&(&b.harness, &b.model)));
    pool.dedup_by(|a, b| a.harness == b.harness && a.model == b.model);
    pool
}

struct Pick<'a> {
    role: &'a str,
    model: &'a str,
    family: &'a str,
}

/// Bonus y avisos de las reglas de familias sobre un conjunto de asientos. Las mismas reglas que
/// `catalog::validate_chambers`, más las de `logic-colosseum`, pero como puntos, no como error.
fn family_rules(picks: &[Pick]) -> (i32, Vec<String>) {
    let get = |role: &str| picks.iter().find(|pick| pick.role == role);
    let mut score = 0;
    let mut warnings = Vec::new();
    let pairs = [("lower_house", "senate"), ("colosseum.blue", "colosseum.red")];
    for (left, right) in pairs {
        if let (Some(a), Some(b)) = (get(left), get(right)) {
            if a.family.eq_ignore_ascii_case(b.family) {
                score -= 100;
                warnings.push(format!(
                    "{left} y {right} comparten familia ({}): el Red Team pierde independencia.",
                    a.family
                ));
            }
        }
    }
    let judges = [
        ("president", "lower_house", "senate"),
        ("colosseum.judge", "colosseum.blue", "colosseum.red"),
    ];
    for (judge, proposer, critic) in judges {
        let Some(j) = get(judge) else { continue };
        for (rival, bonus) in [(proposer, 8), (critic, 4)] {
            let Some(r) = get(rival) else { continue };
            if j.model.eq_ignore_ascii_case(r.model) {
                score -= 100;
                warnings.push(format!("{judge} repite el modelo de {rival}: {}.", j.model));
            } else if !j.family.eq_ignore_ascii_case(r.family) {
                score += bonus;
            }
        }
    }
    if let Some(moderator) = get("colosseum.moderator") {
        let clash = ["colosseum.blue", "colosseum.red", "colosseum.judge"]
            .iter()
            .filter_map(|role| get(role))
            .any(|other| other.model.eq_ignore_ascii_case(moderator.model));
        if clash {
            score -= 10;
        }
    }
    (score, warnings)
}

/// Aptitud ×4, para que un punto de aptitud pese más que el harness. Con el mismo modelo en dos
/// harnesses gana el nativo y configurado: Opus 5.5 va por Claude Code y no por Antigravity.
fn seat_score(role: &str, candidate: &Candidate) -> i32 {
    let base = axis(role).map_or(0, |axis| i32::from(axis.of(&candidate.apt)) * 4);
    base - if candidate.local { 2 } else { 0 }
        + if candidate.native { 1 } else { 0 }
        - if candidate.configured { 0 } else { 2 }
}

/// Por rol: el mejor de cada familia y los 6 mejores en total, para que la búsqueda sea pequeña.
fn shortlist<'a>(role: &str, pool: &'a [Candidate]) -> Vec<&'a Candidate> {
    let mut ranked: Vec<&Candidate> = pool.iter().collect();
    ranked.sort_by_key(|c| std::cmp::Reverse((seat_score(role, c), c.apt.thrift)));
    let mut keep: Vec<&Candidate> = ranked.iter().take(6).copied().collect();
    let mut families = BTreeSet::new();
    for candidate in &ranked {
        if families.insert(candidate.family.to_ascii_lowercase())
            && !keep.iter().any(|k| std::ptr::eq(*k, *candidate))
        {
            keep.push(*candidate);
        }
    }
    keep
}

fn solve(roles: &[&str], pool: &[Candidate], pinned: &BTreeMap<String, Candidate>) -> Vec<Candidate> {
    let options: Vec<Vec<&Candidate>> = roles
        .iter()
        .map(|role| match pinned.get(*role) {
            Some(pin) => vec![pin],
            None => shortlist(role, pool),
        })
        .collect();
    if options.iter().any(Vec::is_empty) {
        return Vec::new();
    }
    let mut best: Option<((i32, i32), Vec<&Candidate>)> = None;
    let mut current = Vec::with_capacity(roles.len());
    search(roles, &options, &mut current, &mut best);
    best.map(|(_, picks)| picks.into_iter().cloned().collect())
        .unwrap_or_default()
}

fn search<'a>(
    roles: &[&str],
    options: &[Vec<&'a Candidate>],
    current: &mut Vec<&'a Candidate>,
    best: &mut Option<((i32, i32), Vec<&'a Candidate>)>,
) {
    let depth = current.len();
    if depth == roles.len() {
        let picks: Vec<Pick> = roles
            .iter()
            .zip(current.iter())
            .map(|(role, c)| Pick { role, model: &c.model, family: &c.family })
            .collect();
        let base: i32 = roles.iter().zip(current.iter()).map(|(r, c)| seat_score(r, c)).sum();
        let key = (
            base + family_rules(&picks).0,
            current.iter().map(|c| i32::from(c.apt.thrift)).sum(),
        );
        if best.as_ref().is_none_or(|(top, _)| key > *top) {
            *best = Some((key, current.clone()));
        }
        return;
    }
    for candidate in &options[depth] {
        current.push(candidate);
        search(roles, options, current, best);
        current.pop();
    }
}

fn why(role: &str, candidate: &Candidate) -> String {
    let mut text = axis(role)
        .map(|axis| format!("{} {}/10", axis.label(), axis.of(&candidate.apt)))
        .unwrap_or_default();
    if candidate.local {
        text.push_str("; local, traslado manual del prompt");
    }
    text
}

fn to_seat(role: &str, candidate: &Candidate, source: &str) -> Seat {
    Seat {
        harness: candidate.harness.clone(),
        model: candidate.model.clone(),
        family: candidate.family.clone(),
        slug: candidate.slug.clone(),
        source: source.into(),
        why: why(role, candidate),
    }
}

fn pin_candidate(seat: &Seat) -> Candidate {
    Candidate {
        harness: seat.harness.clone(),
        model: seat.model.clone(),
        family: seat.family.clone(),
        slug: seat.slug.clone(),
        apt: roster_model(&seat.model).map(|m| m.apt).unwrap_or(Aptitudes {
            design: 5,
            critique: 5,
            judgment: 5,
            thrift: 5,
            protocol: 5,
        }),
        local: seat.harness == "ollama",
        native: true,
        configured: true,
    }
}

pub fn propose(pool: &[Candidate], pins: &BTreeMap<String, Seat>) -> Proposal {
    let pinned: BTreeMap<String, Candidate> = pins
        .iter()
        .map(|(role, seat)| (role.clone(), pin_candidate(seat)))
        .collect();
    let mut seats = BTreeMap::new();
    for roles in [CHAMBER_ROLES, COLOSSEUM_ROLES] {
        let picks = solve(roles, pool, &pinned);
        for (role, candidate) in roles.iter().zip(picks.iter()) {
            let source = if pins.contains_key(*role) { "pinned" } else { "recommended" };
            let mut seat = to_seat(role, candidate, source);
            if let Some(pin) = pins.get(*role) {
                seat.why = pin.why.clone();
            }
            seats.insert(role.to_string(), seat);
        }
    }
    let substitutes = seats
        .iter()
        .filter_map(|(role, seat)| {
            let mut alternatives: Vec<&Candidate> = pool
                .iter()
                .filter(|c| !c.model.eq_ignore_ascii_case(&seat.model))
                .collect();
            alternatives.sort_by_key(|c| {
                std::cmp::Reverse((
                    c.family.eq_ignore_ascii_case(&seat.family),
                    seat_score(role, c),
                    c.apt.thrift,
                ))
            });
            alternatives
                .first()
                .map(|c| (role.clone(), to_seat(role, c, "substitute")))
        })
        .collect();
    let families: Vec<String> = pool
        .iter()
        .map(|c| c.family.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let quorum = Quorum {
        plenary: match families.len() {
            0 | 1 => "sin_quorum",
            2 => "degradado",
            _ => "completo",
        }
        .into(),
        committee: families.len() >= 2,
        families,
    };
    let mut warnings = seat_warnings(&seats);
    if pool.is_empty() {
        warnings.push(
            "No se encontró ningún harness: Parlamento seguirá con el catálogo y el modo manual."
                .into(),
        );
    }
    Proposal {
        seats,
        substitutes,
        quorum,
        warnings,
    }
}

pub fn seat_warnings(seats: &BTreeMap<String, Seat>) -> Vec<String> {
    let picks: Vec<Pick> = seats
        .iter()
        .map(|(role, seat)| Pick {
            role,
            model: &seat.model,
            family: &seat.family,
        })
        .collect();
    family_rules(&picks).1
}

// ---------------------------------------------------------------------------------------------
// Operations

pub fn adopt(dir: &Path, consent: bool) -> Result<Value, String> {
    if !consent {
        return Err(consent_error("adopt"));
    }
    let mut profile = load(dir)?.ok_or("No hay censo: ejecuta primero el escaneo (op=scan).")?;
    let proposal = profile
        .proposal
        .clone()
        .ok_or("El censo no tiene propuesta: ejecuta el escaneo (op=scan).")?;
    profile.adopted = Some(Adopted {
        at: utc_timestamp_now(),
        seats: proposal.seats,
    });
    profile.declined_at = None;
    save(dir, &profile)?;
    status(dir)
}

pub fn pin(dir: &Path, role: &str, request: &SeatRequest) -> Result<Value, String> {
    let mut profile = load(dir)?.unwrap_or_default();
    for role in expand_role(role)? {
        profile.pins.insert(role.to_string(), request.seat("pinned"));
    }
    profile.declined_at = None;
    refresh_proposal(&mut profile);
    save(dir, &profile)?;
    status(dir)
}

pub fn unpin(dir: &Path, role: &str) -> Result<Value, String> {
    let mut profile = load(dir)?.unwrap_or_default();
    for role in expand_role(role)? {
        profile.pins.remove(role);
    }
    refresh_proposal(&mut profile);
    save(dir, &profile)?;
    status(dir)
}

/// Recalcula la propuesta con lo ya censado (sin volver a inspeccionar la máquina). Nunca toca lo
/// adoptado: cambiar asientos vigentes exige el permiso de `adopt`.
fn refresh_proposal(profile: &mut Profile) {
    if profile.proposal.is_some() {
        let pool = candidates(&profile.harnesses, &profile.local_models);
        profile.proposal = Some(propose(&pool, &profile.pins));
    }
}

pub fn decline(dir: &Path) -> Result<Value, String> {
    let mut profile = load(dir)?.unwrap_or_default();
    profile.declined_at = Some(utc_timestamp_now());
    save(dir, &profile)?;
    status(dir)
}

pub fn reset(dir: &Path, consent: bool) -> Result<Value, String> {
    if !consent {
        return Err(consent_error("reset"));
    }
    match fs::remove_file(dir.join(PROFILE_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    status(dir)
}

/// Asientos vigentes: catálogo < propuesta adoptada < fijaciones del usuario. `None` si el usuario
/// no adoptó ni fijó nada (Parlamento usa el catálogo tal cual).
pub fn effective_seats(profile: &Profile) -> Result<Option<BTreeMap<String, Seat>>, String> {
    if profile.adopted.is_none() && profile.pins.is_empty() {
        return Ok(None);
    }
    let mut seats = catalog_seats()?;
    if let Some(adopted) = &profile.adopted {
        seats.extend(adopted.seats.clone());
    }
    seats.extend(profile.pins.clone());
    Ok(Some(seats))
}

fn catalog_seats() -> Result<BTreeMap<String, Seat>, String> {
    CHAMBER_ROLES
        .iter()
        .map(|role| {
            let model = catalog::chamber_model(role)?;
            Ok((
                role.to_string(),
                Seat {
                    slug: roster_harness(&model.harness)
                        .and_then(|entry| entry.slugs.get(&model.model).cloned()),
                    harness: model.harness,
                    model: model.model,
                    family: model.family,
                    source: "catalog".into(),
                    why: String::new(),
                },
            ))
        })
        .collect()
}

/// Asientos de una sesión nueva: los vigentes más lo que el usuario pidió para esta sesión.
pub fn session_seats(
    overrides: &[(String, SeatRequest)],
) -> Result<(Option<Seats>, Vec<String>), String> {
    let profile = match census_dir() {
        Ok(dir) => load(&dir)?.unwrap_or_default(),
        Err(_) => Profile::default(),
    };
    let mut seats = effective_seats(&profile)?;
    if !overrides.is_empty() {
        let map = match seats.as_mut() {
            Some(map) => map,
            None => seats.insert(catalog_seats()?),
        };
        for (role, request) in overrides {
            for role in expand_role(role)? {
                map.insert(role.to_string(), request.seat("session"));
            }
        }
    }
    let warnings = seats.as_ref().map(seat_warnings).unwrap_or_default();
    Ok((seats, warnings))
}

/// Nota para `start`: si Parlamento aún no conoce la máquina, el agente debe pedir permiso.
pub fn start_note() -> Value {
    let Some(profile) = census_dir().ok().and_then(|dir| load(&dir).ok().flatten()) else {
        return json!({
            "status": "sin_censo",
            "hint": "Parlamento no conoce esta máquina. Pregunta al usuario si autoriza el censo de harnesses y modelos (parlamento_census op=scan; el usuario aprueba con `parlamento gate`); si dice que no, usa op=decline.",
        });
    };
    let status = profile_status(&profile);
    let hint = (status == "propuesta_pendiente").then_some(
        "Hay una propuesta de asientos sin adoptar. Muéstrala (op=status) y pide permiso para adoptarla (op=adopt; el usuario aprueba con `parlamento gate`).",
    );
    json!({ "status": status, "scanned_at": profile.scanned_at, "hint": hint })
}

pub fn status(dir: &Path) -> Result<Value, String> {
    let Some(profile) = load(dir)? else {
        return Ok(json!({ "status": "sin_censo", "notice": notice() }));
    };
    let seats = effective_seats(&profile)?;
    let warnings = seats.as_ref().map(seat_warnings).unwrap_or_default();
    Ok(json!({
        "status": profile_status(&profile),
        "scanned_at": profile.scanned_at,
        "machine": profile.machine,
        "harnesses": profile.harnesses,
        "local_models": profile.local_models,
        "proposal": profile.proposal,
        "seats": seats,
        "pins": profile.pins,
        "warnings": warnings,
    }))
}

/// La propuesta del último escaneo ya es la investidura adoptada: no hace falta volver a preguntar.
pub fn proposal_is_adopted(profile: &Profile) -> bool {
    match (&profile.proposal, &profile.adopted) {
        (Some(proposal), Some(adopted)) => proposal.seats == adopted.seats,
        _ => false,
    }
}

fn profile_status(profile: &Profile) -> &'static str {
    if profile.declined_at.is_some() {
        "rechazado"
    } else if profile.adopted.is_none() && profile.pins.is_empty() {
        "propuesta_pendiente"
    } else {
        "vigente"
    }
}

// ---------------------------------------------------------------------------------------------
// Render (CLI)

fn seat_line(role: &str, seat: &Seat) -> String {
    let source = match seat.source.as_str() {
        "recommended" => "",
        "pinned" => " [fijado]",
        "session" => " [sesión]",
        "catalog" => " [catálogo]",
        other => return format!("  {role:<20} {} / {} ({}) [{other}]", seat.harness, seat.model, seat.family),
    };
    let why = if seat.why.is_empty() {
        String::new()
    } else {
        format!("  · {}", seat.why)
    };
    format!(
        "  {role:<20} {} / {} ({}){source}{why}",
        seat.harness, seat.model, seat.family
    )
}

/// Cámaras en orden de sesión y después los roles de `logic-colosseum`.
fn in_session_order(seats: &BTreeMap<String, Seat>) -> impl Iterator<Item = (&str, &Seat)> {
    CHAMBER_ROLES
        .iter()
        .chain(COLOSSEUM_ROLES)
        .filter_map(move |role| seats.get(*role).map(|seat| (*role, seat)))
}

/// Diario de Sesiones del censo: lo que vio el escaneo y la investidura propuesta.
pub fn render(profile: &Profile) -> String {
    let mut out = Vec::new();
    out.push(format!(
        "Censo de Parlamento · {}",
        profile.scanned_at.as_deref().unwrap_or("sin escaneo")
    ));
    if let Some(m) = &profile.machine {
        let ram = match (m.ram_gb, m.ram_free_gb) {
            (Some(total), Some(free)) => format!("{total} GiB RAM ({free} libres)"),
            (Some(total), None) => format!("{total} GiB RAM"),
            _ => "RAM desconocida".into(),
        };
        let gpu = if m.gpus.is_empty() {
            "sin GPU".to_string()
        } else {
            m.gpus
                .iter()
                .map(|g| format!("{} {} GiB", g.name, g.vram_gb))
                .collect::<Vec<_>>()
                .join(", ")
        };
        out.push(format!(
            "Equipo: {}/{} · {} núcleos · {ram} · {gpu} · aforo {} cámaras en paralelo",
            m.os, m.arch, m.cores, m.aforo
        ));
    }
    if !profile.harnesses.is_empty() {
        out.push("Harnesses:".into());
        for h in &profile.harnesses {
            out.push(format!(
                "  {:<12} {} · {} · config {} · {} modelos",
                h.id,
                h.version.as_deref().unwrap_or(&h.name),
                h.source,
                if h.configured { "sí" } else { "no" },
                h.models.len()
            ));
        }
    }
    if !profile.local_models.is_empty() {
        out.push("Modelos locales (Ollama):".into());
        for model in &profile.local_models {
            out.push(format!(
                "  {:<24} {} GB · {} · {}",
                model.name, model.size_gb, model.family, model.fit
            ));
        }
    }
    if let Some(proposal) = &profile.proposal {
        let q = &proposal.quorum;
        out.push(format!(
            "Quórum: {} familias ({}) → Pleno {}, Comisión {}",
            q.families.len(),
            q.families.join(", "),
            q.plenary.replace('_', " "),
            if q.committee { "posible" } else { "sin Red Team independiente" }
        ));
        if !proposal_is_adopted(profile) {
            out.push("Investidura propuesta:".into());
            for (role, seat) in in_session_order(&proposal.seats) {
                out.push(seat_line(role, seat));
            }
        }
        if !proposal.substitutes.is_empty() {
            out.push("Suplentes:".into());
            for (role, seat) in in_session_order(&proposal.substitutes) {
                out.push(format!("  {role:<20} {} / {}", seat.harness, seat.model));
            }
        }
        for warning in &proposal.warnings {
            out.push(format!("Aviso: {warning}"));
        }
    }
    if let Ok(Some(seats)) = effective_seats(profile) {
        out.push(format!(
            "Asientos vigentes ({}):",
            if profile.adopted.is_some() { "adoptados" } else { "catálogo + fijados" }
        ));
        for (role, seat) in in_session_order(&seats) {
            out.push(seat_line(role, seat));
        }
        for warning in seat_warnings(&seats) {
            out.push(format!("Aviso: {warning}"));
        }
    }
    out.join("\n")
}
