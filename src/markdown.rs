//! Markdown as it reads, with the changes between two versions marked in
//! place. A document is a flat list of pieces, down to one per code line and
//! table row, so selection, Find and the diff all work on the same positions.
mod html;
mod parse;
mod view;

use crate::{
    diff,
    document::{Jump, Side, media::Picture},
    format::FileInfo,
    pages::{SMALL_FILE, Source},
    symbols::Symbol,
};
use anyhow::{Context, Result, ensure};
use eframe::egui::{Align, Color32};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    sync::Arc,
};

pub use view::Action;

pub type Pictures<'a> = &'a mut dyn FnMut(usize, &str) -> Option<(Arc<Picture>, u64)>;

#[derive(Clone, Copy, PartialEq)]
struct Style {
    ink: Color32,
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Edge {
    List,
    /// The kind of a GitHub alert, or a plain quote.
    Quote(Option<Alert>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Alert {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

enum Marker {
    Label(String),
    Task(bool),
}

enum Kind {
    Text,
    Heading(u8),
    Rule,
    Code,
    Row {
        header: bool,
        cells: Vec<(Range<usize>, Align)>,
    },
    Image {
        picture: Arc<Picture>,
        width: Option<f32>,
        link: Option<u32>,
    },
}

struct Piece {
    kind: Kind,
    text: String,
    spans: Vec<(usize, Style)>,
    inset: Vec<Edge>,
    marker: Option<Marker>,
    centered: bool,
    /// Begins a code block or table.
    first: bool,
    gap: f32,
    lines: Range<usize>,
    /// What a reader can see, without list numbers and syntax colors.
    key: u64,
    /// The only version with this piece, and what differs from its pair.
    side: Option<usize>,
    words: Vec<Range<usize>>,
    /// Pieces of one code block or table.
    group: usize,
}

impl Piece {
    fn joins(&self, previous: &Self) -> bool {
        let same = match (&self.kind, &previous.kind) {
            (Kind::Code, Kind::Code) => true,
            (Kind::Row { cells: a, .. }, Kind::Row { cells: b, .. }) => a.len() == b.len(),
            _ => false,
        };
        // A changed first line has another first line above it.
        let replaced = previous.first && (previous.side, self.side) == (Some(0), Some(1));
        same && self.inset == previous.inset && (!self.first || replaced)
    }
}

impl Piece {
    // Whether this became `new`, marking the words that differ.
    fn pair(&mut self, new: &mut Self, budget: &mut usize) -> bool {
        if std::mem::discriminant(&self.kind) != std::mem::discriminant(&new.kind) {
            return false;
        }
        let words = diff::intraline(&self.text, &new.text, budget);
        let found = self.text == new.text || words.iter().any(|w| !w.is_empty());
        for (piece, words) in [self, new].into_iter().zip(words) {
            let byte = |column| crate::selection::byte_at(&piece.text, column);
            piece.words = words.iter().map(|r| byte(r.start)..byte(r.end)).collect();
        }
        found
    }
}

#[derive(Default)]
struct Pages {
    pieces: Vec<Piece>,
    links: Vec<String>,
    anchors: HashMap<String, usize>,
}

/// Where the reader was. The key finds the same piece after an edit above it.
#[derive(Clone, PartialEq)]
pub struct Location {
    side: usize,
    line: usize,
    key: u64,
    offset: f32,
    anchor: Option<String>,
}

impl Location {
    pub fn anchor(name: &str) -> Self {
        Self {
            side: 1,
            line: 0,
            key: 0,
            offset: 0.,
            anchor: Some(name.into()),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Point {
    piece: usize,
    byte: usize,
}

pub struct Preview {
    pub info: FileInfo,
    pub encoding: &'static str,
    pages: Arc<Pages>,
    compare: bool,
    /// The first piece of each run of changes.
    edits: Vec<usize>,
    /// The change or match last stepped to, until the reader scrolls.
    here: Option<usize>,
    finder: crate::find::Finder<(Point, usize)>,
    selection: Option<[Point; 2]>,
    layout: view::Layout,
    updated: bool,
}

impl Preview {
    pub fn load(
        inputs: &mut [Option<Source>; 2],
        info: FileInfo,
        encoding: usize,
        pictures: Pictures,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let mut name = "";
        let mut sides = [None, None];
        for (i, source) in inputs.iter_mut().enumerate() {
            let Some(source) = source else { continue };
            source.buffer_up_to(SMALL_FILE).context(Side(i))?;
            ensure!(source.size <= SMALL_FILE, "Preview is limited to 2 MiB");
            let encoding = source.encoding(encoding);
            name = encoding.name();
            let bytes = source.all().context(Side(i))?;
            let text = encoding.decode_with_bom_removal(&bytes).0;
            sides[i] = Some(parse::parse(&text, i, false, pictures, cancel));
            ensure!(!cancel(), "Cancelled");
        }
        Ok(Self::new(sides, info, name))
    }

    /// Text that isn't in a file, such as the description of a review.
    pub fn text(text: &str, breaks: bool) -> Self {
        let pages = parse::parse(text, 1, breaks, &mut |_, _| None, &|| false);
        let mut page = Self::new([None, Some(pages)], FileInfo::default(), "");
        page.layout.embedded = true;
        page
    }

    fn new(sides: [Option<Pages>; 2], info: FileInfo, encoding: &'static str) -> Self {
        let compare = sides.iter().all(Option::is_some);
        let mut pages = match sides {
            [Some(old), Some(new)] => merge(old, new),
            [old, new] => old.or(new).unwrap_or_default(),
        };
        pages.group();
        let changed = |i: usize| pages.pieces[i].side.is_some();
        let edits = (0..pages.pieces.len())
            .filter(|&i| changed(i) && (i == 0 || !changed(i - 1)))
            .collect::<Vec<_>>();
        let mut preview = Self {
            info,
            encoding,
            pages: pages.into(),
            compare,
            edits,
            here: None,
            finder: Default::default(),
            selection: None,
            layout: Default::default(),
            updated: true,
        };
        if let Some(&first) = preview.edits.first() {
            preview.go(first);
        }
        preview
    }

    fn go(&mut self, piece: usize) {
        self.layout.reveal(piece, 0);
        self.here = Some(piece);
        self.updated = true;
    }

    /// Follow a link within the document.
    pub fn follow(&mut self, anchor: &str) -> bool {
        let name = percent_encoding::percent_decode_str(anchor).decode_utf8_lossy();
        let found = self.pages.anchors.get(name.to_lowercase().as_str());
        let found = found.copied();
        found.map(|piece| self.go_to_top(piece)).is_some()
    }

    fn heading_pieces(&self) -> impl Iterator<Item = (usize, &Piece)> {
        let heading = |(_, p): &(usize, &Piece)| matches!(p.kind, Kind::Heading(_));
        self.pages.pieces.iter().enumerate().filter(heading)
    }

    pub fn headings(&self) -> Vec<Symbol> {
        let symbol = |(_, p): (usize, &Piece)| {
            let detail = match p.side {
                Some(0) => "section  ·  removed",
                Some(_) => "section  ·  added",
                None => "section",
            };
            Symbol::new(&p.text, detail, p.lines.start, 0)
        };
        self.heading_pieces().map(symbol).collect()
    }

    /// The heading above what is being read, as an index into the headings.
    pub fn heading_here(&self) -> usize {
        let selected = self.selection.map(|[a, b]| a.min(b).piece);
        let top = || self.layout.position().0;
        let piece = selected.or(self.here).unwrap_or_else(top);
        let above = self.heading_pieces().take_while(|(i, _)| *i <= piece);
        above.count().saturating_sub(1)
    }

    pub fn go_to_heading(&mut self, n: usize) {
        let heading = self.heading_pieces().nth(n).map(|(piece, _)| piece);
        if let Some(piece) = heading {
            self.go_to_top(piece);
        }
    }

    fn go_to_top(&mut self, piece: usize) {
        self.layout.top(piece, 0.);
        self.here = None;
        self.updated = true;
    }

    pub fn take_location(&mut self) -> Option<Location> {
        if !std::mem::take(&mut self.updated) {
            return None;
        }
        let (piece, offset) = self.layout.position();
        let p = self.pages.pieces.get(piece)?;
        Some(Location {
            side: p.side.unwrap_or(1),
            line: p.lines.start,
            key: p.key,
            offset,
            anchor: None,
        })
    }

    /// The source position of the selection, or else of what is being read.
    /// None at the top, where the source starts as well.
    pub fn source(&self) -> Option<(usize, usize, usize)> {
        let piece = match self.selection {
            Some([a, b]) => a.min(b).piece,
            None if self.here.is_none() && !self.compare && self.layout.at_top() => return None,
            None => self.here.unwrap_or(self.layout.middle()),
        };
        let p = self.pages.pieces.get(piece)?;
        Some((p.side.unwrap_or(1), p.lines.start, 0))
    }

    fn at_line(&self, side: usize, line: usize) -> Option<usize> {
        let ours = |p: &Piece| p.side.is_none_or(|s| s == side);
        self.pages
            .pieces
            .iter()
            .rposition(|p| ours(p) && p.lines.start <= line)
    }

    pub fn restore(&mut self, jump: Option<Jump>, saved: Option<&Location>) {
        match jump {
            Some(Jump::Change { back }) => {
                if let Some(piece) = diff::next_change(&self.edits, None, back) {
                    self.go(piece);
                }
            }
            Some(Jump::Line { side, line, .. } | Jump::Restore { side, line, .. }) => {
                if let Some(piece) = self.at_line(side, line) {
                    self.layout.reveal(piece, 0);
                }
            }
            _ => {
                let Some(saved) = saved else { return };
                if let Some(anchor) = &saved.anchor {
                    self.follow(anchor);
                    return;
                }
                let near = self.at_line(saved.side, saved.line).unwrap_or(0);
                let same = (0..self.pages.pieces.len())
                    .filter(|&i| self.pages.pieces[i].key == saved.key)
                    .min_by_key(|i| i.abs_diff(near));
                self.layout.top(same.unwrap_or(near), saved.offset);
                self.here = None;
            }
        }
    }

    fn selected(&self) -> Option<(Point, Point)> {
        let [a, b] = self.selection?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    fn copy(&self) -> Option<String> {
        let (a, b) = self.selected()?;
        let pieces = &self.pages.pieces[a.piece..=b.piece];
        // Across several pieces, a copy is one version of the text.
        let current = pieces.iter().any(|p| p.side != Some(0));
        let mut out = String::new();
        for (i, p) in (a.piece..).zip(pieces) {
            if current && p.side == Some(0) && pieces.len() > 1 {
                continue;
            }
            if !out.is_empty() {
                out.push_str(
                    if p.gap >= parse::PARAGRAPH && !p.joins(&self.pages.pieces[i - 1]) {
                        "\n\n"
                    } else {
                        "\n"
                    },
                );
            }
            let start = if i == a.piece { a.byte } else { 0 };
            let end = if i == b.piece { b.byte } else { p.text.len() };
            if start == 0 {
                match &p.marker {
                    Some(Marker::Label(label)) => out.extend([label, " "]),
                    Some(Marker::Task(done)) => out.push_str(if *done { "[x] " } else { "[ ] " }),
                    None => (),
                }
            }
            out.push_str(&p.text[start..end]);
        }
        Some(out)
    }
}

impl crate::document::Navigation for Preview {
    fn has_changes(&self) -> bool {
        !self.edits.is_empty()
    }
    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        // Between steps the change being read is the last one above the middle.
        let at = self.here.unwrap_or_else(|| self.layout.middle());
        let run = self.edits.partition_point(|&e| e <= at);
        let at = match run.checked_sub(1).map(|i| self.edits[i]) {
            Some(edit)
                if self.pages.pieces[edit..=at]
                    .iter()
                    .all(|p| p.side.is_some()) =>
            {
                edit
            }
            _ => at,
        };
        let next = diff::next_change(&self.edits, Some(at), back)
            .or_else(|| diff::next_change(&self.edits, None, back).filter(|_| wrap));
        next.map(|piece| self.go(piece)).is_some()
    }
    fn has_matches(&self) -> bool {
        self.finder.has_matches()
    }
    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selected()?;
        (a.piece == b.piece).then(|| self.pages.pieces[a.piece].text[a.byte..b.byte].into())
    }
    fn handles_escape(&self, finding: bool) -> bool {
        !finding && self.selected().is_some()
    }
}

impl Pages {
    // Changed lines join the block around them.
    fn group(&mut self) {
        for i in 1..self.pieces.len() {
            let joins = self.pieces[i].joins(&self.pieces[i - 1]);
            let p = &mut self.pieces[i];
            if joins {
                p.gap = 0.;
            } else if matches!(p.kind, Kind::Code | Kind::Row { .. }) {
                p.gap = parse::PARAGRAPH;
            }
            self.pieces[i].group = self.pieces[i - 1].group + usize::from(!joins);
        }
    }
}

// Show the versions of a changed piece next to each other, old before new.
fn merge(old: Pages, new: Pages) -> Pages {
    let mut input = imara_diff::InternedInput::default();
    input.update_before(old.pieces.iter().map(|p| p.key));
    input.update_after(new.pieces.iter().map(|p| p.key));
    let hunks = diff::compute(&input).hunks().collect::<Vec<_>>();
    let shift = |link: &mut Option<u32>| *link = link.map(|i| i + new.links.len() as u32);
    let mut old_pieces = old.pieces.into_iter().map(|mut p| {
        p.side = Some(0);
        p.spans.iter_mut().for_each(|(_, s)| shift(&mut s.link));
        if let Kind::Image { link, .. } = &mut p.kind {
            shift(link);
        }
        p
    });
    let mut new_pieces = new.pieces.into_iter();
    let mut pieces = Vec::with_capacity(new_pieces.len());
    let mut places = Vec::with_capacity(new_pieces.len());
    let mut budget = 128 * 1024;
    let mut at = 0;
    for hunk in hunks {
        let same = hunk.before.start as usize - at;
        old_pieces.by_ref().take(same).for_each(drop);
        at = hunk.before.end as usize;
        let same = hunk.after.start as usize - places.len();
        for p in new_pieces.by_ref().take(same) {
            places.push(pieces.len());
            pieces.push(p);
        }
        let mut before: VecDeque<_> = old_pieces.by_ref().take(hunk.before.len()).collect();
        let mut waiting = vec![];
        for mut p in new_pieces.by_ref().take(hunk.after.len()) {
            p.side = Some(1);
            let pair = before
                .iter_mut()
                .take(8)
                .position(|q| q.pair(&mut p, &mut budget));
            if let Some(j) = pair {
                pieces.extend(before.drain(..j));
                for p in waiting.drain(..) {
                    places.push(pieces.len());
                    pieces.push(p);
                }
                pieces.extend(before.pop_front());
                places.push(pieces.len());
                pieces.push(p);
            } else {
                waiting.push(p);
            }
        }
        pieces.extend(before);
        for p in waiting {
            places.push(pieces.len());
            pieces.push(p);
        }
    }
    for p in new_pieces {
        places.push(pieces.len());
        pieces.push(p);
    }
    let mut links = new.links;
    links.extend(old.links);
    let anchors = new
        .anchors
        .into_iter()
        .map(|(name, i)| (name, places[i.min(places.len() - 1)]));
    Pages {
        anchors: anchors.collect(),
        pieces,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Navigation;

    fn preview(old: Option<&str>, new: &str) -> Preview {
        let mut sides = [old, Some(new)].map(|s| Some(Source::bytes(s?.as_bytes().to_vec())));
        let info = FileInfo::detect("a.md", &sides, 0);
        Preview::load(&mut sides, info, 0, &mut |_, _| None, &|| false).unwrap()
    }

    fn marked(p: &Preview) -> Vec<String> {
        let sign = |side| ["-", "+"][side];
        p.pages
            .pieces
            .iter()
            .filter_map(|p| {
                let words = p
                    .words
                    .iter()
                    .map(|r| &p.text[r.clone()])
                    .collect::<Vec<_>>();
                Some(format!("{}{} {words:?}", sign(p.side?), p.text))
            })
            .collect()
    }

    #[test]
    fn only_changes_a_reader_can_see_are_marked() {
        let old = "# One\n\nSome *old* text\non two lines.\n\n1. a\n2. b\n\n```rs\nlet a = 1;\nlet b = 2;\n```\n";
        let new = "One\n===\n\nSome *new* text on\ntwo lines.\n\n1. first\n1. a\n2. b\n\n```rs\nlet a = 1;\nlet b = 3;\n```\n";
        let mut p = preview(Some(old), new);
        assert_eq!(
            marked(&p),
            [
                r#"-Some old text on two lines. ["old"]"#,
                r#"+Some new text on two lines. ["new"]"#,
                "+first []",
                r#"-let b = 2; ["2"]"#,
                r#"+let b = 3; ["3"]"#,
            ]
        );
        assert_eq!(p.edits.len(), 2);
        assert_eq!(p.source(), Some((0, 2, 0)));
        assert!(p.step_change(false, false));
        assert_eq!(p.source(), Some((0, 10, 0)));
        assert!(!preview(Some("a\nb"), "a b").has_changes());
        assert!(preview(Some("a b"), "a **b**").has_changes());
    }

    #[test]
    fn only_html_is_taken_for_tags() {
        let texts = |text| -> Vec<_> {
            let p = preview(None, text);
            p.pages.pieces.iter().map(|p| p.text.clone()).collect()
        };
        for text in [
            "## <LIBRARY>/<NAME>.xml",
            "cp <source> <a-file>, then Vec<S> and Map<P, Vec<B>>",
            "<file>",
            "npm run <script>, SELECT <a> FROM <table name>",
        ] {
            assert_eq!(texts(text).join(" "), text.trim_start_matches("## "));
        }
        assert_eq!(
            texts("A<br/>\n*b*<sup>1</sup> <!-- c --> <img>"),
            ["A\nb1  <img>"]
        );
        assert_eq!(
            texts("<style>p > a {}</style>\n<p>if a < b\n<file></p>\n<h2>c</h2>"),
            ["if a < b <file>", "c"]
        );
        assert!(preview(Some("a Vec<Foo>"), "a Vec<Bar>").has_changes());
    }

    #[test]
    fn blocks_in_a_table_cell_stay_there() {
        let p = preview(
            None,
            "|a|b|c|\n|-|-|-|\n|x|<ul> <li>one</li> <li><p><b>two</b></p></li></ul>|<h3>y</h3><p>z</p>|\n|1|2|3|\n",
        );
        let text = |p: &Piece| p.text.clone();
        let rows: Vec<_> = p.pages.pieces.iter().map(text).collect();
        assert_eq!(rows, ["a\tb\tc", "x\t• one\n• two\ty\nz", "1\t2\t3"]);
        let Kind::Row { cells, .. } = &p.pages.pieces[1].kind else {
            panic!()
        };
        assert_eq!(rows[1][cells[2].0.clone()], *"y\nz");
    }

    #[test]
    fn reading_position_and_links_survive_an_edit_above() {
        let text = "# Top\n\nintro\n\n## The `end` part\n\nlast\n";
        let mut p = preview(None, text);
        assert!(!p.has_changes());
        assert!(p.follow("the-end-part"));
        assert!(!p.follow("missing"));
        let saved = p.take_location().unwrap();
        let mut p = preview(None, &format!("new\n\nlines\n\n{text}"));
        p.restore(None, Some(&saved));
        assert_eq!(p.take_location().unwrap().line, 8);
        p.restore(None, Some(&Location::anchor("top")));
        assert_eq!(p.take_location().unwrap().line, 4);
    }

    #[test]
    fn the_caret_leads_on_from_a_name_or_path() {
        let mut p = preview(None, "|a|b|\n|-|-|\n|`Cart::add()`|src/cart.rs|\n");
        let mut at = |byte| {
            p.selection = Some([Point { piece: 1, byte }; 2]);
            let name = p.name().map(|(name, _)| name);
            (name, p.links().map(|found| found.name().to_owned()))
        };
        assert_eq!(at(4), (Some("Cart".to_owned()), None));
        assert_eq!(at(9), (Some("add".into()), None));
        assert_eq!(at(11), (None, None));
        let path = Some("src/cart.rs".to_owned());
        assert_eq!(at(12), (Some("src".into()), path.clone()));
        assert_eq!(at(23), (Some("rs".into()), path));
    }

    #[test]
    fn a_description_keeps_its_lines_and_links_bare_addresses() {
        let text = "See https://a.test/x_y_z, or\nhttps://b.test.\n`https://code.test`";
        for breaks in [true, false] {
            let p = Preview::text(text, breaks);
            assert_eq!(p.pages.links, ["https://a.test/x_y_z", "https://b.test"]);
            assert_eq!(p.pages.pieces[0].text.contains('\n'), breaks);
        }
    }

    #[test]
    fn headings_of_both_versions_lead_to_their_place() {
        let mut p = preview(
            Some("# Top\n\n## Old\n\ntext\n\n## End\n"),
            "# Top\n\nmore\n\n## New `code`\n\ntext\n\n## End\n",
        );
        let headings = p.headings();
        let list: Vec<_> = headings
            .iter()
            .map(|h| {
                (
                    h.name.as_str(),
                    h.line,
                    h.detail.rsplit(' ').next().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            list,
            [
                ("Top", 0, "section"),
                ("Old", 2, "removed"),
                ("New code", 4, "added"),
                ("End", 8, "section"),
            ]
        );
        p.go_to_heading(3);
        assert_eq!(p.take_location().unwrap().line, 8);
    }

    #[test]
    fn copying_leaves_out_the_old_version() {
        let mut p = preview(Some("a\n\nold words\n"), "a\n\nnew words\n\n- [x] b\n- c\n");
        let end = p.pages.pieces.len() - 1;
        p.selection = Some([
            Point {
                piece: end,
                byte: 1,
            },
            Point { piece: 0, byte: 0 },
        ]);
        assert_eq!(
            p.copy().as_deref(),
            Some("a\n\nnew words\n\n[x] b\n\u{2022} c")
        );
    }
}
