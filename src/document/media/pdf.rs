//! A PDF as pages below each other, next to those of its other version. The
//! pages around the reader are drawn in the background, and so are those that
//! have to be compared to find out which ones changed.
mod compare;
mod encryption;
mod select;
mod text;
mod view;

use super::{
    Picture, Textures,
    difference::Difference,
    svg,
    worker::{Task, Worker},
};
use crate::{
    document::{Jump, Navigation, Side},
    format::FileInfo,
    pages::secret::Passwords,
    scroll::Paging,
    view::{Flash, Zoom},
    work::caught,
};
use anyhow::{Context, Result, ensure};
use compare::{Comparison, Finding};
use eframe::egui::{self, Vec2};
use hayro_svg::{
    RenderCache, SvgRenderSettings,
    hayro_syntax::{Pdf, page::Page},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

// Between two pages, in the units of the file.
const GAP: f32 = 12.;
// How large a page is drawn at first without a graphics card.
const EDGE: u32 = 1024;

/// The number of a page in each version, from zero.
type Pair = [Option<usize>; 2];
type Drawn = std::result::Result<Arc<Picture>, String>;

/// The versions as they were read.
struct Files([Option<Pdf>; 2]);

/// Pages near the reader, filled in by the worker.
struct Drawings {
    files: Arc<Files>,
    drawn: Mutex<HashMap<(usize, usize), Drawn>>,
    texts: Mutex<HashMap<(usize, usize), Arc<text::Page>>>,
    // None if there is nothing to compare them by.
    differences: Mutex<HashMap<[usize; 2], Option<Arc<Difference>>>>,
}

impl Files {
    fn count(&self, side: usize) -> usize {
        self.0[side].as_ref().map_or(0, |f| f.pages().len())
    }

    fn page(&self, side: usize, page: usize) -> Option<&Page<'_>> {
        self.0[side].as_ref()?.pages().get(page)
    }

    fn size(&self, side: usize, page: usize) -> Vec2 {
        let page = self.page(side, page);
        page.map_or(Vec2::ZERO, |page| page.render_dimensions().into())
    }

    fn svg<'a>(&'a self, side: usize, page: usize, cache: &RenderCache<'a>) -> Result<String> {
        let page = self.page(side, page).context("No such page")?;
        let settings = SvgRenderSettings { bg_color: [255; 4] };
        caught(|| hayro_svg::convert(page, cache, &Default::default(), &settings))
    }
}

impl Drawings {
    fn picture(&self, side: usize, page: usize) -> Option<Drawn> {
        self.drawn.lock().unwrap().get(&(side, page)).cloned()
    }

    fn text_if_known(&self, side: usize, page: usize) -> Option<Arc<text::Page>> {
        self.texts.lock().unwrap().get(&(side, page)).cloned()
    }

    // One that can't be read has nothing to select. Find says so.
    fn text(&self, side: usize, page: usize) -> Arc<text::Page> {
        self.text_if_known(side, page).unwrap_or_else(|| {
            let text = self.files.text(side, page, &Default::default());
            let text = Arc::new(text.unwrap_or_default());
            let mut texts = self.texts.lock().unwrap();
            texts.insert((side, page), text.clone());
            text
        })
    }

    fn draw(&self, textures: &Textures, side: usize, page: usize) {
        if self.picture(side, page).is_some() {
            return;
        }
        self.text(side, page);
        let svg = self.files.svg(side, page, &RenderCache::new());
        let picture = svg
            .and_then(|svg| {
                caught(|| svg::open(textures, &svg.into_bytes().into(), EDGE)).flatten()
            })
            .context("Cannot draw this page")
            .map(Arc::new)
            .map_err(|e| format!("{e:#}"));
        self.drawn.lock().unwrap().insert((side, page), picture);
    }

    fn difference(&self, pair: [usize; 2]) -> Option<Option<Arc<Difference>>> {
        self.differences.lock().unwrap().get(&pair).cloned()
    }

    fn compare(&self, pair: [usize; 2]) {
        let [Some(before), Some(after)] = [0, 1].map(|i| self.picture(i, pair[i])) else {
            return;
        };
        if self.difference(pair).is_none() {
            let difference = match (before, after) {
                (Ok(before), Ok(after)) => caught(|| svg::difference([&before, &after]))
                    .ok()
                    .flatten()
                    .map(Arc::new),
                _ => None,
            };
            self.differences.lock().unwrap().insert(pair, difference);
        }
    }
}

/// Pages that are shown next to each other.
struct Row {
    pages: Pair,
    changed: bool,
    // In the units of the file, as is the distance from the top of the first.
    size: Vec2,
    top: f64,
}

