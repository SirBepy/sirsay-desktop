//! Meetings: a long recording that is never pasted. The microphone's audio is
//! streamed to a WAV in the recordings folder as it arrives (so RAM stays flat
//! however long the meeting runs), and when it stops the recording becomes a
//! History entry and goes through the same chunked background transcription as
//! any saved take. That job writes the timestamped Markdown transcript.

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Local};
use hound::{SampleFormat, WavSpec, WavWriter};
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

use crate::audio_toolkit::audio::AudioFrameCallback;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::audio_toolkit::VadPolicy;
use crate::managers::audio::AudioRecordingManager;
use crate::managers::history::{HistoryEntry, HistoryManager};
use crate::managers::meeting_loopback::LoopbackTrack;
use crate::managers::meeting_tracks::SpokenParagraph;
use crate::managers::transcription::TimedParagraph;
use crate::managers::transcription_jobs::TranscriptionJobManager;
use crate::settings::get_settings;
use crate::tray::{set_tray_state, TrayIconState};
use crate::utils;

/// Binding id of the Meeting shortcut.
pub const MEETING_BINDING_ID: &str = "meeting";

/// Prefix of a meeting recording's file name: how the background job tells a
/// meeting from any other History entry.
const MEETING_FILE_PREFIX: &str = "handy-meeting-";

/// Recordings shorter than this are not worth an entry (a start tapped twice).
const MIN_MEETING_SAMPLES: u64 = WHISPER_SAMPLE_RATE as u64;

/// How much audio is written between header checkpoints. After a crash the
/// WAV is still readable up to the last checkpoint.
const CHECKPOINT_SAMPLES: u64 = 10 * WHISPER_SAMPLE_RATE as u64;

/// Silence is written in blocks of this many samples (one second).
const SILENCE_BLOCK_SAMPLES: usize = WHISPER_SAMPLE_RATE as usize;

pub fn is_meeting_file(file_name: &str) -> bool {
    file_name.starts_with(MEETING_FILE_PREFIX)
}

/// The file name of a meeting's system audio track, kept beside its
/// microphone recording, which is the History entry's file.
pub fn system_track_file_name(meeting_file_name: &str) -> String {
    let stem = meeting_file_name
        .strip_suffix(".wav")
        .unwrap_or(meeting_file_name);
    format!("{stem}-system.wav")
}

/// When the meeting began, from its recording's name (unix milliseconds). The
/// History entry's own time is when the meeting stopped.
pub(crate) fn started_at_from_file_name(file_name: &str) -> Option<DateTime<Local>> {
    let millis: i64 = file_name
        .strip_prefix(MEETING_FILE_PREFIX)?
        .strip_suffix(".wav")?
        .parse()
        .ok()?;
    DateTime::from_timestamp_millis(millis).map(|t| t.with_timezone(&Local))
}

/// Whether a meeting is recording, and since when (unix milliseconds), for the
/// overlay timer and the Start/Stop button.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct MeetingState {
    pub active: bool,
    pub started_at_ms: i64,
    /// Whether the computer's own audio is recorded too (the Them track).
    pub system_audio: bool,
}

pub(super) enum Msg {
    Frame(Vec<f32>),
    /// This many samples of silence, written by the writer itself so a long
    /// quiet stretch never sits in the channel as one huge buffer.
    Silence(usize),
    Finish,
}

struct Active {
    file_name: String,
    path: PathBuf,
    started_at: DateTime<Local>,
    tx: Sender<Msg>,
    writer: JoinHandle<Result<u64>>,
    /// The system audio track, when it is on and could be opened.
    system: Option<LoopbackTrack>,
    system_path: PathBuf,
}

pub struct MeetingManager {
    app: AppHandle,
    active: Mutex<Option<Active>>,
    /// Lock-free mirror of `active`, read from hot paths (a dictation start,
    /// the cancel handler) that must not wait on a slow start or stop.
    recording: AtomicBool,
}

impl MeetingManager {
    pub fn new(app: &AppHandle) -> Self {
        Self {
            app: app.clone(),
            active: Mutex::new(None),
            recording: AtomicBool::new(false),
        }
    }

    pub fn is_active(&self) -> bool {
        self.recording.load(Ordering::SeqCst)
    }

    pub fn state(&self) -> MeetingState {
        let active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        MeetingState {
            active: active.is_some(),
            started_at_ms: active
                .as_ref()
                .map_or(0, |a| a.started_at.timestamp_millis()),
            system_audio: active.as_ref().is_some_and(|a| a.system.is_some()),
        }
    }

