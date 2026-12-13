//! Starts the chosen browser, always as a child process, so the supervisor
//! handles every backend the same way.

mod external;
pub mod webview;

use std::path::Path;
use std::process::{Child, Command};
#[cfg(unix)]
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::config::{Browser, Config};
use crate::exit;

/// Internal subcommand running the built-in WebView.
pub const WEBVIEW_SUBCOMMAND: &str = "webview";
/// Subcommand opening the settings screen.
pub const SETTINGS_SUBCOMMAND: &str = "settings";

/// Time given to a browser to exit cleanly (flush its storage) before it is killed.
#[cfg(unix)]
const GRACE: Duration = Duration::from_secs(3);

pub fn spawn(cfg: &Config, config_path: &Path) -> Result<Child> {
    external::forget_token_if_unused(cfg);
    let mut cmd = match cfg.resolved_browser() {
        Browser::External => external::command(cfg)?,
        _ => self_command(config_path, WEBVIEW_SUBCOMMAND)?,
    };
    child_setup(&mut cmd, true);
    let child = cmd.spawn().with_context(|| format!("starting {:?}", cmd.get_program()))?;
    prefer_for_oom_kill(child.id());
    Ok(child)
}

/// Stops a browser and everything it started: SIGTERM to its process group,
/// SIGKILL after a grace period (Unix); immediate kill elsewhere.
pub fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        if matches!(child.try_wait(), Ok(None)) {
            signal_group(child.id(), SIGTERM);
            let deadline = Instant::now() + GRACE;
            while Instant::now() < deadline {
                if !matches!(child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // Also reaches descendants left behind by a wrapper (`sh -c`).
        signal_group(child.id(), SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = 9;

/// Sends `signal` to the process group led by `pid` (see `child_setup`).
#[cfg(unix)]
fn signal_group(pid: u32, signal: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Ok(pid) = i32::try_from(pid)
        && pid > 0
    {
        unsafe { kill(-pid, signal) };
    }
}

/// Linux: under memory pressure, the kernel kills the browser (restarted by the
/// supervisor) before the supervisor, cage or sshd. Inherited by its descendants.
fn prefer_for_oom_kill(pid: u32) {
    if cfg!(target_os = "linux")
        && let Err(e) = std::fs::write(format!("/proc/{pid}/oom_score_adj"), "500")
    {
        crate::warn!("cannot adjust the OOM score of the browser: {e}");
    }
}

/// Linux: receive SIGTERM when the parent process dies. Under systemd with
/// `PAMName=`, processes leave the service cgroup: without this, stopping cage
/// would leave the supervisor and browser orphaned.
#[cfg(target_os = "linux")]
pub fn die_with_parent() {
    const PR_SET_PDEATHSIG: i32 = 1;
    const SIGTERM: u64 = 15;
    unsafe extern "C" {
        fn prctl(option: i32, arg2: u64, ...) -> i32;
    }
    unsafe { prctl(PR_SET_PDEATHSIG, SIGTERM) };
}

#[cfg(not(target_os = "linux"))]
pub fn die_with_parent() {}

/// The started process stops with the supervisor; a browser also gets its own
/// process group, so `stop` reaches everything it starts. Outside the terminal's
/// foreground group, it must not use the service's tty (SIGTTIN/SIGTTOU would
/// suspend it): no stdin, stdout sent to the log like stderr.
fn child_setup(cmd: &mut Command, own_group: bool) {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        if own_group {
            cmd.process_group(0).stdin(Stdio::null());
            if let Ok(fd) = std::io::stderr().as_fd().try_clone_to_owned() {
                cmd.stdout(Stdio::from(fd));
            }
        }
        unsafe {
            cmd.pre_exec(|| {
                die_with_parent();
                Ok(())
            })
        };
    }
    #[cfg(not(unix))]
    let _ = (cmd, own_group);
}

/// Outcome of the settings screen.
#[derive(Debug, PartialEq, Eq)]
pub enum SettingsOutcome {
    Saved,
    Cancelled,
    Quit,
    /// A new version was installed from the settings.
    Updated,
}

impl SettingsOutcome {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(exit::SAVED) => Self::Saved,
            Some(exit::QUIT) => Self::Quit,
            Some(exit::UPDATED) => Self::Updated,
            _ => Self::Cancelled,
        }
    }
}

/// Opens the settings screen in a child process and waits for it to close.
pub fn open_settings(config_path: &Path, can_cancel: bool) -> Result<SettingsOutcome> {
    let mut cmd = self_command(config_path, SETTINGS_SUBCOMMAND)?;
    child_setup(&mut cmd, false);
    if !can_cancel {
        cmd.arg("--first-run");
    }
    let status = cmd.status().context("starting the settings screen")?;
    Ok(SettingsOutcome::from_code(status.code()))
}

/// Runs the current executable with the given subcommand.
fn self_command(config_path: &Path, subcommand: &str) -> Result<Command> {
    let mut cmd = Command::new(crate::paths::exe()?);
    cmd.arg("--config").arg(config_path).arg(subcommand);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_exit_codes() {
        assert_eq!(SettingsOutcome::from_code(Some(exit::SAVED)), SettingsOutcome::Saved);
        assert_eq!(SettingsOutcome::from_code(Some(exit::QUIT)), SettingsOutcome::Quit);
        assert_eq!(SettingsOutcome::from_code(Some(exit::UPDATED)), SettingsOutcome::Updated);
        assert_eq!(SettingsOutcome::from_code(Some(exit::CANCELLED)), SettingsOutcome::Cancelled);
        assert_eq!(SettingsOutcome::from_code(Some(exit::FAILURE)), SettingsOutcome::Cancelled);
        assert_eq!(SettingsOutcome::from_code(None), SettingsOutcome::Cancelled);
    }
}
