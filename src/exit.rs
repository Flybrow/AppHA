//! Exit codes exchanged between the supervisor and its child processes, in one
//! place so they never collide.

/// Settings screen: configuration saved (the kiosk starts or resumes).
pub const SAVED: i32 = 0;
/// Generic failure (error printed on stderr).
pub const FAILURE: i32 = 1;
/// Settings screen closed without saving.
pub const CANCELLED: i32 = 3;
/// Built-in WebView: the user asked for the settings (gesture, F10).
/// Only meaningful for the built-in WebView: an external browser may use 4 itself.
pub const OPEN_SETTINGS: i32 = 4;
/// Settings screen: stop the kiosk.
pub const QUIT: i32 = 5;
/// Settings screen: a new version was installed, the supervisor must restart.
pub const UPDATED: i32 = 6;
/// Built-in WebView: its web content process died (out of memory, crash).
pub const WEB_PROCESS_GONE: i32 = 7;
/// Supervisor: asks systemd to restart the service (`Restart=on-failure`).
pub const RESTART_SERVICE: i32 = 75;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_distinct() {
        let mut codes = [SAVED, FAILURE, CANCELLED, OPEN_SETTINGS, QUIT, UPDATED, WEB_PROCESS_GONE, RESTART_SERVICE];
        codes.sort_unstable();
        assert!(codes.windows(2).all(|w| w[0] != w[1]));
    }
}
