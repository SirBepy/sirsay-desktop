use std::sync::Arc;

use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::managers::meeting::{meetings_dir, MeetingManager, MeetingState};

#[specta::specta]
#[tauri::command]
pub fn get_meeting_state(app: AppHandle) -> MeetingState {
    app.state::<Arc<MeetingManager>>().state()
}

/// Both run off the main thread: opening the microphone and closing the
/// recording file can take a moment.
#[specta::specta]
#[tauri::command]
pub async fn start_meeting(app: AppHandle) -> Result<(), String> {
    let manager = Arc::clone(&app.state::<Arc<MeetingManager>>());
    tauri::async_runtime::spawn_blocking(move || manager.start())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[specta::specta]
#[tauri::command]
pub async fn stop_meeting(app: AppHandle) -> Result<(), String> {
    let manager = Arc::clone(&app.state::<Arc<MeetingManager>>());
    tauri::async_runtime::spawn_blocking(move || manager.stop())
        .await
        .map_err(|e| e.to_string())?
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

#[specta::specta]
#[tauri::command]
pub fn open_meetings_folder(app: AppHandle) -> Result<(), String> {
    let dir = meetings_dir(&app).map_err(|e| format!("Failed to get the meetings folder: {e}"))?;
    // Not made until the first transcript, so opening it before then works.
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create the folder: {e}"))?;
    app.opener()
        .open_path(dir.to_string_lossy().into_owned(), None::<String>)
        .map_err(|e| format!("Failed to open the meetings folder: {e}"))
}
