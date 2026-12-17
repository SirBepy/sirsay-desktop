//! Spoken commands in a finished dictation.
//!
//! Everything here runs on the text after cleanup, so the cleanup model cannot
//! eat a command, and it only ever changes what is pasted: History keeps the
//! text as it was produced.
//!
//! - `new line` / `new paragraph` anywhere in the text become a line break.
//! - `press enter` and `press send` count only as the very last words of the
//!   dictation, so saying them inside a sentence ("please press send the
//!   report tomorrow") never presses a key. They are taken off the text and
//!   handed back as a [`TrailingCommand`] for the caller to act on.

use once_cell::sync::Lazy;
use regex::{Captures, Regex};

/// What a dictation asked to press once its text is pasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailingCommand {
    /// Press Enter right after the paste.
    PressEnter,
    /// Press Enter after a short wait the user can cancel.
    PressSend,
}

/// Which spoken commands the user switched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSettings {
    pub line_breaks: bool,
    pub press_enter: bool,
    pub press_send: bool,
}

/// The final words, case-insensitive. The text before must end at a word edge,
/// and after the second word only spaces and punctuation may follow, which is
/// what cleanup leaves behind ("Press send."). `press sending` has a letter
/// after `send`, so it does not match.
static TRAILING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}\p{N}_'\-])(press\s+(send|enter))[\s\p{P}]*$").unwrap()
});

/// `new line` or `new paragraph` with the commas the model put around it. A
/// comma before it and the comma or full stop after it belong to the command;
/// the previous sentence's own full stop stays.
static BREAK: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)[ \t]*[,;:]?[ \t]*\bnew[ \t]+(line|paragraph)\b[,.;:]?[ \t]*").unwrap()
});

/// A dictation with its trailing command taken off.
#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    pub text: String,
    pub command: Option<TrailingCommand>,
}

/// Takes a trailing `press enter` or `press send` off `text`, if that command
/// is switched on and is the very last thing said.
pub fn take_trailing(text: &str, settings: CommandSettings) -> Parsed {
    let unchanged = || Parsed {
        text: text.to_string(),
        command: None,
    };
    if !settings.press_enter && !settings.press_send {
        return unchanged();
    }
    let Some(caps) = TRAILING.captures(text) else {
        return unchanged();
    };
    let command = if caps[2].eq_ignore_ascii_case("send") {
        TrailingCommand::PressSend
    } else {
        TrailingCommand::PressEnter
    };
    let enabled = match command {
        TrailingCommand::PressSend => settings.press_send,
        TrailingCommand::PressEnter => settings.press_enter,
    };
    if !enabled {
        return unchanged();
    }
    let start = caps.get(1).map_or(0, |m| m.start());
    // What cleanup left between the text and the command (", ", an opening
    // quote) goes with the command; the text's own full stop stays.
    let before = text[..start]
        .trim_end_matches(|c: char| c.is_whitespace() || ",;:-\"\u{201C}([".contains(c));
    Parsed {
        text: before.to_string(),
        command: Some(command),
    }
}

/// Turns `new line` into a line break and `new paragraph` into a blank line.
pub fn apply_line_breaks(text: &str) -> String {
    BREAK
        .replace_all(text, |caps: &Captures| {
            if caps[1].eq_ignore_ascii_case("paragraph") {
                "\n\n"
            } else {
                "\n"
            }
        })
        .into_owned()
}

