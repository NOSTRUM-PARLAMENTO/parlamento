pub mod catalog;
pub mod census;
pub mod evals_store;
pub mod gate;
pub mod project;
pub mod telemetry;

use std::path::PathBuf;

/// `<config>/parlamento/<leaf>` (`%APPDATA%` on Windows, `$XDG_CONFIG_HOME` or `~/.config`
/// elsewhere), or the path in `env_name`. Never inside a Git repository: what lives here describes
/// the user's machine and must not be committed.
pub(crate) fn user_config_dir(env_name: &str, leaf: &str) -> Result<PathBuf, String> {
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from)
    };
    let dir = if let Some(dir) = env(env_name) {
        dir
    } else if cfg!(windows) {
        env("APPDATA")
            .ok_or_else(|| format!("No se encontró %APPDATA% para {leaf}"))?
            .join("parlamento")
            .join(leaf)
    } else {
        env("XDG_CONFIG_HOME")
            .or_else(|| env("HOME").map(|home| home.join(".config")))
            .ok_or_else(|| format!("No se encontró $XDG_CONFIG_HOME ni $HOME para {leaf}"))?
            .join("parlamento")
            .join(leaf)
    };
    if dir.ancestors().any(|ancestor| ancestor.join(".git").exists()) {
        return Err(format!(
            "El directorio de {leaf} no puede estar dentro de un repositorio: {}",
            dir.display()
        ));
    }
    Ok(dir)
}
