//! Lay out and paint only the pieces on screen. The position is a piece and
//! its distance from the top, so nothing above it can move the text.
use super::*;
use crate::theme::*;
use crate::{
    document::media::Frames,
    find::{self, Find, Pattern},
    icons::{Icon, Icons},
    language::Language,
    links::{self, Candidates},
    scroll::Paging,
    text_menu,
    view::{HEIGHT, Hover, HoverTarget},
};
use eframe::egui::{self, text::LayoutJob, *};

const WIDTH: f32 = 820.;
const MARGIN: f32 = 30.;
const TOP: f32 = 22.;
const BOTTOM: f32 = 60.;
// Beside the text of a table cell.
const CELL: f32 = 12.;

pub enum Action {
    Source,
    Look(Candidates),
    /// Go where the path or name at the caret leads.
    Follow,
    Open(links::Target),
}

pub struct Layout {
    // The first piece on screen and where it starts, at most zero.
    at: (usize, f32),
    reveal: Option<Point>,
    middle: usize,
    width: f32,
    /// Starts at the edge of what it is part of, not in the middle of a page.
    pub embedded: bool,
    // Estimated until a piece has been on screen.
    heights: Vec<(f32, bool)>,
    columns: HashMap<usize, Vec<[f32; 2]>>,
    paging: Paging,
    // The path or address under the pointer that can be opened.
    target: Option<(usize, Range<usize>)>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            at: (0, TOP),
            reveal: None,
            middle: 0,
            width: 0.,
            embedded: false,
            heights: vec![],
            columns: Default::default(),
            paging: Default::default(),
            target: None,
        }
    }
}

impl Layout {
    pub fn reveal(&mut self, piece: usize, byte: usize) {
        self.reveal = Some(Point { piece, byte });
    }
    pub fn top(&mut self, piece: usize, y: f32) {
        self.at = (piece, y);
        self.reveal = None;
    }
    pub fn position(&self) -> (usize, f32) {
        self.reveal.map_or(self.at, |p| (p.piece, 0.))
    }
    /// The piece around a third of the way down, where a jump puts it.
    pub fn middle(&self) -> usize {
        self.reveal.map_or(self.middle, |p| p.piece)
    }
    pub fn at_top(&self) -> bool {
        self.reveal.is_none() && self.at == (0, TOP)
    }
}

struct Cell {
    origin: Pos2,
    // Where a click belongs to this text.
    area: Rect,
    galley: std::sync::Arc<Galley>,
    piece: usize,
    bytes: Range<usize>,
}

impl Cell {
    fn covers(&self, at: Pos2) -> bool {
        let at = at - self.origin.to_vec2();
        self.galley.rows.iter().any(|r| r.rect().contains(at))
    }
}

struct Body {
    cells: Vec<Cell>,
    height: f32,
}

impl Piece {
    fn size(&self) -> (f32, f32) {
        match self.kind {
            Kind::Heading(level) => {
                let size = [28., 23., 19., 16.5, 15., 14.][usize::from(level.clamp(1, 6)) - 1];
                (size, (size * 1.35).round())
            }
            Kind::Code => (13.5, 20.),
            Kind::Row { .. } => (14., 21.),
            _ => (15., 24.),
        }
    }

    fn font(&self, style: super::Style) -> FontId {
        let (size, _) = self.size();
        if style.code {
            FontId::monospace(size * 0.92)
        } else if matches!(self.kind, Kind::Code) {
            FontId::monospace(size)
        } else if style.bold {
            FontId::new(size, FontFamily::Name(BOLD.into()))
        } else {
            FontId::proportional(size)
        }
    }

    fn indent(&self) -> f32 {
        self.inset.iter().map(|e| e.width()).sum()
    }

    // Space between the text and the edge of its block.
    fn padding(&self, start: bool, end: bool) -> [f32; 2] {
        match self.kind {
            Kind::Code => [start, end].map(|edge| if edge { 9. } else { 0. }),
            Kind::Row { .. } => [6., 6.],
            Kind::Heading(..=2) => [0., 7.],
            _ => [0., 0.],
        }
    }