    /// Starts recording a meeting. Fails when a dictation or a meeting is
    /// already recording.
    pub fn start(&self) -> Result<()> {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if active.is_some() {
            return Err(anyhow!("A meeting is already recording"));
        }
        let rm = Arc::clone(&self.app.state::<Arc<AudioRecordingManager>>());
        if rm.is_recording() || crate::tray::dictation_in_progress(&self.app) {
            return Err(anyhow!("Finish the dictation before starting a meeting"));
        }

        let hm = Arc::clone(&self.app.state::<Arc<HistoryManager>>());
        let started_at = Local::now();
        let file_name = format!("{MEETING_FILE_PREFIX}{}.wav", started_at.timestamp_millis());
        let path = hm.get_audio_file_path(&file_name);
        let (tx, rx) = mpsc::channel();
        let writer = spawn_writer(&path, rx)?;

        // The microphone's first frame starts the clock both tracks are timed
        // against, so a line's time means the same in either.
        let anchor: Arc<OnceLock<Instant>> = Arc::new(OnceLock::new());
        let on_audio: AudioFrameCallback = {
            let tx = tx.clone();
            let anchor = Arc::clone(&anchor);
            Arc::new(move |frame: &[f32]| {
                anchor.get_or_init(Instant::now);
                // The writer outlives the recording, so a failed send only
                // means the writer already died (its error shows at stop).
                let _ = tx.send(Msg::Frame(frame.to_vec()));
            })
        };

        // Set before the mic opens (which can take seconds) so a cancel that
        // lands meanwhile stops the meeting instead of the dictation path.
        self.recording.store(true, Ordering::SeqCst);
        // No VAD at capture: the whole meeting goes to disk, and the chunker
        // finds the pauses when the audio is transcribed.
        let readiness = match rm.try_start_streaming_recording(
            MEETING_BINDING_ID,
            VadPolicy::Disabled,
            on_audio,
        ) {
            Ok(readiness) => readiness,
            Err(e) => {
                self.recording.store(false, Ordering::SeqCst);
                let _ = tx.send(Msg::Finish);
                let _ = writer.join();
                remove_file(&path);
                return Err(e);
            }
        };

        // Only the Them track is optional: a meeting is never lost to it.
        let system_path = hm.get_audio_file_path(&system_track_file_name(&file_name));
        let system = if get_settings(&self.app).meeting_system_audio {
            match LoopbackTrack::start(&system_path, Arc::clone(&anchor)) {
                Ok(track) => Some(track),
                Err(e) => {
                    warn!("Recording the meeting without system audio: {e:#}");
                    None
                }
            }
        } else {
            None
        };

        set_tray_state(&self.app, TrayIconState::Recording);
        utils::show_recording_overlay(&self.app);
        crate::shortcut::register_cancel_shortcut(&self.app);

        let generation = readiness.generation();
        let app = self.app.clone();
        let rm_ready = Arc::clone(&rm);
        thread::spawn(move || {
            if readiness.wait() && rm_ready.is_recording_readiness_current(generation) {
                utils::emit_recording_ready(&app);
            }
        });

        *active = Some(Active {
            file_name,
            path,
            started_at,
            tx,
            writer,
            system,
            system_path,
        });
        drop(active);
        self.emit_state();
        info!("Meeting recording started");
        Ok(())
    }

    /// Stops the meeting, saves it to History and queues its transcription.
    /// `None` when no meeting was recording, or it was too short to keep.
    pub fn stop(&self) -> Result<Option<HistoryEntry>> {
        let Some(meeting) = self.active.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return Ok(None);
        };
        self.recording.store(false, Ordering::SeqCst);

        let rm = Arc::clone(&self.app.state::<Arc<AudioRecordingManager>>());
        // Streaming-only: the samples stay empty, they went to the writer.
        let _ = rm.stop_recording(MEETING_BINDING_ID, rm.cancel_generation());
        // The recorder has handed back its sink, so no frame can follow this.
        let _ = meeting.tx.send(Msg::Finish);
        let written = meeting
            .writer
            .join()
            .map_err(|_| anyhow!("The meeting writer crashed"))
            .and_then(|r| r);
        // Padded to the microphone's length, so both tracks end together.
        if let Some(system) = meeting.system {
            let target = written.as_ref().map_or(0, |&samples| samples);
            if let Err(e) = system.finish(target) {
                error!("System audio was not written cleanly: {e:#}");
            }
        }

