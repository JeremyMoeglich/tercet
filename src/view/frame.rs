//! Lay out the text and decide how far it is scrolled, before anything of a
//! frame is drawn.
use super::*;
use crate::{
    document::{Row, Styles},
    format::Format,
    git::Snapshot,
    language::Language,
    scroll::Extent,
    wrap::Flow,
};
use std::ops::Range;

/// A block of the file and where it starts, counted from the current one.
pub(super) struct Page {
    pub text: Arc<Text>,
    pub flow: Arc<Flow>,
    pub styles: Option<Arc<Styles>>,
    pub origin: f32,
    split: bool,
}

impl Page {
    pub fn rows(&self) -> &[Row] {
        crate::wrap::rows(&self.text, self.split)
    }

    pub fn height(&self) -> f32 {
        self.flow.start(self.rows().len()) as f32 * HEIGHT
    }
}

/// The current page between its neighbors, as far as they are read.
pub(super) struct Pages([Option<Page>; 3]);

impl Pages {
    pub fn current(&self) -> &Page {
        self.0[1].as_ref().unwrap()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Page> {
        self.0.iter().flatten()
    }

    pub fn at(&self, page: usize) -> Option<&Page> {
        self.iter().find(|p| p.text.page == page)
    }
}

/// How the pane is divided.
pub(super) struct Grid {
    pub viewport: Rect,
    /// For the scroll bar and the overview.
    pub track: Rect,
    /// Between the two versions if they are side by side.
    pub middle: Option<f32>,
    /// Where the line numbers of either version end.
    pub numbers: Option<[f32; 2]>,
    pub gutter: f32,
    /// The width of a letter.
    pub advance: f32,
    pub wrap: bool,
}

impl Grid {
    pub fn pane(&self, r: Rect, side: usize) -> Rect {
        self.middle.map_or(r, |x| pane(r, x, side))
    }

    // Whether the rows are split and how many letters fit, or zeros without wrapping.
    fn widths(&self) -> [usize; 2] {
        let split = self.middle.is_some();
        if !self.wrap {
            return [0, usize::from(split)];
        }
        let columns = |side| {
            let width = self.pane(self.viewport, side).width() - self.gutter - 12.;
            (width / self.advance).floor().max(4.) as usize
        };
        [columns(0), if split { columns(1) } else { 0 }]
    }
}

pub(super) struct Mouse {
    pub at: Option<Pos2>,
    pub pressed: bool,
    pub down: bool,
    /// Whether to explain what it rests on.
    pub hover: bool,
    /// Whether the key that follows names and links is down.
    pub follow: bool,
}

/// What all lines of a frame have in common.
pub(super) struct Frame<'a> {
    pub hit: &'a Hit,
    pub snapshot: Option<&'a Snapshot>,
    pub overlap: Option<&'a Overlap>,
    pub names: bool,
    pub language: Language,
    pub pages: Pages,
    pub grid: Grid,
    pub extent: Extent,
    /// The width of the longest line with its gutter.
    pub width: f32,
    /// The match that Find has just moved to.
    pub found: Option<(usize, usize, usize)>,
    /// The rows of the change being read.
    pub change: Range<usize>,
    pub active: bool,
    pub popup_open: bool,
    pub keys: bool,
    pub mouse: Mouse,
    /// Whether the caret moved.
    pub moved: bool,
    pub spaces: bool,
    /// Whether the end of the last line can be missing.
    pub ends: bool,
}

