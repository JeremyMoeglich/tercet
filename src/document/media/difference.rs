//! Where two pictures of the same size differ, as a few rectangles.
use super::{Bitmap, Cancel, frame::read};
use eframe::{
    egui::{Rect, Vec2, pos2, vec2},
    egui_wgpu::RenderState,
};

// A lossy format scatters errors around everything that it encodes again. They
// average out over a few pixels, while a change of color doesn't. Tried on
// AVIF screenshots of a renderer.
const TILE: usize = 4;
const SHIFT: i32 = 6;
const PEAK: u8 = 48;

const PLACES: usize = 12;

pub struct Difference {
    /// In pixels of the file, from top to bottom. Empty if the pictures are
    /// the same.
    pub places: Vec<Rect>,
    /// There is nothing beyond what saving in a lossy format can cause.
    pub faint: bool,
    /// Later frames were not compared.
    pub first: bool,
}

impl Difference {
    /// `size` is that of the picture in the file.
    pub(super) fn between(
        gpu: &RenderState,
        pair: [&Bitmap; 2],
        size: Vec2,
        cancel: Cancel,
    ) -> Option<Self> {
        let extent = pair[0].size();
        if pair[1].size() != extent {
            return None;
        }
        let mut scan = Scan::new(extent.x as usize, extent.y as usize);
        read(gpu, pair, cancel, |rows, stride| scan.add(rows, stride)).ok()?;
        Some(scan.finish(size / extent))
    }

    /// The same for pixels in memory, `extent` of them in each direction.
    pub(super) fn of(pair: [&[u8]; 2], [width, height]: [usize; 2], size: Vec2) -> Self {
        let mut scan = Scan::new(width, height);
        scan.add(pair, width * 4);
        scan.finish(size / vec2(width as f32, height as f32))
    }
}

struct Scan {
    width: usize,
    y: usize,
    // Differences closer than this belong together. Each square of this size
    // keeps one rectangle around those inside it.
    gap: usize,
    clear: Vec<Rect>,
    any: Vec<Rect>,
}

impl Scan {
    fn new(width: usize, height: usize) -> Self {
        let gap = width.max(height).div_ceil(40).max(TILE);
        let squares = vec![Rect::NOTHING; width.div_ceil(gap) * height.div_ceil(gap)];
        Self {
            width,
            y: 0,
            gap,
            clear: squares.clone(),
            any: squares,
        }
    }

    /// Compare the next rows of both, which start every `stride` bytes. All but
    /// the last ones come in multiples of a tile.
    fn add(&mut self, [before, after]: [&[u8]; 2], stride: usize) {
        let band = stride * TILE;
        for (before, after) in before.chunks(band).zip(after.chunks(band)) {
            if before != after {
                self.band(before, after, stride);
            }
            self.y += TILE;
        }
    }

    fn band(&mut self, before: &[u8], after: &[u8], stride: usize) {
        for left in (0..self.width).step_by(TILE) {
            let mut shift = [0i32; 4];
            let mut peak = 0;
            let (mut min, mut max) = ([usize::MAX; 2], [0; 2]);
            for (row, (a, b)) in before.chunks(stride).zip(after.chunks(stride)).enumerate() {
                let pixels = left * 4..(left + TILE).min(self.width) * 4;
                let (a, b) = (a[pixels.clone()].as_chunks().0, b[pixels].as_chunks().0);
                for (column, (a, b)) in a.iter().zip(b).enumerate() {
                    let (a, b): (&[u8; 4], &[u8; 4]) = (a, b);
                    if a == b {
                        continue;
                    }
                    let at = [left + column, self.y + row];
                    for i in 0..2 {
                        min[i] = min[i].min(at[i]);
                        max[i] = max[i].max(at[i] + 1);
                    }
                    for i in 0..4 {
                        shift[i] += i32::from(b[i]) - i32::from(a[i]);
                        peak = peak.max(a[i].abs_diff(b[i]));
                    }
                }
            }
            if peak == 0 {
                continue;
            }
            let corner = |[x, y]: [usize; 2]| pos2(x as f32, y as f32);
            let changed = Rect::from_min_max(corner(min), corner(max));
            let square = self.y / self.gap * self.width.div_ceil(self.gap) + left / self.gap;
            self.any[square] |= changed;
            let area = (TILE * TILE) as i32;
            if peak >= PEAK || shift.iter().any(|sum| sum.abs() >= SHIFT * area) {
                self.clear[square] |= changed;
            }
        }
    }