        crate::shortcut::unregister_cancel_shortcut(&self.app);
        set_tray_state(&self.app, TrayIconState::Idle);
        utils::hide_recording_overlay(&self.app);
        self.emit_state();

        let samples = match written {
            Ok(samples) => samples,
            Err(e) => {
                // What reached the disk is still kept below when readable.
                error!("Meeting audio was not written cleanly: {e:#}");
                match hound::WavReader::open(&meeting.path) {
                    Ok(r) => u64::from(r.len()),
                    // An unreadable file is kept: it may still hold audio.
                    Err(_) => {
                        return Err(e.context(format!(
                            "The meeting audio could not be finalized; the file is kept at {}",
                            meeting.path.display()
                        )))
                    }
                }
            }
        };
        if samples < MIN_MEETING_SAMPLES {
            debug!("Meeting too short ({samples} samples); not kept");
            remove_file(&meeting.path);
            remove_file(&meeting.system_path);
            return Ok(None);
        }

        let hm = self.app.state::<Arc<HistoryManager>>();
        let source_name = meeting_title(&meeting.started_at);
        let entry = match hm.save_file_entry(meeting.file_name, source_name) {
            Ok(entry) => entry,
            Err(e) => return Err(e.context("The meeting audio is saved but not in History")),
        };
        info!(
            "Meeting stopped after {:.0}s; transcribing history entry {}",
            samples as f64 / f64::from(WHISPER_SAMPLE_RATE),
            entry.id
        );
        self.app
            .state::<Arc<TranscriptionJobManager>>()
            .retry(entry.id);
        Ok(Some(entry))
    }

    /// Start when idle, stop when recording; what the shortcut does.
    pub fn toggle(&self) -> Result<()> {
        if self.is_active() {
            self.stop().map(|_| ())
        } else {
            self.start()
        }
    }

    fn emit_state(&self) {
        if let Err(e) = self.state().emit(&self.app) {
            warn!("Failed to emit the meeting state: {e}");
        }
    }
}

fn remove_file(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            error!("Failed to remove {}: {e}", path.display());
        }
    }
}

/// The writer thread: 16 kHz mono 16-bit PCM, the format History reads back.
/// Returns how many samples were written.
pub(super) fn spawn_writer(path: &Path, rx: Receiver<Msg>) -> Result<JoinHandle<Result<u64>>> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: WHISPER_SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut wav = WavWriter::create(path, spec)
        .with_context(|| format!("Failed to create {}", path.display()))?;
    thread::Builder::new()
        .name("meeting-writer".into())
        .spawn(move || write_frames(&mut wav, rx))
        .context("Failed to start the meeting writer")
}

fn write_frames(wav: &mut WavWriter<BufWriter<fs::File>>, rx: Receiver<Msg>) -> Result<u64> {
    let mut written: u64 = 0;
    let mut since_checkpoint: u64 = 0;
    let mut result: Result<()> = Ok(());
    let silence_block = vec![0.0f32; SILENCE_BLOCK_SAMPLES];
    loop {
        let (frame, mut silence): (Vec<f32>, usize) = match rx.recv() {
            Ok(Msg::Frame(frame)) => (frame, 0),
            Ok(Msg::Silence(samples)) => (Vec::new(), samples),
            Ok(Msg::Finish) | Err(_) => break,
        };
        // After a write error the frames are dropped but still drained, so
        // the recording callback never backs up.
        if result.is_err() {
            continue;
        }
        // Returns whether the file is still writable.
        let mut write = |block: &[f32]| -> bool {
            for sample in block {
                let pcm = (sample * f32::from(i16::MAX)) as i16;
                if let Err(e) = wav.write_sample(pcm) {
                    result = Err(e.into());
                    break;
                }
            }
            written += block.len() as u64;
            since_checkpoint += block.len() as u64;
            if result.is_ok() && since_checkpoint >= CHECKPOINT_SAMPLES {
                since_checkpoint = 0;
                if let Err(e) = wav.flush() {
                    result = Err(e.into());
                }
            }
            result.is_ok()
        };
        let mut writable = write(&frame);
        // After an error the rest of a long silence is not attempted.
        while silence > 0 && writable {
            let block = silence.min(SILENCE_BLOCK_SAMPLES);
            writable = write(&silence_block[..block]);
            silence -= block;
        }
    }
    result?;
    wav.flush()?;
    Ok(written)
}

