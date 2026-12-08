//! Takes em dashes out of the text about to be inserted. Shared with SirSay
//! Android (its docs/cleanup-rules.md, step 5), which does the same with regexes.

const PUNCTUATION: &str = ",;:.!?";

fn is_space(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\u{00A0}' | '\u{2009}' | '\u{200A}' | '\u{202F}'
    )
}

fn is_em(c: char) -> bool {
    matches!(c, '\u{2014}' | '\u{2015}' | '\u{2E3A}' | '\u{2E3B}')
}

/// An en dash counts only when it stands alone: "London\u{2013}Paris" is not
/// used as an em dash.
fn is_dash_at(text: &[char], index: usize) -> bool {
    let edge = |c: Option<&char>| c.is_none_or(|&c| is_space(c) || c == '\n');
    match text.get(index) {
        Some(&'\u{2013}') => {
            edge(index.checked_sub(1).and_then(|i| text.get(i))) && edge(text.get(index + 1))
        }
        Some(&c) => is_em(c),
        None => false,
    }
}

fn skip_spaces(text: &[char], mut index: usize) -> usize {
    while text.get(index).is_some_and(|&c| is_space(c)) {
        index += 1;
    }
    index
}

/// "5 to 10" written with a dash, also with a currency sign or a percent.
fn join_number_ranges(text: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let after_number = i > 0 && (text[i - 1].is_ascii_digit() || text[i - 1] == '%');
        let dash = skip_spaces(text, i);
        if after_number && text.get(dash).is_some_and(|&c| is_em(c) || c == '\u{2013}') {
            let end = skip_spaces(text, dash + 1);
            let currency = matches!(text.get(end), Some('$' | '\u{20AC}' | '\u{00A3}'));
            if text
                .get(end + usize::from(currency))
                .is_some_and(char::is_ascii_digit)
            {
                out.push('-');
                i = end;
                continue;
            }
        }
        out.push(text[i]);
        i += 1;
    }
    out
}

/// Where the run of dashes starting at `start` ends. Dashes separated only by
/// spaces are replaced as one.
fn dash_run_end(text: &[char], start: usize) -> Option<usize> {
    let mut end = None;
    let mut next = skip_spaces(text, start);
    while is_dash_at(text, next) {
        next = skip_spaces(text, next + 1);
        end = Some(next);
    }
    end
}

fn ends_word(text: &[char], index: usize) -> bool {
    text.get(index).is_none_or(|c| !c.is_alphanumeric())
}

// A straight quote opens or closes depending on what is on its other side.
fn opens_at(text: &[char], index: usize) -> bool {
    match text[index] {
        '(' | '[' | '{' | '\u{201C}' | '\u{2018}' => true,
        '"' => index == 0 || text[index - 1].is_whitespace() || "([{".contains(text[index - 1]),
        _ => false,
    }
}

fn closes_at(text: &[char], index: usize) -> bool {
    match text[index] {
        ')' | ']' | '}' | '\u{201D}' | '\u{2019}' => true,
        '"' => ends_word(text, index + 1),
        _ => false,
    }
}

/// Rewrites em dashes, and en dashes used like them, as plain punctuation.
pub fn remove_em_dashes(text: &str) -> String {
    let text = join_number_ranges(&text.chars().collect::<Vec<_>>());
    let mut out = String::new();
    let mut i = 0;
    while i < text.len() {
        let Some(end) = dash_run_end(&text, i) else {
            out.push(text[i]);
            i += 1;
            continue;
        };
        let before = i.checked_sub(1).map(|b| text[b]);
        let after = text.get(end).copied();
        let line_ends = after.is_none_or(|c| c == '\n');
        let after_punctuation = before.is_some_and(|c| PUNCTUATION.contains(c));

        if before.is_none_or(|c| c == '\n') {
            // A dash opening a line is a bullet.
            out.extend(text[i..end].iter().take_while(|&&c| is_space(c)));
            out.push_str(if line_ends { "-" } else { "- " });
        } else if opens_at(&text, i - 1) {
            // Nothing to put between an opening quote and its first word.
        } else if line_ends || closes_at(&text, end) {
            // Cut-off speech: a comma would read as an unfinished list.
            if !after_punctuation {
                out.push_str(if is_space(text[i]) { " -" } else { "-" });
            }
        } else if after.is_some_and(|c| PUNCTUATION.contains(c)) && ends_word(&text, end + 1) {
            // ".env" starts a word, so its dot is not punctuation.
        } else if after_punctuation {
            out.push(' ');
        } else {
            out.push_str(", ");
        }
        i = end;
    }
    out
}
