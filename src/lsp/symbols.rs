//! A short-lived outline of one side of the open file.
use super::{Language, Question, Session};
use crate::{
    document::Text,
    files::{self, Files},
    host, ibm_i,
    symbols::{self, Symbol},
};
use anyhow::{Result, ensure};
use nucleo_matcher::{Config, pattern::CaseMatching};
use serde_json::{Value, json};
use std::{borrow::Cow, path::PathBuf, sync::Arc};
use syntect::{
    easy::ScopeRangeIterator,
    parsing::{ParseState, Scope, ScopeStack},
};

const LIMIT: usize = 10_000;

#[derive(Default)]
pub struct Outline {
    items: Arc<[Symbol]>,
    matches: Vec<usize>,
    pub local: bool,
}

impl Outline {
    pub fn new(items: Arc<[Symbol]>) -> Self {
        Self {
            items,
            ..Self::default()
        }
    }

    pub fn symbols(&self) -> Vec<Symbol> {
        self.items.to_vec()
    }

    pub fn len(&self) -> usize {
        self.matches.len()
    }

    pub fn get(&self, n: usize) -> &Symbol {
        &self.items[self.matches[n]]
    }

    /// The place of a match among all symbols.
    pub fn index(&self, n: usize) -> usize {
        self.matches[n]
    }

    pub fn filter(&mut self, query: &str) {
        if query.is_empty() {
            self.matches = (0..self.items.len()).collect();
            return;
        }
        let mut score = crate::search::fuzzy(query, CaseMatching::Smart, Config::DEFAULT);
        let mut scores = vec![];
        for (i, sym) in self.items.iter().enumerate() {
            let matched = score(&sym.name)
                .map(|s| (true, s))
                .or_else(|| score(&sym.detail).map(|s| (false, s)));
            if let Some(rank) = matched {
                scores.push((std::cmp::Reverse(rank), i));
            }
        }
        scores.sort_unstable();
        self.matches = scores.into_iter().map(|(_, i)| i).collect();
    }

    /// The symbol around this position, or else the last one before it or the
    /// first of all. A line that declares something belongs to it from its start.
    pub fn at(&self, line: usize, column: usize) -> usize {
        let next = (self.items).partition_point(|s| (s.line, s.column) <= (line, column));
        let starts = |i: usize| self.items.get(i).is_some_and(|s| s.line == line);
        match next.checked_sub(1) {
            Some(last) if starts(last) => last,
            _ if starts(next) => next,
            Some(last) => symbols::around(&self.items, line).unwrap_or(last),
            _ => 0,
        }
    }

    // The same symbol in another version of the file.
    pub fn locate(&self, sym: &Symbol) -> Option<usize> {
        (0..self.len())
            .filter(|&i| self.get(i).name == sym.name)
            .min_by_key(|&i| self.get(i).line.abs_diff(sym.line))
    }

    pub fn limited(&self) -> bool {
        self.len() == LIMIT
    }
}

