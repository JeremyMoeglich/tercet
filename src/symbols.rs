//! The declarations of the open file and which of them a line is in. Where a
//! grammar reads the language, they come from the text of the version on
//! screen, so they are the same in every revision and need no server.
use crate::{
    document::Text,
    language::Language,
    pages::Book,
    usage::{Source, function, reads},
    work::{Work, answer},
};
use anyhow::Result;
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    sync::{Arc, Weak},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    pub detail: String,
    pub line: usize,
    pub column: usize,
    /// What the lines from here to `end` are in, such as `Cart::add`. Empty
    /// for a field, or if only the place of the name is known.
    pub within: String,
    pub end: usize,
}

impl Symbol {
    pub fn new(name: &str, detail: impl Into<String>, line: usize, column: usize) -> Self {
        Self {
            name: short(name),
            detail: detail.into(),
            line,
            column,
            within: String::new(),
            end: line,
        }
    }
}

/// The symbol that starts on a line, or else the innermost one around it. One
/// that ends where it starts is nothing to be in.
pub fn around(symbols: &[Symbol], line: usize) -> Option<usize> {
    let first = symbols.partition_point(|s| s.line < line);
    let next = symbols.partition_point(|s| s.line <= line);
    let holds = |s: &Symbol| !s.within.is_empty() && s.end > s.line && s.end >= line;
    let here = symbols[first..next].iter().position(holds);
    here.map(|i| first + i)
        .or_else(|| symbols[..first].iter().rposition(holds))
}

/// One version of a file, if it isn't too large to look for symbols.
pub fn contents(text: &Text, side: usize, cancel: &impl Fn() -> bool) -> Result<String> {
    let Some(book) = &text.book else {
        return Ok(text.contents(side));
    };
    let mut data = Bounded(vec![]);
    book.write_side(side, &mut data, cancel)?;
    Ok(String::from_utf8(data.0)?)
}

struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.0.len() + data.len() > 8 << 20 {
            let reason = "Symbols are limited to 8 MiB · Use Find in file";
            return Err(io::Error::other(reason));
        }
        self.0.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn read(source: &Source) -> Vec<Symbol> {
    struct Outer<'a> {
        end: usize,
        // The type here, or else this is a function.
        owner: Option<&'a str>,
    }
    let mut out: Vec<Symbol> = vec![];
    let mut outer: Vec<Outer> = vec![];
    let mut cursor = source.root().walk();
    loop {
        let node = cursor.node();
        while outer.last().is_some_and(|o| o.end <= node.start_byte()) {
            outer.pop();
        }
        let declared = source.declared(node);
        let mut owns = None;
        if let Some(d) = declared.filter(|_| !source.minified(node.start_position().row)) {
            owns = d.owns().then_some(d.name);
            let owner = outer.last().map(|o| o.owner);
            if !d.value() || owner != Some(None) {
                let owner = owner.flatten();
                let (line, column) = source.position(d.node);
                let name = match d.word {
                    // The header of the block, which says what it is for.
                    "impl" => source.text(node).lines().next().unwrap_or_default(),
                    _ => d.name,
                };
                let detail = match owner {
                    Some(owner) => format!("{}  ·  {owner}", d.word),
                    None => d.word.to_owned(),
                };
                out.push(Symbol {
                    within: short(&source.qualified(owner, d.name)),
                    end: node.end_position().row,
                    ..Symbol::new(name.trim_end_matches(['{', ' ']), detail, line, column)
                });
            }
            for member in source.members_of(node) {
                let detail = format!("{}  ·  {}", member.kind.word(), d.name);
                out.push(Symbol::new(
                    &member.name,
                    detail,
                    member.line,
                    member.column,
                ));
            }
        }
        if owns.is_some() || function(node) {
            outer.push(Outer {
                end: node.end_byte(),
                owner: owns,
            });
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                // A field that holds a function is both.
                out.sort_by_key(|s| (s.line, s.column, s.within.is_empty()));
                out.dedup_by_key(|s| (s.line, s.column));
                return out;
            }
        }
    }
}

/// A list has no room for more of a name.
pub fn short(name: &str) -> String {
    let end = name.char_indices().nth(256).map(|(i, _)| i);
    end.map_or(name.into(), |end| format!("{}…", &name[..end]))
}

type Found = Result<Arc<[Symbol]>, String>;

/// The symbols of both versions of the open text. While a change is read,
/// those from before it still tell where the reader is.
#[derive(Default)]
pub struct Symbols([Version; 2]);

