//! Lookup of configuration files.
//!
//! Search order for a file name (first hit wins):
//! 1. current working directory
//! 2. directory of the running executable
//! 3. per-user config directory (`<config_dir>/solace-client/`)

use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "solace-client";
pub const CONNECTION_FILE: &str = "connectioninfo.json";
pub const ALIAS_FILE: &str = "aliases.yaml";

/// Candidate directories in search order.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    if let Some(exe_dir) = exe_dir() {
        if !dirs.contains(&exe_dir) {
            dirs.push(exe_dir);
        }
    }
    if let Some(cfg) = user_config_dir() {
        dirs.push(cfg);
    }
    dirs
}

pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

pub fn user_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(APP_DIR_NAME))
}

/// Default directory for log files.
pub fn log_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join(APP_DIR_NAME).join("logs"))
        .unwrap_or_else(|| PathBuf::from("logs"))
}

/// Default directory for browse spool files.
pub fn spool_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|d| d.join(APP_DIR_NAME).join("spool"))
        .unwrap_or_else(|| PathBuf::from("spool"))
}

/// Resolve `explicit` if given, otherwise search `file_name` in [`search_dirs`].
pub fn resolve(explicit: Option<&Path>, file_name: &str) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    search_dirs()
        .into_iter()
        .map(|d| d.join(file_name))
        .find(|p| p.is_file())
}

/// Owner-only access (0700) for a folder the program creates for itself
/// (logs, spool). No-op on Windows, where the per-user data folders are
/// already private.
pub fn restrict_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// `true` when `path` lies directly in the working folder and that folder is
/// neither the executable folder nor the user config folder. Files there come
/// from wherever the program was started (e.g. a downloads folder), so
/// callers warn about them: a planted `connectioninfo.json` or library runs
/// with the user's rights.
pub fn from_work_dir(path: &Path) -> bool {
    let Ok(cwd) = std::env::current_dir() else { return false };
    in_untrusted_dir(path, &cwd, exe_dir().as_deref(), user_config_dir().as_deref())
}

fn in_untrusted_dir(path: &Path, cwd: &Path, exe_dir: Option<&Path>, cfg_dir: Option<&Path>) -> bool {
    let same = |a: &Path, b: &Path| {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        canon(a) == canon(b)
    };
    let Some(parent) = path.parent() else { return false };
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    let parent = if parent.is_relative() { cwd.join(parent) } else { parent.to_path_buf() };
    same(&parent, cwd) && !exe_dir.is_some_and(|d| same(d, cwd)) && !cfg_dir.is_some_and(|d| same(d, cwd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_dir_files_are_flagged_unless_the_folder_is_trusted() {
        let cwd = std::env::temp_dir().join(format!("paths-wd-{}", std::process::id()));
        let other = cwd.join("sub");
        std::fs::create_dir_all(&other).unwrap();
        let f = cwd.join(CONNECTION_FILE);
        assert!(in_untrusted_dir(&f, &cwd, Some(&other), None), "started from another folder");
        assert!(!in_untrusted_dir(&f, &cwd, Some(&cwd), None), "working folder = exe folder");
        assert!(!in_untrusted_dir(&f, &cwd, Some(&other), Some(&cwd)), "working folder = config folder");
        assert!(!in_untrusted_dir(&other.join(CONNECTION_FILE), &cwd, Some(&other), None), "file elsewhere");
        assert!(in_untrusted_dir(Path::new(CONNECTION_FILE), &cwd, Some(&other), None), "relative name");
        let _ = std::fs::remove_dir_all(cwd);
    }
}
