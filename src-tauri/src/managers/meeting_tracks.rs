//! Joins a meeting's two transcripts, the microphone's (Me) and the system
//! audio's (Them), into one list in time order. The microphone also hears
//! the speakers, so a line it wrote that the system audio already holds is
//! an echo and is dropped.

use std::collections::HashSet;

use crate::managers::transcription::TimedParagraph;

/// Who spoke a paragraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    Me,
    Them,
}

impl Speaker {
    pub fn label(self) -> &'static str {
        match self {
            Self::Me => "Me",
            Self::Them => "Them",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpokenParagraph {
    pub start_secs: f64,
    pub speaker: Speaker,
    pub text: String,
}

/// How much of a microphone line's text must already be in the system
/// audio's text over the same seconds for the line to count as an echo.
const ECHO_SHARE: f64 = 0.6;

/// Characters of a text that make up one comparison piece. Longer than a
/// common word, so two different sentences rarely share many of them, and
/// independent of spaces, so it also works for languages written without.
const GRAM_CHARS: usize = 5;

/// A line shorter than this (letters and digits only) is never judged an
/// echo: "yes" or "ok" says too little to tell it from a reply.
const MIN_ECHO_CHARS: usize = 12;

/// A microphone line is only compared with system audio this close after it
/// starts. A line that ends a long quiet stretch would otherwise be compared
/// with minutes of the other side's words, and a common phrase could pass for
/// an echo of them.
const MAX_ECHO_SPAN_SECS: f64 = 60.0;

/// The peak below which a track holds no sound worth transcribing: a system
/// track while nothing played is silence, and a speech model run on it
/// invents lines.
const SILENCE_PEAK: f32 = 0.002;

/// Whether a track is silent end to end.
pub fn is_silent(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.abs() < SILENCE_PEAK)
}

/// Each paragraph runs until the next one in its track starts, the last until
/// the track ends.
fn spans(paragraphs: &[TimedParagraph], track_secs: f64) -> Vec<(f64, f64)> {
    paragraphs
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let end = paragraphs
                .get(i + 1)
                .map_or(track_secs, |next| next.start_secs);
            (p.start_secs, end.max(p.start_secs))
        })
        .collect()
}