impl View {
    pub(super) fn prepare<'a>(
        &mut self,
        ui: &Ui,
        t: &Arc<Text>,
        (hit, snapshot, leads): (&'a Hit, Option<&'a Snapshot>, &Leads<'a>),
        input: TextInput,
        prefs: &Preferences,
    ) -> Frame<'a> {
        let active = !matches!(input, TextInput::Blocked);
        let popup_open = Popup::is_any_open(ui.ctx());
        let keys = active && !popup_open && !ui.ctx().egui_wants_keyboard_input();
        let language = self.options.language_of(t.file_info);
        let hover = matches!(input, TextInput::Hover) && !popup_open;
        let command = crate::keys::held(ui.ctx()).command;
        let mouse = ui.input(|i| Mouse {
            at: i.pointer.interact_pos(),
            pressed: i.pointer.primary_pressed(),
            down: i.pointer.primary_down(),
            hover: hover && !i.pointer.primary_down(),
            follow: active && !popup_open && command,
        });
        let grid = self.grid(ui, t, prefs);
        let found = self.find.reveal(t, self.rows(t));
        let collapsed = prefs.collapse && self.mode == Mode::Compare && t.book.is_none();
        let pages = self.pages(t, &grid, found, collapsed, language);
        let count = t.book.as_ref().and_then(|b| b.count().ok());
        let extent = Extent {
            page: t.page,
            count: count.map_or(1, |(count, _)| count),
            tail_rows: match (&t.book, count) {
                (Some(book), Some((count, true))) if count > 1 => book.tail_rows(count),
                (_, Some(_)) => crate::pages::ROWS,
                (_, None) => 0,
            },
            height: pages.current().height(),
            visible: grid.viewport.height(),
            previous: pages.0[0].as_ref().map(Page::height),
        };
        let last_page = match count {
            Some((_, false)) => usize::MAX,
            count => count.map_or(0, |(count, _)| count.saturating_sub(1)),
        };
        let flow = &pages.current().flow;
        if self.anchor.above {
            self.arrive_above(t, flow, extent.visible);
        }
        let change = self.focused_change(t, extent.visible);
        self.settle(t, flow, &grid, &change);
        if let Some((row, side, column)) = found {
            // Moving to a match must not leave the previous typing target
            // active behind it. A click in the document sets a new one.
            self.selection = None;
            self.focus = Some(row);
            let y = flow.visual(row, side, column) as f32 * HEIGHT;
            if y < self.scroll.y || y + HEIGHT > self.scroll.y + extent.visible {
                self.offset = Some(vec2(self.scroll.x, (y - 6. * HEIGHT).max(0.)));
            }
        }
        // Opening a change near EOF should still use the available space
        // for context. Enter the extra space only through manual scrolling.
        if self.anchor.jumping() && extent.page + 1 == extent.count {
            self.scroll.y = self.scroll.y.min((extent.height - extent.visible).max(0.));
        }
        let moved = self.move_cursor(ui, keys, extent, last_page, &pages);
        let mut offset = self.offset.take().unwrap_or(self.scroll);
        if let Some(position) = self.paging.landing.take() {
            offset.y = extent.offset(position);
        }
        if ui.rect_contains_pointer(grid.viewport | grid.track) {
            offset.y -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        self.scroll = vec2(
            if grid.wrap { 0. } else { offset.x },
            self.paging.scroll(extent, self.scroll.y, offset.y),
        );
        let spaces = prefs.whitespace && !t.is_hex();
        let ends = grid.numbers.is_some()
            && !hit
                .change(snapshot)
                .is_some_and(|c| c.modes.contains(&crate::git::SYMLINK));
        let width = if grid.wrap {
            grid.viewport.width()
        } else {
            let margin = if spaces {
                40.
            } else if ends && self.mode == Mode::Compare && (0..2).any(|s| t.missing_newline(s)) {
                20.
            } else {
                8.
            };
            let columns = pages.iter().map(|p| p.text.max_width).max();
            let text = columns.unwrap_or_default() as f32 * grid.advance;
            let pane = [0, 1].map(|side| grid.pane(grid.viewport, side).width());
            grid.viewport.width() + (grid.gutter + margin + text - pane[0].min(pane[1])).max(0.)
        };
        Frame {
            hit,
            snapshot,
            overlap: leads.overlap.map(Arc::as_ref),
            names: leads.names,
            language,
            pages,
            grid,
            extent,
            width,
            found,
            change,
            active,
            popup_open,
            keys,
            mouse,
            moved,
            spaces,
            ends,
        }
    }

