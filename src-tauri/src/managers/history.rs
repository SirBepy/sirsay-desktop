use anyhow::{anyhow, Result};
use chrono::{DateTime, Local, Utc};
use log::{debug, error, info, warn};
use rusqlite::{params, Connection, OptionalExtension};
use rusqlite_migration::{MigrationDefinitionError, Migrations, M};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs;
use std::path::PathBuf;
use tauri::AppHandle;
use tauri_specta::Event;

use crate::language_detection::{LanguageDecision, LanguageSource};

/// Database migrations for transcription history.
/// Each migration is applied in order. The library tracks which migrations
/// have been applied using SQLite's user_version pragma.
///
/// Note: For users upgrading from tauri-plugin-sql, migrate_from_tauri_plugin_sql()
/// converts the old _sqlx_migrations table tracking to the user_version pragma,
/// ensuring migrations don't re-run on existing databases.
static MIGRATIONS: &[M] = &[
    M::up(
        "CREATE TABLE IF NOT EXISTS transcription_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_name TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            saved BOOLEAN NOT NULL DEFAULT 0,
            title TEXT NOT NULL,
            transcription_text TEXT NOT NULL
        );",
    ),
    M::up("ALTER TABLE transcription_history ADD COLUMN post_processed_text TEXT;"),
    M::up("ALTER TABLE transcription_history ADD COLUMN post_process_prompt TEXT;"),
    M::up("ALTER TABLE transcription_history ADD COLUMN post_process_requested BOOLEAN NOT NULL DEFAULT 0;"),
];

/// Nullable columns added outside [`MIGRATIONS`], with their SQL type; see
/// [`HistoryManager::apply_migrations`].
const ADDED_COLUMNS: &[(&str, &str)] = &[
    ("source_name", "TEXT"),
    ("language", "TEXT"),
    ("language_source", "TEXT"),
    ("cancelled", "BOOLEAN"),
    ("edited_from", "TEXT"),
    ("cloud_cleanup", "BOOLEAN"),
];

/// Cancelled takes kept at once, apart from `history_limit`. They are one-off
/// recordings the user may want to transcribe soon, not a log, so a small
/// number is enough and bounds how much audio a habit of cancelling can pile up.
const MAX_CANCELLED_ENTRIES: usize = 20;

/// Every column a [`HistoryEntry`] is read from.
const ENTRY_COLUMNS: &str = "id, file_name, timestamp, saved, title, transcription_text, \
    post_processed_text, post_process_prompt, post_process_requested, source_name, language, \
    language_source, cancelled, edited_from, cloud_cleanup";

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct PaginatedHistory {
    pub entries: Vec<HistoryEntry>,
    pub has_more: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(tag = "action")]
pub enum HistoryUpdatePayload {
    #[serde(rename = "added")]
    Added { entry: HistoryEntry },
    #[serde(rename = "updated")]
    Updated { entry: HistoryEntry },
    #[serde(rename = "deleted")]
    Deleted { id: i64 },
    #[serde(rename = "toggled")]
    Toggled { id: i64 },
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct HistoryEntry {
    pub id: i64,
    pub file_name: String,
    pub timestamp: i64,
    pub saved: bool,
    pub title: String,
    pub transcription_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    pub post_process_requested: bool,
    /// The name of the file this entry was transcribed from; `None` for a
    /// dictation.
    pub source_name: Option<String>,
    /// The language it was transcribed in, when known.
    pub language: Option<String>,
    /// How that language was chosen; `None` before it was recorded.
    pub language_source: Option<LanguageSource>,
    /// The take was cancelled while recording or transcribing. Its audio is
    /// kept so it can be transcribed on demand; a finished transcription
    /// clears this.
    pub cancelled: bool,
    /// The text before the user's first correction, so the page can show
    /// which words they changed; `None` for an entry never edited. A new
    /// transcription clears it.
    pub edited_from: Option<String>,
    /// The cleanup text came from the user's own cloud model, so the dictated
    /// text left this PC for that take.
    pub cloud_cleanup: bool,
}

pub struct HistoryManager {
    app_handle: AppHandle,
    recordings_dir: PathBuf,
    db_path: PathBuf,
}

/// A transcription's language as its two columns.
fn split_language(language: Option<LanguageDecision>) -> (Option<String>, Option<LanguageSource>) {
    match language {
        Some(decision) => (decision.language, Some(decision.source)),
        None => (None, None),
    }
}

/// The entry for a cancelled take: it keeps whatever text it had, is never
/// post-processed on its own, and is not a file.
fn cancelled_entry(
    file_name: String,
    timestamp: i64,
    transcription_text: String,
    post_process_requested: bool,
) -> HistoryEntry {
    HistoryEntry {
        id: 0,
        file_name,
        timestamp,
        saved: false,
        title: String::new(),
        transcription_text,
        post_processed_text: None,
        post_process_prompt: None,
        post_process_requested,
        source_name: None,
        language: None,
        language_source: None,
        cancelled: true,
        edited_from: None,
        cloud_cleanup: false,
    }
}

impl HistoryManager {
    pub fn new(app_handle: &AppHandle) -> Result<Self> {
        // Create recordings directory in app data dir
        let app_data_dir = crate::portable::app_data_dir(app_handle)?;
        let recordings_dir = app_data_dir.join("recordings");
        let db_path = app_data_dir.join("history.db");

        // Ensure recordings directory exists
        if !recordings_dir.exists() {
            fs::create_dir_all(&recordings_dir)?;
            debug!("Created recordings directory: {:?}", recordings_dir);
        }

        let manager = Self {
            app_handle: app_handle.clone(),
            recordings_dir,
            db_path,
        };

        // Initialize database and run migrations synchronously
        manager.init_database()?;

        Ok(manager)
    }

