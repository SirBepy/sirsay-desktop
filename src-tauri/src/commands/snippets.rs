use crate::snippets::{Snippet, Snippets};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::AppHandle;

/// A change reads the file, edits it and writes it back, so two at once would
/// lose one of them without this.
static SNIPPETS_LOCK: Mutex<()> = Mutex::new(());

fn snippets_path(app: &AppHandle) -> Result<PathBuf, String> {
    crate::portable::app_data_dir(app)
        .map(|dir| dir.join("snippets.json"))
        .map_err(|e| format!("Failed to get app data directory: {e}"))
}

/// Expands the user's snippets in `text`. A file that cannot be read leaves the
/// text as it is: a dictation never fails because of the snippets.
pub fn expand_for_dictation(app: &AppHandle, text: String) -> String {
    let Ok(path) = snippets_path(app) else {
        return text;
    };
    // A save renames over the file, which Windows refuses while it is open.
    let loaded = {
        let _guard = SNIPPETS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Snippets::load(&path)
    };
    match loaded {
        Ok(snippets) => snippets.expand(&text),
        Err(e) => {
            log::warn!("Skipping snippets: {e}");
            text
        }
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_snippets(app: AppHandle) -> Result<Snippets, String> {
    let _guard = SNIPPETS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Snippets::load(&snippets_path(&app)?)
}

/// Adds a snippet, or replaces the one whose trigger is `original_trigger`. The
/// error is a code (`empty`, `too_long`, `too_many`, `invalid`, `duplicate`,
/// `not_found`) or a file error message.
#[tauri::command]
#[specta::specta]
pub fn save_snippet(
    app: AppHandle,
    original_trigger: Option<String>,
    snippet: Snippet,
) -> Result<(), String> {
    change(&app, |snippets| {
        snippets
            .save_entry(original_trigger.as_deref(), snippet)
            .map_err(|e| e.code().to_string())
    })
}

#[tauri::command]
#[specta::specta]
pub fn delete_snippet(app: AppHandle, trigger: String) -> Result<(), String> {
    change(&app, |snippets| {
        snippets
            .delete_entry(&trigger)
            .map_err(|e| e.code().to_string())
    })
}

fn change(
    app: &AppHandle,
    edit: impl FnOnce(&mut Snippets) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = SNIPPETS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = snippets_path(app)?;
    let mut snippets = Snippets::load(&path)?;
    edit(&mut snippets)?;
    snippets.save(&path)
}
