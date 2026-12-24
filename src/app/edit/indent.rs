//! Tab follows the indentation a file already has. There is no setting.
use crate::{language::Language, selection::columns};
use std::ops::Range;

fn blanks(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

// One level at this place in the file.
fn unit(text: &str, at: usize, language: Language) -> String {
    // A single space aligns a block comment and says nothing.
    let mut near = text[..at].lines().rev().chain(text[at..].lines());
    let tabs = match near.find(|l| l.starts_with(['\t', ' ']) && !l.starts_with(" *")) {
        Some(line) => line.starts_with('\t'),
        None => matches!(language.0, "Go" | "Makefile"),
    };
    if tabs {
        return "\t".into();
    }
    // The most common small step from a line to a deeper one. Continuation
    // lines and aligned text step by other amounts, but not as often.
    let mut steps = [0; 5];
    let mut previous = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let depth = blanks(line);
        if let Some(n) = steps.get_mut(depth.saturating_sub(previous)) {
            *n += 1;
        }
        previous = depth;
    }
    let used = (2..=4).rev().filter(|&i| steps[i] > 0);
    " ".repeat(used.max_by_key(|&i| steps[i]).unwrap_or(4))
}

// From the caret to the next level.
pub(super) fn tab(text: &str, at: usize, language: Language) -> String {
    let unit = unit(text, at, language);
    if unit == "\t" {
        return unit;
    }
    let column = columns(text[..at].rsplit('\n').next().unwrap());
    unit[column % unit.len()..].into()
}

// Move all lines touched by a selection by one level. Returns the range to
// replace, its new text and where the same selection is afterwards.
pub(super) fn shift(
    text: &str,
    selected: Range<usize>,
    back: bool,
    language: Language,
) -> (Range<usize>, String, Range<usize>) {
    let unit = unit(text, selected.start, language);
    let start = text[..selected.start].rfind('\n').map_or(0, |i| i + 1);
    // A selection ending at the start of a line leaves that line alone.
    let last = &text[start..selected.end];
    let last = start + last.strip_suffix('\n').unwrap_or(last).len();
    let end = last + text[last..].find('\n').unwrap_or(text.len() - last);
    let mut out = String::new();
    let mut after = selected.clone();
    let mut at = start;
    for line in text[start..end].split_inclusive('\n') {
        let (mut add, mut cut) = ("", 0);
        if back {
            let spaces = line.bytes().take_while(|b| *b == b' ').count();
            cut = if line.starts_with('\t') {
                1
            } else {
                spaces.min(unit.len())
            };
        } else if !line.trim().is_empty() {
            add = &unit;
        }
        out.push_str(add);
        out.push_str(&line[cut..]);
        for (new, old) in [
            (&mut after.start, selected.start),
            (&mut after.end, selected.end),
        ] {
            if old > at {
                *new = *new + add.len() - cut.min(old - at);
            }
        }
        at += line.len();
    }
    (start..end, out, after)
}

#[test]
fn tab_uses_the_indentation_around_it() {
    let rust = Language("Rust");
    let two = "a {\n  b(\n      c)\n  d {\n    e\n  }\n}\n";
    assert_eq!(tab(two, two.len(), rust), "  ");
    // One line two levels deep is no reason to indent by four.
    assert_eq!(tab("a {\n  b {\n\n      c\n", 0, rust), "  ");
    // A doc comment steps by one, tables align anywhere.
    let four = "/**\n * x\n */\nfn a() {\n    b {\n        c\n    }\n}\n";
    assert_eq!(tab(four, four.len(), rust), "    ");
    assert_eq!(tab(&format!("{four}  "), four.len() + 2, rust), "  ");
    assert_eq!(tab("/**\n * x\n */\nf {\n\ta\n}\n", 11, rust), "\t");
    assert_eq!(tab("all:\n", 5, Language("Makefile")), "\t");
    assert_eq!(tab("", 0, rust), "    ");
}

#[test]
fn shifting_lines_keeps_the_same_text_selected() {
    let rust = Language("Rust");
    let text = "f {\r\n    one\r\n\r\n    two\r\n}\r\n";
    let selected = text.find("ne").unwrap()..text.find('}').unwrap();
    let (range, new, after) = shift(text, selected.clone(), false, rust);
    let mut moved = text.to_owned();
    moved.replace_range(range, &new);
    assert_eq!(moved, "f {\r\n        one\r\n\r\n        two\r\n}\r\n");
    assert!(moved[after.clone()].starts_with("ne") && moved[after.end..].starts_with('}'));
    let (range, new, back) = shift(&moved, after, true, rust);
    moved.replace_range(range, &new);
    assert_eq!((moved.as_str(), back), (text, selected));
    // A caret inside the removed blanks stays on its line.
    assert_eq!(shift("a\n  b", 3..3, true, rust).2, 2..2);
}
