//! Text interpretation is independent of the file's byte encoding and viewer.
use crate::theme;
use eframe::egui::Color32;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use std::{collections::HashMap, ops::Range, sync::LazyLock};
use syntect::{
    highlighting::{HighlightState, Highlighter as Stylist, RangedHighlightIterator, Theme},
    parsing::{
        ParseState, Scope, ScopeStack, ScopeStackOp, SyntaxDefinition, SyntaxReference, SyntaxSet,
        SyntaxSetBuilder,
    },
};

static STYLES: LazyLock<Stylist<'static>> = LazyLock::new(|| {
    static THEME: LazyLock<Theme> = LazyLock::new(theme::syntax);
    Stylist::new(&THEME)
});

static SYNTAX: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

// Kept apart, because adding to the bundled set means linking all of it again.
static IBM_I: LazyLock<SyntaxSet> = LazyLock::new(|| {
    let mut set = SyntaxSetBuilder::new();
    for grammar in [
        include_str!("../assets/rpg.sublime-syntax"),
        include_str!("../assets/cl.sublime-syntax"),
        include_str!("../assets/dds.sublime-syntax"),
    ] {
        set.add(SyntaxDefinition::load_from_str(grammar, true, None).expect("valid grammar"));
    }
    set.build()
});

// By extension or whole name in lower case. Lists of files ask for every one
// of them. The later definition wins, as in the set itself.
static NAMES: LazyLock<HashMap<String, &'static SyntaxReference>> = LazyLock::new(|| {
    let names = |s: &'static SyntaxReference| {
        (s.file_extensions.iter()).map(move |name| (name.to_ascii_lowercase(), s))
    };
    SYNTAX.syntaxes().iter().flat_map(names).collect()
});

// Use the same grammar, theme and multiline lexer state for file contents
// and code blocks returned by a language server.
#[derive(Clone, PartialEq, Eq)]
pub struct Highlighter {
    language: Language,
    lexer: ParseState,
    styles: HighlightState,
    // The Markdown grammar knows many languages in a code block, but no diff.
    // Keep how far the block is indented as well.
    patch: Option<(usize, Box<Self>)>,
}

// SAFETY: Only the lexer's capture groups aren't already Send and Sync. They
// own their arrays behind raw pointers and never write through a shared one.
unsafe impl Send for Highlighter {}
unsafe impl Sync for Highlighter {}

impl Highlighter {
    pub fn new(language: Language) -> Self {
        Self {
            language,
            lexer: ParseState::new(language.syntax()),
            styles: HighlightState::new(&STYLES, ScopeStack::new()),
            patch: None,
        }
    }