    // Later marks cover earlier ones.
    fn job(
        &self,
        range: Range<usize>,
        marks: &[(Range<usize>, Color32)],
        target: Range<usize>,
    ) -> LayoutJob {
        let mut cuts = vec![range.end, target.start, target.end];
        cuts.extend(self.spans.iter().map(|(end, _)| *end));
        cuts.extend(marks.iter().flat_map(|(r, _)| [r.start, r.end]));
        cuts.retain(|&i| range.start < i && i <= range.end);
        cuts.sort_unstable();
        cuts.dedup();
        let mut job = LayoutJob::default();
        let mut start = range.start;
        let mut code = false;
        for end in cuts {
            let span = self.spans.partition_point(|(end, _)| *end <= start);
            let style = self.spans.get(span).map_or(parse::PLAIN, |s| s.1);
            let mark = marks.iter().rfind(|(r, _)| r.contains(&start));
            let shade = if style.code {
                HOVER
            } else {
                Color32::TRANSPARENT
            };
            let stroke = |on, ink: Color32| {
                if on {
                    Stroke::new(1., ink)
                } else {
                    Stroke::NONE
                }
            };
            let underline = if target.contains(&start) {
                Stroke::new(1., ACCENT)
            } else {
                stroke(style.link.is_some(), style.ink.gamma_multiply(0.45))
            };
            let format = TextFormat {
                line_height: Some(self.size().1),
                background: mark.map_or(shade, |m| m.1),
                expand_bg: 2.,
                italics: style.italic,
                underline,
                strikethrough: stroke(style.strike, style.ink),
                ..TextFormat::simple(self.font(style), style.ink)
            };
            // Keep the box around code off its neighbours.
            let space = if style.code != code { 2. } else { 0. };
            code = style.code;
            job.append(&self.text[start..end], space, format);
            start = end;
        }
        job
    }

    fn picture_size(&self, width: f32) -> Option<Vec2> {
        let Kind::Image {
            picture,
            width: wanted,
            ..
        } = &self.kind
        else {
            return None;
        };
        let size = picture.size;
        let shown = wanted.unwrap_or(size.x).min(width);
        Some(vec2(shown, (size.y * shown / size.x).max(1.)))
    }

    fn estimate(&self, width: f32) -> f32 {
        let (size, line) = self.size();
        let room = (width - self.indent()).max(60.);
        let body = match self.picture_size(room) {
            Some(size) => size.y,
            None => (self.text.len() as f32 * size * 0.5 / room).ceil().max(1.) * line,
        };
        let [top, bottom] = self.padding(false, false);
        self.gap + top + body + bottom
    }
}

impl Edge {
    fn width(self) -> f32 {
        match self {
            Self::List => 27.,
            Self::Quote(_) => 18.,
        }
    }
}

impl Preview {
    fn search(&mut self, ui: &mut Ui, icons: &Icons, find: &mut Find) {
        let here = match self.selected() {
            Some((start, _)) => start,
            None => Point {
                piece: self.here.unwrap_or(self.layout.position().0),
                byte: 0,
            },
        };
        let marked = self.here;
        let pages = &self.pages;
        let scan = |ctx: &egui::Context, pattern: &Pattern, from| {
            let pages = pages.clone();
            let mut piece = 0;
            find::scan::<Vec<_>>(ctx, pattern, move |found, re, slice| {
                while let Some(p) = pages.pieces.get(piece) {
                    if slice.checkpoint(piece, || p.text.len() > 4096) {
                        return false;
                    }
                    found.hits.extend(re.find_iter(&p.text).map(|m| {
                        let byte = m.start();
                        (Point { piece, byte }, m.end())
                    }));
                    piece += 1;
                }
                found.first = found.hits.partition_point(|hit| *hit < from);
                // Only the paragraph of the last match is remembered.
                let first = found.hits.get(found.first);
                found.ahead = first.is_none_or(|(at, _)| Some(at.piece) != marked);
                true
            })
        };
        let hint = "Find in file";
        if let Some((at, _)) = self.finder.show(ui, icons, find, hint, (here, 0), scan) {
            self.layout.reveal(at.piece, at.byte);
            self.here = Some(at.piece);
            self.selection = None;
            self.updated = true;
        }
    }

    fn block(&self, i: usize) -> [bool; 2] {
        let group = |i: usize| self.pages.pieces.get(i).map(|p| p.group);
        [i == 0 || group(i - 1) != group(i), group(i + 1) != group(i)]
    }

