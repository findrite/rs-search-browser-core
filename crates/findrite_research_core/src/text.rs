//! Tokenising and sentence segmentation.
//!
//! Tokens are lower-cased runs of letters and digits; English stopwords are
//! dropped. Han, Hiragana, Katakana and Hangul text has no spaces, so those
//! runs are split into overlapping character pairs, which works well enough
//! for term overlap without a dictionary.
//!
//! Sentence spans are byte ranges into the input. [`char_offset`] converts
//! them to character offsets, which is what citations store.

use crate::query::is_stopword;

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}

/// Content tokens of `text`.
pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_word = |word: &mut String, out: &mut Vec<String>| {
        if !word.is_empty() {
            let w = std::mem::take(word);
            if !is_stopword(&w) && (w.chars().count() > 1 || w.chars().all(|c| c.is_ascii_digit()))
            {
                out.push(w);
            }
        }
    };
    let flush_cjk = |cjk: &mut Vec<char>, out: &mut Vec<String>| {
        match cjk.len() {
            0 => {}
            1 => out.push(cjk[0].to_string()),
            _ => {
                for pair in cjk.windows(2) {
                    out.push(pair.iter().collect());
                }
            }
        }
        cjk.clear();
    };
    for c in text.chars() {
        if is_cjk(c) {
            flush_word(&mut word, &mut out);
            cjk.push(c);
        } else if c.is_alphanumeric() {
            flush_cjk(&mut cjk, &mut out);
            word.extend(c.to_lowercase());
        } else {
            flush_word(&mut word, &mut out);
            flush_cjk(&mut cjk, &mut out);
        }
    }
    flush_word(&mut word, &mut out);
    flush_cjk(&mut cjk, &mut out);
    out
}

const ABBREVIATIONS: &[&str] = &[
    "e.g", "i.e", "etc", "vs", "mr", "mrs", "ms", "dr", "prof", "inc", "ltd", "fig", "no", "st",
    "jr", "sr", "al", "approx", "cf", "u.s",
];

/// Byte ranges of the sentences in `text`, trimmed of surrounding whitespace.
/// A sentence ends at `.`, `!` or `?` followed by whitespace and not part of
/// a known abbreviation, a decimal number or an initial; at `。！？`; or at a
/// line break. Very long sentences are kept whole.
pub fn sentences(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        let next = chars.get(i + 1).map(|&(_, n)| n);
        let end_here = match c {
            '\n' => true,
            '。' | '！' | '？' => true,
            '.' | '!' | '?' => {
                let followed_by_space = next.is_none_or(char::is_whitespace);
                followed_by_space && !(c == '.' && is_abbreviation(&text[start..pos]))
            }
            _ => false,
        };
        if end_here {
            let end = pos + c.len_utf8();
            push_trimmed(text, start, end, &mut spans);
            start = end;
        }
        i += 1;
    }
    push_trimmed(text, start, text.len(), &mut spans);
    spans
}

fn is_abbreviation(before: &str) -> bool {
    let last = before
        .rsplit(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if last.chars().count() == 1 && last.chars().all(char::is_alphabetic) {
        return true; // an initial: "J. Smith"
    }
    ABBREVIATIONS.contains(&last.as_str())
}

fn push_trimmed(text: &str, start: usize, end: usize, spans: &mut Vec<(usize, usize)>) {
    let slice = &text[start..end];
    let lead = slice.len() - slice.trim_start().len();
    let trail = slice.len() - slice.trim_end().len();
    let (s, e) = (start + lead, end - trail);
    if e > s && text[s..e].chars().any(char::is_alphanumeric) {
        spans.push((s, e));
    }
}

/// Character offset of byte offset `byte` in `text`.
pub fn char_offset(text: &str, byte: usize) -> usize {
    text[..byte].chars().count()
}

/// Byte offset of character offset `chars` in `text`, if it is in range.
pub fn byte_offset(text: &str, chars: usize) -> Option<usize> {
    if chars == 0 {
        return Some(0);
    }
    text.char_indices()
        .nth(chars)
        .map(|(b, _)| b)
        .or_else(|| (text.chars().count() == chars).then_some(text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_drop_stopwords_and_split_cjk() {
        assert_eq!(
            tokens("The Borrow-Checker in Rust 2024!"),
            ["borrow", "checker", "rust", "2024"]
        );
        assert_eq!(tokens("台风登陆"), ["台风", "风登", "登陆"]);
        assert_eq!(tokens("Rust台风"), ["rust", "台风"]);
    }

    #[test]
    fn sentences_respect_abbreviations_and_decimals() {
        let text = "Dr. Smith measured 3.5 kg, e.g. in tests. It worked! Next line\nsecond line. 台风来了。好的";
        let spans = sentences(text);
        let got: Vec<&str> = spans.iter().map(|&(s, e)| &text[s..e]).collect();
        assert_eq!(
            got,
            [
                "Dr. Smith measured 3.5 kg, e.g. in tests.",
                "It worked!",
                "Next line",
                "second line.",
                "台风来了。",
                "好的"
            ]
        );
    }

    #[test]
    fn offsets_convert_between_bytes_and_chars() {
        let text = "héllo 台风";
        let byte = text.find('台').unwrap();
        assert_eq!(char_offset(text, byte), 6);
        assert_eq!(byte_offset(text, 6), Some(byte));
        assert_eq!(byte_offset(text, 8), Some(text.len()));
        assert_eq!(byte_offset(text, 9), None);
    }
}
