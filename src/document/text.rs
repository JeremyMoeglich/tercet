//! Decoded lines, side-by-side and unified rows, and incremental edits.
//! Syntax spans follow the lifetime of the decoded text.
mod syntax;
use super::Mode;
use crate::{diff::Highlights, format::FileInfo, pages::Book};
use std::sync::{Arc, RwLock};
pub use syntax::Spans;
pub(crate) use syntax::Styles;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub a: Option<usize>,
    pub b: Option<usize>,
    pub changed: bool,
}
impl Row {
    pub fn line(self, side: usize) -> Option<usize> {
        [self.a, self.b][side]
    }

    // Unified rows display the newer line except for deletions.
    pub fn side(self) -> usize {
        usize::from(self.b.is_some())
    }
}
#[derive(Default)]
pub struct Line {
    pub raw: String,
    pub ending: &'static str,
    pub highlights: Highlights,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Comparison {
    #[default]
    Exact,
    Same,
    IgnoreSpace,
}
impl Comparison {
    // Whether another look at the files could compare them differently.
    pub fn outdated(self, ignore_space: bool) -> bool {
        match self {
            Self::Exact => ignore_space,
            Self::IgnoreSpace => !ignore_space,
            Self::Same => false,
        }
    }
}

#[derive(Default)]
pub struct Text {
    // Fingerprint of the bytes actually displayed, even if an external
    // write beats the watcher and the user immediately marks a file.
    pub version: Option<u64>,
    pub comparison: Comparison,
    pub editable: bool,
    pub lines: [Vec<Line>; 2],
    pub unified: Vec<Row>,
    pub split: Vec<Row>,
    pub max_width: usize,
    pub page: usize,
    pub book: Option<Arc<Book>>,
    pub positions: [Vec<(usize, usize)>; 2],
    /// What the rows of a hex view show.
    pub bytes: [Vec<u8>; 2],
    pub endings: [&'static str; 2],
    pub encoding: &'static str,
    pub file_info: FileInfo,
    styles: RwLock<Option<Arc<Styles>>>,
}
pub(crate) fn size(lines: &[Line]) -> usize {
    lines.iter().map(|l| l.raw.len() + l.ending.len()).sum()
}
pub fn split_ending(s: &str) -> (&str, &'static str) {
    if let Some(raw) = s.strip_suffix("\r\n") {
        (raw, "\r\n")
    } else if let Some(raw) = s.strip_suffix('\n') {
        (raw, "\n")
    } else {
        (s, "")
    }
}
pub(crate) fn set_lines(lines: &mut Vec<Line>, data: &str) {
    let mut parts = data.split_inclusive('\n').map(split_ending);
    for (i, line) in lines.iter_mut().enumerate() {
        let Some((raw, ending)) = parts.next() else {
            lines.truncate(i);
            return;
        };
        raw.clone_into(&mut line.raw);
        line.ending = ending;
        line.highlights = Box::default();
    }
    lines.extend(parts.map(|(raw, ending)| Line {
        raw: raw.into(),
        ending,
        ..Default::default()
    }));
}

impl Text {
    pub fn is_hex(&self) -> bool {
        self.book.as_ref().is_some_and(|b| b.hex)
    }

    pub fn update_endings(&mut self) {
        self.endings = self.lines.each_ref().map(|lines| {
            let count = |ending| lines.iter().filter(|l| l.ending == ending).count();
            match (count("\n"), count("\r\n")) {
                (0, 0) => "",
                (_, 0) => "LF",
                (0, _) => "CRLF",
                (lf, crlf) if crlf > lf => "Mostly CRLF",
                _ => "Mostly LF",
            }
        });
    }

    // Give the caret a place in an empty file or after the final LF.
    // The insertion row contributes no bytes and isn't a diff token.
    pub fn allow_input(&mut self, mode: Mode) {
        self.editable = true;
        if !self.missing_newline(1) {
            let row = Row {
                a: None,
                b: Some(self.lines[1].len()),
                changed: false,
            };
            self.lines[1].push(Line {
                raw: String::new(),
                ending: "",
                highlights: Box::default(),
            });
            self.unified.push(row);
            if mode == Mode::Compare {
                self.split.push(row);
            }
        }
    }

    pub fn missing_newline(&self, side: usize) -> bool {
        self.lines[side]
            .last()
            .is_some_and(|l| l.ending.is_empty() && !l.raw.is_empty())
            && self
                .book
                .as_ref()
                .is_none_or(|b| !b.hex && b.at_end(side, self.page))
    }

    pub fn position(&self, side: usize, n: usize) -> (usize, usize) {
        if self.is_hex() {
            (self.page * crate::pages::ROWS + n, 0)
        } else {
            self.positions[side].get(n).copied().unwrap_or((n, 0))
        }
    }
    pub fn source_position(&self, side: usize, n: usize, column: usize) -> (usize, usize) {
        let (line, start) = self.position(side, n);
        let raw = &self.lines[side][n].raw;
        let byte = crate::selection::byte_at(raw, column);
        (line, start + raw[..byte].encode_utf16().count())
    }

    pub fn number(&self, side: usize, n: usize) -> usize {
        self.position(side, n).0
    }
    pub fn from_sides(
        [a, b]: &[String; 2],
        mode: Mode,
        comparison: Comparison,
        file_info: FileInfo,
    ) -> Self {
        Self {
            comparison,
            file_info,
            ..Default::default()
        }
        .build(a, b, mode)
    }

