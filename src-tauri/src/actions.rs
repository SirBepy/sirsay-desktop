#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::apple_intelligence;
use crate::audio_feedback::{play_feedback_sound, play_feedback_sound_blocking, SoundType};
use crate::audio_toolkit::remove_em_dashes;
use crate::audio_toolkit::VadPolicy;
use crate::fix_last::FIX_LAST_BINDING_ID;
use crate::managers::audio::{recording_notice_code, AudioRecordingManager};
use crate::managers::history::HistoryManager;
use crate::managers::meeting::{MeetingManager, MEETING_BINDING_ID};
use crate::managers::model::ModelManager;
use crate::managers::transcription::policy::{live_decode, LiveDecode, ModelTraits};
use crate::managers::transcription::StreamWorkKind;
use crate::managers::transcription::{Transcription, TranscriptionManager};
use crate::notices::{self, Notice, NoticeCode, NoticeSource};
use crate::settings::{
    get_settings, AppSettings, OverlayStyle, PasteMethod, APPLE_INTELLIGENCE_PROVIDER_ID,
};
use crate::shortcut;
use crate::tray::{set_tray_state, TrayIconState};
use crate::utils::{
    self, show_processing_overlay, show_recording_overlay, show_transcribing_overlay,
};
use crate::voice_commands::{self, CommandSettings, TrailingCommand};
use crate::TranscriptionCoordinator;
use log::{debug, error, warn};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

/// How a dictation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptionOutcome {
    /// The text was typed.
    Typed,
    /// Nothing was heard, so nothing was typed.
    Empty,
    /// The microphone sent only digital silence (e.g. muted).
    Silent,
    /// Transcribing or pasting failed.
    Failed,
}

/// Emitted when a dictation finishes (not on cancel); onboarding uses it to measure speed.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct TranscriptionCompleteEvent {
    pub outcome: TranscriptionOutcome,
    pub audio_seconds: f64,
    pub wait_seconds: f64,
}

fn emit_transcription_complete(
    app: &AppHandle,
    outcome: TranscriptionOutcome,
    sample_count: usize,
    stop_time: Instant,
) {
    let event = TranscriptionCompleteEvent {
        outcome,
        audio_seconds: sample_count as f64
            / crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE as f64,
        wait_seconds: stop_time.elapsed().as_secs_f64(),
    };
    if let Err(e) = event.emit(app) {
        warn!("Failed to emit transcription complete: {e}");
    }
}

/// Nothing to type: `Silent` if the microphone sent only zeros, else `Empty`.
fn empty_outcome(input_silent: bool) -> TranscriptionOutcome {
    if input_silent {
        TranscriptionOutcome::Silent
    } else {
        TranscriptionOutcome::Empty
    }
}

/// Ends a dictation that has nothing to type. A microphone that sent only
/// digital silence (muted, or the wrong default device) gets a notice, so it
/// doesn't look like the model missed the speech (#1899).
fn finish_without_text(
    app: &AppHandle,
    input_silent: bool,
    sample_count: usize,
    stop_time: Instant,
) {
    if input_silent {
        warn!("The microphone sent only digital silence; nothing was transcribed");
        notices::raise(
            app,
            Notice::new(NoticeCode::MicrophoneSilent, NoticeSource::Dictation),
        );
    } else {
        utils::hide_recording_overlay(app);
    }
    set_tray_state(app, TrayIconState::Idle);
    emit_transcription_complete(app, empty_outcome(input_silent), sample_count, stop_time);
}

const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Deadline for the whole post-processing step, retries included. The HTTP
/// client only bounds connecting, so an endpoint that accepts the request and
/// never answers would otherwise hold the dictation until a proxy gives up.
const POST_PROCESS_TIMEOUT: Duration = Duration::from_secs(30);

/// How the cleanup step ended, for the per-dictation timing line.
fn cleanup_label(
    requested: bool,
    processed: &ProcessedTranscription,
    took: Duration,
) -> &'static str {
    if !requested {
        "off"
    } else if processed.cloud_cleanup {
        "cloud"
    } else if processed.post_processed_text.is_some() {
        "ran"
    } else if processed.post_process_failed {
        if took >= POST_PROCESS_TIMEOUT {
            "timeout"
        } else {
            "fallback"
        }
    } else {
        "skipped"
    }
}

/// One line per dictation with each stage in ms. Never carries the text or
/// the cleanup prompt, only counts and durations.
#[allow(clippy::too_many_arguments)]
fn format_timing_line(
    samples_ready: Duration,
    recognition: Duration,
    cleanup: Duration,
    cleanup_label: &str,
    paste: Duration,
    total: Duration,
    sample_count: usize,
    words: usize,
) -> String {
    format!(
        "Dictation timing: stop_to_samples={}ms recognition={}ms cleanup={}ms cleanup_result={} paste={}ms total={}ms audio={}ms words={}",
        samples_ready.as_millis(),
        recognition.as_millis(),
        cleanup.as_millis(),
        cleanup_label,
        paste.as_millis(),
        total.as_millis(),
        sample_count as u64 * 1000 / 16_000,
        words
    )
}

/// Bumped per recording session, so a late paste from an earlier session
/// doesn't reset the tray or hide the overlay of a newer one.
static RECORDING_SESSION: AtomicU64 = AtomicU64::new(0);

/// Drop guard that finishes the transcription pipeline, including immediate
/// model unloading on early exits.
struct FinishGuard(AppHandle, Arc<TranscriptionManager>);
impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.1.maybe_unload_immediately("transcription session");
        if let Some(c) = self.0.try_state::<TranscriptionCoordinator>() {
            c.notify_processing_finished();
        }
        // The pipeline just freed its large transient buffers (captured PCM,
        // WAV copy, engine scratch); hand the cached pages back to the OS so
        // they don't sit in malloc arenas until they get swapped out (#1792).
        crate::memory::trim_freed_memory();
    }
}

// Shortcut Action Trait
pub trait ShortcutAction: Send + Sync {
    fn start(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str);
    fn stop(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str);
}

// Transcribe Action
struct TranscribeAction {
    post_process: bool,
}

/// Field name for structured output JSON schema
const TRANSCRIPTION_FIELD: &str = "transcription";

/// Strip invisible Unicode characters that some LLMs may insert
fn strip_invisible_chars(s: &str) -> String {
    s.replace(['\u{200B}', '\u{200C}', '\u{200D}', '\u{FEFF}'], "")
}

/// Strip a leading `<think>...</think>` block. Some endpoints can't disable
/// reasoning, and some local servers put the reasoning text into `content`
/// instead of a separate field — without this the user would get the model's
/// chain of thought pasted along with the cleaned transcription.
fn strip_think_block(s: &str) -> &str {
    if let Some(rest) = s.trim_start().strip_prefix("<think>") {
        if let Some(end) = rest.find("</think>") {
            return rest[end + "</think>".len()..].trim_start();
        }
    }
    s
}

/// Build a system prompt from the user's prompt template.
/// Removes `${output}` placeholder since the transcription is sent as the user message.
fn build_system_prompt(prompt_template: &str) -> String {
    prompt_template.replace("${output}", "").trim().to_string()
}

/// Returns `true` when a transcription has no meaningful content to
/// post-process (empty or whitespace-only). Used to skip the post-processing
/// LLM call when nothing was actually transcribed, which would otherwise make
/// the model reply with an error message such as "you need to provide the
/// transcription".
fn is_blank_transcription(transcription: &str) -> bool {
    transcription.trim().is_empty()
}

fn non_blank_post_processed_text(text: String) -> Option<String> {
    if is_blank_transcription(&text) {
        warn!(
            "Post-processing returned an empty response. Falling back to original transcription."
        );
        None
    } else {
        Some(text)
    }
}

const NO_EM_DASHES_INSTRUCTION: &str =
    "Never write em dashes or spaced en dashes; use a comma or a hyphen.";

/// Prepended, because a prompt may end with the transcript itself.
fn with_dash_rule(prompt: String, allow_em_dashes: bool) -> String {
    if allow_em_dashes {
        prompt
    } else {
        format!("{NO_EM_DASHES_INSTRUCTION}\n\n{prompt}")
    }
}

/// Appends the glossary's names line, so the cleanup model keeps those
/// spellings. Added here in code, never to the saved prompt: the user's own
/// prompt text stays exactly theirs and is not logged.
fn with_names_line(prompt: String, glossary: &crate::glossary::Glossary) -> String {
    match glossary.names_line() {
        Some(line) => format!("{prompt}\n\n{line}"),
        None => prompt,
    }
}

/// Longest message that can go out without the cleanup model.
const SKIP_MAX_WORDS: usize = 8;

/// Words that mean there is something to clean: fillers, self-corrections and
/// lists. Shared with SirSay Mobile (its docs/cleanup-rules.md).
const NEEDS_CLEANUP: &[&str] = &[
    "um",
    "uh",
    "erm",
    "ah",
    "er",
    "like",
    "know",
    "mean",
    "no",
    "actually",
    "wait",
    "sorry",
    "scratch",
    "rather",
    "instead",
    "first",
    "firstly",
    "second",
    "third",
    "list",
    "lists",
    "number",
    "following",
    "todo",
    "todos",
    "items",
    "ovaj",
    "zapravo",
    "mislim",
    "ne",
    "prvo",
    "drugo",
];

