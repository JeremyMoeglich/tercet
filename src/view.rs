mod audio;
pub mod images;
mod line;
mod menu;
pub use menu::TextAction;
mod navigation;
pub use images::{Background, Flash, ImageView, ImageZoom, Zoom};

use crate::{
    document::{Mode, Text},
    find::Place,
    links::Candidates,
    lsp::{Position, Target},
    moves::Link,
    overlap::{self, Mark, Overlap},
    preferences::Preferences,
    search::Hit,
    selection::{Selection, SelectionKind},
    text_menu,
    theme::*,
};
use eframe::egui::{text::LayoutJob, *};
use std::sync::Arc;

pub const HEIGHT: f32 = 22.;

pub enum TextInput {
    Blocked,
    Active,
    Hover,
}

/// What the text can lead to, other than paths and web links.
pub struct Leads<'a> {
    pub overlap: Option<&'a Arc<Overlap>>,
    pub names: bool,
}

#[derive(PartialEq, Eq)]
pub enum HoverTarget {
    Symbol(Position),
    Field(usize, usize, usize),
    // The text around the pointer: a page, side and line of a source, or a
    // piece of a preview.
    Links((usize, usize, usize), Candidates),
}

pub struct Hover {
    pub target: HoverTarget,
    pub schema: crate::json::schema::Hint,
    pub since: std::time::Instant,
    pub requested: bool,
    pub text: Option<Arc<LayoutJob>>,
    pub link: Option<crate::links::Link>,
}

impl Hover {
    /// Keep what was found while the pointer stays on the same target.
    pub fn follow(hover: &mut Option<Self>, target: Option<HoverTarget>) {
        if hover.as_ref().map(|h| &h.target) != target.as_ref() {
            *hover = target.map(|target| Self {
                target,
                schema: Default::default(),
                since: std::time::Instant::now(),
                requested: false,
                text: None,
                link: None,
            });
        }
    }

    pub fn requested(hover: &Option<Self>) -> bool {
        hover.as_ref().is_some_and(|h| h.requested)
    }
}

