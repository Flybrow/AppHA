//! Supervision loop: waits for HA, starts the browser, restarts it when it
//! crashes, exceeds its RAM budget, gets too old, or when HA comes back after an outage.

use std::path::Path;
use std::process::Child;
use std::sync::mpsc::{self, Receiver};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::{Browser, Config};
use crate::memory::MemoryProbe;
use crate::{backend, display, exit, health, info, update, warn};

const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How often the browser's exit is checked.
const EXIT_POLL: Duration = Duration::from_millis(250);
/// Below this lifetime, a stop counts as a startup crash.
const STABLE_AFTER: Duration = Duration::from_secs(30);
/// Consecutive startup crashes before the loop is reported in the logs.
const CRASH_LOOP: u32 = 5;

/// Folder of the system files installed by `deploy/linux/install.sh`.
const DEPLOY_DIR: &str = "/usr/local/lib/ha-kiosk";
/// Version of those files expected by this binary (see `deploy/linux/DEPLOY_VERSION`).
const DEPLOY_VERSION: &str = include_str!("../deploy/linux/DEPLOY_VERSION");

/// Why a browser session stopped.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Exited(Option<i32>),
    /// The user asked for the settings from the WebView.
    Settings,
    /// The WebView's web content process died: blank page otherwise.
    WebProcessGone,
    Scheduled,
    Memory(u64),
    Reconnected,
    /// A new version has just been installed.
    Updated,
}

impl Stop {
    /// Meaning of an exit code. The special codes only come from the built-in
    /// WebView: an external browser may use the same numbers for its own errors.
    fn from_exit(code: Option<i32>, webview: bool) -> Self {
        match code {
            Some(exit::OPEN_SETTINGS) if webview => Stop::Settings,
            Some(exit::WEB_PROCESS_GONE) if webview => Stop::WebProcessGone,
            other => Stop::Exited(other),
        }
    }
}

/// What to do after the settings screen.
enum Flow {
    Resume,
    Exit(Result<()>),
}

/// First update check after startup (lets the network come up, and avoids a
/// GitHub query at every restart of a crash loop).
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(120);
/// Interval between two update checks.
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Next attempt when GitHub could not be reached.
const RETRY_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Checked {
    Installed,
    UpToDate,
    CheckFailed,
    InstallFailed,
}

impl Checked {
    /// Delay before the next check.
    fn next_check(self) -> Duration {
        match self {
            Checked::CheckFailed => RETRY_AFTER,
            // A release that fails to install is not downloaded again every 15 min.
            Checked::Installed | Checked::UpToDate | Checked::InstallFailed => UPDATE_EVERY,
        }
    }
}

/// Checks and installs updates in the background, never blocking supervision.
/// Only when the executable is writable by the current user (Linux install:
/// /opt/ha-kiosk belongs to the kiosk user).
struct Updater {
    next: Instant,
    pending: Option<Receiver<Checked>>,
}

impl Updater {
    fn new(enabled: bool) -> Option<Self> {
        if !enabled {
            return None;
        }
        if let Some(why) = update::self_update_blocker() {
            info!("automatic updates disabled: {why}");
            return None;
        }
        Some(Self { next: Instant::now() + FIRST_CHECK_AFTER, pending: None })
    }

    /// True once a new version is installed and ready to be restarted.
    fn poll(&mut self) -> bool {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(checked) => {
                    self.pending = None;
                    self.next = Instant::now() + checked.next_check();
                    return checked == Checked::Installed;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
            }
        }
        if Instant::now() >= self.next {
            self.next = Instant::now() + UPDATE_EVERY;
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let checked = match update::check() {
                    Ok(Some(release)) => {
                        info!("new version {}, installing", release.tag);
                        match update::install(&release) {
                            Ok(()) => Checked::Installed,
                            Err(e) => {
                                warn!("update: {e:#}");
                                Checked::InstallFailed
                            }
                        }
                    }
                    Ok(None) => Checked::UpToDate,
                    Err(e) => {
                        warn!("update check: {e:#}");
                        Checked::CheckFailed
                    }
                };
                let _ = tx.send(checked);
            });
            self.pending = Some(rx);
        }
        false
    }
}

