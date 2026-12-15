use crate::commands::history::{save_correction, EditedHistoryEntry};
use crate::fix_last::shown_text;
use crate::managers::history::HistoryManager;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use tauri::{AppHandle, State};

/// The newest dictation, as the fix window shows it.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct LastDictation {
    pub id: i64,
    pub text: String,
    pub timestamp: i64,
}

/// Opens the fix window (the button does what the shortcut does).
#[tauri::command]
#[specta::specta]
pub fn open_fix_last_window(app: AppHandle) {
    // Building a window from a command on the main thread can deadlock on
    // Windows, so it happens on its own thread, as for the shortcut.
    std::thread::spawn(move || crate::fix_last::open(&app));
}

/// The newest dictation, or `None` when there is none yet.
#[tauri::command]
#[specta::specta]
pub fn get_last_dictation(
    history_manager: State<'_, Arc<HistoryManager>>,
) -> Result<Option<LastDictation>, String> {
    let entry = history_manager
        .get_latest_completed_entry()
        .map_err(|e| e.to_string())?;
    Ok(entry.map(|entry| LastDictation {
        text: shown_text(&entry).to_string(),
        id: entry.id,
        timestamp: entry.timestamp,
    }))
}

/// Saves the user's correction of dictation `id` and learns from it exactly as
/// a History edit does. `shown` is the text the window displayed: the entry may
/// have changed since (a History edit, a retry), and learning must compare what
/// the user actually saw against what they typed.
#[tauri::command]
#[specta::specta]
pub fn fix_last_dictation(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
    shown: String,
    text: String,
) -> Result<EditedHistoryEntry, String> {
    save_correction(&app, &history_manager, id, &shown, text)
}
