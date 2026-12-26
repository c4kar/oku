use std::env;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Config {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub omp_session_dir: PathBuf,
    pub omp_bin: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_path: Option<PathBuf>,
}

impl Config {
    pub fn resolve() -> Self {
        let data_dir = env::var_os("OKU_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| dirs::data_local_dir().map(|d| d.join("oku")))
            .unwrap_or_else(|| PathBuf::from(".oku"));
        let db_path = data_dir.join("oku.db");
        let omp_session_dir = data_dir.join("omp-sessions");
        let omp_bin = locate_omp();
        let trace_path = Self::resolve_trace_path(None);
        Self {
            data_dir,
            db_path,
            omp_session_dir,
            omp_bin,
            trace_path,
        }
    }

    pub fn with_trace_path(mut self, cli_trace: Option<PathBuf>) -> Self {
        self.trace_path = Self::resolve_trace_path(cli_trace);
        self
    }

    /// Per-session isolated directory for `omp` session logs and system prompt files.
    pub fn session_omp_dir(&self, session_id: &str) -> PathBuf {
        self.omp_session_dir.join(session_id)
    }

    /// Resolves optional JSONL trace output path from CLI flag or `OKU_TRACE`.
    pub fn resolve_trace_path(cli_trace: Option<PathBuf>) -> Option<PathBuf> {
        cli_trace.or_else(|| {
            env::var_os("OKU_TRACE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
    }
}

pub fn locate_omp() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("OMP_BIN").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        if is_executable(&path) {
            return Some(path);
        }
    }
    let path_var = env::var_os("PATH");
    let home = dirs::home_dir();
    locate_omp_in(path_var.as_deref(), home.as_deref())
}

pub fn locate_omp_in(path_var: Option<&std::ffi::OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let mut dirs_to_search: Vec<PathBuf> = path_var
        .map(|p| env::split_paths(p).filter(|d| !d.as_os_str().is_empty()).collect())
        .unwrap_or_default();

    if let Some(home) = home {
        #[cfg(windows)]
        {
            if let Some(local) = env::var_os("LOCALAPPDATA") {
                dirs_to_search.push(PathBuf::from(local).join("omp"));
            }
            dirs_to_search.push(home.join(".bun").join("bin"));
            if let Some(roaming) = env::var_os("APPDATA") {
                dirs_to_search.push(PathBuf::from(roaming).join("npm"));
            }
        }
        #[cfg(not(windows))]
        {
            dirs_to_search.push(home.join(".local").join("bin"));
            dirs_to_search.push(home.join(".bun").join("bin"));
            dirs_to_search.push(home.join(".nix-profile").join("bin"));
        }
    }

    for dir in dirs_to_search {
        for name in omp_exe_names() {
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn omp_exe_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["omp.exe", "omp.com", "omp.cmd", "omp.bat"]
    } else {
        &["omp"]
    }
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}