impl Session {
    pub fn outline(
        &mut self,
        source: Option<(Files, PathBuf)>,
        language: Language,
        text: &Text,
        base: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Outline> {
        let mut items = vec![];
        if let Some((files, path)) = &source
            && host::away(files.root())
        {
            let found = crate::ssh::outline(files, path, language, base, &cancel);
            items = found.ok().flatten().unwrap_or_default();
        } else if let Some((files, path)) = source
            && self
                .agree(&files, &path, language, base, Question::Here, &cancel)
                .is_ok()
            && let Ok(server) = self.document(files.root(), &path, language, false, &cancel)
        {
            let uri = server.file.as_ref().unwrap().uri.clone();
            let params = json!({"textDocument":{"uri": uri}});
            if let Ok(result) = server.call("textDocument/documentSymbol", params, &cancel) {
                collect(&result, &uri, "", &mut items);
                items.sort_by_key(|s| (s.line, s.column));
            }
        }
        let local = items.is_empty();
        if local {
            let text = symbols::contents(text, usize::from(!base), &cancel)?;
            items = declarations(language, text.lines(), cancel)?;
        }
        Ok(Outline {
            items: items.into(),
            local,
            ..Outline::default()
        })
    }
}

// DocumentSymbol has nested children and a range for the identifier itself.
// Older SymbolInformation lists carry a container and a file location instead.
fn collect(entries: &Value, uri: &str, parent: &str, out: &mut Vec<Symbol>) {
    const KINDS: [&str; 27] = [
        "symbol",
        "file",
        "module",
        "namespace",
        "package",
        "class",
        "method",
        "property",
        "field",
        "constructor",
        "enum",
        "interface",
        "function",
        "variable",
        "constant",
        "string",
        "number",
        "boolean",
        "array",
        "object",
        "key",
        "null",
        "enum member",
        "struct",
        "event",
        "operator",
        "type parameter",
    ];
    for item in entries.as_array().into_iter().flatten() {
        if out.len() >= LIMIT {
            return;
        }
        if item["location"]["uri"].as_str().is_some_and(|u| u != uri) {
            continue;
        }
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let start = [
            &item["selectionRange"],
            &item["location"]["range"],
            &item["range"],
        ]
        .into_iter()
        .map(|r| &r["start"])
        .find(|p| p["line"].is_u64());
        if let Some(p) = start {
            let kind = item["kind"]
                .as_u64()
                .and_then(|k| KINDS.get(k as usize))
                .unwrap_or(&"symbol");
            let mut detail = kind.to_string();
            for label in [
                item["containerName"].as_str().unwrap_or(parent),
                item["detail"].as_str().unwrap_or(""),
            ] {
                if let Some(first) = label.lines().next() {
                    detail.push_str("  ·  ");
                    detail.push_str(&crate::symbols::short(first));
                }
            }
            out.push(Symbol::new(
                name,
                detail,
                p["line"].as_u64().unwrap() as usize,
                p["character"].as_u64().unwrap_or(0) as usize,
            ));
        }
        collect(&item["children"], uri, name, out);
    }
}

// Reuse the bundled source grammar for snapshots. Never ask a language
// server about a different version of the file just because the path exists.
fn declarations<'a>(
    language: Language,
    lines: impl Iterator<Item = &'a str>,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Symbol>> {
    if language.0 == "Diff" {
        return Ok(patched(lines));
    }
    if language.ibm_i() {
        let lines: Vec<_> = lines.collect();
        let symbols = ibm_i::symbols(language, &lines).into_iter();
        let listed = symbols.filter(|s| s.kind.listed()).take(LIMIT);
        let place = |s: ibm_i::Symbol| {
            let (before, rest) = lines[s.line].split_at(s.name.start);
            let column = before.encode_utf16().count();
            Symbol::new(&rest[..s.name.len()], s.kind.word(), s.line, column)
        };
        return Ok(listed.map(place).collect());
    }
    let mut parse = ParseState::new(language.syntax());
    let mut stack = ScopeStack::new();
    let entity = Scope::new("entity.name")?;
    let section = Scope::new("entity.section")?;
    let call = Scope::new("meta.function-call")?;
    let key = match language.0 {
        "Nix" => Some(Scope::new("entity.other.attribute-name")?),
        "DotENV" => Some(Scope::new("variable.other.env")?),
        _ => None,
    };
    let mut items: Vec<Symbol> = vec![];
    let mut end = (0, 0);
    let mut line = String::new();
    'lines: for (n, raw) in lines.enumerate() {
        ensure!(!cancel(), "Cancelled");
        if raw.len() > 4096 {
            continue;
        }
        line.clear();
        line.push_str(raw);
        line.push('\n');
        let ops = parse.parse_line(&line, language.grammars())?;
        for (r, op) in ScopeRangeIterator::new(&ops, &line) {
            stack.apply(op)?;
            if r.is_empty() || stack.scopes.iter().any(|&s| call.is_prefix_of(s)) {
                continue;
            }
            let Some(scope) = stack.scopes.iter().rev().find(|&&s| {
                entity.is_prefix_of(s)
                    || section.is_prefix_of(s)
                    || key.is_some_and(|k| k.is_prefix_of(s))
            }) else {
                continue;
            };
            let scope = scope.build_string();
            let kind = if matches!(
                scope.as_str(),
                "entity.name.tag.yaml" | "variable.other.env"
            ) {
                "key"
            } else if scope.starts_with("entity.other.attribute-name.") {
                "binding"
            } else if scope.starts_with("entity.section.") {
                "section"
            } else {
                scope.split('.').nth(2).unwrap_or("symbol")
            };
            // Code quoted in a document isn't part of it.
            let quoted = language == Language::MARKDOWN && kind != "section";
            if matches!(kind, "tag" | "attribute" | "label")
                || quoted
                || !declares(&scope, &line[..r.start])
            {
                continue;
            }
            // The name of a TOML table can contain dots and strings.
            let stop = match kind {
                "table" => line[r.start..].find(']').map_or(r.end, |i| r.start + i),
                _ => r.end,
            };
            if end.0 == n && r.start < end.1 {
                continue;
            }
            let name = match kind {
                // Only declarations, never interpolations or individual
                // components of a dotted Nix attribute path.
                "key" if language.0 == "DotENV" && !line[r.end..].trim_start().starts_with('=') => {
                    continue;
                }
                "binding" if line[..r.start].ends_with('.') => continue,
                "binding" => line[r.start..]
                    .split(|c| c != '.' && !language.name_char(c))
                    .next()
                    .unwrap_or_default(),
                _ => &line[r.start..stop],
            };
            // Grammars also color the parts of a name, as in `# Use *this*`.
            let parts = std::mem::replace(&mut end, (n, stop)) == (n, r.start);
            if let Some(whole) = items.last_mut().filter(|s| parts && s.detail == kind) {
                whole.name.push_str(name);
                continue;
            }
            let column = line[..r.start].encode_utf16().count();
            items.push(Symbol::new(name, kind, n, column));
            if items.len() == LIMIT {
                break 'lines;
            }
        }
    }
    for item in &mut items {
        item.name = crate::symbols::short(item.name.trim());
    }
    items.retain(|s| !s.name.is_empty());
    Ok(items)
}