    fn init_database(&self) -> Result<()> {
        info!("Initializing database at {:?}", self.db_path);

        let mut conn = Connection::open(&self.db_path)?;

        // Handle migration from tauri-plugin-sql to rusqlite_migration
        // tauri-plugin-sql used _sqlx_migrations table, rusqlite_migration uses user_version pragma
        self.migrate_from_tauri_plugin_sql(&conn)?;

        // Validate migrations in debug builds
        #[cfg(debug_assertions)]
        Migrations::new(MIGRATIONS.to_vec())
            .validate()
            .expect("Invalid migrations");

        // Get current version before migration
        let version_before: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        debug!("Database version before migration: {}", version_before);

        Self::apply_migrations(&mut conn)?;

        // Get version after migration
        let version_after: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version_after > version_before {
            info!(
                "Database migrated from version {} to {}",
                version_before, version_after
            );
        } else {
            debug!("Database already at latest version {}", version_after);
        }

        Ok(())
    }

    /// Bring the schema up to date. A newer Handy's database opens as is:
    /// migrations only add columns, and every query names its columns.
    fn apply_migrations(conn: &mut Connection) -> Result<()> {
        match Migrations::new(MIGRATIONS.to_vec()).to_latest(conn) {
            Err(rusqlite_migration::Error::MigrationDefinition(
                MigrationDefinitionError::DatabaseTooFarAhead,
            )) => {
                warn!("history.db is from a newer version of Handy; opening it without migrating")
            }
            other => other?,
        }

        // Not a migration: a higher user_version makes released builds refuse
        // the database, while an extra nullable column is invisible to them.
        for (column, sql_type) in ADDED_COLUMNS {
            if !Self::has_column(conn, column)? {
                conn.execute(
                    &format!("ALTER TABLE transcription_history ADD COLUMN {column} {sql_type}"),
                    [],
                )?;
                info!("Added the {column} column to transcription history");
            }
        }

        Ok(())
    }

    fn has_column(conn: &Connection, name: &str) -> Result<bool> {
        Ok(conn.query_row(
            "SELECT COUNT(*) > 0 FROM pragma_table_info('transcription_history') WHERE name = ?1",
            [name],
            |row| row.get(0),
        )?)
    }

    /// Migrate from tauri-plugin-sql's migration tracking to rusqlite_migration's.
    /// tauri-plugin-sql used a _sqlx_migrations table, while rusqlite_migration uses
    /// SQLite's user_version pragma. This function checks if the old system was in use
    /// and sets the user_version accordingly so migrations don't re-run.
    fn migrate_from_tauri_plugin_sql(&self, conn: &Connection) -> Result<()> {
        // Check if the old _sqlx_migrations table exists
        let has_sqlx_migrations: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);

        if !has_sqlx_migrations {
            return Ok(());
        }

        // Check current user_version
        let current_version: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if current_version > 0 {
            // Already migrated to rusqlite_migration system
            return Ok(());
        }

        // Get the highest version from the old migrations table
        let old_version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if old_version > 0 {
            info!(
                "Migrating from tauri-plugin-sql (version {}) to rusqlite_migration",
                old_version
            );

            // Set user_version to match the old migration state
            conn.pragma_update(None, "user_version", old_version)?;

            // Optionally drop the old migrations table (keeping it doesn't hurt)
            // conn.execute("DROP TABLE IF EXISTS _sqlx_migrations", [])?;

            info!(
                "Migration tracking converted: user_version set to {}",
                old_version
            );
        }

        Ok(())
    }

    fn get_connection(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    fn map_history_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
        Ok(HistoryEntry {
            id: row.get("id")?,
            file_name: row.get("file_name")?,
            timestamp: row.get("timestamp")?,
            saved: row.get("saved")?,
            title: row.get("title")?,
            transcription_text: row.get("transcription_text")?,
            post_processed_text: row.get("post_processed_text")?,
            post_process_prompt: row.get("post_process_prompt")?,
            post_process_requested: row.get("post_process_requested")?,
            source_name: row.get("source_name")?,
            language: row.get("language")?,
            language_source: row
                .get::<_, Option<String>>("language_source")?
                .as_deref()
                .and_then(LanguageSource::parse),
            // NULL for every row written before the column existed.
            cancelled: row.get::<_, Option<bool>>("cancelled")?.unwrap_or(false),
            edited_from: row.get("edited_from")?,
            // NULL for every row written before the column existed.
            cloud_cleanup: row
                .get::<_, Option<bool>>("cloud_cleanup")?
                .unwrap_or(false),
        })
    }

