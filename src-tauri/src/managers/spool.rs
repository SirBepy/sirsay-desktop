//! Never lose a take. While a dictation records, its audio is also appended to
//! a spool file as it arrives, so a crash, a forced close or an installer
//! killing the app leaves the audio on disk. The next start turns every
//! leftover spool into a History entry and transcribes it, and does the same
//! for a meeting recording that was never closed.
//!
//! The spool is raw 16-bit little-endian PCM at 16 kHz mono, with no header to
//! go stale: whatever reached the file is audio, and a half-written last
//! sample is dropped. The file name carries what a header would: when the take
//! began and which shortcut recorded it.

use anyhow::{anyhow, Context, Result};
use log::{debug, error, info, warn};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

use crate::audio_toolkit::audio::AudioFrameCallback;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::audio_toolkit::{save_wav_file, verify_wav_file};
use crate::managers::history::HistoryManager;
use crate::managers::meeting;
use crate::managers::transcription_jobs::TranscriptionJobManager;

/// How long audio waits in memory before it is flushed to the file. This is
/// the most a forced kill can cost: a flushed write is in the OS's hands, and
/// survives the app dying.
const FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// Shorter takes are not worth recovering (a start tapped twice). Matches the
/// shortest cancelled take History keeps.
const MIN_RECOVERED_SAMPLES: usize = 8_000;

const SPOOL_PREFIX: &str = "take-";
const SPOOL_EXTENSION: &str = "pcm";

/// The History badge of a recovered dictation.
const RECOVERED_DICTATION: &str = "Recovered recording";

/// Bytes in the header `hound` writes for 16-bit PCM: RIFF, fmt and the start
/// of the data chunk.
const WAV_HEADER_BYTES: u64 = 44;

pub fn spool_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(crate::portable::app_data_dir(app)?.join("spool"))
}

enum Cmd {
    Frame(Vec<f32>),
    Stop,
}

/// Streams one recording's audio to its spool file from a thread of its own,
/// so the audio path only hands over a frame and never waits on the disk.
pub struct SpoolWriter {
    path: PathBuf,
    tx: Sender<Cmd>,
    handle: Option<JoinHandle<()>>,
}

impl SpoolWriter {
    /// Starts the writer. The file is created by its thread, so a recording
    /// start does no disk work.
    pub fn start(dir: &Path, binding_id: &str, started_ms: i64) -> Result<Self> {
        let path = dir.join(spool_file_name(started_ms, binding_id));
        let (tx, rx) = mpsc::channel();
        let thread_path = path.clone();
        let handle = thread::Builder::new()
            .name("take-spool".into())
            .spawn(move || write_spool(&thread_path, rx))
            .context("Failed to start the take spool")?;
        Ok(Self {
            path,
            tx,
            handle: Some(handle),
        })
    }

    /// The callback a recording feeds its frames to.
    pub fn frame_callback(&self) -> AudioFrameCallback {
        let tx = self.tx.clone();
        Arc::new(move |frame: &[f32]| {
            // The writer outlives the recording; a failed send only means it
            // already ended.
            let _ = tx.send(Cmd::Frame(frame.to_vec()));
        })
    }

    /// Writes what is queued and closes the file, which stays on disk. Returns
    /// its path.
    pub fn finish(mut self) -> PathBuf {
        self.stop();
        self.path.clone()
    }

    /// Closes the file and deletes it: the recording produced nothing worth
    /// keeping.
    pub fn discard(mut self) {
        self.stop();
        remove_spool(&self.path);
    }

    fn stop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                error!("The take spool writer crashed");
            }
        }
    }
}

impl Drop for SpoolWriter {
    /// A writer dropped without `finish` or `discard` still closes its file,
    /// and keeps it.
    fn drop(&mut self) {
        self.stop();
    }
}

/// The spool's file name: when the take began, then the shortcut that began it.
fn spool_file_name(started_ms: i64, binding_id: &str) -> String {
    let binding: String = binding_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{SPOOL_PREFIX}{started_ms}-{binding}.{SPOOL_EXTENSION}")
}

/// When a spool's take began and which shortcut recorded it.
fn parse_spool_file_name(file_name: &str) -> Option<(i64, String)> {
    let stem = file_name
        .strip_prefix(SPOOL_PREFIX)?
        .strip_suffix(&format!(".{SPOOL_EXTENSION}"))?;
    let (started_ms, binding) = stem.split_once('-')?;
    Some((started_ms.parse().ok()?, binding.to_string()))
}