impl Row {
    // The number of the newer page, as the other one may not exist any more.
    fn number(&self) -> usize {
        self.pages[1].or(self.pages[0]).unwrap_or(0)
    }
}

/// Where the reader is.
#[derive(Clone, Copy, PartialEq)]
pub struct Place {
    pages: Pair,
    zoom: Zoom,
    scale: f32,
}

// Go to the next change from this row, or else from the start or the end.
#[derive(Clone, Copy)]
struct Search {
    from: Option<usize>,
    back: bool,
}

pub struct Preview {
    pub info: FileInfo,
    files: Arc<Files>,
    drawings: Arc<Drawings>,
    rows: Vec<Row>,
    // The largest page in each direction.
    size: Vec2,
    // As long as it isn't complete.
    comparison: Option<Comparison>,
    // Known earlier than how the pages after it belong together.
    first_change: Option<usize>,
    // The row in the middle of the window. The position is relative to it.
    row: usize,
    zoom: Zoom,
    // What the position was measured at, once the pages have been drawn.
    scale: f32,
    window: Vec2,
    // The change last gone to, as long as the reader doesn't move.
    stop: Option<usize>,
    // Waits for the comparison.
    search: Option<Search>,
    // Go to the row once the size of the window is known.
    approach: bool,
    moved: bool,
    bar: Paging,
    texts: select::Texts,
    copied: Flash,
    // The version and number of the page that the menu was opened on.
    menu: Option<(usize, usize)>,
}

impl Preview {
    pub(super) fn open(
        ctx: &egui::Context,
        files: [Option<Vec<u8>>; 2],
        info: FileInfo,
        passwords: &Passwords,
    ) -> Result<Self> {
        let mut versions = [None, None];
        for (i, (version, data)) in versions.iter_mut().zip(files).enumerate() {
            if let Some(data) = data {
                *version = Some(encryption::open(data, passwords).context(Side(i))?);
            }
        }
        let files = Arc::new(Files(versions));
        let drawings = Arc::new(Drawings {
            files: files.clone(),
            drawn: Default::default(),
            texts: Default::default(),
            differences: Default::default(),
        });
        let counts = [0, 1].map(|side| files.count(side));
        let count = counts[0].max(counts[1]);
        ensure!(count > 0, "PDF contains no pages");
        let page = |i| counts.map(|count| (i < count).then_some(i));
        let mut pages = Self {
            info,
            rows: vec![],
            size: Vec2::ZERO,
            comparison: None,
            first_change: None,
            row: 0,
            zoom: Zoom::default(),
            scale: 0.,
            window: Vec2::ZERO,
            stop: None,
            search: None,
            approach: false,
            moved: false,
            bar: Default::default(),
            texts: Default::default(),
            copied: Default::default(),
            menu: None,
            files,
            drawings,
        };
        pages.arrange((0..count).map(|i| (page(i), false)));
        if pages.compared() {
            let comparison = Comparison::start(ctx, &pages.files);
            // Most are done by then, which saves the reader a jump.
            let findings = comparison.wait(Duration::from_millis(250));
            pages.comparison = Some(comparison);
            findings.into_iter().for_each(|found| pages.learn(found));
        }
        Ok(pages)
    }

    pub fn compared(&self) -> bool {
        self.files.0.iter().all(Option::is_some)
    }

    /// The number of pages and the size of the one being read.
    pub fn facts(&self, side: usize) -> Option<(usize, Option<Vec2>)> {
        let count = self.files.count(side);
        let page = self.rows[self.row].pages[side];
        (count > 0).then(|| (count, page.map(|page| self.files.size(side, page))))
    }

    fn arrange(&mut self, pairs: impl IntoIterator<Item = (Pair, bool)>) {
        let mut top = 0.;
        let rows = pairs.into_iter().map(|(pages, changed)| {
            let sizes =
                [0, 1].map(|i| pages[i].map_or(Vec2::ZERO, |page| self.files.size(i, page)));
            let size = sizes[0].max(sizes[1]).max(Vec2::splat(1.));
            let row = Row {
                pages,
                changed,
                size,
                top,
            };
            top += f64::from(size.y + GAP);
            row
        });
        self.rows = rows.collect();
        let sizes = self.rows.iter().map(|row| row.size);
        self.size = sizes.fold(Vec2::ZERO, Vec2::max);
        let rows = self.rows.iter().map(|row| (row.pages, row.changed));
        self.texts.arrange(rows);
    }

    fn learn(&mut self, finding: Finding) {
        match finding {
            Finding::First(row) => self.first_change = Some(row),
            Finding::All(pairs) => {
                self.comparison = None;
                let here = self.rows[self.row].pages;
                self.arrange(pairs);
                // The change that the reader went to is still the first one.
                if self.stop.is_none() {
                    self.row = self.find(here);
                }
            }
        }
    }

