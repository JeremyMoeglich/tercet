//! LSP MarkupContent and legacy MarkedString. Keep documentation inert.
//! Only fenced code, inline literals and emphasis need special treatment.
use crate::{
    language::{Highlighter, Language},
    theme::{ACCENT, CODE, DIM, FG},
};
use eframe::egui::{Color32, FontId, TextFormat, text::LayoutJob};
use serde_json::Value;

fn mono(color: Color32) -> TextFormat {
    TextFormat::simple(FontId::monospace(14.), color)
}

fn code_language(tag: &str, source: Language) -> Language {
    let name = tag.split([',', ' ', '\t']).next().unwrap_or_default();
    if name.is_empty() {
        return source;
    }
    Language::all()
        .iter()
        .find(|lang| lang.0.eq_ignore_ascii_case(name))
        .copied()
        .unwrap_or_else(|| Language::detect(name, ""))
}

fn signature(job: &mut LayoutJob, lexer: &mut Highlighter, mut line: &str) {
    // tsserver prefixes fragments with metadata. Give a bare property
    // type the same grammar context as the right side of a type alias.
    let mut prefix = "";
    if let Some((label, body)) = line.split_once(") ")
        && matches!(
            label,
            "(property" | "(parameter" | "(method" | "(alias" | "(local var"
        )
    {
        job.append(&line[..line.len() - body.len()], 0., mono(DIM));
        line = body;
        if matches!(label, "(property" | "(parameter" | "(local var")
            && let Some((_, ty)) = body.split_once(": ")
        {
            job.append(&body[..body.len() - ty.len()], 0., mono(CODE));
            line = ty;
            prefix = "type T = ";
        } else if label == "(method" {
            prefix = "function ";
        }
    }
    let mut skip = prefix.len();
    lexer.line(&format!("{prefix}{line}\n"), |part, color| {
        let start = skip.min(part.len());
        skip -= start;
        let part = part[start..].trim_end_matches('\n');
        if !part.is_empty() {
            job.append(part, 0., mono(color));
        }
    });
}

fn docs(job: &mut LayoutJob, mut line: &str) {
    let mut body = TextFormat::simple(FontId::proportional(13.), DIM);
    if line.starts_with('#')
        && let Some(title) = line.trim_start_matches('#').strip_prefix(' ')
    {
        body.color = FG;
        line = title;
    } else if let Some(item) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) {
        job.append("•  ", 0., body.clone());
        line = item;
    }
    while let Some(i) = line.find(['`', '*']) {
        let marker = if line[i..].starts_with("**") {
            "**"
        } else {
            &line[i..i + 1]
        };
        let rest = &line[i + marker.len()..];
        let Some((inside, tail)) = rest.split_once(marker) else {
            break;
        };
        job.append(&line[..i], 0., body.clone());
        let style = if marker == "`" {
            mono(ACCENT)
        } else {
            TextFormat::simple(FontId::proportional(13.), FG)
        };
        job.append(inside, 0., style);
        line = tail;
    }
    job.append(line, 0., body);
}

pub(super) fn render(contents: &Value, source: Language) -> Option<LayoutJob> {
    let parts = contents
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(contents));
    let mut job = LayoutJob::default();
    let mut lines = 0;
    for part in parts {
        let Some(text) = part.as_str().or(part["value"].as_str()) else {
            continue;
        };
        let mut code = part["language"]
            .as_str()
            .map(|tag| Highlighter::new(code_language(tag, source)));
        let plain = part["kind"] == "plaintext";
        for line in text.lines() {
            let line = line.trim_end();
            if !plain && let Some(tag) = line.trim_start().strip_prefix("```") {
                code = if code.is_some() {
                    None
                } else {
                    Some(Highlighter::new(code_language(tag.trim(), source)))
                };
                continue;
            }
            if line.is_empty() || (code.is_none() && line.trim() == "---") {
                continue;
            }
            if lines == 8 || job.text.len() >= 640 {
                job.append("…", 0., mono(DIM));
                return Some(job);
            }
            if lines != 0 {
                job.append("\n", 0., mono(CODE));
            }
            let end = line.floor_char_boundary(640 - job.text.len().min(640));
            let clipped = &line[..end];
            if plain && lines == 0 {
                code = Some(Highlighter::new(source));
            }
            if let Some(lexer) = &mut code {
                signature(&mut job, lexer, clipped);
            } else {
                docs(&mut job, clipped);
            }
            if plain {
                code = None;
            }
            if end < line.len() {
                job.append("…", 0., mono(DIM));
                return Some(job);
            }
            lines += 1;
        }
    }
    (!job.text.is_empty()).then_some(job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn signatures_keep_their_grammar_and_documentation() {
        let md = json!({"kind":"markdown","value":"\n```typescript\nconst count: number\n```\n\n---\n\nItems for `count`"});
        let job = render(&md, Language::PLAIN).unwrap();
        assert_eq!(job.text, "const count: number\nItems for count");
        let token = |text| {
            job.sections
                .iter()
                .find(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0] == text)
                .unwrap()
                .format
                .color
        };
        assert_ne!(token("const"), token("number"));
        assert_ne!(token("number"), CODE);
        let property = json!({"language": "typescript", "value": "(property) count: number"});
        let field = render(&property, Language::PLAIN).unwrap();
        assert_eq!(field.text, "(property) count: number");
        assert_eq!(field.sections.last().unwrap().format.color, token("number"));
        let old = json!([{"language":"rust","value":"let a: i32"},"Docs"]);
        let job = render(&old, Language::PLAIN).unwrap();
        assert_eq!(job.text, "let a: i32\nDocs");
        assert_ne!(job.sections[0].format.color, CODE);
        assert!(render(&Value::Null, Language::PLAIN).is_none());
        assert!(
            render(&json!("🪶".repeat(900)), Language::PLAIN)
                .unwrap()
                .text
                .ends_with('…')
        );
    }
}
