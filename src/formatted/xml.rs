//! Elements get a line each, unless there is text beside them, where a break
//! would show.
use super::{new_line, spaced};
use crate::json::input::{Problem, range};
use anyhow::{Result, bail, ensure};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use std::ops::Range;

// A longer tag has a line for each attribute.
const WIDTH: usize = 100;

enum Part<'a> {
    Open(BytesStart<'a>),
    Close,
    Empty(BytesStart<'a>),
    Text,
    /// A comment, an instruction or the type of the document.
    Other,
}

struct Piece<'a> {
    part: Part<'a>,
    span: Range<usize>,
    // Whether what is in this element has to stay as it is.
    keep: bool,
}

pub fn pretty(raw: &str, cancel: &dyn Fn() -> bool) -> Result<String> {
    let pieces = read(raw, cancel)?;
    let mut out = String::with_capacity(raw.len() * 5 / 4);
    let (mut depth, mut kept) = (0usize, 0usize);
    let mut gap = "";
    let mut opened = false;
    for piece in &pieces {
        ensure!(!cancel(), "Cancelled");
        let text = &raw[piece.span.clone()];
        if kept > 0 {
            match piece.part {
                Part::Open(_) => kept += 1,
                Part::Close => kept -= 1,
                _ => (),
            }
            depth -= usize::from(kept == 0);
            out.push_str(text);
            opened = false;
            continue;
        }
        if matches!(piece.part, Part::Text) && text.trim().is_empty() {
            gap = text;
            continue;
        }
        let close = matches!(piece.part, Part::Close);
        depth -= usize::from(close);
        // An element without anything in it stays together.
        if !(out.is_empty() || close && opened) {
            if spaced(gap) && !opened && !close {
                out.push('\n');
            }
            new_line(&mut out, depth);
        }
        gap = "";
        opened = false;
        match &piece.part {
            Part::Open(start) | Part::Empty(start) => {
                let long = 2 * depth + text.len() > WIDTH && start.attributes().count() > 1;
                tag(&mut out, raw, start, text, long.then_some(depth + 1));
            }
            _ => out.push_str(text.trim()),
        }
        if matches!(piece.part, Part::Open(_)) {
            depth += 1;
            opened = true;
            kept = usize::from(piece.keep);
        }
    }
    out.push('\n');
    Ok(out)
}

fn read<'a>(raw: &'a str, cancel: &dyn Fn() -> bool) -> Result<Vec<Piece<'a>>> {
    let mut reader = Reader::from_str(raw);
    let mut pieces: Vec<Piece> = vec![];
    let mut open: Vec<usize> = vec![];
    let mut start = 0;
    loop {
        ensure!(!cancel(), "Cancelled");
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(error) => {
                let at = raw.floor_char_boundary(reader.error_position() as usize);
                bail!(Problem::after(&raw[..at], error.to_string()));
            }
        };
        let mut keep = false;
        let part = match event {
            Event::Start(tag) => {
                for attribute in tag.attributes() {
                    let attribute =
                        attribute.map_err(|e| Problem::after(&raw[..start], e.to_string()))?;
                    keep |=
                        attribute.key.as_ref() == "xml:space" && &*attribute.value == "preserve";
                }
                Part::Open(tag)
            }
            Event::End(_) => Part::Close,
            Event::Empty(tag) => {
                for attribute in tag.attributes() {
                    attribute.map_err(|e| Problem::after(&raw[..start], e.to_string()))?;
                }
                Part::Empty(tag)
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => Part::Text,
            Event::Eof => break,
            _ => Part::Other,
        };
        let end = reader.buffer_position() as usize;
        let span = start..end;
        start = end;
        match part {
            Part::Open(_) => open.push(pieces.len()),
            Part::Close => {
                open.pop();
            }
            Part::Text if !raw[span.clone()].trim().is_empty() => {
                if let Some(&around) = open.last() {
                    pieces[around].keep = true;
                }
            }
            _ => (),
        }
        pieces.push(Piece { part, span, keep });
    }
    if let Some(&at) = open.last() {
        let span = pieces[at].span.clone();
        let Part::Open(tag) = &pieces[at].part else {
            unreachable!("only these are kept as open")
        };
        let problem = format!("<{}> is never closed. It starts", tag.name().as_ref());
        bail!(Problem::after(&raw[..span.start], problem));
    }
    Ok(pieces)
}

// Space around an attribute means nothing. Its value and quotes stay.
fn tag(out: &mut String, raw: &str, tag: &BytesStart, text: &str, each: Option<usize>) {
    out.push('<');
    out.push_str(tag.name().as_ref());
    for attribute in tag.attributes().flatten() {
        match each {
            Some(depth) => new_line(out, depth),
            None => out.push(' '),
        }
        out.push_str(attribute.key.as_ref());
        out.push('=');
        // The parser leaves the value where it is in the file.
        let value = range(raw, &attribute.value);
        out.push_str(&raw[value.start - 1..value.end + 1]);
    }
    out.push_str(if text.ends_with("/>") { "/>" } else { ">" });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_space_that_means_nothing_changes() -> Result<()> {
        let raw = "<?xml version=\"1.0\"?><!-- a  b --><r><e></e><e  a = \"1  2\"\n b='>' />\
            <p>one <b>two</b>\n  <i><u/></i> three</p><c><![CDATA[ x ]]></c>\
            <s xml:space='preserve'> <t/> </s>\n\n\n<l>&amp;</l></r>";
        let expected = "<?xml version=\"1.0\"?>\n<!-- a  b -->\n<r>\n  <e></e>\n  <e a=\"1  2\" b='>'/>\n  \
            <p>one <b>two</b>\n  <i><u/></i> three</p>\n  <c><![CDATA[ x ]]></c>\n  \
            <s xml:space='preserve'> <t/> </s>\n\n  <l>&amp;</l>\n</r>\n";
        let text = pretty(raw, &|| false)?;
        assert_eq!(text, expected);
        assert_eq!(pretty(&text, &|| false)?, expected);
        let long = format!("<a><b one='{0}' two='{0}'/></a>", "x".repeat(50));
        assert_eq!(pretty(&long, &|| false)?.lines().count(), 5);
        Ok(())
    }

    #[test]
    fn a_broken_document_says_where() {
        for (raw, line) in [("<a>\n<b>\n</a>", 3), ("<a>\n<b>\n</b>", 1), ("<a\n\n", 1)] {
            let error = pretty(raw, &|| false).unwrap_err().to_string();
            assert!(error.ends_with(&format!("on line {line}")), "{error}");
        }
    }
}