#[derive(Default)]
pub struct View {
    pub gutter: Option<crate::gutter::Gutter>,
    pub hover: Option<Hover>,
    pub anchor: crate::wrap::Anchor,
    pub reading: crate::wrap::Anchor,
    pub reading_page: usize,
    pub layouts: crate::wrap::Cache,
    pub overview: crate::minimap::Overview,
    pub symbols: crate::symbols::Symbols,
    pub mode: Mode,
    // The rows that positions here count in. The preference can change
    // while this view is out of sight.
    pub split: bool,
    pub offset: Option<Vec2>,
    pub scroll: Vec2,
    pub height: f32,
    pub paging: crate::scroll::Paging,
    pub focus: Option<usize>,
    // First changed character of each external edit not yet in view.
    pub updates: std::collections::BTreeMap<usize, usize>,
    pub find: crate::find::Find,
    pub options: crate::format::Options,
    pub zoom: ImageZoom,
    pub preferred_column: Option<usize>,
    pub selection: Option<Selection>,
    pub clicks: crate::selection::Clicks,
    pub reveal_caret: bool,
    // The line that has the caret, where it was drawn in this frame.
    pub caret: Option<Rect>,
    // The top edge of the text in this file.
    pub edge: Option<f32>,
    // Where a lower window left the text and where it was before.
    pub lifted: Option<[f32; 2]>,
    pub occurrences: crate::selection::Occurrences,
}
impl View {
    pub fn top(&self) -> usize {
        self.anchor.row
    }
    pub fn rows<'a>(&self, t: &'a Text) -> &'a [crate::document::Row] {
        if self.split && self.mode == Mode::Compare {
            &t.split
        } else {
            &t.unified
        }
    }
    pub fn release_cursor(&mut self) {
        if let Some(s) = &mut self.selection
            && s.kind == SelectionKind::Active
        {
            s.kind = SelectionKind::Reading;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.focus = None;
        self.preferred_column = None;
        self.occurrences = Default::default();
        self.clicks = Default::default();
    }

    pub fn restore_reading(&mut self, t: &Text) {
        if self.reading_page == t.page {
            self.anchor = self.reading;
        }
        self.anchor.restore();
        self.offset = None;
    }

    // Carry every position over to the layout the reader has chosen.
    pub fn follow_split(&mut self, t: &Text, split: bool) {
        if self.split == split || self.mode != Mode::Compare {
            self.split = split;
            return;
        }
        let before = self.rows(t);
        let after = if split { &t.split } else { &t.unified };
        let remap = |i: usize, pane: Option<usize>| {
            let row = *before.get(i)?;
            let side = pane.unwrap_or(row.side());
            let n = row.line(side)?;
            after.iter().position(|r| r.line(side) == Some(n))
        };
        // A jump that just landed is ahead of the last reading position.
        if !self.anchor.jumping() {
            self.restore_reading(t);
        }
        self.anchor.row = remap(self.anchor.row, Some(self.anchor.side))
            .or_else(|| remap(self.anchor.row, None))
            .unwrap_or_default();
        let found = self.find.active(t, before);
        self.focus = self.focus.and_then(|i| {
            let found = found.filter(|&(row, ..)| row == i).map(|(_, side, _)| side);
            remap(i, self.selection.map_or(found, |s| s.pane))
        });
        self.selection = self.selection.and_then(|mut s| {
            if s.head_page != t.page || s.anchor_page != t.page {
                return None;
            }
            let side = s.pane.unwrap_or(before.get(s.head.0)?.side());
            let original = s;
            s.anchor.0 = remap(s.anchor.0, Some(side))?;
            s.head.0 = remap(s.head.0, Some(side))?;
            let unified = if split { original } else { s };
            let (a, b) = (unified.anchor.0, unified.head.0);
            // Never silently add deleted text to a selection or move an
            // old-side selection onto the editable copy.
            if s.whole.is_none()
                && t.unified[a.min(b)..=a.max(b)]
                    .iter()
                    .any(|r| r.side() != side)
            {
                return None;
            }
            s.pane = split.then_some(side);
            Some(s)
        });
        self.find.refresh();
        self.preferred_column = None;
        self.split = split;
    }
    pub fn show_context(&mut self, t: &Text, all: bool) {
        self.offset = None;
        self.anchor.restore();
        self.layouts = Default::default();
        if !all {
            // Keep the active hunk. A caret left in unchanged text should
            // not immediately open the interval we just collapsed.
            self.focus = self
                .focus
                .filter(|&i| self.rows(t).get(i).is_some_and(|r| r.changed));
        }
    }

    pub fn open_find(&mut self, t: &Text) {
        let selected = self.selection.filter(|s| s.whole.is_none());
        let mut from = self.origin(t);
        if selected.is_none() {
            // A line is marked as a whole, unless for a match in it.
            let found = self.find.active(t, self.rows(t));
            let found = found.filter(|&(row, ..)| row == from.row);
            (from.side, from.column) = found.map_or((from.side, 0), |f| (f.1, f.2));
        }
        let from = (selected.is_some() || !self.find.open).then_some(from);
        let seed = selected
            .filter(|s| s.single_line() && s.head_page == t.page)
            .and_then(|s| self.sought(t, &s));
        self.selection = None;
        self.find.show(seed, from);
    }

    /// Where Find starts, which is the caret, the marked line or the top.
    pub fn origin(&self, t: &Text) -> Place {
        if let Some(s) = self.selection.filter(|s| s.whole.is_none()) {
            let ends = [(s.anchor_page, s.anchor), (s.head_page, s.head)];
            let (page, (row, column)) = ends.into_iter().min().unwrap();
            let shown = self.rows(t).get(row).map_or(0, |r| r.side());
            return Place {
                page,
                row,
                side: s.pane.unwrap_or(shown),
                column,
            };
        }
        // The position from the last frame, or the one that a change of the
        // text or its layout leads to.
        let marked = [self.reading, self.anchor];
        let marked = marked.into_iter().find(|at| self.focus == Some(at.row));
        let (row, side, column) =
            marked.map_or((self.top(), 0, 0), |at| (at.row, at.side, at.column));
        Place {
            page: t.page,
            row,
            side,
            column,
        }
    }

    fn sought(&self, t: &Text, s: &Selection) -> Option<String> {
        if !t.is_hex() {
            return Some(s.text(t));
        }
        let row = self.rows(t).get(s.head.0)?;
        let side = s.pane.unwrap_or(row.side());
        let columns = s.range(t, s.head.0, side)?;
        crate::find::seed(t, side, row.line(side)?, columns)
    }
    pub fn json_text(&self, t: &Text) -> bool {
        !t.is_hex() && self.options.language_of(t.file_info) == crate::language::Language::JSON
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: &std::sync::Arc<Text>,
        hit: &Hit,
        snapshot: Option<&crate::git::Snapshot>,
        leads: Leads,
        input: TextInput,
        prefs: &mut Preferences,
    ) -> Option<TextAction> {
        let active = !matches!(input, TextInput::Blocked);
        let mut action = None;
        let popup_open = Popup::is_any_open(ui.ctx());
        let mut pointed = None;
        let rows = self.rows(t);
        if rows.is_empty() {
            self.hover = None;
            if let Some(gutter) = &self.gutter {
                let r = Rect::from_min_size(ui.next_widget_position(), vec2(10., HEIGHT));
                gutter.paint(ui.painter(), r, 0, true, false);
            }
            ui.centered_and_justified(|ui| ui.label("Empty file"));
            return None;
        }
        let split = self.split && self.mode == Mode::Compare;
        let unified = !split && self.mode == Mode::Compare;
        let language = self.options.language_of(t.file_info);
        let hex = t.is_hex();
        let wrap = prefs.wrap && !hex;
        let (count, tail_rows, last_page) = t
            .book
            .as_ref()
            .and_then(|b| {
                let (count, done) = b.count().ok()?;
                Some((
                    count,
                    if done && count > 1 {
                        b.tail_rows(count)
                    } else {
                        crate::pages::ROWS
                    },
                    if done {
                        count.saturating_sub(1)
                    } else {
                        usize::MAX
                    },
                ))
            })
            .unwrap_or((1, 0, 0));
        let outer = ui.available_rect_before_wrap();
        let rail = if prefs.minimap {
            (outer.width() * 0.095).clamp(46., 112.)
        } else {
            14.
        };
        let (viewport, track) =
            outer.split_left_right_at_x((outer.right() - rail).max(outer.left()));
        let w = viewport.width();
        let left = viewport.left();
        let split_at = divider_position(viewport, prefs.divider);
        let [prev, next] = self.paging.neighbors.clone();
        let texts = [prev.as_ref(), Some(t), next.as_ref()]
            .into_iter()
            .flatten();
        let max_width = texts.clone().map(|t| t.max_width).max().unwrap_or_default();
        let digits = texts
            .flat_map(|t| {
                (0..2).map(move |s| {
                    t.positions[s]
                        .last()
                        .map_or(t.lines[s].len(), |(n, _)| n + 1)
                })
            })
            .max()
            .unwrap_or(1)
            .max(1)
            .ilog10()
            + 1;
        let column = 11. + 7. * digits.max(3) as f32;
        let numbers = !hex && self.options.format != crate::format::Format::JsonFormatted;
        let gutter = if !numbers {
            20.
        } else if unified {
            column * 2. + 19.
        } else {
            column + 19.
        };
        let advance = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(14.), 'M'));
        let widths = if wrap {
            let columns = |width: f32| ((width - gutter - 12.) / advance).floor().max(4.) as usize;
            if split {
                [
                    columns(split_at - left),
                    columns(viewport.right() - split_at),
                ]
            } else {
                [columns(w), 0]
            }
        } else {
            [0, usize::from(split)]
        };
        let collapsed = prefs.collapse && self.mode == Mode::Compare && t.book.is_none();
        let mut flow = self.layouts.get(t, widths, collapsed);
        let prev_flow = prev.as_ref().map(|t| self.layouts.get(t, widths, false));
        let next_flow = next.as_ref().map(|t| self.layouts.get(t, widths, false));
        let found = self.find.reveal(t, rows);
        if collapsed
            && let Some(row) = found.map(|p| p.0).or(self.focus)
            && flow.hidden(row).is_some()
        {
            flow = self.layouts.reveal(t, row);
        }
        // A fold may have swallowed the caret or either end of a selection.
        // Keep intentional selections across a gap, but never leave a hidden
        // typing target in an autosaving file.
        if collapsed
            && let Some(s) = self.selection
            && s.whole.is_none()
            && (flow.hidden(s.head.0).is_some() || flow.hidden(s.anchor.0).is_some())
        {
            // Path and line references follow the visible edge of the
            // fold, including one that reaches the end of the file.
            self.focus = match flow.hidden(s.head.0).map(|fold| &fold.rows) {
                Some(gap) if gap.end == rows.len() => gap.start.checked_sub(1),
                Some(gap) => Some(gap.end),
                None => Some(s.head.0),
            };
            self.selection = None;
            self.preferred_column = None;
        }
        if self.anchor.above {
            self.arrive_above(t, &flow, viewport.height());
        }
        let change = self.focused_change(t, viewport.height());
        // Something above the text came or went. It covers lines rather than
        // pushing them down.
        let edge = self.edge.replace(viewport.top());
        let shift = edge.map_or(0., |edge| viewport.top() - edge);
        // Preserve the line under review when the sidebar reflows the
        // text or Find takes the last rows of the viewport.
        let anchor = if !self.anchor.jumping()
            && self.reading_page == t.page
            && self.focus == Some(self.reading.row)
            && flow.hidden(self.reading.row).is_none()
        {
            self.reading.visible(viewport.height() + shift)
        } else {
            self.anchor
        };
        let was = self.scroll.y;
        self.scroll = flow.position(anchor, &change, was, viewport.height());
        // Text that Find lifted comes down with it, unless the reader has
        // scrolled since.
        let grown = viewport.height() + shift - self.height;
        let lifted = self.lifted.take();
        let lifted = lifted.filter(|[at, _]| (at - was).abs() < 1.);
        let mut home = lifted.map(|[_, home]| home);
        if let Some(home) = home.filter(|_| grown > 0.) {
            self.scroll.y = home.max(self.scroll.y - grown);
        } else if grown < 0. && !anchor.jumping() {
            home = home.or(Some(was));
        }
        self.lifted = home
            .filter(|home| self.scroll.y > *home)
            .map(|home| [self.scroll.y, home]);
        self.scroll.y = (self.scroll.y + shift).max(0.);
        if wrap {
            self.scroll.x = 0.;
        }
        if let Some((row, side, column)) = found {
            // Moving to a match must not leave the previous typing target
            // active behind it. A click in the document sets a new one.
            self.selection = None;
            self.focus = Some(row);
            let y = flow.visual(row, side, column) as f32 * HEIGHT;
            if y < self.scroll.y || y + HEIGHT > self.scroll.y + viewport.height() {
                self.offset = Some(vec2(self.scroll.x, (y - 6. * HEIGHT).max(0.)));
            }
        }
        let keys = active && !popup_open && !ui.ctx().egui_wants_keyboard_input();
        let height = |text: &Text, flow: &crate::wrap::Flow| {
            flow.start(self.rows(text).len()) as f32 * HEIGHT
        };
        let extent = crate::scroll::Extent {
            page: t.page,
            count,
            tail_rows,
            height: height(t, &flow),
            visible: viewport.height(),
            previous: prev
                .as_deref()
                .zip(prev_flow.as_deref())
                .map(|(t, f)| height(t, f)),
        };
        // Opening a change near EOF should still use the available space
        // for context. Enter the extra space only through manual scrolling.
        if self.anchor.jumping() && extent.page + 1 == extent.count {
            self.scroll.y = self.scroll.y.min((extent.height - extent.visible).max(0.));
        }
        let page_rows = [
            prev.as_deref()
                .zip(prev_flow.as_deref())
                .map(|(t, f)| (t, self.rows(t), f, -extent.previous.unwrap_or(0.))),
            Some((t.as_ref(), rows, flow.as_ref(), 0.)),
            next.as_deref()
                .zip(next_flow.as_deref())
                .map(|(t, f)| (t, self.rows(t), f, extent.height)),
        ];
        let page_at = |page| {
            page_rows
                .into_iter()
                .flatten()
                .find(|(text, _, _, _)| text.page == page)
        };
        let cursor_moved = self.move_cursor(ui, keys, extent, last_page, page_at);
        let mut offset = self.offset.take().unwrap_or(self.scroll);
        if let Some(position) = self.paging.landing.take() {
            offset.y = extent.offset(position);
        }
        if ui.rect_contains_pointer(outer) {
            offset.y -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        let y = self.paging.scroll(extent, self.scroll.y, offset.y);
        let scroll = ScrollArea::new([!wrap, false])
            .auto_shrink([false, false])
            .max_width(w)
            .horizontal_scroll_offset(if wrap { 0. } else { offset.x })
            .id_salt(("code", &hit.path, self.mode, wrap));
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let pane_width = if split {
            (split_at - left).min(viewport.right() - split_at)
        } else {
            w
        };
        let spaces = prefs.whitespace && !hex;
        let overlap = leads.overlap.map(Arc::as_ref);
        let file_text = numbers
            && !hit
                .change(snapshot)
                .is_some_and(|c| c.modes.contains(&crate::git::SYMLINK));
        let width = if wrap {
            w
        } else {
            let margin = if spaces {
                40.
            } else if file_text
                && self.mode == Mode::Compare
                && (0..2).any(|s| t.missing_newline(s))
            {
                20.
            } else {
                8.
            };
            w + (gutter + margin + max_width as f32 * advance - pane_width).max(0.)
        };
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let pressing = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let hover = matches!(input, TextInput::Hover) && !down && !popup_open;
        let cmd = ui.input(|s| s.modifiers.command);
        let current = t.page;
        let mut expand = None::<&crate::wrap::Fold>;
        let styles = page_rows.map(|page| page.and_then(|(text, ..)| text.styles(language)));
        let mut visible_mark = None;
        let mut horizontal = None::<(f32, Selection)>;
        let out = scroll.show_viewport(ui, |ui, area| {
            // Vertical scrolling is ours, so egui clips only horizontally.
            ui.shrink_clip_rect(viewport);
            ui.set_min_size(vec2(width, viewport.height()));
            let top = y;
            let visible = page_rows
                .into_iter()
                .zip(&styles)
                .filter_map(|(page, styles)| Some((page?, styles)))
                .flat_map(|((page, rows, map, origin), styles)| {
                    let first = ((top - origin) / HEIGHT).floor() as usize;
                    let end = ((top + area.height() - origin) / HEIGHT).ceil() as usize;
                    (first..end.min(map.start(rows.len()))).map(move |visual| {
                        let i = map.row(visual);
                        (
                            page,
                            styles,
                            rows[i],
                            i,
                            origin + visual as f32 * HEIGHT,
                            map,
                            visual - map.start(i),
                        )
                    })
                });
            let mut occurrences = [Vec::new(), Vec::new()];
            let mut marks = [Vec::new(), Vec::new()];
            let mut marked = [None, None];
            let mut folds = vec![];
            for (t, styles, row, i, start, map, part) in visible {
                let painter = ui.painter();
                let rect =
                    Rect::from_min_size(pos2(left, viewport.top() + start - top), vec2(w, HEIGHT));
                if let Some(fold) = map.hidden(i) {
                    folds.push((rect, fold));
                    continue;
                }
                let sides = if split {
                    0..2
                } else if row.b.is_some() {
                    1..2
                } else {
                    0..1
                };
                for side in sides {
                    let parts = map.pieces(i, side);
                    let n = row.line(side).filter(|_| part < parts);
                    let dx = area.left();
                    let r = if split {
                        pane(rect, split_at, side)
                    } else {
                        rect
                    };
                    // What was read elsewhere is calm, so that the rest stands out.
                    let (mark, link) = n.map_or((Mark::Same, None), |n| {
                        let line = t.number(side, n);
                        let diff = (self.mode == Mode::Compare).then_some(row.changed);
                        let (mark, link) = overlap::mark(overlap, side, line, diff);
                        (mark, link.map(|link| (link, line)))
                    });
                    let known = mark == Mark::Known;
                    // Its words were compared with a line that stayed here.
                    let moved = link.is_some_and(|(l, n)| !l.edited_at(n));
                    let fill = match mark {
                        Mark::Same => (n.is_none() && row.changed).then_some(PANEL),
                        Mark::Known => Some(KNOWN),
                        Mark::Changed => Some(DIFF[side].line),
                    };
                    if let Some(fill) = fill {
                        painter.rect_filled(r, 0, fill);
                    }
                    if current == t.page && (change.contains(&i) || self.focus == Some(i)) {
                        if change.is_empty() {
                            painter.rect_filled(r, 0, LINE_FOCUS);
                        }
                        let width = if change.is_empty() { 2. } else { 3. };
                        painter.rect_filled(
                            Rect::from_min_size(r.min, vec2(width, HEIGHT)),
                            0,
                            ACCENT,
                        );
                    }
                    let Some(n) = n else { continue };
                    if let Some(gutter) = &self.gutter {
                        let number = t.number(1, n);
                        let first = part == 0 && (n == 0 || t.number(1, n - 1) != number);
                        let last = n + 1 == t.lines[1].len()
                            && part + 1 == map.pieces(i, 1)
                            && t.book.as_ref().is_none_or(|b| {
                                b.count()
                                    .is_ok_and(|(count, done)| done && t.page + 1 == count)
                            });
                        gutter.paint(painter, r, number, first, last);
                    }
                    let at = |x: f32| pos2(r.left() + x, r.center().y);
                    for (j, m) in [row.a, row.b].into_iter().enumerate() {
                        if part != 0 || !numbers || (split && j != side) {
                            continue;
                        }
                        if let Some(m) = m {
                            painter.text(
                                at(column - 2. + if unified { column * j as f32 } else { 0. }),
                                Align2::RIGHT_CENTER,
                                (t.number(j, m) + 1).to_string(),
                                FontId::monospace(11.5),
                                match mark {
                                    Mark::Same => GUTTER,
                                    Mark::Known => MOVE_INK,
                                    Mark::Changed => DIFF[side].number,
                                },
                            );
                        }
                    }
                    let signed = row.changed || mark == Mark::Changed;
                    if signed && part == 0 {
                        painter.text(
                            at(gutter - 10.),
                            Align2::CENTER_CENTER,
                            if side == 0 { "−" } else { "+" },
                            FontId::monospace(14.),
                            DIFF[side].sign,
                        );
                    }
                    let line = &t.lines[side][n];
                    let piece = map.piece(i, side, part, line.raw.len());
                    let spans = styles.as_ref().and_then(|s| s.show(side, n));
                    let mut clip = r;
                    clip.min.x = (clip.left() + gutter).min(clip.right());
                    let code = painter.with_clip_rect(clip);
                    let strip = line::Strip::new(&code, line, &piece, spans, clip, dx, advance);
                    let x = |index| strip.x(index);
                    if side == 1
                        && active
                        && !popup_open
                        && let Some(&column) = self.updates.get(&n)
                        && (piece.start..piece.end).contains(&column)
                        && clip.x_range().contains(x(column - piece.start))
                        && rect.top() >= viewport.top()
                        && rect.bottom() <= viewport.bottom()
                    {
                        self.updates.remove(&n);
                        ui.ctx().request_repaint();
                    }
                    let target = |index| strip.target(&code, &line.raw, index);
                    if !wrap
                        && self.anchor.jumping()
                        && self.selection.is_none()
                        && (t.page, i, side) == (current, self.anchor.row, self.anchor.side)
                        && self.anchor.column > 0
                    {
                        let at = target(self.anchor.column);
                        if at < clip.left() || at > clip.right() - 24. {
                            let context = if self.focus.is_some() {
                                clip.width() / 3.
                            } else {
                                4.
                            };
                            self.offset = Some(vec2((dx + at - clip.left() - context).max(0.), y));
                            ui.ctx().request_discard("Reveal reading position");
                        }
                    }
                    // If the reader panned sideways, carry the first visible
                    // column of the nearest actual line into the wrapped view.
                    if dx > 0. && strip.contains(clip.left() + 4.) {
                        let distance = (r.center().y - viewport.center().y).abs();
                        if horizontal.is_none_or(|(best, _)| distance < best) {
                            let col = strip.hit(clip.left() + 4.).0;
                            horizontal =
                                Some((distance, Selection::reading(t.page, Some(side), (i, col))));
                        }
                    }
                    let on_number = |p: Pos2| !hex && p.x < clip.left() - 15.;
                    let response = ui
                        .interact(
                            r,
                            ui.scope_id().with((t.page, i, part, side)),
                            Sense::click_and_drag(),
                        )
                        .on_hover_cursor(if pointer.is_some_and(on_number) {
                            CursorIcon::Default
                        } else {
                            CursorIcon::Text
                        });
                    let mut over_link = false;
                    if let Some((link, number)) = link {
                        let bar = if self.gutter.is_some() { 10. } else { 6. };
                        painter.vline(r.left() + bar, r.y_range(), Stroke::new(2., MOVE_INK));
                        let first = number == link.here.start && t.position(side, n).1 == 0;
                        let title = if first && part + 1 == parts {
                            strip.move_label(&code, hit, link, r.center().y)
                        } else {
                            Rect::NOTHING
                        };
                        over_link = response.hover_pos().is_some_and(|p| {
                            p.x < r.left() + bar + 2.
                                || (p.x >= clip.left() - 15. && p.x < clip.left())
                                || title.contains(p)
                        });
                        if !signed && (first && part == 0 || over_link) {
                            painter.text(
                                at(gutter - 10.),
                                Align2::CENTER_CENTER,
                                "↗",
                                FontId::monospace(14.),
                                MOVE_INK,
                            );
                        }
                        if over_link {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            if response.clicked() {
                                self.focus = (current == t.page).then_some(i);
                                self.selection = Some(Selection::reading(
                                    t.page,
                                    split.then_some(side),
                                    (i, piece.start),
                                ));
                                action = Some(TextAction::Follow(
                                    link.clone(),
                                    link.destination(number),
                                ));
                            } else if hover {
                                response.clone().on_hover_text_at_pointer(format!(
                                    "{} {}\nGo to line {}",
                                    link.verb(),
                                    link.label(),
                                    link.destination(number) + 1
                                ));
                            }
                        }
                    }
                    let column = |p: Pos2| piece.start + strip.hit(p.x).0;
                    let glyph = |p: Pos2| piece.start + strip.hit(p.x).1;
                    if pressing
                        && !over_link
                        && (response.is_pointer_button_down_on() || response.clicked())
                        && !ui.input(|s| s.modifiers.command)
                        && let Some(ptr) = ui.input(|s| s.pointer.press_origin()).or(pointer)
                    {
                        self.focus = (current == t.page).then_some(i);
                        self.preferred_column = None;
                        self.selection = Some(self.clicks.press(
                            &response,
                            ptr,
                            on_number(ptr),
                            self.selection,
                            Selection::start(t.page, split.then_some(side), (i, column(ptr))),
                        ));
                    }
                    if let Some(sel) = &mut self.selection
                        && sel.kind == SelectionKind::Dragging
                        && sel.pane.is_none_or(|s| s == side)
                        && let Some(ptr) = pointer
                    {
                        let ptr = pos2(ptr.x.clamp(clip.left(), clip.right()), ptr.y);
                        let y = ptr.y.clamp(viewport.top(), viewport.bottom() - 0.1);
                        // Dragging through the spacer below a shorter side
                        // extends to EOL. The spacer itself is not a text row.
                        let extra = map.pieces(i, 1 - side).saturating_sub(parts);
                        let past_end = y >= r.bottom()
                            && part + 1 == parts
                            && (y < r.bottom() + extra as f32 * HEIGHT
                                || (t.page + 1 == extent.count && n + 1 == t.lines[side].len()));
                        if past_end || (r.top() <= y && y < r.bottom()) {
                            sel.whole = None;
                            sel.head_page = t.page;
                            sel.head = (
                                i,
                                if past_end {
                                    crate::selection::columns(&line.raw)
                                } else {
                                    column(ptr)
                                },
                            );
                            self.clicks.drag(sel, t, language, &line.raw, glyph(ptr));
                        }
                    }
                    let right_click = active && response.secondary_clicked();
                    let menu =
                        right_click || (active && popup_open && response.context_menu_opened());
                    // The pointer moves over the menu. Keep the original glyph
                    // as the definition target until the menu closes.
                    let pointer = if right_click {
                        response.interact_pointer_pos()
                    } else if menu {
                        Popup::position_of_id(ui.ctx(), Popup::default_response_id(&response))
                    } else if hover || (cmd && active && !popup_open) {
                        response.hover_pos()
                    } else {
                        None
                    };
                    let mut symbol = None;
                    let mut candidates = None;
                    // Where a followed name or field was, for Back.
                    let mut source = None;
                    if let Some(ptr) = pointer {
                        let col = column(ptr);
                        let idx = glyph(ptr);
                        if right_click
                            && !self.selection.as_ref().is_some_and(|s| {
                                s.range(t, i, side)
                                    .is_some_and(|range| range.contains(&idx))
                            })
                        {
                            self.focus = (current == t.page).then_some(i);
                            self.preferred_column = None;
                            self.selection =
                                Some(Selection::reading(t.page, split.then_some(side), (i, col)));
                        }
                        if !hex && ptr.x >= clip.left() && strip.contains(ptr.x) {
                            if cmd || menu {
                                candidates = self.candidates(t, side, n, idx);
                            }
                            if language == crate::language::Language::JSON && !menu {
                                if cmd {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    if response.clicked() {
                                        source = Some(Selection::reading(
                                            t.page,
                                            split.then_some(side),
                                            (i, idx),
                                        ));
                                        action = Some(TextAction::Explore);
                                    }
                                } else if t.book.is_none()
                                    && spans.is_some_and(|spans| {
                                        let at = crate::selection::byte_at(&line.raw, idx);
                                        let i = spans.partition_point(|(end, _)| *end <= at);
                                        spans.get(i).is_some_and(|&(_, color)| {
                                            color != DIM && color != CODE
                                        })
                                    })
                                {
                                    let field = HoverTarget::Field(side, n, idx);
                                    if let Some(h) = &self.hover
                                        && h.target == field
                                    {
                                        h.schema.tooltip(&response);
                                    }
                                    pointed = Some(field);
                                }
                            } else if leads.names {
                                symbol = self.symbol_at(t, hit, snapshot, side, n, idx);
                            }
                            if cmd && response.clicked() && symbol.is_some() {
                                // Back should return to the link, even when
                                // the caret was somewhere else.
                                let mut word =
                                    Selection::reading(t.page, split.then_some(side), (i, idx));
                                word.word(language, &line.raw);
                                std::mem::swap(&mut word.head, &mut word.anchor);
                                source = Some(word);
                            }
                        }
                    }
                    let candidates = candidates.map(|c| HoverTarget::Links((t.page, side, n), c));
                    let link = self
                        .hover
                        .as_ref()
                        .filter(|h| candidates.as_ref() == Some(&h.target))
                        .and_then(|h| h.link.as_ref());
                    let link_ready = link.is_some();
                    if menu {
                        let link = link.map(|l| l.target.clone());
                        action =
                            self.line_menu(&response, t, hit, snapshot, (i, side), (symbol, link));
                    } else if let Some(p) = symbol {
                        if cmd {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if cmd && response.clicked() {
                            action = Some(TextAction::Navigate(p, Target::Definition));
                        } else if !cmd && !p.base && crate::lsp::supported(language) {
                            let target = HoverTarget::Symbol(p);
                            if let Some(hover) = &self.hover
                                && hover.target == target
                                && let Some(text) = &hover.text
                            {
                                Tooltip::for_widget(&response)
                                    .at_pointer()
                                    .gap(10.)
                                    .width(520.)
                                    .show(|ui| {
                                        ui.set_max_width(520.);
                                        ui.add(Label::new(text.clone()).wrap());
                                    });
                            }
                            pointed = Some(target);
                        }
                    }
                    if let Some(target) = candidates {
                        if link_ready && !menu {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if !menu && response.clicked() {
                            if let HoverTarget::Links(_, candidates) = target {
                                let otherwise = action.take().map(|a| (source.take(), Box::new(a)));
                                action = Some(TextAction::Open(candidates, otherwise));
                            }
                        } else {
                            pointed = Some(target);
                        }
                    }
                    if let Some(source) = source {
                        self.stand(source, current);
                    }
                    if let Some(Hover {
                        target: HoverTarget::Links(at, _),
                        link: Some(link),
                        ..
                    }) = &self.hover
                        && *at == (t.page, side, n)
                    {
                        let column = |byte| crate::selection::columns(&line.raw[..byte]);
                        if let Some(span) =
                            piece.local(column(link.span.start)..column(link.span.end))
                        {
                            let (a, b) = strip.span(&span);
                            code.hline(a..=b, r.bottom() - 3., Stroke::new(1., ACCENT));
                        }
                    }
                    let words = line.highlights.iter().filter(|_| !moved);
                    for range in words {
                        let Some(span) = piece.local(range.clone()) else {
                            continue;
                        };
                        let (a, b) = strip.span(&span);
                        if visible_mark.is_none()
                            && self.focus == Some(i)
                            && t.page == current
                            && clip.x_range().contains(a)
                        {
                            visible_mark = Some(Selection::reading(
                                current,
                                Some(side),
                                (i, piece.start + span.start),
                            ));
                        }
                        code.rect_filled(
                            Rect::from_x_y_ranges(a..=b, r.y_range()),
                            2,
                            DIFF[side].word.gamma_multiply(if known { 0.5 } else { 1. }),
                        );
                    }
                    if marked[side] != Some((t.page, i)) {
                        self.occurrences.ranges(
                            t,
                            side,
                            n,
                            |p| page_at(p).map(|v| v.0),
                            &mut occurrences[side],
                        );
                        if let Some(s) = &self.selection
                            && s.kind == SelectionKind::Search
                        {
                            marks[side].clear();
                            if let Some(span) = s.range(t, i, side) {
                                marks[side].push((span.start, span.end, true));
                            }
                        } else {
                            // Wrapped pieces share one pass. On a jump, include
                            // the destination even when it is offscreen.
                            let visible = if wrap || found.is_some_and(|(row, ..)| row == i) {
                                0..line.raw.len()
                            } else {
                                strip.bytes.clone()
                            };
                            self.find.ranges(t, i, side, n, visible, &mut marks[side]);
                        }
                        marked[side] = Some((t.page, i));
                    }
                    let matches = &occurrences[side];
                    let first = matches.partition_point(|range| range.end <= piece.start);
                    for range in &matches[first..] {
                        if range.start >= piece.end {
                            break;
                        }
                        if let Some(span) = piece.local(range.clone()) {
                            let (a, b) = strip.span(&span);
                            if a > clip.right() {
                                break;
                            }
                            if b > clip.left() {
                                code.rect_filled(
                                    Rect::from_x_y_ranges(a..=b, r.y_range()).shrink2(vec2(0., 1.)),
                                    2,
                                    OCCURRENCE,
                                );
                            }
                        }
                    }
                    let first_mark = marks[side].partition_point(|&(_, end, _)| end < piece.start);
                    for &(start, end, active) in &marks[side][first_mark..] {
                        if start >= piece.end {
                            break;
                        }
                        let Some(span) = piece.local(start..end) else {
                            continue;
                        };
                        let (a, b) = strip.span(&span);
                        let mark = Rect::from_x_y_ranges(a..=b.max(a + 2.), r.y_range())
                            .shrink2(vec2(0., 1.));
                        code.rect_filled(mark, 2, if active { CURRENT_MATCH } else { MATCH });
                        if active {
                            code.rect_stroke(
                                mark,
                                2,
                                Stroke::new(1., MATCH_EDGE),
                                StrokeKind::Inside,
                            );
                            // A match in hex can have several marks. Go to the first.
                            let first = marks[side].iter().find(|mark| mark.2);
                            let first = first.is_some_and(|mark| mark.0 == start);
                            if first
                                && start >= piece.start
                                && self.focus == Some(i)
                                && t.page == current
                                && clip.x_range().contains(a)
                            {
                                let at = Selection::reading(current, Some(side), (i, start));
                                visible_mark = Some(at);
                            }
                            let jump = found.is_some_and(|(row, ..)| row == i);
                            if !wrap
                                && first
                                && (jump || self.anchor.jumping() && self.focus == Some(i))
                                && (a < clip.left() || b > clip.right())
                            {
                                let at = target(span.start);
                                self.offset = Some(vec2(
                                    (dx + at - clip.left() - 24.).max(0.),
                                    self.scroll.y,
                                ));
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                    let cursor = self
                        .selection
                        .as_ref()
                        .filter(|s| s.kind != SelectionKind::Search);
                    if let Some(sel) = cursor
                        && let Some(span) =
                            sel.range(t, i, side).and_then(|range| piece.local(range))
                    {
                        let fill = if sel.kind == SelectionKind::Reading {
                            SELECTION.gamma_multiply(0.65)
                        } else {
                            SELECTION
                        };
                        let (a, b) = strip.span(&span);
                        code.rect_filled(Rect::from_x_y_ranges(a..=b, r.y_range()), 0, fill);
                    }
                    // The picker can still own keyboard focus on the
                    // frame that positions the caret at a distant column.
                    if let Some(sel) = cursor
                        && sel.head_page == t.page
                        && sel.whole.is_none()
                        && sel.head.0 == i
                        && sel.pane.is_none_or(|s| s == side)
                        && map.visual(i, side, sel.head.1) == map.start(i) + part
                    {
                        let cx = x(if sel.head.1 == usize::MAX {
                            usize::MAX
                        } else {
                            sel.head.1 - piece.start
                        });
                        self.caret = Some(Rect::from_x_y_ranges(viewport.x_range(), r.y_range()));
                        // Only promise typing where it works.
                        let reading = sel.kind == SelectionKind::Reading;
                        if keys && (reading || sel.edit_points(t).is_none()) {
                            let y = r.bottom() - 3.;
                            code.hline(cx..=cx + advance, y, Stroke::new(1.5, DIM));
                        } else if keys {
                            code.vline(
                                cx,
                                (r.top() + 2.)..=(r.bottom() - 2.),
                                Stroke::new(1.5, CARET),
                            );
                        }
                        if !wrap
                            && (cursor_moved
                                || self.anchor.jumping()
                                || (sel.kind == SelectionKind::Dragging && !down && sel.empty()))
                            && (cx < clip.left() + 2. || cx > clip.right() - 8.)
                        {
                            let x = dx + target(sel.head.1) - clip.left();
                            let offset = if x <= clip.width() - 8. {
                                0.
                            } else if self.anchor.jumping() {
                                x - clip.width() / 3.
                            } else if cx < clip.left() + 2. {
                                x - 24.
                            } else {
                                x - (clip.width() - 28.).max(0.)
                            };
                            self.offset = Some(vec2(offset.max(0.), self.scroll.y));
                            ui.ctx().request_repaint();
                        }
                    }
                    let missing = file_text
                        && n + 1 == t.lines[side].len()
                        && t.missing_newline(side)
                        && (prefs.whitespace
                            || (self.mode == Mode::Compare
                                && row.changed
                                && !t.missing_newline(1 - side)));
                    if hover
                        && missing
                        && strip.bytes.end == line.raw.len()
                        && response
                            .hover_pos()
                            .is_some_and(|p| (-4.0..69.).contains(&(p.x - x(usize::MAX))))
                    {
                        response.on_hover_text("No newline at end of file");
                    }
                    strip.paint(&code, line, r.center().y, spaces, missing);
                }
            }
            // A fold reads as one bar across both sides of the divider.
            if split {
                split_divider(ui, viewport, split_at, &mut prefs.divider);
            }
            for (rect, fold) in folds {
                let row = fold.rows.start;
                let selected = self
                    .selection
                    .is_some_and(|s| (0..2).any(|side| s.range(t, row, side).is_some()));
                if fold_button(
                    ui,
                    rect,
                    rect.left() + gutter + 4.,
                    (t, rows, fold),
                    selected,
                ) {
                    expand = Some(fold);
                }
            }
        });
        self.scroll = vec2(out.state.clamped_offset().x, y);
        self.height = viewport.height();
        self.anchor = flow.anchor(self.scroll);
        let in_sight = |row: usize| {
            let side = rows.get(row)?.side();
            flow.caret_anchor(self.scroll, viewport.height(), row, side, 0)
        };
        if let Some(fold) = expand {
            // What the reader is on stays in place, or else the change below.
            self.anchor = self
                .focus
                .and_then(in_sight)
                .or_else(|| in_sight(fold.rows.end))
                .unwrap_or_else(|| flow.pin(self.scroll, fold.rows.start, 1, 0));
            self.layouts.reveal(t, fold.rows.start);
            ui.ctx().request_repaint();
        } else if cursor_moved
            && let Some(row) = self.focus
            && flow.hidden(row).is_some()
        {
            // The caret stays where the fold was.
            self.anchor = in_sight(row).unwrap_or(crate::wrap::Anchor::near(row, self.scroll.x));
            ui.ctx().request_repaint();
        }
        // A change reached without a caret is a reading position. Once
        // scrolled away, it must not direct the next jump from off screen.
        if self.selection.is_none() && !self.anchor.jumping() {
            self.focus = self.focus.filter(|&row| {
                row >= self.top()
                    && row < rows.len()
                    && flow.start(row) as f32 * HEIGHT < self.scroll.y + extent.visible
            });
        }
        let visible = visible_mark.or_else(|| horizontal.map(|(_, point)| point));
        self.remember_position(viewport.height(), page_rows, visible, prefs.wrap);
        let (rail, content) = extent.overview(track, prefs.minimap);
        if prefs.minimap {
            ui.painter().rect_filled(track, 0, HEADER);
            ui.painter()
                .vline(track.left(), track.y_range(), Stroke::new(1., BORDER));
        }
        if prefs.minimap || self.mode == Mode::Compare {
            let ink = if !prefs.minimap {
                crate::minimap::Ink::Marks
            } else if self.mode == Mode::Compare {
                crate::minimap::Ink::Changes
            } else {
                crate::minimap::Ink::Source(styles[1].as_deref())
            };
            self.overview
                .paint(ui, content, (t, rows, leads.overlap), ink, &flow, extent);
        }
        self.paging
            .bar(ui, track, prefs.minimap.then_some(rail), extent, y);
        if t.book.is_none()
            && let Some(target) = self.paging.target.take()
        {
            self.paging.landing = Some(target.position);
        }
        if let Some(offset) = &mut self.offset {
            offset.y = self.scroll.y;
        }
        if let Some(sel) = &mut self.selection
            && sel.kind == SelectionKind::Dragging
        {
            if !down {
                sel.kind = SelectionKind::Active;
                ui.ctx().request_repaint();
            } else if let Some(ptr) = pointer {
                ui.ctx().set_cursor_icon(CursorIcon::Text);
                let bounds = sel
                    .pane
                    .map_or(viewport, |side| pane(viewport, split_at, side));
                let mut delta = ptr - bounds.clamp(ptr);
                if wrap || !ui.input(|s| s.pointer.is_decidedly_dragging()) {
                    delta.x = 0.;
                }
                if delta != Vec2::ZERO {
                    let limit = Vec2::splat(HEIGHT * 3.);
                    self.offset = Some(self.scroll + delta.clamp(-limit, limit));
                }
                ui.ctx().request_repaint();
            }
        }
        if keys && ui.input(text_menu::select_all) {
            self.select_all(ui.ctx());
        }
        if self
            .occurrences
            .update(self.selection, language, |p| page_at(p).map(|(t, ..)| t))
        {
            ui.ctx().request_repaint();
        }
        if keys && ui.input(|i| i.events.contains(&Event::Copy)) {
            action = self.copy(t);
        }
        Hover::follow(&mut self.hover, pointed);
        action
    }
}

fn fold_button(
    ui: &Ui,
    rect: Rect,
    left: f32,
    (t, rows, fold): (&Text, &[crate::document::Row], &crate::wrap::Fold),
    selected: bool,
) -> bool {
    let response = ui
        .interact(
            rect,
            ui.scope_id().with(("fold", fold.rows.start)),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let hover = response.hovered();
    let fill = if selected {
        SELECTION
    } else if hover {
        HOVER
    } else {
        BAR
    };
    let ink = if hover || selected { ACCENT } else { DIM };
    ui.painter().rect_filled(rect, 0, fill);
    // Where the next change is, by the line that opens each block around it.
    // Two are enough to name a function and what it belongs to. If they don't
    // fit, the function matters more.
    let names: Vec<_> = fold
        .around
        .iter()
        .take(2)
        .filter_map(|&row| {
            let raw = &t.lines[1][rows[row].b?].raw;
            let name = raw.trim().trim_end_matches([' ', '{', '(', '=']);
            Some(name.chars().take(200).collect::<String>())
        })
        .collect();
    let count = format!("Show {} unchanged lines", fold.rows.len());
    let label = |names: &[String]| {
        let mut text = LayoutJob::simple_singleline(count.clone(), FontId::proportional(12.), ink);
        let mut format = TextFormat::simple(FontId::monospace(12.), ink);
        format.valign = Align::Center;
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                text.append("›", 10., format.clone());
            }
            text.append(name, if i > 0 { 10. } else { 20. }, format.clone());
        }
        text.wrap = text::TextWrapping::truncate_at_width((rect.right() - left - 12.).max(0.));
        ui.painter().layout_job(text)
    };
    let mut galley = label(&names);
    if galley.elided && names.len() > 1 {
        galley = label(&names[1..]);
    }
    let y = rect.center().y - galley.size().y / 2.;
    ui.painter().galley(pos2(left, y), galley, ink);
    response.clicked()
}

fn divider_position(r: Rect, fraction: f32) -> f32 {
    let edge = 140_f32.min(r.width() / 2.);
    r.left() + (fraction * r.width()).clamp(edge, r.width() - edge)
}

fn pane(mut r: Rect, x: f32, side: usize) -> Rect {
    if side == 0 {
        r.max.x = x;
    } else {
        r.min.x = x;
    }
    r
}

fn split_divider(ui: &Ui, r: Rect, x: f32, fraction: &mut f32) {
    if let Some(x) = divider(ui, "split-divider", x, r.y_range(), r.center().x) {
        *fraction = (divider_position(r, (x - r.left()) / r.width()) - r.left()) / r.width();
    }
}

// Returns where the reader drags the line. A double-click puts it back.
pub fn divider(ui: &Ui, id: &str, x: f32, y: Rangef, home: f32) -> Option<f32> {
    let handle = Rect::from_x_y_ranges(x - 5. ..=x + 5., y);
    let res = ui
        .interact(handle, ui.scope_id().with(id), Sense::click_and_drag())
        .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
    let stroke = if res.hovered() || res.dragged() {
        Stroke::new(2., ACCENT)
    } else {
        Stroke::new(1., BORDER)
    };
    ui.painter().vline(x, y, stroke);
    let to = if res.double_clicked() {
        Some(home)
    } else {
        // The last movement can arrive together with the release.
        res.interact_pointer_pos()
            .filter(|_| res.dragged() || res.drag_stopped())
            .map(|p| p.x)
    };
    if to.is_some() {
        ui.ctx().request_repaint();
    }
    to
}
