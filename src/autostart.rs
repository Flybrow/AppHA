//! Starting with the machine (`autostart`).
//! Windows: the user's `Run` registry key (no administrator rights).
//! Linux: the `ha-kiosk` systemd service (enabling requires root).

use std::path::Path;

use anyhow::Result;

/// Systemd unit installed by `deploy/linux/install.sh`.
pub const UNIT: &str = "ha-kiosk.service";

/// Brings the system in line with `enabled`. `config` is the file the kiosk
/// must start with (Windows: written in the startup command).
pub fn apply(enabled: bool, config: &Path) -> Result<()> {
    imp::apply(enabled, config)
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::process::Command;

    use anyhow::{Context, Result};

    use crate::process::run_quiet;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "HA Kiosk";

    pub fn apply(enabled: bool, config: &Path) -> Result<()> {
        if enabled {
            let exe = crate::paths::exe()?;
            let config = std::path::absolute(config).unwrap_or_else(|_| config.to_path_buf());
            let command = format!("\"{}\" --config \"{}\" run", exe.display(), config.display());
            run_quiet(Command::new("reg").args(["add", KEY, "/v", NAME, "/t", "REG_SZ", "/d", &command, "/f"]))
                .context("registering at Windows startup")?;
        } else if is_registered() {
            run_quiet(Command::new("reg").args(["delete", KEY, "/v", NAME, "/f"])).context("removing from Windows startup")?;
        }
        Ok(())
    }

    fn is_registered() -> bool {
        run_quiet(Command::new("reg").args(["query", KEY, "/v", NAME])).is_ok()
    }
}

#[cfg(unix)]
mod imp {
    use std::path::Path;
    use std::process::{Command, Stdio};

    use anyhow::{Result, bail};

    use super::{UNIT, action_needed};

    pub fn apply(enabled: bool, _config: &Path) -> Result<()> {
        // `is-enabled` works without root. It exits non-zero for `disabled` and for
        // a missing unit: read its output whatever the exit status.
        let state = Command::new("systemctl")
            .args(["is-enabled", UNIT])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .unwrap_or_default();
        let Some(action) = action_needed(&state, enabled) else { return Ok(()) };
        let done = Command::new("systemctl").args([action, UNIT]).stdin(Stdio::null()).output().is_ok_and(|o| o.status.success());
        if !done {
            bail!(
                "{} sudo systemctl {action} {}",
                crate::tr!("administrator rights required:", "droits administrateur nécessaires :"),
                UNIT.trim_end_matches(".service")
            );
        }
        Ok(())
    }
}

/// `systemctl` action bringing a unit in `state` to `enabled`, if any is needed
/// and possible. No service installed (empty or `not-found`), or a state that
/// enable/disable does not manage: nothing to do.
#[cfg_attr(not(unix), allow(dead_code))]
fn action_needed(state: &str, enabled: bool) -> Option<&'static str> {
    match (state, enabled) {
        ("enabled" | "enabled-runtime" | "alias", true) | ("disabled", false) => None,
        ("disabled", true) => Some("enable"),
        ("enabled" | "enabled-runtime" | "alias", false) => Some("disable"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::action_needed;

    #[test]
    fn systemd_states() {
        assert_eq!(action_needed("", true), None);
        assert_eq!(action_needed("not-found", true), None);
        assert_eq!(action_needed("disabled", true), Some("enable"));
        assert_eq!(action_needed("disabled", false), None);
        assert_eq!(action_needed("enabled", true), None);
        assert_eq!(action_needed("enabled", false), Some("disable"));
        assert_eq!(action_needed("static", true), None);
        assert_eq!(action_needed("masked", true), None);
    }
}
