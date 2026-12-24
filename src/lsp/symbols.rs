//! A short-lived outline of one side of the open file.
use super::{Language, Session};
use crate::{document::Text, files::Files, language::SYNTAX};
use anyhow::{Context, Result, ensure};
use nucleo_matcher::{Config, pattern::CaseMatching};
use serde_json::{Value, json};
use std::path::PathBuf;
use two_face::re_exports::syntect::{
    easy::ScopeRangeIterator,
    parsing::{ParseState, Scope, ScopeStack},
};

const LIMIT: usize = 10_000;

pub struct Symbol {
    pub name: String,
    pub detail: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Default)]
pub struct Outline {
    items: Vec<Symbol>,
    matches: Vec<usize>,
    pub local: bool,
}

impl Outline {
    pub fn new(items: Vec<Symbol>, query: &str) -> Self {
        let mut outline = Self {
            items,
            ..Self::default()
        };
        outline.filter(query);
        outline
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
        if let Some((files, path)) = source
            && self.agree(&files, &path, language, base, &cancel).is_ok()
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
            ensure!(!cancel(), "Cancelled");
            let side = usize::from(!base);
            if let Some(book) = &text.book {
                let size = book
                    .output_size(side)
                    .context("Wait for file indexing to finish")?;
                ensure!(
                    size <= 16 << 20,
                    "Outline limited to 16 MiB · Use Find in file"
                );
                let mut data = Vec::with_capacity(size as usize);
                book.write_side(side, &mut data, &cancel)?;
                items = declarations(language, std::str::from_utf8(&data)?.lines(), cancel)?;
            } else {
                items = declarations(
                    language,
                    text.lines[side].iter().map(|l| l.raw.as_str()),
                    cancel,
                )?;
            }
        }
        Ok(Outline {
            items,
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
                    detail.extend(first.chars().take(120));
                }
            }
            out.push(Symbol {
                name: name.chars().take(256).collect(),
                detail,
                line: p["line"].as_u64().unwrap() as usize,
                column: p["character"].as_u64().unwrap_or(0) as usize,
            });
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
    let mut items = vec![];
    let mut line = String::new();
    for (n, raw) in lines.enumerate() {
        ensure!(!cancel(), "Cancelled");
        if raw.len() > 4096 {
            continue;
        }
        line.clear();
        line.push_str(raw);
        line.push('\n');
        let ops = parse.parse_line(&line, &SYNTAX)?;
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
            if matches!(kind, "tag" | "attribute" | "label") {
                continue;
            }
            let name = match kind {
                "section" | "table" => line[r.start..].trim_end_matches(['\n', ']', ' ']),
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
                _ => line[r.clone()].trim(),
            };
            if name.is_empty()
                || (matches!(kind, "section" | "table")
                    && items.last().is_some_and(|s: &Symbol| s.line == n))
            {
                continue;
            }
            items.push(Symbol {
                name: name.chars().take(256).collect(),
                detail: kind.into(),
                line: n,
                column: line[..r.start].encode_utf16().count(),
            });
            if items.len() == LIMIT {
                return Ok(items);
            }
        }
    }
    Ok(items)
}

#[test]
fn snapshot_symbols_skip_calls_and_use_utf16_positions() -> Result<()> {
    let ts =
        "// function decoy() {}\nclass Test {\n  /*🦀*/ run() { hello(); }\n}\nfunction hello() {}";
    let items = declarations(Language("TypeScript"), ts.lines(), || false)?;
    let names: Vec<_> = items.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Test", "run", "hello"]);
    assert_eq!((items[1].line, items[1].column), (2, 9));
    Ok(())
}
