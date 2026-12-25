//! Shared by the formatted document and selected-fragment previews.
use super::input;
pub(super) use crate::theme::{FUNCTION as BOOLEAN, MODIFIER as NULL};
use crate::{
    document::{Line, Spans},
    pages::Source,
    theme::{
        CODE, COMMENT, CONSTANT as NUMBER, KEYWORD as ESCAPE, MEMBER as KEY, PUNCTUATION, STRING,
    },
};
use anyhow::{Result, ensure};
use std::borrow::Cow;

/// Give every field and item its own line. Values keep their spelling and
/// comments their place. A comma that is masked in `clean` separates nothing.
fn print(
    out: &mut String,
    raw: &str,
    clean: &str,
    blank_lines: bool,
    cancel: &impl Fn() -> bool,
) -> Result<()> {
    let (mut depth, mut previous, mut end, mut value_end) = (0, "", 0, 0);
    for (i, token) in input::tokens(raw).enumerate() {
        ensure!(i % 4096 != 0 || !cancel(), "Cancelled");
        let span = input::range(raw, token);
        let breaks = raw[end..span.start].bytes().filter(|&b| b == b'\n').count();
        end = span.end;
        let after_line_comment = previous.starts_with("//");
        if token == "," {
            if clean.as_bytes()[span.start] != b',' {
                continue;
            }
            // There it would become part of the comment.
            if after_line_comment {
                out.insert(value_end, ',');
                continue;
            }
        }
        let open = matches!(previous, "{" | "[");
        let close = matches!(token, "}" | "]");
        let comment = token.starts_with('/');
        let starts = open || previous == ",";
        let line = if comment {
            // With more behind it on the same line, a comment belongs to that.
            let rest = raw[end..].trim_start_matches([' ', '\t']);
            let last = rest.is_empty() || rest.starts_with(['\r', '\n']);
            breaks > 0 || starts && !last
        } else {
            starts || close || token != "," && previous.starts_with('/') && breaks > 0
        };
        depth -= usize::from(close);
        if after_line_comment || line && !(open && close) && !previous.is_empty() {
            if blank_lines && breaks > 1 && !open && !close {
                out.push('\n');
            }
            new_line(out, depth);
        } else if !(previous.is_empty() || open && close || matches!(token, "," | ":")) {
            out.push(' ');
        }
        depth += usize::from(matches!(token, "{" | "["));
        if comment {
            push_comment(out, token, depth);
        } else {
            out.push_str(token);
            value_end = out.len();
        }
        previous = token;
    }
    Ok(())
}

