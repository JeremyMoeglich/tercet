use crate::{
    document::Text,
    pages::ROWS,
    selection::PageMove,
    theme::{ACCENT, DIM},
    view::HEIGHT,
};
use eframe::egui::{Color32, CursorIcon, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::{collections::VecDeque, sync::Arc};

// Only the thumb uses file-wide coordinates. Keep wheel deltas and row
// geometry local so a single pixel still moves the view past 2^24 pixels.
#[derive(Clone, Copy, Debug)]
pub enum Position {
    Caret(PageMove),
    Pixels(f32),
    Fraction(f64),
}

#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub page: usize,
    pub position: Position,
}

impl Target {
    pub fn adjacent(page: usize, count: usize, movement: PageMove) -> Option<Self> {
        let page = page.checked_add_signed(if movement.bottom { -1 } else { 1 })?;
        (page < count).then_some(Self {
            page,
            position: Position::Caret(movement),
        })
    }
}
#[derive(Default)]
pub struct Paging {
    pub neighbors: [Option<Arc<Text>>; 2],
    pub target: Option<Target>,
    pub landing: Option<Position>,
    pub motions: VecDeque<(Key, Modifiers)>,
    grab: Option<f32>,
}

#[derive(Clone, Copy)]
pub struct Extent {
    pub page: usize,
    pub count: usize,
    pub tail_rows: usize,
    pub height: f32,
    pub visible: f32,
    pub previous: Option<f32>,
}

impl Extent {
    fn content(self) -> f32 {
        if self.count == 1 {
            self.height
        } else {
            ((self.count - 1) as f32 * ROWS as f32 + self.tail_rows as f32) * HEIGHT
        }
    }

    // Let the last visual row reach the top. The space after it belongs
    // only to the scroll track, never to a page or the document's rows.
    fn total(self) -> f32 {
        self.content() + (self.visible - HEIGHT).max(0.)
    }

    pub fn overview(self, track: Rect, preview: bool) -> (Rect, Rect) {
        // Cap short files at three pixels per row. Leave the space below
        // the code blank while the viewport can still travel through it.
        let scale = track.height() / self.total();
        let scale = if preview {
            scale.min(3. / HEIGHT)
        } else {
            scale
        };
        let rect = |height| Rect::from_min_size(track.min, vec2(track.width(), height * scale));
        (rect(self.total()), rect(self.content()))
    }

    fn range(self) -> f64 {
        if self.count == 1 {
            return 1.;
        }
        (self.count - 1) as f64 + self.tail_rows.saturating_sub(1) as f64 / ROWS as f64
    }

    fn span(self) -> f64 {
        (self.range() - self.page as f64).clamp(0., 1.)
    }

    fn limit(self) -> f32 {
        if self.page + 1 == self.count {
            (self.height - HEIGHT).max(0.)
        } else {
            self.height
        }
    }

    fn progress(self, y: f32) -> f64 {
        if y < 0. {
            let prev = self.previous.unwrap_or(ROWS as f32 * HEIGHT);
            return ((self.page as f64 + f64::from(y / prev)) / self.range()).clamp(0., 1.);
        }
        if self.limit() <= 0. {
            return 1.;
        }
        let within = f64::from(y) / f64::from(self.limit());
        ((self.page as f64 + self.span() * within) / self.range()).clamp(0., 1.)
    }

    // A click is a location in the file, independent of the minimum thumb
    // size. Dragging the existing viewport keeps the pointer's grab point.
    fn centered(self, fraction: f64) -> f64 {
        let total = f64::from(self.total());
        let visible = f64::from(self.visible);
        ((fraction * total - 0.5 * visible) / (total - visible).max(1.)).clamp(0., 1.)
    }

    fn seek(self, progress: f64) -> Target {
        // The last diff or wrapped line may occupy more display rows than
        // the sparse index suggests. Always resolve the end from real rows.
        if progress >= 1. {
            return Target {
                page: self.count - 1,
                position: Position::Fraction(1.),
            };
        }
        let p = progress.max(0.) * self.range();
        let page = p as usize;
        let span = Self { page, ..self }.span();
        Target {
            page,
            position: Position::Fraction((p - page as f64) / span),
        }
    }

    pub fn offset(self, position: Position) -> f32 {
        match position {
            Position::Caret(movement) if movement.bottom => self.height - self.visible,
            Position::Caret(_) => 0.,
            Position::Pixels(y) => y,
            Position::Fraction(f) => (f * f64::from(self.limit())) as f32,
        }
    }

    // Retain the overshoot at a seam, including fractional trackpad motion.
    fn advance(self, y: f32) -> (f32, Option<Target>) {
        let y = if self.page == 0 { y.max(0.) } else { y };
        // A short last page can still show the preceding page above it.
        // Keep the caret on this page when Ctrl+End lands at its bottom.
        if y < (self.height - self.visible).min(0.) {
            let prev = self.previous.unwrap_or(ROWS as f32 * HEIGHT);
            return (
                y.max(-prev),
                Some(Target {
                    page: self.page - 1,
                    position: Position::Pixels((prev + y).max(0.)),
                }),
            );
        }
        if y >= self.height && self.page + 1 < self.count {
            return (
                self.height,
                Some(Target {
                    page: self.page + 1,
                    position: Position::Pixels(y - self.height),
                }),
            );
        }
        (y.min(self.limit()), None)
    }
}