/// Whether the shortcut that recorded the take also asked for cleanup.
fn binding_wants_cleanup(binding: &str) -> bool {
    binding.contains("post_process")
}

fn write_spool(path: &Path, rx: mpsc::Receiver<Cmd>) {
    if let Some(dir) = path.parent() {
        if let Err(e) = fs::create_dir_all(dir) {
            error!("Failed to create {}: {e}", dir.display());
        }
    }
    // Readable too: Windows only locks a file opened with read or write access.
    let file = match OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
    {
        Ok(file) => file,
        Err(e) => {
            error!(
                "The take is not being saved as it records ({}): {e}",
                path.display()
            );
            // Drained, so the audio path never backs up.
            while let Ok(Cmd::Frame(_)) = rx.recv() {}
            return;
        }
    };
    // Held while recording, so a recovery pass never takes a live take.
    if let Err(e) = file.try_lock() {
        warn!("Could not lock {}: {e}", path.display());
    }
    let mut out = BufWriter::with_capacity(32 * 1024, file);
    let mut encoded: Vec<u8> = Vec::new();
    let mut failed = false;
    let mut dirty = false;
    let mut last_flush = Instant::now();
    loop {
        match rx.recv_timeout(FLUSH_INTERVAL) {
            Ok(Cmd::Frame(frame)) => {
                if failed {
                    continue;
                }
                encoded.clear();
                encoded.extend(frame.iter().flat_map(|&s| pcm16(s).to_le_bytes()));
                if let Err(e) = out.write_all(&encoded) {
                    error!("Writing the take spool failed: {e}");
                    failed = true;
                    continue;
                }
                dirty = true;
            }
            Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if dirty && last_flush.elapsed() >= FLUSH_INTERVAL {
            if let Err(e) = out.flush() {
                error!("Flushing the take spool failed: {e}");
                failed = true;
            }
            dirty = false;
            last_flush = Instant::now();
        }
    }
    if let Err(e) = out.flush() {
        error!("Flushing the take spool failed: {e}");
    }
}

fn pcm16(sample: f32) -> i16 {
    (sample * f32::from(i16::MAX)) as i16
}

fn remove_spool(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            error!("Failed to remove {}: {e}", path.display());
        }
    }
}

/// Deletes a spool whose take is safely in History.
pub fn settle(path: &Path) {
    debug!("Take saved; removing its spool {}", path.display());
    remove_spool(path);
}

/// Deletes the spool of a take that came back with no usable audio, unless the
/// spool itself holds some. The recorder can fail to hand its samples over
/// (device unplugged, stream rebuilt) while the spool still has everything, so
/// it stays for the next launch to recover.
pub fn settle_empty(path: &Path) {
    if fs::metadata(path).is_ok_and(|m| m.len() >= MIN_RECOVERED_SAMPLES as u64 * 2) {
        warn!(
            "Take came back empty but {} holds audio; keeping it to recover",
            path.display()
        );
        return;
    }
    remove_spool(path);
}

/// A take an earlier run left behind.
#[derive(Debug)]
pub struct LeftoverTake {
    pub path: PathBuf,
    pub started_ms: i64,
    pub post_process: bool,
    pub samples: Vec<f32>,
}

/// The samples in a spool file's bytes. A half-written last sample, which a
/// kill mid-write leaves, is dropped.
fn decode_pcm16(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / f32::from(i16::MAX))
        .collect()
}

/// Every spool in `dir` whose recording ended without being settled. A spool
/// begun at or after `launched_ms`, or still being written (its lock is held),
/// is left alone, and one too short to matter is deleted.
pub fn find_leftover_takes(dir: &Path, launched_ms: i64) -> Vec<LeftoverTake> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut takes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some((started_ms, binding)) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(parse_spool_file_name)
        else {
            continue;
        };
        // Begun after this launch: being recorded now, not left behind.
        if started_ms >= launched_ms {
            continue;
        }
        let bytes = match read_unlocked(&path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                debug!("{} is being recorded; leaving it", path.display());
                continue;
            }
            Err(e) => {
                warn!("Could not read {}: {e:#}", path.display());
                continue;
            }
        };
        let samples = decode_pcm16(&bytes);
        if samples.len() < MIN_RECOVERED_SAMPLES {
            debug!("{} is too short to recover", path.display());
            remove_spool(&path);
            continue;
        }
        takes.push(LeftoverTake {
            post_process: binding_wants_cleanup(&binding),
            path,
            started_ms,
            samples,
        });
    }
    takes.sort_by_key(|t| t.started_ms);
    takes
}

