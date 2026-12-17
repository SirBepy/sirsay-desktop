//! Snippets: a spoken trigger phrase that expands to a longer text, such as
//! "my address" to the full address. They live in their own `snippets.json` in
//! the app data folder, apart from settings and from the glossary.
//!
//! A trigger matches whole words only and without regard to case, on the text
//! after cleanup, and is replaced in place. Replaced text is never scanned
//! again, so an expansion cannot trigger another snippet. None ship by default.

use regex::Regex;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::path::Path;

/// Version of the JSON shape, for a reader that meets a newer file.
const SNIPPETS_VERSION: u32 = 1;
const MAX_TRIGGER_CHARS: usize = 80;
const MAX_EXPANSION_CHARS: usize = 5_000;
const MAX_SNIPPETS: usize = 500;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct Snippet {
    /// The words said. Matched whole-word, any case.
    pub trigger: String,
    /// The text that replaces them. May have several lines.
    pub expansion: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct Snippets {
    #[serde(default = "snippets_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<Snippet>,
}

fn snippets_version() -> u32 {
    SNIPPETS_VERSION
}

impl Default for Snippets {
    fn default() -> Self {
        Self {
            version: SNIPPETS_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Why a snippet could not be saved. The frontend maps the code to text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetError {
    Empty,
    TooLong,
    TooMany,
    /// Starts or ends with something other than a letter or digit, which a
    /// whole-word match cannot anchor on.
    Invalid,
    Duplicate,
    NotFound,
}

impl SnippetError {
    pub fn code(self) -> &'static str {
        match self {
            SnippetError::Empty => "empty",
            SnippetError::TooLong => "too_long",
            SnippetError::TooMany => "too_many",
            SnippetError::Invalid => "invalid",
            SnippetError::Duplicate => "duplicate",
            SnippetError::NotFound => "not_found",
        }
    }
}

/// Case and spacing differences never make two triggers different.
fn key(trigger: &str) -> String {
    clean(trigger).to_lowercase()
}

fn clean(trigger: &str) -> String {
    trigger.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Snippets {
    fn find(&self, trigger: &str) -> Option<usize> {
        let wanted = key(trigger);
        self.entries.iter().position(|s| key(&s.trigger) == wanted)
    }

    /// Adds a snippet, or replaces the one called `original` when editing.
    pub fn save_entry(
        &mut self,
        original: Option<&str>,
        snippet: Snippet,
    ) -> Result<(), SnippetError> {
        let trigger = clean(&snippet.trigger);
        if trigger.is_empty() || snippet.expansion.trim().is_empty() {
            return Err(SnippetError::Empty);
        }
        if trigger.chars().count() > MAX_TRIGGER_CHARS
            || snippet.expansion.chars().count() > MAX_EXPANSION_CHARS
        {
            return Err(SnippetError::TooLong);
        }
        let anchored = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if !anchored(trigger.chars().next()) || !anchored(trigger.chars().next_back()) {
            return Err(SnippetError::Invalid);
        }
        let entry = Snippet {
            trigger,
            expansion: snippet.expansion,
        };

        let existing = match original {
            Some(original) => Some(self.find(original).ok_or(SnippetError::NotFound)?),
            None => None,
        };
        if let Some(found) = self.find(&entry.trigger) {
            if Some(found) != existing {
                return Err(SnippetError::Duplicate);
            }
        }
        match existing {
            Some(index) => self.entries[index] = entry,
            None if self.entries.len() >= MAX_SNIPPETS => return Err(SnippetError::TooMany),
            None => self.entries.push(entry),
        }
        Ok(())
    }

    pub fn delete_entry(&mut self, trigger: &str) -> Result<(), SnippetError> {
        let index = self.find(trigger).ok_or(SnippetError::NotFound)?;
        self.entries.remove(index);
        Ok(())
    }

    /// Replaces every trigger in `text` with its expansion. Longer triggers win
    /// over a shorter one they contain.
    pub fn expand(&self, text: &str) -> String {
        if self.entries.is_empty() {
            return text.to_string();
        }
        let mut entries: Vec<&Snippet> = self.entries.iter().collect();
        entries.sort_by_key(|s| std::cmp::Reverse(clean(&s.trigger).chars().count()));
        // Words may be separated by any run of whitespace, since the speech
        // model puts one space but a line break may sit between them.
        let alternatives: Vec<String> = entries
            .iter()
            .map(|s| {
                clean(&s.trigger)
                    .split(' ')
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join(r"\s+")
            })
            .collect();
        // `\b` is a Unicode word edge, so "sig" never matches inside "signature".
        let Ok(pattern) = Regex::new(&format!(r"(?i)\b(?:{})\b", alternatives.join("|"))) else {
            return text.to_string();
        };
        let by_key: HashMap<String, &str> = entries
            .iter()
            .map(|s| (key(&s.trigger), s.expansion.as_str()))
            .collect();
        pattern
            .replace_all(text, |caps: &regex::Captures| {
                by_key
                    .get(&key(&caps[0]))
                    .map_or_else(|| caps[0].to_string(), |expansion| expansion.to_string())
            })
            .into_owned()
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        // Notepad saves a byte order mark, which serde_json rejects.
        serde_json::from_str(json.trim_start_matches('\u{feff}'))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// Reads the file. A missing file is no snippets; a file that cannot be
    /// read as snippets is an error, so a later save never overwrites it.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(json) => Self::from_json(&json).map_err(|e| format!("snippets.json: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("snippets.json: {e}")),
        }
    }

    /// Writes beside the file first and renames over it, so a crash mid-write
    /// leaves the old snippets whole.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, self.to_json()).map_err(|e| format!("snippets.json: {e}"))?;
        std::fs::rename(&temp, path).map_err(|e| format!("snippets.json: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(trigger: &str, expansion: &str) -> Snippet {
        Snippet {
            trigger: trigger.to_string(),
            expansion: expansion.to_string(),
        }
    }

    fn with(entries: &[(&str, &str)]) -> Snippets {
        Snippets {
            entries: entries.iter().map(|(t, e)| snippet(t, e)).collect(),
            ..Snippets::default()
        }
    }

    #[test]
    fn none_ship_by_default() {
        assert!(Snippets::default().entries.is_empty());
        assert_eq!(Snippets::default().expand("my address"), "my address");
    }

    #[test]
    fn a_trigger_expands_in_place_whatever_the_case() {
        let s = with(&[("my address", "1 Main St\nTown")]);
        assert_eq!(
            s.expand("Send it to My Address, please."),
            "Send it to 1 Main St\nTown, please."
        );
        assert_eq!(s.expand("my   address"), "1 Main St\nTown");
    }

    #[test]
    fn a_trigger_inside_a_longer_word_does_not_expand() {
        let s = with(&[("sig", "Best regards, Joe")]);
        assert_eq!(
            s.expand("the signature and a design"),
            "the signature and a design"
        );
        assert_eq!(s.expand("unsig sigs"), "unsig sigs");
        assert_eq!(s.expand("add my sig."), "add my Best regards, Joe.");
        assert_eq!(s.expand("sig"), "Best regards, Joe");
    }

    #[test]
    fn a_multi_word_trigger_needs_all_its_words() {
        let s = with(&[("my email", "joe@example.com")]);
        assert_eq!(s.expand("my emails are many"), "my emails are many");
        assert_eq!(s.expand("send my email now"), "send joe@example.com now");
    }

    #[test]
    fn the_longer_trigger_wins_and_expansions_are_not_rescanned() {
        let s = with(&[
            ("sig", "see my address"),
            ("my address", "ADDR"),
            ("my address book", "BOOK"),
        ]);
        assert_eq!(s.expand("my address book"), "BOOK");
        // "see my address" came from an expansion, so it stays as written.
        assert_eq!(s.expand("sig"), "see my address");
    }

    #[test]
    fn an_expansion_with_special_characters_is_pasted_literally() {
        let s = with(&[("price", "cost $1 \\n ${x} $0")]);
        assert_eq!(s.expand("the price"), "the cost $1 \\n ${x} $0");
    }

    #[test]
    fn triggers_with_regex_characters_match_literally() {
        let s = with(&[("c plus", "C++"), ("a.b", "X")]);
        assert_eq!(s.expand("axb"), "axb");
        assert_eq!(s.expand("a.b"), "X");
    }

    #[test]
    fn save_entry_adds_edits_and_refuses_bad_ones() {
        let mut s = Snippets::default();
        s.save_entry(None, snippet("  My   Address ", "home"))
            .unwrap();
        assert_eq!(s.entries[0].trigger, "My Address");
        assert_eq!(
            s.save_entry(None, snippet("my address", "other")),
            Err(SnippetError::Duplicate)
        );
        assert_eq!(
            s.save_entry(None, snippet("  ", "x")),
            Err(SnippetError::Empty)
        );
        assert_eq!(
            s.save_entry(None, snippet("x", "  ")),
            Err(SnippetError::Empty)
        );
        assert_eq!(
            s.save_entry(None, snippet("-dash", "x")),
            Err(SnippetError::Invalid)
        );
        assert_eq!(
            s.save_entry(Some("nope"), snippet("x", "y")),
            Err(SnippetError::NotFound)
        );
        s.save_entry(Some("my address"), snippet("my address", "new home"))
            .unwrap();
        assert_eq!(s.entries.len(), 1);
        assert_eq!(s.entries[0].expansion, "new home");
        s.delete_entry("MY ADDRESS").unwrap();
        assert!(s.entries.is_empty());
        assert_eq!(s.delete_entry("my address"), Err(SnippetError::NotFound));
    }

    #[test]
    fn json_shape_is_stable() {
        let s = with(&[("sig", "Best,\nJoe")]);
        let value: serde_json::Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "version": 1,
                "entries": [{"trigger": "sig", "expansion": "Best,\nJoe"}]
            })
        );
        assert_eq!(Snippets::from_json(&s.to_json()).unwrap(), s);
        // A file edited in Notepad starts with a byte order mark.
        assert_eq!(
            Snippets::from_json(&format!("\u{feff}{}", s.to_json())).unwrap(),
            s
        );
    }

    #[test]
    fn the_file_round_trips_and_a_broken_one_is_never_overwritten_by_load() {
        let dir = std::env::temp_dir().join(format!("sirsay-snippets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("snippets.json");
        assert_eq!(Snippets::load(&path).unwrap(), Snippets::default());

        let s = with(&[("sig", "Best,\nJoe")]);
        s.save(&path).unwrap();
        assert_eq!(Snippets::load(&path).unwrap(), s);

        std::fs::write(&path, "not json").unwrap();
        assert!(Snippets::load(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