impl Paging {
    pub fn arrive(&mut self, page: usize) {
        self.landing = self
            .target
            .take_if(|target| target.page == page || target.page == usize::MAX)
            .map(|target| target.position);
    }
    pub fn scroll(&mut self, extent: Extent, origin: f32, y: f32) -> f32 {
        // Restoring a line near the start of this page can leave some of
        // the previous page visible. Keep the caret's page active until
        // the user actually scrolls back across the seam.
        if extent.page > 0 && origin <= y && y < 0. && y > -extent.visible {
            return y;
        }
        let (y, target) = extent.advance(y);
        if self.target.is_none() {
            self.target = target;
        }
        y
    }

    /// A bar for content without pages. Returns where a drag moves its top.
    pub fn whole(
        &mut self,
        ui: &mut Ui,
        area: Rect,
        total: f64,
        visible: f32,
        y: f64,
    ) -> Option<f64> {
        let room = total - f64::from(visible);
        if room <= 0. {
            return None;
        }
        let extent = Extent {
            page: 0,
            count: 1,
            tail_rows: 0,
            height: room as f32 + HEIGHT,
            visible,
            previous: None,
        };
        let track = Rect::from_min_max(pos2(area.right() - 13., area.top()), area.max);
        self.bar(ui, track, None, extent, y as f32);
        match self.target.take()?.position {
            Position::Fraction(fraction) => Some(fraction * room),
            _ => None,
        }
    }