/// The file's bytes, or `None` when another handle holds it (a recording that
/// is still writing it).
fn read_unlocked(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut file = File::open(path)?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
        Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Makes a WAV that was never finalized readable, by setting its header to the
/// length of the audio that reached the disk. A recording killed mid-write has
/// a header from its last checkpoint, so everything after it is ignored until
/// this runs. Returns how many samples the file holds.
pub fn repair_wav_header(path: &Path) -> Result<u64> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    if len < WAV_HEADER_BYTES {
        return Err(anyhow!("{} has no audio", path.display()));
    }
    let mut header = [0u8; WAV_HEADER_BYTES as usize];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"RIFF" || &header[36..40] != b"data" {
        return Err(anyhow!("{} is not a WAV this app wrote", path.display()));
    }
    // Whole 16-bit samples only: a half-written last one is dropped.
    let data_bytes = ((len - WAV_HEADER_BYTES) & !1).min(u64::from(u32::MAX) - 36);
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&((36 + data_bytes) as u32).to_le_bytes())?;
    file.seek(SeekFrom::Start(40))?;
    file.write_all(&(data_bytes as u32).to_le_bytes())?;
    file.flush()?;
    Ok(data_bytes / 2)
}

/// Recovers what a forced close left behind. Runs once at start, on a thread
/// of its own: transcribing is queued like any History entry.
pub fn spawn_recovery(app: &AppHandle) {
    let app = app.clone();
    // Anything begun from now on is live, not left behind by an earlier run.
    let launched_ms = chrono::Utc::now().timestamp_millis();
    if let Err(e) = thread::Builder::new()
        .name("take-recovery".into())
        .spawn(move || recover_unfinished(&app, launched_ms))
    {
        error!("Failed to start take recovery: {e}");
    }
}

fn recover_unfinished(app: &AppHandle, launched_ms: i64) {
    let hm = Arc::clone(&app.state::<Arc<HistoryManager>>());
    let jobs = Arc::clone(&app.state::<Arc<TranscriptionJobManager>>());
    let mut recovered = 0;

    match spool_dir(app) {
        Ok(dir) => {
            for take in find_leftover_takes(&dir, launched_ms) {
                match recover_take(&hm, &jobs, &take) {
                    Ok(()) => recovered += 1,
                    Err(e) => error!("Could not recover {}: {e:#}", take.path.display()),
                }
            }
        }
        Err(e) => error!("Could not find the take spool folder: {e:#}"),
    }
    recovered += recover_orphan_meetings(&hm, &jobs, launched_ms);

    if recovered > 0 {
        info!("Recovered {recovered} unfinished recording(s) from the last run");
    }
}

fn recover_take(
    hm: &HistoryManager,
    jobs: &TranscriptionJobManager,
    take: &LeftoverTake,
) -> Result<()> {
    let file_name = format!("handy-recovered-{}.wav", take.started_ms);
    // An earlier pass may have saved the entry and died before removing the
    // spool: the entry is not made twice.
    if !hm.has_file_name(&file_name)? {
        let wav = hm.get_audio_file_path(&file_name);
        save_wav_file(&wav, &take.samples)
            .and_then(|()| verify_wav_file(&wav, take.samples.len()))
            .context("Failed to save the recovered audio")?;
        let entry = hm.save_recovered_entry(
            file_name,
            RECOVERED_DICTATION.to_string(),
            take.post_process,
            take.started_ms / 1000,
        )?;
        info!(
            "Recovered a {:.0}s take as history entry {}",
            take.samples.len() as f64 / f64::from(WHISPER_SAMPLE_RATE),
            entry.id
        );
        jobs.retry(entry.id);
    }
    remove_spool(&take.path);
    Ok(())
}