    // Bound the cost of copying nested scope stacks into checkpoints.
    pub fn can_cache(&self) -> bool {
        self.styles.path.len() <= 32
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn line(&mut self, text: &str, mut emit: impl FnMut(&str, Color32)) {
        let Ok(mut ops) = self.lexer.parse_line(text, self.language.grammars()) else {
            return emit(text, theme::CODE);
        };
        if self.language == Language::MARKDOWN {
            // Nothing inside an unknown block has a scope until its end.
            if ops.is_empty()
                && let Some((indent, patch)) = &mut self.patch
            {
                let blank = |c: char| c == ' ' || c == '\t';
                let room = text.len() - text.trim_start_matches(blank).len();
                let (margin, rest) = text.split_at(room.min(*indent));
                emit(margin, theme::CODE);
                return patch.line(rest, emit);
            }
            let fence = text.trim_start();
            let tag = fence.trim_start_matches(['`', '~']);
            self.patch = (!ops.is_empty() && tag.trim() == "diff" && tag != fence).then(|| {
                let indent = text.len() - fence.len();
                (indent, Box::new(Self::new(Language("Diff"))))
            });
        }
        if matches!(self.language.0, "TypeScript" | "TSX") && text.contains("type") {
            type_imports(text, &mut ops);
        }
        let classify = matches!(
            self.language.0,
            "Rust" | "C++" | "Python" | "TypeScript" | "TSX" | "JavaScript" | "JSX"
        );
        for (style, part, range) in
            RangedHighlightIterator::new(&mut self.styles, &ops, text, &STYLES)
        {
            let c = style.foreground;
            let color = Color32::from_rgb(c.r, c.g, c.b);
            if classify && color == theme::CODE {
                names(text, range.start, range.end, &mut emit);
            } else if (color == theme::KEYWORD && primitive(self.language, part))
                || (color == theme::FUNCTION && constructor(self.language, &text[..range.start]))
            {
                emit(part, theme::TYPE);
            } else {
                emit(part, color);
            }
        }
    }
}

// The scope of a constructor expression also covers calls inside its
// arguments. Only the name following "new" (possibly qualified) is a type.
fn constructor(language: Language, before: &str) -> bool {
    if !matches!(language.0, "TypeScript" | "TSX" | "JavaScript" | "JSX") {
        return false;
    }
    let ident = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    before
        .trim_end_matches(|c| c == '.' || ident(c))
        .trim_end()
        .strip_suffix("new")
        .is_some_and(|s| !s.ends_with(ident))
}

// The TS grammars know "import type" but tokenize both words of
// "{ type User }" as aliases. A bare "{ type }" is a real name.
fn type_imports(text: &str, ops: &mut [(usize, ScopeStackOp)]) {
    static ALIAS: LazyLock<Scope> =
        LazyLock::new(|| Scope::new("variable.other.readwrite.alias").unwrap());
    static TYPE: LazyLock<Scope> = LazyLock::new(|| Scope::new("keyword.control.type").unwrap());
    for (offset, op) in ops {
        if let ScopeStackOp::Push(scope) = op
            && ALIAS.is_prefix_of(*scope)
            && let Some(after) = text[*offset..].strip_prefix("type")
            && (after.starts_with(char::is_whitespace) || after.starts_with('/'))
            && !after.trim_start().starts_with([',', '}'])
        {
            *scope = *TYPE;
        }
    }
}

// These grammars put primitives and declarations in the same scope.
fn primitive(language: Language, token: &str) -> bool {
    const RUST: &[&str] = &[
        "bool", "char", "str", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32",
        "u64", "u128", "usize", "f32", "f64",
    ];
    match language.0 {
        "Rust" => RUST.contains(&token),
        "WGSL" => {
            ["vec", "mat", "texture_"]
                .iter()
                .any(|prefix| token.starts_with(prefix))
                || matches!(
                    token,
                    "array" | "atomic" | "ptr" | "sampler" | "bool" | "f16" | "f32" | "i32" | "u32"
                )
        }
        _ => false,
    }
}

// Grammars often leave a whole fragment like "[Hit]," unclassified.
// Split only plain spans. Never reinterpret a string or comment.
fn names(text: &str, mut start: usize, end: usize, emit: &mut impl FnMut(&str, Color32)) {
    let ident = |c: char| c == '_' || c.is_alphanumeric();
    while start < end {
        let rest = &text[start..end];
        let first = rest.chars().next().unwrap();
        let word = ident(first);
        let len = rest.find(|c| ident(c) != word).unwrap_or(rest.len());
        let token = &rest[..len];
        let after = &text[start + len..];
        let color = if !word {
            theme::PUNCTUATION
        } else if first.is_uppercase() {
            if len > 1
                && token
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c == b'_' || c.is_ascii_digit())
            {
                theme::CONSTANT
            } else {
                theme::TYPE
            }
        } else if after.starts_with('(') || after.starts_with("!(") {
            theme::FUNCTION
        } else if text[..start].ends_with('.') {
            theme::MEMBER
        } else {
            theme::CODE
        };
        emit(token, color);
        start += len;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Language(pub &'static str);

impl Default for Language {
    fn default() -> Self {
        Self::PLAIN
    }
}

impl Serialize for Language {
    fn serialize<S: Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(out)
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let name = String::deserialize(input)?;
        let own = [Self::PLAIN, Self::TERMINAL];
        let known = own.iter().chain(Self::all()).find(|l| l.0 == name);
        // Some are only found by the name of a file.
        let known = known.copied().or_else(|| {
            let syntax = SYNTAX.syntaxes().iter().find(|s| s.name == name)?;
            Some(Self::from_syntax(syntax))
        });
        known.ok_or_else(|| D::Error::custom(format!("Unknown language {name}")))
    }
}

/// What a file is for, in the order a change is worth reading. Anything
/// without a programming language counts as data, including prose.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Purpose {
    Code,
    Test,
    Data,
}

impl Purpose {
    pub fn of(path: &str) -> Self {
        // Snapshots and fixtures in a test folder are still data.
        if !Language::detect(path, "").code() {
            return Self::Data;
        }
        let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
        let stem = name.split('.').next().unwrap_or_default();
        let test = folders
            .split('/')
            .any(|f| matches!(f, "test" | "tests" | "__tests__" | "testing"))
            || name.contains(".test.")
            || name.contains(".spec.")
            || matches!(stem, "test" | "tests")
            || stem.ends_with("_test")
            || stem.ends_with("_tests")
            || stem.starts_with("test_");
        if test { Self::Test } else { Self::Code }
    }
}

/// A file name, and then the same without what programs and people add to keep
/// another version beside it, as in `config.json.bak` and `server.log.1`.
pub fn versions(name: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(name), |name| {
        if let Some(rest) = name.strip_suffix('~') {
            return (!rest.is_empty()).then_some(rest);
        }
        let (rest, added) = name.rsplit_once('.')?;
        let word = added.trim_end_matches(|c: char| c.is_ascii_digit());
        let known = if word.chars().all(|c| matches!(c, '0'..='9' | '-' | '_')) {
            // A number or a date. On its own it can also be a version.
            rest.contains('.')
        } else {
            ADDED.iter().any(|known| word.eq_ignore_ascii_case(known))
        };
        (known && !rest.is_empty()).then_some(rest)
    })
}

