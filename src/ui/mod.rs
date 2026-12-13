//! Window + WebView shared by every screen (kiosk, settings).

pub mod settings;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Fullscreen, Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::WindowMode;
use crate::{exit, paths};

/// Script injected in every page: gesture and shortcut opening the settings.
pub const SETTINGS_GESTURE_JS: &str = include_str!("assets/gesture.js");
const INJECT_CSS_JS: &str = include_str!("assets/inject-css.js");

/// Near-instant (1 ms), single-run animations rather than removed ones: some cards
/// (Bubble Card…) wait for animationend to open their popups. Infinite animations
/// are what keep a Pi 3 busy. The loading page's spinner keeps turning (otherwise
/// the kiosk looks frozen).
/// Transitions are left alone: forced to 1 ms inside HA's components, they delayed
/// every dialog by ~3.5 s on a Pi 3 (tap → more-info 4.7 s instead of 1.2 s).
pub const REDUCE_MOTION_CSS: &str = "*:not(.ha-kiosk-spinner), *::before, *::after { animation-delay: 0s !important; animation-duration: 1ms !important; animation-iteration-count: 1 !important; }";

/// Invisible cursor everywhere (touch screens).
pub const HIDE_CURSOR_CSS: &str = "*, *::before, *::after { cursor: none !important; }";

/// Script applying `css` to the whole page, shadow roots included.
pub fn inject_css_script(css: &str) -> String {
    INJECT_CSS_JS.replace("/*CSS*/", &js_string(css))
}
/// Logs animations and display loops (HA_KIOSK_DEBUG_ANIMATIONS=1).
pub const DEBUG_ANIMATIONS_JS: &str = include_str!("assets/debug-animations.js");

pub enum UiEvent {
    Eval(String),
    Exit(i32),
}

/// While set (an update being installed), the window refuses to close: exiting
/// in the middle of the executable swap could leave none.
static BUSY: AtomicBool = AtomicBool::new(false);

pub fn set_busy(busy: bool) {
    BUSY.store(busy, Ordering::SeqCst);
}

fn busy() -> bool {
    BUSY.load(Ordering::SeqCst)
}

/// Thread-safe handle to drive the UI from an IPC handler.
#[derive(Clone)]
pub struct Ui(EventLoopProxy<UiEvent>);

impl Ui {
    pub fn eval(&self, js: impl Into<String>) {
        let _ = self.0.send_event(UiEvent::Eval(js.into()));
    }

    pub fn exit(&self, code: i32) {
        let _ = self.0.send_event(UiEvent::Exit(code));
    }
}

pub struct WindowSpec<'a> {
    pub title: &'a str,
    pub mode: WindowMode,
    pub width: u32,
    pub height: u32,
    /// WebView profile subdirectory (cookies, cache) in the data directory.
    pub profile: &'a str,
    /// Exit code when the user closes the window.
    pub close_code: i32,
    /// Accepts invalid (self-signed) HTTPS certificates. On Windows, see the
    /// browser arguments in `backend::webview`.
    pub insecure_tls: bool,
    /// Hardware acceleration (Linux: WebKitGTK policy; Windows: see `backend::webview`).
    pub gpu: bool,
    /// Hidden mouse cursor (touch screens).
    pub hide_cursor: bool,
    /// False: also asks the system to reduce motion (prefers-reduced-motion, Linux).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub animations: bool,
}

