//! Shared by the formatted document and selected-fragment previews.
use crate::{
    document::{Line, Spans},
    pages::{Input, Source},
    theme::{CODE, DIM},
};
use anyhow::{Context as _, Result, ensure};
use eframe::egui::Color32;
use oxc_allocator::Allocator;
use oxc_formatter_json::{JsonFormatOptions, JsonVariant};
use std::{io::Cursor, sync::OnceLock};

pub(super) fn pretty(raw: &str) -> Result<String> {
    // Oxc parses a JS expression. Only feed it JSON, and keep pathological
    // nesting out of its recursive parser. RawValue never rounds numbers.
    serde_json::from_str::<&serde_json::value::RawValue>(raw)?;
    let mut depth = 0;
    let mut in_string = false;
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' if in_string => {
                bytes.next();
            }
            b'"' => in_string = !in_string,
            b'{' | b'[' if !in_string => {
                depth += 1;
                ensure!(depth <= 128, "Deep JSON. Use the original source.");
            }
            b'}' | b']' if !in_string => depth -= 1,
            _ => {}
        }
    }
    let arena = Allocator::new();
    let options = JsonFormatOptions {
        variant: JsonVariant::JsonStringify,
        ..Default::default()
    };
    let formatted =
        oxc_formatter_json::format(&arena, raw, options).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(formatted
        .print()
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .into_code())
}

// Preserve the source encoding label in the UI. Downstream diffing and
// paging always read the formatter's output as UTF-8.
pub fn source(src: &mut Source, encoding: usize) -> Result<()> {
    let enc = src.encoding(encoding);
    let bytes = src.all()?;
    let (text, errors) = enc.decode_with_bom_removal(&bytes);
    ensure!(!errors, "Cannot decode JSON as {}", enc.name());
    let bytes = if text.trim().is_empty() {
        Vec::new()
    } else {
        pretty(&text).context("Cannot format JSON")?.into_bytes()
    };
    let size = bytes.len() as u64;
    *src = Source::from_input(Input::Bytes(Cursor::new(bytes)), size)?;
    src.original_encoding = Some(enc.name());
    Ok(())
}

const KEY: Color32 = Color32::from_rgb(156, 198, 255);
const STRING: Color32 = Color32::from_rgb(238, 217, 158);
const ESCAPE: Color32 = Color32::from_rgb(241, 182, 217);
const NUMBER: Color32 = Color32::from_rgb(135, 220, 229);
const BOOLEAN: Color32 = Color32::from_rgb(213, 175, 255);
const NULL: Color32 = Color32::from_rgb(255, 189, 153);

// A linear scanner for JSON and JSONC. The spans use UTF-8 byte offsets,
// including on multibyte keys. Large minified lines bypass syntect.
#[derive(Default)]
pub struct Lexer {
    comment: bool,
}

impl Lexer {
    // The pager divides long lines into visual rows, sometimes halfway
    // through an escape or a string. Lex once and clip spans to each row.
    pub fn highlight(&mut self, rows: &[Line], out: &[OnceLock<Spans>]) {
        if let [line] = rows {
            let _ = out[0].set(self.spans(&line.raw));
            return;
        }
        let text: String = rows.iter().map(|line| line.raw.as_str()).collect();
        let mut spans = self.spans(&text).into_iter().peekable();
        let mut offset = 0;
        for (row, slot) in rows.iter().zip(out) {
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
            let _ = slot.set(clipped);
            offset += len;
        }
    }

    pub(super) fn spans(&mut self, line: &str) -> Spans {
        let bytes = line.as_bytes();
        let mut spans = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            let color = match bytes[i] {
                _ if self.comment => {
                    if let Some(end) = line[i..].find("*/") {
                        i += end + 2;
                        self.comment = false;
                    } else {
                        i = bytes.len();
                    }
                    DIM
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i = bytes.len();
                    DIM
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    self.comment = true;
                    i += 2;
                    DIM
                }
                b'"' => {
                    let first = spans.len();
                    i += 1;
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
                    CODE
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
    fn oxc_expands_without_changing_tokens() -> Result<()> {
        let text =
            r#"{"b":[true,null,-0,1.2300e+14,123456789012345678901234567890],"a":"\u00ff\n"}"#;
        let output = pretty(text)?;
        assert!(output.starts_with("{\n  \"b\": [\n    true,"), "{output:?}");
        assert_eq!(output.split_ascii_whitespace().collect::<String>(), text);
        for value in [r#""\u0061\t""#, "-123", "true", "null", "[]", "{}"] {
            assert_eq!(pretty(value)?.trim(), value);
        }
        assert!(pretty("not_json()").is_err());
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
            let size = bytes.len() as u64;
            let mut input = Source::from_input(Input::Bytes(Cursor::new(bytes)), size)?;
            source(&mut input, 0)?;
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
        let size = raw.len() as u64;
        let src = Source::from_input(Input::Bytes(Cursor::new(raw.into_bytes())), size)?;
        let book = Book::new(
            [None, Some(src)],
            Mode::Current,
            false,
            false,
            0,
            "json".into(),
        )?;
        let text = book.page(0, || false)?;
        text.colorize(Language::JSON, || false, || {});
        let styles = text.styles(Language::JSON).unwrap();
        let rows = &styles.lines[1];
        assert_eq!(rows[0].get().unwrap().last(), Some(&(4096, ESCAPE)));
        let rest = rows[1].get().unwrap();
        assert_eq!(rest[0], (5, ESCAPE));
        assert!(rest.contains(&(11, KEY)));
        assert!(rest.contains(&(16, BOOLEAN)));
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
            ("// end", DIM),
        ] {
            assert!(spans.contains(&token), "{token:?} in {spans:?}");
        }
        lexer.spans("/* open");
        assert_eq!(lexer.spans("true */ false").last(), Some(&(13, BOOLEAN)));
    }
}
