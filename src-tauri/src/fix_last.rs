//! "Fix last dictation": a small always-on-top window with the newest
//! dictation's text, so a wrong word can be corrected right after speaking.
//! Saving runs the same learning as a History edit.

use crate::managers::history::HistoryEntry;
use log::{error, warn};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

/// The binding id of the "Fix last dictation" shortcut.
pub const FIX_LAST_BINDING_ID: &str = "fix_last";

/// The window's label, also its entry in `capabilities/default.json`.
const WINDOW_LABEL: &str = "fix_last";

/// Sent to an already created window so it reloads the newest dictation. The
/// payload is whether the window was hidden, which means what it held was
/// abandoned: closing a window hides it (see `on_window_event` in `lib.rs`).
const REFRESH_EVENT: &str = "fix-last-refresh";

/// Sized for a sentence or two; the text box scrolls, and the window can be
/// resized by hand for a longer dictation.
const WINDOW_SIZE: (f64, f64) = (400.0, 150.0);

/// The text the user last saw for `entry`: the cleaned-up text that was pasted,
/// unless the user has corrected the entry since, which replaces what they saw.
/// A correction is saved as the entry's text, so the older cleaned-up text must
/// not be shown again.
pub fn shown_text(entry: &HistoryEntry) -> &str {
    if entry.edited_from.is_some() {
        return &entry.transcription_text;
    }
    entry
        .post_processed_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(&entry.transcription_text)
}

/// Shows the window, creating it on first use. Safe to call from any thread.
pub fn open(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let was_hidden = !window.is_visible().unwrap_or(true);
        let _ = window.unminimize();
        if let Err(e) = window.show() {
            warn!("Failed to show the fix window: {e}");
        }
        let _ = window.set_focus();
        // Same window, possibly a newer dictation than it was opened with.
        let _ = window.emit(REFRESH_EVENT, was_hidden);
        return;
    }

    let mut builder = WebviewWindowBuilder::new(
        app,
        WINDOW_LABEL,
        WebviewUrl::App("src/fix/index.html".into()),
    )
    .title("Fix last dictation")
    .inner_size(WINDOW_SIZE.0, WINDOW_SIZE.1)
    .min_inner_size(300.0, 120.0)
    .resizable(true)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(true)
    .center()
    .focused(true);

    if let Some(data_dir) = crate::portable::data_dir() {
        builder = builder.data_directory(data_dir.join("webview"));
    }

    match builder.build() {
        Ok(window) => {
            let _ = window.set_focus();
        }
        Err(e) => error!("Failed to create the fix window: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::shown_text;
    use crate::managers::history::HistoryEntry;

    fn entry(text: &str, cleaned: Option<&str>, edited_from: Option<&str>) -> HistoryEntry {
        HistoryEntry {
            id: 1,
            file_name: "a.wav".into(),
            timestamp: 0,
            saved: false,
            title: String::new(),
            transcription_text: text.into(),
            post_processed_text: cleaned.map(str::to_string),
            post_process_prompt: None,
            post_process_requested: false,
            source_name: None,
            language: None,
            language_source: None,
            cancelled: false,
            edited_from: edited_from.map(str::to_string),
            cloud_cleanup: false,
        }
    }

    #[test]
    fn shows_the_cleaned_text_that_was_pasted() {
        let e = entry("um sir say", Some("SirSay."), None);
        assert_eq!(shown_text(&e), "SirSay.");
    }

    #[test]
    fn shows_the_heard_text_when_nothing_was_cleaned() {
        assert_eq!(shown_text(&entry("hello", None, None)), "hello");
        assert_eq!(shown_text(&entry("hello", Some("  "), None)), "hello");
    }

    #[test]
    fn shows_the_correction_not_the_older_cleaned_text() {
        let e = entry("SirSay fixed.", Some("Sir Say."), Some("um sir say"));
        assert_eq!(shown_text(&e), "SirSay fixed.");
    }
}
