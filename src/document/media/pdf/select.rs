//! Selecting and finding text in the pages.
use super::{Files, Pair, Preview, text};
use crate::{
    find::{self, Find, Finder, Pattern},
    icons::Icons,
    view::images::Panes,
    work::Work,
};
use anyhow::Result;
use eframe::egui::*;
use std::{ops::Range, sync::Arc};

// Thin enough for the letters below it.
const SELECTED: Color32 = Color32::from_rgba_premultiplied(32, 28, 82, 82);
const FOUND: Color32 = Color32::from_rgba_premultiplied(76, 60, 0, 76);
const CURRENT: Color32 = Color32::from_rgba_premultiplied(108, 54, 0, 108);

/// A place in the text of a page.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Spot {
    page: usize,
    // All of the page if there is less.
    at: usize,
}

/// Part of the text of one version.
#[derive(Clone, Copy)]
pub struct Selection {
    side: usize,
    anchor: Spot,
    head: Spot,
}

impl Selection {
    fn all(side: usize, pages: usize) -> Self {
        let head = Spot {
            page: pages.saturating_sub(1),
            at: usize::MAX,
        };
        let anchor = Spot { page: 0, at: 0 };
        Self { side, anchor, head }
    }

    fn ends(&self) -> [Spot; 2] {
        [self.anchor.min(self.head), self.anchor.max(self.head)]
    }

    fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// What of this page is selected.
    fn part(&self, side: usize, page: usize, text: &str) -> Option<Range<usize>> {
        let [start, end] = self.ends();
        if side != self.side || !(start.page..=end.page).contains(&page) {
            return None;
        }
        let from = if page == start.page { start.at } else { 0 };
        let to = if page == end.page { end.at } else { usize::MAX };
        let part = from.min(text.len())..to.min(text.len());
        (!part.is_empty()).then_some(part)
    }

    fn text(&self, files: &Files, cancel: &dyn Fn() -> bool) -> Result<String> {
        let [start, end] = self.ends();
        let cache = text::Cache::default();
        let mut all = String::new();
        for page in start.page..=end.page {
            anyhow::ensure!(!cancel(), "Cancelled");
            let text = files.text(self.side, page, &cache)?.text;
            if page > start.page && !all.is_empty() {
                all.push('\n');
            }
            if let Some(part) = self.part(self.side, page, &text) {
                all.push_str(&text[part]);
            }
        }
        Ok(all)
    }
}

/// A page to search, in reading order.
#[derive(Clone, Copy)]
struct Place {
    row: usize,
    side: usize,
    page: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    place: usize,
    start: usize,
    end: usize,
}

#[derive(Default)]
pub struct Texts {
    pub selection: Option<Selection>,
    // The reader holds the button since a letter.
    selecting: bool,
    copying: Work<Result<String, String>>,
    pub finder: Finder<Match>,
    places: Arc<[Place]>,
}

impl Texts {
    /// The pages belong together in another way.
    pub fn arrange(&mut self, rows: impl Iterator<Item = (Pair, bool)>) {
        let places = rows.enumerate().flat_map(|(row, (pages, changed))| {
            // What is the same in both versions is found once.
            let old = pages[0].filter(|_| changed || pages[1].is_none());
            [(0, old), (1, pages[1])]
                .into_iter()
                .filter_map(move |(side, page)| page.map(|page| Place { row, side, page }))
        });
        self.places = places.collect();
        self.finder.refresh();
    }

    fn place(&self, row: usize, side: usize) -> Option<usize> {
        let first = self.places.partition_point(|place| place.row < row);
        let here = self.places[first..].iter().take_while(|p| p.row == row);
        let at = here.into_iter().position(|place| place.side == side)?;
        Some(first + at)
    }

    /// The text that was asked for, once it is there.
    pub fn copied(&mut self) -> Option<Result<String, String>> {
        if let Some(error) = self.copying.error() {
            let error = error.to_owned();
            self.copying = Work::Empty;
            return Some(Err(error));
        }
        self.copying.take()
    }
}