    pub fn recordings_dir(&self) -> &std::path::Path {
        &self.recordings_dir
    }

    /// Save a new history entry to the database.
    /// The WAV file should already have been written to the recordings directory.
    pub fn save_entry(
        &self,
        file_name: String,
        transcription_text: String,
        post_process_requested: bool,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        cloud_cleanup: bool,
        language: Option<LanguageDecision>,
    ) -> Result<HistoryEntry> {
        let (language, language_source) = split_language(language);
        let entry = self.insert_entry(HistoryEntry {
            id: 0,
            file_name,
            timestamp: Utc::now().timestamp(),
            saved: false,
            title: String::new(),
            transcription_text,
            post_processed_text,
            post_process_prompt,
            post_process_requested,
            source_name: None,
            language,
            language_source,
            cancelled: false,
            edited_from: None,
            cloud_cleanup,
        })?;

        self.cleanup_old_entries()?;

        Ok(entry)
    }

    /// Save a take the user cancelled. Its audio stays in History so it can be
    /// transcribed later; `transcription_text` is whatever was already
    /// transcribed, usually empty. Nothing is pasted for it.
    pub fn save_cancelled_entry(
        &self,
        file_name: String,
        transcription_text: String,
        post_process_requested: bool,
    ) -> Result<HistoryEntry> {
        let entry = self.insert_entry(cancelled_entry(
            file_name,
            Utc::now().timestamp(),
            transcription_text,
            post_process_requested,
        ))?;

        self.cleanup_old_entries()?;

        Ok(entry)
    }

    /// Save the entry for a file whose audio is already at `file_name`.
    /// Retention never removes it (only deleting it does); never
    /// post-processed.
    pub fn save_file_entry(&self, file_name: String, source_name: String) -> Result<HistoryEntry> {
        self.save_recovered_entry(file_name, source_name, false, Utc::now().timestamp())
    }

    /// Like [`Self::save_file_entry`], for a take recovered after a forced
    /// close: it is dated when it was recorded, and keeps whether its shortcut
    /// asked for cleanup.
    pub fn save_recovered_entry(
        &self,
        file_name: String,
        source_name: String,
        post_process_requested: bool,
        timestamp: i64,
    ) -> Result<HistoryEntry> {
        self.insert_entry(HistoryEntry {
            id: 0,
            file_name,
            timestamp,
            saved: false,
            title: String::new(),
            transcription_text: String::new(),
            post_processed_text: None,
            post_process_prompt: None,
            post_process_requested,
            source_name: Some(source_name),
            language: None,
            language_source: None,
            cancelled: false,
            edited_from: None,
            cloud_cleanup: false,
        })
    }

    /// Whether an entry already owns the recording `file_name`.
    pub fn has_file_name(&self, file_name: &str) -> Result<bool> {
        Ok(self.get_connection()?.query_row(
            "SELECT COUNT(*) > 0 FROM transcription_history WHERE file_name = ?1",
            [file_name],
            |row| row.get(0),
        )?)
    }

    /// Insert `entry`, filling in its id and title, and announce it.
    fn insert_entry(&self, mut entry: HistoryEntry) -> Result<HistoryEntry> {
        entry.title = self.format_timestamp_title(entry.timestamp);

        let conn = self.get_connection()?;
        Self::insert_row(&conn, &mut entry)?;

        debug!("Saved history entry with id {}", entry.id);

        // Emit typed event for real-time frontend updates
        if let Err(e) = (HistoryUpdatePayload::Added {
            entry: entry.clone(),
        })
        .emit(&self.app_handle)
        {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(entry)
    }

    /// Insert `entry` as a row and set its id.
    fn insert_row(conn: &Connection, entry: &mut HistoryEntry) -> Result<()> {
        conn.execute(
            "INSERT INTO transcription_history (
                file_name,
                timestamp,
                saved,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested,
                source_name,
                language,
                language_source,
                cancelled,
                cloud_cleanup
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                &entry.file_name,
                entry.timestamp,
                entry.saved,
                &entry.title,
                &entry.transcription_text,
                &entry.post_processed_text,
                &entry.post_process_prompt,
                entry.post_process_requested,
                &entry.source_name,
                &entry.language,
                entry.language_source.map(LanguageSource::as_str),
                entry.cancelled,
                entry.cloud_cleanup,
            ],
        )?;
        entry.id = conn.last_insert_rowid();
        Ok(())
    }

