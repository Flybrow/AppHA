//! Updates from GitHub releases through `curl` (and `tar` on Linux), available on
//! Windows 10+ and Linux: no bundled TLS stack, no RAM used between checks.
//!
//! The new binary is staged next to the current one (same filesystem, so the
//! final rename is atomic), test-run with `--version`, then swapped in. The
//! previous binary is kept as `ha-kiosk.old` for a manual rollback.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::paths;
use crate::process::run_quiet as run;

/// `owner/repo`, from `repository` in Cargo.toml.
fn repo() -> &'static str {
    env!("CARGO_PKG_REPOSITORY").trim_start_matches("https://github.com/").trim_end_matches('/')
}

/// Leftovers (staging folders, lock) older than this belong to an interrupted update.
const STALE_AFTER: Duration = Duration::from_secs(3600);
const STAGING_PREFIX: &str = ".ha-kiosk-update-";
const LOCK_NAME: &str = ".ha-kiosk-update.lock";

pub struct Release {
    pub tag: String,
}

/// Latest published release, if newer than this binary.
pub fn check() -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo());
    let out = run(curl().arg(&url)).context("querying GitHub")?;
    let json: serde_json::Value = serde_json::from_slice(&out).context("unreadable GitHub response")?;
    let tag = json["tag_name"].as_str().context("release without a tag")?.to_string();
    let newer = parse_version(&tag) > parse_version(env!("CARGO_PKG_VERSION"));
    Ok(newer.then_some(Release { tag }))
}