fn new_line(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

// Line up the stars of a block. Other text may be aligned in its own way.
fn push_comment(out: &mut String, comment: &str, depth: usize) {
    let mut lines = comment.lines();
    out.push_str(lines.next().unwrap_or_default().trim_end());
    let stars = lines.clone().all(|line| line.trim_start().starts_with('*'));
    for line in lines {
        if stars {
            new_line(out, depth);
            out.push(' ');
            out.push_str(line.trim());
        } else {
            out.push('\n');
            out.push_str(line.trim_end());
        }
    }
}

pub(super) fn pretty(raw: &str, lines: bool, cancel: impl Fn() -> bool) -> Result<String> {
    let clean = input::clean(raw, &cancel)?;
    // Blank lines group a file kept by hand, which often has comments.
    let blank_lines = matches!(clean, Cow::Owned(_));
    let mut output = String::with_capacity(raw.len());
    if !lines && !input::looks_like_lines(&clean) {
        if !clean.trim().is_empty() {
            serde_json::from_str::<&serde_json::value::RawValue>(&clean)?;
        }
        print(&mut output, raw, &clean, blank_lines, &cancel)?;
        output.push('\n');
        return Ok(output);
    }

    // Expand each record independently, keeping inter-record comments and
    // blank lines. No synthetic commas or brackets enter the displayed text.
    let gap = |output: &mut String, start: usize, end: usize| {
        // Only a record separator can survive masking in this gap. Commas
        // inside comments must stay in the original text.
        if let Some(i) = clean[start..end].find(',') {
            output.push_str(&raw[start..start + i]);
            output.push_str(&raw[start + i + 1..end]);
        } else {
            output.push_str(&raw[start..end]);
        }
    };
    let mut end = 0;
    for record in input::records(&clean) {
        ensure!(!cancel(), "Cancelled");
        let value = record?.get();
        let span = input::range(&clean, value);
        gap(&mut output, end, span.start);
        print(&mut output, &raw[span.clone()], value, blank_lines, &cancel)?;
        end = span.end;
    }
    gap(&mut output, end, raw.len());
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Ok(output)
}

// Preserve the source encoding label in the UI. Downstream diffing and
// paging always read the formatter's output as UTF-8.
pub fn source(
    src: &mut Source,
    encoding: usize,
    path: &str,
    render: bool,
    point: Option<(usize, usize)>,
    cancel: impl Fn() -> bool,
) -> Result<Option<(usize, usize)>> {
    let enc = src.encoding(encoding);
    // Keep the original file and bytes when leaving a preview. Returning
    // to source must also work if the file became invalid in the meantime.
    src.buffer()?;
    let (text, errors) = enc.decode_with_bom_removal(&src.prefix);
    if errors && !render {
        return Ok(None);
    }
    ensure!(!errors, "Cannot decode JSON as {}", enc.name());
    let formatted = if text.trim().is_empty() {
        String::new()
    } else {
        match pretty(&text, input::lines_path(path), &cancel) {
            Ok(value) => value,
            Err(error) if render => return Err(error.context("Cannot format JSON")),
            Err(_) => return Ok(None),
        }
    };
    ensure!(!cancel(), "Cancelled");
    let mapped = point.and_then(|p| {
        if render {
            input::translate(&text, &formatted, p)
        } else {
            input::translate(&formatted, &text, p)
        }
    });
    if render {
        *src = Source::bytes(formatted.into_bytes());
        src.original_encoding = Some(enc.name());
    }
    Ok(mapped)
}

// A linear scanner for JSON and JSONC. The spans use UTF-8 byte offsets,
// including on multibyte keys. Large minified lines bypass syntect.
#[derive(Default)]
pub struct Lexer {
    comment: bool,
    // The text to come starts partway through a line.
    partial: bool,
}

// Whether text cut out of a line starts inside a string. The first quote
// closes that string if a separator follows it.
fn starts_in_string(text: &str) -> bool {
    let mut escaped = false;
    for (i, b) in text.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => {
                let rest = text[i + 1..].trim_start();
                return rest.is_empty() || rest.starts_with([':', ',', ']', '}']);
            }
            _ => {}
        }
    }
    !text
        .bytes()
        .all(|b| b"0123456789+-.eE,:[]{} \ttruefalsn".contains(&b))
}

impl Lexer {
    pub fn starting(partial: bool) -> Self {
        Self {
            partial,
            ..Default::default()
        }
    }

    // The pager divides long lines into visual rows, sometimes halfway
    // through an escape or a string. Lex once and clip spans to each row.
    pub fn highlight(&mut self, rows: &[Line], mut emit: impl FnMut(usize, Spans)) {
        if let [line] = rows {
            emit(0, self.spans(&line.raw));
            return;
        }
        let text: String = rows.iter().map(|line| line.raw.as_str()).collect();
        let mut spans = self.spans(&text).into_iter().peekable();
        let mut offset = 0;
        for (i, row) in rows.iter().enumerate() {
            let len = row.raw.len();
            let mut clipped = Vec::new();
            while let Some(&(end, color)) = spans.peek() {
                clipped.push(((end - offset).min(len), color));
                if end > offset + len {
                    break;
                }
                spans.next();
                if end == offset + len {
                    break;
                }
            }
            emit(i, clipped);
            offset += len;
        }
    }