/// Opens the window and runs the event loop (never returns).
pub fn run<F>(spec: WindowSpec, setup: F) -> Result<()>
where
    F: for<'a> FnOnce(WebViewBuilder<'a>, Ui) -> Result<WebViewBuilder<'a>>,
{
    let event_loop = EventLoopBuilder::<UiEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title(spec.title)
        .with_inner_size(LogicalSize::new(spec.width, spec.height))
        .with_fullscreen((spec.mode == WindowMode::Fullscreen).then_some(Fullscreen::Borderless(None)))
        .with_decorations(spec.mode == WindowMode::Windowed)
        .build(&event_loop)
        .context("creating the window")?;

    let mut context = WebContext::new(paths::data_dir().map(|d| d.join(spec.profile)));
    let ui = Ui(event_loop.create_proxy());
    let builder = setup(WebViewBuilder::new_with_web_context(&mut context), ui)?;
    #[cfg(target_os = "linux")]
    if !spec.animations {
        // WebKitGTK exposes this GTK setting to pages as `prefers-reduced-motion`.
        use gtk::prelude::GtkSettingsExt;
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_enable_animations(false);
        }
    }
    let webview = attach(builder, &window, spec.insecure_tls, spec.gpu).context("creating the WebView")?;
    window.set_focus();
    if spec.hide_cursor {
        window.set_cursor_visible(false);
    }
    let close_code = spec.close_code;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_alive = (&window, &context);
        match event {
            Event::UserEvent(UiEvent::Eval(js)) => {
                if let Err(e) = webview.evaluate_script(&js) {
                    crate::warn!("script not run: {e}");
                }
            }
            Event::UserEvent(UiEvent::Exit(code)) if !busy() => std::process::exit(code),
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } if !busy() => std::process::exit(close_code),
            _ => {}
        }
    });
}

/// Lets the next started process come to the foreground. Otherwise Windows denies
/// focus to a window opened by a background process (the supervisor): call it from
/// the active window before handing over.
#[cfg(windows)]
pub fn allow_foreground_handoff() {
    const ASFW_ANY: u32 = u32::MAX;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
    }
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

#[cfg(not(windows))]
pub fn allow_foreground_handoff() {}

const THEME_CSS: &str = include_str!("assets/theme.css");

