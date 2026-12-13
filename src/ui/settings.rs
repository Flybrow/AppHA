//! Settings screen: edits `config.toml`, then closes.
//! Exit codes (see `exit`): `SAVED`, `QUIT` to stop the kiosk, `UPDATED` after an
//! update, `CANCELLED` otherwise.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;
use url::Url;

use super::{Ui, WindowSpec, js_string, js_value, render};
use crate::config::{Config, WindowMode};
use crate::{exit, health, update};

const TEMPLATE: &str = include_str!("assets/settings.html");
/// Time the "saved, but…" warning stays visible before the screen closes.
const WARNING_DELAY: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Message {
    Test { url: String },
    /// `quit`: save, then stop the kiosk instead of (re)starting it.
    Save {
        config: serde_json::Value,
        #[serde(default)]
        quit: bool,
    },
    Cancel,
    Quit,
    UpdateCheck,
    UpdateInstall,
}

/// `can_cancel`: false on first launch, when no valid config exists.
pub fn run(path: &Path, can_cancel: bool) -> Result<()> {
    let (initial, problem) = Config::editable(path);
    let problem = problem.map_or_else(|| "null".to_string(), |p| js_string(&p));
    let html = render(
        TEMPLATE,
        &[
            ("CONFIG", &js_value(&initial)),
            ("PROBLEM", &problem),
            ("CAN_CANCEL", if can_cancel { "true" } else { "false" }),
            ("VERSION", &js_string(env!("CARGO_PKG_VERSION"))),
        ],
    );
    let path = path.to_path_buf();
    let spec = WindowSpec {
        title: crate::tr!("HA Kiosk — Settings", "HA Kiosk — Paramètres"),
        mode: WindowMode::Windowed,
        width: 720,
        height: 820,
        profile: "settings",
        close_code: exit::CANCELLED,
        insecure_tls: false,
        gpu: false,
        animations: true,
        hide_cursor: false,
    };

    super::run(spec, move |builder, ui| {
        Ok(builder.with_html(html).with_ipc_handler(move |req| handle(&ui, &path, req.body())))
    })
}

fn handle(ui: &Ui, path: &Path, body: &str) {
    let msg = match serde_json::from_str::<Message>(body) {
        Ok(msg) => msg,
        Err(e) => {
            crate::warn!("settings: unreadable message ({e}): {body:.120}");
            ui.eval(format!("showError({})", js_string(crate::tr!("Internal error, see the logs", "Erreur interne, voir les journaux"))));
            return;
        }
    };
    match msg {
        Message::Test { url } => {
            let Ok(url) = Url::parse(&url) else {
                ui.eval("onTestResult('invalid')");
                return;
            };
            let ui = ui.clone();
            // Network test outside the event loop so the window does not freeze.
            std::thread::spawn(move || {
                let ok = health::is_reachable(&url);
                ui.eval(format!("onTestResult({})", if ok { "'ok'" } else { "'unreachable'" }));
            });
        }
        Message::Save { config, quit } => {
            let code = if quit { exit::QUIT } else { exit::SAVED };
            match Config::commit(config, path) {
                Ok(None) => close(ui, code),
                Ok(Some(warning)) => {
                    // Saved: show why autostart was not applied, then go on.
                    crate::warn!("{warning}");
                    ui.eval(format!("showWarning({})", js_string(&warning)));
                    let ui = ui.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(WARNING_DELAY);
                        close(&ui, code);
                    });
                }
                Err(e) => ui.eval(format!("showError({})", js_string(&format!("{e:#}")))),
            }
        }
        Message::Cancel => close(ui, exit::CANCELLED),
        Message::Quit => close(ui, exit::QUIT),
        Message::UpdateCheck => update_in_background(ui, false),
        Message::UpdateInstall => update_in_background(ui, true),
    }
}

/// Closes the screen; the kiosk window that follows may take the foreground.
fn close(ui: &Ui, code: i32) {
    super::allow_foreground_handoff();
    ui.exit(code);
}

/// Checks for (and installs if `install`) the latest version, outside the event
/// loop. While installing, the window cannot be closed.
fn update_in_background(ui: &Ui, install: bool) {
    let ui = ui.clone();
    if install {
        super::set_busy(true);
    }
    std::thread::spawn(move || {
        let result = update::check().and_then(|release| match release {
            Some(r) if install => update::install(&r).map(|()| Some(r)),
            other => Ok(other),
        });
        super::set_busy(false);
        match result {
            Ok(Some(_)) if install => close(&ui, exit::UPDATED),
            Ok(Some(r)) => ui.eval(format!("onUpdate('available', {})", js_string(&r.tag))),
            Ok(None) => ui.eval("onUpdate('none')"),
            Err(e) => {
                crate::warn!("update: {e:#}");
                let hint = if cfg!(unix) {
                    crate::tr!(" — re-run the installer (get.sh) if this persists", " — relancez l'installeur (get.sh) si cela persiste")
                } else {
                    ""
                };
                ui.eval(format!("onUpdate('error', {})", js_string(&format!("{e:#}{hint}"))));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_action_is_understood() {
        let page = TEMPLATE;
        let actions: Vec<&str> = page.split("action: \"").skip(1).filter_map(|rest| rest.split('"').next()).collect();
        assert!(actions.len() >= 6, "actions found: {actions:?}");
        for action in actions {
            let msg = match action {
                "test" => serde_json::json!({"action": action, "url": "http://ha"}),
                "save" => serde_json::json!({"action": action, "config": {}, "quit": false}),
                _ => serde_json::json!({"action": action}),
            };
            assert!(serde_json::from_value::<Message>(msg).is_ok(), "unknown action {action}");
        }
        assert!(serde_json::from_str::<Message>(r#"{"action":"nope"}"#).is_err());
    }

    #[test]
    fn every_field_maps_to_a_setting() {
        let defaults = serde_json::to_value(Config::default()).unwrap();
        for key in TEMPLATE.split("data-key=\"").skip(1).filter_map(|rest| rest.split('"').next()) {
            let pointer = format!("/{}", key.replace('.', "/"));
            assert!(defaults.pointer(&pointer).is_some(), "data-key {key} is not a setting");
        }
    }

    #[test]
    fn select_options_are_accepted_values() {
        let defaults = serde_json::to_value(Config::default()).unwrap();
        for select in TEMPLATE.split("<select").skip(1) {
            let select = &select[..select.find("</select>").unwrap()];
            let key = select.split("data-key=\"").nth(1).unwrap().split('"').next().unwrap();
            let number = select.contains("data-number");
            for value in select.split("value=\"").skip(1).filter_map(|rest| rest.split('"').next()) {
                let mut json = defaults.clone();
                let pointer = format!("/{}", key.replace('.', "/"));
                *json.pointer_mut(&pointer).unwrap() = if number { serde_json::json!(value.parse::<u64>().unwrap()) } else { serde_json::json!(value) };
                if key == "browser" && value == "external" {
                    json["command"] = serde_json::json!(["cog", "{url}"]);
                }
                assert!(Config::from_json(json).is_ok(), "{key} = {value} refused");
            }
        }
    }
}