    fn finish(self, scale: Vec2) -> Difference {
        let [clear, any] = [self.clear, self.any].map(|mut found| {
            found.retain(Rect::is_positive);
            found
        });
        let faint = clear.is_empty() && !any.is_empty();
        let mut places = group(if faint { any } else { clear }, self.gap as f32);
        for place in &mut places {
            place.min = (place.min.to_vec2() * scale).to_pos2();
            place.max = (place.max.to_vec2() * scale).to_pos2();
        }
        Difference {
            places,
            faint,
            first: false,
        }
    }
}

// Join what lies close together. While that leaves too much to look at one by
// one, join the two that fit into the smallest rectangle.
fn group(rects: Vec<Rect>, gap: f32) -> Vec<Rect> {
    let mut places = vec![];
    for rect in rects {
        join(&mut places, rect, gap);
    }
    while places.len() > PLACES {
        // Trying each with every other takes long with many. Then only find a
        // partner for the first, and look at the result after all others.
        let count = places.len();
        let tried = if count > 200 { 1 } else { count };
        let pairs = (0..tried).flat_map(|a| (a + 1..count).map(move |b| (a, b)));
        let extent = |(a, b): (usize, usize)| {
            let joined = places[a] | places[b];
            joined.width() + joined.height()
        };
        let (_, (a, b)) = pairs
            .map(|pair| (extent(pair), pair))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        let rect = places.swap_remove(b) | places.remove(a);
        join(&mut places, rect, 0.);
    }
    places.sort_by(|a, b| order(a).partial_cmp(&order(b)).unwrap());
    places
}

fn join(places: &mut Vec<Rect>, mut rect: Rect, gap: f32) {
    while let Some(i) = places.iter().position(|p| p.expand(gap).intersects(rect)) {
        rect |= places.swap_remove(i);
    }
    places.push(rect);
}

/// Where a place comes when stepping through them.
pub fn order(place: &Rect) -> (f32, f32) {
    (place.top(), place.left())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 401;
    const HEIGHT: usize = 202;

    // `change` alters the second picture. The file is twice as large.
    fn compare(change: impl Fn(usize, usize, &mut [u8; 4])) -> Difference {
        let stride = 2048;
        let before = vec![100; stride * HEIGHT];
        let mut after = before.clone();
        for (y, row) in after.chunks_mut(stride).enumerate() {
            for (x, pixel) in row.as_chunks_mut().0[..WIDTH].iter_mut().enumerate() {
                change(x, y, pixel);
            }
        }
        let mut scan = Scan::new(WIDTH, HEIGHT);
        let rows = stride * 64;
        for (before, after) in before.chunks(rows).zip(after.chunks(rows)) {
            scan.add([before, after], stride);
        }
        scan.finish(Vec2::splat(2.))
    }

    #[test]
    fn small_changes_stand_out_from_compression() {
        let found = compare(|x, y, pixel| {
            pixel[0] = if (x + y).is_multiple_of(2) { 120 } else { 80 };
            match (x, y) {
                (400, 201) => *pixel = [0; 4],
                // A color that is hard to tell apart.
                (41..48, 81..88) => *pixel = [100, 108, 100, 100],
                _ => (),
            }
        });
        assert!(!found.faint);
        let [area, dot] = found.places[..] else {
            panic!("{:?}", found.places);
        };
        let changed = Rect::from_min_max(pos2(82., 162.), pos2(96., 176.));
        assert!(changed.expand(6.).contains_rect(area) && area.expand(6.).contains_rect(changed));
        assert_eq!(dot.max, pos2(802., 404.));
    }

    #[test]
    fn a_change_that_could_be_noise_is_still_shown() {
        assert!(compare(|_, _, _| ()).places.is_empty());
        let found = compare(|x, y, pixel| pixel[2] += u8::from((x, y) == (9, 9)));
        assert!(found.faint);
        let pixel = Rect::from_min_size(pos2(18., 18.), Vec2::splat(2.));
        assert_eq!(found.places, [pixel]);
    }

    #[test]
    fn scattered_differences_become_a_few_places() {
        let found = compare(|x, y, pixel| {
            if x % 40 == 0 && y % 40 == 0 {
                *pixel = [255; 4];
            }
        });
        // None of them is so large that it says nothing.
        assert!(found.places.len() <= PLACES);
        assert!(found.places.iter().all(|place| place.width() < 401.));
    }
}