    pub fn contents(&self, side: usize) -> String {
        let mut data = String::with_capacity(
            self.file_info.bytes[side]
                .unwrap_or(0)
                .min(crate::pages::SMALL_FILE) as usize,
        );
        data.extend(
            self.lines[side]
                .iter()
                .flat_map(|l| [l.raw.as_str(), l.ending]),
        );
        data
    }

    pub fn edited(self: Arc<Self>, data: &str, mode: Mode, bom: bool, version: u64) -> Self {
        debug_assert!(self.editable && self.book.is_none());
        let before = self.contents(0);
        let mut file_info = self.file_info;
        file_info.bytes[1] = Some(data.len() as u64 + 3 * u64::from(bom));
        let comparison = if mode == Mode::Compare && self.comparison == Comparison::Same {
            Comparison::Exact
        } else {
            self.comparison
        };
        // Reuse storage only when no background reader still needs the old
        // text. A new Arc invalidates the view's layout and selection caches.
        let mut text = Self {
            comparison,
            file_info,
            encoding: self.encoding,
            version: Some(version),
            styles: RwLock::new(self.edited_styles(data)),
            ..Arc::into_inner(self).unwrap_or_default()
        }
        .build(&before, data, mode);
        text.allow_input(mode);
        text
    }

    pub(super) fn matches(&self, [a, b]: &[String; 2], mode: Mode, same: bool) -> bool {
        let a = if same && mode == Mode::Compare { b } else { a };
        self.lines.iter().zip([a, b]).all(|(lines, data)| {
            lines
                .iter()
                .filter(|l| !l.raw.is_empty() || !l.ending.is_empty())
                .map(|l| (l.raw.as_str(), l.ending))
                .eq(data.split_inclusive('\n').map(split_ending))
        })
    }

    pub fn cacheable(&self) -> bool {
        self.book.is_none()
            && self.unified.len() < 8000
            && self
                .lines
                .iter()
                .flatten()
                .map(|l| l.raw.len())
                .sum::<usize>()
                <= 700_000
    }

    #[cfg(test)]
    pub fn new(a: &str, b: &str, file_info: impl Into<FileInfo>) -> Self {
        Self {
            file_info: file_info.into(),
            ..Default::default()
        }
        .build(a, b, Mode::Compare)
    }

    #[cfg(test)]
    pub fn single(data: &str, file_info: impl Into<FileInfo>, side: usize) -> Self {
        let mode = [Mode::Previous, Mode::Current][side];
        Self {
            file_info: file_info.into(),
            ..Default::default()
        }
        .build(data, data, mode)
    }

    fn build(mut self, a: &str, b: &str, mode: Mode) -> Self {
        let (a, b) = match mode {
            Mode::Previous => (a, ""),
            Mode::Current => ("", b),
            Mode::Compare if self.comparison == Comparison::Same => (b, b),
            Mode::Compare => (a, b),
        };
        set_lines(&mut self.lines[0], a);
        set_lines(&mut self.lines[1], b);
        self.unified.clear();
        self.split.clear();
        if mode == Mode::Compare {
            self.compare(self.comparison.diff(a.as_bytes(), b.as_bytes()));
        } else {
            let side = usize::from(mode == Mode::Current);
            self.unified
                .extend((0..self.lines[side].len()).map(|i| Row {
                    a: (side == 0).then_some(i),
                    b: (side == 1).then_some(i),
                    changed: false,
                }));
        }
        self.max_width = self
            .lines
            .iter()
            .flatten()
            .map(|l| l.raw.len() + l.raw.bytes().filter(|b| *b == b'\t').count() * 3)
            .max()
            .unwrap_or_default();
        self.update_endings();
        self
    }
}

#[test]
fn reuse_requires_both_decoded_sides_including_line_endings() {
    let text = Text::new("a\r\n", "b\n", "rs");
    assert!(text.matches(&["a\r\n".into(), "b\n".into()], Mode::Compare, false));
    assert!(!text.matches(&["a\n".into(), "b\n".into()], Mode::Compare, false));
    assert!(!text.matches(&["a\r\n".into(), "b".into()], Mode::Compare, false));
    let same = Text::new("b", "b", "rs");
    assert!(same.matches(&[String::new(), "b".into()], Mode::Compare, true));
    assert!(!same.matches(&[String::new(), "b".into()], Mode::Compare, false));
}

#[test]
fn editing_back_to_the_base_clears_old_hunks_and_character_highlights() {
    let base = "let a = 1;\r\n";
    let mut t = Text::new(base, "let a = 10;\r\nextra", "rs");
    t.allow_input(Mode::Compare);
    assert!(!t.lines[1][0].highlights.is_empty());
    let t = Arc::new(t).edited(
        base,
        Mode::Compare,
        true,
        crate::files::version(base.as_bytes(), true),
    );
    assert_eq!(t.contents(1), base);
    assert_eq!(t.file_info.bytes[1], Some(base.len() as u64 + 3));
    assert!(t.lines.iter().flatten().all(|l| l.highlights.is_empty()));
    assert_eq!(t.split, t.unified);
    assert_eq!(t.split.len(), 2);
    assert!(t.split.iter().all(|row| !row.changed));
}