    // The longest word and the widest cell of each column, over both versions.
    fn measure(&self, ui: &Ui, group: usize) -> Vec<[f32; 2]> {
        let pieces = &self.pages.pieces;
        let rows = pieces.partition_point(|p| p.group < group)
            ..pieces.partition_point(|p| p.group <= group);
        let mut columns = vec![];
        ui.fonts_mut(|fonts| {
            for p in &pieces[rows] {
                let Kind::Row { cells, .. } = &p.kind else {
                    continue;
                };
                columns.resize(cells.len().max(columns.len()), [0.; 2]);
                let mut spans = p.spans.iter().peekable();
                for ((cell, _), column) in cells.iter().zip(&mut columns) {
                    let (mut word, mut whole) = (0., 0.);
                    for (i, c) in p.text[cell.clone()].char_indices() {
                        while spans.next_if(|(end, _)| *end <= cell.start + i).is_some() {}
                        let font = p.font(spans.peek().map_or(parse::PLAIN, |s| s.1));
                        let advance = fonts.glyph_width(&font, c);
                        word = if c == ' ' { 0. } else { word + advance };
                        whole += advance;
                        // Leave room around code and for rounding.
                        column[0] = (word + 6.).max(column[0]);
                        column[1] = (whole + 6.).max(column[1]);
                    }
                }
            }
        });
        columns
    }

    // Columns get their full width if they fit. Otherwise share what is left
    // after the longest words.
    fn columns(&mut self, ui: &Ui, group: usize, width: f32) -> Vec<f32> {
        if !self.layout.columns.contains_key(&group) {
            let sizes = self.measure(ui, group);
            self.layout.columns.insert(group, sizes);
        }
        let sizes = &self.layout.columns[&group];
        let width = width - 2. * CELL * sizes.len() as f32;
        let least: f32 = sizes.iter().map(|s| s[0]).sum();
        let full: f32 = sizes.iter().map(|s| s[1]).sum();
        let share = |&[word, widest]: &[f32; 2]| {
            let text = if full <= width {
                widest
            } else if least >= width {
                word * width / least
            } else {
                word + (widest - word) * (width - least) / (full - least)
            };
            text + 2. * CELL
        };
        sizes.iter().map(share).collect()
    }