/// Fills an HTML template: `/*THEME*/`, `/*LANG*/` and each `/*KEY*/` with its
/// value, in a single pass: a value containing `/*KEY*/` is not expanded again.
pub fn render(template: &str, vars: &[(&str, &str)]) -> String {
    let lang = js_string(crate::i18n::code());
    let value = |key: &str| match key {
        "THEME" => Some(THEME_CSS),
        "LANG" => Some(lang.as_str()),
        _ => vars.iter().find(|(k, _)| *k == key).map(|(_, v)| *v),
    };
    let mut out = String::with_capacity(template.len() + THEME_CSS.len());
    let mut rest = template;
    while let Some(start) = rest.find("/*") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("*/") else { break };
        out.push_str(&rest[..start]);
        match value(&after[..end]) {
            Some(v) => out.push_str(v),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// JSON string usable as is in JavaScript.
pub fn js_string(s: &str) -> String {
    js_value(&serde_json::Value::from(s))
}

/// JSON value safe inside a `<script>`: every `<` is escaped, so a value can
/// neither close the tag (`</script>`) nor open a comment (`<!--`). JSON only
/// has `<` inside strings, where `\u003c` means the same character.
pub fn js_value(value: &serde_json::Value) -> String {
    value.to_string().replace('<', r"\u003c")
}

#[cfg(target_os = "linux")]
fn attach(builder: WebViewBuilder<'_>, window: &Window, insecure_tls: bool, gpu: bool) -> wry::Result<WebView> {
    use tao::platform::unix::WindowExtUnix;
    use webkit2gtk::{
        CacheModel, HardwareAccelerationPolicy, SettingsExt, TLSErrorsPolicy, WebContextExt, WebViewExt, WebsiteDataManagerExt,
    };
    use wry::{WebViewBuilderExtUnix, WebViewExtUnix};
    let webview = builder.build_gtk(window.default_vbox().expect("tao GTK vbox"))?;
    let view = webview.webview();
    if let Some(settings) = WebViewExt::settings(&view) {
        let policy = if gpu { HardwareAccelerationPolicy::Always } else { HardwareAccelerationPolicy::Never };
        settings.set_hardware_acceleration_policy(policy);
        // A kiosk never goes back: no page kept in memory for that.
        settings.set_enable_page_cache(false);
    }
    // Smaller in-memory caches than a general-purpose browser (1 GB boards).
    if let Some(context) = view.context() {
        context.set_cache_model(CacheModel::DocumentBrowser);
    }
    // Page process killed (out of memory) or crashed: the page would stay blank.
    let _ = view.connect_web_process_terminated(|_, reason| {
        crate::warn!("web process terminated: {reason:?}");
        std::process::exit(exit::WEB_PROCESS_GONE);
    });
    if insecure_tls {
        // The loading page is local: the policy applies before any request to HA.
        if let Some(manager) = webview.webview().website_data_manager() {
            manager.set_tls_errors_policy(TLSErrorsPolicy::Ignore);
        }
    }
    Ok(webview)
}

#[cfg(windows)]
fn attach(builder: WebViewBuilder<'_>, window: &Window, _insecure_tls: bool, _gpu: bool) -> wry::Result<WebView> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    };
    use wry::WebViewExtWindows;
    let webview = builder.build(window)?;
    // Page or browser process gone (out of memory, crash, hung): the page would
    // stay blank. Other kinds (GPU, utilities) are recovered by WebView2 itself.
    let handler = webview2_com::ProcessFailedEventHandler::create(Box::new(|_, args| {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if let Some(args) = args {
            unsafe { args.ProcessFailedKind(&mut kind)? };
        }
        let fatal = [
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
        ];
        if fatal.contains(&kind) {
            crate::warn!("WebView2 process failed (kind {})", kind.0);
            std::process::exit(exit::WEB_PROCESS_GONE);
        }
        Ok(())
    }));
    let mut token = 0;
    if let Err(e) = unsafe { webview.webview().add_ProcessFailed(&handler, &mut token) } {
        crate::warn!("cannot watch the WebView2 processes: {e}");
    }
    Ok(webview)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn attach(builder: WebViewBuilder<'_>, window: &Window, _insecure_tls: bool, _gpu: bool) -> wry::Result<WebView> {
    builder.build(window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_motion_leaves_transitions_alone() {
        // Forced to 1 ms in HA's shadow roots, transitions delayed every dialog by
        // ~3.5 s on a Pi 3.
        assert!(!REDUCE_MOTION_CSS.contains("transition"));
        assert!(REDUCE_MOTION_CSS.contains("animation-iteration-count: 1"));
    }

    #[test]
    fn script_values_cannot_close_the_tag_or_open_a_comment() {
        assert_eq!(js_string("a</script>b"), r#""a\u003c/script>b""#);
        assert!(!js_string("<!--<script>").contains('<'));
        let back: String = serde_json::from_str(&js_string("x</script><!--")).unwrap();
        assert_eq!(back, "x</script><!--");
    }

    #[test]
    fn render_replaces_placeholders() {
        let html = render("<style>/*THEME*/</style>/*X*/", &[("X", "42")]);
        assert!(html.ends_with("42") && !html.contains("/*THEME*/"));
    }

    #[test]
    fn render_is_single_pass() {
        // A value containing a placeholder is inserted as is.
        let html = render("/*A*/|/*B*/", &[("A", "/*B*/"), ("B", "b")]);
        assert_eq!(html, "/*B*/|b");
        // Unknown placeholders and plain comments are left untouched.
        assert_eq!(render("x /* note */ /*NOPE*/ /* open", &[]), "x /* note */ /*NOPE*/ /* open");
    }

    #[test]
    fn templates_have_no_unfilled_placeholder() {
        for (template, keys) in [
            (include_str!("assets/loading.html"), &["BASE", "TARGET"][..]),
            (include_str!("assets/settings.html"), &["CONFIG", "PROBLEM", "CAN_CANCEL", "VERSION"][..]),
        ] {
            let vars: Vec<(&str, &str)> = keys.iter().map(|k| (*k, "null")).collect();
            let html = render(template, &vars);
            for key in ["THEME", "LANG"].iter().chain(keys) {
                assert!(!html.contains(&format!("/*{key}*/")), "{key} left in a template");
            }
        }
    }

    #[test]
    fn css_injection_script_embeds_a_string() {
        let script = inject_css_script("a { b: \"c\" } </style>");
        assert!(!script.contains("/*CSS*/"));
        assert!(script.contains(r#"const CSS = "a { b: \"c\" } \u003c/style>";"#));
    }
}