/// The text with only lowercase letters and digits left.
fn squash(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn grams(chars: &[char]) -> Vec<&[char]> {
    chars.windows(GRAM_CHARS).collect()
}

/// Whether `heard` (what the microphone wrote) is mostly contained in
/// `played` (what the system audio wrote over the same seconds).
pub fn is_echo(heard: &str, played: &str) -> bool {
    let heard = squash(heard);
    if heard.len() < MIN_ECHO_CHARS {
        return false;
    }
    let played = squash(played);
    let played_grams: HashSet<&[char]> = grams(&played).into_iter().collect();
    let heard_grams = grams(&heard);
    let shared = heard_grams
        .iter()
        .filter(|g| played_grams.contains(*g))
        .count();
    shared as f64 / heard_grams.len() as f64 >= ECHO_SHARE
}

/// Both tracks in time order (Me before Them at the same second), without
/// the microphone lines that are an echo of the system audio.
pub fn merge(
    me: Vec<TimedParagraph>,
    me_secs: f64,
    them: Vec<TimedParagraph>,
    them_secs: f64,
) -> Vec<SpokenParagraph> {
    let me_spans = spans(&me, me_secs);
    let them_spans = spans(&them, them_secs);

    let mut merged: Vec<SpokenParagraph> = Vec::with_capacity(me.len() + them.len());
    for (line, &(start, end)) in me.iter().zip(&me_spans) {
        let end = end.min(start + MAX_ECHO_SPAN_SECS);
        // The same audio is in whichever system paragraphs overlap these
        // seconds, however each track cut its chunks.
        let played = them
            .iter()
            .zip(&them_spans)
            .filter(|(_, &(s, e))| s < end && e > start)
            .map(|(p, _)| p.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if is_echo(&line.text, &played) {
            continue;
        }
        merged.push(SpokenParagraph {
            start_secs: line.start_secs,
            speaker: Speaker::Me,
            text: line.text.clone(),
        });
    }
    merged.extend(them.into_iter().map(|p| SpokenParagraph {
        start_secs: p.start_secs,
        speaker: Speaker::Them,
        text: p.text,
    }));
    // Stable: Me stays before Them when they start together.
    merged.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start_secs: f64, text: &str) -> TimedParagraph {
        TimedParagraph {
            start_secs,
            text: text.to_string(),
        }
    }

    #[test]
    fn lines_from_both_tracks_come_out_in_time_order() {
        let merged = merge(
            vec![
                line(0.0, "Welcome everyone, shall we start with the budget?"),
                line(40.0, "Thanks, I will write that down for the notes."),
            ],
            60.0,
            vec![
                line(
                    15.0,
                    "Sure. The budget went over by ten percent last quarter.",
                ),
                line(50.0, "We can look at hiring after the break."),
            ],
            60.0,
        );
        let order: Vec<(f64, Speaker)> = merged.iter().map(|p| (p.start_secs, p.speaker)).collect();
        assert_eq!(
            order,
            vec![
                (0.0, Speaker::Me),
                (15.0, Speaker::Them),
                (40.0, Speaker::Me),
                (50.0, Speaker::Them)
            ]
        );
    }

    #[test]
    fn the_microphone_hearing_the_speakers_is_not_written_twice() {
        // The microphone's version is a little off, as speaker sound is.
        let merged = merge(
            vec![line(
                10.0,
                "the budget went over by 10 percent last quarter",
            )],
            30.0,
            vec![line(
                9.0,
                "Sure. The budget went over by ten percent last quarter.",
            )],
            30.0,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].speaker, Speaker::Them);
    }

    #[test]
    fn my_own_words_survive_while_the_other_side_talks() {
        let merged = merge(
            vec![line(
                10.0,
                "I disagree, we should hire two more engineers first",
            )],
            30.0,
            vec![line(
                8.0,
                "The budget went over by ten percent last quarter, so hiring waits.",
            )],
            30.0,
        );
        // Them started first, at 8 s.
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1].speaker, Speaker::Me);
    }

    #[test]
    fn an_echo_only_counts_against_system_audio_from_the_same_seconds() {
        // Same words, but the other side said them a minute earlier.
        let merged = merge(
            vec![line(
                90.0,
                "the budget went over by ten percent last quarter",
            )],
            120.0,
            vec![
                line(
                    0.0,
                    "Sure. The budget went over by ten percent last quarter.",
                ),
                line(30.0, "Anything else before we move on to something new?"),
            ],
            60.0,
        );
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn a_line_after_a_long_quiet_stretch_is_not_compared_with_all_of_it() {
        // The microphone has one line, then nothing for 5 minutes. The other
        // side says the same words 2 minutes in: too far from the line to be
        // what the microphone heard.
        let merged = merge(
            vec![line(
                0.0,
                "the budget went over by ten percent last quarter",
            )],
            300.0,
            vec![line(
                120.0,
                "Sure. The budget went over by ten percent last quarter.",
            )],
            300.0,
        );
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn a_track_with_no_sound_is_silent() {
        assert!(is_silent(&[0.0, 0.001, -0.0015]));
        assert!(!is_silent(&[0.0, 0.05, -0.0015]));
        assert!(is_silent(&[]));
    }

    #[test]
    fn short_replies_are_never_dropped_as_echo() {
        assert!(!is_echo("Okay.", "Okay. That is the plan for next week."));
        assert!(is_echo(
            "that is the plan for next week",
            "Okay. That is the plan for next week."
        ));
    }

    #[test]
    fn a_text_without_spaces_can_still_be_an_echo() {
        assert!(is_echo(
            "今日の会議はここで終わりにします",
            "はい、今日の会議はここで終わりにします。"
        ));
    }

    #[test]
    fn an_empty_system_track_changes_nothing() {
        let merged = merge(
            vec![line(0.0, "Only me talking in this one.")],
            5.0,
            vec![],
            5.0,
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].speaker, Speaker::Me);
    }
}