    // The newer version may have been written while its older pages stay.
    fn find(&self, pages: Pair) -> usize {
        let last = self.rows.len() - 1;
        for side in [1, 0] {
            if let Some(page) = pages[side]
                && self.files.count(side) > 0
            {
                let found = self.rows.iter().position(|r| r.pages[side] == Some(page));
                return found.unwrap_or(last);
            }
        }
        0
    }

    // None if it isn't known yet.
    fn changed(&self, row: usize) -> Option<bool> {
        if self.comparison.is_none() {
            return Some(self.rows[row].changed);
        }
        let first = self.first_change?;
        (row <= first).then_some(row == first)
    }

    // Returns whether the search has found something.
    fn go_on(&mut self) -> bool {
        let Some(Search { from, back }) = self.search else {
            return false;
        };
        let count = self.rows.len();
        let mut rows: Box<dyn Iterator<Item = usize>> = if back {
            Box::new((0..from.unwrap_or(count).min(count)).rev())
        } else {
            Box::new(from.map_or(0, |row| row + 1)..count)
        };
        let found = rows.find(|&row| self.changed(row) != Some(false));
        drop(rows);
        if let Some(row) = found
            && self.changed(row).is_none()
        {
            return false;
        }
        self.search = None;
        if let Some(row) = found {
            self.turn(row);
            self.stop = Some(row);
        }
        found.is_some()
    }

    fn turn(&mut self, row: usize) {
        self.row = row.min(self.rows.len() - 1);
        self.stop = None;
        self.search = None;
        self.approach = true;
        self.moved = true;
    }

    pub fn take_location(&mut self) -> Option<Place> {
        std::mem::take(&mut self.moved).then(|| Place {
            pages: self.rows[self.row].pages,
            zoom: self.zoom,
            scale: self.scale,
        })
    }

    pub fn restore(&mut self, jump: Option<Jump>, saved: Option<&Place>) {
        match (jump, saved) {
            (Some(Jump::Change { back }), _) => {
                self.step_change(back, true);
            }
            (_, Some(place)) => {
                self.row = self.find(place.pages);
                (self.zoom, self.scale) = (place.zoom, place.scale);
                self.search = None;
            }
            _ => {
                self.step_change(false, true);
            }
        }
    }

    /// Draw what the window opens on, so that it doesn't start out blank.
    pub fn prepare(&self, textures: &Textures) {
        let drawings = &self.drawings;
        std::thread::scope(|scope| {
            for row in self.rows.iter().skip(self.row.saturating_sub(1)).take(3) {
                for (side, page) in row.pages.into_iter().enumerate() {
                    if let Some(page) = page {
                        scope.spawn(move || drawings.draw(textures, side, page));
                    }
                }
            }
        });
    }

    // What is missing of the rows on screen, and then of those near them.
    fn draw_ahead(&self, worker: &Worker, shown: std::ops::Range<usize>, scale: f32) {
        let near = shown.start.saturating_sub(2)..(shown.end + 2).min(self.rows.len());
        let mut pages = vec![];
        for row in &self.rows[near.clone()] {
            pages.extend((0..2).filter_map(|side| Some((side, row.pages[side]?))));
        }
        let mut drawn = self.drawings.drawn.lock().unwrap();
        drawn.retain(|page, _| pages.contains(page));
        drop(drawn);
        let mut texts = self.drawings.texts.lock().unwrap();
        texts.retain(|page, _| pages.contains(page));
        drop(texts);
        let mut differences = self.drawings.differences.lock().unwrap();
        differences.retain(|&[a, b], _| pages.contains(&(0, a)) && pages.contains(&(1, b)));
        drop(differences);

        let mut tasks: Vec<Task> = vec![];
        let others = near.filter(|row| !shown.contains(row));
        for (rows, visible) in [
            (shown.clone().collect::<Vec<_>>(), true),
            (others.collect(), false),
        ] {
            for &row in &rows {
                for (side, page) in self.rows[row].pages.into_iter().enumerate() {
                    let Some(page) = page else { continue };
                    match self.drawings.picture(side, page) {
                        Some(Ok(picture)) if visible => tasks.extend(svg::refine(&picture, scale)),
                        Some(_) => (),
                        None => {
                            let drawings = Arc::downgrade(&self.drawings);
                            tasks.push(Box::new(move |textures| {
                                if let Some(drawings) = drawings.upgrade() {
                                    drawings.draw(textures, side, page);
                                }
                            }));
                        }
                    }
                }
            }
            for row in rows {
                if self.changed(row) == Some(true)
                    && let [Some(a), Some(b)] = self.rows[row].pages
                    && self.drawings.difference([a, b]).is_none()
                {
                    let drawings = Arc::downgrade(&self.drawings);
                    tasks.push(Box::new(move |_| {
                        if let Some(drawings) = drawings.upgrade() {
                            drawings.compare([a, b]);
                        }
                    }));
                }
            }
        }
        worker.request(tasks);
    }
}