static WORD_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\p{L}\p{N}']+").unwrap());

fn lowercase_words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    WORD_PATTERN
        .find_iter(&lower)
        .map(|word| word.as_str().to_string())
        .collect()
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| ('\u{2E80}'..='\u{D7FF}').contains(&c))
}

/// A short message with no filler, self-correction, list or stutter has nothing
/// for the model to change.
pub(crate) fn can_skip_cleanup(text: &str) -> bool {
    // CJK is written without spaces, so its words can't be counted this way.
    if has_cjk(text) {
        return false;
    }
    let words = lowercase_words(text);
    words.len() <= SKIP_MAX_WORDS
        && !words.iter().any(|w| NEEDS_CLEANUP.contains(&w.as_str()))
        && !words
            .windows(2)
            .any(|pair| pair[0] == pair[1] || (pair[0] == "to" && pair[1] == "do"))
}

/// The model replied to the transcript instead of cleaning it: far longer than
/// the input, or sharing almost no words with it.
pub(crate) fn looks_like_answer(input: &str, reply: &str) -> bool {
    if reply.chars().count() > input.chars().count() * 2 + 40 {
        return true;
    }
    // Punctuation splits a CJK run into words the input does not have.
    if has_cjk(input) {
        return false;
    }
    let input: HashSet<String> = lowercase_words(input).into_iter().collect();
    let reply = lowercase_words(reply);
    if input.is_empty() || reply.is_empty() {
        return false;
    }
    let shared = reply.iter().filter(|w| input.contains(*w)).count();
    shared * 2 < input.len().min(reply.len())
}

async fn complete_unless_cancelled<F, C>(operation: F, is_cancelled: C) -> Option<F::Output>
where
    F: Future,
    C: Fn() -> bool,
{
    tokio::pin!(operation);

    loop {
        if is_cancelled() {
            return None;
        }

        if let Ok(result) =
            tokio::time::timeout(CANCELLATION_POLL_INTERVAL, operation.as_mut()).await
        {
            return Some(result);
        }
    }
}

fn should_use_streaming_overlay(style: OverlayStyle, is_streaming: bool) -> bool {
    style == OverlayStyle::Live && is_streaming
}

/// What became of a transcription's post-processing.
#[derive(Debug, PartialEq, Eq)]
enum PostProcessOutcome {
    /// There was no speech to process.
    Skipped,
    Done(String),
    /// The user asked for it, but it couldn't run or produced nothing, so the
    /// transcript goes out as it is.
    Failed,
}

/// Loads a local cleanup model in the background so it is ready when the
/// recording ends. Failure only means the cleanup request loads it instead.
fn warm_up_post_processor(settings: AppSettings) {
    let Some(provider) = settings.active_post_process_provider().cloned() else {
        return;
    };
    let model = settings
        .post_process_models
        .get(&provider.id)
        .cloned()
        .unwrap_or_default();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::llm_client::warm_up_local_model(&provider, &model).await {
            debug!("{}", e);
        }
    });
}

/// The selected cleanup prompt with the dash rule and the names line added in
/// code, exactly as the local and the cloud cleanup both send it. The `Err` is
/// a log line that never carries the prompt.
fn cleanup_prompt(settings: &AppSettings) -> Result<String, String> {
    let Some(selected_prompt_id) = &settings.post_process_selected_prompt_id else {
        return Err("Post-processing skipped because no prompt is selected".to_string());
    };
    let Some(prompt) = settings
        .post_process_prompts
        .iter()
        .find(|prompt| &prompt.id == selected_prompt_id)
    else {
        return Err(format!(
            "Post-processing skipped because prompt '{selected_prompt_id}' was not found"
        ));
    };
    if prompt.prompt.trim().is_empty() {
        return Err("Post-processing skipped because the selected prompt is empty".to_string());
    }
    Ok(with_names_line(
        with_dash_rule(prompt.prompt.clone(), settings.allow_em_dashes),
        &settings.glossary,
    ))
}

async fn post_process_transcription(
    settings: &AppSettings,
    transcription: &str,
) -> PostProcessOutcome {
    if is_blank_transcription(transcription) {
        debug!("Post-processing skipped because the transcription is empty");
        return PostProcessOutcome::Skipped;
    }

    let provider = match settings.active_post_process_provider().cloned() {
        Some(provider) => provider,
        None => {
            debug!("Post-processing enabled but no provider is selected");
            return PostProcessOutcome::Failed;
        }
    };

    let model = settings
        .post_process_models
        .get(&provider.id)
        .cloned()
        .unwrap_or_default();

    if model.trim().is_empty() {
        debug!(
            "Post-processing skipped because provider '{}' has no model configured",
            provider.id
        );
        return PostProcessOutcome::Failed;
    }

    let prompt = match cleanup_prompt(settings) {
        Ok(prompt) => prompt,
        Err(why) => {
            debug!("{why}");
            return PostProcessOutcome::Failed;
        }
    };

    debug!(
        "Starting LLM post-processing with provider '{}' (model: {})",
        provider.id, model
    );

    let api_key = settings
        .post_process_api_keys
        .get(&provider.id)
        .cloned()
        .unwrap_or_default();

    // Ask these providers to skip reasoning/thinking — post-processing rarely
    // benefits from it and it adds seconds of latency. llm_client picks the
    // field the endpoint understands and retries without it if rejected.
    let disable_reasoning = matches!(provider.id.as_str(), "custom" | "openrouter");

    if provider.supports_structured_output {
        debug!("Using structured outputs for provider '{}'", provider.id);

        let system_prompt = build_system_prompt(&prompt);
        let user_content = transcription.to_string();

        // Handle Apple Intelligence separately since it uses native Swift APIs
        if provider.id == APPLE_INTELLIGENCE_PROVIDER_ID {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                if !apple_intelligence::check_apple_intelligence_availability() {
                    debug!(
                        "Apple Intelligence selected but not currently available on this device"
                    );
                    return PostProcessOutcome::Failed;
                }

                let token_limit = model.trim().parse::<i32>().unwrap_or(0);
                return match apple_intelligence::process_text_with_system_prompt(
                    &system_prompt,
                    &user_content,
                    token_limit,
                ) {
                    Ok(result) => {
                        if result.trim().is_empty() {
                            debug!("Apple Intelligence returned an empty response");
                            PostProcessOutcome::Failed
                        } else {
                            let result = strip_invisible_chars(&result);
                            debug!(
                                "Apple Intelligence post-processing succeeded. Output length: {} chars",
                                result.len()
                            );
                            PostProcessOutcome::Done(result)
                        }
                    }
                    Err(err) => {
                        error!("Apple Intelligence post-processing failed: {}", err);
                        PostProcessOutcome::Failed
                    }
                };
            }

            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            {
                debug!("Apple Intelligence provider selected on unsupported platform");
                return PostProcessOutcome::Failed;
            }
        }

        // Define JSON schema for transcription output
        let json_schema = serde_json::json!({
            "type": "object",
            "properties": {
                (TRANSCRIPTION_FIELD): {
                    "type": "string",
                    "description": "The cleaned and processed transcription text"
                }
            },
            "required": [TRANSCRIPTION_FIELD],
            "additionalProperties": false
        });

        match crate::llm_client::send_chat_completion_with_schema(
            &provider,
            api_key.clone(),
            &model,
            user_content,
            Some(system_prompt),
            Some(json_schema),
            disable_reasoning,
        )
        .await
        {
            Ok(Some(content)) => {
                // Parse the JSON response to extract the transcription field
                let content = strip_think_block(&content);
                match serde_json::from_str::<serde_json::Value>(content) {
                    Ok(json) => {
                        if let Some(transcription_value) =
                            json.get(TRANSCRIPTION_FIELD).and_then(|t| t.as_str())
                        {
                            let result = strip_invisible_chars(transcription_value);
                            debug!(
                                "Structured output post-processing succeeded for provider '{}'. Output length: {} chars",
                                provider.id,
                                result.len()
                            );
                            return PostProcessOutcome::Done(result);
                        } else {
                            error!("Structured output response missing 'transcription' field");
                            return PostProcessOutcome::Done(strip_invisible_chars(content));
                        }
                    }
                    Err(e) => {
                        error!(
                            "Failed to parse structured output JSON: {}. Returning raw content.",
                            e
                        );
                        return PostProcessOutcome::Done(strip_invisible_chars(content));
                    }
                }
            }
            Ok(None) => {
                error!("LLM API response has no content");
                return PostProcessOutcome::Failed;
            }
            Err(e) => {
                warn!(
                    "Structured output failed for provider '{}': {}. Falling back to legacy mode.",
                    provider.id, e
                );
                // Fall through to legacy mode below
            }
        }
    }

    // Legacy mode: Replace ${output} variable in the prompt with the actual text
    let processed_prompt = prompt.replace("${output}", transcription);
    debug!("Processed prompt length: {} chars", processed_prompt.len());

    match crate::llm_client::send_chat_completion(
        &provider,
        api_key,
        &model,
        processed_prompt,
        disable_reasoning,
    )
    .await
    {
        Ok(Some(content)) => {
            let content = strip_invisible_chars(strip_think_block(&content));
            debug!(
                "LLM post-processing succeeded for provider '{}'. Output length: {} chars",
                provider.id,
                content.len()
            );
            PostProcessOutcome::Done(content)
        }
        Ok(None) => {
            error!("LLM API response has no content");
            PostProcessOutcome::Failed
        }
        Err(e) => {
            error!(
                "LLM post-processing failed for provider '{}': {}. Falling back to original transcription.",
                provider.id,
                e
            );
            PostProcessOutcome::Failed
        }
    }
}

