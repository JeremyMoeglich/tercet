//! Prepare a strict JSON view without moving any bytes. The index borrows
//! from this view only while parsing, then reads the same ranges in the source.
use crate::document::Side;
use anyhow::{Context, Result, ensure};
use serde_json::value::RawValue;
use std::{borrow::Cow, ops::Range};

// A nested object or a JSON Lines record can start partway through
// the document. Report its physical line so Show source lands there.
#[derive(Debug)]
pub(super) struct Problem(usize, String);
impl Problem {
    pub fn after(prefix: &str, message: impl Into<String>) -> Self {
        Self(
            prefix.bytes().filter(|&b| b == b'\n').count() + 1,
            message.into(),
        )
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} on line {}", self.1, self.0)
    }
}
impl std::error::Error for Problem {}

pub fn problem_line(error: &anyhow::Error) -> Option<(usize, usize)> {
    let side = error.downcast_ref::<Side>()?.0;
    let line = if let Some(at) = error.downcast_ref::<Problem>() {
        at.0
    } else {
        error.downcast_ref::<serde_json::Error>()?.line()
    };
    Some((side, line.checked_sub(1)?))
}

pub fn lines_path(path: &str) -> bool {
    path.rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl") || ext.eq_ignore_ascii_case("ndjson"))
}

/// Whether the start of a file is JSON, JSON Lines or JSON with comments.
/// It can break off anywhere.
pub fn begins(head: &str) -> bool {
    // Serde calls half a number invalid instead of unfinished.
    let head = head.trim_end_matches(|c| matches!(c, '0'..='9' | '.' | 'e' | 'E' | '+' | '-'));
    let Ok(head) = clean(head) else { return false };
    head.trim_start().starts_with(['{', '['])
        && serde_json::Deserializer::from_str(&head)
            .into_iter::<serde::de::IgnoredAny>()
            .all(|value| value.map_or_else(|e| e.is_eof(), |_| true))
}

pub(super) fn range(source: &str, part: &str) -> Range<usize> {
    let start = part.as_ptr() as usize - source.as_ptr() as usize;
    start..start + part.len()
}

pub(super) fn offset(source: &str, line: usize, column: usize) -> usize {
    let mut at = source
        .split_inclusive('\n')
        .take(line)
        .map(str::len)
        .sum::<usize>();
    let mut left = column;
    for c in source[at..].chars() {
        if c == '\n' || left < c.len_utf16() {
            break;
        }
        left -= c.len_utf16();
        at += c.len_utf8();
    }
    at
}

pub(super) fn position(before: &str) -> (usize, usize) {
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let column = before.rsplit('\n').next().unwrap().encode_utf16().count();
    (line, column)
}

// Locate one field across pretty printing. Comments, whitespace and
// optional separators can move or disappear. The values keep their
// original spelling. Never keep a second source map for a large file.
pub(super) fn translate(
    from: &str,
    to: &str,
    (line, col): (usize, usize),
) -> Option<(usize, usize)> {
    fn significant(s: &str) -> impl Iterator<Item = &str> {
        tokens(s).filter(|token| !token.starts_with('/') && *token != ",")
    }
    let at = offset(from, line, col);
    for (a, b) in significant(from).zip(significant(to)) {
        if a != b {
            return None;
        }
        let span = range(from, a);
        if at < span.end || (at == span.end && !matches!(a, "{" | "[" | ":")) {
            let dest = range(to, b).start + at.saturating_sub(span.start);
            return Some(position(&to[..dest]));
        }
    }
    None
}

