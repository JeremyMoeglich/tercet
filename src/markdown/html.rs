//! The tags that turn up in READMEs. Any other tag is left out and its
//! contents stay. Nothing in here can run or load anything.
use super::parse::Builder;
use super::*;
use crate::theme::ACCENT;

fn attribute(tag: &str, name: &str) -> Option<String> {
    static ATTRIBUTE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?s)\s([a-zA-Z-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
            .unwrap()
    });
    ATTRIBUTE.captures_iter(tag).find_map(|c| {
        let value = c.get(2).or(c.get(3)).or(c.get(4))?;
        c[1].eq_ignore_ascii_case(name)
            .then(|| text(value.as_str()))
    })
}

fn text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.bytes().take(12).position(|b| b == b';');
        let character = end.and_then(|end| {
            let name = &rest[1..end];
            Some(match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                "copy" => '©',
                "middot" => '·',
                "bull" => '•',
                "mdash" => '—',
                "ndash" => '–',
                "rarr" => '→',
                "larr" => '←',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            })
        });
        match (character, end) {
            (Some(c), Some(end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

impl Builder<'_> {
    pub fn html(&mut self, html: &str) {
        let mut rest = html;
        while let Some(i) = rest.find('<') {
            self.words(&rest[..i]);
            rest = &rest[i..];
            let close = if rest.starts_with("<!--") { "-->" } else { ">" };
            let Some(end) = rest.find(close).map(|i| i + close.len()) else {
                return;
            };
            let tag = &rest[..end];
            rest = &rest[end..];
            let name = self.tag(tag);
            // Their contents aren't text.
            if matches!(name.as_str(), "script" | "style") {
                let close = rest.find("</").unwrap_or(rest.len());
                rest = &rest[close..];
            }
        }
        self.words(rest);
    }

    fn words(&mut self, raw: &str) {
        let text = text(raw);
        let mut words = String::new();
        if text.starts_with(char::is_whitespace) && !self.text.ends_with([' ', '\n']) {
            words.push(' ');
        }
        for word in text
            .split(|c: char| c.is_ascii_whitespace())
            .filter(|w| !w.is_empty())
        {
            words.push_str(word);
            words.push(' ');
        }
        if !text.ends_with(|c: char| c.is_ascii_whitespace()) {
            words.pop();
        }
        if self.text.is_empty() {
            words.drain(..words.len() - words.trim_start().len());
        }
        self.push(&words);
    }

    fn tag(&mut self, tag: &str) -> String {
        let inner = tag.trim_start_matches(['<', '/']);
        let end = inner.find(|c: char| !c.is_ascii_alphanumeric());
        let name = inner[..end.unwrap_or(inner.len())].to_ascii_lowercase();
        let close = tag.starts_with("</");
        if !close && let Some(id) = attribute(tag, "id").or_else(|| attribute(tag, "name")) {
            self.anchors.push(id.to_lowercase());
        }
        if close {
            self.close(&name);
        }
        match name.as_str() {
            "td" | "th" if close => self.push("  "),
            "br" => self.push("\n"),
            _ if close => (),
            "b" | "strong" | "summary" => self.open(&name, |s| s.bold = true),
            "i" | "em" => self.open(&name, |s| s.italic = true),
            "s" | "del" | "strike" => self.open(&name, |s| s.strike = true),
            "code" | "kbd" | "samp" | "tt" => self.open(&name, |s| s.code = true),
            "a" => {
                if let Some(url) = attribute(tag, "href") {
                    let link = self.link(url);
                    self.open(&name, |s| (s.link, s.ink) = (Some(link), ACCENT));
                }
            }
            "img" => {
                if let Some(url) = attribute(tag, "src") {
                    let alt = attribute(tag, "alt").unwrap_or_default();
                    let width = attribute(tag, "width")
                        .and_then(|w| w.trim_end_matches("px").parse::<f32>().ok())
                        .filter(|w| (1.0..=8192.).contains(w));
                    self.image(&url, &alt, width);
                }
            }
            _ => (),
        }
        let block = matches!(
            name.as_str(),
            "p" | "div" | "center" | "details" | "summary" | "table" | "tr" | "ul" | "ol" | "li"
        );
        let heading = match name.as_bytes() {
            [b'h', level @ b'1'..=b'6'] => Some(level - b'0'),
            _ => None,
        };
        if block || heading.is_some() {
            self.flush();
            let centered = name == "center"
                || attribute(tag, "align").is_some_and(|a| a.eq_ignore_ascii_case("center"));
            if close {
                self.centered.pop_if(|open| *open == name);
            } else if centered {
                self.centered.push(name.clone());
            }
            if !close && name == "li" {
                self.push("• ");
            }
        }
        if let Some(level) = heading {
            if close {
                self.kind = Kind::Text;
            } else {
                self.kind = Kind::Heading(level);
                self.open(&name, |s| s.bold = true);
            }
        }
        name
    }
}
