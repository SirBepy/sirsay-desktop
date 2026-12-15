use crate::glossary::{Glossary, GlossaryEntry, LearnedWord};
use crate::settings::{get_settings, write_settings};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter};

/// Settings are read, changed and written whole, so two glossary changes at
/// once (an Undo while an edit learns) would lose one of them without this.
static GLOSSARY_LOCK: Mutex<()> = Mutex::new(());

/// Runs `change` on the stored glossary and saves the result.
pub fn with_glossary<R>(app: &AppHandle, change: impl FnOnce(&mut Glossary) -> R) -> R {
    let _guard = GLOSSARY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut settings = get_settings(app);
    let result = change(&mut settings.glossary);
    write_settings(app, settings);
    // The settings window may be open while the glossary changes elsewhere,
    // such as the fix window, and shows a copy of the settings.
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({ "setting": "glossary" }),
    );
    result
}

/// Adds an entry, or replaces the one whose spelling is `original_write`. The
/// error is a code (`empty`, `too_long`, `duplicate`, `not_found`).
#[tauri::command]
#[specta::specta]
pub fn save_glossary_entry(
    app: AppHandle,
    original_write: Option<String>,
    entry: GlossaryEntry,
) -> Result<(), String> {
    with_glossary(&app, |glossary| {
        glossary.save_entry(original_write.as_deref(), entry)
    })
    .map_err(|e| e.code().to_string())
}

#[tauri::command]
#[specta::specta]
pub fn delete_glossary_entry(app: AppHandle, write: String) -> Result<(), String> {
    with_glossary(&app, |glossary| glossary.delete_entry(&write)).map_err(|e| e.code().to_string())
}

/// Takes back what a History edit learned.
#[tauri::command]
#[specta::specta]
pub fn undo_learned_words(app: AppHandle, learned: Vec<LearnedWord>) {
    with_glossary(&app, |glossary| glossary.undo_learned(&learned));
}