    fn body(
        &mut self,
        ui: &Ui,
        i: usize,
        origin: Pos2,
        width: f32,
        marks: &[(Range<usize>, Color32)],
    ) -> Body {
        let pages = self.pages.clone();
        let p = &pages.pieces[i];
        let target = self.layout.target.clone().filter(|(piece, _)| *piece == i);
        let target = target.map_or(0..0, |(_, range)| range);
        let layout = |range, width: f32, align: Align| {
            let mut job = p.job(range, marks, target.clone());
            job.wrap.max_width = width.max(20.);
            job.wrap.break_anywhere = matches!(p.kind, Kind::Code);
            job.halign = align;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let anchor = |left: f32, width: f32, align| match align {
            Align::Min => left,
            Align::Center => left + width / 2.,
            Align::Max => left + width,
        };
        let line = p.size().1;
        let (cells, height) = match &p.kind {
            Kind::Row { cells, .. } => {
                let columns = self.columns(ui, p.group, width);
                let mut left = origin.x;
                let mut height = line;
                let cells = cells
                    .iter()
                    .zip(columns)
                    .map(|((bytes, align), column)| {
                        let galley = layout(bytes.clone(), column - 2. * CELL, *align);
                        height = height.max(galley.size().y);
                        let x = anchor(left + CELL, column - 2. * CELL, *align);
                        let area = Rect::from_min_size(pos2(left, origin.y), vec2(column, 0.));
                        left += column;
                        Cell {
                            origin: pos2(x, origin.y),
                            area,
                            galley,
                            piece: i,
                            bytes: bytes.clone(),
                        }
                    })
                    .collect::<Vec<_>>();
                (cells, height)
            }
            Kind::Rule => (vec![], 1.),
            Kind::Image { .. } => (vec![], p.picture_size(width).unwrap().y),
            _ => {
                let pad = if matches!(p.kind, Kind::Code) {
                    14.
                } else {
                    0.
                };
                let align = if p.centered {
                    Align::Center
                } else {
                    Align::Min
                };
                let bytes = 0..p.text.len();
                let galley = layout(bytes.clone(), width - 2. * pad, align);
                let height = galley.size().y.max(line);
                let x = anchor(origin.x + pad, width - 2. * pad, align);
                let cell = Cell {
                    origin: pos2(x, origin.y),
                    area: Rect::from_min_size(origin, vec2(width, 0.)),
                    galley,
                    piece: i,
                    bytes,
                };
                (vec![cell], height)
            }
        };
        Body { cells, height }
    }

    fn height(&mut self, ui: &Ui, i: usize) -> f32 {
        if let (height, true) = self.layout.heights[i] {
            return height;
        }
        let [start, end] = self.block(i);
        let p = &self.pages.pieces[i];
        let [top, bottom] = p.padding(start, end);
        let around = p.gap + top + bottom;
        let width = self.layout.width - p.indent();
        let height = around + self.body(ui, i, Pos2::ZERO, width, &[]).height;
        self.layout.heights[i] = (height, true);
        height
    }

    // Find the first piece on screen, without leaving the document.
    fn settle(&mut self, ui: &Ui, visible: f32) {
        let count = self.pages.pieces.len();
        let (mut i, mut y) = self.layout.at;
        i = i.min(count - 1);
        for last in [false, true] {
            while y > 0. && i > 0 {
                i -= 1;
                y -= self.height(ui, i);
            }
            if i == 0 {
                y = y.min(TOP);
            }
            while y + self.height(ui, i) <= 0. && i + 1 < count {
                y += self.height(ui, i);
                i += 1;
            }
            let mut end = y;
            let mut next = i;
            while end < visible && next < count {
                end += self.height(ui, next);
                next += 1;
            }
            if last || end + BOTTOM >= visible {
                break;
            }
            y += visible - end - BOTTOM;
        }
        self.layout.at = (i, y);
    }

    // Leave the text still if the target can already be read.
    fn show_target(&mut self, ui: &Ui, visible: f32) {
        let Some(target) = self.layout.reveal.take() else {
            return;
        };
        self.settle(ui, visible);
        let p = &self.pages.pieces[target.piece];
        let (gap, width) = (p.gap, self.layout.width - p.indent());
        let body = self.body(ui, target.piece, Pos2::ZERO, width, &[]);
        let inside = body.cells.iter().find_map(|cell| {
            let end = target.byte.checked_sub(cell.bytes.start)?;
            let text = self.pages.pieces[target.piece]
                .text
                .get(cell.bytes.clone())?;
            let chars = text.get(..end)?.chars().count();
            Some(cell.galley.pos_from_cursor(text::CCursor::new(chars)).top())
        });
        let inside = gap + inside.unwrap_or(0.);
        let (mut i, mut y) = self.layout.at;
        while i < target.piece && y < visible {
            y += self.height(ui, i);
            i += 1;
        }
        let shown = i == target.piece && (0.0..visible * 0.8).contains(&(y + inside));
        if !shown {
            self.layout.at = (target.piece, visible * 0.3 - inside);
        }
    }

    fn keys(&mut self, ui: &Ui, visible: f32) -> (f32, bool) {
        let mut down = 0.;
        let mut source = false;
        let end = self.pages.pieces.len() - 1;
        ui.input(|i| {
            source = crate::keys::enter(i);
            for (key, m, _) in crate::keys::presses(i) {
                if m.alt {
                    continue;
                }
                match key {
                    Key::ArrowUp => down -= 2. * HEIGHT,
                    Key::ArrowDown => down += 2. * HEIGHT,
                    Key::PageUp => down -= visible - 2. * HEIGHT,
                    Key::PageDown => down += visible - 2. * HEIGHT,
                    Key::Space if m.shift => down -= visible - 2. * HEIGHT,
                    Key::Space => down += visible - 2. * HEIGHT,
                    Key::Home => self.layout.at = (0, TOP),
                    Key::End => self.layout.at = (end, 0.),
                    Key::Escape => self.selection = None,
                    _ => continue,
                }
                self.here = None;
            }
        });
        (down, source)
    }

    fn clipboard(&mut self, ui: &Ui) {
        if ui.input(text_menu::select_all) {
            self.select_all();
        }
        if ui.input(|i| i.events.contains(&Event::Copy))
            && let Some(text) = self.copy()
        {
            ui.copy_text(text);
        }
    }

    fn select_all(&mut self) {
        let piece = self.pages.pieces.len() - 1;
        let byte = self.pages.pieces[piece].text.len();
        self.selection = Some([Point { piece: 0, byte: 0 }, Point { piece, byte }]);
    }

    fn point(&self, cells: &[Cell], at: Pos2) -> Option<Point> {
        let distance = |c: &&Cell| c.area.distance_sq_to_pos(at);
        let cell = cells
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        let text = &self.pages.pieces[cell.piece].text[cell.bytes.clone()];
        let chars = cell.galley.cursor_from_pos(at - cell.origin).index.0;
        let byte = text
            .char_indices()
            .nth(chars)
            .map_or(text.len(), |(i, _)| i);
        Some(Point {
            piece: cell.piece,
            byte: cell.bytes.start + byte,
        })
    }

    fn link(&self, cells: &[Cell], images: &[(Rect, usize)], at: Pos2) -> Option<u32> {
        if let Some((_, i)) = images.iter().find(|(r, _)| r.contains(at))
            && let Kind::Image { link, .. } = self.pages.pieces[*i].kind
        {
            return link;
        }
        let cell = cells.iter().find(|c| c.covers(at))?;
        let point = self.point(std::slice::from_ref(cell), at)?;
        let spans = &self.pages.pieces[point.piece].spans;
        // The nearest position can be on either side of the character.
        [point.byte.checked_sub(1), Some(point.byte)]
            .into_iter()
            .flatten()
            .find_map(|byte| {
                let i = spans.partition_point(|(end, _)| *end <= byte);
                spans.get(i)?.1.link
            })
    }

    // The text right under the pointer.
    fn covered(&self, cells: &[Cell], at: Pos2) -> Option<Point> {
        let cell = cells.iter().find(|c| c.covers(at))?;
        self.point(std::slice::from_ref(cell), at)
    }

    // Paths and addresses, read as in a source file.
    fn candidates(&self, at: Point) -> Option<Candidates> {
        let text = &self.pages.pieces[at.piece].text;
        let find = |byte| links::at(text, byte, true);
        find(at.byte).or_else(|| find(at.byte.checked_sub(1)?))
    }

    fn name_at(&self, at: Point) -> Option<&str> {
        let text = &self.pages.pieces[at.piece].text;
        let name = Language::MARKDOWN.name_at(text, at.byte);
        Some(&text[name]).filter(|name| !name.is_empty())
    }

    // Where the reader clicked last, or the start of a selection within one
    // paragraph, line of code or row.
    fn caret(&self) -> Option<Point> {
        let [a, b] = self.selection?;
        (a.piece == b.piece).then_some(a.min(b))
    }

    pub fn links(&self) -> Option<Candidates> {
        self.candidates(self.caret()?)
    }

    /// The name at the caret, and its version if only one has this text.
    pub fn name(&self) -> Option<(String, Option<usize>)> {
        let at = self.caret()?;
        let name = self.name_at(at)?.to_owned();
        Some((name, self.pages.pieces[at.piece].side))
    }

    fn marks(&self, i: usize) -> Vec<(Range<usize>, Color32)> {
        let p = &self.pages.pieces[i];
        let word = DIFF[p.side.unwrap_or(1)].word;
        let mut marks: Vec<_> = p.words.iter().map(|r| (r.clone(), word)).collect();
        let hits = self.finder.marks();
        let current = self.finder.current();
        let first = hits.partition_point(|(at, _)| at.piece < i);
        for (n, (at, end)) in hits.iter().enumerate().skip(first) {
            if at.piece != i {
                break;
            }
            let ink = if current == Some(n) {
                CURRENT_MATCH
            } else {
                MATCH
            };
            marks.push((at.byte..*end, ink));
        }
        if let Some((a, b)) = self.selected()
            && (a.piece..=b.piece).contains(&i)
        {
            let start = if a.piece == i { a.byte } else { 0 };
            let end = if b.piece == i { b.byte } else { p.text.len() };
            marks.push((start..end, SELECTION));
        }
        marks
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        find: &mut Find,
        frames: &mut Frames,
        hover: &mut Option<Hover>,
        active: bool,
    ) -> Option<Action> {
        self.layout.target = match &*hover {
            Some(Hover {
                target: HoverTarget::Links((_, piece, _), _),
                link: Some(link),
                ..
            }) => Some((*piece, link.span.clone())),
            _ => None,
        };
        if self.compare && self.edits.is_empty() {
            ui.horizontal(|ui| {
                ui.set_height(31.);
                ui.add_space(10.);
                ui.label(label("Reads the same · Check Source", DIM))
                    .on_hover_text(
                        "Only the Markdown changed, such as line breaks or list numbers.",
                    );
            });
        }
        self.search(ui, icons, find);
        if self.pages.pieces.is_empty() {
            let text = if self.layout.embedded {
                "No description"
            } else {
                "Nothing to preview"
            };
            ui.centered_and_justified(|ui| ui.weak(text));
            return None;
        }
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let visible = area.height();
        let margin = if self.layout.embedded {
            MARGIN / 2.
        } else {
            2. * MARGIN
        };
        let width = (area.width() - margin).clamp(120., WIDTH).floor();
        if width != self.layout.width {
            self.layout.width = width;
            let pieces = self.pages.pieces.iter();
            self.layout.heights = pieces.map(|p| (p.estimate(width), false)).collect();
        }
        let id = ui.scope_id().with("markdown");
        let response = ui.interact(area, id, Sense::click_and_drag());
        let menu = response.secondary_clicked() || response.context_menu_opened();
        let before = self.layout.at;

        let mut action = None;
        let mut down = 0.;
        if !ui.ctx().egui_wants_keyboard_input() && !Popup::is_any_open(ui.ctx()) {
            if active {
                let (keys, source) = self.keys(ui, visible);
                down += keys;
                action = source.then_some(Action::Source);
            }
            if active || self.layout.embedded {
                self.clipboard(ui);
            }
        }
        if ui.rect_contains_pointer(area) {
            down -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        let drag = response.dragged_by(PointerButton::Primary);
        let pointer = response.interact_pointer_pos();
        if drag && let Some(at) = pointer {
            // Selecting past an edge scrolls, faster further out.
            let past = (at.y - area.bottom()).max(0.) + (at.y - area.top()).min(0.);
            if past != 0. {
                down += past.clamp(-200., 200.) * 0.2;
                ui.ctx().request_repaint();
            }
        }
        if down != 0. {
            self.layout.at.1 -= down;
            self.here = None;
        }
        self.show_target(ui, visible);
        self.settle(ui, visible);
        self.scroll_bar(ui, area, visible);
        self.updated |= before != self.layout.at;

        let left = if self.layout.embedded {
            area.left()
        } else {
            (area.center().x - width / 2.).round()
        };
        let painter = ui.painter_at(area);
        let (mut i, y) = self.layout.at;
        let mut y = area.top() + y;
        let (mut cells, mut images) = (vec![], vec![]);
        self.layout.middle = i;
        while i < self.pages.pieces.len() && y < area.bottom() {
            if y <= area.top() + visible * 0.35 {
                self.layout.middle = i;
            }
            let at = pos2(left, y);
            self.paint(
                ui,
                &painter,
                i,
                at,
                (icons, frames),
                &mut cells,
                &mut images,
            );
            y += self.height(ui, i);
            i += 1;
        }
        if active {
            frames.keep(|slot| images.iter().any(|(_, i)| *i == slot));
        }

        // The menu stays with the text it was opened on.
        let at = if response.secondary_clicked() {
            pointer
        } else if menu {
            Popup::position_of_id(ui.ctx(), Popup::default_response_id(&response))
        } else {
            response.hover_pos().filter(|_| !drag)
        };
        let link = at.and_then(|at| self.link(&cells, &images, at));
        let command = ui.input(|i| i.modifiers.command);
        let covered = at
            .filter(|_| link.is_none() && (menu || command))
            .and_then(|at| self.covered(&cells, at));
        let candidates = covered.and_then(|at| {
            let found = self.candidates(at)?;
            Some(HoverTarget::Links((0, at.piece, 0), found))
        });
        Hover::follow(hover, candidates);
        let found = hover.as_ref().and_then(|h| h.link.as_ref());
        if menu {
            let target = found.map(|l| &l.target);
            if let Some(chosen) = self.menu(ui, &response, link, target) {
                action = Some(chosen);
            }
        } else if drag {
            // Copy means this selection now, not the one in a text field.
            ui.memory_mut(|m| m.stop_text_input());
            let origin = ui.input(|i| i.pointer.press_origin());
            let start = match self.selection.filter(|_| !response.drag_started()) {
                Some([start, _]) => Some(start),
                None => origin.and_then(|at| self.point(&cells, at)),
            };
            let end = pointer.and_then(|at| self.point(&cells, at));
            self.selection = start.zip(end).map(|(a, b)| [a, b]);
            ui.ctx().request_repaint();
        } else if response.clicked() {
            if let Some(link) = link {
                action = self.open(link);
            } else if let Some(at) = covered {
                self.selection = Some([at, at]);
                action = Some(Action::Follow);
            } else {
                let at = pointer.and_then(|at| self.point(&cells, at));
                self.select_unit(at, &response, ui.input(|i| i.modifiers.shift));
            }
            ui.ctx().request_repaint();
        }
        if let Some(link) = link.filter(|_| !menu) {
            let url = &self.pages.links[link as usize];
            response
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text_at_pointer(url);
        } else if !menu
            && (found.is_some()
                || !self.layout.embedded && covered.is_some_and(|at| self.name_at(at).is_some()))
        {
            ui.set_cursor_icon(CursorIcon::PointingHand);
        } else if response.hovered() && (drag || !cells.is_empty()) {
            ui.set_cursor_icon(CursorIcon::Text);
        }
        action
    }

    fn select_unit(&mut self, at: Option<Point>, response: &Response, extend: bool) {
        use unicode_segmentation::UnicodeSegmentation;
        let Some(at) = at else { return };
        let text = &self.pages.pieces[at.piece].text;
        let range = if response.triple_clicked() {
            0..text.len()
        } else if response.double_clicked() {
            let word = text
                .unicode_word_indices()
                .find(|(i, w)| at.byte <= i + w.len());
            word.filter(|(i, _)| *i <= at.byte)
                .map_or(at.byte..at.byte, |(i, w)| i..i + w.len())
        } else {
            let start = self.selection.filter(|_| extend).map_or(at, |s| s[0]);
            self.selection = Some([start, at]);
            return;
        };
        self.selection = Some([range.start, range.end].map(|byte| Point { byte, ..at }));
    }

    fn open(&mut self, link: u32) -> Option<Action> {
        let url = self.pages.links[link as usize].clone();
        match url.strip_prefix('#') {
            Some(anchor) => {
                self.follow(anchor);
                None
            }
            None => Some(Action::Look(Candidates::exact(&url))),
        }
    }

    fn menu(
        &mut self,
        ui: &Ui,
        response: &Response,
        link: Option<u32>,
        target: Option<&links::Target>,
    ) -> Option<Action> {
        use text_menu::Action as Item;
        let chosen = text_menu::show(
            response,
            &[
                &[link.map(|_| Item::OpenLink), link.map(|_| Item::CopyLink)],
                &text_menu::link(target),
                &[self.selected().map(|_| Item::Copy), Some(Item::SelectAll)],
            ],
        )?;
        match (chosen, target) {
            (Item::CopyLink, Some(links::Target::Url(url))) => ui.copy_text(url.to_string()),
            (Item::OpenLink | Item::OpenFile | Item::ShowFolder, Some(target)) => {
                return Some(Action::Open(target.clone()));
            }
            (Item::OpenLink, None) => return self.open(link?),
            (Item::CopyLink, _) => ui.copy_text(self.pages.links[link? as usize].clone()),
            (Item::Copy, _) => ui.copy_text(self.copy()?),
            _ => self.select_all(),
        }
        None
    }

    fn scroll_bar(&mut self, ui: &mut Ui, area: Rect, visible: f32) {
        let heights = &self.layout.heights;
        let total = heights.iter().map(|h| h.0).sum::<f32>() + TOP + BOTTOM;
        let (at, y) = self.layout.at;
        let offset = heights[..at].iter().map(|h| h.0).sum::<f32>() + TOP - y;
        let paging = &mut self.layout.paging;
        let Some(top) = paging.whole(ui, area, total.into(), visible, offset.into()) else {
            return;
        };
        let mut y = TOP - top as f32;
        let mut i = 0;
        while i + 1 < heights.len() && y + heights[i].0 <= 0. {
            y += heights[i].0;
            i += 1;
        }
        self.layout.at = (i, y);
        self.here = None;
        self.settle(ui, visible);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        ui: &Ui,
        painter: &Painter,
        i: usize,
        at: Pos2,
        (icons, frames): (&Icons, &mut Frames),
        cells: &mut Vec<Cell>,
        images: &mut Vec<(Rect, usize)>,
    ) {
        let pages = self.pages.clone();
        let p = &pages.pieces[i];
        let [start, end] = self.block(i);
        let [pad, _] = p.padding(start, end);
        let width = self.layout.width;
        let full = Rect::from_min_size(at, vec2(width, self.height(ui, i)));
        let mut inner = full;
        inner.min += vec2(p.indent(), p.gap);
        let previous = i.checked_sub(1).map(|i| &pages.pieces[i]);

        if let Some(side) = p.side {
            let ink = &DIFF[side];
            let mut row = full.expand2(vec2(14., 0.));
            if previous.is_none_or(|q| q.side != p.side) {
                row.min.y += p.gap;
            }
            painter.rect_filled(row, 0, ink.line);
            let current = self
                .here
                .is_some_and(|h| h <= i && pages.pieces[h..=i].iter().all(|p| p.side.is_some()));
            row.max.x = row.min.x + if current { 5. } else { 3. };
            painter.rect_filled(row, 0, ink.sign);
        }
        let mut x = full.left();
        for (depth, edge) in p.inset.iter().enumerate() {
            if let Edge::Quote(alert) = edge {
                let joined =
                    previous.is_some_and(|q| q.inset.get(..=depth) == p.inset.get(..=depth));
                let top = if joined { full.top() } else { inner.top() };
                let bar = Rect::from_min_max(pos2(x, top), pos2(x + 3., full.bottom()));
                painter.rect_filled(bar, 0, alert.map_or(BORDER, Alert::ink));
            }
            x += edge.width();
        }

        let origin = inner.min + vec2(0., pad);
        let body = self.body(ui, i, origin, inner.width(), &self.marks(i));
        let line = p.size().1;
        match &p.kind {
            Kind::Code if p.side.is_none() => {
                let round = |on| if on { 6 } else { 0 };
                let corners = CornerRadius {
                    nw: round(start),
                    ne: round(start),
                    sw: round(end),
                    se: round(end),
                };
                painter.rect_filled(inner, corners, PANEL);
            }
            Kind::Row { header, .. } => {
                let right = body.cells.last().map_or(inner.right(), |c| c.area.right());
                let row = inner.with_max_x(right);
                let stroke = Stroke::new(1., BORDER);
                if *header && p.side.is_none() {
                    painter.rect_filled(row, 0, PANEL);
                }
                painter.hline(row.x_range(), row.top(), stroke);
                if end {
                    painter.hline(row.x_range(), row.bottom(), stroke);
                }
                painter.vline(row.right(), row.y_range(), stroke);
                for cell in &body.cells {
                    painter.vline(cell.area.left(), row.y_range(), stroke);
                }
            }
            Kind::Heading(..=2) => {
                painter.hline(inner.x_range(), inner.bottom(), Stroke::new(1., BORDER));
            }
            Kind::Rule => {
                painter.hline(inner.x_range(), inner.center().y, Stroke::new(2., BORDER));
            }
            Kind::Image { picture, .. } => {
                let size = p.picture_size(inner.width()).unwrap();
                let shift = if p.centered {
                    (inner.width() - size.x) / 2.
                } else {
                    0.
                };
                let image = Rect::from_min_size(origin + vec2(shift, 0.), size);
                self.picture(ui, painter, (i, image), picture, frames);
                images.push((image, i));
            }
            _ => (),
        }
        let edge = origin.x - 9.;
        match &p.marker {
            Some(Marker::Label(text)) => {
                let font = FontId::proportional(15.);
                let center = pos2(edge, origin.y + line / 2.);
                painter.text(center, Align2::RIGHT_CENTER, text, font, DIM);
            }
            Some(Marker::Task(done)) => {
                let center = pos2(edge - 7., origin.y + line / 2.);
                let square = Rect::from_center_size(center, Vec2::splat(15.));
                let (fill, stroke) = if *done {
                    (ACCENT, ACCENT)
                } else {
                    (FIELD, DIM)
                };
                painter.rect(square, 3, fill, Stroke::new(1., stroke), StrokeKind::Inside);
                if *done {
                    icons.paint(painter, Icon::Check, center, 12., BG);
                }
            }
            None => (),
        }
        for mut cell in body.cells {
            cell.area.min.y = full.top();
            cell.area.max.y = full.bottom();
            painter.galley(cell.origin, cell.galley.clone(), FG);
            cells.push(cell);
        }
    }

    fn picture(
        &self,
        ui: &Ui,
        painter: &Painter,
        (slot, image): (usize, Rect),
        picture: &Arc<Picture>,
        frames: &mut Frames,
    ) {
        use emath::GuiRounding;
        let ppp = ui.pixels_per_point();
        let image = image.round_to_pixels(ppp);
        // Scrolling reuses a whole picture. One much taller than the window
        // is drawn again for the part on screen.
        let crop = if image.height() > 2. * painter.clip_rect().height() {
            image.intersect(painter.clip_rect()).round_to_pixels(ppp)
        } else {
            image
        };
        if !crop.is_positive() {
            return;
        }
        let place = image.translate(-image.min.to_vec2());
        let part = crop.translate(-image.min.to_vec2());
        if let Ok(id) = frames.draw(slot, picture, place, part, ppp) {
            let whole = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
            painter.image(id, crop, whole, Color32::WHITE);
        }
    }
}