    pub fn bar(&mut self, ui: &mut Ui, track: Rect, map: Option<Rect>, extent: Extent, y: f32) {
        let len = map.unwrap_or(track).height();
        if len <= 0. || extent.visible >= extent.total() {
            self.grab = None;
            return;
        }
        let total_height = extent.total();
        let size = (len * extent.visible / total_height).max(24.).min(len);
        let travel = len - size;
        let response = ui.interact(
            track,
            ui.scope_id().with("file scroll"),
            Sense::click_and_drag(),
        );
        let mut progress = match self.target {
            Some(Target {
                page,
                position: Position::Fraction(f),
            }) => (page as f64 + f * Extent { page, ..extent }.span()) / extent.range(),
            _ => extent.progress(y),
        };
        let dragging =
            response.is_pointer_button_down_on() || response.clicked() || response.drag_stopped();
        if dragging
            && travel > 0.
            && let Some(ptr) = response.interact_pointer_pos()
        {
            let grab = *self.grab.get_or_insert_with(|| {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(ptr);
                let grab = origin.y - track.top() - progress as f32 * travel;
                if (0.0..=size).contains(&grab) {
                    grab
                } else {
                    let local = origin.y - track.top();
                    local - extent.centered(f64::from(local / len)) as f32 * travel
                }
            });
            let local = ptr.y - track.top();
            progress = if local <= 1. {
                0.
            } else if local >= len - 1. {
                1.
            } else {
                (f64::from(local - grab) / f64::from(travel)).clamp(0., 1.)
            };
            self.target = Some(extent.seek(progress));
            ui.ctx().request_repaint();
        }
        if !response.is_pointer_button_down_on() {
            self.grab = None;
        }
        let hover = response.hovered() || dragging;
        if !hover && y <= 0. && extent.content() <= extent.visible {
            return;
        }
        if map.is_some() {
            let frame = Rect::from_min_size(
                pos2(track.left(), track.top() + travel * progress as f32),
                vec2(track.width(), size),
            );
            response.on_hover_and_drag_cursor(if dragging {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            });
            let ink = if hover { 58 } else { 31 };
            let painter = ui.painter();
            painter.rect_filled(
                frame,
                0,
                Color32::from_rgba_unmultiplied(189, 177, 251, ink),
            );
            for y in [frame.top(), frame.bottom()] {
                painter.hline(
                    frame.x_range(),
                    y,
                    Stroke::new(1., ACCENT.gamma_multiply(if hover { 0.85 } else { 0.42 })),
                );
            }
            painter.rect_filled(Rect::from_min_size(frame.min, vec2(2., size)), 0, ACCENT);
            return;
        }
        let width = if hover { 9. } else { 5. };
        let thumb = Rect::from_min_size(
            pos2(
                track.right() - width - 2.,
                track.top() + travel * progress as f32,
            ),
            vec2(width, size),
        );
        ui.painter().rect_filled(
            thumb,
            4.,
            DIM.gamma_multiply(if hover { 0.95 } else { 0.55 }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(page: usize, total: usize) -> Extent {
        Extent {
            page,
            count: total.div_ceil(ROWS),
            tail_rows: (total - 1) % ROWS + 1,
            height: (total - page * ROWS).min(ROWS) as f32 * HEIGHT,
            visible: 34. * HEIGHT,
            previous: (page > 0).then_some(ROWS as f32 * HEIGHT),
        }
    }

    #[test]
    fn overscroll_stops_at_the_last_row_even_for_short_files() {
        assert_eq!(extent(0, 1).advance(100.).0, 0.);
        let file = extent(0, 12);
        assert_eq!(file.advance(100.).0, 100.);
        assert_eq!(file.advance(1e6).0, 11. * HEIGHT);
        assert_eq!(file.advance(-10.).0, 0.);
        let track = Rect::from_min_size(pos2(0., 0.), vec2(100., file.visible));
        let (rail, code) = file.overview(track, true);
        assert_eq!(code.height(), 12. * 3.);
        assert_eq!(rail.height() - code.height(), 33. * 3.);
        assert_eq!(file.progress(11. * HEIGHT), 1.);
    }

    #[test]
    fn one_page_uses_rendered_height_and_centers_clicks() {
        let mut file = extent(0, 12);
        file.height = HEIGHT * 200.;
        for line in [34., 100., 152., 199.] {
            let fraction = line * f64::from(HEIGHT) / f64::from(file.total());
            let target = file.seek(file.centered(fraction));
            assert_eq!(target.page, 0);
            assert_eq!(
                file.offset(target.position),
                line as f32 * HEIGHT - file.visible * 0.5
            );
        }
        let huge = extent(0, 10_000_000);
        let hit =
            huge.seek(huge.centered(1_250_000. * f64::from(HEIGHT) / f64::from(huge.total())));
        assert_eq!(hit.page, (1_250_000 - 17) / ROWS);
    }

    #[test]
    fn drag_round_trips_for_short_tails_and_large_files() {
        for total in [ROWS + 1, ROWS + 34, 70000, (1 << 29) + 1] {
            let start = extent(0, total);
            for step in 0..=1000 {
                let fraction = step as f64 / 1000.;
                let target = start.seek(fraction);
                let here = extent(target.page, total);
                let y = here.offset(target.position);
                let pixel = (target.page * ROWS) as f64 * HEIGHT as f64 + y as f64;
                assert!((pixel - (total - 1) as f64 * HEIGHT as f64 * fraction).abs() < 0.01);
                assert!((here.progress(y) - fraction).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn restored_page_can_show_previous_rows_without_turning_back() {
        let file = extent(1, ROWS * 3);
        let mut paging = Paging::default();
        let start = -8. * HEIGHT;
        assert_eq!(paging.scroll(file, start, start), start);
        assert_eq!(paging.scroll(file, start, -HEIGHT), -HEIGHT);
        assert!(paging.target.is_none());
        paging.scroll(file, -HEIGHT, -HEIGHT - 1.);
        assert_eq!(paging.target.unwrap().page, 0);
    }

    #[test]
    fn wheel_crosses_seams_in_both_directions_without_wrapping() {
        let total = 1 << 29;
        let page = 260_000;
        let a = extent(page, total);
        let b = extent(page + 1, total);
        let (_, forward) = a.advance(a.height + 3.25);
        let forward = forward.unwrap();
        assert_eq!(forward.page, page + 1);
        assert_eq!(b.offset(forward.position), 3.25);
        let (_, back) = b.advance(-2.75);
        let back = back.unwrap();
        assert_eq!(back.page, page);
        assert_eq!(a.offset(back.position), a.height - 2.75);
        assert!(a.progress(a.height - 0.25) < b.progress(0.));
        assert_eq!(a.progress(a.height), b.progress(0.));
    }

    #[test]
    fn dragging_to_end_uses_rendered_height_even_for_segmented_lines() {
        let start = extent(0, ROWS + 1);
        let target = start.seek(1.);
        assert_eq!(target.page, 1);
        let last = Extent {
            height: HEIGHT * 120.,
            ..extent(1, ROWS + 1)
        };
        assert_eq!(last.offset(target.position), last.height - HEIGHT);
        assert_eq!(
            last.offset(Position::Caret(PageMove::edge(true, false))),
            last.height - last.visible
        );
    }

    #[test]
    fn one_row_tail_allows_overscroll_only_after_the_seam() {
        let total = ROWS + 1;
        let a = extent(0, total);
        let b = extent(1, total);
        let (y, target) = a.advance(a.height + 5.);
        assert_eq!(y, a.height);
        let target = target.unwrap();
        assert_eq!(target.page, 1);
        assert_eq!(b.advance(b.offset(target.position)).0, 0.);
        assert_eq!(a.progress(y), b.progress(0.));
        assert_eq!(b.progress(0.), 1.);
        let bottom = b.offset(Position::Caret(PageMove::edge(true, false)));
        assert!(b.advance(bottom).1.is_none());
        assert_eq!(b.progress(bottom), a.progress(a.height + bottom));
        let back = b.advance(bottom - 1.).1.unwrap();
        assert_eq!(a.offset(back.position), a.height + bottom - 1.);
    }
}
