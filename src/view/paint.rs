//! Draw the lines in view, a piece at a time.
use super::*;
use crate::{
    document::{Line, Row, Spans},
    overlap::{self, Mark},
    wrap::{Flow, Fold},
};
use std::ops::Range;

/// What of one version of a line is in one row of the window. That is all of
/// it unless it wraps.
pub(super) struct Piece<'a> {
    pub t: &'a Text,
    pub flow: &'a Flow,
    pub row: Row,
    /// Which row this is.
    pub i: usize,
    pub side: usize,
    /// The line in this version.
    pub n: usize,
    pub part: usize,
    pub line: &'a Line,
    pub cut: crate::wrap::Piece,
    pub spans: Option<&'a Spans>,
    pub mark: Mark,
    pub link: Option<&'a Link>,
    pub rect: Rect,
    /// Where its text can be, without the gutter.
    pub code: Painter,
    pub strip: line::Strip,
}

impl Piece<'_> {
    pub fn left(&self) -> f32 {
        self.code.clip_rect().left()
    }

    /// Whether the line ends here.
    pub fn last(&self) -> bool {
        self.part + 1 == self.flow.pieces(self.i, self.side)
    }

    fn place(&self, column: usize) -> Selection {
        Selection::reading(self.t.page, Some(self.side), (self.i, column))
    }

    pub fn span(&self, columns: Range<usize>) -> Option<Rangef> {
        let (a, b) = self.strip.span(&self.cut.local(columns)?);
        Some(Rangef::new(a, b))
    }

    // How far a column of an unwrapped line, which can be the one that this is
    // compared with, is from the left edge of the text.
    fn reach(&self, line: &Line, column: usize) -> f32 {
        self.strip.target(&self.code, &line.raw, column) - self.left()
    }

    fn signed(&self) -> bool {
        self.row.changed || self.mark == Mark::Changed
    }

    fn sign(&self, painter: &Painter, gutter: f32, sign: &str, ink: Color32) {
        painter.text(
            pos2(self.rect.left() + gutter - 10., self.rect.center().y),
            Align2::CENTER_CENTER,
            sign,
            FontId::monospace(14.),
            ink,
        );
    }

    // The lines that moved have a bar beside them and the first says where.
    // Returns whether the pointer is on either.
    fn link(&self, painter: &Painter, frame: &Frame, bar: f32, pointer: Option<Pos2>) -> bool {
        let Some(link) = self.link else {
            return false;
        };
        let r = self.rect;
        painter.vline(r.left() + bar, r.y_range(), Stroke::new(2., MOVE_INK));
        let first = self.t.position(self.side, self.n) == (link.here.start, 0);
        let title = if first && self.last() {
            self.strip
                .move_label(&self.code, frame.hit, link, r.center().y)
        } else {
            Rect::NOTHING
        };
        let over = pointer.is_some_and(|p| {
            p.x < r.left() + bar + 2.
                || (self.left() - 15. ..self.left()).contains(&p.x)
                || title.contains(p)
        });
        if !self.signed() && (first && self.part == 0 || over) {
            self.sign(painter, frame.grid.gutter, "↗", MOVE_INK);
        }
        over
    }
}

impl Frame<'_> {
    // Whether the newer side shows its edit without scrolling. A long line
    // that was wrapped has nothing there as far right as the old edit.
    fn edit_beside(&self, piece: &Piece) -> bool {
        let Grid {
            viewport, gutter, ..
        } = self.grid;
        let room = self.grid.pane(viewport, 1).width() - gutter - 24.;
        let rows = &self.pages.current().rows()[self.change.clone()];
        let mut marks = (rows.iter().filter_map(|row| row.b))
            .flat_map(|n| piece.t.lines[1][n].highlights.iter());
        piece.side == 0
            && self.grid.middle.is_some()
            && marks.any(|mark| mark.start as f32 * self.grid.advance < room)
    }
}

/// What is known once the lines are drawn.
#[derive(Default)]
pub(super) struct Drawn<'a> {
    pub folds: Vec<(Rect, &'a Fold)>,
    /// The first marked word or match of the row being read.
    pub mark: Option<Selection>,
    /// The first column in view after panning sideways, taken from the marked
    /// line or else the one nearest to the middle, and how far away that is.
    pub middle: Option<(f32, Selection)>,
    pub action: Option<TextAction>,
    pub pointed: Option<HoverTarget>,
    lit: [Lit; 2],
}

