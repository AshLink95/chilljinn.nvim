use std::path::Path;
use std::process::Command;

/// (lang, version) for a project dir: marker file picks lang, compiler reports
/// version. None if unrecognized.
pub fn detect(project_dir: &Path) -> Option<(String, String)> {
    if project_dir.join("Cargo.toml").exists() {
        let v = probe_version("rustc", &["--version"]) // "rustc 1.92.0 (..)"
            .and_then(|s| s.split_whitespace().nth(1).map(str::to_string))
            .unwrap_or_else(|| "stable".into());
        return Some(("rust".into(), v));
    }
    if project_dir.join("pyproject.toml").exists()
        || project_dir.join("requirements.txt").exists()
    {
        // "Python 3.12.1" -> "3.12"
        let v = probe_version("python3", &["--version"])
            .and_then(|s| s.split_whitespace().nth(1).map(str::to_string))
            .map(|full| full.rsplit_once('.').map(|(maj_min, _)| maj_min.to_string()).unwrap_or(full))
            .unwrap_or_else(|| "3".into());
        return Some(("python".into(), v));
    }
    None
}

/// Minor version key: "1.92.0" -> "1.92".
pub fn minor(version: &str) -> String {
    let mut it = version.split('.');
    match (it.next(), it.next()) {
        (Some(a), Some(b)) => format!("{a}.{b}"),
        _ => version.to_string(),
    }
}

fn probe_version(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

