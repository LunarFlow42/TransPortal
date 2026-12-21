//! Clipboard translation: forward text copied in other applications to the
//! overlay while the feature is enabled.

use crate::core::shell::SHELL_LABEL;
use crate::platform::clipboard::ClipboardOps;
use crate::platform::window::WindowOps;
use crate::platform::{PlatformClipboard, PlatformWindow, capabilities};
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Manager};

pub const CLIPBOARD_TEXT_EVENT: &str = "transportal://clipboard-text";

/// Longer clipboard contents are not translated automatically.
const MAX_CHARS: usize = 2000;

// Low bit is enabled; upper bits identify one explicit monitoring preference.
static PREFERENCE: AtomicU64 = AtomicU64::new(0);

pub fn set_enabled(enabled: bool) {
    let _ = PREFERENCE.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
        Some((old.wrapping_add(2) & !1) | u64::from(enabled))
    });
}

fn still_current(token: u64) -> bool {
    token & 1 != 0 && PREFERENCE.load(Ordering::Acquire) == token
}

/// Copies made inside our own windows are not re-translated.
fn own_window_in_front(app: &AppHandle) -> bool {
    [SHELL_LABEL, "settings"].into_iter().any(|label| {
        app.get_webview_window(label)
            .is_some_and(|window| PlatformWindow::is_foreground(&window))
    })
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("clipboard-monitor".into())
        .spawn(move || {
            // Polling backends report every tick, so repeated content is
            // skipped; change notifications forward every copy.
            let mut last_text = String::new();
            let mut on_change = || {
                let preference = PREFERENCE.load(Ordering::Acquire);
                if !still_current(preference) || own_window_in_front(&app) {
                    return;
                }
                if let Ok(text) = PlatformClipboard::default().read_text(&app) {
                    if !still_current(preference) || own_window_in_front(&app) {
                        return;
                    }
                    let trimmed = text.trim();
                    if !trimmed.is_empty()
                        && trimmed.chars().count() <= MAX_CHARS
                        && (capabilities().clipboard_events || trimmed != last_text)
                    {
                        last_text = trimmed.to_string();
                        let _ = app.emit_to(SHELL_LABEL, CLIPBOARD_TEXT_EVENT, trimmed);
                        crate::core::shortcut::show_shell_with_anchor(&app, None, true);
                    }
                }
            };
            if let Err(error) = PlatformClipboard::default().listen(&mut on_change) {
                eprintln!("[clipboard] monitor unavailable: {error}");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabling_and_reenabling_does_not_revive_an_old_clipboard_read() {
        set_enabled(true);
        let old = PREFERENCE.load(Ordering::Acquire);
        assert!(still_current(old));
        set_enabled(false);
        assert!(!still_current(old));
        set_enabled(true);
        assert!(!still_current(old));
        assert!(still_current(PREFERENCE.load(Ordering::Acquire)));
        set_enabled(false);
    }
}