// Keep strings and comments opaque. Serde validates the resulting values,
// so this scanner doesn't need to interpret escapes, numbers or keywords.
pub(super) fn tokens(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        text = text.trim_start_matches([' ', '\n', '\r', '\t']);
        let bytes = text.as_bytes();
        let end = match bytes.first()? {
            b'"' => {
                let mut i = 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    i += 1;
                    if b == b'"' {
                        break;
                    }
                    if b == b'\\' && i < bytes.len() {
                        i += 1;
                    }
                }
                i
            }
            b'/' if text.starts_with("//") => text.find(['\n', '\r']).unwrap_or(text.len()),
            b'/' if text.starts_with("/*") => text[2..].find("*/").map_or(text.len(), |i| i + 4),
            b'0'..=b'9' | b'-' => bytes
                .iter()
                .take_while(|b| matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'-' | b'+'))
                .count(),
            _ => text.ceil_char_boundary(1),
        };
        let token = &text[..end];
        text = &text[end..];
        Some(token)
    })
}

pub(super) fn clean(raw: &str) -> Result<Cow<'_, str>> {
    let mut masked = None;
    let mut depth = 0usize;
    let mut comma = None;
    let mut previous = "";
    for token in tokens(raw) {
        if token.starts_with("//") || token.starts_with("/*") {
            if let Some(body) = token.strip_prefix("/*")
                && !body.ends_with("*/")
            {
                let before = &raw[..range(raw, token).start];
                return Err(Problem::after(before, "Unterminated JSON block comment").into());
            }
            let bytes = masked.get_or_insert_with(|| raw.as_bytes().to_vec());
            for b in &mut bytes[range(raw, token)] {
                if !matches!(*b, b'\n' | b'\r') {
                    *b = b' ';
                }
            }
            continue;
        }
        match token {
            "{" | "[" => {
                depth += 1;
                ensure!(depth <= 128, "Deep JSON. Use the original source.");
            }
            "}" | "]" => {
                depth = depth.saturating_sub(1);
                if let Some(i) = comma {
                    masked.get_or_insert_with(|| raw.as_bytes().to_vec())[i] = b' ';
                }
            }
            _ => {}
        }
        // Never turn a missing element ([,] or [1,,]) into a valid array.
        comma =
            (token == "," && !matches!(previous, "[" | "{" | ",")).then(|| range(raw, token).start);
        previous = token;
    }
    Ok(match masked {
        Some(bytes) => Cow::Owned(String::from_utf8(bytes)?),
        None => Cow::Borrowed(raw),
    })
}

// Also accept rows pasted from an array, where each complete record may
// still be followed by one comma. Comments have already been masked.
fn record(line: &str) -> &str {
    line.trim_end().strip_suffix(',').unwrap_or(line)
}

pub(super) fn looks_like_lines(clean: &str) -> bool {
    let mut lines = clean.lines().filter(|s| !s.trim().is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    let value = record(first);
    (value.len() != first.len() || lines.next().is_some())
        && serde_json::from_str::<&RawValue>(value).is_ok()
}

pub(super) fn records(clean: &str) -> impl Iterator<Item = Result<&RawValue>> {
    clean
        .lines()
        .enumerate()
        .filter(|(_, s)| !s.trim().is_empty())
        .map(|(i, s)| {
            serde_json::from_str(record(s)).map_err(|e| {
                Problem(i + 1, format!("Invalid JSON at column {}", e.column())).into()
            })
        })
}

// Oxc's JSONC printer normalizes numeric exponents and fractional zeroes.
// Keep its layout and comments, but show literal changes in code review.
pub(super) fn restore_literals(raw: &str, formatted: &str) -> Result<String> {
    let literals = |token: &&str| matches!(token.as_bytes()[0], b'"' | b'-' | b'0'..=b'9');
    let mut original = tokens(raw).filter(literals);
    let mut output = String::with_capacity(formatted.len());
    let mut start = 0;
    for literal in tokens(formatted).filter(literals) {
        let span = range(formatted, literal);
        output.push_str(&formatted[start..span.start]);
        output.push_str(original.next().context("Extra literal in formatted JSON")?);
        start = span.end;
    }
    ensure!(
        original.next().is_none(),
        "Missing literal in formatted JSON"
    );
    output.push_str(&formatted[start..]);
    Ok(output)
}