pub(crate) struct ProcessedTranscription {
    pub final_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    /// `final_text` is the bare transcript because post-processing failed.
    pub post_process_failed: bool,
    /// The cleanup text came from the cloud model, not the local one.
    pub cloud_cleanup: bool,
}

/// History is copied from (its tab and the tray), so what it keeps follows the
/// dash setting too.
pub(crate) fn history_text(settings: &AppSettings, transcription: String) -> String {
    if settings.allow_em_dashes {
        transcription
    } else {
        remove_em_dashes(&transcription)
    }
}

fn command_settings(settings: &AppSettings) -> CommandSettings {
    CommandSettings {
        line_breaks: settings.voice_line_breaks,
        press_enter: settings.voice_press_enter,
        press_send: settings.voice_press_send,
    }
}

/// The key to press once the text is pasted, if the dictation asked for one
/// and pressing it would not double up or land nowhere: not when the paste did
/// not arrive, when nothing was pasted at all (paste method None), or when
/// auto-submit already presses Enter after every paste.
fn follow_up_command(
    spoken: Option<TrailingCommand>,
    settings: &AppSettings,
    pasted: bool,
) -> Option<TrailingCommand> {
    spoken.filter(|_| pasted && !settings.auto_submit && settings.paste_method != PasteMethod::None)
}

/// A cancel while still recording keeps the audio only past this length
/// (0.5 s at 16 kHz): a cancel this soon after starting is a mis-press, and
/// History should not fill up with empty takes.
const MIN_KEPT_CANCELLED_SAMPLES: usize = 8_000;

fn should_keep_cancelled(sample_count: usize) -> bool {
    sample_count >= MIN_KEPT_CANCELLED_SAMPLES
}

/// A new recording's file name, never one handed out before in this run. The
/// name is the unix second, so a cancel and the take right after it, inside one
/// second, would otherwise overwrite each other's audio.
fn new_recording_file_name() -> String {
    use std::sync::atomic::AtomicI64;
    static LAST_SECOND: AtomicI64 = AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp();
    let mut last = LAST_SECOND.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST_SECOND.compare_exchange(last, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return format!("handy-{}.wav", next),
            Err(seen) => last = seen,
        }
    }
}

/// Records a take the user cancelled in History, with the audio saved beside
/// it, so it can be transcribed later. Nothing is pasted for it. `text` is
/// whatever was already transcribed. Runs off the calling thread: a cancel
/// comes from the overlay or a shortcut, which must not wait on disk.
pub(crate) fn keep_cancelled_recording(
    app: &AppHandle,
    samples: Vec<f32>,
    text: String,
    spool: Option<std::path::PathBuf>,
) {
    if !should_keep_cancelled(samples.len()) {
        debug!(
            "Cancelled recording of {} samples is too short to keep",
            samples.len()
        );
        settle_empty_spool(spool.as_deref());
        return;
    }
    let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());
    let text = history_text(&get_settings(app), text);
    tauri::async_runtime::spawn_blocking(move || {
        let file_name = new_recording_file_name();
        let wav_path = hm.recordings_dir().join(&file_name);
        let saved = crate::audio_toolkit::save_wav_file(&wav_path, &samples)
            .and_then(|()| crate::audio_toolkit::verify_wav_file(&wav_path, samples.len()));
        if let Err(e) = saved {
            error!("Failed to keep the cancelled recording: {}", e);
            return;
        }
        match hm.save_cancelled_entry(file_name, text, false) {
            Ok(_) => settle_spool(spool.as_deref()),
            Err(e) => error!("Failed to save the cancelled recording to History: {}", e),
        }
    });
}

/// For a take that came back without audio: its spool goes only if it is
/// empty too; otherwise the recorder failed and the spool is the take.
fn settle_empty_spool(spool: Option<&std::path::Path>) {
    if let Some(spool) = spool {
        crate::managers::spool::settle_empty(spool);
    }
}

/// Removes a take's spool once the take is in History. Until then the spool
/// is what a crash recovers.
fn settle_spool(spool: Option<&std::path::Path>) {
    if let Some(spool) = spool {
        crate::managers::spool::settle(spool);
    }
}

/// Records a cancelled take whose audio is already saved as `file_name`.
fn keep_saved_cancelled_recording(
    hm: &HistoryManager,
    wav_saved: bool,
    file_name: String,
    text: String,
    post_process_requested: bool,
    spool: Option<&std::path::Path>,
) {
    if !wav_saved {
        return;
    }
    match hm.save_cancelled_entry(file_name, text, post_process_requested) {
        Ok(_) => settle_spool(spool),
        Err(e) => error!("Failed to save the cancelled recording to History: {}", e),
    }
}

pub(crate) async fn process_transcription_output(
    app: &AppHandle,
    transcription: &str,
    filtered: bool,
    post_process: bool,
) -> ProcessedTranscription {
    clean_up(&get_settings(app), transcription, filtered, post_process).await
}

/// [`process_transcription_output`] on explicit settings, without the app handle.
pub(crate) async fn clean_up(
    settings: &AppSettings,
    transcription: &str,
    filtered: bool,
    post_process: bool,
) -> ProcessedTranscription {
    clean_up_with(
        settings,
        &crate::cloud_cleanup::OsKeyStore,
        crate::cloud_cleanup::CLOUD_TIMEOUT,
        transcription,
        filtered,
        post_process,
    )
    .await
}

/// A reply that's blank once cleaned, or that answers the transcript instead
/// of cleaning it, is no better than none.
fn vet_cleanup(transcription: &str, text: String) -> PostProcessOutcome {
    match non_blank_post_processed_text(text) {
        Some(text) if !looks_like_answer(transcription, &text) => PostProcessOutcome::Done(text),
        Some(_) => {
            warn!("Post-processing answered the transcript; pasting the original");
            PostProcessOutcome::Failed
        }
        None => PostProcessOutcome::Failed,
    }
}

/// The configured (local) cleanup, bounded by [`POST_PROCESS_TIMEOUT`].
async fn local_cleanup(settings: &AppSettings, transcription: &str) -> PostProcessOutcome {
    match tokio::time::timeout(
        POST_PROCESS_TIMEOUT,
        post_process_transcription(settings, transcription),
    )
    .await
    {
        Ok(PostProcessOutcome::Done(text)) => vet_cleanup(transcription, text),
        Ok(outcome) => outcome,
        Err(_) => {
            warn!(
                "Post-processing timed out after {:?}; pasting the original transcription",
                POST_PROCESS_TIMEOUT
            );
            PostProcessOutcome::Failed
        }
    }
}

/// The cleaned text from the cloud model, or `None` when the cloud is off, has
/// no key, failed, timed out or gave an unusable reply. Logs the kind of
/// failure, never the text, the prompt or the key.
async fn try_cloud_cleanup(
    settings: &AppSettings,
    keys: &dyn crate::cloud_cleanup::KeyStore,
    timeout: Duration,
    transcription: &str,
) -> Option<String> {
    // Checked first: with the setting off nothing is read or sent.
    if !crate::cloud_cleanup::is_active(settings) {
        return None;
    }
    let Some(key) = crate::cloud_cleanup::stored_key(keys) else {
        warn!("Cloud cleanup is on but no API key is saved; using the local cleanup");
        return None;
    };
    let prompt = match cleanup_prompt(settings) {
        Ok(prompt) => prompt,
        Err(why) => {
            debug!("{why}");
            return None;
        }
    };
    match crate::cloud_cleanup::request(settings, &key, &prompt, transcription, timeout).await {
        Ok(reply) => {
            let reply = strip_invisible_chars(strip_think_block(&reply));
            match vet_cleanup(transcription, reply) {
                PostProcessOutcome::Done(text) => Some(text),
                _ => {
                    warn!("Cloud cleanup gave no usable text; using the local cleanup");
                    None
                }
            }
        }
        Err(failure) => {
            warn!("Cloud cleanup failed ({failure:?}); using the local cleanup");
            None
        }
    }
}