pub fn run(mut cfg: Config, config_path: &Path) -> Result<()> {
    let mut backoff = MIN_BACKOFF;
    let mut crashes = 0u32;
    let mut probe = MemoryProbe::new();
    let mut updater = Updater::new(cfg.auto_update);
    display::apply_rotation(&cfg);
    // Windows: re-sync the startup registration (current exe and config paths).
    if cfg!(windows)
        && let Err(e) = crate::autostart::apply(cfg.autostart, config_path)
    {
        warn!("{e:#}");
    }
    warn_outdated_deploy();
    info!("dashboard: {} (browser: {:?})", cfg.dashboard_url(), cfg.resolved_browser());

    loop {
        // The file may have changed (settings screen, hand edit): the browser
        // reads it too, so both must agree. An invalid file opens the settings
        // instead of a black screen.
        match Config::load(config_path) {
            Ok(new) => adopt(&mut cfg, new, &mut updater),
            Err(e) => {
                warn!("{e:#}");
                info!("invalid configuration, opening the settings");
                match settings(config_path, false) {
                    Flow::Resume => {
                        // Closed without a valid config (window closed, no display): slow down.
                        if Config::load(config_path).is_err() {
                            backoff = wait_backoff(backoff);
                        }
                        continue;
                    }
                    Flow::Exit(result) => return result,
                }
            }
        }
        // The WebView shows its own waiting page (with access to the settings).
        if cfg.resolved_browser() != Browser::Webview {
            wait_until_reachable(&cfg);
        }
        let started = Instant::now();
        let mut child = match backend::spawn(&cfg, config_path) {
            Ok(c) => {
                info!("browser started (pid {})", c.id());
                c
            }
            Err(e) => {
                warn!("{e:#}");
                backoff = wait_backoff(backoff);
                continue;
            }
        };

        let reason = watch(&cfg, &mut child, &mut probe, started, &mut updater);
        backend::stop(&mut child);
        match reason {
            Stop::Exited(code) => {
                // Under cage, stopping the compositor kills the browser: stop too,
                // otherwise cage (which waits for its child) never ends.
                if !display::compositor_alive() {
                    info!("compositor stopped, exiting");
                    return Ok(());
                }
                info!("browser stopped (exit code {code:?})");
            }
            Stop::Settings => {
                info!("opening the settings");
                match settings(config_path, true) {
                    Flow::Resume => {
                        backoff = MIN_BACKOFF;
                        crashes = 0;
                        continue;
                    }
                    Flow::Exit(result) => return result,
                }
            }
            Stop::WebProcessGone => warn!("the page's process died (out of memory?), restarting"),
            Stop::Scheduled => info!("scheduled preventive restart"),
            Stop::Memory(mb) => warn!("browser RAM too high ({mb} MB), restarting"),
            Stop::Reconnected => info!("Home Assistant reachable again, reloading"),
            Stop::Updated => return restart_self(),
        }

        let lived = started.elapsed();
        crashes = if lived < STABLE_AFTER { crashes + 1 } else { 0 };
        if crashes == CRASH_LOOP {
            warn!("the browser keeps stopping at startup ({crashes} times in a row), see the messages above");
        }
        let (wait, next) = backoff_after(backoff, lived);
        sleep(wait);
        backoff = next;
    }
}

/// Applies a configuration read again from disk.
fn adopt(cfg: &mut Config, new: Config, updater: &mut Option<Updater>) {
    if new == *cfg {
        return;
    }
    info!("configuration reloaded");
    if new.window.rotation != cfg.window.rotation {
        if touch_rotation_installed() {
            // The touchscreen is rotated before cage starts: have systemd
            // restart the service (Restart=on-failure).
            info!("rotation changed, restarting the service for the touchscreen");
            std::process::exit(exit::RESTART_SERVICE);
        }
        display::apply_rotation(&new);
    }
    if new.auto_update != cfg.auto_update {
        *updater = Updater::new(new.auto_update);
    }
    crate::i18n::set(new.language);
    *cfg = new;
}

/// Opens the settings screen; a failure there must not stop the kiosk.
fn settings(config_path: &Path, can_cancel: bool) -> Flow {
    let outcome = backend::open_settings(config_path, can_cancel).unwrap_or_else(|e| {
        warn!("settings: {e:#}");
        backend::SettingsOutcome::Cancelled
    });
    match outcome {
        backend::SettingsOutcome::Updated => Flow::Exit(restart_self()),
        backend::SettingsOutcome::Quit => {
            info!("exit requested from the settings");
            Flow::Exit(Ok(()))
        }
        // A saved configuration is read again at the top of the loop.
        backend::SettingsOutcome::Saved | backend::SettingsOutcome::Cancelled => Flow::Resume,
    }
}