    /// Update an existing history entry with new transcription results (used by retry).
    pub fn update_transcription(
        &self,
        id: i64,
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        cloud_cleanup: bool,
        language: Option<LanguageDecision>,
    ) -> Result<HistoryEntry> {
        let conn = self.get_connection()?;
        let entry = Self::write_transcription(
            &conn,
            id,
            transcription_text,
            post_processed_text,
            post_process_prompt,
            cloud_cleanup,
            language,
        )?;

        debug!("Updated transcription for history entry {}", id);

        if let Err(e) = (HistoryUpdatePayload::Updated {
            entry: entry.clone(),
        })
        .emit(&self.app_handle)
        {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(entry)
    }

    /// Store a finished transcription on entry `id`. A transcribed entry is
    /// no longer a cancelled one.
    fn write_transcription(
        conn: &Connection,
        id: i64,
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        cloud_cleanup: bool,
        language: Option<LanguageDecision>,
    ) -> Result<HistoryEntry> {
        let (language, language_source) = split_language(language);
        let updated = conn.execute(
            "UPDATE transcription_history
             SET transcription_text = ?1,
                 post_processed_text = ?2,
                 post_process_prompt = ?3,
                 language = ?4,
                 language_source = ?5,
                 timestamp = CASE WHEN COALESCE(cancelled, 0) = 1 THEN ?7 ELSE timestamp END,
                 cancelled = 0,
                 edited_from = NULL,
                 cloud_cleanup = ?8
             WHERE id = ?6",
            params![
                transcription_text,
                post_processed_text,
                post_process_prompt,
                language,
                language_source.map(LanguageSource::as_str),
                id,
                // A take transcribed late joins the dictations as the newest,
                // so the next dictation's retention does not prune it at once.
                Utc::now().timestamp(),
                cloud_cleanup
            ],
        )?;

        if updated == 0 {
            return Err(anyhow!("History entry {} not found", id));
        }

        Ok(conn.query_row(
            &format!("SELECT {ENTRY_COLUMNS} FROM transcription_history WHERE id = ?1"),
            params![id],
            Self::map_history_entry,
        )?)
    }

    /// Replace the text of entry `id` with what the user corrected it to, and
    /// announce it. Only the shown text changes: the audio, the language and
    /// the post-processing record stay as they were.
    pub fn edit_text(&self, id: i64, text: String) -> Result<HistoryEntry> {
        let conn = self.get_connection()?;
        let entry = Self::write_edited_text(&conn, id, text)?;

        if let Err(e) = (HistoryUpdatePayload::Updated {
            entry: entry.clone(),
        })
        .emit(&self.app_handle)
        {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(entry)
    }

    fn write_edited_text(conn: &Connection, id: i64, text: String) -> Result<HistoryEntry> {
        if text.trim().is_empty() {
            return Err(anyhow!("A History entry cannot be edited to nothing"));
        }
        let updated = conn.execute(
            // The first correction keeps the text it replaced; later ones
            // leave it, so the page always compares with what was dictated.
            "UPDATE transcription_history
             SET edited_from = COALESCE(edited_from, transcription_text),
                 transcription_text = ?1
             WHERE id = ?2",
            params![text, id],
        )?;
        if updated == 0 {
            return Err(anyhow!("History entry {} not found", id));
        }
        Ok(conn.query_row(
            &format!("SELECT {ENTRY_COLUMNS} FROM transcription_history WHERE id = ?1"),
            params![id],
            Self::map_history_entry,
        )?)
    }

    pub fn cleanup_old_entries(&self) -> Result<()> {
        let retention_period = crate::settings::get_recording_retention_period(&self.app_handle);

        match retention_period {
            crate::settings::RecordingRetentionPeriod::Never => {
                // Don't delete anything
                Ok(())
            }
            crate::settings::RecordingRetentionPeriod::PreserveLimit => {
                // Use the old count-based logic with history_limit
                let limit = crate::settings::get_history_limit(&self.app_handle);
                self.cleanup_by_count(limit)?;
                self.cleanup_cancelled()
            }
            _ => {
                // Use time-based logic
                self.cleanup_by_time(retention_period)?;
                self.cleanup_cancelled()
            }
        }
    }

    /// A meeting's system audio track lives beside its recording but has no
    /// entry of its own, so it goes with the recording.
    fn remove_system_track(&self, file_name: &str) {
        if !crate::managers::meeting::is_meeting_file(file_name) {
            return;
        }
        let track =
            self.get_audio_file_path(&crate::managers::meeting::system_track_file_name(file_name));
        if let Err(e) = fs::remove_file(&track) {
            if e.kind() != std::io::ErrorKind::NotFound {
                error!("Failed to delete system audio {}: {}", track.display(), e);
            }
        }
    }

    fn delete_entries_and_files(&self, entries: &[(i64, String)]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }

        let conn = self.get_connection()?;
        let mut deleted_count = 0;

        for (id, file_name) in entries {
            // Delete database entry
            conn.execute(
                "DELETE FROM transcription_history WHERE id = ?1",
                params![id],
            )?;

            // Delete WAV file
            let file_path = self.recordings_dir.join(file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete WAV file {}: {}", file_name, e);
                } else {
                    debug!("Deleted old WAV file: {}", file_name);
                    deleted_count += 1;
                }
            }
            self.remove_system_track(file_name);
        }

        Ok(deleted_count)
    }

