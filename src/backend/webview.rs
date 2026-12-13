//! Built-in system WebView: WebView2 (Windows) or WebKitGTK (Linux).
//! Runs in a child process started by the supervisor.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use url::Url;
use wry::WebViewBuilder;

use crate::config::Config;
use crate::ui::{self, WindowSpec, js_string, render};
use crate::{auth, exit, health};

const LOADING: &str = include_str!("../ui/assets/loading.html");
/// Script for the Home Assistant pages (no service worker, error page watchdog).
const HA_PAGE_JS: &str = include_str!("../ui/assets/ha-page.js");

pub fn run(cfg: &Config) -> Result<()> {
    let w = &cfg.window;
    let spec = WindowSpec {
        title: "HA Kiosk",
        mode: w.mode,
        width: w.width,
        height: w.height,
        // Persistent profile: cookies, cache and HA session survive restarts.
        profile: "webview",
        close_code: exit::SAVED,
        insecure_tls: cfg.insecure_tls,
        gpu: w.gpu,
        animations: w.animations,
        hide_cursor: w.hide_cursor,
    };
    // Local loading page: waits for HA, then redirects to the dashboard.
    let html = render(
        LOADING,
        &[("BASE", &js_string(cfg.url.as_str())), ("TARGET", &js_string(cfg.dashboard_url().as_str()))],
    );
    let origin = cfg.url.origin().ascii_serialization();
    let ha_page_js = HA_PAGE_JS.replace("/*ORIGIN*/", &js_string(&origin));
    let auth_script = auth::init_script(&cfg.url, &cfg.token);
    let insecure = cfg.insecure_tls;
    let gpu = w.gpu;
    // DEBUG BUILD: /tmp/ha-kiosk-motion.css replaces the reduce-motion CSS.
    let motion = std::fs::read_to_string("/tmp/ha-kiosk-motion.css").unwrap_or_else(|_| ui::REDUCE_MOTION_CSS.to_string());
    crate::info!("DEBUG motion css: {motion}");
    let motion: &'static str = Box::leak(motion.into_boxed_str());
    let css = [(!w.animations, motion), (w.hide_cursor, ui::HIDE_CURSOR_CSS)]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, css)| *css)
        .collect::<Vec<_>>()
        .join("\n");
    let base = cfg.url.clone();
    let waiting = Arc::new(AtomicBool::new(false));

    ui::run(spec, move |mut builder, ui| {
        builder = builder
            .with_html(html)
            // Every frame: taps inside a frame are passed up to the top page.
            .with_initialization_script_for_main_only(ui::SETTINGS_GESTURE_JS, false)
            .with_initialization_script(ha_page_js);
        if !css.is_empty() {
            builder = builder.with_initialization_script(ui::inject_css_script(&css));
        }
        if std::env::var_os("HA_KIOSK_DEBUG_ANIMATIONS").is_some() {
            builder = builder.with_initialization_script(ui::DEBUG_ANIMATIONS_JS);
        }
        if let Some(script) = &auth_script {
            builder = builder.with_initialization_script(script);
        }
        builder = builder.with_ipc_handler(move |req| {
            let from_ha = req.uri().to_string().starts_with(&origin);
            match (req.body().as_str(), from_ha) {
                // Only the local loading page waits for HA, and only once.
                ("ready", false) => {
                    if !waiting.swap(true, Ordering::SeqCst) {
                        wait_then_redirect(ui.clone(), base.clone());
                    }
                }
                ("stuck", true) => crate::warn!("Home Assistant page not loaded, reloading"),
                (body, _) if body.starts_with("debug:") => crate::info!("page: {}", &body[6..]),
                ("settings", _) => {
                    ui::allow_foreground_handoff();
                    ui.exit(exit::OPEN_SETTINGS);
                }
                (body, _) => crate::warn!("unexpected page message ignored: {:.80}", body),
            }
        });
        Ok(apply_browser_args(builder, gpu, insecure))
    })
}

/// Tests HA in the background, then switches the loading page to the dashboard.
/// Called once the loading page is ready to receive calls.
fn wait_then_redirect(ui: ui::Ui, base: Url) {
    std::thread::spawn(move || {
        while !health::is_reachable(&base) {
            ui.eval("onUnreachable()");
            std::thread::sleep(Duration::from_secs(3));
        }
        ui.eval("onReachable()");
    });
}

/// RAM-oriented Chromium arguments: one renderer, no background service useless in a kiosk.
/// They replace wry's, whose `--disable-features` are included again.
#[cfg(windows)]
const LEAN_ARGS: &str = "--renderer-process-limit=1 --disable-background-networking --disable-component-update --disable-extensions --disable-sync --no-first-run --js-flags=--optimize-for-size --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,AutofillServerCommunication,Translate,OptimizationHints,MediaRouter";

#[cfg(windows)]
fn apply_browser_args(builder: WebViewBuilder<'_>, gpu: bool, insecure: bool) -> WebViewBuilder<'_> {
    use wry::WebViewBuilderExtWindows;
    let mut args = String::from(LEAN_ARGS);
    if !gpu {
        args.push_str(" --disable-gpu");
    }
    if insecure {
        args.push_str(" --ignore-certificate-errors");
    }
    builder.with_additional_browser_args(args)
}

#[cfg(not(windows))]
fn apply_browser_args(builder: WebViewBuilder<'_>, _gpu: bool, insecure: bool) -> WebViewBuilder<'_> {
    let _ = insecure; // handled by the WebKitGTK TLS policy (ui::attach)
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ha_page_script_gets_the_origin() {
        let script = HA_PAGE_JS.replace("/*ORIGIN*/", &js_string("https://ha:8123"));
        assert!(script.contains(r#"location.origin !== "https://ha:8123""#));
        assert!(!script.contains("/*ORIGIN*/"));
    }
}