/// [`clean_up`] with the key store and the cloud's time limit given.
pub(crate) async fn clean_up_with(
    settings: &AppSettings,
    keys: &dyn crate::cloud_cleanup::KeyStore,
    cloud_timeout: Duration,
    transcription: &str,
    filtered: bool,
    post_process: bool,
) -> ProcessedTranscription {
    let mut final_text = transcription.to_string();
    let mut post_processed_text: Option<String> = None;
    let mut post_process_prompt: Option<String> = None;
    let mut post_process_failed = false;

    let mut cloud_cleanup = false;

    if post_process && (filtered || !can_skip_cleanup(transcription)) {
        // The cloud, when the user turned it on, gets the first try; whatever
        // goes wrong there, the local cleanup still runs, so a dictation is
        // never lost to a bad key or a slow network.
        let outcome = match try_cloud_cleanup(settings, keys, cloud_timeout, transcription).await {
            Some(text) => {
                cloud_cleanup = true;
                PostProcessOutcome::Done(text)
            }
            None => local_cleanup(settings, transcription).await,
        };
        match outcome {
            PostProcessOutcome::Skipped => {}
            PostProcessOutcome::Failed => post_process_failed = true,
            PostProcessOutcome::Done(processed_text) => {
                post_processed_text = Some(processed_text.clone());
                final_text = processed_text;

                if let Some(prompt_id) = &settings.post_process_selected_prompt_id {
                    if let Some(prompt) = settings
                        .post_process_prompts
                        .iter()
                        .find(|prompt| &prompt.id == prompt_id)
                    {
                        post_process_prompt = Some(prompt.prompt.clone());
                    }
                }
            }
        }
    }

    // The cleanup model may have respelled a name back to what it heard, so
    // the glossary runs again on its output. Without cleanup the text already
    // had it applied, and a second pass could only chain rules.
    if let Some(text) = &post_processed_text {
        let text = settings.glossary.apply(text);
        final_text = text.clone();
        post_processed_text = Some(text);
    }

    if !settings.allow_em_dashes {
        final_text = remove_em_dashes(&final_text);
        post_processed_text = post_processed_text.map(|text| remove_em_dashes(&text));
    }

    ProcessedTranscription {
        final_text,
        post_processed_text,
        post_process_prompt,
        post_process_failed,
        cloud_cleanup,
    }
}

impl ShortcutAction for TranscribeAction {
    fn start(&self, app: &AppHandle, binding_id: &str, _shortcut_str: &str) {
        let start_time = Instant::now();
        debug!("TranscribeAction::start called for binding: {}", binding_id);

        // Load model in the background
        let tm = app.state::<Arc<TranscriptionManager>>();
        let rm = app.state::<Arc<AudioRecordingManager>>();

        // Load ASR model and VAD model in parallel
        let kickoff_started = Instant::now();
        // An empty selection has nothing to load; the check below says so.
        let selected_model = get_settings(app).selected_model;
        let load_started = !selected_model.is_empty() && tm.initiate_model_load(true);
        let rm_clone = Arc::clone(&rm);
        std::thread::spawn(move || {
            if let Err(e) = rm_clone.preload_vad() {
                debug!("VAD pre-load failed: {}", e);
            }
        });
        if self.post_process {
            warm_up_post_processor(get_settings(app));
        }
        let kickoff_elapsed = kickoff_started.elapsed();

        // Don't open the mic if nothing can transcribe the recording. A load
        // started above reports its own failure; one already running doesn't.
        if !tm.is_model_loaded() {
            if selected_model.is_empty() {
                warn!("Not starting recording: no model is selected");
                tm.raise_no_model_selected();
                return;
            }
            if let Err(e) = app
                .state::<Arc<ModelManager>>()
                .get_model_path(&selected_model)
            {
                warn!("Not starting recording: no model can transcribe it ({})", e);
                if !load_started {
                    tm.raise_model_load_failed(&selected_model, &e);
                }
                return;
            }
        }

        let binding_id = binding_id.to_string();
        RECORDING_SESSION.fetch_add(1, Ordering::SeqCst);
        let tray_started = Instant::now();
        set_tray_state(app, TrayIconState::Recording);
        let tray_elapsed = tray_started.elapsed();

        // Get the microphone mode to determine audio feedback timing
        let plan_started = Instant::now();
        let settings = get_settings(app);
        let is_always_on = settings.always_on_microphone;

        let selected_model_info = app
            .state::<Arc<ModelManager>>()
            .get_model_info(&settings.selected_model);

        // Use the app-facing model capability as the single pre-recording source
        // for live streaming decisions. Unknown support is represented as false
        // until the model registry is updated by discovery or runtime load.
        let model_supports_streaming = selected_model_info
            .as_ref()
            .map(|m| m.supports_streaming)
            .unwrap_or(false);
        let vad_policy = if !settings.vad_enabled {
            VadPolicy::Disabled
        } else if model_supports_streaming {
            VadPolicy::Streaming
        } else {
            VadPolicy::Offline
        };
        // Before the model loads, whether it keeps its accuracy on long audio
        // is unknown, so assume not: the worker decides again with the loaded
        // model, and a wrong guess costs only an idle worker.
        let expected_model = ModelTraits {
            streaming: model_supports_streaming,
            long_form: false,
        };
        if live_decode(expected_model, settings.long_form_chunking) != LiveDecode::None {
            tm.start_stream();
        }
        let plan_elapsed = plan_started.elapsed();

        // Sizing the overlay follows the same advertised capability. A model that
        // doesn't stream (or whose capability is not known yet) gets the compact
        // pill instead of an oversized transparent live window.
        let overlay_started = Instant::now();
        match settings.overlay_style {
            OverlayStyle::Live if model_supports_streaming => utils::show_streaming_overlay(app),
            OverlayStyle::Live | OverlayStyle::Minimal => show_recording_overlay(app),
            OverlayStyle::None => {} // show_overlay_state no-ops on None anyway
        }
        // Everything above runs before capture can begin, so each span here is
        // added keypress->capture latency.
        debug!(
            "start-path pre-recording steps: model_kickoff={:?} tray={:?} settings+stream_plan={:?} overlay={:?}",
            kickoff_elapsed,
            tray_elapsed,
            plan_elapsed,
            overlay_started.elapsed()
        );
        debug!("Microphone mode - always_on: {}", is_always_on);

        let mut recording_error: Option<anyhow::Error> = None;
        let recording_start_time = Instant::now();
        match rm.try_start_recording(&binding_id, vad_policy) {
            Ok(readiness) => {
                debug!(
                    "Recording request accepted in {:?}; waiting for first microphone samples",
                    recording_start_time.elapsed()
                );
                let generation = readiness.generation();
                let app_clone = app.clone();
                let rm_clone = Arc::clone(&rm);
                std::thread::spawn(move || {
                    if !readiness.wait() {
                        debug!("Microphone readiness wait ended without receiving samples");
                        return;
                    }

                    // Development-only preview hook for evaluating the brief
                    // arming animation on hardware that normally starts too fast
                    // to make it visible.
                    #[cfg(debug_assertions)]
                    if let Ok(delay_ms) = std::env::var("HANDY_DEBUG_MIC_READY_DELAY_MS")
                        .unwrap_or_default()
                        .parse::<u64>()
                    {
                        let delay_ms = delay_ms.min(10_000);
                        if delay_ms > 0 {
                            debug!("Delaying microphone-ready cue by {delay_ms}ms for UI preview");
                            std::thread::sleep(Duration::from_millis(delay_ms));
                        }
                    }

                    if !rm_clone.is_recording_readiness_current(generation) {
                        debug!("Microphone became ready for an inactive recording");
                        return;
                    }

                    debug!("Microphone is receiving samples; recording is ready");
                    utils::emit_recording_ready(&app_clone);

                    // The start chime is a readiness cue, so it must follow the
                    // first real input callback rather than Stream::play() or a
                    // fixed delay. The helper returns immediately when feedback
                    // is disabled; mute still follows the same readiness point.
                    if rm_clone.is_recording_readiness_current(generation) {
                        play_feedback_sound_blocking(&app_clone, SoundType::Start);
                    }
                    if rm_clone.is_recording_readiness_current(generation) {
                        rm_clone.apply_mute();
                    }
                });
            }
            Err(e) => {
                debug!("Failed to start recording: {}", e);
                recording_error = Some(e);
            }
        }

        if recording_error.is_none() {
            // Dynamically register the cancel shortcut in a separate task to avoid deadlock
            shortcut::register_cancel_shortcut(app);
        } else {
            // Starting failed (for example due to blocked microphone permissions).
            // Revert UI state so we don't stay stuck in the recording overlay.
            tm.cancel_stream();
            set_tray_state(app, TrayIconState::Idle);
            if let Some(err) = recording_error {
                notices::raise(
                    app,
                    Notice::new(recording_notice_code(&err), NoticeSource::Dictation)
                        .with_detail(format!("{err:#}")),
                );
            }
        }

        debug!(
            "TranscribeAction::start completed in {:?}",
            start_time.elapsed()
        );
    }

    fn stop(&self, app: &AppHandle, binding_id: &str, _shortcut_str: &str) {
        // Prevent a slow microphone from emitting a ready event or start chime
        // after the user has already requested stop.
        app.state::<Arc<AudioRecordingManager>>()
            .invalidate_recording_readiness();

        // Unregister the cancel shortcut when transcription stops
        shortcut::unregister_cancel_shortcut(app);

        let stop_time = Instant::now();
        debug!("TranscribeAction::stop called for binding: {}", binding_id);

        let ah = app.clone();
        let rm = Arc::clone(&app.state::<Arc<AudioRecordingManager>>());
        let tm = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
        let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());

        set_tray_state(app, TrayIconState::Transcribing);
        // Stop should give immediate visual feedback. Live streaming can keep
        // the larger panel, but it still switches from listening to a working
        // spinner while the stream finalizes. Non-streaming paths use the
        // compact transcribing pill (None no-ops in show_*).
        let style = get_settings(app).overlay_style;
        // Capture this before finalizing the stream so every later working state
        // targets the same overlay that was shown for this transcription.
        let use_streaming_overlay = should_use_streaming_overlay(style, tm.is_streaming());
        if use_streaming_overlay {
            tm.emit_stream_working(StreamWorkKind::Transcribing);
        } else {
            show_transcribing_overlay(app);
        }