// What is lit up in a line. All its pieces share it.
#[derive(Default)]
struct Lit {
    line: Option<(usize, usize)>,
    occurrences: Vec<Range<usize>>,
    matches: Vec<(usize, usize, bool)>,
}

impl View {
    pub(super) fn draw<'a>(&mut self, ui: &Ui, frame: &'a Frame, drawn: &mut Drawn<'a>) {
        let Grid {
            viewport,
            middle,
            gutter,
            advance,
            ..
        } = frame.grid;
        let compare = self.mode == Mode::Compare;
        for page in frame.pages.iter() {
            let (t, flow) = (&*page.text, &*page.flow);
            let first = (self.scroll.y - page.origin) / HEIGHT;
            let end = (self.scroll.y + viewport.height() - page.origin) / HEIGHT;
            let end = (end.ceil() as usize).min(flow.start(page.rows().len()));
            for visual in first.floor() as usize..end {
                let i = flow.row(visual);
                let top = page.origin + visual as f32 * HEIGHT;
                let rect = Rect::from_min_size(
                    pos2(viewport.left(), viewport.top() + top - self.scroll.y),
                    vec2(viewport.width(), HEIGHT),
                );
                if let Some(fold) = flow.hidden(i) {
                    drawn.folds.push((rect, fold));
                    continue;
                }
                let row = page.rows()[i];
                let part = visual - flow.start(i);
                let sides = match middle {
                    Some(_) => 0..2,
                    None => row.side()..row.side() + 1,
                };
                for side in sides {
                    let rect = frame.grid.pane(rect, side);
                    let n = row.line(side).filter(|_| part < flow.pieces(i, side));
                    // What was read elsewhere is calm, so that the rest stands out.
                    let (mark, link) = n.map_or((Mark::Same, None), |n| {
                        let line = t.number(side, n);
                        overlap::mark(frame.overlap, side, line, compare.then_some(row.changed))
                    });
                    let fill = match mark {
                        Mark::Same => (n.is_none() && row.changed).then_some(PANEL),
                        Mark::Known => Some(KNOWN),
                        Mark::Changed => Some(DIFF[side].line),
                    };
                    let painter = ui.painter();
                    if let Some(fill) = fill {
                        painter.rect_filled(rect, 0, fill);
                    }
                    if t.page == frame.extent.page {
                        self.focus_mark(painter, frame, i, rect);
                    }
                    let Some(n) = n else { continue };
                    let line = &t.lines[side][n];
                    let cut = flow.piece(i, side, part, line.raw.len());
                    let spans = page.styles.as_ref().and_then(|s| s.show(side, n));
                    let mut clip = rect;
                    clip.min.x = (clip.left() + gutter).min(clip.right());
                    let code = painter.with_clip_rect(clip);
                    let dx = self.scroll.x;
                    let piece = Piece {
                        t,
                        flow,
                        row,
                        i,
                        side,
                        n,
                        part,
                        line,
                        spans,
                        mark,
                        link,
                        rect,
                        strip: line::Strip::new(&code, line, &cut, spans, clip, dx, advance),
                        code,
                        cut,
                    };
                    self.piece(ui, frame, &piece, drawn);
                }
            }
        }
    }

    // The change being read, or else the line.
    fn focus_mark(&self, painter: &Painter, frame: &Frame, i: usize, rect: Rect) {
        let width = if frame.change.contains(&i) {
            3.
        } else if self.focus == Some(i) {
            painter.rect_filled(rect, 0, LINE_FOCUS);
            2.
        } else {
            return;
        };
        let bar = Rect::from_min_size(rect.min, vec2(width, HEIGHT));
        painter.rect_filled(bar, 0, ACCENT);
    }

    fn piece(&mut self, ui: &Ui, frame: &Frame, piece: &Piece, drawn: &mut Drawn) {
        self.margin(ui.painter(), frame, piece);
        self.in_view(ui, frame, piece, drawn);
        let response = ui
            .interact(
                piece.rect,
                ui.scope_id()
                    .with((piece.t.page, piece.i, piece.part, piece.side)),
                Sense::click_and_drag(),
            )
            .on_hover_cursor(if frame.mouse.at.is_some_and(|p| piece.on_number(p.x)) {
                CursorIcon::Default
            } else {
                CursorIcon::Text
            });
        let bar = if self.gutter.is_some() { 10. } else { 6. };
        let over_link = piece.link(ui.painter(), frame, bar, response.hover_pos());
        self.pointer(ui, frame, piece, &response, over_link, drawn);
        self.words(frame, piece, drawn);
        self.matches(ui, frame, piece, drawn);
        self.selected(ui, frame, piece);
        let missing = self.missing_newline(frame, piece);
        if missing
            && frame.mouse.hover
            && let Some(p) = response.hover_pos()
            && (-4.0..69.).contains(&(p.x - piece.strip.x(usize::MAX)))
        {
            response.on_hover_text("No newline at end of file");
        }
        let y = piece.rect.center().y;
        piece
            .strip
            .paint(&piece.code, piece.line, y, frame.spaces, missing);
    }

    fn margin(&self, painter: &Painter, frame: &Frame, piece: &Piece) {
        let &Piece {
            t, row, side, n, ..
        } = piece;
        if let Some(gutter) = &self.gutter {
            let number = t.number(1, n);
            let first = piece.part == 0 && (n == 0 || t.number(1, n - 1) != number);
            let last = n + 1 == t.lines[1].len()
                && piece.last()
                && t.book.as_ref().is_none_or(|b| {
                    b.count()
                        .is_ok_and(|(count, done)| done && t.page + 1 == count)
                });
            gutter.paint(painter, piece.rect, number, first, last);
        }
        if piece.part > 0 {
            return;
        }
        for (j, end) in frame.grid.numbers.into_iter().flatten().enumerate() {
            if let Some(m) = row.line(j)
                && (frame.grid.middle.is_none() || j == side)
            {
                painter.text(
                    pos2(piece.rect.left() + end, piece.rect.center().y),
                    Align2::RIGHT_CENTER,
                    (t.number(j, m) + 1).to_string(),
                    FontId::monospace(11.5),
                    match piece.mark {
                        Mark::Same => GUTTER,
                        Mark::Known => MOVE_INK,
                        Mark::Changed => DIFF[side].number,
                    },
                );
            }
        }
        if piece.signed() {
            let sign = ["−", "+"][side];
            piece.sign(painter, frame.grid.gutter, sign, DIFF[side].sign);
        }
    }

    // Take note of what is in view and pan to where a jump leads.
    fn in_view(&mut self, ui: &Ui, frame: &Frame, piece: &Piece, drawn: &mut Drawn) {
        let &Piece { t, i, side, n, .. } = piece;
        let clip = piece.code.clip_rect();
        let viewport = frame.grid.viewport;
        if side == 1
            && frame.active
            && !frame.popup_open
            && let Some(&column) = self.updates.get(&n)
            && (piece.cut.start..piece.cut.end).contains(&column)
            && clip
                .x_range()
                .contains(piece.strip.x(column - piece.cut.start))
            && piece.rect.top() >= viewport.top()
            && piece.rect.bottom() <= viewport.bottom()
        {
            self.updates.remove(&n);
            ui.ctx().request_repaint();
        }
        if !frame.grid.wrap
            && self.anchor.jumping()
            && self.selection.is_none()
            && (t.page, i, side) == (frame.extent.page, self.anchor.row, self.anchor.side)
            && self.anchor.column > 0
        {
            let x = piece.reach(piece.line, self.anchor.column);
            if x < 0. || x > clip.width() - 24. && !frame.edit_beside(piece) {
                let margin = if self.focus.is_some() {
                    // No further than it takes to show the whole edit in
                    // both versions.
                    let pair = t.split.iter().find(|row| row.line(side) == Some(n));
                    let ends = (0..2).filter_map(|side| {
                        let line = &t.lines[side][pair?.line(side)?];
                        Some(piece.reach(line, line.highlights.last()?.end))
                    });
                    let end = ends.fold(x, f32::max);
                    (clip.width() - 24. - (end - x)).max(clip.width() / 3.)
                } else {
                    4.
                };
                self.pan(x, margin);
                ui.ctx().request_discard("Reveal reading position");
            }
        }
        // If the reader panned sideways, carry the first visible column of
        // the marked line or else the nearest one into the wrapped view.
        if self.scroll.x > 0.
            && (self.focus.is_none() || self.reading(frame, piece))
            && piece.strip.contains(clip.left() + 4.)
        {
            let distance = (piece.rect.center().y - viewport.center().y).abs();
            if drawn.middle.is_none_or(|(best, _)| distance < best) {
                let column = piece.strip.hit(clip.left() + 4.).0;
                drawn.middle = Some((distance, piece.place(column)));
            }
        }
    }

    // Bring a place that far from the left edge of the text into view, with
    // this much before it.
    fn pan(&mut self, x: f32, margin: f32) {
        self.offset = Some(vec2((self.scroll.x + x - margin).max(0.), self.scroll.y));
    }

    fn reading(&self, frame: &Frame, piece: &Piece) -> bool {
        self.focus == Some(piece.i) && piece.t.page == frame.extent.page
    }

    // The words that changed and the link that the pointer is on.
    fn words(&self, frame: &Frame, piece: &Piece, drawn: &mut Drawn) {
        let &Piece { t, side, n, .. } = piece;
        let (code, r) = (&piece.code, piece.rect);
        if let Some(Hover {
            target: HoverTarget::Links(at, _),
            link: Some(link),
            ..
        }) = &self.hover
            && *at == (t.page, side, n)
        {
            let column = |byte| crate::selection::columns(&piece.line.raw[..byte]);
            if let Some(x) = piece.span(column(link.span.start)..column(link.span.end)) {
                code.hline(x, r.bottom() - 3., Stroke::new(1., ACCENT));
            }
        }
        // Those of a line that moved were compared with one that stayed here.
        let moved = |link: &Link| link.moved_at(t.number(side, n));
        if !piece.link.is_some_and(moved) {
            let known = piece.mark == Mark::Known;
            let fill = DIFF[side].word.gamma_multiply(if known { 0.5 } else { 1. });
            for word in piece.line.highlights.iter() {
                let Some(x) = piece.span(word.clone()) else {
                    continue;
                };
                if drawn.mark.is_none()
                    && self.reading(frame, piece)
                    && code.clip_rect().x_range().contains(x.min)
                {
                    drawn.mark = Some(piece.place(word.start.max(piece.cut.start)));
                }
                code.rect_filled(Rect::from_x_y_ranges(x, r.y_range()), 2, fill);
            }
        }
    }

    // What Find looks for, and the other places that the selected text is in.
    fn matches(&mut self, ui: &Ui, frame: &Frame, piece: &Piece, drawn: &mut Drawn) {
        let &Piece { t, i, side, n, .. } = piece;
        let (code, r) = (&piece.code, piece.rect);
        let clip = code.clip_rect();
        let found = frame.found.is_some_and(|(row, ..)| row == i);
        let lit = &mut drawn.lit[side];
        if lit.line != Some((t.page, i)) {
            lit.line = Some((t.page, i));
            let page = |p| frame.pages.at(p).map(|page| &*page.text);
            self.occurrences
                .ranges(t, side, n, page, &mut lit.occurrences);
            if let Some(s) = &self.selection
                && s.kind == SelectionKind::Search
            {
                let range = s.range(t, i, side);
                lit.matches = range.map(|r| (r.start, r.end, true)).into_iter().collect();
            } else {
                // Wrapped pieces share one pass. On a jump, include
                // the destination even when it is offscreen.
                let visible = if frame.grid.wrap || found {
                    0..piece.line.raw.len()
                } else {
                    piece.strip.bytes.clone()
                };
                self.find.ranges(t, i, side, n, visible, &mut lit.matches);
            }
        }
        let row = r.y_range().shrink(1.);
        let first = lit
            .occurrences
            .partition_point(|range| range.end <= piece.cut.start);
        for range in &lit.occurrences[first..] {
            if range.start >= piece.cut.end {
                break;
            }
            if let Some(x) = piece.span(range.clone()) {
                if x.min > clip.right() {
                    break;
                }
                if x.max > clip.left() {
                    code.rect_filled(Rect::from_x_y_ranges(x, row), 2, OCCURRENCE);
                }
            }
        }
        let first = lit
            .matches
            .partition_point(|&(_, end, _)| end < piece.cut.start);
        for &(start, end, active) in &lit.matches[first..] {
            if start >= piece.cut.end {
                break;
            }
            let Some(x) = piece.span(start..end) else {
                continue;
            };
            let mark = Rect::from_x_y_ranges(x.min..=x.max.max(x.min + 2.), row);
            code.rect_filled(mark, 2, if active { CURRENT_MATCH } else { MATCH });
            if !active {
                continue;
            }
            let edge = Stroke::new(1., MATCH_EDGE);
            code.rect_stroke(mark, 2, edge, StrokeKind::Inside);
            // A match in hex can have several marks. Go to the first.
            let first = lit.matches.iter().find(|mark| mark.2);
            if first.is_none_or(|mark| mark.0 != start) {
                continue;
            }
            if start >= piece.cut.start
                && self.reading(frame, piece)
                && clip.x_range().contains(x.min)
            {
                drawn.mark = Some(piece.place(start));
            }
            if !frame.grid.wrap
                && (found || self.anchor.jumping() && self.focus == Some(i))
                && (x.min < clip.left() || x.max > clip.right())
            {
                self.pan(piece.reach(piece.line, start), 24.);
                ui.ctx().request_repaint();
            }
        }
    }

    fn selected(&mut self, ui: &Ui, frame: &Frame, piece: &Piece) {
        let &Piece { t, i, side, .. } = piece;
        let Some(s) = self.selection.filter(|s| s.kind != SelectionKind::Search) else {
            return;
        };
        let (code, r) = (&piece.code, piece.rect);
        let clip = code.clip_rect();
        let reading = s.kind == SelectionKind::Reading;
        let fill = SELECTION.gamma_multiply(if reading { 0.65 } else { 1. });
        let bytes = t.is_hex() && s.whole.is_none() && s.cells().is_some();
        if bytes {
            self.selected_bytes(&s, piece, fill);
        } else if let Some(x) = s.range(t, i, side).and_then(|range| piece.span(range)) {
            code.rect_filled(Rect::from_x_y_ranges(x, r.y_range()), 0, fill);
        }
        let column = s.head.1;
        if s.head_page != t.page
            || s.whole.is_some()
            || s.head.0 != i
            || s.pane.is_some_and(|s| s != side)
            || piece.flow.visual(i, side, column) != piece.flow.start(i) + piece.part
        {
            return;
        }
        let x = piece.strip.x(match column {
            usize::MAX => column,
            column => column - piece.cut.start,
        });
        let across = frame.grid.viewport.x_range();
        self.caret = Some(Rect::from_x_y_ranges(across, r.y_range()));
        // Only promise typing where it works. The picker can still own
        // keyboard focus on the frame that positions the caret at a distant
        // column.
        if t.is_hex() {
            if frame.keys && s.empty() {
                self.byte_caret(&s, piece);
            }
        } else if frame.keys && (reading || s.edit_points(t).is_none()) {
            let under = x..=x + frame.grid.advance;
            code.hline(under, r.bottom() - 3., Stroke::new(1.5, DIM));
        } else if frame.keys {
            code.vline(x, r.y_range().shrink(2.), Stroke::new(1.5, CARET));
        }
        let released = s.kind == SelectionKind::Dragging && !frame.mouse.down && s.empty();
        let before = x < clip.left() + 2.;
        if !frame.grid.wrap
            && (frame.moved || self.anchor.jumping() || released)
            && (before || x > clip.right() - 8.)
        {
            let x = piece.reach(piece.line, column);
            // Back to the start of the line if that shows it.
            let margin = if self.scroll.x + x <= clip.width() - 8. {
                f32::INFINITY
            } else if self.anchor.jumping() {
                clip.width() / 3.
            } else if before {
                24.
            } else {
                (clip.width() - 28.).max(0.)
            };
            self.pan(x, margin);
            ui.ctx().request_repaint();
        }
    }

    // Whether to say at the end of the last line that it has no line ending.
    fn missing_newline(&self, frame: &Frame, piece: &Piece) -> bool {
        let &Piece { t, side, .. } = piece;
        // The last line of a file can get an ending by what is added after it,
        // even if the file still ends without one.
        let ended = || {
            let row = t.split.iter().rfind(|r| r.line(side) == Some(piece.n));
            row.and_then(|r| r.line(1 - side))
                .is_some_and(|n| !t.lines[1 - side][n].ending.is_empty())
        };
        let new = || {
            self.mode == Mode::Compare
                && piece.row.changed
                && (!t.missing_newline(1 - side) || ended())
        };
        frame.ends
            && piece.n + 1 == t.lines[side].len()
            && piece.strip.bytes.end == piece.line.raw.len()
            && t.missing_newline(side)
            && (frame.spaces || new())
    }
}
