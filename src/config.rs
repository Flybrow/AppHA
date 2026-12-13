//! Loading, validation and saving of `config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::i18n::Language;
use crate::{paths, tr};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Browser {
    /// `webview`: the only backend with both token login and on-screen settings.
    Auto,
    /// Built-in system WebView (WebView2 on Windows, WebKitGTK on Linux).
    Webview,
    /// External command from `command` (cog, chromium, firefox…).
    External,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WindowMode {
    /// Borderless, covering the whole screen.
    #[default]
    Fullscreen,
    /// Regular window with a title bar.
    Windowed,
    /// `width` × `height` window without title bar or border.
    Borderless,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct WindowConfig {
    pub mode: WindowMode,
    pub width: u32,
    pub height: u32,
    /// Hardware acceleration. Off, it saves ~70 MB (GPU process) on Windows.
    pub gpu: bool,
    /// Screen rotation in degrees (0, 90, 180, 270), applied under Wayland/cage.
    pub rotation: u16,
    /// Page animations and transitions. Off, the HA frontend stops repainting
    /// constantly: a big CPU saving on small machines (default: off on Linux).
    pub animations: bool,
    /// Hides the mouse cursor (touch screens).
    pub hide_cursor: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            mode: WindowMode::Fullscreen,
            width: 1280,
            height: 800,
            gpu: false,
            rotation: 0,
            animations: !cfg!(target_os = "linux"),
            hide_cursor: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct SupervisorConfig {
    /// Interval between checks (HA health, memory, process).
    pub check_interval_secs: u64,
    /// Preventive browser restart (0 = disabled).
    pub restart_every_hours: u64,
    /// RAM limit for the browser process tree (0 = disabled).
    pub max_memory_mb: u64,
    /// Reloads the browser when HA becomes reachable again after an outage.
    pub reload_on_reconnect: bool,
    /// Consecutive failures before HA is considered down.
    pub failures_before_down: u32,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            check_interval_secs: 10,
            restart_every_hours: 24,
            max_memory_mb: 0,
            reload_on_reconnect: true,
            failures_before_down: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Config {
    pub url: Url,
    #[serde(default)]
    pub dashboard: String,
    #[serde(default)]
    pub token: String,
    /// Interface language.
    #[serde(default)]
    pub language: Language,
    #[serde(default = "default_browser")]
    pub browser: Browser,
    #[serde(default = "default_command")]
    pub command: Vec<String>,
    #[serde(default)]
    pub insecure_tls: bool,
    /// Automatic updates from GitHub releases, done by the supervisor.
    #[serde(default = "default_true")]
    pub auto_update: bool,
    /// Starts with the machine.
    #[serde(default = "default_true")]
    pub autostart: bool,
    #[serde(default)]
    pub window: WindowConfig,
    #[serde(default)]
    pub supervisor: SupervisorConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            url: Url::parse("http://homeassistant.local:8123").expect("valid default URL"),
            dashboard: String::new(),
            token: String::new(),
            language: Language::Auto,
            browser: default_browser(),
            command: default_command(),
            insecure_tls: false,
            auto_update: true,
            autostart: true,
            window: WindowConfig::default(),
            supervisor: SupervisorConfig::default(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_browser() -> Browser {
    Browser::Auto
}

fn default_command() -> Vec<String> {
    vec!["cog".into(), "{url}".into()]
}

impl Config {
    /// Reads the file. Numeric settings out of range are brought back in range
    /// with a warning rather than refused: a kiosk must keep starting after an
    /// update that tightens the limits.
    pub fn load(path: &Path) -> Result<Self> {
        let mut json = read_file(path)?;
        normalize(&mut json);
        for key in unknown_keys(&json) {
            crate::warn!("{}: unknown setting `{key}` ignored", path.display());
        }
        let mut cfg: Config = serde_json::from_value(json).with_context(|| format!("parsing {}", path.display()))?;
        cfg.check_bounds(true)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Config sent by the settings screen or the CLI (JSON), validated strictly.
    pub fn from_json(mut json: serde_json::Value) -> Result<Self> {
        normalize(&mut json);
        let mut cfg: Config = serde_json::from_value(json).context(tr!("invalid settings", "paramètres invalides"))?;
        cfg.check_bounds(false)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates, saves, then applies what affects the system (autostart).
    /// Single entry point for every change. A file that could not be loaded is
    /// kept as `config.toml.bak` before being replaced. Returns a warning when the
    /// file is saved but the system change failed.
    pub fn commit(json: serde_json::Value, path: &Path) -> Result<Option<String>> {
        let cfg = Config::from_json(json)?;
        if path.is_file() && Config::load(path).is_err() {
            let backup = path.with_extension("toml.bak");
            match std::fs::copy(path, &backup) {
                Ok(_) => crate::info!("previous (invalid) config kept as {}", backup.display()),
                Err(e) => crate::warn!("cannot back up {}: {e}", path.display()),
            }
        }
        cfg.save(path)?;
        // Tests must not touch the real system startup entries.
        let applied = if cfg!(test) { Ok(()) } else { crate::autostart::apply(cfg.autostart, path) };
        let warning = applied.err().map(|e| {
            format!(
                "{} {e:#}",
                tr!("Settings saved, but autostart not applied:", "Configuration enregistrée, mais démarrage automatique non appliqué :")
            )
        });
        Ok(warning)
    }

    /// Atomic write (temporary file, then rename): a power cut never leaves a
    /// truncated file. The temporary file is private from its creation; on Unix,
    /// owner and permissions of the existing file are then copied (the token
    /// stays protected). Falls back to a direct write when only the file, not its
    /// directory, is writable.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let raw = toml::to_string_pretty(self).context("serializing the config")?;
        let tmp = path.with_extension("toml.tmp");
        match paths::write_private(&tmp, raw.as_bytes()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && path.is_file() => {
                return std::fs::write(path, raw).with_context(|| format!("writing {}", path.display()));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e).with_context(|| format!("writing {}", tmp.display()));
            }
        }
        #[cfg(unix)]
        let prepared = copy_ownership(path, &tmp);
        #[cfg(not(unix))]
        let prepared: Result<()> = Ok(());
        let result = prepared.and_then(|()| std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display())));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Config to edit (wizard, `config`, settings screen): defaults completed by
    /// the file, plus the reason the file is unusable, if it is. An invalid file
    /// is kept as far as possible instead of being silently replaced.
    pub fn editable(path: &Path) -> (serde_json::Value, Option<String>) {
        let mut json = serde_json::to_value(Config::default()).unwrap_or_default();
        if !path.is_file() {
            return (json, None);
        }
        let problem = match read_file(path) {
            Ok(values) => {
                merge(&mut json, values);
                normalize(&mut json);
                Config::from_json(json.clone()).err().map(|e| format!("{e:#}"))
            }
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(p) = &problem {
            crate::warn!("current config is invalid: {p}");
        }
        (json, problem)
    }

    /// `editable` without the problem (already logged).
    pub fn editable_json(path: &Path) -> serde_json::Value {
        Config::editable(path).0
    }

    fn validate(&self) -> Result<()> {
        if !matches!(self.url.scheme(), "http" | "https") {
            bail!(tr!("`url` must start with http:// or https://", "`url` doit commencer par http:// ou https://"));
        }
        if ![0, 90, 180, 270].contains(&self.window.rotation) {
            bail!(tr!("`rotation` must be 0, 90, 180 or 270", "`rotation` doit valoir 0, 90, 180 ou 270"));
        }
        if self.browser == Browser::External && self.command.is_empty() {
            bail!(tr!("`command` is empty while browser = \"external\"", "`command` est vide alors que browser = \"external\""));
        }
        Ok(())
    }

    /// Numeric limits: an out-of-range value is an error, or with `fix` is
    /// brought back in range with a warning.
    fn check_bounds(&mut self, fix: bool) -> Result<()> {
        let s = &mut self.supervisor;
        bound("check_interval_secs", &mut s.check_interval_secs, 1, 3600, false, fix)?;
        bound("failures_before_down", &mut s.failures_before_down, 1, 100, false, fix)?;
        bound("restart_every_hours", &mut s.restart_every_hours, 1, 8760, true, fix)?;
        bound("max_memory_mb", &mut s.max_memory_mb, 100, 1 << 20, true, fix)?;
        if self.window.mode != WindowMode::Fullscreen {
            bound("width", &mut self.window.width, 200, 16384, false, fix)?;
            bound("height", &mut self.window.height, 200, 16384, false, fix)?;
        }
        Ok(())
    }

    /// Full URL of the dashboard to display.
    pub fn dashboard_url(&self) -> Url {
        let path = self.dashboard.trim_matches('/');
        if path.is_empty() { self.url.clone() } else { self.url.join(path).unwrap_or_else(|_| self.url.clone()) }
    }

    /// Backend actually used once `auto` is resolved.
    pub fn resolved_browser(&self) -> Browser {
        match self.browser {
            Browser::Auto => Browser::Webview,
            other => other,
        }
    }
}

/// Keeps `value` within `min..=max` (or 0 when `zero_ok`).
fn bound<T>(name: &str, value: &mut T, min: u64, max: u64, zero_ok: bool, fix: bool) -> Result<()>
where
    T: Copy + Into<u64> + TryFrom<u64>,
{
    let v: u64 = (*value).into();
    if (zero_ok && v == 0) || (min..=max).contains(&v) {
        return Ok(());
    }
    let zero = if zero_ok { tr!(" (or 0)", " (ou 0)") } else { "" };
    let message = tr!(
        format!("`{name}` must be between {min} and {max}{zero}"),
        format!("`{name}` doit être compris entre {min} et {max}{zero}")
    );
    if !fix {
        bail!(message);
    }
    let fixed = v.clamp(min, max);
    crate::warn!("{message}: {v} replaced by {fixed}");
    if let Ok(fixed) = T::try_from(fixed) {
        *value = fixed;
    }
    Ok(())
}

/// The file as JSON (TOML syntax only, no validation).
fn read_file(path: &Path) -> Result<serde_json::Value> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

/// Converts legacy settings: `window.fullscreen = false` becomes `mode = "windowed"`
/// (unless another mode is set). Applied on every path (load, edit, save).
fn normalize(json: &mut serde_json::Value) {
    let Some(window) = json.get_mut("window").and_then(serde_json::Value::as_object_mut) else { return };
    if let Some(fullscreen) = window.remove("fullscreen")
        && fullscreen == serde_json::Value::Bool(false)
        && window.get("mode").is_none_or(|m| m == "fullscreen")
    {
        window.insert("mode".into(), "windowed".into());
    }
}

/// Settings in `json` that the program does not know (typos), as `a.b` paths.
fn unknown_keys(json: &serde_json::Value) -> Vec<String> {
    fn walk(value: &serde_json::Value, known: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
        let (Some(map), Some(known_map)) = (value.as_object(), known.as_object()) else { return };
        for (key, child) in map {
            let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
            match known_map.get(key) {
                Some(known_child) => walk(child, known_child, &path, out),
                None => out.push(path),
            }
        }
    }
    let known = serde_json::to_value(Config::default()).unwrap_or_default();
    let mut out = Vec::new();
    walk(json, &known, "", &mut out);
    out
}

/// Recursive merge: values from `patch` replace those in `base`.
fn merge(base: &mut serde_json::Value, patch: serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(base), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge(base.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (base, patch) => *base = patch,
    }
}

/// Copies owner and permissions of `original` (if it exists) onto `target`.
#[cfg(unix)]
fn copy_ownership(original: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Ok(meta) = std::fs::metadata(original) else {
        // New file: it holds the token, readable by its owner only.
        return Ok(std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600))?);
    };
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    // Fails without root when the owner differs: harmless, the owner is then the current user.
    let _ = std::os::unix::fs::chown(target, Some(meta.uid()), Some(meta.gid()));
    Ok(())
}

/// Linux installation directory of the configuration.
pub const SYSTEM_DIR: &str = "/etc/ha-kiosk";

/// Config file to use: explicit argument, else /etc/ha-kiosk (Linux
/// installation, also used by the service), else next to the executable
/// (portable use), else the user config directory. If none exists, returns where
/// to create it (user config directory).
pub fn locate(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p);
    }
    let system = cfg!(target_os = "linux").then(|| PathBuf::from(SYSTEM_DIR));
    let candidates: Vec<PathBuf> =
        [system, paths::exe_dir(), paths::config_dir()].into_iter().flatten().map(|d| d.join("config.toml")).collect();
    let existing: Vec<&PathBuf> = candidates.iter().filter(|p| p.is_file()).collect();
    if let [used, ignored @ ..] = existing.as_slice()
        && !ignored.is_empty()
    {
        let ignored: Vec<String> = ignored.iter().map(|p| p.display().to_string()).collect();
        crate::warn!("using {}; also found, ignored: {}", used.display(), ignored.join(", "));
    }
    existing.first().copied().or(candidates.last()).cloned().context("no config directory available — use --config")
}

/// Reads only the `language` setting, before the full config is loaded
/// (help, wizard), so a broken config does not prevent picking the language.
pub fn peek_language(path: &Path) -> Language {
    #[derive(Deserialize)]
    struct Peek {
        #[serde(default)]
        language: Language,
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| toml::from_str::<Peek>(&raw).ok())
        .map_or(Language::Auto, |p| p.language)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_keeps_defaults_and_overrides() {
        let mut base = json!({"a": 1, "w": {"x": 1, "y": 2}});
        merge(&mut base, json!({"w": {"y": 3}, "b": true}));
        assert_eq!(base, json!({"a": 1, "w": {"x": 1, "y": 3}, "b": true}));
    }

    #[test]
    fn default_round_trips_through_json() {
        let json = serde_json::to_value(Config::default()).unwrap();
        assert!(Config::from_json(json).is_ok());
    }

    #[test]
    fn validation() {
        let mut json = serde_json::to_value(Config::default()).unwrap();
        json["window"]["rotation"] = json!(45);
        assert!(Config::from_json(json.clone()).is_err());
        json["window"]["rotation"] = json!(180);
        json["url"] = json!("ftp://ha");
        assert!(Config::from_json(json.clone()).is_err());
        json["url"] = json!("https://ha:8123");
        json["browser"] = json!("external");
        json["command"] = json!([]);
        assert!(Config::from_json(json).is_err());
    }

    #[test]
    fn dashboard_url() {
        let mut cfg = Config { url: Url::parse("https://ha:8123/").unwrap(), ..Config::default() };
        assert_eq!(cfg.dashboard_url().as_str(), "https://ha:8123/");
        cfg.dashboard = "/lovelace-kiosk/0/".into();
        assert_eq!(cfg.dashboard_url().as_str(), "https://ha:8123/lovelace-kiosk/0");
    }

    fn temp_config(name: &str, contents: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hk-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn legacy_fullscreen_false_becomes_windowed() {
        let (dir, path) = temp_config("legacy", "url = \"http://ha\"\n[window]\nfullscreen = false\n");
        assert_eq!(Config::load(&path).unwrap().window.mode, WindowMode::Windowed);
        // Edit path (settings screen, CLI): shown and saved as windowed too.
        let (json, problem) = Config::editable(&path);
        assert!(problem.is_none());
        assert_eq!(json["window"]["mode"], "windowed");
        Config::commit(json, &path).unwrap();
        assert_eq!(Config::load(&path).unwrap().window.mode, WindowMode::Windowed);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_mode_wins_over_legacy_fullscreen() {
        let mut json = json!({"window": {"fullscreen": false, "mode": "borderless"}});
        normalize(&mut json);
        assert_eq!(json, json!({"window": {"mode": "borderless"}}));
    }

    #[test]
    fn bounds_are_strict_on_input_and_lenient_on_load() {
        let mut json = serde_json::to_value(Config::default()).unwrap();
        json["supervisor"]["failures_before_down"] = json!(0);
        assert!(Config::from_json(json.clone()).is_err());
        json["supervisor"]["failures_before_down"] = json!(3);
        json["supervisor"]["check_interval_secs"] = json!(u64::MAX);
        assert!(Config::from_json(json.clone()).is_err());
        json["supervisor"]["check_interval_secs"] = json!(10);
        json["supervisor"]["restart_every_hours"] = json!(u64::MAX / 3600 + 1);
        assert!(Config::from_json(json.clone()).is_err());
        json["supervisor"]["restart_every_hours"] = json!(0);
        json["supervisor"]["max_memory_mb"] = json!(5);
        assert!(Config::from_json(json.clone()).is_err());
        json["supervisor"]["max_memory_mb"] = json!(0);
        json["window"]["mode"] = json!("windowed");
        json["window"]["width"] = json!(0);
        assert!(Config::from_json(json.clone()).is_err());
        json["window"]["mode"] = json!("fullscreen");
        assert!(Config::from_json(json).is_ok(), "size ignored in full screen");

        let (dir, path) = temp_config("bounds", "url = \"http://ha\"\n[supervisor]\nfailures_before_down = 0\ncheck_interval_secs = 999999\n");
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.supervisor.failures_before_down, 1);
        assert_eq!(cfg.supervisor.check_interval_secs, 3600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_keys_are_reported() {
        let json = json!({"url": "http://ha", "max_memory": 350, "supervisor": {"max_memory_mb": 1, "typo": 2}, "window": {"gpu": true}});
        assert_eq!(unknown_keys(&json), ["max_memory", "supervisor.typo"]);
    }

    #[test]
    fn broken_file_is_reported_and_backed_up() {
        let (dir, path) = temp_config("broken", "url = \"http://ha\"\n[window\n");
        let (json, problem) = Config::editable(&path);
        assert!(problem.is_some());
        Config::commit(json, &path).unwrap();
        assert!(Config::load(&path).is_ok());
        assert!(std::fs::read_to_string(path.with_extension("toml.bak")).unwrap().contains("[window\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dashboard_url_variants() {
        let mut cfg = Config { url: Url::parse("https://ha/base/").unwrap(), ..Config::default() };
        cfg.dashboard = "lovelace".into();
        assert_eq!(cfg.dashboard_url().as_str(), "https://ha/base/lovelace");
        cfg.dashboard = "lovelace/0?kiosk".into();
        assert_eq!(cfg.dashboard_url().as_str(), "https://ha/base/lovelace/0?kiosk");
    }

    #[test]
    fn language_is_peeked_even_when_other_values_are_invalid() {
        let (dir, path) = temp_config("peek", "language = \"fr\"\nurl = 5\n");
        assert_eq!(peek_language(&path), Language::Fr);
        std::fs::write(&path, "language = \"fr\"\n[window\n").unwrap();
        assert_eq!(peek_language(&path), Language::Auto, "unparsable TOML: default");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_is_readable_back() {
        let dir = std::env::temp_dir().join(format!("hk-save-{}", std::process::id()));
        let path = dir.join("config.toml");
        let cfg = Config { token: "secret".into(), ..Config::default() };
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap().token, "secret");
        assert!(!path.with_extension("toml.tmp").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