/// Meeting recordings in the recordings folder that no History entry owns:
/// the meeting was never stopped. Returns how many were adopted.
fn recover_orphan_meetings(
    hm: &HistoryManager,
    jobs: &TranscriptionJobManager,
    launched_ms: i64,
) -> usize {
    let Ok(entries) = fs::read_dir(hm.recordings_dir()) else {
        return 0;
    };
    let mut recovered = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        // A meeting begun after this launch is still recording.
        let Some(started_at) = meeting::started_at_from_file_name(&file_name) else {
            continue;
        };
        if !meeting::is_meeting_file(&file_name) || started_at.timestamp_millis() >= launched_ms {
            continue;
        }
        match hm.has_file_name(&file_name) {
            Ok(false) => {}
            Ok(true) => continue,
            Err(e) => {
                warn!("Could not check History for {file_name}: {e:#}");
                continue;
            }
        }
        if let Err(e) = recover_meeting(hm, jobs, &path, &file_name) {
            error!("Could not recover {}: {e:#}", path.display());
        } else {
            recovered += 1;
        }
    }
    recovered
}

fn recover_meeting(
    hm: &HistoryManager,
    jobs: &TranscriptionJobManager,
    path: &Path,
    file_name: &str,
) -> Result<()> {
    let system_path = hm.get_audio_file_path(&meeting::system_track_file_name(file_name));
    // Not even a header: the meeting was killed as it began.
    if fs::metadata(path).is_ok_and(|m| m.len() < WAV_HEADER_BYTES) {
        remove_spool(path);
        remove_spool(&system_path);
        return Ok(());
    }
    let samples = repair_wav_header(path)?;
    if system_path.exists() {
        if let Err(e) = repair_wav_header(&system_path) {
            warn!("The meeting's system audio was not recovered: {e:#}");
        }
    }
    let started_at = meeting::started_at_from_file_name(file_name)
        .ok_or_else(|| anyhow!("{file_name} has no start time"))?;
    if samples < MIN_RECOVERED_SAMPLES as u64 {
        remove_spool(path);
        remove_spool(&system_path);
        return Ok(());
    }
    let entry = hm.save_recovered_entry(
        file_name.to_string(),
        format!("Recovered {}", meeting::meeting_title(&started_at)),
        false,
        started_at.timestamp(),
    )?;
    info!(
        "Recovered a {:.0}s meeting as history entry {}",
        samples as f64 / f64::from(WHISPER_SAMPLE_RATE),
        entry.id
    );
    jobs.retry(entry.id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pcm(path: &Path, samples: &[i16], extra: &[u8]) {
        let mut bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        bytes.extend_from_slice(extra);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_spool_left_behind_is_found_with_its_audio() {
        let dir = tempfile::tempdir().unwrap();
        let name = spool_file_name(1_765_812_345_678, "transcribe_with_post_process");
        write_pcm(&dir.path().join(&name), &[16_000; 10_000], &[]);

        let takes = find_leftover_takes(dir.path(), i64::MAX);
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].started_ms, 1_765_812_345_678);
        assert!(takes[0].post_process);
        assert_eq!(takes[0].samples.len(), 10_000);
        assert!((takes[0].samples[0] - 0.488).abs() < 0.001);
    }

    #[test]
    fn a_half_written_last_sample_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        // A kill between the two bytes of a sample.
        write_pcm(
            &dir.path().join(spool_file_name(1, "transcribe")),
            &[1_000; 9_000],
            &[0x7f],
        );
        let takes = find_leftover_takes(dir.path(), i64::MAX);
        assert_eq!(takes[0].samples.len(), 9_000);
        assert!(!takes[0].post_process);
    }

    #[test]
    fn a_spool_with_audio_survives_a_take_that_came_back_empty() {
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join(spool_file_name(1, "transcribe"));
        let tiny = dir.path().join(spool_file_name(2, "transcribe"));
        write_pcm(&full, &[1_000; 9_000], &[]);
        write_pcm(&tiny, &[1_000; 100], &[]);

        settle_empty(&full);
        settle_empty(&tiny);
        assert!(full.exists(), "the recorder failing must not eat the take");
        assert!(!tiny.exists());
    }

    #[test]
    fn a_take_begun_after_launch_is_not_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join(spool_file_name(1_000, "transcribe"));
        let after = dir.path().join(spool_file_name(5_000, "transcribe"));
        write_pcm(&before, &[1_000; 9_000], &[]);
        write_pcm(&after, &[1_000; 9_000], &[]);

        let takes = find_leftover_takes(dir.path(), 5_000);
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].started_ms, 1_000);
        // The live take is untouched, not deleted or consumed.
        assert!(after.exists());
    }

    #[test]
    fn a_take_too_short_to_matter_is_deleted_not_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(spool_file_name(2, "transcribe"));
        write_pcm(&path, &[1_000; 100], &[]);
        assert!(find_leftover_takes(dir.path(), i64::MAX).is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn other_files_in_the_folder_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        fs::write(dir.path().join("take-soon-transcribe.pcm"), [0u8; 40_000]).unwrap();
        assert!(find_leftover_takes(dir.path(), i64::MAX).is_empty());
        assert!(dir.path().join("notes.txt").exists());
        assert!(dir.path().join("take-soon-transcribe.pcm").exists());
    }

    #[test]
    fn the_writer_streams_frames_and_finish_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let writer = SpoolWriter::start(dir.path(), "transcribe", 5).unwrap();
        let feed = writer.frame_callback();
        for _ in 0..40 {
            feed(&[0.5; 512]);
        }
        let path = writer.finish();

        let takes = find_leftover_takes(dir.path(), i64::MAX);
        assert_eq!(takes.len(), 1);
        assert_eq!(takes[0].path, path);
        assert_eq!(takes[0].samples.len(), 40 * 512);
        assert!((takes[0].samples[0] - 0.5).abs() < 0.001);
    }

    #[test]
    fn a_discarded_writer_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let writer = SpoolWriter::start(dir.path(), "transcribe", 6).unwrap();
        writer.frame_callback()(&[0.5; 512]);
        writer.discard();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn audio_is_on_disk_within_the_flush_interval_while_recording() {
        let dir = tempfile::tempdir().unwrap();
        let writer = SpoolWriter::start(dir.path(), "transcribe", 7).unwrap();
        let feed = writer.frame_callback();
        feed(&[0.25; 1_600]);
        let path = dir.path().join(spool_file_name(7, "transcribe"));
        // The file is locked while recording, so its size is the evidence.
        let mut on_disk = 0;
        for _ in 0..100 {
            on_disk = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if on_disk == 3_200 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(on_disk, 3_200, "the frame was not flushed while recording");
        drop(feed);
        writer.finish();
    }

    #[test]
    fn a_take_still_being_recorded_is_not_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let writer = SpoolWriter::start(dir.path(), "transcribe", 8).unwrap();
        writer.frame_callback()(&[0.5; 16_000]);
        let path = dir.path().join(spool_file_name(8, "transcribe"));
        for _ in 0..100 {
            if fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 0 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(find_leftover_takes(dir.path(), i64::MAX).is_empty());
        assert!(path.exists());
        writer.finish();
        assert_eq!(find_leftover_takes(dir.path(), i64::MAX).len(), 1);
    }

    #[test]
    fn a_wav_with_a_stale_header_is_repaired_to_all_its_audio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handy-meeting-1765720000000.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..20_000 {
            wav.write_sample(1_000i16).unwrap();
        }
        wav.finalize().unwrap();
        // What a kill leaves: audio on disk, header from an early checkpoint
        // that knew of 5000 samples, and a half-written last sample.
        let mut bytes = fs::read(&path).unwrap();
        bytes[40..44].copy_from_slice(&10_000u32.to_le_bytes());
        bytes.push(0x12);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(hound::WavReader::open(&path).unwrap().len(), 5_000);

        assert_eq!(repair_wav_header(&path).unwrap(), 20_000);
        assert_eq!(hound::WavReader::open(&path).unwrap().len(), 20_000);
        assert_eq!(
            crate::audio_toolkit::read_wav_samples(&path).unwrap().len(),
            20_000
        );
    }

    #[test]
    fn a_file_that_is_not_a_wav_is_not_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.wav");
        fs::write(&path, [7u8; 200]).unwrap();
        assert!(repair_wav_header(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), vec![7u8; 200]);
    }

    #[test]
    fn spool_names_round_trip() {
        let name = spool_file_name(1_765_812_345_678, "transcribe_with_post_process");
        assert_eq!(
            parse_spool_file_name(&name),
            Some((
                1_765_812_345_678,
                "transcribe_with_post_process".to_string()
            ))
        );
        assert_eq!(parse_spool_file_name("handy-1.wav"), None);
    }
}
