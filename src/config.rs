use std::env;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Config {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub omp_session_dir: PathBuf,
    pub omp_bin: Option<PathBuf>,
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
        Self {
            data_dir,
            db_path,
            omp_session_dir,
            omp_bin,
        }
    }
}

pub fn locate_omp() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("OMP_BIN").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        if is_executable(&path) {
            return Some(path);
        }
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(omp_exe_name());
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn omp_exe_name() -> &'static str {
    if cfg!(windows) { "omp.exe" } else { "omp" }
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
