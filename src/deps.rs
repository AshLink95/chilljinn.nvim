use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Source directories of the project's dependencies/libraries, so their APIs
/// can be indexed alongside project code. Best-effort; empty if the toolchain
/// isn't available.
pub fn source_dirs(lang: &str, project_dir: &Path) -> Vec<PathBuf> {
    match lang {
        "rust" => rust_dirs(project_dir),
        "python" => python_dirs(),
        _ => vec![],
    }
}

/// Each dependency's `src/` dir, from `cargo metadata`'s `src_path` fields.
fn rust_dirs(project_dir: &Path) -> Vec<PathBuf> {
    let Ok(out) = Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .current_dir(project_dir)
        .output()
    else { return vec![] };
    if !out.status.success() {
        return vec![];
    }
    let json = String::from_utf8_lossy(&out.stdout);
    let mut dirs = HashSet::new();
    // Cheap scan: pull every "src_path":"…" and take its parent dir.
    for part in json.split("\"src_path\":\"").skip(1) {
        if let Some(end) = part.find('"')
            && let Some(parent) = Path::new(&part[..end]).parent()
        {
            dirs.insert(parent.to_path_buf());
        }
    }
    dirs.into_iter().collect()
}

/// site-packages dirs from the interpreter.
fn python_dirs() -> Vec<PathBuf> {
    let Ok(out) = Command::new("python3")
        .args(["-c", "import site; print('\\n'.join(site.getsitepackages()))"])
        .output()
    else { return vec![] };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| PathBuf::from(l.trim()))
        .filter(|p| p.is_dir())
        .collect()
}
