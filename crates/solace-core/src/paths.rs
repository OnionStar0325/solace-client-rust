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
