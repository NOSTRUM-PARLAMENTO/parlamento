use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONFIG_FILENAME: &str = ".cervantes.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Strict,
    Relaxed,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageMode {
    Es,
    En,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub max_words_per_line: usize,
    pub max_prose_lines: usize,
    pub max_commit_subject_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_words_per_line: 20,
            max_prose_lines: 3,
            max_commit_subject_chars: 72,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilePatterns {
    pub strict: Vec<String>,
    pub relaxed: Vec<String>,
    pub off: Vec<String>,
}

impl Default for ProfilePatterns {
    fn default() -> Self {
        Self {
            strict: vec![
                "AGENTS.md".into(),
                "MEMORY.md".into(),
                "docs/**/*.md".into(),
            ],
            relaxed: vec!["README.md".into(), "logs.md".into()],
            off: vec![
                "**/templates/**".into(),
                "target/**".into(),
                "node_modules/**".into(),
                ".git/**".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Glossary {
    /// Map of forbidden/deprecated term -> preferred canonical term (`Plan 022` P22-03).
    pub forbidden: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub languages: Vec<LanguageMode>,
    pub default_profile: Profile,
    pub limits: Limits,
    pub profiles: ProfilePatterns,
    pub glossary: Glossary,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            languages: vec![LanguageMode::Es, LanguageMode::En],
            default_profile: Profile::Relaxed,
            limits: Limits::default(),
            profiles: ProfilePatterns::default(),
            glossary: Glossary::default(),
        }
    }
}

impl Config {
    pub fn parse(input: &str) -> Result<Self, String> {
        let cfg: Config = toml::from_str(input).map_err(|e| format!("invalid {CONFIG_FILENAME}: {e}"))?;
        if cfg.limits.max_words_per_line == 0 {
            return Err("limits.max_words_per_line must be > 0".into());
        }
        if cfg.limits.max_prose_lines == 0 {
            return Err("limits.max_prose_lines must be > 0".into());
        }
        Ok(cfg)
    }

    /// Walks up from `start_dir` looking for `.cervantes.toml`.
    /// Returns `Ok(None)` when absent so global hooks stay inert in opt-out repos.
    pub fn discover(start_dir: &Path) -> Result<Option<(PathBuf, Self)>, String> {
        let mut current = Some(start_dir);
        while let Some(dir) = current {
            let candidate = dir.join(CONFIG_FILENAME);
            if candidate.is_file() {
                let raw = fs::read_to_string(&candidate)
                    .map_err(|e| format!("failed to read {}: {e}", candidate.display()))?;
                let cfg = Self::parse(&raw)?;
                return Ok(Some((candidate, cfg)));
            }
            current = dir.parent();
        }
        Ok(None)
    }

    /// Resolves the effective profile for a repo-relative path.
    /// Precedence: `off` > `strict` > `relaxed` > `default_profile`.
    pub fn profile_for(&self, rel_path: &str) -> Profile {
        let normalized = normalize_path(rel_path);
        if self.profiles.off.iter().any(|p| glob_match(p, &normalized)) {
            return Profile::Off;
        }
        if self.profiles.strict.iter().any(|p| glob_match(p, &normalized)) {
            return Profile::Strict;
        }
        if self.profiles.relaxed.iter().any(|p| glob_match(p, &normalized)) {
            return Profile::Relaxed;
        }
        self.default_profile
    }

    pub fn allows_es(&self) -> bool {
        self.languages.is_empty()
            || self
                .languages
                .iter()
                .any(|l| matches!(l, LanguageMode::Es | LanguageMode::Auto))
    }

    pub fn allows_en(&self) -> bool {
        self.languages.is_empty()
            || self
                .languages
                .iter()
                .any(|l| matches!(l, LanguageMode::En | LanguageMode::Auto))
    }
}

pub fn normalize_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .trim_start_matches('/')
        .to_string()
}

/// Segment-aware glob matcher supporting `*`, `?`, and `**` (zero or more segments).
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat_norm = normalize_path(pattern);
    let path_norm = normalize_path(path);
    let pat_segs: Vec<&str> = pat_norm.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path_norm.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat_segs, &path_segs)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match (pat.first(), path.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero segments or consumes one path segment.
            match_segments(&pat[1..], path)
                || (!path.is_empty() && match_segments(pat, &path[1..]))
        }
        (Some(p), Some(s)) => segment_match(p, s) && match_segments(&pat[1..], &path[1..]),
        _ => false,
    }
}

fn segment_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, ti));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn glob_matches_nested_and_direct_paths() {
        assert!(glob_match("docs/**/*.md", "docs/architecture.md"));
        assert!(glob_match("docs/**/*.md", "docs/plans/007.md"));
        assert!(!glob_match("docs/**/*.md", "README.md"));
        assert!(glob_match("**/templates/**", "plugins/a/templates/AGENTS.md"));
        assert!(glob_match("AGENTS.md", "./AGENTS.md"));
    }

    #[test]
    fn profile_precedence_prefers_off_over_strict_over_relaxed() {
        let cfg = Config::default();
        assert_eq!(cfg.profile_for("AGENTS.md"), Profile::Strict);
        assert_eq!(cfg.profile_for("docs/plans/001.md"), Profile::Strict);
        assert_eq!(cfg.profile_for("README.md"), Profile::Relaxed);
        assert_eq!(
            cfg.profile_for("docs/templates/AGENTS.md"),
            Profile::Off
        );
    }

    #[test]
    fn discover_returns_none_without_file_and_finds_parent_config() {
        let dir = tempdir().unwrap();
        let nested = dir.path().join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        assert!(Config::discover(&nested).unwrap().is_none());

        fs::write(
            dir.path().join(CONFIG_FILENAME),
            "default_profile = \"off\"\n[limits]\nmax_words_per_line = 18\n",
        )
        .unwrap();
        let (path, cfg) = Config::discover(&nested).unwrap().unwrap();
        assert_eq!(path, dir.path().join(CONFIG_FILENAME));
        assert_eq!(cfg.default_profile, Profile::Off);
        assert_eq!(cfg.limits.max_words_per_line, 18);
    }
}