fn scan(
    files: &Arc<Files>,
    places: &Arc<[Place]>,
    ctx: &Context,
    pattern: &Pattern,
    from: Match,
) -> Work<find::Found<Vec<Match>>> {
    let (files, places) = (files.clone(), places.clone());
    find::scan::<Vec<Match>>(ctx, pattern, move |found, re, slice| {
        // Reading the pages is for a worker.
        if slice.pause(true) {
            return false;
        }
        let cache = text::Cache::default();
        let mut failed = vec![];
        let mut empty = true;
        for (i, place) in places.iter().enumerate() {
            if slice.pause(false) {
                return false;
            }
            let text = match files.text(place.side, place.page, &cache) {
                Ok(page) => page.text,
                Err(error) => {
                    failed.push(format!("{error:#}"));
                    continue;
                }
            };
            empty &= text.is_empty();
            // A phrase goes on in the next line. Both take one byte.
            let text = text.replace('\n', " ");
            let matches = re.find_iter(&text).filter(|found| !found.is_empty());
            found.hits.extend(matches.map(|found| Match {
                place: i,
                start: found.start(),
                end: found.end(),
            }));
        }
        found.partly = if !failed.is_empty() {
            Some(failed.join("\n"))
        } else if empty {
            Some("These pages are pictures. There is no text in them to find".into())
        } else {
            None
        };
        found.first = found.hits.partition_point(|hit| *hit < from);
        found.ahead = found.hits.get(found.first) != Some(&from);
        true
    })
}

impl Preview {
    /// The bar to find text with, which also goes to what was found.
    pub(super) fn search(&mut self, ui: &mut Ui, icons: &Icons, find: &mut Find) {
        let here = Match {
            place: self
                .texts
                .places
                .partition_point(|place| place.row < self.row),
            ..Default::default()
        };
        let (files, places) = (&self.files, &self.texts.places);
        let scan = |ctx: &Context, pattern: &Pattern, from| scan(files, places, ctx, pattern, from);
        let hint = "Find in the pages";
        let found = self.texts.finder.show(ui, icons, find, hint, here, scan);
        if let Some(found) = found {
            self.reveal(found);
        }
    }

    fn reveal(&mut self, found: Match) {
        let Place { row, side, page } = self.texts.places[found.place];
        let text = self.drawings.text(side, page);
        let areas = text.areas(found.start..found.end);
        let Some(area) = areas.first().map(|area| Rect::from_points(area)) else {
            return;
        };
        let area = area.translate((self.rows[row].size - self.files.size(side, page)) / 2.);
        self.go_to(row, &area);
    }

    /// The letter at this point, or on any page of this version the closest.
    fn letter(
        &self,
        panes: &Panes,
        at: Pos2,
        side: Option<usize>,
        ppp: f32,
    ) -> Option<(usize, usize, Arc<text::Page>, Pos2)> {
        if self.scale <= 0. {
            return None;
        }
        let only = side;
        let all = self.shown(self.window, self.scale);
        let all = all.flat_map(|row| [(row, 0), (row, 1)]);
        let pages = all.filter_map(|(row, side)| {
            let page = self.rows[row].pages[side]?;
            let here = only.map_or_else(|| panes.clip(side).contains(at), |only| side == only);
            here.then(|| (side, page, self.place(panes, row, side, page, ppp)))
        });
        let away = |image: &Rect| image.distance_sq_to_pos(at);
        let (side, page, image) = pages.min_by(|a, b| away(&a.2).total_cmp(&away(&b.2)))?;
        let text = self.drawings.text_if_known(side, page)?;
        let point = ((at - image.min) / self.scale).to_pos2();
        let fits = only.is_some() || image.contains(at) && text.touches(point);
        fits.then_some((side, page, text, point))
    }

