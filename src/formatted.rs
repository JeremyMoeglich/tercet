//! Text laid out again to be read, such as minified code. In JSON and XML only
//! the space between the parts changes, so that values can be trusted.
pub mod oxc;
mod xml;
use crate::{json, language::Language, pages::Source, track::Remap};
use anyhow::{Context, Result, bail, ensure};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Json,
    Xml,
    Oxc,
}

fn kind(language: Language) -> Option<Kind> {
    match language {
        Language::JSON => Some(Kind::Json),
        Language::XML => Some(Kind::Xml),
        _ => oxc::reads(language).then_some(Kind::Oxc),
    }
}

/// Whether this language has such a view.
pub fn offered(language: Language) -> bool {
    kind(language).is_some()
}

/// Whether its files are often not laid out by hand.
pub fn data(language: Language) -> bool {
    matches!(kind(language), Some(Kind::Json | Kind::Xml))
}

pub fn title(language: Language) -> &'static str {
    match language.0 {
        "JSON" => "Formatted JSON",
        "XML" => "Formatted XML",
        "CSS" => "Formatted CSS",
        "SCSS" => "Formatted SCSS",
        "LESS" => "Formatted LESS",
        "JavaScript" => "Formatted JavaScript",
        "JSX" => "Formatted JSX",
        "TypeScript" => "Formatted TypeScript",
        "TSX" => "Formatted TSX",
        "HTML" => "Formatted HTML",
        "Vue" => "Formatted Vue",
        "Svelte" => "Formatted Svelte",
        _ => "Formatted",
    }
}

/// Replace a source by its formatted text, or only tell where a place in one of
/// them is in the other. The encoding keeps its name. Diffing and paging always
/// read UTF-8.
pub fn source(
    src: &mut Source,
    language: Language,
    encoding: usize,
    path: &str,
    render: bool,
    point: Option<(usize, usize)>,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<(usize, usize)>> {
    let Some(kind) = kind(language) else {
        bail!("Tercet can’t format {}", language.0);
    };
    let enc = src.encoding(encoding);
    // Keep the original file and bytes when leaving a preview. Returning
    // to source must also work if the file became invalid in the meantime.
    src.buffer()?;
    let text = enc.decode_with_bom_removal(&src.prefix).0;
    let formatted = match kind {
        _ if text.trim().is_empty() => Ok(String::new()),
        Kind::Json => json::format::pretty(&text, json::input::lines_path(path), cancel),
        Kind::Xml => xml::pretty(&text, cancel),
        Kind::Oxc => oxc::pretty(&text, language, cancel),
    };
    let formatted = match formatted {
        Ok(formatted) => formatted,
        Err(error) if render => {
            return Err(error).with_context(|| format!("Cannot format {}", language.0));
        }
        Err(_) => return Ok(None),
    };
    ensure!(!cancel(), "Cancelled");
    let mapped = point.and_then(|at| {
        let (from, to) = if render {
            (&*text, &*formatted)
        } else {
            (&*formatted, &*text)
        };
        match kind {
            Kind::Json => json::input::translate(from, to, at),
            _ => translate(from, to, at),
        }
    });
    if render {
        let secret = src.secret;
        *src = Source::bytes(formatted.into_bytes());
        src.original_encoding = Some(enc.name());
        src.secret = secret;
    }
    Ok(mapped)
}

// Oxc adds semicolons and changes quotes, but the words stay. Where one is
// depends on those around it.
fn translate(from: &str, to: &str, (line, column): (usize, usize)) -> Option<(usize, usize)> {
    let at = json::input::offset(from, line, column);
    let [old, new] = [from, to].map(|text| text.unicode_word_indices().collect::<Vec<_>>());
    let word = old
        .partition_point(|(start, _)| *start <= at)
        .saturating_sub(1);
    let mut input = imara_diff::InternedInput::default();
    input.update_before(old.iter().map(|(_, word)| *word));
    input.update_after(new.iter().map(|(_, word)| *word));
    let hunks: Vec<_> = crate::diff::compute(&input).hunks().collect();
    let (place, _) = Remap::mapped(&hunks, word, new.len())?;
    let (start, text) = new[place];
    let within = at.saturating_sub(old[word].0).min(text.len());
    let dest = start + text.floor_char_boundary(within);
    Some(json::input::position(&to[..dest]))
}

fn new_line(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

// Whether somebody left an empty line here to group what is around it.
fn spaced(gap: &str) -> bool {
    gap.bytes().filter(|&b| b == b'\n').count() > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_found_again_in_both_directions() -> Result<()> {
        let raw = "<a><b c='1'>é x</b><d/></a>";
        let mut source = Source::bytes(raw.into());
        let at = super::source(
            &mut source,
            Language::XML,
            0,
            "a.xml",
            true,
            Some((0, 20)),
            &|| false,
        )?;
        let text = String::from_utf8(source.all()?)?;
        assert_eq!(text, "<a>\n  <b c='1'>é x</b>\n  <d/>\n</a>\n");
        assert_eq!(at, Some((2, 3)));
        assert_eq!(translate(&text, raw, (2, 3)), Some((0, 20)));
        // Oxc puts a semicolon and quotes of its own there.
        let (from, to) = ("a('b')\nc('d')", "a(\"b\");\nc(\"d\");\n");
        assert_eq!(translate(from, to, (1, 3)), Some((1, 3)));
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
            let point = source(
                &mut input,
                Language::JSON,
                0,
                "data.json",
                true,
                start,
                &|| false,
            )?;
            assert_eq!(point, Some((2, 8)));
            let mut raw = Source::bytes(bytes.clone());
            assert_eq!(
                source(
                    &mut raw,
                    Language::JSON,
                    0,
                    "data.json",
                    false,
                    point,
                    &|| false
                )?,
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
}
