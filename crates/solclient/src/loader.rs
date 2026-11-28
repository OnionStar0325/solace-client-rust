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
                    let lib = Arc::new(SolClient { api, path });
                    let _ = INSTANCE.set(lib.clone());
                    return Ok(lib);
                }
                Err(e) => errors.push(format!("{}: {e}", candidate.display())),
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

fn candidates(explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = explicit {
        out.push(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os("SOLCLIENT_LIB") {
        out.push(PathBuf::from(p));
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