/// Downloads the release and replaces the current executable. Only one install
/// at a time (supervisor, settings screen and `ha-kiosk update` share a lock).
pub fn install(release: &Release) -> Result<()> {
    let exe = paths::exe()?;
    let dir = exe.parent().context("executable directory")?.to_path_buf();
    let _lock = Lock::acquire(&dir)?;
    let staging = dir.join(format!("{STAGING_PREFIX}{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).with_context(|| format!("creating {} (permissions?)", staging.display()))?;
    let asset = asset_name();
    let url = format!("https://github.com/{}/releases/download/{}/{asset}", repo(), release.tag);
    let result = download(&url, &staging, &asset).and_then(|new| {
        verify(&new, &release.tag)?;
        replace(&exe, &new)
    });
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Windows: the asset is the executable itself. Linux: archive (binary + installer).
fn download(url: &str, staging: &Path, asset: &str) -> Result<PathBuf> {
    let download = staging.join(asset);
    run(curl().arg("-o").arg(&download).arg(url)).with_context(|| format!("downloading {url}"))?;
    if cfg!(windows) {
        return Ok(download);
    }
    run(Command::new("tar").arg("-xzf").arg(&download).arg("-C").arg(staging)).context("extracting the archive")?;
    let binary = staging.join("ha-kiosk").join("ha-kiosk");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).context("archive without the binary")?;
    }
    Ok(binary)
}

/// Runs the new binary once: a wrong architecture, a missing library or a
/// truncated download fails here instead of after the swap.
fn verify(new: &Path, tag: &str) -> Result<()> {
    let out = run(Command::new(new).arg("--version")).context("the downloaded version does not start")?;
    let printed = String::from_utf8_lossy(&out);
    let expected = tag.trim().trim_start_matches('v');
    if !printed.split_whitespace().any(|word| word == expected) {
        bail!("the downloaded binary reports {:?}, expected {expected}", printed.trim());
    }
    Ok(())
}

/// Swaps `new` in place of `exe`, keeping the previous binary as `.old`.
fn replace(exe: &Path, new: &Path) -> Result<()> {
    let old = old_path(exe);
    let _ = std::fs::remove_file(&old);
    if cfg!(windows) {
        // A running executable cannot be overwritten, but it can be renamed.
        std::fs::rename(exe, &old).context("moving the old executable aside")?;
        if let Err(e) = std::fs::rename(new, exe) {
            // Otherwise no executable would be left.
            let _ = std::fs::rename(&old, exe);
            return Err(e).context("installing the new executable");
        }
        return Ok(());
    }
    // Unix: keep a copy of the old binary, then replace atomically (no moment
    // without an executable at `exe`).
    if std::fs::hard_link(exe, &old).is_err() {
        let _ = std::fs::copy(exe, &old);
    }
    std::fs::rename(new, exe).context("installing the new executable")
}

/// True if this binary can replace itself: release build, directory writable
/// by the current user. Otherwise returns why not.
pub fn self_update_blocker() -> Option<String> {
    if cfg!(debug_assertions) {
        return Some("development build".into());
    }
    let Some(dir) = paths::exe_dir() else { return Some("executable path unknown".into()) };
    let probe = dir.join(format!(".ha-kiosk-write-test-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    (!ok).then(|| format!("{} is not writable", dir.display()))
}

/// Removes leftovers of interrupted updates (staging folders, stale lock).
/// The `.old` binary is kept: it is the rollback copy.
pub fn cleanup() {
    let Some(dir) = paths::exe_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.starts_with(STAGING_PREFIX) || name == LOCK_NAME) && is_stale(&entry.path()) {
            let path = entry.path();
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
}

fn is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age > STALE_AFTER)
}

/// Exclusive update lock: a file created atomically, removed on drop.
struct Lock(PathBuf);

impl Lock {
    fn acquire(dir: &Path) -> Result<Self> {
        let path = dir.join(LOCK_NAME);
        if is_stale(&path) {
            let _ = std::fs::remove_file(&path);
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => Ok(Self(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!("an update is already being installed"),
            Err(e) => Err(e).with_context(|| format!("creating {} (permissions?)", path.display())),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

fn asset_name() -> String {
    if cfg!(windows) {
        format!("ha-kiosk-windows-{}.exe", std::env::consts::ARCH)
    } else {
        format!("ha-kiosk-linux-{}.tar.gz", std::env::consts::ARCH)
    }
}

/// `v1.2.3` → (1, 2, 3); a suffix (`-rc.1`) is ignored, unreadable parts are 0.
fn parse_version(v: &str) -> (u32, u32, u32) {
    let core = v.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|p| {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().unwrap_or(0)
    });
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

fn curl() -> Command {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--max-time", "300"]);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), (1, 2, 3));
        assert_eq!(parse_version("0.10.0"), (0, 10, 0));
        assert!(parse_version("v0.10.0") > parse_version("0.9.9"));
        assert!(parse_version("v0.10.0") > parse_version("v0.9.10"));
        assert_eq!(parse_version("v2"), (2, 0, 0));
        assert_eq!(parse_version("1.2"), (1, 2, 0));
        assert_eq!(parse_version("garbage"), (0, 0, 0));
        assert_eq!(parse_version("v1.2.3-rc.1"), (1, 2, 3));
        assert_eq!(parse_version(" v1.2.3\n"), (1, 2, 3));
    }

    #[test]
    fn repo_comes_from_cargo() {
        assert_eq!(repo(), "Flybrow/AppHA");
    }

    #[test]
    fn asset_names() {
        let name = asset_name();
        assert!(name.contains(std::env::consts::ARCH));
        assert!(if cfg!(windows) { name.ends_with(".exe") } else { name.ends_with(".tar.gz") });
    }

    #[test]
    fn lock_is_exclusive_and_released() {
        let dir = std::env::temp_dir().join(format!("hk-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lock = Lock::acquire(&dir).unwrap();
        assert!(Lock::acquire(&dir).is_err());
        drop(lock);
        assert!(Lock::acquire(&dir).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replace_keeps_the_old_binary() {
        let dir = std::env::temp_dir().join(format!("hk-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        let new = dir.join("new.bin");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        replace(&exe, &new).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        assert!(!new.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