/// All the spoken commands, in the order that keeps them apart: the trailing
/// command first (so a snippet can never carry one), then line breaks.
pub fn apply(text: &str, settings: CommandSettings) -> Parsed {
    let mut parsed = take_trailing(text, settings);
    if settings.line_breaks {
        parsed.text = apply_line_breaks(&parsed.text);
        // "hello new line press send" must not paste a dangling line break that
        // the Enter then follows.
        if parsed.command.is_some() {
            parsed.text.truncate(parsed.text.trim_end().len());
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: CommandSettings = CommandSettings {
        line_breaks: true,
        press_enter: true,
        press_send: true,
    };

    fn send_only() -> CommandSettings {
        CommandSettings {
            line_breaks: false,
            press_enter: false,
            press_send: true,
        }
    }

    fn parse(text: &str) -> (String, Option<TrailingCommand>) {
        let p = take_trailing(text, ALL);
        (p.text, p.command)
    }

    #[test]
    fn press_send_inside_a_sentence_never_fires() {
        let (text, command) = parse("please press send the report tomorrow");
        assert_eq!(command, None);
        assert_eq!(text, "please press send the report tomorrow");
        assert_eq!(
            parse("I will press send, then wait").1,
            None,
            "words after it"
        );
        assert_eq!(parse("press send at noon").1, None);
    }

    #[test]
    fn press_send_as_the_last_words_fires() {
        assert_eq!(
            parse("ok thanks press send"),
            ("ok thanks".to_string(), Some(TrailingCommand::PressSend))
        );
    }

    #[test]
    fn press_send_survives_cleanup_case_and_punctuation() {
        assert_eq!(
            parse("press send."),
            (String::new(), Some(TrailingCommand::PressSend))
        );
        assert_eq!(
            parse("Thanks, Press Send!"),
            ("Thanks".to_string(), Some(TrailingCommand::PressSend))
        );
        assert_eq!(
            parse("Thanks. Press send."),
            ("Thanks.".to_string(), Some(TrailingCommand::PressSend))
        );
        assert_eq!(
            parse("ok  press   send  \n"),
            ("ok".to_string(), Some(TrailingCommand::PressSend))
        );
        assert_eq!(
            parse("Thanks, \"press send.\""),
            ("Thanks".to_string(), Some(TrailingCommand::PressSend))
        );
    }

    #[test]
    fn a_longer_word_is_not_the_command() {
        assert_eq!(parse("press sending").1, None);
        assert_eq!(parse("press sent").1, None);
        assert_eq!(parse("ok compress send").1, None);
        assert_eq!(parse("ok press sender").1, None);
        assert_eq!(parse("press entering").1, None);
        // The bare word never counts.
        assert_eq!(parse("ok send").1, None);
        assert_eq!(parse("send").1, None);
        assert_eq!(parse("please send").1, None);
    }

    #[test]
    fn press_enter_at_the_end_fires_and_is_taken_off() {
        assert_eq!(
            parse("run the tests press enter"),
            (
                "run the tests".to_string(),
                Some(TrailingCommand::PressEnter)
            )
        );
        assert_eq!(parse("press enter in the box").1, None);
    }

    #[test]
    fn a_command_that_is_switched_off_stays_in_the_text() {
        let p = take_trailing(
            "ok thanks press send",
            CommandSettings {
                press_send: false,
                ..ALL
            },
        );
        assert_eq!(p.command, None);
        assert_eq!(p.text, "ok thanks press send");
        let p = take_trailing("run it press enter", send_only());
        assert_eq!(p.command, None);
        assert_eq!(p.text, "run it press enter");
        // Switching one off does not stop the other.
        let p = take_trailing("ok press send", send_only());
        assert_eq!(p.command, Some(TrailingCommand::PressSend));
    }

    #[test]
    fn only_the_last_command_counts() {
        assert_eq!(
            parse("press send then press enter"),
            (
                "press send then".to_string(),
                Some(TrailingCommand::PressEnter)
            )
        );
    }

    #[test]
    fn new_line_and_new_paragraph_become_breaks() {
        assert_eq!(apply_line_breaks("Hello new line world"), "Hello\nworld");
        assert_eq!(
            apply_line_breaks("Hello new paragraph world"),
            "Hello\n\nworld"
        );
    }

    #[test]
    fn breaks_absorb_the_punctuation_cleanup_put_around_them() {
        assert_eq!(
            apply_line_breaks("Hello. New line. How are you?"),
            "Hello.\nHow are you?"
        );
        assert_eq!(
            apply_line_breaks("Dear Sam, new paragraph, thanks"),
            "Dear Sam\n\nthanks"
        );
        assert_eq!(apply_line_breaks("One NEW LINE two"), "One\ntwo");
    }

    #[test]
    fn breaks_need_whole_words() {
        assert_eq!(apply_line_breaks("a new lines list"), "a new lines list");
        assert_eq!(apply_line_breaks("renew linear"), "renew linear");
        assert_eq!(apply_line_breaks("a newline"), "a newline");
    }

    #[test]
    fn apply_takes_the_trailing_command_before_breaks() {
        let p = apply("Hello new line world press send.", ALL);
        assert_eq!(p.text, "Hello\nworld");
        assert_eq!(p.command, Some(TrailingCommand::PressSend));
        let p = apply(
            "Hello new line world",
            CommandSettings {
                line_breaks: false,
                ..ALL
            },
        );
        assert_eq!(p.text, "Hello new line world");
    }

    #[test]
    fn a_break_right_before_the_command_leaves_no_dangling_newline() {
        let p = apply("hello new line press send", ALL);
        assert_eq!(p.text, "hello");
        assert_eq!(p.command, Some(TrailingCommand::PressSend));
        // Without a command the break stays.
        assert_eq!(apply("hello new line", ALL).text, "hello\n");
    }
}
