//! The user's glossary: how Handy spells the words this person says.
//!
//! One entry says "write X; the speech model often hears it as Y or Z".
//! Entries are typed in by hand or learned silently when the user corrects a
//! History entry. Everything about the glossary lives here: the data shape,
//! the find-and-replace, the learning from an edit and the names line for the
//! cleanup prompt. The shape serializes to a stable JSON document
//! ([`Glossary::to_json`]) so a later sync step can keep it as `glossary.json`
//! and read it back in another app.

use serde::{Deserialize, Serialize};
use specta::Type;

/// Version of the JSON shape, for a reader that meets a newer file.
const GLOSSARY_VERSION: u32 = 1;

/// Spans longer than this many words are never learned: a rewritten sentence
/// is an edit, not a spelling.
const MAX_LEARNED_WORDS: usize = 3;
const MAX_LEARNED_CHARS: usize = 40;
const MAX_ENTRY_CHARS: usize = 80;
/// The names line stays short: every name costs prompt tokens on each dictation.
pub const NAMES_LINE_MAX: usize = 15;
/// Edits whose changed middle is larger than this many token pairs are not
/// diffed: a meeting transcript pasted over is not a correction.
const MAX_DIFF_CELLS: usize = 250_000;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type, Default)]
#[serde(rename_all = "lowercase")]
pub enum GlossarySource {
    /// Learned from a correction in History.
    Learned,
    /// Typed in by the user (or carried over from the old custom words list).
    #[default]
    Manual,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct GlossaryEntry {
    /// The spelling to produce.
    pub write: String,
    /// Spellings the speech model produces for it. Empty for a word that is
    /// only matched by sound.
    #[serde(default)]
    pub heard: Vec<String>,
    #[serde(default)]
    pub source: GlossarySource,
}

/// A learned spelling the user threw away. It is never learned again.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct BlockedLearning {
    pub heard: String,
    pub write: String,
}

/// One spelling learned from an edit, kept so the edit can be undone.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct LearnedWord {
    pub write: String,
    pub heard: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct Glossary {
    #[serde(default = "glossary_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<GlossaryEntry>,
    #[serde(default)]
    pub blocked: Vec<BlockedLearning>,
}

fn glossary_version() -> u32 {
    GLOSSARY_VERSION
}

impl Default for Glossary {
    fn default() -> Self {
        Self {
            version: GLOSSARY_VERSION,
            entries: Vec::new(),
            blocked: Vec::new(),
        }
    }
}

/// Why an entry could not be saved. The frontend maps the code to text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryError {
    Empty,
    TooLong,
    Duplicate,
    NotFound,
}

impl EntryError {
    pub fn code(self) -> &'static str {
        match self {
            EntryError::Empty => "empty",
            EntryError::TooLong => "too_long",
            EntryError::Duplicate => "duplicate",
            EntryError::NotFound => "not_found",
        }
    }
}

