use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_INDEX_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempIndexFile(PathBuf);

impl TempIndexFile {
    fn new() -> Self {
        let seq = TEMP_INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "parlamento-index-{}-{seq}",
            std::process::id()
        ));
        Self(path)
    }
}

impl Drop for TempIndexFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn run_git(
    root: &Path,
    args: &[&str],
    input: Option<&str>,
    envs: &[(&str, &str)],
) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(root).args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }

    let mut child = command.spawn().map_err(|error| error.to_string())?;
    if let Some(payload) = input {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .map_err(|error| error.to_string())?;
        }
    }

    let output = child.wait_with_output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git {:?} falló con código {:?}", args, output.status.code())
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Huella completa (40 hex en repos SHA-1, 64 en SHA-256) por contenido del árbol de trabajo
/// sobre un `GIT_INDEX_FILE` temporal: independiente de `HEAD`, del stage y de `mtime`.
pub fn full_tree_fingerprint(root: &Path) -> Result<String, String> {
    let index_raw = run_git(root, &["rev-parse", "--git-path", "index"], None, &[])?;
    let index_trimmed = index_raw.trim();
    let real_index = if Path::new(index_trimmed).is_absolute() {
        PathBuf::from(index_trimmed)
    } else {
        root.join(index_trimmed)
    };

    let temp_index = TempIndexFile::new();
    if real_index.exists() {
        fs::copy(&real_index, &temp_index.0).map_err(|error| error.to_string())?;
    }

    let temp_index_str = temp_index.0.to_string_lossy().into_owned();
    let envs = [("GIT_INDEX_FILE", temp_index_str.as_str())];

    run_git(root, &["add", "-u"], None, &envs)?;

    let untracked_raw = run_git(
        root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        None,
        &[],
    )?;
    if !untracked_raw.is_empty() {
        run_git(
            root,
            &["update-index", "--add", "-z", "--stdin"],
            Some(&untracked_raw),
            &envs,
        )?;
    }

    let tree = run_git(root, &["write-tree"], None, &envs)?;
    let trimmed = tree.trim();
    if trimmed.is_empty() {
        return Err("git write-tree devolvió un hash vacío".to_string());
    }
    Ok(trimmed.to_string())
}

/// Blobs de un árbol (`git ls-tree -r`) como `(ruta, oid)`, en el orden de git.
pub fn tree_entries(root: &Path, tree: &str) -> Result<Vec<(String, String)>, String> {
    let raw = run_git(root, &["ls-tree", "-r", "-z", tree], None, &[])?;
    Ok(raw
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let oid = meta.split_whitespace().nth(2)?;
            Some((path.to_string(), oid.to_string()))
        })
        .collect())
}

/// Resuelve `<git-common-dir>` absoluto compartido por el repo y todos sus worktrees.
pub fn git_common_dir(root: &Path) -> Result<PathBuf, String> {
    let raw = run_git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        None,
        &[],
    )?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("git rev-parse --git-common-dir devolvió una ruta vacía".to_string());
    }
    Ok(PathBuf::from(trimmed))
}