    pub(super) fn spans(&mut self, line: &str) -> Spans {
        let bytes = line.as_bytes();
        let mut spans = Vec::new();
        let mut string = std::mem::take(&mut self.partial) && starts_in_string(line);
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            let color = match bytes[i] {
                quote if string || quote == b'"' && !self.comment => {
                    let first = spans.len();
                    if !std::mem::take(&mut string) {
                        i += 1;
                    }
                    while i < bytes.len() {
                        match bytes[i] {
                            b'"' => {
                                i += 1;
                                break;
                            }
                            b'\\' => {
                                spans.push((i, STRING));
                                i += 1;
                                if let Some(&next) = bytes.get(i) {
                                    if next == b'u' {
                                        i += 1;
                                        for _ in 0..4 {
                                            if !bytes.get(i).is_some_and(u8::is_ascii_hexdigit) {
                                                break;
                                            }
                                            i += 1;
                                        }
                                    } else {
                                        i = line.ceil_char_boundary(i + 1);
                                    }
                                }
                                spans.push((i, ESCAPE));
                            }
                            _ => i += 1,
                        }
                    }
                    if line[i..].trim_start().starts_with(':') {
                        for (_, color) in &mut spans[first..] {
                            if *color == STRING {
                                *color = KEY;
                            }
                        }
                        KEY
                    } else {
                        STRING
                    }
                }
                _ if self.comment => {
                    if let Some(end) = line[i..].find("*/") {
                        i += end + 2;
                        self.comment = false;
                    } else {
                        i = bytes.len();
                    }
                    COMMENT
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i = bytes.len();
                    COMMENT
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    self.comment = true;
                    i += 2;
                    COMMENT
                }
                b'-' | b'0'..=b'9' => {
                    i += 1;
                    while matches!(
                        bytes.get(i),
                        Some(b'0'..=b'9' | b'e' | b'E' | b'-' | b'+' | b'.')
                    ) {
                        i += 1;
                    }
                    NUMBER
                }
                b'a'..=b'z' => {
                    while matches!(bytes.get(i), Some(b'a'..=b'z')) {
                        i += 1;
                    }
                    match &line[start..i] {
                        "true" | "false" => BOOLEAN,
                        "null" => NULL,
                        _ => CODE,
                    }
                }
                _ => {
                    i = line.ceil_char_boundary(i + 1);
                    while matches!(
                        bytes.get(i),
                        Some(b' ' | b'\t' | b'{' | b'}' | b'[' | b']' | b',' | b':')
                    ) {
                        i += 1;
                    }
                    PUNCTUATION
                }
            };
            spans.push((i, color));
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expands_every_level_and_keeps_literals_and_comments() -> Result<()> {
        let text = r#"// header
{"key":/* 42 */[1.2300e+14, -0, 12345678901234567890,], "url":"//\\\"/*,}*/", // hi

  /* two
     lines */
"escape":"\u00ff" // one
, "empty":{ }, /* lead */ "last":[ // open
  null, true /* tail */], /*last*/} // end"#;
        let expected = r#"// header
{
  "key": /* 42 */ [
    1.2300e+14,
    -0,
    12345678901234567890
  ],
  "url": "//\\\"/*,}*/", // hi

  /* two
     lines */
  "escape": "\u00ff", // one
  "empty": {},
  /* lead */ "last": [ // open
    null,
    true /* tail */
  ] /*last*/
} // end
"#;
        assert_eq!(pretty(text, false, || false)?, expected);
        assert_eq!(pretty(expected, false, || false)?, expected);
        let spaced = "[1,\n\n\n2]";
        assert_eq!(pretty(spaced, false, || false)?, "[\n  1,\n  2\n]\n");
        for value in [r#""\u0061\t""#, "-123", "true", "null", "[]", "{}"] {
            assert_eq!(pretty(value, false, || false)?.trim(), value);
        }
        assert!(pretty("not_json()", false, || false).is_err());
        assert!(pretty(text, false, || true).is_err());
        Ok(())
    }

    #[test]
    fn formats_each_record_and_locates_invalid_lines() -> Result<()> {
        let lines = "// heading\n{\"id\":1,} // one\n\n/* next */ [true,null,]\n\"// hi\"";
        let expected =
            "// heading\n{\n  \"id\": 1\n} // one\n\n/* next */ [\n  true,\n  null\n]\n\"// hi\"\n";
        for force in [true, false] {
            assert_eq!(pretty(lines, force, || false)?, expected);
            let err = pretty("{}\n// skip\n\n{bad}", force, || false).unwrap_err();
            assert!(err.to_string().contains("line 4"), "{err:#}");
        }
        let copied = "{\"id\":1}, // comma, too\n2 /*,*/,\n";
        assert_eq!(
            pretty(copied, false, || false)?,
            "{\n  \"id\": 1\n} // comma, too\n2 /*,*/\n"
        );
        assert!(pretty(lines, true, || true).is_err());
        for invalid in [
            "{} {}",
            "[,]",
            "[1,,]",
            "[1,/* x */,]",
            "/*/",
            "[] /*",
            "{\"bad\": foo()}",
        ] {
            assert!(pretty(invalid, false, || false).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn format_both_encodings_before_diffing() -> Result<()> {
        let text = r#"{"key":"λ","on":false}"#;
        let old = text.as_bytes().to_vec();
        let new = format!("\u{feff}{}", text.replace("false", "true"))
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let mut sides = [String::new(), String::new()];
        for (i, bytes) in [old, new].into_iter().enumerate() {
            let mut input = Source::bytes(bytes.clone());
            let start = Some((0, 16));
            let point = source(&mut input, 0, "data.json", true, start, || false)?;
            assert_eq!(point, Some((2, 8)));
            let mut raw = Source::bytes(bytes.clone());
            assert_eq!(
                source(&mut raw, 0, "data.json", false, point, || false)?,
                start
            );
            assert_eq!(raw.all()?, bytes);
            assert_eq!(input.original_encoding, Some(["UTF-8", "UTF-16LE"][i]));
            assert_eq!(input.encoding(2), encoding_rs::UTF_8);
            sides[i] = String::from_utf8(input.all()?)?;
        }
        let diff = crate::document::Text::new(&sides[0], &sides[1], "json");
        assert_eq!(diff.unified.iter().filter(|r| r.changed).count(), 2);
        assert_eq!(diff.lines[0][1].raw, "  \"key\": \"λ\",");
        assert_eq!(diff.lines[1][2].raw, "  \"on\": true");
        Ok(())
    }

    #[test]
    fn minified_json_keeps_colors_across_display_rows() -> Result<()> {
        use crate::{document::Mode, language::Language, pages::Book};
        let prefix = r#"{"x":""#;
        let raw = format!(
            r#"{prefix}{}\u00ff","ok":true}}"#,
            "a".repeat(4095 - prefix.len())
        );
        let src = Source::bytes(raw.into_bytes());
        let book = Book::new(
            [None, Some(src)],
            Mode::Current,
            Default::default(),
            false,
            0,
            "json".into(),
        )?;
        let text = book.page(0, || false)?;
        text.colorize(Language::JSON, || false, || {});
        let styles = text.styles(Language::JSON).unwrap();
        assert_eq!(styles.get(1, 0).unwrap().last(), Some(&(4096, ESCAPE)));
        let rest = styles.get(1, 1).unwrap();
        assert_eq!(rest[0], (5, ESCAPE));
        assert!(rest.contains(&(11, KEY)));
        assert!(rest.contains(&(16, BOOLEAN)));

        // A later page can start anywhere, usually inside a string.
        let items = (0..160_000).map(|i| format!(r#"{{"id":{i},"say":"x \"{i}\", y"}}"#));
        let raw = format!("[{}]", items.collect::<Vec<_>>().join(","));
        let whole = Lexer::default().spans(&raw);
        let book = Book::new(
            [None, Some(Source::bytes(raw.into_bytes()))],
            Mode::Current,
            Default::default(),
            false,
            0,
            "json".into(),
        )?;
        for page in 1..5 {
            let text = book.page(page, || false)?;
            text.colorize(Language::JSON, || false, || {});
            let styles = text.styles(Language::JSON).unwrap();
            // The last row can lose the colon that makes a string a key.
            for row in 0..text.lines[1].len() - 1 {
                let (_, start) = text.position(1, row);
                assert!(start > 0);
                for &(end, color) in styles.get(1, row).unwrap() {
                    let at = whole.partition_point(|&(e, _)| e < start + end);
                    assert_eq!(color, whole[at].1, "page {page} row {row}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn distinguishes_names_escapes_literals_and_comments() {
        let mut lexer = Lexer::default();
        let line = r#"{"ä\"k": "🌳\n", "b":[-0.42e+4, true, null]} // end"#;
        let mut start = 0;
        let spans = lexer
            .spans(line)
            .into_iter()
            .map(|(end, c)| {
                let part = &line[start..end];
                start = end;
                (part, c)
            })
            .collect::<Vec<_>>();
        for token in [
            ("\"ä", KEY),
            ("\\\"", ESCAPE),
            ("k\"", KEY),
            ("\"🌳", STRING),
            ("\\n", ESCAPE),
            ("-0.42e+4", NUMBER),
            ("true", BOOLEAN),
            ("null", NULL),
            ("// end", COMMENT),
        ] {
            assert!(spans.contains(&token), "{token:?} in {spans:?}");
        }
        lexer.spans("/* open");
        assert_eq!(lexer.spans("true */ false").last(), Some(&(13, BOOLEAN)));
    }
}