const ADDED: &[&str] = &[
    "bak",
    "backup",
    "old",
    "orig",
    "original",
    "save",
    "saved",
    "copy",
    "prev",
    "previous",
    "new",
    "tmp",
    "temp",
    "disabled",
    "off",
    "dist",
    "default",
    "example",
    "sample",
    "template",
    "tmpl",
    "tpl",
    "in",
    "pacnew",
    "pacsave",
    "pacorig",
    "rpmnew",
    "rpmsave",
    "rpmorig",
    "dpkg-dist",
    "dpkg-new",
    "dpkg-old",
    "ucf-dist",
    "ucf-new",
    "ucf-old",
];

const JSON_EXTENSIONS: &[&str] = &[
    "jsonc",
    "jsonl",
    "ndjson",
    "code-workspace",
    "geojson",
    "webmanifest",
];

const RPG_EXTENSIONS: &[&str] = &["rpgle", "sqlrpgle", "rpgleinc", "rpg", "sqlrpg", "rpginc"];
const CL_EXTENSIONS: &[&str] = &["clle", "clp"];
const DDS_EXTENSIONS: &[&str] = &["dds", "dspf", "prtf", "pf", "lf"];

impl Language {
    pub const PLAIN: Self = Self("Plain Text");
    /// Colored by the program that printed it.
    pub const TERMINAL: Self = Self("Terminal output");
    pub const XML: Self = Self("XML");
    pub const JSON: Self = Self("JSON");
    pub const MARKDOWN: Self = Self("Markdown");
    pub const RPG: Self = Self("RPG");
    pub const CL: Self = Self("CL");
    /// The tables, views, screens and printed pages of RPG and CL programs.
    pub const DDS: Self = Self("DDS");

    pub fn detect(path: &str, head: &str) -> Self {
        if let Some((language, _)) = Self::by_name(path, head) {
            return language;
        }
        let first = head.lines().next().unwrap_or_default();
        let syntax = (first.starts_with("#!") || first.starts_with("<?"))
            .then(|| SYNTAX.find_syntax_by_first_line(first))
            .flatten();
        match syntax {
            Some(syntax) => Self::from_syntax(syntax),
            None if crate::json::input::begins(head) => Self::JSON,
            None => Self::PLAIN,
        }
    }

    /// Whether a file only has its language as another version of one. No tool
    /// for the language takes it for a part of the project.
    pub fn set_aside(path: &str) -> bool {
        Self::by_name(path, "").is_some_and(|(_, set_aside)| set_aside)
    }