// Some grammars give every type or called function the scope of a declaration.
fn declares(scope: &str, before: &str) -> bool {
    let after = |words: &[&str]| {
        let word = before.split_whitespace().next_back();
        word.is_some_and(|w| words.contains(&w))
    };
    match scope {
        "entity.name.type.ts" | "entity.name.type.tsx" => false,
        "entity.name.type.module.ts" | "entity.name.type.module.tsx" => {
            after(&["namespace", "module"])
        }
        _ if scope.ends_with(".wgsl") => after(&["fn", "struct", "alias", "const", "override"]),
        _ => !scope.ends_with(".jsdoc"),
    }
}

// A patch consists of files. Only `diff --git` is there for renames and binary
// files, and only `+++` in the output of plain `diff -u`.
fn patched<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Symbol> {
    let mut items: Vec<Symbol> = vec![];
    let mut git = false;
    let mut before = "";
    for (n, line) in lines.enumerate() {
        let name = if let Some(names) = line.strip_prefix("diff --git ") {
            git = true;
            // Git quotes a name with unusual characters.
            if let Some((_, name)) = names.rsplit_once(" \"b/") {
                files::unquote(&format!("\"{name}"))
                    .and_then(|path| Some(files::display(&path)?.into_owned().into()))
            } else {
                let names = names.rsplit_once(" b/").or(names.rsplit_once(' '));
                names.map(|(_, name)| Cow::Borrowed(name))
            }
        } else if let Some(name) = line.strip_prefix("diff --cc ") {
            git = true;
            Some(name.into())
        } else if !git
            && let Some(old) = before.strip_prefix("--- ")
            && let Some(new) = line.strip_prefix("+++ ")
        {
            // A date can follow the name.
            let [old, new] = [old, new].map(|s| s.split('\t').next().unwrap_or(s));
            Some(match new {
                "/dev/null" => old.strip_prefix("a/").unwrap_or(old).into(),
                _ => new.strip_prefix("b/").unwrap_or(new).into(),
            })
        } else {
            None
        };
        before = line;
        items.extend(name.map(|name| Symbol::new(&name, "file", n, 0)));
    }
    items.truncate(LIMIT);
    items
}