    fn grid(&self, ui: &Ui, t: &Text, prefs: &Preferences) -> Grid {
        let outer = ui.available_rect_before_wrap();
        let rail = if prefs.minimap {
            (outer.width() * 0.095).clamp(46., 112.)
        } else {
            14.
        };
        let (viewport, track) =
            outer.split_left_right_at_x((outer.right() - rail).max(outer.left()));
        let comparison = self.mode == Mode::Compare;
        let middle = (self.split && comparison).then(|| divider_position(viewport, prefs.divider));
        let neighbors = self.paging.neighbors.iter().flatten().map(|t| &**t);
        let last = std::iter::once(t)
            .chain(neighbors)
            .flat_map(|t| {
                (0..2).map(move |s| {
                    t.positions[s]
                        .last()
                        .map_or(t.lines[s].len(), |(n, _)| n + 1)
                })
            })
            .max();
        let digits = last.unwrap_or(1).max(1).ilog10() + 1;
        let column = 11. + 7. * digits.max(3) as f32;
        let numbers = !t.is_hex() && self.options.format != Format::JsonFormatted;
        let second = if comparison && middle.is_none() {
            column
        } else {
            0.
        };
        Grid {
            viewport,
            track,
            middle,
            numbers: numbers.then_some([column - 2., column - 2. + second]),
            gutter: if numbers { column + second + 19. } else { 20. },
            advance: ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(14.), 'M')),
            wrap: prefs.wrap && !t.is_hex(),
        }
    }

    fn pages(
        &mut self,
        t: &Arc<Text>,
        grid: &Grid,
        found: Option<(usize, usize, usize)>,
        collapsed: bool,
        language: Language,
    ) -> Pages {
        let widths = grid.widths();
        let mut flow = self.layouts.get(t, widths, collapsed);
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
                Some(gap) if gap.end == self.rows(t).len() => gap.start.checked_sub(1),
                Some(gap) => Some(gap.end),
                None => Some(s.head.0),
            };
            self.selection = None;
            self.preferred_column = None;
        }
        let page = |text: Arc<Text>, flow| Page {
            styles: text.styles(language),
            text,
            flow,
            origin: 0.,
            split: grid.middle.is_some(),
        };
        let current = page(t.clone(), flow);
        let [mut previous, mut next] = self.paging.neighbors.clone().map(|text| {
            let text = text?;
            let flow = self.layouts.get(&text, widths, false);
            Some(page(text, flow))
        });
        if let Some(page) = &mut previous {
            page.origin = -page.height();
        }
        if let Some(page) = &mut next {
            page.origin = current.height();
        }
        Pages([previous, Some(current), next])
    }

    // Find the place in the text again if anything about it or around it has
    // changed.
    fn settle(&mut self, t: &Text, flow: &Flow, grid: &Grid, change: &Range<usize>) {
        let height = grid.viewport.height();
        // Something above the text came or went. It covers lines rather than
        // pushing them down.
        let top = grid.viewport.top();
        let shift = self.edge.replace(top).map_or(0., |edge| top - edge);
        // Preserve the line under review when the sidebar reflows the
        // text or Find takes the last rows of the viewport.
        let anchor = if !self.anchor.jumping()
            && self.reading_page == t.page
            && self.focus == Some(self.reading.row)
            && flow.hidden(self.reading.row).is_none()
        {
            self.reading.visible(height + shift)
        } else {
            self.anchor
        };
        let was = self.scroll.y;
        self.scroll = flow.position(anchor, change, was, height);
        // Text that Find lifted comes down with it, unless the reader has
        // scrolled since.
        let grown = height + shift - self.height;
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
        if grid.wrap {
            self.scroll.x = 0.;
        }
    }
}