        // Unmute before playing audio feedback so the stop sound is audible
        rm.remove_mute();

        // Play audio feedback for recording stop
        play_feedback_sound(app, SoundType::Stop);

        let binding_id = binding_id.to_string(); // Clone binding_id for the async task
        let post_process = self.post_process;
        let cancel_generation = rm.cancel_generation();

        tauri::async_runtime::spawn(async move {
            let _guard = FinishGuard(ah.clone(), Arc::clone(&tm));
            debug!(
                "Starting async transcription task for binding: {}",
                binding_id
            );

            let stop_recording_time = Instant::now();
            if let Some((samples, spool)) = rm.stop_recording(&binding_id, cancel_generation) {
                // Read now: by the time transcribing ends, another take may
                // have replaced it.
                let input_silent = rm.last_input_silent();
                let samples_ready_time = stop_recording_time.elapsed();
                debug!(
                    "Recording stopped and samples retrieved in {:?}, sample count: {}",
                    stop_recording_time.elapsed(),
                    samples.len()
                );

                if rm.was_cancelled_since(cancel_generation) {
                    debug!("Transcription operation cancelled after recording stop");
                    tm.cancel_stream();
                    // The audio is the one thing the cancel must not lose.
                    keep_cancelled_recording(&ah, samples, String::new(), spool);
                    utils::hide_recording_overlay(&ah);
                    set_tray_state(&ah, TrayIconState::Idle);
                    return;
                }

                if samples.is_empty() {
                    debug!("Recording produced no audio samples; skipping persistence");
                    settle_empty_spool(spool.as_deref());
                    // Tear down any streaming worker so its channel doesn't leak
                    // and block the next start_stream.
                    tm.cancel_stream();
                    finish_without_text(&ah, input_silent, 0, stop_time);
                } else {
                    // Save WAV concurrently with transcription
                    let sample_count = samples.len();
                    let file_name = new_recording_file_name();
                    let wav_path = hm.recordings_dir().join(&file_name);
                    let wav_path_for_verify = wav_path.clone();
                    let samples_for_wav = samples.clone();
                    let wav_handle = tauri::async_runtime::spawn_blocking(move || {
                        crate::audio_toolkit::save_wav_file(&wav_path, &samples_for_wav)
                    });

                    // Transcribe concurrently with WAV save: the live decode's
                    // result when it has one (all audio was already fed to it),
                    // otherwise a batch run of the samples. A cancel is surfaced
                    // as an error, so it never starts a batch run.
                    let transcription_time = Instant::now();
                    let transcription_result = tm.transcribe_recording(samples);

                    // Await WAV save and verify
                    let wav_saved = match wav_handle.await {
                        Ok(Ok(())) => {
                            match crate::audio_toolkit::verify_wav_file(
                                &wav_path_for_verify,
                                sample_count,
                            ) {
                                Ok(()) => true,
                                Err(e) => {
                                    error!("WAV verification failed: {}", e);
                                    false
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            error!("Failed to save WAV file: {}", e);
                            false
                        }
                        Err(e) => {
                            error!("WAV save task panicked: {}", e);
                            false
                        }
                    };

                    if rm.was_cancelled_since(cancel_generation) {
                        debug!("Transcription operation cancelled before output handling");
                        let text = transcription_result.map(|t| t.text).unwrap_or_default();
                        keep_saved_cancelled_recording(
                            &hm,
                            wav_saved,
                            file_name,
                            text,
                            post_process,
                            spool.as_deref(),
                        );
                        utils::hide_recording_overlay(&ah);
                        set_tray_state(&ah, TrayIconState::Idle);
                        return;
                    }

                    match transcription_result {
                        Ok(Transcription {
                            text: transcription,
                            filtered,
                            language,
                        }) => {
                            let recognition_time = transcription_time.elapsed();
                            debug!(
                                "Transcription completed in {:?}: '{}'",
                                recognition_time,
                                utils::redact_text(&transcription)
                            );
                            let cleanup_start = Instant::now();

                            if post_process {
                                if use_streaming_overlay {
                                    tm.emit_stream_working(StreamWorkKind::Polishing);
                                } else {
                                    show_processing_overlay(&ah);
                                }
                            }
                            let Some(processed) = complete_unless_cancelled(
                                process_transcription_output(
                                    &ah,
                                    &transcription,
                                    filtered,
                                    post_process,
                                ),
                                || rm.was_cancelled_since(cancel_generation),
                            )
                            .await
                            else {
                                debug!("Transcription operation cancelled during output handling");
                                keep_saved_cancelled_recording(
                                    &hm,
                                    wav_saved,
                                    file_name,
                                    transcription,
                                    post_process,
                                    spool.as_deref(),
                                );
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            };

                            let cleanup_time = cleanup_start.elapsed();
                            let cleanup_result =
                                cleanup_label(post_process, &processed, cleanup_time);
                            if rm.was_cancelled_since(cancel_generation) {
                                debug!("Transcription operation cancelled before paste");
                                keep_saved_cancelled_recording(
                                    &hm,
                                    wav_saved,
                                    file_name,
                                    transcription,
                                    post_process,
                                    spool.as_deref(),
                                );
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            }

                            // Save to history if WAV was saved
                            if wav_saved {
                                match hm.save_entry(
                                    file_name,
                                    history_text(&get_settings(&ah), transcription),
                                    post_process,
                                    processed.post_processed_text.clone(),
                                    processed.post_process_prompt.clone(),
                                    processed.cloud_cleanup,
                                    language,
                                ) {
                                    Ok(_) => settle_spool(spool.as_deref()),
                                    Err(err) => error!("Failed to save history entry: {}", err),
                                }
                            }

                            // Spoken commands and snippets only change what gets
                            // pasted; history above keeps the text as produced.
                            let parsed = voice_commands::apply(
                                &processed.final_text,
                                command_settings(&get_settings(&ah)),
                            );
                            let spoken = parsed.command;
                            let expanded =
                                crate::commands::snippets::expand_for_dictation(&ah, parsed.text);

                            // The user's hook sees the text as it will be pasted.
                            let Some(final_text) = complete_unless_cancelled(
                                crate::transcription_hook::apply(&ah, expanded),
                                || rm.was_cancelled_since(cancel_generation),
                            )
                            .await
                            else {
                                debug!("Transcription operation cancelled during hook");
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            };

                            // "press send" on its own leaves no text, but is still
                            // an instruction to press the key.
                            if final_text.is_empty() && spoken.is_none() {
                                finish_without_text(&ah, input_silent, sample_count, stop_time);
                            } else {
                                let words = final_text.split_whitespace().count();
                                let ah_clone = ah.clone();
                                let paste_time = Instant::now();
                                let post_process_failed = processed.post_process_failed;
                                let rm_for_paste = Arc::clone(&rm);
                                // Taken before the paste thread exists, and so
                                // before the next session can start.
                                let session = RECORDING_SESSION.load(Ordering::SeqCst);
                                // Off the main thread: paste sleeps between steps, and a
                                // paste into Handy's own windows needs the main thread free.
                                std::thread::Builder::new()
                                    .name("paste".into())
                                    .spawn(move || {
                                        if rm_for_paste.was_cancelled_since(cancel_generation) {
                                            debug!(
                                                "Transcription operation cancelled before paste"
                                            );
                                            utils::hide_recording_overlay(&ah_clone);
                                            set_tray_state(&ah_clone, TrayIconState::Idle);
                                            return;
                                        }

                                        // A new session may have taken over the
                                        // UI while this paste ran.
                                        let owns_ui =
                                            || RECORDING_SESSION.load(Ordering::SeqCst) == session;
                                        let pasted = if final_text.is_empty() {
                                            Ok(utils::PasteOutcome::Pasted)
                                        } else {
                                            utils::paste(final_text, ah_clone.clone())
                                        };
                                        let (outcome, notice) = match pasted {
                                            Ok(utils::PasteOutcome::Pasted) => {
                                                debug!(
                                                    "Text pasted successfully in {:?}",
                                                    paste_time.elapsed()
                                                );
                                                // Leave a newer session's notice alone.
                                                if owns_ui() {
                                                    notices::clear(
                                                        &ah_clone,
                                                        NoticeSource::Dictation,
                                                    );
                                                }
                                                let notice = post_process_failed.then(|| {
                                                    Notice::new(
                                                        NoticeCode::PostProcessFailed,
                                                        NoticeSource::Dictation,
                                                    )
                                                });
                                                (TranscriptionOutcome::Typed, notice)
                                            }
                                            Ok(utils::PasteOutcome::Blocked) => (
                                                TranscriptionOutcome::Failed,
                                                Some(Notice::new(
                                                    NoticeCode::PasteBlockedElevated,
                                                    NoticeSource::Dictation,
                                                )),
                                            ),
                                            Err(e) => {
                                                error!("Failed to paste transcription: {}", e);
                                                (
                                                    TranscriptionOutcome::Failed,
                                                    Some(Notice::new(
                                                        NoticeCode::PasteFailed,
                                                        NoticeSource::Dictation,
                                                    )),
                                                )
                                            }
                                        };
                                        log::info!(
                                            "{}",
                                            format_timing_line(
                                                samples_ready_time,
                                                recognition_time,
                                                cleanup_time,
                                                cleanup_result,
                                                paste_time.elapsed(),
                                                stop_time.elapsed(),
                                                sample_count,
                                                words,
                                            )
                                        );
                                        let follow_up = follow_up_command(
                                            spoken,
                                            &get_settings(&ah_clone),
                                            outcome == TranscriptionOutcome::Typed,
                                        );
                                        // The wait before a send takes the overlay
                                        // for its cancel button, so a notice for
                                        // this dictation stays in the tray and
                                        // footer instead.
                                        let sending = follow_up == Some(TrailingCommand::PressSend);
                                        // Registered before the cancel button shows, so
                                        // a click on it always finds a countdown. Not
                                        // when a newer recording owns the UI: its cancel
                                        // must not be taken by this send, which then
                                        // does not go ahead.
                                        let countdown = (sending && owns_ui())
                                            .then(crate::send_countdown::begin);
                                        match (owns_ui(), notice) {
                                            (true, notice) if sending => {
                                                if let Some(notice) = notice {
                                                    notices::raise_without_overlay(
                                                        &ah_clone, notice,
                                                    );
                                                }
                                                utils::show_sending_overlay(&ah_clone);
                                            }
                                            (true, Some(notice)) => {
                                                notices::raise(&ah_clone, notice)
                                            }
                                            (true, None) => {
                                                utils::hide_recording_overlay(&ah_clone)
                                            }
                                            (false, Some(notice)) => {
                                                notices::raise_without_overlay(&ah_clone, notice)
                                            }
                                            (false, None) => {}
                                        }
                                        if owns_ui() {
                                            set_tray_state(&ah_clone, TrayIconState::Idle);
                                        }
                                        emit_transcription_complete(
                                            &ah_clone,
                                            outcome,
                                            sample_count,
                                            stop_time,
                                        );
                                        match follow_up {
                                            Some(TrailingCommand::PressEnter) => {
                                                if let Err(e) = utils::press_enter(&ah_clone) {
                                                    warn!("Spoken press enter failed: {e}");
                                                }
                                            }
                                            Some(TrailingCommand::PressSend) => {
                                                let go = countdown.is_some_and(|countdown| {
                                                    crate::send_countdown::wait_to_send(
                                                        countdown,
                                                        || !owns_ui(),
                                                    )
                                                });
                                                // A newer session may own the overlay by now.
                                                if owns_ui() {
                                                    utils::hide_recording_overlay(&ah_clone);
                                                }
                                                if go {
                                                    if let Err(e) = utils::press_enter(&ah_clone) {
                                                        warn!("Spoken press send failed: {e}");
                                                    }
                                                }
                                            }
                                            None => {}
                                        }
                                    })
                                    .map(|_| ())
                                    .unwrap_or_else(|e| {
                                        error!("Failed to start the paste thread: {:?}", e);
                                        utils::hide_recording_overlay(&ah);
                                        set_tray_state(&ah, TrayIconState::Idle);
                                        emit_transcription_complete(
                                            &ah,
                                            TranscriptionOutcome::Failed,
                                            sample_count,
                                            stop_time,
                                        );
                                    });
                            }
                        }
                        Err(err) => {
                            if rm.was_cancelled_since(cancel_generation) {
                                debug!(
                                    "Transcription operation cancelled after transcription error"
                                );
                                keep_saved_cancelled_recording(
                                    &hm,
                                    wav_saved,
                                    file_name,
                                    String::new(),
                                    post_process,
                                    spool.as_deref(),
                                );
                                utils::hide_recording_overlay(&ah);
                                set_tray_state(&ah, TrayIconState::Idle);
                                return;
                            }

                            error!("Transcription failed: {}", err);
                            notices::raise(
                                &ah,
                                Notice::new(
                                    NoticeCode::TranscriptionFailed,
                                    NoticeSource::Dictation,
                                )
                                .with_detail(err.to_string()),
                            );
                            // Save entry with empty text so user can retry
                            if wav_saved {
                                match hm.save_entry(
                                    file_name,
                                    String::new(),
                                    post_process,
                                    None,
                                    None,
                                    false,
                                    None,
                                ) {
                                    Ok(_) => settle_spool(spool.as_deref()),
                                    Err(save_err) => {
                                        error!("Failed to save failed history entry: {}", save_err)
                                    }
                                }
                            }
                            set_tray_state(&ah, TrayIconState::Idle);
                            emit_transcription_complete(
                                &ah,
                                TranscriptionOutcome::Failed,
                                sample_count,
                                stop_time,
                            );
                        }
                    }
                }
            } else {
                debug!("No samples retrieved from recording stop");
                // Tear down any streaming worker so its channel doesn't leak.
                tm.cancel_stream();
                utils::hide_recording_overlay(&ah);
                set_tray_state(&ah, TrayIconState::Idle);
                if !rm.was_cancelled_since(cancel_generation) {
                    emit_transcription_complete(&ah, TranscriptionOutcome::Empty, 0, stop_time);
                }
            }
        });

        debug!(
            "TranscribeAction::stop completed in {:?}",
            stop_time.elapsed()
        );
    }
}

// Cancel Action
struct CancelAction;

impl ShortcutAction for CancelAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        utils::cancel_current_operation(app);
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        // Nothing to do on stop for cancel
    }
}

