//! Automatic login to the HA frontend with a long-lived access token.
//!
//! The frontend reads its credentials from `localStorage["hassTokens"]`. The token
//! is stored there with a far expiry: no login screen, no refresh.

use std::path::Path;

use anyhow::{Context, Result};
use url::Url;

/// Script run before each page load (on the HA origin only).
pub fn init_script(ha_url: &Url, token: &str) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    let origin = ha_url.origin().ascii_serialization();
    let tokens = serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": 1800,
        "hassUrl": origin,
        "clientId": format!("{origin}/"),
        "expires": 9_999_999_999_999u64,
        "refresh_token": "",
    });
    let origin_js = serde_json::to_string(&origin).ok()?;
    let tokens_js = serde_json::to_string(&tokens.to_string()).ok()?;
    Some(format!(
        "if (location.origin === {origin_js}) {{ try {{ localStorage.setItem('hassTokens', {tokens_js}); }} catch (e) {{}} }}"
    ))
}

/// Chromium-family external browsers: the token is injected by an extension.
const CHROMIUM: &[&str] = &["chromium", "chromium-browser", "chrome", "google-chrome", "google-chrome-stable", "msedge", "brave", "brave-browser"];

/// True if the external browser `program` can receive the token.
pub fn external_supports_token(program: &str) -> bool {
    Path::new(program).file_stem().and_then(|s| s.to_str()).is_some_and(|s| CHROMIUM.contains(&s))
}

/// Folder of the generated Chromium extension.
fn extension_dir() -> Option<std::path::PathBuf> {
    crate::paths::data_dir().map(|d| d.join("chromium-auth"))
}

/// Writes a Chromium extension (script at the start of each page, filtered on the
/// HA origin) and returns the arguments that load it.
pub fn chromium_extension_args(ha_url: &Url, token: &str) -> Result<Vec<String>> {
    let Some(script) = init_script(ha_url, token) else { return Ok(Vec::new()) };
    let dir = extension_dir().context("data directory not found")?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let manifest = serde_json::json!({
        "manifest_version": 3,
        "name": "ha-kiosk auth",
        "version": "1.0",
        "content_scripts": [{ "matches": ["<all_urls>"], "js": ["auth.js"], "run_at": "document_start" }],
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string())?;
    // Holds the token: private from its creation.
    crate::paths::write_private(&dir.join("auth.js"), script.as_bytes()).context("writing the token extension")?;
    Ok(vec![
        format!("--load-extension={}", dir.display()),
        // Chrome 137+ ignores --load-extension without this.
        "--disable-features=DisableLoadExtensionCommandLineSwitch".into(),
    ])
}

/// Deletes the extension written for a previous token (token cleared, or a
/// browser that does not use it): the old token must not stay on disk.
pub fn remove_chromium_extension() {
    if let Some(dir) = extension_dir()
        && dir.exists()
        && let Err(e) = std::fs::remove_dir_all(&dir)
    {
        crate::warn!("cannot remove {}: {e}", dir.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_only_for_ha_origin_and_with_token() {
        let url = Url::parse("https://192.168.1.10:8123/").unwrap();
        assert!(init_script(&url, "").is_none());
        let script = init_script(&url, "abc").unwrap();
        assert!(script.contains("\"https://192.168.1.10:8123\""));
        assert!(script.contains("abc"));
    }

    #[test]
    fn script_stays_valid_with_special_characters() {
        let url = Url::parse("https://ha.local:8443/some/path").unwrap();
        let script = init_script(&url, "a'b\"c\\d\u{2028}e</script>").unwrap();
        assert!(script.starts_with("if (location.origin === \"https://ha.local:8443\")"));
        // The token is inside a JSON string literal: no raw quote can end it.
        let literal = script.split("setItem('hassTokens', ").nth(1).unwrap();
        let literal = &literal[..literal.rfind("); }").unwrap()];
        let stored: String = serde_json::from_str(literal).unwrap();
        let tokens: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(tokens["access_token"], "a'b\"c\\d\u{2028}e</script>");
    }

    #[test]
    fn chromium_detection() {
        assert!(external_supports_token("/usr/bin/chromium"));
        assert!(external_supports_token("msedge.exe"));
        assert!(!external_supports_token("cog"));
        assert!(!external_supports_token("firefox"));
    }
}
