//! A meeting's second track: what the computer plays (the other people on a
//! call), recorded from the default output device. On Windows that is WASAPI
//! loopback, which handy-cpal (the audio library handy-recorder is built on)
//! turns on when an output device is opened as an input. handy-recorder itself
//! only lists microphones, so this opens the output device directly.
//!
//! The track is written to its own 16 kHz mono WAV, on the same clock as the
//! microphone's, so a line's time means the same in both.

use anyhow::{anyhow, Result};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::meeting::{spawn_writer, Msg};
use crate::audio_toolkit::audio::Resampled;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;

/// How far behind the clock the written audio may fall before silence is
/// added to catch up. Callbacks arrive in bursts, so anything under this is
/// jitter, not a gap.
const GAP_TOLERANCE_SAMPLES: u64 = WHISPER_SAMPLE_RATE as u64 / 4;

/// Silence is sent to the writer in pieces of this many samples, so a long
/// quiet stretch is never one huge buffer.
const SILENCE_PIECE_SAMPLES: usize = 60 * WHISPER_SAMPLE_RATE as usize;

/// Keeps a track on the meeting's clock. The OS delivers loopback audio only
/// while something plays, so a quiet stretch has no samples at all: the
/// silence is written in when the next audio arrives.
#[derive(Default)]
pub struct Timeline {
    written: u64,
}

impl Timeline {
    #[cfg(test)]
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Records a frame of `incoming` samples that has just been captured,
    /// `elapsed` after the meeting clock started. Returns how many samples of
    /// silence belong before it.
    pub fn gap_before(&mut self, elapsed: Duration, incoming: usize) -> usize {
        let now = (elapsed.as_secs_f64() * f64::from(WHISPER_SAMPLE_RATE)) as u64;
        let starts_at = now.saturating_sub(incoming as u64);
        let gap = starts_at.saturating_sub(self.written);
        let gap = if gap > GAP_TOLERANCE_SAMPLES { gap } else { 0 };
        self.written += gap + incoming as u64;
        gap as usize
    }

    /// Records `samples` of silence that were written to reach a length.
    pub fn pad_to(&mut self, target: u64) -> u64 {
        let pad = target.saturating_sub(self.written);
        self.written += pad;
        pad
    }
}

/// What the capture callback works on, shared with `finish` so the track can
/// be padded to the microphone's length when the meeting ends.
struct Capture {
    resampler: Resampled,
    timeline: Timeline,
    /// Set by the microphone's first frame; audio before that is dropped, so
    /// both tracks' second 0 is the same moment.
    anchor: Arc<OnceLock<Instant>>,
    tx: Sender<Msg>,
}

impl Capture {
    fn push(&mut self, interleaved: &[f32], channels: usize) {
        let Some(anchor) = self.anchor.get() else {
            return;
        };
        let channels = channels.max(1);
        if let Err(e) = self.resampler.push(
            interleaved
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        ) {
            log::warn!("System audio could not be resampled: {e:#}");
            return;
        }
        let frame = self.resampler.drain();
        if frame.is_empty() {
            return;
        }
        let gap = self.timeline.gap_before(anchor.elapsed(), frame.len());
        // A failed send means the writer died; `finish` reports its error.
        if gap > 0 {
            send_silence(&self.tx, gap);
        }
        let _ = self.tx.send(Msg::Frame(frame));
    }
}

fn send_silence(tx: &Sender<Msg>, mut samples: usize) {
    while samples > 0 {
        let piece = samples.min(SILENCE_PIECE_SAMPLES);
        let _ = tx.send(Msg::Frame(vec![0.0; piece]));
        samples -= piece;
    }
}

/// A running second track.
pub struct LoopbackTrack {
    /// Ends the thread that owns the audio stream.
    stop: Sender<()>,
    stream_thread: JoinHandle<()>,
    capture: Arc<Mutex<Capture>>,
    writer: JoinHandle<Result<u64>>,
    tx: Sender<Msg>,
}