/// Case and spacing differences never make two spellings different entries.
fn key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Glossary {
    /// The glossary as the stable JSON document a sync step stores.
    // No caller yet: the sync step is a later one, and the tests pin this shape.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Carries the old plain custom words over: each becomes a manual entry
    /// with no heard spelling. Words already present are skipped, so running
    /// this twice changes nothing.
    pub fn import_words(&mut self, words: &[String]) {
        for word in words {
            let word = clean(word);
            if !word.is_empty() && self.find(&word).is_none() {
                self.entries.push(GlossaryEntry {
                    write: word,
                    heard: Vec::new(),
                    source: GlossarySource::Manual,
                });
            }
        }
    }

    fn find(&self, write: &str) -> Option<usize> {
        let wanted = key(write);
        self.entries.iter().position(|e| key(&e.write) == wanted)
    }

    /// The spellings the fuzzy sound match and the model's vocabulary use.
    pub fn words(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.write.clone()).collect()
    }

    /// Adds an entry, or replaces the one called `original_write` when editing.
    /// Replacing a learned entry's spelling blocks the old pair, since the
    /// user just said it was wrong.
    pub fn save_entry(
        &mut self,
        original_write: Option<&str>,
        entry: GlossaryEntry,
    ) -> Result<(), EntryError> {
        let write = clean(&entry.write);
        if write.is_empty() {
            return Err(EntryError::Empty);
        }
        let mut heard: Vec<String> = Vec::new();
        for h in &entry.heard {
            let h = clean(h);
            if h.is_empty() || key(&h) == key(&write) {
                continue;
            }
            if h.chars().count() > MAX_ENTRY_CHARS {
                return Err(EntryError::TooLong);
            }
            if !heard.iter().any(|seen| key(seen) == key(&h)) {
                heard.push(h);
            }
        }
        if write.chars().count() > MAX_ENTRY_CHARS {
            return Err(EntryError::TooLong);
        }
        let entry = GlossaryEntry {
            write,
            heard,
            source: entry.source,
        };

        let existing = match original_write {
            Some(original) => Some(self.find(original).ok_or(EntryError::NotFound)?),
            None => None,
        };
        if let Some(found) = self.find(&entry.write) {
            if Some(found) != existing {
                return Err(EntryError::Duplicate);
            }
        }
        match existing {
            Some(index) => {
                let old = std::mem::replace(&mut self.entries[index], entry);
                self.block_removed(&old, index);
            }
            None => self.entries.push(entry),
        }
        Ok(())
    }

    /// Deletes the entry. A learned one is blocked so it is not learned again.
    pub fn delete_entry(&mut self, write: &str) -> Result<(), EntryError> {
        let index = self.find(write).ok_or(EntryError::NotFound)?;
        let old = self.entries.remove(index);
        self.block_removed(&old, usize::MAX);
        Ok(())
    }

    /// Blocks every learned (heard, write) pair of `old` that the entry now at
    /// `index` (if any) no longer holds.
    fn block_removed(&mut self, old: &GlossaryEntry, index: usize) {
        if old.source != GlossarySource::Learned {
            return;
        }
        let lost: Vec<&String> = old
            .heard
            .iter()
            .filter(|heard| {
                !self.entries.get(index).is_some_and(|e| {
                    key(&e.write) == key(&old.write) && e.heard.iter().any(|h| key(h) == key(heard))
                })
            })
            .collect();
        for heard in lost {
            self.block(heard, &old.write);
        }
    }

    fn block(&mut self, heard: &str, write: &str) {
        if !self.is_blocked(heard, write) {
            self.blocked.push(BlockedLearning {
                heard: clean(heard),
                write: clean(write),
            });
        }
    }

    fn is_blocked(&self, heard: &str, write: &str) -> bool {
        self.blocked
            .iter()
            .any(|b| key(&b.heard) == key(heard) && key(&b.write) == key(write))
    }

    /// Takes back what an edit learned, and blocks it: the user looked at it
    /// and said no, so the same correction must not come back.
    pub fn undo_learned(&mut self, learned: &[LearnedWord]) {
        for word in learned {
            if let Some(index) = self.find(&word.write) {
                let entry = &mut self.entries[index];
                entry.heard.retain(|h| key(h) != key(&word.heard));
                if entry.source == GlossarySource::Learned && entry.heard.is_empty() {
                    self.entries.remove(index);
                }
            }
            self.block(&word.heard, &word.write);
        }
    }

    /// Up to [`NAMES_LINE_MAX`] spellings for the cleanup prompt, spellings the
    /// model has been getting wrong first, newest first.
    pub fn names(&self) -> Vec<&str> {
        let newest_first = || self.entries.iter().rev();
        newest_first()
            .filter(|e| !e.heard.is_empty())
            .chain(newest_first().filter(|e| e.heard.is_empty()))
            .map(|e| e.write.as_str())
            .filter(|w| w.chars().count() <= MAX_ENTRY_CHARS)
            .take(NAMES_LINE_MAX)
            .collect()
    }

    /// The sentence appended to the cleanup prompt, or `None` with no names.
    pub fn names_line(&self) -> Option<String> {
        let names = self.names();
        if names.is_empty() {
            return None;
        }
        Some(format!(
            "Names and terms the speaker uses, spell them exactly like this when they come up: {}.",
            names.join(", ")
        ))
    }

    /// Replaces every heard spelling in `text` with what to write. Matches
    /// whole words without regard to case, also with a plural `s` or `'s` on
    /// the end (kept), and a heard spelling of several words matches across
    /// any run of spaces. Longer spellings win, and replaced text is never
    /// scanned again.
    pub fn apply(&self, text: &str) -> String {
        let mut rules: Vec<(Vec<char>, &str)> = Vec::new();
        for entry in &self.entries {
            for heard in &entry.heard {
                let chars: Vec<char> = clean(heard).chars().map(lower).collect();
                if !chars.is_empty() {
                    rules.push((chars, entry.write.as_str()));
                }
            }
        }
        if rules.is_empty() {
            return text.to_string();
        }
        rules.sort_by_key(|(heard, _)| std::cmp::Reverse(heard.len()));

        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        'scan: while i < chars.len() {
            for (heard, write) in &rules {
                if let Some(end) = match_at(&chars, i, heard) {
                    // Already written this way (the cleanup pass runs apply a
                    // second time), so "Handy" to "Handy Pro" stays "Handy Pro".
                    let written: Vec<char> = write.chars().collect();
                    let tail = &chars[i..];
                    if tail.starts_with(&written)
                        && tail.get(written.len()).is_none_or(|c| !is_word_char(*c))
                    {
                        out.extend(&written);
                        i += written.len();
                        continue 'scan;
                    }
                    out.push_str(write);
                    out.extend(&chars[end.0..end.1]);
                    i = end.1;
                    continue 'scan;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }

    /// Learns spellings from a user's correction of `before` into `after`:
    /// every changed run of 1 to 3 words becomes an entry. Returns what was
    /// added, for the Undo. Junk is left out (see [`candidate`]).
    pub fn learn_from_edit(&mut self, before: &str, after: &str) -> Vec<LearnedWord> {
        let mut learned = Vec::new();
        for (heard, write) in changed_spans(before, after) {
            let Some((heard, write)) = candidate(&heard, &write) else {
                continue;
            };
            if self.is_blocked(&heard, &write) {
                continue;
            }
            // A spelling that already has a rule is not learned a second time.
            if self
                .entries
                .iter()
                .any(|e| e.heard.iter().any(|h| key(h) == key(&heard)))
            {
                continue;
            }
            match self.find(&write) {
                Some(index) => self.entries[index].heard.push(heard.clone()),
                None => self.entries.push(GlossaryEntry {
                    write: write.clone(),
                    heard: vec![heard.clone()],
                    source: GlossarySource::Learned,
                }),
            }
            learned.push(LearnedWord { write, heard });
        }
        learned
    }
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_apostrophe(c: char) -> bool {
    c == '\'' || c == '\u{2019}'
}

/// If `heard` (lowercase, single spaces) matches `chars` at `start` as a whole
/// word, the end of the heard text and the end of a kept plural suffix.
fn match_at(chars: &[char], start: usize, heard: &[char]) -> Option<(usize, usize)> {
    if is_word_char(heard[0]) && start > 0 && is_word_char(chars[start - 1]) {
        return None;
    }
    let mut i = start;
    for &h in heard {
        if h == ' ' {
            let run = chars[i..].iter().take_while(|c| c.is_whitespace()).count();
            if run == 0 {
                return None;
            }
            i += run;
        } else {
            if i >= chars.len() || lower(chars[i]) != h {
                return None;
            }
            i += 1;
        }
    }
    let end = i;
    if !is_word_char(heard[heard.len() - 1]) {
        return Some((end, end));
    }
    let at = |k: usize| chars.get(k).copied();
    let ends_word = |k: usize| at(k).is_none_or(|c| !is_word_char(c) && !joins_word(chars, k));
    if ends_word(end) {
        return Some((end, end));
    }
    // Plural or possessive: "Cerseis", "Cersei's".
    match (at(end), at(end + 1)) {
        (Some('s' | 'S'), _) if ends_word(end + 1) => Some((end, end + 1)),
        (Some(a), Some('s' | 'S')) if is_apostrophe(a) && ends_word(end + 2) => {
            Some((end, end + 2))
        }
        _ => None,
    }
}

/// An apostrophe between letters ("don't") belongs to the word.
fn joins_word(chars: &[char], at: usize) -> bool {
    is_apostrophe(chars[at]) && chars.get(at + 1).is_some_and(|c| c.is_alphabetic())
}

fn norm_token(token: &str) -> String {
    token
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// The (old words, new words) of each run of changed words between the two
/// texts, as written. Insertions and deletions alone are not spellings and
/// are left out. Case-only and punctuation-only differences are no change.
fn changed_spans(before: &str, after: &str) -> Vec<(String, String)> {
    let old: Vec<&str> = before.split_whitespace().collect();
    let new: Vec<&str> = after.split_whitespace().collect();
    let old_norm: Vec<String> = old.iter().map(|t| norm_token(t)).collect();
    let new_norm: Vec<String> = new.iter().map(|t| norm_token(t)).collect();

    let mut head = 0;
    while head < old.len() && head < new.len() && old_norm[head] == new_norm[head] {
        head += 1;
    }
    let mut tail = 0;
    while tail < old.len() - head
        && tail < new.len() - head
        && old_norm[old.len() - 1 - tail] == new_norm[new.len() - 1 - tail]
    {
        tail += 1;
    }
    let (n, m) = (old.len() - head - tail, new.len() - head - tail);
    if n == 0 || m == 0 || n.saturating_mul(m) > MAX_DIFF_CELLS {
        // Nothing to pair up, or too much changed to pair up honestly.
        return Vec::new();
    }

    let a = &old_norm[head..head + n];
    let b = &new_norm[head..head + m];
    // Longest common subsequence table of the changed middle.
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if a[i] == b[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }

    let mut spans = Vec::new();
    let (mut i, mut j) = (0, 0);
    let (mut span_i, mut span_j) = (0, 0);
    let mut flush = |from_i: usize, to_i: usize, from_j: usize, to_j: usize| {
        if to_i > from_i && to_j > from_j {
            spans.push((
                old[head + from_i..head + to_i].join(" "),
                new[head + from_j..head + to_j].join(" "),
            ));
        }
    };
    while i < n && j < m {
        if a[i] == b[j] {
            flush(span_i, i, span_j, j);
            i += 1;
            j += 1;
            span_i = i;
            span_j = j;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    flush(span_i, n, span_j, m);
    spans
}

/// Words so common that a rule on them would rewrite ordinary sentences. A
/// correction involving only these is grammar, not a spelling to remember.
const COMMON_WORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at",
    "back", "be", "because", "been", "before", "being", "but", "by", "can", "could", "did", "do",
    "does", "done", "don't", "down", "even", "for", "from", "get", "go", "going", "got", "had",
    "has", "have", "he", "her", "here", "him", "his", "how", "i", "i'm", "if", "in", "into", "is",
    "it", "it's", "its", "just", "know", "like", "make", "me", "more", "my", "new", "no", "not",
    "now", "of", "off", "on", "one", "only", "or", "other", "our", "out", "over", "say", "see",
    "she", "should", "so", "some", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "to", "too", "up", "us", "use", "very", "was", "we", "well", "were",
    "what", "when", "where", "which", "who", "will", "with", "would", "yes", "you", "your",
    "always", "ask", "both", "come", "day", "each", "every", "few", "find", "first", "give",
    "good", "last", "let", "little", "long", "look", "lot", "many", "may", "might", "most", "much",
    "must", "need", "never", "own", "people", "really", "same", "such", "take", "tell", "thing",
    "things", "think", "those", "through", "time", "try", "want", "way", "while", "work", "year",
    "years",
];

fn is_common(word: &str) -> bool {
    let word = norm_token(word).replace('\u{2019}', "'");
    COMMON_WORDS.contains(&word.as_str())
}

fn strip_edges(text: &str) -> String {
    text.trim_matches(|c: char| !c.is_alphanumeric())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Drops a plural `s` both spellings share, because matching already allows
/// one: "Cerseis" to "SirSays" is the word "Cersei" to "SirSay".
fn singular_pair(heard: String, write: String) -> (String, String) {
    // A shared possessive ("Cersei's" to "SirSay's") goes the same way.
    let possessive = |w: &str| {
        ["'s", "\u{2019}s"]
            .iter()
            .find_map(|suffix| w.strip_suffix(suffix))
            .filter(|stem| !stem.is_empty() && !stem.contains(' '))
            .map(str::to_string)
    };
    if let (Some(h), Some(w)) = (possessive(&heard), possessive(&write)) {
        return (h, w);
    }
    let plural =
        |w: &str| w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") && !w.contains(' ');
    if plural(&heard) && plural(&write) {
        (
            heard[..heard.len() - 1].to_string(),
            write[..write.len() - 1].to_string(),
        )
    } else {
        (heard, write)
    }
}

/// The (heard, write) pair worth learning from one changed span, or `None`
/// when it is junk: no letters, case or spacing only, too long, or a change
/// of common words.
fn candidate(heard: &str, write: &str) -> Option<(String, String)> {
    let heard = strip_edges(heard);
    let write = strip_edges(write);
    let word_count = |s: &str| s.split_whitespace().count();
    if !heard.chars().any(char::is_alphabetic) || !write.chars().any(char::is_alphabetic) {
        return None;
    }
    if !(1..=MAX_LEARNED_WORDS).contains(&word_count(&heard))
        || !(1..=MAX_LEARNED_WORDS).contains(&word_count(&write))
        || heard.chars().count() > MAX_LEARNED_CHARS
        || write.chars().count() > MAX_LEARNED_CHARS
    {
        return None;
    }
    if key(&heard) == key(&write) {
        return None;
    }
    let (heard, write) = singular_pair(heard, write);
    if key(&heard) == key(&write) {
        return None;
    }
    let heard_common = heard.split_whitespace().all(is_common);
    if heard_common {
        let single = word_count(&heard) == 1;
        // "side say" to "SirSay" is a name; "a lot" to "alot" is not.
        let looks_like_name = write
            .chars()
            .skip(1)
            .any(|c| c.is_uppercase() || c.is_numeric());
        if single || !looks_like_name {
            return None;
        }
    }
    Some((heard, write))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(write: &str, heard: &[&str], source: GlossarySource) -> GlossaryEntry {
        GlossaryEntry {
            write: write.to_string(),
            heard: heard.iter().map(|h| h.to_string()).collect(),
            source,
        }
    }

    fn glossary(entries: Vec<GlossaryEntry>) -> Glossary {
        Glossary {
            entries,
            ..Glossary::default()
        }
    }

    // ---- migration ----

    #[test]
    fn import_words_keeps_every_old_word_as_a_manual_entry() {
        let mut g = Glossary::default();
        g.import_words(&["Handy".into(), "MacBook Pro".into(), "handy".into()]);
        assert_eq!(
            g.entries,
            vec![
                entry("Handy", &[], GlossarySource::Manual),
                entry("MacBook Pro", &[], GlossarySource::Manual),
            ]
        );
        g.import_words(&["Handy".into()]);
        assert_eq!(g.entries.len(), 2, "importing twice adds nothing");
    }

    // ---- replace ----

    #[test]
    fn apply_replaces_heard_spellings_whatever_the_case() {
        let g = glossary(vec![entry(
            "SirSay",
            &["Cersei", "sir say"],
            GlossarySource::Manual,
        )]);
        assert_eq!(g.apply("open cersei now"), "open SirSay now");
        assert_eq!(g.apply("Sir  Say works"), "SirSay works");
    }

    #[test]
    fn apply_matches_whole_words_only() {
        let g = glossary(vec![entry("Kai", &["ky"], GlossarySource::Manual)]);
        assert_eq!(g.apply("sky and ky and kyle"), "sky and Kai and kyle");
    }

    #[test]
    fn apply_keeps_plural_and_possessive() {
        let g = glossary(vec![entry("SirSay", &["Cersei"], GlossarySource::Manual)]);
        assert_eq!(g.apply("two Cerseis"), "two SirSays");
        assert_eq!(g.apply("Cersei's app"), "SirSay's app");
        assert_eq!(g.apply("Cersei\u{2019}s app"), "SirSay\u{2019}s app");
    }

    #[test]
    fn apply_does_not_cut_a_contraction() {
        let g = glossary(vec![entry("Don", &["don"], GlossarySource::Manual)]);
        assert_eq!(g.apply("don't stop, don"), "don't stop, Don");
    }

    #[test]
    fn apply_prefers_the_longer_spelling_and_never_rescans() {
        let g = glossary(vec![
            entry("Foo", &["bar"], GlossarySource::Manual),
            entry("Bar Baz", &["bar baz"], GlossarySource::Manual),
            entry("Qux", &["Foo"], GlossarySource::Manual),
        ]);
        assert_eq!(g.apply("bar baz"), "Bar Baz");
        assert_eq!(g.apply("bar"), "Foo", "Foo is not then rewritten to Qux");
    }

    #[test]
    fn apply_twice_gives_the_same_text() {
        let g = glossary(vec![entry("Handy Pro", &["handy"], GlossarySource::Manual)]);
        let once = g.apply("I use handy, and Handy Pro too");
        assert_eq!(once, "I use Handy Pro, and Handy Pro too");
        assert_eq!(g.apply(&once), once);
    }

    #[test]
    fn a_shared_possessive_is_not_learned_with_its_apostrophe() {
        let mut g = Glossary::default();
        let learned = g.learn_from_edit("Cersei's roadmap", "SirSay's roadmap");
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0].heard, "Cersei");
        assert_eq!(learned[0].write, "SirSay");
        assert_eq!(g.apply("Cersei's idea"), "SirSay's idea");
    }

    #[test]
    fn apply_without_heard_spellings_changes_nothing() {
        let g = glossary(vec![entry("Handy", &[], GlossarySource::Manual)]);
        assert_eq!(g.apply("handy"), "handy");
    }

    #[test]
    fn apply_handles_multibyte_text() {
        let g = glossary(vec![entry("Zoë", &["zoe"], GlossarySource::Manual)]);
        assert_eq!(g.apply("Привет, zoe! 你好"), "Привет, Zoë! 你好");
    }

    // ---- learning ----

    #[test]
    fn learns_a_misspelled_name() {
        let mut g = Glossary::default();
        let learned = g.learn_from_edit(
            "I told Cersei about the plan",
            "I told SirSay about the plan",
        );
        assert_eq!(
            learned,
            vec![LearnedWord {
                write: "SirSay".into(),
                heard: "Cersei".into()
            }]
        );
        assert_eq!(
            g.entries,
            vec![entry("SirSay", &["Cersei"], GlossarySource::Learned)]
        );
    }

    #[test]
    fn learns_a_multi_word_project_name_both_ways() {
        let mut g = Glossary::default();
        g.learn_from_edit("we shipped side say today", "we shipped SirSay today");
        g.learn_from_edit(
            "we shipped Sirsay today",
            "we shipped Sir Say Desktop today",
        );
        assert!(g
            .entries
            .iter()
            .any(|e| e.write == "SirSay" && e.heard == ["side say"]));
        assert!(g
            .entries
            .iter()
            .any(|e| e.write == "Sir Say Desktop" && e.heard == ["Sirsay"]));
    }

    #[test]
    fn learns_each_changed_span_of_one_edit() {
        let mut g = Glossary::default();
        let learned = g.learn_from_edit(
            "Cersei talks to hand he often",
            "SirSay talks to Handy often",
        );
        assert_eq!(learned.len(), 2, "{learned:?}");
    }

    #[test]
    fn plural_edit_learns_the_singular_spelling() {
        let mut g = Glossary::default();
        g.learn_from_edit("two Cerseis here", "two SirSays here");
        assert_eq!(
            g.entries,
            vec![entry("SirSay", &["Cersei"], GlossarySource::Learned)]
        );
        assert_eq!(g.apply("Cerseis"), "SirSays");
    }

    #[test]
    fn a_second_spelling_joins_the_existing_entry() {
        let mut g = Glossary::default();
        g.learn_from_edit("a Cersei b", "a SirSay b");
        g.learn_from_edit("a Sersay b", "a SirSay b");
        assert_eq!(g.entries.len(), 1);
        assert_eq!(g.entries[0].heard, vec!["Cersei", "Sersay"]);
    }

    #[test]
    fn a_manual_entry_gains_heard_spellings_but_stays_manual() {
        let mut g = glossary(vec![entry("SirSay", &[], GlossarySource::Manual)]);
        g.learn_from_edit("a Cersei b", "a SirSay b");
        assert_eq!(g.entries[0].source, GlossarySource::Manual);
        assert_eq!(g.entries[0].heard, vec!["Cersei"]);
    }

    #[test]
    fn junk_edits_learn_nothing() {
        let mut g = Glossary::default();
        // case only
        assert!(g
            .learn_from_edit("i use iphone daily", "i use iPhone daily")
            .is_empty());
        // pure punctuation
        assert!(g.learn_from_edit("hello world", "hello, world.").is_empty());
        // digits and punctuation, no letters
        assert!(g.learn_from_edit("it costs 5", "it costs 6").is_empty());
        // a changed common word
        assert!(g
            .learn_from_edit("over their house", "over there house")
            .is_empty());
        // a rewritten sentence: spans longer than three words
        assert!(g
            .learn_from_edit(
                "we should meet on monday morning early",
                "let us talk tomorrow afternoon instead"
            )
            .is_empty());
        // only insertions and deletions
        assert!(g.learn_from_edit("a b c", "a b c d e").is_empty());
        assert!(g.learn_from_edit("a b c d", "a b").is_empty());
        assert!(g.entries.is_empty());
    }

    #[test]
    fn a_common_word_phrase_is_not_learned_unless_it_is_a_name() {
        let mut g = Glossary::default();
        assert!(g
            .learn_from_edit("quite a lot of it", "quite alot of it")
            .is_empty());
        assert!(!g
            .learn_from_edit("we use sir say a lot", "we use SirSay a lot")
            .is_empty());
    }

    #[test]
    fn a_huge_edit_is_not_diffed() {
        let before = (0..1000)
            .map(|i| format!("w{i}x"))
            .collect::<Vec<_>>()
            .join(" ");
        let after = (0..1000)
            .map(|i| format!("z{i}y"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(Glossary::default()
            .learn_from_edit(&before, &after)
            .is_empty());
    }

    #[test]
    fn a_spelling_with_a_rule_is_not_learned_twice() {
        let mut g = glossary(vec![entry("SirSay", &["Cersei"], GlossarySource::Manual)]);
        assert!(g.learn_from_edit("a Cersei b", "a Sirsay2 b").is_empty());
        assert_eq!(g.entries.len(), 1);
    }

    // ---- blocklist and undo ----

    #[test]
    fn deleting_a_learned_entry_blocks_it_from_being_learned_again() {
        let mut g = Glossary::default();
        g.learn_from_edit("a Cersei b", "a SirSay b");
        g.delete_entry("sirsay").unwrap();
        assert!(g.entries.is_empty());
        assert!(g.learn_from_edit("a Cersei b", "a SirSay b").is_empty());
        // another correction of the same word is still learned
        assert!(!g.learn_from_edit("a Cersei b", "a SirSays b").is_empty());
    }

    #[test]
    fn deleting_a_manual_entry_blocks_nothing() {
        let mut g = glossary(vec![entry("SirSay", &["Cersei"], GlossarySource::Manual)]);
        g.delete_entry("SirSay").unwrap();
        assert!(g.blocked.is_empty());
        assert!(!g.learn_from_edit("a Cersei b", "a SirSay b").is_empty());
    }

    #[test]
    fn removing_one_heard_spelling_of_a_learned_entry_blocks_that_spelling() {
        let mut g = Glossary::default();
        g.learn_from_edit("a Cersei b", "a SirSay b");
        g.learn_from_edit("a Sersay b", "a SirSay b");
        let mut edited = g.entries[0].clone();
        edited.heard.retain(|h| h != "Cersei");
        g.save_entry(Some("SirSay"), edited).unwrap();
        assert_eq!(
            g.blocked,
            vec![BlockedLearning {
                heard: "Cersei".into(),
                write: "SirSay".into()
            }]
        );
    }

    #[test]
    fn undo_removes_what_the_edit_added_and_blocks_it() {
        let mut g = glossary(vec![entry("Handy", &["hand he"], GlossarySource::Manual)]);
        let learned = g.learn_from_edit("a Cersei b hand", "a SirSay b Handy");
        let sirsay: Vec<_> = learned
            .iter()
            .filter(|l| l.write == "SirSay")
            .cloned()
            .collect();
        assert_eq!(sirsay.len(), 1);
        g.undo_learned(&sirsay);
        assert!(g.entries.iter().all(|e| e.write != "SirSay"));
        assert!(g.learn_from_edit("a Cersei b", "a SirSay b").is_empty());
    }

    #[test]
    fn undo_keeps_a_manual_entry_and_its_older_spellings() {
        let mut g = glossary(vec![entry("SirSay", &["Sersay"], GlossarySource::Manual)]);
        let learned = g.learn_from_edit("a Cersei b", "a SirSay b");
        g.undo_learned(&learned);
        assert_eq!(
            g.entries,
            vec![entry("SirSay", &["Sersay"], GlossarySource::Manual)]
        );
    }

    // ---- entries ----

    #[test]
    fn save_entry_adds_edits_and_refuses_duplicates() {
        let mut g = Glossary::default();
        g.save_entry(
            None,
            entry(
                "SirSay",
                &["Cersei", "cersei", "SirSay"],
                GlossarySource::Manual,
            ),
        )
        .unwrap();
        assert_eq!(
            g.entries[0].heard,
            vec!["Cersei"],
            "duplicates and the spelling itself drop"
        );
        assert_eq!(
            g.save_entry(None, entry("sirsay", &[], GlossarySource::Manual)),
            Err(EntryError::Duplicate)
        );
        assert_eq!(
            g.save_entry(None, entry("  ", &[], GlossarySource::Manual)),
            Err(EntryError::Empty)
        );
        assert_eq!(
            g.save_entry(Some("Nope"), entry("X", &[], GlossarySource::Manual)),
            Err(EntryError::NotFound)
        );
        g.save_entry(
            Some("SirSay"),
            entry("SirSay", &["Sersay"], GlossarySource::Manual),
        )
        .unwrap();
        assert_eq!(g.entries[0].heard, vec!["Sersay"]);
    }

    // ---- names line ----

    #[test]
    fn names_line_lists_about_fifteen_names_corrected_ones_first() {
        let mut g = Glossary::default();
        for i in 0..20 {
            g.entries
                .push(entry(&format!("Plain{i}"), &[], GlossarySource::Manual));
        }
        g.entries
            .push(entry("SirSay", &["Cersei"], GlossarySource::Learned));
        let names = g.names();
        assert_eq!(names.len(), NAMES_LINE_MAX);
        assert_eq!(names[0], "SirSay");
        let line = g.names_line().unwrap();
        assert!(line.contains("SirSay, Plain19"), "{line}");
        assert!(!line.contains("Plain0,"), "{line}");
    }

    #[test]
    fn names_line_is_absent_without_names() {
        assert_eq!(Glossary::default().names_line(), None);
    }

    // ---- stable JSON shape ----

    #[test]
    fn json_shape_is_stable() {
        let mut g = glossary(vec![entry("SirSay", &["Cersei"], GlossarySource::Learned)]);
        g.blocked.push(BlockedLearning {
            heard: "foo".into(),
            write: "Bar".into(),
        });
        let value: serde_json::Value = serde_json::from_str(&g.to_json()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "version": 1,
                "entries": [{"write": "SirSay", "heard": ["Cersei"], "source": "learned"}],
                "blocked": [{"heard": "foo", "write": "Bar"}]
            })
        );
        assert_eq!(Glossary::from_json(&g.to_json()).unwrap(), g);
        // A file with only entries (an older or hand-made one) still reads.
        let bare = Glossary::from_json(r#"{"entries":[{"write":"X"}]}"#).unwrap();
        assert_eq!(bare.entries[0].source, GlossarySource::Manual);
        assert_eq!(bare.version, 1);
    }
}