    fn cleanup_by_count(&self, limit: usize) -> Result<()> {
        let conn = self.get_connection()?;

        let entries_to_delete = Self::entries_over_limit(&conn, limit, false)?;
        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!("Cleaned up {} old history entries by count", deleted_count);
        }

        Ok(())
    }

    /// Drops the oldest unsaved cancelled takes beyond `MAX_CANCELLED_ENTRIES`,
    /// with their audio. They have a cap of their own so a run of cancels never
    /// counts against `history_limit` and pushes real dictations out.
    fn cleanup_cancelled(&self) -> Result<()> {
        let conn = self.get_connection()?;

        let entries_to_delete = Self::entries_over_limit(&conn, MAX_CANCELLED_ENTRIES, true)?;
        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!("Cleaned up {} old cancelled recordings", deleted_count);
        }

        Ok(())
    }

    /// The unsaved entries beyond the newest `limit`, among cancelled takes
    /// (`cancelled`) or among dictations (not `cancelled`). Transcribed files
    /// are only ever deleted explicitly, and don't count.
    fn entries_over_limit(
        conn: &Connection,
        limit: usize,
        cancelled: bool,
    ) -> Result<Vec<(i64, String)>> {
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history
             WHERE saved = 0 AND source_name IS NULL AND COALESCE(cancelled, 0) = ?1
             ORDER BY timestamp DESC, id DESC",
        )?;

        let rows = stmt.query_map(params![cancelled], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries.split_off(limit.min(entries.len())))
    }

    fn cleanup_by_time(
        &self,
        retention_period: crate::settings::RecordingRetentionPeriod,
    ) -> Result<()> {
        let conn = self.get_connection()?;

        // Calculate cutoff timestamp (current time minus retention period)
        let now = Utc::now().timestamp();
        let cutoff_timestamp = match retention_period {
            crate::settings::RecordingRetentionPeriod::Days3 => now - (3 * 24 * 60 * 60), // 3 days in seconds
            crate::settings::RecordingRetentionPeriod::Weeks2 => now - (2 * 7 * 24 * 60 * 60), // 2 weeks in seconds
            crate::settings::RecordingRetentionPeriod::Months3 => now - (3 * 30 * 24 * 60 * 60), // 3 months in seconds (approximate)
            _ => unreachable!("Should not reach here"),
        };

        // Unsaved dictations older than the cutoff; transcribed files are only
        // ever deleted explicitly.
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history WHERE saved = 0 AND source_name IS NULL AND timestamp < ?1",
        )?;

        let rows = stmt.query_map(params![cutoff_timestamp], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries_to_delete: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries_to_delete.push(row?);
        }

        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!(
                "Cleaned up {} old history entries based on retention period",
                deleted_count
            );
        }

        Ok(())
    }

    pub async fn get_history_entries(
        &self,
        cursor: Option<i64>,
        limit: Option<usize>,
    ) -> Result<PaginatedHistory> {
        let conn = self.get_connection()?;
        let limit = limit.map(|l| l.min(100));

        let mut entries: Vec<HistoryEntry> = match (cursor, limit) {
            (Some(cursor_id), Some(lim)) => {
                let fetch_count = (lim + 1) as i64;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {ENTRY_COLUMNS}
                     FROM transcription_history
                     WHERE id < ?1
                     ORDER BY id DESC
                     LIMIT ?2"
                ))?;
                let result = stmt
                    .query_map(params![cursor_id, fetch_count], Self::map_history_entry)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                result
            }
            (None, Some(lim)) => {
                let fetch_count = (lim + 1) as i64;
                let mut stmt = conn.prepare(&format!(
                    "SELECT {ENTRY_COLUMNS}
                     FROM transcription_history
                     ORDER BY id DESC
                     LIMIT ?1"
                ))?;
                let result = stmt
                    .query_map(params![fetch_count], Self::map_history_entry)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                result
            }
            (_, None) => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {ENTRY_COLUMNS}
                     FROM transcription_history
                     ORDER BY id DESC"
                ))?;
                let result = stmt
                    .query_map([], Self::map_history_entry)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                result
            }
        };

        let has_more = limit.is_some_and(|lim| entries.len() > lim);
        if has_more {
            entries.pop();
        }

        Ok(PaginatedHistory { entries, has_more })
    }

    #[cfg(test)]
    fn get_latest_entry_with_conn(conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLUMNS}
             FROM transcription_history
             ORDER BY timestamp DESC
             LIMIT 1"
        ))?;

        let entry = stmt.query_row([], Self::map_history_entry).optional()?;
        Ok(entry)
    }

    /// Get the latest dictation with non-empty transcription text. Files are
    /// left out: a long file's transcript is never the "last transcript".
    pub fn get_latest_completed_entry(&self) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        Self::get_latest_completed_entry_with_conn(&conn)
    }

    fn get_latest_completed_entry_with_conn(conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLUMNS}
             FROM transcription_history
             WHERE transcription_text != '' AND source_name IS NULL
               AND COALESCE(cancelled, 0) = 0
             ORDER BY timestamp DESC
             LIMIT 1"
        ))?;

        let entry = stmt.query_row([], Self::map_history_entry).optional()?;
        Ok(entry)
    }

    pub async fn toggle_saved_status(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        // Get current saved status
        let current_saved: bool = conn.query_row(
            "SELECT saved FROM transcription_history WHERE id = ?1",
            params![id],
            |row| row.get("saved"),
        )?;

        let new_saved = !current_saved;

        conn.execute(
            "UPDATE transcription_history SET saved = ?1 WHERE id = ?2",
            params![new_saved, id],
        )?;

        debug!("Toggled saved status for entry {}: {}", id, new_saved);

        // Emit history updated event
        if let Err(e) = (HistoryUpdatePayload::Toggled { id }).emit(&self.app_handle) {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(())
    }

    pub fn get_audio_file_path(&self, file_name: &str) -> PathBuf {
        self.recordings_dir.join(file_name)
    }

    pub async fn get_entry_by_id(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {ENTRY_COLUMNS}
             FROM transcription_history
             WHERE id = ?1"
        ))?;

        let entry = stmt.query_row([id], Self::map_history_entry).optional()?;

        Ok(entry)
    }

    pub async fn delete_entry(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        // Get the entry to find the file name
        if let Some(entry) = self.get_entry_by_id(id).await? {
            // Delete the audio file first
            let file_path = self.get_audio_file_path(&entry.file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete audio file {}: {}", entry.file_name, e);
                    // Continue with database deletion even if file deletion fails
                }
            }
            self.remove_system_track(&entry.file_name);
        }

        // Delete from database
        conn.execute(
            "DELETE FROM transcription_history WHERE id = ?1",
            params![id],
        )?;

        debug!("Deleted history entry with id: {}", id);

        // Emit history updated event
        if let Err(e) = (HistoryUpdatePayload::Deleted { id }).emit(&self.app_handle) {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(())
    }

    fn format_timestamp_title(&self, timestamp: i64) -> String {
        if let Some(utc_datetime) = DateTime::from_timestamp(timestamp, 0) {
            // Convert UTC to local timezone
            let local_datetime = utc_datetime.with_timezone(&Local);
            local_datetime.format("%B %e, %Y - %l:%M%p").to_string()
        } else {
            format!("Recording {}", timestamp)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch(
            "CREATE TABLE transcription_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                saved BOOLEAN NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                transcription_text TEXT NOT NULL,
                post_processed_text TEXT,
                post_process_prompt TEXT,
                post_process_requested BOOLEAN NOT NULL DEFAULT 0,
                source_name TEXT,
                language TEXT,
                language_source TEXT,
                cancelled BOOLEAN,
                edited_from TEXT,
                cloud_cleanup BOOLEAN
            );",
        )
        .expect("create transcription_history table");
        conn
    }

    fn insert_entry(conn: &Connection, timestamp: i64, text: &str, post_processed: Option<&str>) {
        conn.execute(
            "INSERT INTO transcription_history (
                file_name,
                timestamp,
                saved,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                format!("handy-{}.wav", timestamp),
                timestamp,
                false,
                format!("Recording {}", timestamp),
                text,
                post_processed,
                Option::<String>::None,
                false,
            ],
        )
        .expect("insert history entry");
    }

    fn user_version(conn: &Connection) -> i32 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read user_version")
    }

    #[test]
    fn migrating_adds_columns_without_raising_the_version() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        HistoryManager::apply_migrations(&mut conn).expect("migrate");
        for (column, _) in ADDED_COLUMNS {
            assert!(HistoryManager::has_column(&conn, column).expect("read table info"));
        }
        assert_eq!(user_version(&conn), MIGRATIONS.len() as i32);

        // Opening it again changes nothing.
        HistoryManager::apply_migrations(&mut conn).expect("migrate again");
        assert_eq!(user_version(&conn), MIGRATIONS.len() as i32);
    }

    #[test]
    fn a_database_from_a_newer_handy_still_opens() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        HistoryManager::apply_migrations(&mut conn).expect("migrate");
        conn.execute(
            "ALTER TABLE transcription_history ADD COLUMN from_the_future TEXT",
            [],
        )
        .expect("add newer column");
        conn.pragma_update(None, "user_version", MIGRATIONS.len() as i32 + 3)
            .expect("set newer version");

        HistoryManager::apply_migrations(&mut conn).expect("open newer database");
        insert_entry(&conn, 100, "still works", None);
        let entry = HistoryManager::get_latest_entry_with_conn(&conn)
            .expect("fetch latest entry")
            .expect("entry exists");
        assert_eq!(entry.transcription_text, "still works");
    }

    #[test]
    fn reads_the_language_and_ignores_an_unknown_source() {
        let conn = setup_conn();
        let latest = |source: &str| {
            conn.execute(
                "INSERT INTO transcription_history (file_name, timestamp, title, transcription_text, language, language_source)
                 VALUES ('a.wav', (SELECT COUNT(*) FROM transcription_history), 'a', 'hallo', 'de', ?1)",
                [source],
            )
            .expect("insert entry");
            HistoryManager::get_latest_entry_with_conn(&conn)
                .unwrap()
                .unwrap()
        };
        let entry = latest("detected");
        assert_eq!(entry.language.as_deref(), Some("de"));
        assert_eq!(entry.language_source, Some(LanguageSource::Detected));
        assert_eq!(latest("from_the_future").language_source, None);
    }

    #[test]
    fn rows_from_before_the_cancelled_column_read_as_not_cancelled() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "old", None);
        let entry = HistoryManager::get_latest_entry_with_conn(&conn)
            .unwrap()
            .unwrap();
        assert!(!entry.cancelled);
    }

    #[test]
    fn a_cancelled_take_is_stored_with_its_audio_and_flag() {
        let conn = setup_conn();
        let mut entry = cancelled_entry("handy-7.wav".to_string(), 7, String::new(), false);
        HistoryManager::insert_row(&conn, &mut entry).expect("insert cancelled entry");

        let stored = HistoryManager::get_latest_entry_with_conn(&conn)
            .unwrap()
            .unwrap();
        assert!(stored.cancelled);
        assert_eq!(stored.file_name, "handy-7.wav");
        assert_eq!(stored.id, entry.id);
        // Nothing was transcribed, so there is nothing to paste or copy.
        assert!(stored.transcription_text.is_empty());
        assert!(stored.source_name.is_none());
    }

    #[test]
    fn a_take_cleaned_in_the_cloud_is_marked_and_a_retry_rewrites_the_mark() {
        let conn = setup_conn();
        let mut entry = cancelled_entry("handy-7.wav".to_string(), 7, String::new(), false);
        entry.cloud_cleanup = true;
        HistoryManager::insert_row(&conn, &mut entry).expect("insert entry");
        let stored = HistoryManager::get_latest_entry_with_conn(&conn)
            .unwrap()
            .unwrap();
        assert!(stored.cloud_cleanup);

        let retried = HistoryManager::write_transcription(
            &conn,
            entry.id,
            "again".to_string(),
            Some("Again.".to_string()),
            None,
            false,
            None,
        )
        .unwrap();
        assert!(!retried.cloud_cleanup, "the retry was cleaned locally");
    }

    #[test]
    fn a_database_from_before_the_cloud_mark_opens_with_no_mark() {
        // The table as it was before the column: migrations plus the older extras.
        let mut conn = Connection::open_in_memory().unwrap();
        Migrations::new(MIGRATIONS.to_vec())
            .to_latest(&mut conn)
            .unwrap();
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, title, transcription_text)
             VALUES ('a.wav', 1, 't', 'old take')",
            [],
        )
        .unwrap();
        HistoryManager::apply_migrations(&mut conn).unwrap();
        let old = HistoryManager::get_latest_entry_with_conn(&conn)
            .unwrap()
            .unwrap();
        assert!(!old.cloud_cleanup);
    }

    #[test]
    fn transcribing_a_cancelled_take_makes_it_an_ordinary_entry() {
        let conn = setup_conn();
        let mut entry = cancelled_entry("handy-7.wav".to_string(), 7, String::new(), false);
        HistoryManager::insert_row(&conn, &mut entry).expect("insert cancelled entry");

        let updated = HistoryManager::write_transcription(
            &conn,
            entry.id,
            "hello there".to_string(),
            None,
            None,
            false,
            None,
        )
        .expect("write transcription");
        assert!(!updated.cancelled);
        assert_eq!(updated.transcription_text, "hello there");
        // Old cancel time: it must not rank as the oldest dictation and be
        // pruned by the next one.
        assert!(updated.timestamp > 7);
    }

    #[test]
    fn editing_an_entry_changes_only_its_text() {
        let conn = setup_conn();
        insert_entry(&conn, 50, "tell Cersei", Some("Tell Cersei."));
        let id: i64 = conn
            .query_row("SELECT id FROM transcription_history", [], |r| r.get(0))
            .unwrap();

        let edited =
            HistoryManager::write_edited_text(&conn, id, "tell SirSay".to_string()).unwrap();
        assert_eq!(edited.transcription_text, "tell SirSay");
        assert_eq!(edited.timestamp, 50);
        assert_eq!(edited.post_processed_text.as_deref(), Some("Tell Cersei."));
        assert_eq!(edited.edited_from.as_deref(), Some("tell Cersei"));

        // A second correction still compares with what was dictated.
        let again =
            HistoryManager::write_edited_text(&conn, id, "tell SirSay now".to_string()).unwrap();
        assert_eq!(again.edited_from.as_deref(), Some("tell Cersei"));

        // A new transcription replaces the text, so the comparison ends.
        let retried = HistoryManager::write_transcription(
            &conn,
            id,
            "tell Sersei".to_string(),
            None,
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(retried.edited_from, None);

        assert!(HistoryManager::write_edited_text(&conn, id, "  ".to_string()).is_err());
        assert!(HistoryManager::write_edited_text(&conn, id + 1, "x".to_string()).is_err());
    }

    #[test]
    fn retrying_an_ordinary_entry_keeps_its_time() {
        let conn = setup_conn();
        insert_entry(&conn, 50, "first try", None);
        let id: i64 = conn
            .query_row("SELECT id FROM transcription_history", [], |r| r.get(0))
            .unwrap();

        let updated = HistoryManager::write_transcription(
            &conn,
            id,
            "second try".to_string(),
            None,
            None,
            false,
            None,
        )
        .expect("write transcription");
        assert_eq!(updated.timestamp, 50);
    }

    #[test]
    fn get_latest_entry_returns_none_when_empty() {
        let conn = setup_conn();
        let entry = HistoryManager::get_latest_entry_with_conn(&conn).expect("fetch latest entry");
        assert!(entry.is_none());
    }

    #[test]
    fn get_latest_entry_returns_newest_entry() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "first", None);
        insert_entry(&conn, 200, "second", Some("processed"));

        let entry = HistoryManager::get_latest_entry_with_conn(&conn)
            .expect("fetch latest entry")
            .expect("entry exists");

        assert_eq!(entry.timestamp, 200);
        assert_eq!(entry.transcription_text, "second");
        assert_eq!(entry.post_processed_text.as_deref(), Some("processed"));
    }

    #[test]
    fn get_latest_completed_entry_skips_empty_entries() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "completed", None);
        insert_entry(&conn, 200, "", None);

        let entry = HistoryManager::get_latest_completed_entry_with_conn(&conn)
            .expect("fetch latest completed entry")
            .expect("completed entry exists");

        assert_eq!(entry.timestamp, 100);
        assert_eq!(entry.transcription_text, "completed");
    }

    fn insert_cancelled(conn: &Connection, timestamp: i64) {
        let mut entry = cancelled_entry(
            format!("handy-{timestamp}.wav"),
            timestamp,
            String::new(),
            false,
        );
        HistoryManager::insert_row(conn, &mut entry).expect("insert cancelled entry");
    }

    #[test]
    fn cancelled_takes_never_count_toward_the_history_limit() {
        let conn = setup_conn();
        for ts in 1..=3 {
            insert_entry(&conn, ts, "dictated", None);
        }
        for ts in 100..130 {
            insert_cancelled(&conn, ts);
        }

        // Three dictations fit a limit of three, however many cancels follow.
        let over = HistoryManager::entries_over_limit(&conn, 3, false).unwrap();
        assert!(over.is_empty());
    }

    #[test]
    fn only_the_oldest_cancelled_takes_beyond_the_cap_are_pruned() {
        let conn = setup_conn();
        insert_entry(&conn, 1, "dictated", None);
        for ts in 100..(100 + MAX_CANCELLED_ENTRIES as i64 + 2) {
            insert_cancelled(&conn, ts);
        }

        let over = HistoryManager::entries_over_limit(&conn, MAX_CANCELLED_ENTRIES, true).unwrap();
        let names: Vec<&str> = over.iter().map(|(_, f)| f.as_str()).collect();
        assert_eq!(names, ["handy-101.wav", "handy-100.wav"]);
    }

    #[test]
    fn get_latest_completed_entry_skips_cancelled_takes() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "dictated", None);
        let mut cancelled =
            cancelled_entry("handy-200.wav".to_string(), 200, "partial".into(), false);
        HistoryManager::insert_row(&conn, &mut cancelled).expect("insert cancelled entry");

        let entry = HistoryManager::get_latest_completed_entry_with_conn(&conn)
            .expect("fetch latest completed entry")
            .expect("completed entry exists");

        assert_eq!(entry.transcription_text, "dictated");
    }

    #[test]
    fn get_latest_completed_entry_skips_files() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "dictated", None);
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text, source_name)
             VALUES ('handy-file-1.wav', 200, 1, 'file', 'from a file', 'talk.mp3')",
            [],
        )
        .expect("insert file entry");

        let entry = HistoryManager::get_latest_completed_entry_with_conn(&conn)
            .expect("fetch latest completed entry")
            .expect("completed entry exists");

        assert_eq!(entry.transcription_text, "dictated");
    }
}