/// The History source name and the transcript's file stem.
pub fn meeting_title(started_at: &DateTime<Local>) -> String {
    format!("Meeting {}", started_at.format("%Y-%m-%d %H.%M"))
}

pub fn meetings_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(crate::portable::app_data_dir(app)?.join("meetings"))
}

/// `HH:MM:SS` for a time into the meeting.
pub fn clock(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}

/// One line per paragraph, `[HH:MM:SS] text`, blank line between: the History
/// text and the body of the transcript file.
pub fn timestamped_text(paragraphs: &[TimedParagraph]) -> String {
    paragraphs
        .iter()
        .map(|p| format!("[{}] {}", clock(p.start_secs), p.text.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// [`timestamped_text`] for a meeting with a system audio track: each line
/// says who spoke it, `[HH:MM:SS] Me: text` or `[HH:MM:SS] Them: text`.
pub fn labeled_text(paragraphs: &[SpokenParagraph]) -> String {
    paragraphs
        .iter()
        .map(|p| {
            format!(
                "[{}] {}: {}",
                clock(p.start_secs),
                p.speaker.label(),
                p.text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The transcript file's contents; `body` is the paragraphs, already
/// rendered.
pub fn render_markdown(
    title: &str,
    started_at: &DateTime<Local>,
    duration_secs: f64,
    body: &str,
) -> String {
    format!(
        "# {title}\n\nStarted: {}\nLength: {}\n\n{body}\n",
        started_at.format("%Y-%m-%d %H:%M"),
        clock(duration_secs),
    )
}

/// Writes the transcript next to the other meetings, replacing an older one
/// for the same meeting (a transcription run again). Returns its path.
pub fn write_transcript(
    app: &AppHandle,
    entry: &HistoryEntry,
    duration_secs: f64,
    body: &str,
) -> Result<PathBuf> {
    let dir = meetings_dir(app)?;
    fs::create_dir_all(&dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    let started_at = started_at_from_file_name(&entry.file_name)
        .or_else(|| DateTime::from_timestamp(entry.timestamp, 0).map(|t| t.with_timezone(&Local)))
        .unwrap_or_else(Local::now);
    let title = entry
        .source_name
        .clone()
        .unwrap_or_else(|| meeting_title(&started_at));
    let path = dir.join(format!("{}.md", sanitize_file_stem(&title)));
    let body = render_markdown(&title, &started_at, duration_secs, body);
    // Written aside and renamed, so a crash never leaves half a transcript.
    let partial = path.with_extension("md.partial");
    fs::write(&partial, body).with_context(|| format!("Failed to write {}", partial.display()))?;
    fs::rename(&partial, &path)
        .with_context(|| format!("Failed to move the transcript to {}", path.display()))?;
    Ok(path)
}

/// A name safe on every platform's file system.
fn sanitize_file_stem(title: &str) -> String {
    title
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn paragraph(start_secs: f64, text: &str) -> TimedParagraph {
        TimedParagraph {
            start_secs,
            text: text.to_string(),
        }
    }

    #[test]
    fn clock_pads_hours_minutes_and_seconds() {
        assert_eq!(clock(0.0), "00:00:00");
        assert_eq!(clock(59.9), "00:00:59");
        assert_eq!(clock(61.0), "00:01:01");
        assert_eq!(clock(3_725.0), "01:02:05");
        assert_eq!(clock(-3.0), "00:00:00");
    }

    #[test]
    fn transcript_has_a_time_on_every_paragraph() {
        let started = Local.with_ymd_and_hms(2026, 12, 14, 15, 4, 0).unwrap();
        let md = render_markdown(
            "Meeting 2026-12-14 15.04",
            &started,
            125.0,
            &timestamped_text(&[
                paragraph(0.0, "Hello everyone."),
                paragraph(42.5, " Next topic. "),
            ]),
        );
        assert_eq!(
            md,
            "# Meeting 2026-12-14 15.04\n\nStarted: 2026-12-14 15:04\nLength: 00:02:05\n\n\
             [00:00:00] Hello everyone.\n\n[00:00:42] Next topic.\n"
        );
    }

    #[test]
    fn a_two_track_transcript_says_who_spoke_each_line() {
        use crate::managers::meeting_tracks::{Speaker, SpokenParagraph};
        let spoken = |start_secs, speaker, text: &str| SpokenParagraph {
            start_secs,
            speaker,
            text: text.to_string(),
        };
        assert_eq!(
            labeled_text(&[
                spoken(3.0, Speaker::Them, "Hi all."),
                spoken(61.0, Speaker::Me, " Hello. "),
            ]),
            "[00:00:03] Them: Hi all.\n\n[00:01:01] Me: Hello."
        );
    }

    #[test]
    fn the_system_track_sits_beside_its_meeting_recording() {
        assert_eq!(
            system_track_file_name("handy-meeting-1765720000000.wav"),
            "handy-meeting-1765720000000-system.wav"
        );
        // Never mistaken for a meeting's start time.
        assert!(started_at_from_file_name("handy-meeting-1765720000000-system.wav").is_none());
    }

    #[test]
    fn only_meeting_recordings_are_meetings() {
        assert!(is_meeting_file("handy-meeting-1765720000000.wav"));
        assert!(!is_meeting_file("handy-1765720000.wav"));
        assert!(!is_meeting_file("handy-file-1765720000000.wav"));
    }

    #[test]
    fn the_start_time_comes_from_the_recording_name() {
        let started = started_at_from_file_name("handy-meeting-1797267448466.wav").unwrap();
        assert_eq!(started.timestamp_millis(), 1_797_267_448_466);
        assert!(started_at_from_file_name("handy-1797267448.wav").is_none());
        assert!(started_at_from_file_name("handy-meeting-soon.wav").is_none());
    }

    #[test]
    fn file_stems_drop_characters_windows_rejects() {
        assert_eq!(sanitize_file_stem("a:b/c*d"), "a_b_c_d");
        assert_eq!(
            sanitize_file_stem("Meeting 2026-12-14 15.04"),
            "Meeting 2026-12-14 15.04"
        );
    }

    #[test]
    fn the_writer_streams_frames_to_a_readable_wav() {
        let dir = std::env::temp_dir().join(format!("meeting-writer-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.wav");
        let (tx, rx) = mpsc::channel();
        let writer = spawn_writer(&path, rx).unwrap();
        for _ in 0..3 {
            tx.send(Msg::Frame(vec![0.5; 512])).unwrap();
        }
        tx.send(Msg::Finish).unwrap();
        assert_eq!(writer.join().unwrap().unwrap(), 1536);

        let samples = crate::audio_toolkit::read_wav_samples(&path).unwrap();
        assert_eq!(samples.len(), 1536);
        assert!((samples[0] - 0.5).abs() < 0.001);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_writer_expands_silence_between_frames() {
        let dir = std::env::temp_dir().join(format!("meeting-silence-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.wav");
        let (tx, rx) = mpsc::channel();
        let writer = spawn_writer(&path, rx).unwrap();
        tx.send(Msg::Frame(vec![0.5; 100])).unwrap();
        // Not a whole number of blocks.
        tx.send(Msg::Silence(40_000)).unwrap();
        tx.send(Msg::Frame(vec![0.5; 100])).unwrap();
        tx.send(Msg::Finish).unwrap();
        assert_eq!(writer.join().unwrap().unwrap(), 40_200);

        let samples = crate::audio_toolkit::read_wav_samples(&path).unwrap();
        assert_eq!(samples.len(), 40_200);
        assert!(samples[99] > 0.4 && samples[100] == 0.0);
        assert!(samples[40_099] == 0.0 && samples[40_100] > 0.4);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_checkpointed_wav_is_readable_while_still_recording() {
        let dir = std::env::temp_dir().join(format!("meeting-ckpt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.wav");
        let (tx, rx) = mpsc::channel();
        let writer = spawn_writer(&path, rx).unwrap();
        // More than one checkpoint's worth, so the header is rewritten.
        let frame = vec![0.25; 16_000];
        for _ in 0..11 {
            tx.send(Msg::Frame(frame.clone())).unwrap();
        }
        // The writer is a thread: wait until the checkpoint reaches the disk.
        let mut seen = 0;
        for _ in 0..200 {
            seen = hound::WavReader::open(&path).map(|r| r.len()).unwrap_or(0);
            if seen >= 160_000 {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(seen >= 160_000, "checkpoint not on disk: {seen} samples");
        tx.send(Msg::Finish).unwrap();
        writer.join().unwrap().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
