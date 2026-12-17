//! Settings and key commands for the cloud cleanup. The API key goes from the
//! settings field to the OS credential store through `set_cloud_cleanup_key`
//! and is never sent back to the frontend: it can only be replaced, removed or
//! asked about (`cloud_cleanup_has_key`).

use crate::cloud_cleanup::{self, CloudCleanupProvider, CloudTestResult, KeyStore, OsKeyStore};
use crate::settings::{get_settings, write_settings};
use tauri::AppHandle;

/// Longer than any provider's key; a bound so a paste of the wrong thing is
/// refused instead of stored.
const MAX_KEY_LEN: usize = 512;

#[tauri::command]
#[specta::specta]
pub fn change_cloud_cleanup_enabled_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.cloud_cleanup_enabled = enabled;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_cloud_cleanup_provider_setting(
    app: AppHandle,
    provider: CloudCleanupProvider,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.cloud_cleanup_provider = provider;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_cloud_cleanup_base_url_setting(app: AppHandle, url: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.cloud_cleanup_base_url = url.trim().to_string();
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_cloud_cleanup_model_setting(app: AppHandle, model: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.cloud_cleanup_model = model.trim().to_string();
    write_settings(&app, settings);
    Ok(())
}

/// Saves `key` in the credential store. The error is a code (`empty`,
/// `invalid`) or the store's message.
pub fn save_key(keys: &dyn KeyStore, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("empty".to_string());
    }
    // A header value cannot carry control characters or spaces inside a key.
    if key.len() > MAX_KEY_LEN || key.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid".to_string());
    }
    keys.set(key)
}

#[tauri::command]
#[specta::specta]
pub fn set_cloud_cleanup_key(key: String) -> Result<(), String> {
    save_key(&OsKeyStore, &key)
}

#[tauri::command]
#[specta::specta]
pub fn clear_cloud_cleanup_key() -> Result<(), String> {
    OsKeyStore.clear()
}

#[tauri::command]
#[specta::specta]
pub fn cloud_cleanup_has_key() -> bool {
    cloud_cleanup::stored_key(&OsKeyStore).is_some()
}

/// One real request with the saved endpoint, model and key, on a made-up
/// sentence.
#[tauri::command]
#[specta::specta]
pub async fn test_cloud_cleanup(app: AppHandle) -> CloudTestResult {
    cloud_cleanup::test(&get_settings(&app), &OsKeyStore).await
}

#[cfg(test)]
mod tests {
    use super::save_key;
    use crate::cloud_cleanup::test_support::MemoryKeys;
    use crate::cloud_cleanup::KeyStore;
    use crate::settings::get_default_settings;

    const FAKE_KEY: &str = "FAKE-not-a-real-key-0000";

    #[test]
    fn a_saved_key_goes_to_the_key_store_and_into_no_settings_json() {
        let keys = MemoryKeys::default();
        save_key(&keys, &format!("  {FAKE_KEY}  ")).unwrap();
        assert_eq!(keys.get().unwrap().as_deref(), Some(FAKE_KEY));

        let mut settings = get_default_settings();
        settings.cloud_cleanup_enabled = true;
        settings.cloud_cleanup_model = "fake-model".into();
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains(FAKE_KEY), "{json}");
        // Debug is what a log line would print.
        assert!(!format!("{settings:?}").contains(FAKE_KEY));
    }

    #[test]
    fn a_blank_or_malformed_key_is_refused_and_nothing_is_stored() {
        let keys = MemoryKeys::default();
        assert_eq!(save_key(&keys, "   "), Err("empty".to_string()));
        assert_eq!(save_key(&keys, "has a space"), Err("invalid".to_string()));
        assert_eq!(save_key(&keys, "line\nbreak"), Err("invalid".to_string()));
        assert_eq!(
            save_key(&keys, &"k".repeat(600)),
            Err("invalid".to_string())
        );
        assert_eq!(keys.get().unwrap(), None);
    }
}
