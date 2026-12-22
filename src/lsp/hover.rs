//! LSP MarkupContent and legacy MarkedString. Keep documentation inert.
//! Only fenced code, inline literals and emphasis need special treatment.
use crate::{
    language::{Highlighter, Language},
    theme::{CODE, DIM, FG, MEMBER, PARAMETER, PUNCTUATION, TYPE},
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

// tsserver and Pyright annotate fragments with their role. Prefix bare
// TypeScript types and methods for the grammar only.
fn fragment<'a>(job: &mut LayoutJob, lang: Language, line: &'a str) -> (&'static str, &'a str) {
    let Some((label, mut body)) = line.split_once(") ") else {
        return ("", line);
    };
    let field = match label {
        "(property" => Some(MEMBER),
        "(parameter" => Some(PARAMETER),
        "(local var" | "(variable" => Some(CODE),
        "(method" | "(function" | "(alias" => None,
        _ => return ("", line),
    };
    job.append(&line[..line.len() - body.len()], 0., mono(DIM));
    if matches!(label, "(property" | "(method")
        && let Some((owner, _)) = body.split(['(', ':']).next().unwrap().rsplit_once('.')
    {
        job.append(owner, 0., mono(TYPE));
        job.append(".", 0., mono(PUNCTUATION));
        body = &body[owner.len() + 1..];
    }
    let js = matches!(lang.0, "TypeScript" | "TSX" | "JavaScript" | "JSX");
    if let Some(color) = field
        && let Some((name, ty)) = body.split_once(": ")
    {
        job.append(name, 0., mono(color));
        job.append(": ", 0., mono(PUNCTUATION));
        (if js { "type T = " } else { "" }, ty)
    } else if js && label == "(method" {
        ("function ", body)
    } else {
        ("", body)
    }
}

fn signature(job: &mut LayoutJob, lexer: &mut Highlighter, line: &str) {
    let (prefix, line) = fragment(job, lexer.language(), line);
    let mut skip = prefix.len();
    lexer.line(&format!("{prefix}{line}\n"), |part, color| {
        let start = skip.min(part.len());
        skip -= start;
        let part = part[start..].trim_end_matches('\n');
        if !part.is_empty() {
            job.append(part, 0., mono(color));
        }
    });
    // rust-analyzer omits the opening brace between an impl header
    // and its method. Without it the grammar reads the method as a type.
    if lexer.language().0 == "Rust"
        && (line.starts_with("impl<") || line.starts_with("impl "))
        && !line.ends_with('{')
    {
        lexer.line("{\n", |_, _| {});
    }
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
            mono(CODE)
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
            if plain && lines == 0 {
                code = Some(Highlighter::new(source));
            }
            // Leave room for the first sentences after long signatures.
            if lines == 10 || job.text.len() >= 640 {
                job.append("…", 0., mono(DIM));
                return Some(job);
            }
            if code.is_some() && (lines >= 8 || job.text.len() >= 480) {
                if !job.text.ends_with('…') {
                    job.append("…", 0., mono(DIM));
                }
                continue;
            }
            if lines != 0 {
                job.append("\n", 0., mono(CODE));
            }
            let limit: usize = if code.is_some() { 480 } else { 640 };
            let end = line.floor_char_boundary(limit.saturating_sub(job.text.len()));
            let clipped = &line[..end];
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
                if code.is_none() {
                    return Some(job);
                }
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
        let token = |job: &LayoutJob, text: &str| {
            job.sections
                .iter()
                .find(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0] == text)
                .unwrap()
                .format
                .color
        };
        assert_ne!(token(&job, "const"), token(&job, "number"));
        assert_ne!(token(&job, "number"), CODE);
        let property =
            json!({"language": "typescript", "value": "(property) Invoice.count: number"});
        let field = render(&property, Language::PLAIN).unwrap();
        assert_eq!(field.text, "(property) Invoice.count: number");
        assert_eq!(
            field.sections.last().unwrap().format.color,
            token(&job, "number")
        );
        assert_eq!(token(&field, "count"), MEMBER);
        let rust = json!([{"language":"rust","value":"impl<T> Store<T>\npub fn get(&self, key: T)\nwhere\n    T: Eq,\n    T: Hash,\n    T: Clone,\n    T: Send,\n    T: Sync,\n    T: Sized,"}, "Look up a key."]);
        let method = render(&rust, Language::PLAIN).unwrap();
        assert_eq!(token(&method, "get"), crate::theme::FUNCTION);
        assert!(method.text.ends_with("Look up a key."));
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
