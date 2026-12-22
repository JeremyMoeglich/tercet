//! Text interpretation is independent of the file's byte encoding and viewer.
use eframe::egui::Color32;
use std::sync::LazyLock;
use two_face::re_exports::syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::re_exports::syntect::{easy::HighlightLines, highlighting::Theme};

pub static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

// Use the same grammar, theme and multiline lexer state for file contents
// and code blocks returned by a language server.
pub struct Highlighter(HighlightLines<'static>);

impl Highlighter {
    pub fn new(language: Language) -> Self {
        static THEME: LazyLock<Theme> = LazyLock::new(crate::theme::syntax);
        Self(HighlightLines::new(language.syntax(), &THEME))
    }

    pub fn line(&mut self, text: &str, mut emit: impl FnMut(&str, Color32)) {
        if let Ok(parts) = self.0.highlight_line(text, &SYNTAX) {
            for (style, part) in parts {
                let c = style.foreground;
                emit(part, Color32::from_rgb(c.r, c.g, c.b));
            }
        } else {
            emit(text, crate::theme::CODE);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Language(pub &'static str);

impl Default for Language {
    fn default() -> Self {
        Self::PLAIN
    }
}

const JSON_EXTENSIONS: &[&str] = &[
    "jsonc",
    "jsonl",
    "ndjson",
    "code-workspace",
    "geojson",
    "webmanifest",
];

impl Language {
    pub const PLAIN: Self = Self("Plain Text");
    pub const XML: Self = Self("XML");
    pub const JSON: Self = Self("JSON");

    pub fn detect(path: &str, head: &str) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = name.rsplit('.').next().unwrap_or(name);
        if name == ".envrc" {
            return Self("Shell Script");
        }
        // Lock files and dotfiles have several unrelated formats.
        if matches!(name, "composer.lock" | "flake.lock" | "deno.lock")
            || (matches!(name, ".prettierrc" | ".eslintrc" | ".babelrc" | ".swcrc")
                && head.trim_start().starts_with('{'))
        {
            return Self::JSON;
        }
        match ext.to_ascii_lowercase().as_str() {
            "h" => return Self("C++"),
            "c" if ext == "C" => return Self("C++"),
            "c" => return Self("C"),
            "mjs" | "cjs" => return Self("JavaScript"),
            "jsx" => return Self("JSX"),
            "tsx" => return Self("TSX"),
            ext if JSON_EXTENSIONS.contains(&ext) => return Self::JSON,
            "svg" => return Self::XML,
            _ => {}
        }
        let by_name = SYNTAX
            .find_syntax_by_extension(name)
            .or_else(|| {
                name.match_indices('.')
                    .take(4)
                    .find_map(|(i, _)| SYNTAX.find_syntax_by_extension(&name[i + 1..]))
            })
            .or_else(|| SYNTAX.find_syntax_by_extension(ext));
        if by_name.is_none() && name.starts_with(".env.") {
            return Self("DotENV");
        }
        let detected = by_name.or_else(|| {
            let first = head.lines().next()?;
            (first.starts_with("#!") || first.starts_with("<?"))
                .then(|| SYNTAX.find_syntax_by_first_line(first))
                .flatten()
        });
        detected.map(Self::from_syntax).unwrap_or_default()
    }

    fn from_syntax(s: &'static SyntaxReference) -> Self {
        Self(match s.name.as_str() {
            "TypeScriptReact" => "TSX",
            "Bourne Again Shell (bash)" => "Shell Script",
            name => name,
        })
    }

    pub fn name_char(self, c: char) -> bool {
        c.is_alphanumeric()
            || c == '_'
            || match self.0 {
                "Nix" => matches!(c, '-' | '\''),
                _ => c == '$',
            }
    }

    pub fn identifier(self, line: &str, index: usize) -> Option<(usize, String)> {
        let mut offset = 0;
        let (byte, c) = line.char_indices().find(|(_, c)| {
            offset += if *c == '\t' { 4 } else { 1 };
            offset > index
        })?;
        let valid = |c| self.name_char(c);
        if !valid(c) {
            return None;
        }
        let start = line[..byte].trim_end_matches(valid).len();
        let end = line[byte..]
            .find(|c| !valid(c))
            .map_or(line.len(), |i| byte + i);
        Some((
            line[..start].encode_utf16().count(),
            line[start..end].to_owned(),
        ))
    }

    pub fn syntax(self) -> &'static SyntaxReference {
        SYNTAX
            .find_syntax_by_name(match self.0 {
                "TSX" | "JSX" => "TypeScriptReact",
                "Shell Script" => "Bourne Again Shell (bash)",
                name => name,
            })
            .unwrap_or_else(|| SYNTAX.find_syntax_plain_text())
    }

    pub fn all() -> &'static [Self] {
        static ALL: LazyLock<Vec<Language>> = LazyLock::new(|| {
            let mut list = SYNTAX
                .syntaxes()
                .iter()
                .filter(|s| !s.hidden && !s.file_extensions.is_empty())
                .map(Language::from_syntax)
                .collect::<Vec<_>>();
            list.push(Language("JSX"));
            list.sort_by_key(|l| l.0.to_lowercase());
            list.dedup();
            list
        });
        &ALL
    }

    pub fn extensions(self) -> impl Iterator<Item = &'static str> {
        let extra: &[&str] = match self.0 {
            "JavaScript" => &["cjs", "mjs"],
            "JSX" => &["jsx"],
            "Shell Script" => &[".envrc"],
            "JSON" => JSON_EXTENSIONS,
            _ => &[],
        };
        self.syntax()
            .file_extensions
            .iter()
            .map(String::as_str)
            .filter(move |&ext| self.0 != "JSX" && ext != ".envrc")
            .chain(extra.iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_languages_and_special_names() {
        for (path, expected) in [
            ("src/lib.rs", "Rust"),
            ("web/main.d.ts", "TypeScript"),
            ("app.mts", "TypeScript"),
            ("app.tsx", "TSX"),
            ("app.jsx", "JSX"),
            ("lib.cjs", "JavaScript"),
            ("data.jsonc", "JSON"),
            ("map.geoJSON", "JSON"),
            ("app.webmanifest", "JSON"),
            ("composer.lock", "JSON"),
            ("icon.svg", "XML"),
            ("src/main.c", "C"),
            ("Cargo.lock", "TOML"),
            ("src/Makefile", "Makefile"),
            (".gitignore", "Git Ignore"),
            ("Dockerfile", "Dockerfile"),
            ("flake.nix", "Nix"),
            ("main.wgsl", "WGSL"),
            (".env", "DotENV"),
            (".env.preview", "DotENV"),
            (".envrc", "Shell Script"),
            ("unknown.zzz", "Plain Text"),
        ] {
            let lang = Language::detect(path, "");
            assert_eq!(lang.0, expected, "{path}");
            assert!(Language::all().contains(&lang), "{path}");
        }
        assert_eq!(
            Language::detect("bin/tool", "#!/usr/bin/env python3\nprint(12)").0,
            "Python"
        );
        assert_eq!(Language::detect(".prettierrc", "  {}"), Language::JSON);
        assert_ne!(
            Language::detect(".prettierrc", "tabWidth: 4"),
            Language::JSON
        );
        assert_eq!(Language("TSX").syntax().name, "TypeScriptReact");
        assert_eq!(
            Language("Nix").identifier("  tax-rate' = 9", 5),
            Some((2, "tax-rate'".into()))
        );
        assert_eq!(Language("Rust").identifier("a-b", 1), None);
        for lang in Language::all() {
            assert!(
                lang == &Language::PLAIN || lang.syntax().name != "Plain Text",
                "{lang:?}"
            );
        }
    }
}