#[test]
fn a_position_belongs_to_the_last_symbol_before_it() {
    let symbol = |(line, column)| Symbol::new("", "", line, column);
    let outline = Outline::new([(4, 7), (9, 5), (9, 12), (20, 3)].map(symbol).into());
    for (position, expected) in [
        ((0, 0), 0),
        ((4, 0), 0),
        ((8, 9), 0),
        // Going to a declaration leaves the caret at its start, before
        // whatever else the line declares.
        ((9, 0), 1),
        ((9, 5), 1),
        ((9, 14), 2),
        ((19, 0), 2),
        ((20, 0), 3),
        ((90, 0), 3),
    ] {
        assert_eq!(outline.at(position.0, position.1), expected, "{position:?}");
    }
}

#[test]
fn snapshot_symbols_are_declarations_with_whole_names() -> Result<()> {
    let names = |language, text: &str| -> Result<Vec<String>> {
        let items = declarations(Language(language), text.lines(), || false)?;
        let place = |s: Symbol| format!("{} {}:{}", s.name, s.line, s.column);
        Ok(items.into_iter().map(place).collect())
    };
    for (language, text, expected) in [
        (
            "Svelte",
            "<script lang=\"ts\">\nclass Test {\n  /*🦀*/ run(a: N.IR): Set<IR> { hello(); }\n}\nfunction hello() {}\n</script>",
            "Test 1:6, run 2:9, hello 4:9",
        ),
        (
            "WGSL",
            "struct Ray { o: vec3<f32> }\nfn hit(r: Ray) -> bool { return miss(r); }",
            "Ray 0:7, hit 1:3",
        ),
        (
            "YAML",
            "info: {title: Shop, version: 1}",
            "info 0:0, title 0:7, version 0:20",
        ),
        (
            "Markdown",
            "# Use *this* now\n```rust\nfn quoted() {}\n```",
            "Use *this* now 0:2",
        ),
        (
            "TOML",
            "[target.\"cfg(unix)\".dependencies] # x",
            "target.\"cfg(unix)\".dependencies 0:1",
        ),
        (
            "RPG",
            "      * D DECOY         DS\n     D ORDER           DS\n     PTOTAL_OF_ALL...\n     P                 B\n     C     TAXES         BEGSR\n     PTOTAL_OF_ALL...\n     P                 E\n       dcl-proc ship;\n  dcl-s x int(5);",
            "ORDER 1:7, TOTAL_OF_ALL 2:6, TAXES 4:11, ship 7:16",
        ),
        ("CL", "PGM PARM(&A)\n  SUBR SUBR(LOG)", "LOG 1:12"),
        (
            "Diff",
            "diff --git a/a b.rs b/a b.rs\n@@ -1 +1 @@ fn quoted() {\n--- lua\n+++ i\ndiff --git a/o \"b/\\303\\266\"\nrename from o",
            "a b.rs 0:0, ö 4:0",
        ),
        (
            "Diff",
            "--- old/x\t2026\n+++ new/x\t2026\n@@ -1 +1 @@\n--- a/y\n+++ /dev/null",
            "new/x 1:0, y 4:0",
        ),
    ] {
        assert_eq!(names(language, text)?.join(", "), expected, "{language}");
    }
    Ok(())
}