// Meeting Action: one press starts a meeting, the next stops it. Never pastes.
struct MeetingAction;

impl ShortcutAction for MeetingAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        let manager = Arc::clone(&app.state::<Arc<MeetingManager>>());
        let app = app.clone();
        // Opening the microphone and closing the file take a moment; the
        // shortcut thread must not wait for them.
        std::thread::spawn(move || {
            if let Err(e) = manager.toggle() {
                warn!("Meeting shortcut failed: {e:#}");
                notices::raise(
                    &app,
                    Notice::new(recording_notice_code(&e), NoticeSource::Dictation)
                        .with_detail(format!("{e:#}")),
                );
            }
        });
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        // The key release does nothing: the next press stops the meeting.
    }
}

// Fix Last Action: a press opens the correction window. The release does
// nothing, so any key or button that sends a press works, like Meeting.
struct FixLastAction;

impl ShortcutAction for FixLastAction {
    fn start(&self, app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {
        let app = app.clone();
        // Building a window waits on the main thread, which the shortcut
        // thread must not.
        std::thread::spawn(move || crate::fix_last::open(&app));
    }

    fn stop(&self, _app: &AppHandle, _binding_id: &str, _shortcut_str: &str) {}
}

// Test Action
struct TestAction;

impl ShortcutAction for TestAction {
    fn start(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str) {
        log::info!(
            "Shortcut ID '{}': Started - {} (App: {})", // Changed "Pressed" to "Started" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
    }

    fn stop(&self, app: &AppHandle, binding_id: &str, shortcut_str: &str) {
        log::info!(
            "Shortcut ID '{}': Stopped - {} (App: {})", // Changed "Released" to "Stopped" for consistency
            binding_id,
            shortcut_str,
            app.package_info().name
        );
    }
}

// Static Action Map
pub static ACTION_MAP: Lazy<HashMap<String, Arc<dyn ShortcutAction>>> = Lazy::new(|| {
    let mut map = HashMap::new();
    map.insert(
        "transcribe".to_string(),
        Arc::new(TranscribeAction {
            post_process: false,
        }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "transcribe_with_post_process".to_string(),
        Arc::new(TranscribeAction { post_process: true }) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        MEETING_BINDING_ID.to_string(),
        Arc::new(MeetingAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        FIX_LAST_BINDING_ID.to_string(),
        Arc::new(FixLastAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "cancel".to_string(),
        Arc::new(CancelAction) as Arc<dyn ShortcutAction>,
    );
    map.insert(
        "test".to_string(),
        Arc::new(TestAction) as Arc<dyn ShortcutAction>,
    );
    map
});

#[cfg(test)]
mod tests {
    use super::{
        clean_up, clean_up_with, complete_unless_cancelled, is_blank_transcription,
        non_blank_post_processed_text, post_process_transcription, should_use_streaming_overlay,
        strip_invisible_chars, strip_think_block, with_names_line, PostProcessOutcome,
    };
    use super::{new_recording_file_name, should_keep_cancelled, MIN_KEPT_CANCELLED_SAMPLES};
    use crate::glossary::{Glossary, GlossaryEntry, GlossarySource};
    use crate::settings::{get_default_settings, AppSettings, OverlayStyle};
    use std::collections::HashSet;
    use std::future;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    /// Settings that run unstructured post-processing against `base_url`.
    fn post_process_settings(base_url: &str) -> AppSettings {
        let mut settings = get_default_settings();
        let provider = settings
            .post_process_providers
            .iter_mut()
            .find(|provider| provider.id == settings.post_process_provider_id)
            .expect("the default provider exists");
        provider.base_url = base_url.to_string();
        provider.supports_structured_output = false;
        let provider_id = provider.id.clone();
        settings
            .post_process_models
            .insert(provider_id, "model".to_string());
        settings.post_process_selected_prompt_id =
            settings.post_process_prompts.first().map(|p| p.id.clone());
        settings
    }

    /// Answers one chat completion request with `body`, and returns its URL.
    fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 8192];
            let _ = stream.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        format!("http://{address}")
    }

    fn run_post_process(settings: &AppSettings, transcription: &str) -> PostProcessOutcome {
        tauri::async_runtime::block_on(post_process_transcription(settings, transcription))
    }

    #[test]
    fn a_mis_press_cancel_is_not_kept_but_a_real_take_is() {
        assert!(!should_keep_cancelled(0));
        assert!(!should_keep_cancelled(MIN_KEPT_CANCELLED_SAMPLES - 1));
        assert!(should_keep_cancelled(MIN_KEPT_CANCELLED_SAMPLES));
    }

    #[test]
    fn two_takes_in_one_second_never_share_a_file_name() {
        let names: HashSet<String> = (0..50).map(|_| new_recording_file_name()).collect();
        assert_eq!(names.len(), 50);
    }

    #[test]
    fn blank_speech_is_skipped_but_missing_setup_failed() {
        let settings = post_process_settings("http://127.0.0.1:1");
        assert_eq!(
            run_post_process(&settings, "  "),
            PostProcessOutcome::Skipped
        );

        let mut settings = post_process_settings("http://127.0.0.1:1");
        settings.post_process_models.clear();
        assert_eq!(
            run_post_process(&settings, "hello"),
            PostProcessOutcome::Failed
        );
    }

    #[test]
    fn a_post_processing_reply_is_done() {
        let url = serve_once(r#"{"choices":[{"message":{"content":"polished"}}]}"#);
        assert_eq!(
            run_post_process(&post_process_settings(&url), "hello"),
            PostProcessOutcome::Done("polished".to_string())
        );
    }

    fn sirsay_glossary() -> Glossary {
        Glossary {
            entries: vec![GlossaryEntry {
                write: "SirSay".to_string(),
                heard: vec!["Cersei".to_string()],
                source: GlossarySource::Learned,
            }],
            ..Default::default()
        }
    }

    /// Like [`serve_once`], and hands back the request it received.
    fn serve_capturing(body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 8192];
            // Headers and body can arrive in separate reads.
            loop {
                let text = String::from_utf8_lossy(&request).to_lowercase();
                let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    head.split("\r\n")
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .and_then(|n| n.trim().parse::<usize>().ok())
                        .is_some_and(|n| body.len() >= n)
                });
                if complete {
                    break;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = sent.send(String::from_utf8_lossy(&request).into_owned());
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        (format!("http://{address}"), received)
    }

    #[test]
    fn the_names_line_is_added_in_code_and_the_prompt_is_untouched() {
        assert_eq!(
            with_names_line("Clean".into(), &Glossary::default()),
            "Clean"
        );
        let prompt = "My own prompt.\n${output}".to_string();
        let with_names = with_names_line(prompt.clone(), &sirsay_glossary());
        assert!(with_names.starts_with(&prompt));
        assert!(with_names.ends_with("exactly like this when they come up: SirSay."));
    }

    #[test]
    fn the_cleanup_request_carries_the_names_line() {
        let (url, received) =
            serve_capturing(r#"{"choices":[{"message":{"content":"polished"}}]}"#);
        let mut settings = post_process_settings(&url);
        settings.glossary = sirsay_glossary();
        assert_eq!(
            run_post_process(&settings, "hello"),
            PostProcessOutcome::Done("polished".to_string())
        );
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(request.contains("SirSay"), "{request}");
    }

    #[test]
    fn the_glossary_runs_again_on_what_the_cleanup_model_wrote() {
        let url = serve_once(r#"{"choices":[{"message":{"content":"Tell Cersei about it."}}]}"#);
        let mut settings = post_process_settings(&url);
        settings.glossary = sirsay_glossary();
        let processed = tauri::async_runtime::block_on(clean_up(
            &settings,
            "um tell sir say about it",
            true,
            true,
        ));
        assert_eq!(processed.final_text, "Tell SirSay about it.");
        assert_eq!(
            processed.post_processed_text.as_deref(),
            Some("Tell SirSay about it.")
        );
    }

    #[test]
    fn a_post_processing_reply_with_no_content_failed() {
        let url = serve_once(r#"{"choices":[]}"#);
        assert_eq!(
            run_post_process(&post_process_settings(&url), "hello"),
            PostProcessOutcome::Failed
        );
    }

    #[test]
    fn a_short_clean_message_never_reaches_the_model() {
        // Nothing listens here, so a request would end in a failure.
        let settings = post_process_settings("http://127.0.0.1:1");
        let processed = tauri::async_runtime::block_on(clean_up(
            &settings,
            "Sounds good, see you tomorrow.",
            false,
            true,
        ));
        assert_eq!(processed.final_text, "Sounds good, see you tomorrow.");
        assert!(!processed.post_process_failed);
    }

    #[test]
    fn a_reply_that_answers_is_rejected() {
        let url =
            serve_once(r#"{"choices":[{"message":{"content":"Sure, I am happy to help you."}}]}"#);
        let processed = tauri::async_runtime::block_on(clean_up(
            &post_process_settings(&url),
            "Can you not hear me?",
            true,
            true,
        ));
        assert_eq!(processed.final_text, "Can you not hear me?");
        assert!(processed.post_process_failed);
    }

    #[test]
    fn punctuated_cjk_is_not_mistaken_for_an_answer() {
        assert!(!super::looks_like_answer(
            "今天天气很好我们去公园吧",
            "今天天气很好，我们去公园吧。"
        ));
    }

    #[test]
    fn allowing_em_dashes_leaves_text_and_prompt_alone() {
        let mut settings = post_process_settings("http://127.0.0.1:1");
        let text = "It works \u{2014} mostly.";
        let run = |settings: &crate::settings::AppSettings| {
            tauri::async_runtime::block_on(clean_up(settings, text, false, false)).final_text
        };
        assert_eq!(run(&settings), "It works, mostly.");
        assert_eq!(
            super::history_text(&settings, text.into()),
            "It works, mostly."
        );
        assert!(super::with_dash_rule("Clean".into(), false).starts_with("Never write em dashes"));

        settings.allow_em_dashes = true;
        assert_eq!(run(&settings), text);
        assert_eq!(super::history_text(&settings, text.into()), text);
        assert_eq!(super::with_dash_rule("Clean".into(), true), "Clean");
    }

    #[test]
    fn blank_transcription_is_detected() {
        assert!(is_blank_transcription(""));
        assert!(is_blank_transcription("   "));
        assert!(is_blank_transcription("\t\n  \r\n"));
    }

    #[test]
    fn non_blank_transcription_is_kept() {
        assert!(!is_blank_transcription("hello"));
        assert!(!is_blank_transcription("  hello  "));
    }

    #[test]
    fn timing_line_has_every_stage_and_no_text() {
        let line = super::format_timing_line(
            Duration::from_millis(12),
            Duration::from_millis(900),
            Duration::from_millis(2500),
            "ran",
            Duration::from_millis(40),
            Duration::from_millis(3600),
            32_000,
            7,
        );
        assert_eq!(
            line,
            "Dictation timing: stop_to_samples=12ms recognition=900ms cleanup=2500ms cleanup_result=ran paste=40ms total=3600ms audio=2000ms words=7"
        );
    }

    #[test]
    fn cleanup_label_tells_timeout_from_fallback() {
        let failed = super::ProcessedTranscription {
            final_text: String::new(),
            post_processed_text: None,
            post_process_prompt: None,
            post_process_failed: true,
            cloud_cleanup: false,
        };
        assert_eq!(
            super::cleanup_label(true, &failed, Duration::from_secs(30)),
            "timeout"
        );
        assert_eq!(
            super::cleanup_label(true, &failed, Duration::from_secs(2)),
            "fallback"
        );
        assert_eq!(super::cleanup_label(false, &failed, Duration::ZERO), "off");
    }

    #[test]
    fn fix_last_has_a_default_key_and_an_action() {
        let defaults = get_default_settings();
        let binding = defaults
            .bindings
            .get(super::FIX_LAST_BINDING_ID)
            .expect("the fix shortcut is in the defaults, so older settings gain it");
        assert!(!binding.current_binding.is_empty());
        // Another binding must not take the same key.
        for other in defaults.bindings.values().filter(|b| b.id != binding.id) {
            assert_ne!(other.current_binding, binding.current_binding);
        }
        assert!(super::ACTION_MAP.contains_key(super::FIX_LAST_BINDING_ID));
    }

    #[test]
    fn blank_post_processed_text_is_rejected() {
        for text in ["", "   ", "\t\n\r\n", "\u{00A0}\u{2003}"] {
            assert_eq!(non_blank_post_processed_text(text.to_string()), None);
        }
    }

    #[test]
    fn cleaned_empty_post_processed_text_is_rejected() {
        for text in [
            "\u{200B}\u{200C}\u{200D}\u{FEFF}",
            "<think>reasoning only</think>",
            "<think>reasoning only</think>\n\u{200B} ",
        ] {
            let text = strip_invisible_chars(strip_think_block(text));
            assert_eq!(non_blank_post_processed_text(text), None);
        }
    }

    #[test]
    fn non_blank_post_processed_text_is_preserved() {
        for text in ["Cleaned text.", "  정리된 문장입니다.\n", "0"] {
            assert_eq!(
                non_blank_post_processed_text(text.to_string()),
                Some(text.to_string())
            );
        }
    }

    #[test]
    fn completed_operation_returns_its_output() {
        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::ready("done"),
            || false,
        ));

        assert_eq!(result, Some("done"));
    }

    #[test]
    fn pending_operation_stops_after_cancellation() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_thread = Arc::clone(&cancelled);
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            cancelled_for_thread.store(true, Ordering::Release);
        });

        let result = tauri::async_runtime::block_on(complete_unless_cancelled(
            future::pending::<()>(),
            || cancelled.load(Ordering::Acquire),
        ));

        cancel_thread.join().unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn leading_think_block_is_stripped() {
        assert_eq!(
            strip_think_block("<think>pondering...</think>Cleaned text."),
            "Cleaned text."
        );
        assert_eq!(
            strip_think_block("  \n<think>multi\nline</think>\n  Cleaned text."),
            "Cleaned text."
        );
    }

    #[test]
    fn content_without_think_block_is_unchanged() {
        assert_eq!(strip_think_block("Cleaned text."), "Cleaned text.");
        assert_eq!(
            strip_think_block("Mentions <think> mid-sentence."),
            "Mentions <think> mid-sentence."
        );
        // Unclosed block: leave untouched rather than guess
        assert_eq!(
            strip_think_block("<think>never closed"),
            "<think>never closed"
        );
    }

    #[test]
    fn live_overlay_uses_streaming_states_only_for_streaming_models() {
        assert!(should_use_streaming_overlay(OverlayStyle::Live, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::Live, false));
        assert!(!should_use_streaming_overlay(OverlayStyle::Minimal, true));
        assert!(!should_use_streaming_overlay(OverlayStyle::None, true));
    }

    #[test]
    fn a_spoken_key_follows_only_a_paste_that_arrived_and_never_doubles_auto_submit() {
        use super::{follow_up_command, TrailingCommand};
        use crate::settings::PasteMethod;

        let mut settings = get_default_settings();
        settings.paste_method = PasteMethod::CtrlV;
        let send = Some(TrailingCommand::PressSend);

        assert_eq!(follow_up_command(send, &settings, true), send);
        assert_eq!(follow_up_command(None, &settings, true), None);
        // The paste did not arrive: nothing to send.
        assert_eq!(follow_up_command(send, &settings, false), None);
        // Nothing was pasted at all.
        settings.paste_method = PasteMethod::None;
        assert_eq!(follow_up_command(send, &settings, true), None);
        // Auto-submit already presses Enter after every paste.
        settings.paste_method = PasteMethod::CtrlV;
        settings.auto_submit = true;
        assert_eq!(follow_up_command(send, &settings, true), None);
    }

    // ---- cloud cleanup ----

    use crate::cloud_cleanup::test_support::MemoryKeys;
    use crate::cloud_cleanup::CloudCleanupProvider;

    /// A fake key, obviously not real.
    const FAKE_KEY: &str = "FAKE-not-a-real-key-0000";
    const SPOKEN: &str = "um tell me the plan";
    const CLEANED: &str = "Tell me the plan.";

    /// Answers one request with `status` and a chat completion saying `content`.
    fn serve_status(status: u16, content: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 8192];
            let _ = stream.read(&mut request);
            let body = format!(r#"{{"choices":[{{"message":{{"content":"{content}"}}}}]}}"#);
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        });
        format!("http://{address}")
    }

