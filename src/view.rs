mod audio;
mod frame;
use frame::{Frame, Grid, Page, Pages};
use paint::Drawn;
pub mod images;
mod line;
mod menu;
pub use menu::TextAction;
mod navigation;
mod paint;
mod pointer;
pub use images::{Background, Flash, ImageView, ImageZoom, Zoom};

use crate::{
    document::{Mode, Text},
    find::Place,
    links::Candidates,
    lsp::Position,
    moves::Link,
    overlap::Overlap,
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
        crate::wrap::rows(t, self.split && self.mode == Mode::Compare)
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
        // A jump that just landed is ahead of the last reading position.
        if self.anchor.jumping() {
            return;
        }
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
        self.restore_reading(t);
        let read = self.anchor;
        self.anchor.row = remap(read.row, Some(read.side))
            .or_else(|| remap(read.row, None))
            .unwrap_or_default();
        let found = self.find.active(t, before);
        self.focus = self.focus.and_then(|i| {
            let found = found.filter(|&(row, ..)| row == i).map(|(_, side, _)| side);
            if self.selection.is_none() && found.is_none() && read.row == i {
                // The marked line is the one that keeps its place.
                return Some(self.anchor.row);
            }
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
        self.restore_reading(t);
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
    /// Whether this has a formatted view or is one.
    pub fn formattable(&self, t: &Text) -> bool {
        !t.is_hex() && crate::formatted::offered(self.options.language_of(t.file_info))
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
        let frame = self.prepare(ui, t, (hit, snapshot, &leads), input, prefs);
        let Frame {
            pages,
            grid,
            extent,
            ..
        } = &frame;
        let extent = *extent;
        let Grid {
            viewport, track, ..
        } = *grid;
        let flow = &pages.current().flow;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let scroll = ScrollArea::new([!grid.wrap, false])
            .auto_shrink([false, false])
            .max_width(viewport.width())
            .horizontal_scroll_offset(self.scroll.x)
            .id_salt(("code", &hit.path, self.mode, grid.wrap));
        let mut drawn = Drawn::default();
        let mut expand = None;
        let out = scroll.show_viewport(ui, |ui, area| {
            // Vertical scrolling is ours, so egui clips only horizontally.
            ui.shrink_clip_rect(viewport);
            ui.set_min_size(vec2(frame.width, viewport.height()));
            self.scroll.x = area.left();
            self.draw(ui, &frame, &mut drawn);
            // A fold reads as one bar across both sides of the divider.
            if let Some(x) = grid.middle {
                split_divider(ui, viewport, x, &mut prefs.divider);
            }
            for &(rect, fold) in &drawn.folds {
                let row = fold.rows.start;
                let selected = self
                    .selection
                    .is_some_and(|s| (0..2).any(|side| s.range(t, row, side).is_some()));
                if fold_button(
                    ui,
                    rect,
                    rect.left() + grid.gutter + 4.,
                    (t, rows, fold),
                    selected,
                ) {
                    expand = Some(fold);
                }
            }
        });
        self.scroll.x = out.state.clamped_offset().x;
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
        } else if frame.moved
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
        let visible = drawn.mark.or(drawn.middle.map(|(_, point)| point));
        self.remember_position(viewport.height(), pages, visible, prefs.wrap);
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
                let colors = pages.current().styles.as_deref().filter(|_| t.is_hex());
                crate::minimap::Ink::Changes(colors)
            } else {
                crate::minimap::Ink::Source(pages.current().styles.as_deref())
            };
            self.overview
                .paint(ui, content, (t, rows, leads.overlap), ink, flow, extent);
        }
        self.paging.bar(
            ui,
            track,
            prefs.minimap.then_some(rail),
            extent,
            self.scroll.y,
        );
        if t.book.is_none()
            && let Some(target) = self.paging.target.take()
        {
            self.paging.landing = Some(target.position);
        }
        self.end_drag(ui, &frame);
        if frame.keys && ui.input(text_menu::select_all) {
            self.select_all(ui.ctx());
        }
        if self
            .occurrences
            .update(self.selection, frame.language, |p| {
                pages.at(p).map(|page| &*page.text)
            })
        {
            ui.ctx().request_repaint();
        }
        if frame.keys && ui.input(|i| i.events.contains(&Event::Copy)) {
            drawn.action = self.copy(t);
        }
        Hover::follow(&mut self.hover, drawn.pointed);
        drawn.action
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
            Some(crate::symbols::short(name))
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