fn watch(cfg: &Config, child: &mut Child, probe: &mut MemoryProbe, started: Instant, updater: &mut Option<Updater>) -> Stop {
    let s = &cfg.supervisor;
    let interval = Duration::from_secs(s.check_interval_secs.max(1));
    let max_age = (s.restart_every_hours > 0).then(|| Duration::from_secs(s.restart_every_hours.saturating_mul(3600)));
    let webview = cfg.resolved_browser() == Browser::Webview;
    let mut health = health::Probe::default();
    let mut link = Link::new(s.failures_before_down);

    loop {
        if let Some(stop) = wait_exit(child, interval, webview) {
            return stop;
        }
        if updater.as_mut().is_some_and(Updater::poll) {
            return Stop::Updated;
        }
        if max_age.is_some_and(|age| started.elapsed() >= age) {
            return Stop::Scheduled;
        }
        if s.max_memory_mb > 0 {
            let mb = probe.tree_mb(child.id());
            if mb > s.max_memory_mb {
                return Stop::Memory(mb);
            }
        }
        match health.poll(&cfg.url).and_then(|reachable| link.observe(reachable)) {
            Some(LinkEvent::Down) => warn!("Home Assistant unreachable"),
            Some(LinkEvent::Back) if s.reload_on_reconnect => return Stop::Reconnected,
            Some(LinkEvent::Back) => info!("Home Assistant reachable again"),
            None => {}
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LinkEvent {
    /// `failures_before_down` failures in a row.
    Down,
    /// Reachable again after being down. Only once HA was seen up during this
    /// session: when HA is down at startup, the WebView's waiting page already
    /// loads the dashboard when it comes up (no second, heavy load).
    Back,
}

/// Connection state with Home Assistant during one browser session.
struct Link {
    failures: u32,
    threshold: u32,
    seen_up: bool,
}

impl Link {
    fn new(threshold: u32) -> Self {
        Self { failures: 0, threshold: threshold.max(1), seen_up: false }
    }

    fn observe(&mut self, reachable: bool) -> Option<LinkEvent> {
        if reachable {
            let back = self.seen_up && self.failures >= self.threshold;
            self.failures = 0;
            self.seen_up = true;
            back.then_some(LinkEvent::Back)
        } else {
            self.failures = self.failures.saturating_add(1);
            (self.failures == self.threshold).then_some(LinkEvent::Down)
        }
    }
}

/// True when running as the systemd service that rotates the touchscreen at startup.
fn touch_rotation_installed() -> bool {
    cfg!(unix) && std::env::var_os("INVOCATION_ID").is_some() && Path::new(DEPLOY_DIR).join("touch-rotation.sh").exists()
}

/// Linux: the binary updates itself, but not the service and scripts installed
/// next to it; tell when they are older than what this version expects.
fn warn_outdated_deploy() {
    if !cfg!(target_os = "linux") || !Path::new(DEPLOY_DIR).is_dir() {
        return;
    }
    let installed = std::fs::read_to_string(Path::new(DEPLOY_DIR).join("deploy-version")).ok();
    if deploy_outdated(installed.as_deref(), DEPLOY_VERSION) {
        warn!("the installed service and scripts are older than this version: re-run the installer (get.sh), settings are kept");
    }
}

fn deploy_outdated(installed: Option<&str>, expected: &str) -> bool {
    let version = |s: &str| s.trim().parse::<u32>().unwrap_or(0);
    installed.map_or(0, version) < version(expected)
}

/// Restarts the new executable with the same arguments, then exits.
/// On Unix, replaces the process in place (same PID): its parent (the shell that
/// session.sh runs in cage) sees no exit, so cage keeps the screen.
fn restart_self() -> Result<()> {
    info!("restarting on the new version");
    let mut cmd = std::process::Command::new(crate::paths::exe()?);
    cmd.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(anyhow::Error::from(cmd.exec()).context("restarting on the new version"))
    }
    #[cfg(not(unix))]
    {
        cmd.spawn()?;
        Ok(())
    }
}

/// Watches for the process exit during `duration` (fast reaction, e.g. opening the settings).
fn wait_exit(child: &mut Child, duration: Duration, webview: bool) -> Option<Stop> {
    let deadline = Instant::now() + duration;
    loop {
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => return Some(Stop::from_exit(status.code(), webview)),
            Err(e) => {
                warn!("browser state unknown: {e}");
                return Some(Stop::Exited(None));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        sleep(EXIT_POLL.min(deadline - now));
    }
}

fn wait_until_reachable(cfg: &Config) {
    let mut warned = false;
    while !health::is_reachable(&cfg.url) {
        if !warned {
            warn!("waiting for Home Assistant ({})...", cfg.url);
            warned = true;
        }
        sleep(MIN_BACKOFF);
    }
}

/// Waits, then returns the next delay (doubled, capped).
fn wait_backoff(current: Duration) -> Duration {
    sleep(current);
    (current * 2).min(MAX_BACKOFF)
}

/// After a browser stop: how long to wait now, and the next delay. A browser
/// that ran long enough restarts at once; startup crashes slow down.
fn backoff_after(current: Duration, lived: Duration) -> (Duration, Duration) {
    if lived < STABLE_AFTER { (current, (current * 2).min(MAX_BACKOFF)) } else { (Duration::ZERO, MIN_BACKOFF) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_map_to_stops() {
        assert_eq!(Stop::from_exit(Some(exit::OPEN_SETTINGS), true), Stop::Settings);
        assert_eq!(Stop::from_exit(Some(exit::WEB_PROCESS_GONE), true), Stop::WebProcessGone);
        assert_eq!(Stop::from_exit(Some(exit::OPEN_SETTINGS), false), Stop::Exited(Some(4)), "external browser");
        assert_eq!(Stop::from_exit(Some(0), true), Stop::Exited(Some(0)));
        assert_eq!(Stop::from_exit(None, true), Stop::Exited(None));
    }

    #[test]
    fn backoff_doubles_on_crashes_and_resets_when_stable() {
        let short = Duration::from_secs(1);
        assert_eq!(backoff_after(MIN_BACKOFF, short), (MIN_BACKOFF, MIN_BACKOFF * 2));
        assert_eq!(backoff_after(Duration::from_secs(40), short), (Duration::from_secs(40), MAX_BACKOFF));
        assert_eq!(backoff_after(MAX_BACKOFF, short).1, MAX_BACKOFF);
        assert_eq!(backoff_after(MAX_BACKOFF, STABLE_AFTER), (Duration::ZERO, MIN_BACKOFF));
    }

    #[test]
    fn link_reports_down_once_and_back_only_after_being_up() {
        let mut link = Link::new(2);
        // Down at startup, then up: no reload (the waiting page handles it).
        assert_eq!(link.observe(false), None);
        assert_eq!(link.observe(false), Some(LinkEvent::Down));
        assert_eq!(link.observe(false), None, "warned once");
        assert_eq!(link.observe(true), None);
        // Outage during the session: reload when back.
        assert_eq!(link.observe(false), None);
        assert_eq!(link.observe(false), Some(LinkEvent::Down));
        assert_eq!(link.observe(true), Some(LinkEvent::Back));
        // A single failure is not an outage.
        assert_eq!(link.observe(false), None);
        assert_eq!(link.observe(true), None);
    }

    #[test]
    fn zero_threshold_never_reloads_in_a_loop() {
        let mut link = Link::new(0);
        assert_eq!(link.observe(true), None);
        assert_eq!(link.observe(true), None);
    }

    #[test]
    fn update_schedule() {
        assert_eq!(Checked::CheckFailed.next_check(), RETRY_AFTER);
        assert_eq!(Checked::InstallFailed.next_check(), UPDATE_EVERY);
        assert_eq!(Checked::UpToDate.next_check(), UPDATE_EVERY);
    }

    #[test]
    fn deploy_version() {
        assert!(DEPLOY_VERSION.trim().parse::<u32>().is_ok());
        assert!(deploy_outdated(None, "2"));
        assert!(deploy_outdated(Some("1\n"), "2"));
        assert!(!deploy_outdated(Some("2\n"), "2\n"));
        assert!(!deploy_outdated(Some("3"), "2"));
    }
}