impl LoopbackTrack {
    /// Starts recording the default output device into a WAV at `path`.
    /// `anchor` is the meeting clock, set by the microphone's first frame.
    pub fn start(path: &Path, anchor: Arc<OnceLock<Instant>>) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let writer = spawn_writer(path, rx)?;
        // The stream lives on its own thread: some platforms' streams are not
        // `Send`, and dropping it there is what stops the capture.
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop, stop_rx) = mpsc::channel();
        let thread_tx = tx.clone();
        let stream_thread = std::thread::Builder::new()
            .name("meeting-loopback".into())
            .spawn(move || {
                let stream = open_stream(thread_tx, anchor);
                match stream {
                    Ok((stream, capture)) => {
                        let _ = ready_tx.send(Ok(capture));
                        let _ = stop_rx.recv();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| anyhow!("Failed to start the system audio thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(capture)) => Ok(Self {
                stop,
                stream_thread,
                capture,
                writer,
                tx,
            }),
            failure => {
                let _ = stream_thread.join();
                let _ = tx.send(Msg::Finish);
                let _ = writer.join();
                std::fs::remove_file(path).ok();
                Err(match failure {
                    Ok(Err(e)) => e,
                    _ => anyhow!("The system audio thread stopped before it was ready"),
                })
            }
        }
    }

    /// Stops capturing and closes the file, padded with silence to
    /// `target_samples` so it is as long as the microphone's track. Returns
    /// the samples written.
    pub fn finish(self, target_samples: u64) -> Result<u64> {
        let _ = self.stop.send(());
        let _ = self.stream_thread.join();
        // The stream is gone, so nothing else sends from here on.
        {
            let mut capture = self.capture.lock().unwrap_or_else(|p| p.into_inner());
            let pad = capture.timeline.pad_to(target_samples);
            send_silence(&self.tx, pad as usize);
        }
        let _ = self.tx.send(Msg::Finish);
        self.writer
            .join()
            .map_err(|_| anyhow!("The system audio writer crashed"))?
    }
}

#[cfg(windows)]
fn open_stream(
    tx: Sender<Msg>,
    anchor: Arc<OnceLock<Instant>>,
) -> Result<(cpal::Stream, Arc<Mutex<Capture>>)> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("No output device to record the system audio from"))?;
    let config = device
        .default_output_config()
        .map_err(|e| anyhow!("Failed to read the output device's format: {e}"))?;
    // Shared-mode WASAPI always mixes in 32-bit float.
    if config.sample_format() != cpal::SampleFormat::F32 {
        return Err(anyhow!(
            "The output device's format ({:?}) is not supported",
            config.sample_format()
        ));
    }
    let stream_config = config.config();
    let channels = usize::from(stream_config.channels);
    let capture = Arc::new(Mutex::new(Capture {
        resampler: Resampled::new(stream_config.sample_rate)?,
        timeline: Timeline::default(),
        anchor,
        tx,
    }));
    let callback_capture = Arc::clone(&capture);
    // An output device opened for input is recorded in loopback mode.
    let stream = device
        .build_input_stream(
            stream_config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                callback_capture
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(data, channels);
            },
            |e| log::warn!("System audio capture error: {e}"),
            None,
        )
        .map_err(|e| anyhow!("Failed to record the system audio: {e}"))?;
    stream
        .play()
        .map_err(|e| anyhow!("Failed to start recording the system audio: {e}"))?;
    Ok((stream, capture))
}

#[cfg(not(windows))]
fn open_stream(
    _tx: Sender<Msg>,
    _anchor: Arc<OnceLock<Instant>>,
) -> Result<((), Arc<Mutex<Capture>>)> {
    Err(anyhow!(
        "Recording system audio is only supported on Windows"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = WHISPER_SAMPLE_RATE as usize;

    #[test]
    fn audio_that_keeps_up_with_the_clock_gets_no_silence() {
        let mut t = Timeline::default();
        // Ten 100 ms frames, each delivered as its last sample is captured.
        for i in 1..=10 {
            let gap = t.gap_before(Duration::from_millis(100 * i), RATE / 10);
            assert_eq!(gap, 0);
        }
        assert_eq!(t.written(), RATE as u64);
    }

    #[test]
    fn a_quiet_stretch_is_filled_when_audio_returns() {
        let mut t = Timeline::default();
        assert_eq!(t.gap_before(Duration::from_millis(100), RATE / 10), 0);
        // Nothing plays for 5 s, then 100 ms of audio ends at 5.2 s: it
        // starts at 5.1 s, 5.0 s after the 0.1 s already written.
        let gap = t.gap_before(Duration::from_millis(5_200), RATE / 10);
        assert_eq!(gap, 5 * RATE);
        assert_eq!(t.written(), (RATE / 10 + 5 * RATE + RATE / 10) as u64);
    }

    #[test]
    fn jitter_under_a_quarter_second_is_not_a_gap() {
        let mut t = Timeline::default();
        assert_eq!(t.gap_before(Duration::from_millis(100), RATE / 10), 0);
        // The next frame is 200 ms late.
        assert_eq!(t.gap_before(Duration::from_millis(400), RATE / 10), 0);
    }

    #[test]
    fn the_track_is_padded_to_the_microphones_length() {
        let mut t = Timeline::default();
        t.gap_before(Duration::from_millis(100), RATE / 10);
        assert_eq!(t.pad_to(RATE as u64), (RATE - RATE / 10) as u64);
        assert_eq!(t.written(), RATE as u64);
        // Already longer: nothing to add.
        assert_eq!(t.pad_to(10), 0);
    }
}
