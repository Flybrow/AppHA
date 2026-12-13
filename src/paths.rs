//! Cross-platform system locations (no external dependency).

use std::env;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};

const APP: &str = "ha-kiosk";

/// Path of the running executable, read once at startup.
///
/// On Linux, once the file is replaced (update, reinstall), `/proc/self/exe`
/// becomes `… (deleted)`: caching the original path, and stripping that suffix
/// if it is already there, keeps restarts and child processes working.
pub fn exe() -> Result<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| env::current_exe().ok().map(|p| strip_deleted(&p)))
        .clone()
        .context("executable path")
}

fn strip_deleted(path: &Path) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(original) if cfg!(target_os = "linux") => PathBuf::from(original),
        _ => path.to_path_buf(),
    }
}

pub fn exe_dir() -> Option<PathBuf> {
    exe().ok()?.parent().map(PathBuf::from)
}

/// `%APPDATA%\ha-kiosk` on Windows, `$XDG_CONFIG_HOME/ha-kiosk` or `~/.config/ha-kiosk` elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    base_dir("APPDATA", "XDG_CONFIG_HOME", ".config")
}

/// `%LOCALAPPDATA%\ha-kiosk` on Windows, `$XDG_DATA_HOME/ha-kiosk` or `~/.local/share/ha-kiosk` elsewhere.
pub fn data_dir() -> Option<PathBuf> {
    base_dir("LOCALAPPDATA", "XDG_DATA_HOME", ".local/share")
}

fn base_dir(win_var: &str, xdg_var: &str, home_fallback: &str) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        env::var_os(win_var).map(PathBuf::from)
    } else {
        env::var_os(xdg_var)
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(home_fallback)))
    };
    base.map(|b| b.join(APP))
}

/// True if `program` is found in the PATH.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn in_path(program: &str) -> bool {
    let Some(path) = env::var_os("PATH") else { return false };
    let exts: &[&str] = if cfg!(windows) { &["", ".exe", ".cmd", ".bat"] } else { &[""] };
    env::split_paths(&path).any(|dir| exts.iter().any(|ext| dir.join(format!("{program}{ext}")).is_file()))
}

/// Creates (or truncates) `path` readable by its owner only on Unix, from the
/// first byte: a secret (token) is never exposed, even briefly.
pub fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_suffix_is_stripped_on_linux_only() {
        let stripped = strip_deleted(Path::new("/opt/ha-kiosk/ha-kiosk (deleted)"));
        if cfg!(target_os = "linux") {
            assert_eq!(stripped, PathBuf::from("/opt/ha-kiosk/ha-kiosk"));
        } else {
            assert_eq!(stripped, PathBuf::from("/opt/ha-kiosk/ha-kiosk (deleted)"));
        }
        assert_eq!(strip_deleted(Path::new("/opt/x")), PathBuf::from("/opt/x"));
    }

    #[test]
    fn private_file_is_written() {
        let path = env::temp_dir().join(format!("hk-private-{}", std::process::id()));
        write_private(&path, b"secret").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(path).unwrap();
    }
}
