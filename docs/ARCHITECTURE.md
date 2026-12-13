# Architecture

For contributors. Users: see the [README](../README.md).

## Processes

```
cage (Linux)                     ← Wayland compositor, started by systemd
└─ ha-kiosk run                  ← supervisor (~2 MB): monitors, restarts, updates
   ├─ ha-kiosk webview           ← window + WebView (WebView2 / WebKitGTK)
   │  └─ renderer, network…      ← browser processes
   └─ ha-kiosk settings          ← settings screen, on demand
```

- The browser always runs as a **child process**: a crash or a memory leak never reaches the supervisor, which restarts it.
- Children talk to the supervisor through their **exit code**, all defined in `exit.rs`. WebView: `4` = open the settings, `7` = its page process died (restart). Settings: `0` saved, `3` cancelled, `5` quit the kiosk, `6` updated. Supervisor: `75` = ask systemd to restart the service. Codes 4 and 7 are only read from the built-in WebView (an external browser may use them).
- The supervisor reads `config.toml` again before each browser start (the browser reads it too): an invalid file opens the settings screen instead of a black screen. Numeric settings out of range are clamped on load, refused on input.
- On Linux, the supervisor exits when `cage` stops (`PR_SET_PDEATHSIG`, plus a `wl_display.sync` probe when the browser dies). Otherwise `cage` would wait for its child forever.

## Modules (`src/`)

| Module | Role |
|---|---|
| `main.rs` | Command line and dispatch |
| `config.rs` | Load, validate and atomically save `config.toml`. `Config::commit` is the single entry point for changes (validate, save, autostart). |
| `supervisor.rs` | Supervision loop and background updates |
| `exit.rs` | Exit codes between the supervisor and its children |
| `backend/` | Starts the browser: `webview` (built-in) or `external` (command) |
| `ui/` | Shared WebView window, loading page, settings screen, injected scripts |
| `cli/` | Text commands: `config`, `setup` (wizard), `check`, `update`; shared settings table |
| `i18n.rs` | English / French. Texts are inline pairs: `tr!("English", "Français")` |
| `auth.rs` | Automatic login: token stored in the HA frontend's `localStorage` |
| `update.rs` | Updates from GitHub releases (`curl`, plus `tar` on Linux): staged next to the binary, test-run (`--version`), swapped atomically, previous one kept as `.old`; one install at a time (lock file) |
| `autostart.rs` | Start with the machine: `Run` registry key (Windows), systemd service (Linux) |
| `display.rs` | Rotation (`wlr-randr`) and compositor shutdown detection |
| `health.rs` | HA reachability (TCP connect, no TLS), checked in a background thread during supervision |
| `memory.rs` | RAM of the browser process tree (PSS on Linux: shared libraries counted once) |
| `process.rs` | Auxiliary commands without a console window |
| `console.rs` | Console and error dialog on Windows (executable without a console) |
| `paths.rs` | Cross-platform system directories; executable path cached at startup (Linux shows `… (deleted)` once the file is replaced) |

Injected into pages (`src/ui/assets/`): `gesture.js` (5 taps / F10 open the settings; runs in every frame, taps in a frame are passed up to the top page), `inject-css.js` (stylesheet applied to the document **and every shadow root**, kept when Lit replaces `adoptedStyleSheets`), `ha-page.js` (HA pages only: removes and blocks HA's service worker, which served `/local` and `/hacsfiles` stale after a restart; reloads an error page shown instead of HA), `debug-animations.js` (only with `HA_KIOSK_DEBUG_ANIMATIONS=1`). The HTML pages carry English text plus `data-fr` attributes; JavaScript uses `t("en", "fr")`.

## Design choices

- **Animations at 1 ms rather than removed**: on a Raspberry Pi 3, HA frontend animations kept the CPU at 130 %; 1 ms brings it to 5 %. Removing them entirely breaks cards waiting for `animationend` (Bubble Card popups). **Transitions are not touched**: forced to 1 ms inside HA's shadow roots, they delayed every dialog by ~3.5 s on a Pi 3 (tap → more-info measured at 4.7 s instead of 1.2 s). HA already follows `prefers-reduced-motion`, which WebKitGTK reports under cage.
- **GPU off by default**: saves ~70 MB on Windows; on a Pi 3, WebKit cannot render on that GPU anyway.
- **Updates through `curl`**: no bundled TLS stack, no RAM used between checks. On Windows the release asset is the `.exe` itself (versions ≤ 0.9.0 expected a `.zip` and must be downloaded again once).
- **Linux install**: binary in `/opt/ha-kiosk`, config in `/etc/ha-kiosk` (`0600`), both owned by the kiosk user, so the settings screen and updates work without root. Because that binary is writable by the kiosk user, root never runs it: the installer runs its own copy (wizard), and root helpers (`touch-rotation.sh`, `session.sh`, `deploy-version`) live in `/usr/local/lib/ha-kiosk`, owned by root. `session.sh` starts cage and returns ha-kiosk's exit code to systemd: cage < 0.2 (Debian 12 Bookworm) always exits 0, which would hide crashes and restart requests (75) from `Restart=on-failure`. Linux binaries are built on Ubuntu 22.04 and CI checks they need glibc ≤ 2.36 (Bookworm). The installer also caps the journal at 50 MB (SD card) and only installs `cog` with `--with-cog`.
- **Deploy version**: updates replace the binary only. `deploy/linux/DEPLOY_VERSION` is installed as `/usr/local/lib/ha-kiosk/deploy-version`; the supervisor warns when its binary expects newer deploy files (re-run the installer).
- **WebKit sandbox disabled** in the systemd service: bubblewrap fails there and gives a black screen. The kiosk only shows Home Assistant.

## Build and test

```sh
cargo test
cargo build --release
```

Linux needs `libwebkit2gtk-4.1-dev` and `libgtk-3-dev`.

## Release

1. Bump `version` in `Cargo.toml`. If the service, the installer or the root helpers changed, bump `deploy/linux/DEPLOY_VERSION` too.
2. Push to `main`: CI runs the tests and builds binaries, available as artifacts for testing. A separate `lint` job (clippy, shellcheck) does not block the release.
3. Once validated, push a `vX.Y.Z` tag: CI checks it matches `Cargo.toml` and publishes the release.

Installed kiosks update themselves from the latest release: a tag goes straight to production.