#[derive(Default)]
struct Version {
    of: Option<(Language, Weak<Text>, Weak<Book>)>,
    found: Work<Found>,
    before: Arc<[Symbol]>,
}

impl Symbols {
    /// Whether the syntax of what is on screen tells its declarations.
    pub fn available(text: &Text, language: Language) -> bool {
        !text.is_hex() && reads(language)
    }

    /// None until this version was read.
    pub fn read(
        &mut self,
        ctx: &Context,
        text: &Arc<Text>,
        language: Language,
        side: usize,
    ) -> Option<&Found> {
        let version = &mut self.0[side];
        let of = |(known, t, book): &(Language, Weak<Text>, Weak<Book>)| {
            *known == language
                && match &text.book {
                    // Every page belongs to the same text.
                    Some(b) => std::ptr::eq(book.as_ptr(), Arc::as_ptr(b)),
                    None => std::ptr::eq(t.as_ptr(), Arc::as_ptr(text)),
                }
        };
        if !version.of.as_ref().is_some_and(of) {
            if let Some(Ok(found)) = version.found.get() {
                version.before = found.clone();
            }
            let book = text.book.as_ref().map(Arc::downgrade).unwrap_or_default();
            version.of = Some((language, Arc::downgrade(text), book));
            let text = text.clone();
            version.found = Work::thread(ctx, move |cancel| {
                answer(|| {
                    let data = contents(&text, side, &cancel)?;
                    let source = Source::parse_until(language, &data, cancel);
                    Ok(source.map(|s| read(&s)).unwrap_or_default().into())
                })
            });
        }
        version.found.get()
    }

    /// The function or type around a line, as far as it was read.
    pub fn around(&self, language: Language, side: usize, line: usize) -> Option<&Symbol> {
        let version = &self.0[side];
        version.of.as_ref().filter(|of| of.0 == language)?;
        let symbols = match version.found.get() {
            Some(found) => found.as_ref().ok()?,
            None => &version.before,
        };
        around(symbols, line).map(|i| &symbols[i])
    }
}

#[test]
fn symbols_are_declarations_and_know_their_lines() {
    let list = |language, text: &str| -> String {
        let source = Source::parse(Language(language), text).unwrap();
        let show = |s: &Symbol| {
            let within = match s.within.as_str() {
                "" => String::new(),
                within => format!(" {within} -{}", s.end),
            };
            format!("{} {}:{}{within}", s.name, s.line, s.column)
        };
        read(&source)
            .iter()
            .map(show)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let text = "export type T = { a: { deep: 1 } };
/*🦀*/ export function outer(p: { q: 1 }) {
  const local = { key: 1 };
  const inner = () => {
    let x;
  };
}
class K<A> {
  size = 1;
  go(): void { const near = () => {}; }
  run = () => {};
}
test('it. works', () => {
  const made = 1;
});
const TABLE = [
  () => { const local = 1; },
];";
    assert_eq!(
        list("TypeScript", text),
        "T 0:12 T -0, a 0:18, outer 1:23 outer -6, inner 3:8 inner -5, \
         K 7:6 K -11, size 8:2 K.size -8, go 9:2 K.go -9, near 9:21 near -9, run 10:2 K.run -10, \
         'it. works' 12:5 'it. works' -14, TABLE 15:6 TABLE -17"
    );
    let text = "impl<T> Go for S<T> {
    const N: u8 = 1;
    fn go(&self) { const LOCAL: u8 = 1; }

}
enum E { A { x: u8 }, B }
mod tests {
    fn check() {}
}";
    assert_eq!(
        list("Rust", text),
        "impl<T> Go for S<T> 0:15 S -4, N 1:10 S::N -1, go 2:7 S::go -2, \
         E 5:5 E -5, A 5:9, A.x 5:13, B 5:22, tests 6:4 tests -8, check 7:7 check -7"
    );
    let source = Source::parse(Language("Rust"), text).unwrap();
    let symbols = read(&source);
    let within = |line| around(&symbols, line).map(|i| symbols[i].within.as_str());
    assert_eq!(within(0), Some("S"));
    assert_eq!(within(2), Some("S"));
    assert_eq!(within(3), Some("S"));
    assert_eq!(within(8), Some("tests"));
    assert_eq!(within(9), None);
    // What nobody can read has no names either.
    let text = format!("function a() {{}};{}\nfunction b() {{}}", " ".repeat(5000));
    assert_eq!(list("JavaScript", &text), "b 1:9 b -1");
}