impl Navigation for Preview {
    fn has_changes(&self) -> bool {
        self.comparison.is_some() || self.rows.iter().any(|row| row.changed)
    }

    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        if !wrap && self.step_within_page(back) {
            return true;
        }
        let from = (!wrap).then_some(self.stop.unwrap_or(self.row));
        self.search = Some(Search { from, back });
        self.go_on() || self.search.is_some()
    }

    fn has_matches(&self) -> bool {
        self.texts.finder.has_matches()
    }

    fn selected_text(&self) -> Option<String> {
        self.selected_line()
    }

    fn handles_escape(&self, finding: bool) -> bool {
        !finding && self.has_selection()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each page has a square at its own position.
    fn pdf(pages: &[u32]) -> Vec<u8> {
        let kids: String = (0..pages.len())
            .map(|i| format!("{} 0 R ", i + 3))
            .collect();
        let count = pages.len();
        let mut out = format!(
            "%PDF-1.4\n1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj\n\
             2 0 obj <</Type/Pages/MediaBox[0 0 100 200]/Kids[{kids}]/Count {count}>> endobj\n"
        );
        for (i, x) in pages.iter().enumerate() {
            let (page, content) = (i + 3, i + 3 + count);
            let draw = format!("{x} 10 20 20 re f");
            out += &format!(
                "{page} 0 obj <</Type/Page/Parent 2 0 R/Contents {content} 0 R>> endobj\n\
                 {content} 0 obj <</Length {}>> stream\n{draw}\nendstream endobj\n",
                draw.len()
            );
        }
        (out + "trailer <</Root 1 0 R>>\n").into_bytes()
    }

    fn open(before: &[u32], after: &[u32]) -> Preview {
        let files = [before, after].map(|pages| (!pages.is_empty()).then(|| pdf(pages)));
        let (ctx, info) = Default::default();
        let mut pages = Preview::open(&ctx, files, info, &Passwords::default()).unwrap();
        while let Some(comparison) = &pages.comparison {
            let found = comparison.wait(Duration::from_millis(50));
            found.into_iter().for_each(|found| pages.learn(found));
        }
        pages.restore(None, None);
        pages
    }

    #[test]
    fn opens_on_the_first_changed_page_and_steps_to_the_others() {
        // The third page is new, the last one changed.
        let mut pages = open(&[1, 2, 3, 4, 5], &[1, 2, 9, 3, 4, 6]);
        assert_eq!(pages.rows[pages.row].pages, [None, Some(2)]);
        assert!(pages.step_change(false, false));
        assert_eq!(pages.rows[pages.row].pages, [Some(4), Some(5)]);
        assert!(!pages.step_change(false, false));
        assert!(pages.step_change(true, false));
        assert_eq!(pages.row, 2);
        assert!(!pages.step_change(true, false));
        pages.restore(Some(Jump::Change { back: true }), None);
        assert_eq!(pages.row, 5);

        let same = open(&[1, 2], &[1, 2]);
        assert!((same.row, same.has_changes()) == (0, false));
        assert!(!open(&[], &[1, 2]).has_changes());
    }

    #[test]
    fn scrolling_moves_through_the_pages_and_stays_there_in_another_version() {
        let mut pages = open(&[], &[1, 2, 3, 4]);
        let window = Vec2::new(150., 150.);
        pages.zoom.scale = Some(1.);
        // The page is taller than the window. Going there shows its top.
        pages.turn(0);
        pages.settle(window, 1., 1.);
        let top = 25. + crate::view::images::MARGIN;
        assert_eq!((pages.row, pages.zoom.pan.y), (0, top));
        pages.zoom.pan.y -= 212.;
        pages.settle(window, 1., 1.);
        assert_eq!((pages.row, pages.zoom.pan.y), (1, top));
        pages.moved = true;
        let place = pages.take_location().unwrap();

        let mut other = open(&[1, 9, 2], &[1, 2]);
        other.restore(None, Some(&place));
        assert_eq!(other.rows[other.row].pages, [Some(2), Some(1)]);
        other.settle(window, 1., 1.);
        assert!(other.zoom == place.zoom);

        pages.zoom.pan.y -= 1e6;
        pages.settle(window, 1., 1.);
        assert_eq!((pages.row, pages.zoom.pan.y), (3, -top));
    }
}