    fn by_name(path: &str, head: &str) -> Option<(Self, bool)> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let other = versions(name).skip(1).find_map(Self::named);
        // A page of a manual ends with the number of its section, like the
        // earlier parts of a log.
        let numbered = name.ends_with(|c: char| c.is_ascii_digit());
        let manual = head.starts_with(['.', '\'']);
        match (Self::named(name), other) {
            (_, other) if numbered && !manual && !(other.is_none() && head.is_empty()) => {
                other.map(|other| (other, true))
            }
            (Some(language), _) => Some((language, false)),
            (None, other) => other.map(|other| (other, true)),
        }
    }

    fn named(name: &str) -> Option<Self> {
        let ext = name.rsplit('.').next().unwrap_or(name);
        if name == ".envrc" {
            return Some(Self("Shell Script"));
        }
        // Lock files have several unrelated formats.
        if matches!(name, "composer.lock" | "flake.lock" | "deno.lock") {
            return Some(Self::JSON);
        }
        let lower = name.to_ascii_lowercase();
        match lower.rsplit('.').next().unwrap_or(&lower) {
            "h" => return Some(Self("C++")),
            "c" if ext == "C" => return Some(Self("C++")),
            "c" => return Some(Self("C")),
            "mjs" | "cjs" => return Some(Self("JavaScript")),
            "jsx" => return Some(Self("JSX")),
            "tsx" => return Some(Self("TSX")),
            ext if JSON_EXTENSIONS.contains(&ext) => return Some(Self::JSON),
            "svg" => return Some(Self::XML),
            ext if RPG_EXTENSIONS.contains(&ext) => return Some(Self::RPG),
            ext if CL_EXTENSIONS.contains(&ext) => return Some(Self::CL),
            // The grammar for COBOL claims some of these.
            ext if DDS_EXTENSIONS.contains(&ext) => return Some(Self::DDS),
            _ => {}
        }
        let ends = lower.match_indices('.').map(|(i, _)| &lower[i + 1..]);
        let by_name = std::iter::once(&*lower)
            .chain(ends)
            .find_map(|end| NAMES.get(end).copied());
        match by_name {
            Some(syntax) => Some(Self::from_syntax(syntax)),
            None => name.starts_with(".env.").then_some(Self("DotENV")),
        }
    }

    pub fn code(self) -> bool {
        !self.0.starts_with("Git ")
            && !matches!(
                self.0,
                "Plain Text"
                    | "Terminal output"
                    | "Markdown"
                    | "reStructuredText"
                    | "JSON"
                    | "YAML"
                    | "TOML"
                    | "XML"
                    | "INI"
                    | "DotENV"
                    | "Separated Values"
                    | "Tab Separated Values"
                    | "log"
                    | "Diff"
                    | "Gosum"
                    | "Gomod"
                    | "Requirements.txt"
                    | "Java Properties"
                    | "nginx"
                    | "AsciiDoc (Asciidoctor)"
                    | "orgmode"
            )
    }

    /// What a program prints rather than what someone writes, so it can hold
    /// codes for a terminal.
    pub fn output(self) -> bool {
        matches!(self.0, "Plain Text" | "log" | "Diff")
    }

    /// The language named after the opening fence of a code block.
    pub fn fence(tag: &str) -> Option<Self> {
        let name = tag.trim_start().split([',', ' ', '\t', '{']).next()?;
        if name.is_empty() {
            return None;
        }
        if matches!(name, "shell" | "console" | "zsh") {
            return Some(Self("Shell Script"));
        }
        let named = Self::all().iter().find(|l| l.0.eq_ignore_ascii_case(name));
        Some(named.map_or_else(|| Self::detect(name, ""), |l| *l))
    }

    fn from_syntax(s: &'static SyntaxReference) -> Self {
        Self(match s.name.as_str() {
            "TypeScriptReact" => "TSX",
            "Bourne Again Shell (bash)" => "Shell Script",
            // It claims .js. Servers and code fences know the plain name.
            "JavaScript (Babel)" => "JavaScript",
            name => name,
        })
    }

    pub fn name_char(self, c: char) -> bool {
        c.is_alphanumeric()
            || c == '_'
            || match self.0 {
                "Nix" => matches!(c, '-' | '\''),
                "RPG" | "CL" | "DDS" => matches!(c, '#' | '@' | '$' | '£' | '§'),
                _ => c == '$',
            }
    }

    /// Whether names that differ only in case are different names.
    pub fn case_sensitive(self) -> bool {
        !self.ibm_i()
    }

    /// These use each other's names.
    pub fn ibm_i(self) -> bool {
        matches!(self, Self::RPG | Self::CL | Self::DDS)
    }

    pub fn identifier(self, line: &str, index: usize) -> Option<(usize, String)> {
        let mut offset = 0;
        let (byte, c) = line.char_indices().find(|(_, c)| {
            offset += if *c == '\t' { 4 } else { 1 };
            offset > index
        })?;
        if !self.name_char(c) {
            return None;
        }
        let name = self.name_at(line, byte);
        Some((
            line[..name.start].encode_utf16().count(),
            line[name].to_owned(),
        ))
    }

    pub fn grammars(self) -> &'static SyntaxSet {
        if self.ibm_i() { &IBM_I } else { &SYNTAX }
    }

    /// Names outside of this are others, even without a space between them.
    pub fn cell(self, line: &str, byte: usize) -> Range<usize> {
        match self.ibm_i() {
            true => crate::ibm_i::cell(self, line, byte),
            false => 0..line.len(),
        }
    }

    /// The name around a byte or right before it. Empty if there is none.
    pub fn name_at(self, line: &str, byte: usize) -> Range<usize> {
        let valid = |c| self.name_char(c);
        let start = line[..byte].trim_end_matches(valid).len();
        let end = line[byte..].find(|c| !valid(c));
        let cell = self.cell(line, byte);
        start.max(cell.start)..end.map_or(line.len(), |i| byte + i).min(cell.end)
    }

    pub fn syntax(self) -> &'static SyntaxReference {
        self.grammars()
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
            list.extend([Language::RPG, Language::CL, Language::DDS, Language("JSX")]);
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
            "RPG" => RPG_EXTENSIONS,
            "CL" => CL_EXTENSIONS,
            "DDS" => DDS_EXTENSIONS,
            _ => &[],
        };
        // Don't read the grammars only to list languages.
        let bundled: &[String] = match self.ibm_i() {
            true => &[],
            false => &self.syntax().file_extensions,
        };
        bundled
            .iter()
            .map(String::as_str)
            .filter(move |&ext| self.0 != "JSX" && ext != ".envrc")
            .chain(extra.iter().copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn token_colors(language: &'static str, text: &str) -> impl Fn(&str) -> Vec<Color32> {
        let mut h = Highlighter::new(Language(language));
        let mut tokens = Vec::new();
        for line in text.split_inclusive('\n') {
            h.line(line, |part, color| tokens.push((part.to_owned(), color)));
        }
        move |word| {
            tokens
                .iter()
                .filter(|(s, _)| s == word)
                .map(|(_, c)| *c)
                .collect()
        }
    }

    #[test]
    fn typescript_type_imports_are_keywords_but_fields_and_aliases_are_not() {
        for lang in ["TypeScript", "TSX"] {
            let colors = token_colors(
                lang,
                "import { rate, type Currency } from 'prices';\nexport {\n type Currency, type as alias\n};\nconst t = item.type;\n",
            );
            assert_eq!(
                colors("type"),
                [theme::KEYWORD, theme::KEYWORD, theme::CODE, theme::MEMBER]
            );
            assert_eq!(colors("Currency"), [theme::TYPE; 2]);
            let colors = token_colors(lang, "const p = new api.Price(total(order));");
            assert_eq!(colors("Price"), [theme::TYPE]);
            assert_eq!(colors("total"), [theme::FUNCTION]);
        }
    }

    #[test]
    fn rust_fields_and_types_keep_their_colors_in_signatures_and_reads() {
        let colors = token_colors(
            "Rust",
            "pub struct Search { hits: Vec<Hit>, count: usize }\nlet x = self.hits.len(); // Hit\n",
        );
        assert_eq!(colors("hits"), [theme::MEMBER; 2]);
        for ty in ["Search", "Vec", "Hit", "usize"] {
            assert_eq!(colors(ty), [theme::TYPE], "{ty}");
        }
        assert_eq!(colors("len"), [theme::FUNCTION]);
    }

    #[test]
    fn rpg_is_read_by_its_columns_until_a_line_says_it_is_free() {
        let columns = "\
0001 C                   EVAL      TOTAL = 'It''s' + *BLANKS                    note
     C                   Z-ADD     DATE          TOTAL
     C           TOTAL     DOWEQ'0'
     C           'TEN LONG'DSPLY
********** COPIED
     D LONG            C                   CONST('one +
     D                                     *two')
     D WHEN            S               D   INZ(*SYS)
      * WHEN
       WHEN = %date('http://x');
#0002    if TOTAL = 1;
";
        let colors = token_colors("RPG", columns);
        for word in ["C", "D", "EVAL", "Z-ADD", "DOWEQ", "DSPLY"] {
            assert!(colors(word).contains(&theme::KEYWORD), "{word}");
        }
        assert_eq!(colors("0001 "), [theme::COMMENT]);
        assert_eq!(colors("#0002"), [theme::COMMENT]);
        assert_eq!(colors("if"), [theme::KEYWORD]);
        assert_eq!(colors("note"), [theme::COMMENT]);
        assert_eq!(colors("''"), [theme::KEYWORD]);
        assert_eq!(colors("*BLANKS"), [theme::CONSTANT]);
        assert_eq!(colors("INZ"), [theme::MODIFIER]);
        assert_eq!(colors("%date"), [theme::FUNCTION]);
        assert_eq!(colors("http://x'"), [theme::STRING]);

        let free = "\
**FREE
     c = order.total(3);
dcl-s in char(5) inz('a');
for in = 1 to 5;
  exec sql select total into :total
    from orders;
  ship(in);
";
        let colors = token_colors("RPG", free);
        assert_eq!(colors("dcl-s"), [theme::KEYWORD]);
        assert_eq!(colors("char"), [theme::TYPE]);
        assert_eq!(colors("to"), [theme::KEYWORD]);
        assert_eq!(colors("select"), [theme::KEYWORD]);
        assert_eq!(colors(":total"), [theme::PARAMETER]);
        assert_eq!(colors("ship"), [theme::FUNCTION]);
        assert!(
            [colors("c"), colors("in")]
                .concat()
                .iter()
                .all(|c| *c == theme::CODE)
        );
    }

    #[test]
    fn a_cl_command_ends_with_its_line() {
        let colors = token_colors(
            "CL",
            "PGM /* DCL\n DCL */ PARM(&A)\n  MONMSG CPF0000 EXEC(DSPJOB +\n    JOB(&A))\n  CHGVAR &A ('x' *BCAT ' ')\nENDPGM\n",
        );
        for word in ["PGM", "MONMSG", "ENDPGM"] {
            assert_eq!(colors(word), [theme::KEYWORD], "{word}");
        }
        for word in ["DSPJOB", "CHGVAR"] {
            assert_eq!(colors(word), [theme::FUNCTION], "{word}");
        }
        for word in ["EXEC", "JOB"] {
            assert_eq!(colors(word), [theme::PARAMETER], "{word}");
        }
        assert_eq!(colors("&A"), [theme::MEMBER; 3]);
        assert_eq!(colors("*BCAT"), [theme::MODIFIER]);
    }

    #[test]
    fn dds_goes_by_its_columns_and_continues_after_a_sign() {
        let colors = token_colors(
            "DDS",
            "00010A          R CUSTOMER                  TEXT('One +\n     A                                      two')\n     A* R CITY\n     A N40        RATE           5S 2B  3  2EDTCDE(J)\n",
        );
        assert_eq!(colors("00010"), [theme::COMMENT]);
        assert_eq!(colors(" CUSTOMER"), [theme::TYPE]);
        assert!(colors("two").iter().all(|c| *c == theme::STRING));
        assert_eq!(colors("S"), [theme::TYPE]);
        for word in ["TEXT", "EDTCDE"] {
            assert_eq!(colors(word), [theme::FUNCTION], "{word}");
        }
    }

    #[test]
    fn patches_tell_added_from_removed_lines() {
        let patch = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n";
        for (language, text) in [
            ("Diff", patch.to_owned()),
            (
                "Markdown",
                format!(
                    "  ```diff\n  {}\n  ```\n",
                    patch.trim().replace('\n', "\n  ")
                ),
            ),
        ] {
            let colors = token_colors(language, &text);
            assert_eq!(colors("---"), [theme::MEMBER], "{language}");
            assert_eq!(colors("@@"), [theme::FUNCTION; 2], "{language}");
            assert_eq!(colors("-"), [theme::MINUS], "{language}");
            assert_eq!(colors("+"), [theme::PLUS], "{language}");
        }
    }

    #[test]
    fn another_version_of_a_file_is_read_like_the_file() {
        for (path, expected) in [
            ("a/config.json.bak", "JSON"),
            ("config.json.bak2", "JSON"),
            ("config.json.2026-12-31", "JSON"),
            ("Cargo.toml.orig", "TOML"),
            ("main.rs~", "Rust"),
            ("main.rs.old.1", "Rust"),
            ("Dockerfile.example", "Dockerfile"),
            (".env.example", "DotENV"),
            ("page.html.in", "HTML"),
            // These say nothing without what was added.
            ("notes.old", "Plain Text"),
            (".bak", "Plain Text"),
            ("tercet-0.5", "Plain Text"),
        ] {
            assert_eq!(Language::detect(path, "x").0, expected, "{path}");
        }
        let page = Language::detect("resolv.conf.5", ".TH resolv.conf 5");
        assert_eq!(page.0, "Groff/troff");
        assert!(Language::set_aside("a/main.rs.bak") && !Language::set_aside("a.bak/main.rs"));
        assert_eq!(crate::document::extension("a.b/x.CSV.bak"), "csv");
        assert_eq!(crate::document::extension("git.1"), "1");
    }

    #[test]
    fn native_languages_and_special_names() {
        for (path, expected) in [
            ("src/lib.rs", "Rust"),
            ("web/main.d.ts", "TypeScript"),
            ("app.mts", "TypeScript"),
            ("app.tsx", "TSX"),
            ("app.jsx", "JSX"),
            ("lib.js", "JavaScript"),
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
            ("QRPGLESRC/ORDERS.SQLRPGLE", "RPG"),
            ("start.clle", "CL"),
            ("screen.dds", "DDS"),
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
        for (head, json) in [
            ("  {}", true),
            ("{ // Comment\n  \"tabWidth\": 4,\n}", true),
            ("{\"a\": 1}\n{\"a\": 2}\n{\"a", true),
            ("[[1, 2.", true),
            ("tabWidth: 4", false),
            ("[section]\nkey = 1", false),
            ("[12:30:01] started", false),
            ("[1] A footnote", false),
            ("{{ template }}", false),
            ("12", false),
        ] {
            let found = Language::detect(".prettierrc", head);
            assert_eq!(found == Language::JSON, json, "{head}");
        }
        assert_eq!(Language("TSX").syntax().name, "TypeScriptReact");
        assert_eq!(
            Language("Nix").identifier("  tax-rate' = 9", 5),
            Some((2, "tax-rate'".into()))
        );
        assert_eq!(Language("Rust").identifier("a-b", 1), None);
        // Neither the letter of the line nor an operation is part of a name.
        for (line, at) in [
            ("     PNAME             B", 8),
            ("     C                     MOVELNAME      SAVED", 33),
            ("     C                     MOVELNAME      SAVED", 32),
            ("     C                     MOVELNAME      SAVED  20", 33),
        ] {
            let (_, name) = Language::RPG.identifier(line, at).unwrap();
            assert_eq!(name, "NAME");
        }
        for lang in Language::all() {
            assert!(
                *lang == Language::PLAIN || lang.syntax().name != "Plain Text",
                "{lang:?}"
            );
        }
    }
}