    /// Returns whether the pointer is for the text and not for the page.
    pub(super) fn select(&mut self, ui: &Ui, response: &Response, panes: &Panes, ppp: f32) -> bool {
        let (pointer, origin, shift) = ui.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.press_origin(),
                i.modifiers.shift,
            )
        });
        if response.drag_started_by(PointerButton::Primary)
            && let Some((side, page, text, point)) =
                origin.and_then(|at| self.letter(panes, at, None, ppp))
        {
            let at = text.caret(point);
            let spot = Spot { page, at };
            self.texts.selecting = true;
            if !shift || self.texts.selection.is_none_or(|old| old.side != side) {
                self.texts.selection = Some(Selection {
                    side,
                    anchor: spot,
                    head: spot,
                });
            }
        }
        self.texts.selecting &= response.dragged_by(PointerButton::Primary);
        if self.texts.selecting {
            if let Some(at) = pointer {
                self.extend(panes, at, ppp);
                // Beyond the window, the pages come after the pointer.
                let over = at - at.clamp(response.rect.min, response.rect.max);
                if over != Vec2::ZERO {
                    self.zoom.pan -= over * 10. * ui.input(|i| i.stable_dt).min(0.1);
                    ui.ctx().request_repaint();
                }
            }
            return true;
        }
        let Some(at) = response.hover_pos() else {
            return false;
        };
        let letter = self.letter(panes, at, None, ppp);
        if response.clicked() {
            let range = letter.as_ref().and_then(|(.., text, point)| {
                if response.triple_clicked() {
                    Some(text.line(*point))
                } else if response.double_clicked() {
                    Some(text.word(*point))
                } else {
                    None
                }
            });
            if let (Some(range), Some((side, page, ..))) = (range, &letter) {
                let [anchor, head] = [range.start, range.end].map(|at| Spot { page: *page, at });
                self.texts.selection = Some(Selection {
                    side: *side,
                    anchor,
                    head,
                });
            } else if shift && self.texts.selection.is_some() {
                self.extend(panes, at, ppp);
            } else {
                self.texts.selection = None;
            }
        }
        letter.is_some()
    }

    fn extend(&mut self, panes: &Panes, at: Pos2, ppp: f32) {
        let Some(side) = self.texts.selection.map(|selection| selection.side) else {
            return;
        };
        if let Some((_, page, text, point)) = self.letter(panes, at, Some(side), ppp)
            && let Some(selection) = &mut self.texts.selection
        {
            let at = text.caret(point);
            selection.head = Spot { page, at };
        }
    }

    pub(super) fn select_all(&mut self, side: usize) {
        self.texts.selection = Some(Selection::all(side, self.files.count(side)));
    }

    pub(super) fn has_selection(&self) -> bool {
        self.texts.selection.is_some_and(|all| !all.is_empty())
    }

    /// It can take a moment to read all pages.
    pub(super) fn copy_text(&mut self, ctx: &Context) {
        if let Some(selection) = self.texts.selection {
            let files = self.files.clone();
            self.texts.copying = Work::background(ctx, move |cancel| {
                selection.text(&files, cancel).map_err(|e| format!("{e:#}"))
            });
        }
    }

    /// What Find starts with, which is never more than a line.
    pub(super) fn selected_line(&self) -> Option<String> {
        let selection = self.texts.selection?;
        let [start, end] = selection.ends();
        let text = self.drawings.text_if_known(selection.side, start.page)?;
        let part = selection.part(selection.side, start.page, &text.text)?;
        let line = &text.text[part];
        (start.page == end.page && !line.contains('\n')).then(|| line.to_owned())
    }

    /// What is selected and what was found on a page.
    pub(super) fn paint_text(
        &self,
        painter: &Painter,
        row: usize,
        side: usize,
        page: usize,
        image: Rect,
    ) {
        let Some(text) = self.drawings.text_if_known(side, page) else {
            return;
        };
        let paint = |part: Range<usize>, color| {
            for area in text.areas(part) {
                let points = area.map(|point| image.min + point.to_vec2() * self.scale);
                painter.add(Shape::convex_polygon(points.into(), color, Stroke::NONE));
            }
        };
        let marks = self.texts.finder.marks();
        if let Some(place) = self.texts.place(row, side) {
            let first = marks.partition_point(|hit| hit.place < place);
            let last = marks.partition_point(|hit| hit.place <= place);
            for (i, hit) in marks.iter().enumerate().take(last).skip(first) {
                let current = self.texts.finder.current() == Some(i);
                paint(hit.start..hit.end, if current { CURRENT } else { FOUND });
            }
        }
        let selected = self.texts.selection;
        if let Some(part) = selected.and_then(|all| all.part(side, page, &text.text)) {
            paint(part, SELECTED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Navigation, pages::secret::Passwords};

    fn open(pages: [&[&str]; 2]) -> Preview {
        let files = pages.map(|pages| {
            let draw = |text: &&str| format!("BT /F1 20 Tf 20 150 Td {text} ET");
            let pages: Vec<_> = pages.iter().map(draw).collect();
            let pages: Vec<_> = pages.iter().map(String::as_str).collect();
            (!pages.is_empty()).then(|| text::tests::document(&pages))
        });
        let (ctx, info) = Default::default();
        let mut pages = Preview::open(&ctx, files, info, &Passwords::default()).unwrap();
        while let Some(comparison) = &pages.comparison {
            let found = comparison.wait(std::time::Duration::from_millis(50));
            found.into_iter().for_each(|found| pages.learn(found));
        }
        pages
    }

    fn found(pages: &Preview, query: &str) -> find::Found<Vec<Match>> {
        let pattern = Pattern {
            query: query.into(),
            ..Default::default()
        };
        let places = &pages.texts.places;
        let from = Match::default();
        let mut work = scan(&pages.files, places, &Context::default(), &pattern, from);
        loop {
            if let Some(found) = work.take() {
                return found;
            }
            assert_eq!(work.error(), None);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn a_selection_goes_over_pages_in_either_direction() {
        let mut pages = open([&[], &["(first) Tj", "(all) Tj", "(last) Tj"]]);
        let [start, end] = [(0, 2), (2, 2)].map(|(page, at)| Spot { page, at });
        for (anchor, head) in [(start, end), (end, start)] {
            let selection = Selection {
                side: 1,
                anchor,
                head,
            };
            let text = selection.text(&pages.files, &|| false).unwrap();
            assert_eq!(text, "rst\nall\nla");
        }
        pages.select_all(1);
        let all = pages.texts.selection.unwrap();
        assert_eq!(
            all.text(&pages.files, &|| false).unwrap(),
            "first\nall\nlast"
        );
        assert!(pages.handles_escape(false) && !pages.handles_escape(true));
        assert_eq!(pages.selected_text(), None);
    }

    #[test]
    fn dragging_selects_text_and_moves_the_page_anywhere_else() {
        let mut pages = open([&[], &["(Two words) Tj 0 -24 Td (below) Tj"]]);
        let ctx = Context::default();
        let window = Rect::from_min_size(Pos2::ZERO, vec2(400., 200.));
        let mut frame = |events| {
            let input = RawInput {
                screen_rect: Some(window),
                events,
                ..Default::default()
            };
            let mut pan = Vec2::ZERO;
            ctx.run_ui(input, |ui| {
                let panes = Panes::new(window, false, &Default::default());
                pages.zoom.scale = Some(1.);
                pages.settle(window.size(), 1., 1.);
                pages.drawings.text(1, 0);
                let id = ui.scope_id().with("pages");
                let response = ui.interact(window, id, Sense::click_and_drag());
                if !pages.select(ui, &response, &panes, 1.) && response.dragged() {
                    pan += response.drag_delta();
                }
            })
            .drop_without_applying_deltas();
            (pages.selected_line(), pan != Vec2::ZERO)
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![]);
        for (from, to, expected) in [
            (pos2(62., 45.), pos2(380., 45.), (Some("words"), false)),
            (pos2(300., 150.), pos2(320., 150.), (None, true)),
        ] {
            frame(vec![Event::PointerMoved(from)]);
            frame(vec![button(from, true)]);
            let (text, moved) = frame(vec![Event::PointerMoved(to)]);
            assert_eq!((text.as_deref(), moved), expected);
            frame(vec![button(to, false)]);
            // A click lets go of it.
            frame(vec![button(from, true)]);
            assert_eq!(frame(vec![button(from, false)]).0, None);
        }
    }

    #[test]
    fn finds_over_lines_and_what_is_the_same_only_once() {
        let same = "(two) Tj 0 -24 Td (lines) Tj";
        let pages = open([&[same, "(old lines) Tj"], &[same, "(new lines, lines) Tj"]]);
        assert_eq!(found(&pages, "two lines").hits.len(), 1);
        let hits = found(&pages, "lines").hits;
        let sides = hits.iter().map(|hit| pages.texts.places[hit.place].side);
        assert_eq!(sides.collect::<Vec<_>>(), [1, 0, 1, 1]);
        assert!(found(&pages, "lines").partly.is_none());
        let picture = open([&[], &["() Tj"]]);
        assert!(found(&picture, "x").partly.is_some());
    }
}
