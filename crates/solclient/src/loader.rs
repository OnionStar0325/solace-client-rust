//! Locating and loading `libsolclient` at runtime.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{check, Result, SolError};
use crate::ffi::{self, Api};

/// File names tried, per OS.
pub fn default_library_names() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["libsolclient.dll", "solclient.dll"]
    } else if cfg!(target_os = "macos") {
        &["libsolclient.dylib"]
    } else {
        &["libsolclient.so", "libsolclient.so.1"]
    }
}

/// Loaded and initialized solClient library. One instance per process.
pub struct SolClient {
    pub(crate) api: Api,
    path: String,
}

static INSTANCE: OnceLock<Arc<SolClient>> = OnceLock::new();
static INIT_LOCK: Mutex<()> = Mutex::new(());

impl SolClient {
    /// Load the library once per process.
    ///
    /// Search order: `explicit` path, `SOLCLIENT_LIB` env var, the executable
    /// directory, the working directory, then the OS loader search path.
    pub fn load(explicit: Option<&Path>) -> Result<Arc<SolClient>> {
        if let Some(lib) = INSTANCE.get() {
            return Ok(lib.clone());
        }
        let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lib) = INSTANCE.get() {
            return Ok(lib.clone());
        }

        let mut errors = Vec::new();
        for candidate in candidates(explicit) {
            match open(&candidate) {
                Ok(lib) => {
                    // SAFETY: symbol signatures follow solClient.h 7.x.
                    let api = unsafe { Api::load(lib) }
                        .map_err(|e| SolError::Library(format!("{}: {e}", candidate.display())))?;
                    // SAFETY: called once, before any other API call.
                    let rc = unsafe { (api.initialize)(ffi::LOG_WARNING, std::ptr::null_mut()) };
                    check(&api, "solClient_initialize", rc)?;
                    let path = candidate.display().to_string();
                    tracing::info!(library = %path, "solClient loaded");
                    if from_work_dir_search(explicit, &candidate) {
                        tracing::warn!(
                            library = %path,
                            "solClient library loaded from the working folder; make sure you trust this folder \
                             (set SolclientLibrary or SOLCLIENT_LIB to choose the library explicitly)"
                        );
                    }
                    let lib = Arc::new(SolClient { api, path });
                    let _ = INSTANCE.set(lib.clone());
                    return Ok(lib);
                }
                Err(e) => errors.push(format!("{}: {}", candidate.display(), describe(&candidate, &e))),
            }
        }
        Err(SolError::Library(format!(
            "cannot load {} (set SolclientLibrary in connectioninfo.json or SOLCLIENT_LIB). Tried: {}",
            default_library_names().join(" / "),
            errors.join("; ")
        )))
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

/// `true` when `loaded` was found by the working-folder search (not named by
/// `explicit` / `SOLCLIENT_LIB`, and the working folder is not the
/// executable folder).
fn from_work_dir_search(explicit: Option<&Path>, loaded: &Path) -> bool {
    let mut configured = Vec::new();
    if let Some(p) = explicit {
        push_configured(&mut configured, p);
    }
    if let Some(p) = std::env::var_os("SOLCLIENT_LIB") {
        push_configured(&mut configured, Path::new(&p));
    }
    if configured.iter().any(|c| c == loaded) {
        return false;
    }
    let (Ok(cwd), Some(exe)) = (
        std::env::current_dir(),
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
    ) else {
        return false;
    };
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    loaded.parent().is_some_and(|d| canon(d) == canon(&cwd)) && canon(&cwd) != canon(&exe)
}

/// A configured location may be the library file itself or the folder that
/// contains it (e.g. the C API's `lib/win-x64`).
fn push_configured(out: &mut Vec<PathBuf>, p: &Path) {
    if p.is_dir() {
        let found: Vec<PathBuf> = default_library_names().iter().map(|n| p.join(n)).filter(|f| f.is_file()).collect();
        if found.is_empty() {
            // Keep the folder so the error names it.
            out.push(p.to_path_buf());
        }
        out.extend(found);
    } else {
        out.push(p.to_path_buf());
    }
}

fn candidates(explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = explicit {
        push_configured(&mut out, p);
    }
    if let Some(p) = std::env::var_os("SOLCLIENT_LIB") {
        push_configured(&mut out, Path::new(&p));
    }
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        dirs.push(dir);
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    for dir in dirs {
        for name in default_library_names() {
            let p = dir.join(name);
            if p.is_file() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    // Bare names: let the OS loader search (PATH / LD_LIBRARY_PATH / DYLD_LIBRARY_PATH).
    out.extend(default_library_names().iter().map(PathBuf::from));
    out
}

/// Error text with the OS reason (libloading's Display hides it on Windows).
fn describe(path: &Path, e: &libloading::Error) -> String {
    if path.is_dir() {
        return format!("is a folder without {}", default_library_names().join(" / "));
    }
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push_str(&format!(" ({s})"));
        source = s.source();
    }
    text
}

fn open(path: &Path) -> std::result::Result<libloading::Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::{Library, LOAD_WITH_ALTERED_SEARCH_PATH};
        // With an absolute path, resolve dependent DLLs (libssl/libcrypto)
        // from the library's own folder.
        if path.is_absolute() {
            // SAFETY: loading a library runs its initializers; solClient's are benign.
            return unsafe { Library::load_with_flags(path, LOAD_WITH_ALTERED_SEARCH_PATH) }
                .map(Into::into);
        }
    }
    // SAFETY: see above.
    unsafe { libloading::Library::new(path) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_folder_resolves_to_the_library_inside() {
        let dir = std::env::temp_dir().join(format!("solclient-loader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = dir.join(default_library_names()[0]);
        std::fs::write(&lib, b"not a real library").unwrap();

        let mut out = Vec::new();
        push_configured(&mut out, &dir);
        assert_eq!(out, vec![lib.clone()], "folder -> library file inside it");

        let mut out = Vec::new();
        push_configured(&mut out, &lib);
        assert_eq!(out, vec![lib.clone()], "file path is used as is");

        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut out = Vec::new();
        push_configured(&mut out, &empty);
        assert_eq!(out, vec![empty.clone()], "folder without a library is kept for the error message");
        let err = open(&empty).unwrap_err();
        assert!(describe(&empty, &err).contains("is a folder without"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