    /// Takes the connection and never answers.
    fn serve_silent() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let held = listener.accept();
            thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        format!("http://{address}")
    }

    /// Settings with the local cleanup at `local_url` and the cloud at `cloud_url`.
    fn cloud_cleanup_settings(local_url: &str, cloud_url: &str, enabled: bool) -> AppSettings {
        let mut settings = post_process_settings(local_url);
        settings.cloud_cleanup_enabled = enabled;
        settings.cloud_cleanup_provider = CloudCleanupProvider::OpenaiCompatible;
        settings.cloud_cleanup_base_url = cloud_url.to_string();
        settings.cloud_cleanup_model = "fake-model".to_string();
        settings
    }

    fn clean_with(
        settings: &AppSettings,
        keys: &MemoryKeys,
        cloud_timeout: Duration,
    ) -> super::ProcessedTranscription {
        tauri::async_runtime::block_on(clean_up_with(
            settings,
            keys,
            cloud_timeout,
            SPOKEN,
            true,
            true,
        ))
    }

    /// Whether anything connected to the listener.
    fn was_contacted(listener: &TcpListener) -> bool {
        listener.set_nonblocking(true).unwrap();
        listener.accept().is_ok()
    }

    #[test]
    fn a_cloud_reply_is_the_cleanup_and_is_flagged() {
        let cloud = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings("http://127.0.0.1:1", &cloud, true);
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_secs(5),
        );
        assert!(processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED);
        assert!(!processed.post_process_failed);
    }

    #[test]
    fn with_the_setting_off_nothing_is_sent_and_the_key_is_not_read() {
        let cloud = TcpListener::bind("127.0.0.1:0").unwrap();
        let cloud_url = format!("http://{}", cloud.local_addr().unwrap());
        let local = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings(&local, &cloud_url, false);
        let keys = MemoryKeys::with(FAKE_KEY);
        let processed = clean_with(&settings, &keys, Duration::from_secs(5));
        assert!(!processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED, "the local cleanup ran");
        assert!(!was_contacted(&cloud));
        assert_eq!(*keys.reads.lock().unwrap(), 0);
    }

    #[test]
    fn a_default_install_never_contacts_a_cloud() {
        let defaults = get_default_settings();
        assert!(!defaults.cloud_cleanup_enabled);
        let local = serve_status(200, CLEANED);
        let mut settings = post_process_settings(&local);
        // Leftover cloud fields from an earlier try, setting still off.
        settings.cloud_cleanup_base_url = "http://127.0.0.1:1".to_string();
        settings.cloud_cleanup_model = "fake-model".to_string();
        let keys = MemoryKeys::with(FAKE_KEY);
        let processed = clean_with(&settings, &keys, Duration::from_secs(5));
        assert!(!processed.cloud_cleanup);
        assert_eq!(*keys.reads.lock().unwrap(), 0);
    }

    #[test]
    fn a_rejected_key_falls_back_to_the_local_cleanup() {
        let cloud = serve_status(401, "no");
        let local = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings(&local, &cloud, true);
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_secs(5),
        );
        assert!(!processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED);
        assert!(!processed.post_process_failed);
    }

    #[test]
    fn a_cloud_that_does_not_answer_in_time_falls_back_to_the_local_cleanup() {
        let cloud = serve_silent();
        let local = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings(&local, &cloud, true);
        let started = std::time::Instant::now();
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_millis(300),
        );
        assert!(!processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED);
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn a_missing_key_falls_back_without_contacting_the_cloud() {
        let cloud = TcpListener::bind("127.0.0.1:0").unwrap();
        let cloud_url = format!("http://{}", cloud.local_addr().unwrap());
        let local = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings(&local, &cloud_url, true);
        let processed = clean_with(&settings, &MemoryKeys::default(), Duration::from_secs(5));
        assert!(!processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED);
        assert!(!was_contacted(&cloud));
    }

    #[test]
    fn when_the_cloud_and_the_local_cleanup_both_fail_the_transcript_is_kept() {
        let cloud = serve_status(500, "no");
        let settings = cloud_cleanup_settings("http://127.0.0.1:1", &cloud, true);
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_secs(5),
        );
        assert!(!processed.cloud_cleanup);
        assert!(processed.post_process_failed);
        assert_eq!(processed.final_text, SPOKEN);
    }

    #[test]
    fn a_cloud_reply_that_answers_the_transcript_is_not_used() {
        let cloud = serve_status(200, "Sure, I am happy to help you with that plan today.");
        let local = serve_status(200, CLEANED);
        let settings = cloud_cleanup_settings(&local, &cloud, true);
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_secs(5),
        );
        assert!(!processed.cloud_cleanup);
        assert_eq!(processed.final_text, CLEANED);
    }

    #[test]
    fn the_cloud_gets_the_selected_prompt_untouched_plus_the_names_line() {
        let (cloud, received) =
            serve_capturing(r#"{"choices":[{"message":{"content":"Tell me the plan."}}]}"#);
        let mut settings = cloud_cleanup_settings("http://127.0.0.1:1", &cloud, true);
        settings.allow_em_dashes = true;
        settings.glossary = sirsay_glossary();
        let id = settings.post_process_selected_prompt_id.clone().unwrap();
        let prompt = settings
            .post_process_prompts
            .iter_mut()
            .find(|p| p.id == id)
            .unwrap();
        prompt.prompt = "FAKE-PROMPT-MARKER keep my words.".to_string();
        let processed = clean_with(
            &settings,
            &MemoryKeys::with(FAKE_KEY),
            Duration::from_secs(5),
        );
        assert!(processed.cloud_cleanup);
        let request = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            request.contains("FAKE-PROMPT-MARKER keep my words."),
            "{request}"
        );
        assert!(request.contains("SirSay"), "{request}");
        assert!(request.contains(SPOKEN), "{request}");
    }
}
