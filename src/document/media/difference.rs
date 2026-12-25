//! Where two pictures differ, as a few rectangles.
use super::{Bitmap, Cancel, align::align, frame::read};
use eframe::{
    egui::{Pos2, Rect, Vec2, pos2, vec2},
    egui_wgpu::RenderState,
};

// A lossy format scatters errors around everything that it encodes again. They
// average out over a few pixels, while a change of color doesn't. Saving a
// picture again with another quality leaves larger ones all over it, which grow
// with the contrast nearby and are larger in color than in brightness. Tried on
// AVIF screenshots of a renderer, and on JPEG and WebP files saved twice.
const TILE: usize = 16;
const PART: usize = TILE / 4;

const PLACES: usize = 12;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub area: Rect,
    /// Saving in a lossy format can cause this.
    pub faint: bool,
}

pub struct Difference {
    /// Where each picture starts in the space that has room for both, with the
    /// same content in the same place.
    pub corners: [Vec2; 2],
    /// In that space and in pixels of the file, from top to bottom. Empty if
    /// the pictures are the same. In lossy files, faint ones only count if
    /// there are no others.
    pub places: Vec<Place>,
}

impl Difference {
    /// `size` is that of the pictures in the file.
    pub(super) fn between(
        gpu: &RenderState,
        pair: [&Bitmap; 2],
        size: Vec2,
        lossy: bool,
        cancel: Cancel,
    ) -> Option<Self> {
        let extent = pair[0].size();
        let mut scan = Scan::new(extent.x as usize, extent.y as usize, lossy);
        let take = |rows: [&[u8]; 2], stride| scan.add(rows, [stride; 2]);
        read(gpu, pair, cancel, take).ok()?;
        Some(scan.finish(size / extent, [Vec2::ZERO; 2]))
    }

    /// The same for two sizes, if one shows a part of the other.
    pub(super) fn aligned(
        gpu: &RenderState,
        pair: [&Bitmap; 2],
        lossy: bool,
        cancel: Cancel,
    ) -> Option<Self> {
        let [a, b] = pair.map(|bitmap| bitmap.pixels(gpu, cancel));
        let (a, b) = (a.ok()?, b.ok()?);
        let pixels = [&a, &b].map(|pixels| pixels.as_chunks().0);
        let sizes = pair.map(|bitmap| bitmap.size());
        let widths = sizes.map(|size| size.x as usize);
        let corners = align(pixels, widths, cancel)?;
        // Each starts where the other one does.
        let shared = [0, 1].map(|side| {
            let Vec2 { x, y } = corners[1 - side];
            &pixels[side].as_flattened()[(y as usize * widths[side] + x as usize) * 4..]
        });
        let common = sizes[0].min(sizes[1]);
        let mut scan = Scan::new(common.x as usize, common.y as usize, lossy);
        scan.add(shared, widths.map(|width| width * 4));
        Some(scan.finish(Vec2::splat(1.), corners))
    }

    /// The same for drawings of the same size, `extent` pixels in each
    /// direction.
    pub(super) fn of(pair: [&[u8]; 2], [width, height]: [usize; 2], size: Vec2) -> Self {
        let mut scan = Scan::new(width, height, false);
        scan.add(pair, [width * 4; 2]);
        let scale = size / vec2(width as f32, height as f32);
        scan.finish(scale, [Vec2::ZERO; 2])
    }

    /// Whether nothing stands out from what a lossy format can cause.
    pub fn faint(&self) -> bool {
        self.places.iter().all(|place| place.faint)
    }
}

struct Scan {
    lossy: bool,
    width: usize,
    y: usize,
    // Differences closer than this belong together. Each square of this size
    // keeps one rectangle around those inside it.
    gap: usize,
    found: [Vec<Rect>; 3],
    // How many tiles show something, and how many of them differ.
    busy: [usize; 2],
}

#[derive(Clone, Copy)]
enum Finding {
    Faint,
    /// Clear unless all of the picture was saved in another quality.
    Likely,
    Clear,
}

impl Scan {
    fn new(width: usize, height: usize, lossy: bool) -> Self {
        let gap = width.max(height).div_ceil(40).max(PART);
        let squares = vec![Rect::NOTHING; width.div_ceil(gap) * height.div_ceil(gap)];
        Self {
            lossy,
            width,
            y: 0,
            gap,
            found: [squares.clone(), squares.clone(), squares],
            busy: [0; 2],
        }
    }

    /// Compare the next rows of both, with the number of bytes from one to the
    /// next. All but the last ones come in multiples of a tile.
    fn add(&mut self, [before, after]: [&[u8]; 2], strides: [usize; 2]) {
        let bands = before.chunks(strides[0] * TILE);
        for (before, after) in bands.zip(after.chunks(strides[1] * TILE)) {
            if self.lossy || before != after {
                self.band([before, after], strides);
            }
            self.y += TILE;
        }
    }

    fn band(&mut self, [before, after]: [&[u8]; 2], strides: [usize; 2]) {
        for left in (0..self.width).step_by(TILE) {
            let pixels = left * 4..(left + TILE).min(self.width) * 4;
            let rows = before.chunks(strides[0]).zip(after.chunks(strides[1]));
            let rows = rows.map(|(a, b)| [&a[pixels.clone()], &b[pixels.clone()]]);
            let change = tile(rows.clone());
            if self.lossy && !even(rows.map(|[a, _]| a)) {
                self.busy[0] += 1;
                self.busy[1] += usize::from(change.is_some());
            }
            if let Some((area, finding)) = change {
                let square = self.y / self.gap * self.width.div_ceil(self.gap) + left / self.gap;
                self.found[finding as usize][square] |=
                    area.translate(vec2(left as f32, self.y as f32));
            }
        }
    }

    fn finish(self, scale: Vec2, corners: [Vec2; 2]) -> Difference {
        let gap = self.gap as f32;
        let [mut faint, likely, mut clear] = self.found;
        // The same settings leave most of what didn't change as it was.
        let again = self.lossy && self.busy[1] * 4 > self.busy[0] * 3;
        let rects = if again { &mut faint } else { &mut clear };
        for (rect, likely) in rects.iter_mut().zip(likely) {
            *rect |= likely;
        }
        let clear = group(clear, gap);
        if self.lossy && !clear.is_empty() {
            faint.clear();
        }
        // What surrounds a clear difference is a part of it.
        faint.retain(|rect| !clear.iter().any(|area| area.expand(gap).intersects(*rect)));
        let faint = group(faint, gap).into_iter().map(|area| (area, true));
        let clear = clear.into_iter().map(|area| (area, false));
        let start = corners[0].max(corners[1]);
        let corner = |at: Pos2| (at.to_vec2() * scale + start).to_pos2();
        let mut places: Vec<_> = clear
            .chain(faint)
            .map(|(area, faint)| Place {
                area: Rect::from_min_max(corner(area.min), corner(area.max)),
                faint,
            })
            .collect();
        places.sort_by(|a, b| order(&a.area).partial_cmp(&order(&b.area)).unwrap());
        Difference { corners, places }
    }
}

fn even<'a>(rows: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut pixels = rows.flat_map(|row| row.as_chunks::<4>().0);
    let first = pixels.next().unwrap();
    pixels.all(|pixel| (0..4).all(|i| pixel[i].abs_diff(first[i]) < 8))
}

// Brightness, alpha and what is left of the color.
fn split(&[r, g, b, a]: &[u8; 4]) -> [i32; 4] {
    let [r, g, b, a] = [r, g, b, a].map(i32::from);
    let light = (77 * r + 150 * g + 29 * b) >> 8;
    [light, a, b - light, r - light]
}

#[derive(Clone, Copy)]
struct Part {
    changed: Rect,
    shift: [i32; 4],
    peak: [i32; 4],
}

// Where the pixels of a tile differ.
fn tile<'a>(rows: impl Iterator<Item = [&'a [u8]; 2]> + Clone) -> Option<(Rect, Finding)> {
    if rows.clone().all(|[a, b]| a == b) {
        return None;
    }
    let mut parts = [Part {
        changed: Rect::NOTHING,
        shift: [0; 4],
        peak: [0; 4],
    }; (TILE / PART).pow(2)];
    let mut ranges = [[(i32::MAX, i32::MIN); 4]; 2];
    for (y, [a, b]) in rows.enumerate() {
        for (x, (a, b)) in a.as_chunks().0.iter().zip(b.as_chunks().0).enumerate() {
            let part = &mut parts[y / PART * (TILE / PART) + x / PART];
            if a != b {
                let corner = pos2(x as f32, y as f32);
                part.changed |= Rect::from_min_size(corner, Vec2::splat(1.));
            }
            let pair = [split(a), split(b)];
            for i in 0..4 {
                for (range, pixel) in ranges.iter_mut().zip(pair) {
                    range[i] = (range[i].0.min(pixel[i]), range[i].1.max(pixel[i]));
                }
                let shift = pair[1][i] - pair[0][i];
                part.shift[i] += shift;
                part.peak[i] = part.peak[i].max(shift.abs());
            }
        }
    }
    // What was added to an even area stands out from it.
    let contrast: [i32; 4] = std::array::from_fn(|i| {
        let [before, after] = ranges.map(|range| range[i].1 - range[i].0);
        before.min(after)
    });
    let most = contrast.into_iter().max().unwrap();
    let stands_out = |part: &&Part, again: bool| {
        (0..4).any(|i| {
            let area = (PART * PART) as i32;
            let (shift, peak) = match (i < 2, again) {
                (true, false) => (area * 4, 40),
                (true, true) => (area * 4 + area * contrast[i] / 24, 40 + contrast[i] / 4),
                (false, false) => (area * 6, 40),
                (false, true) => (area * 8 + area * most / 4, 40 + most / 2),
            };
            part.peak[i] >= peak || part.shift[i].abs() >= shift
        })
    };
    let all = |a: Rect, part: &Part| a | part.changed;
    let likely = parts.iter().filter(|part| stands_out(part, false));
    let area = likely.fold(Rect::NOTHING, all);
    Some(if !area.is_positive() {
        (parts.iter().fold(area, all), Finding::Faint)
    } else if parts.iter().any(|part| stands_out(&part, true)) {
        (area, Finding::Clear)
    } else {
        (area, Finding::Likely)
    })
}

// Join what lies close together. While that leaves too much to look at one by
// one, join the two that fit into the smallest rectangle.
fn group(rects: Vec<Rect>, gap: f32) -> Vec<Rect> {
    let mut places = vec![];
    for rect in rects.into_iter().filter(Rect::is_positive) {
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
    fn compare(lossy: bool, change: impl Fn(usize, usize, &mut [u8; 4])) -> Difference {
        let stride = 2048;
        let before = vec![100; stride * HEIGHT];
        let mut after = before.clone();
        for (y, row) in after.chunks_mut(stride).enumerate() {
            for (x, pixel) in row.as_chunks_mut().0[..WIDTH].iter_mut().enumerate() {
                change(x, y, pixel);
            }
        }
        let mut scan = Scan::new(WIDTH, HEIGHT, lossy);
        let rows = stride * 64;
        for (before, after) in before.chunks(rows).zip(after.chunks(rows)) {
            scan.add([before, after], [stride; 2]);
        }
        scan.finish(Vec2::splat(2.), [Vec2::ZERO; 2])
    }

    fn area(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::from_min_max(pos2(left, top), pos2(right, bottom))
    }

    #[test]
    fn small_changes_stand_out_from_compression() {
        let found = compare(true, |x, y, pixel| {
            pixel[0] = if (x + y).is_multiple_of(2) { 120 } else { 80 };
            match (x, y) {
                (400, 201) => *pixel = [0; 4],
                // A color that is hard to tell apart.
                (41..48, 81..88) => *pixel = [100, 108, 100, 100],
                _ => (),
            }
        });
        let [patch, dot] = found.places[..] else {
            panic!("{:?}", found.places);
        };
        assert!(!found.faint());
        let changed = area(82., 162., 96., 176.);
        assert!(changed.expand(8.).contains_rect(patch.area));
        assert!(patch.area.expand(8.).contains_rect(changed));
        assert_eq!(dot.area.max, pos2(802., 404.));
    }

    #[test]
    fn a_change_that_could_be_noise_is_only_left_out_next_to_a_clear_one() {
        assert!(compare(false, |_, _, _| ()).places.is_empty());
        let change = |x, y, pixel: &mut [u8; 4]| pixel[2] += u8::from((x, y) == (9, 9));
        let faint = Place {
            area: area(18., 18., 20., 20.),
            faint: true,
        };
        assert_eq!(compare(true, change).places, [faint]);
        let both = |x, y, pixel: &mut [u8; 4]| {
            change(x, y, pixel);
            pixel[0] += 90 * u8::from((x, y) == (300, 100));
        };
        let clear = Place {
            area: area(600., 200., 602., 202.),
            faint: false,
        };
        assert_eq!(compare(true, both).places, [clear]);
        assert_eq!(compare(false, both).places, [faint, clear]);
    }

    #[test]
    fn saving_a_jpeg_again_hides_no_change() -> anyhow::Result<()> {
        use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};
        let save = |image: &RgbImage, quality| -> anyhow::Result<RgbImage> {
            let mut file = vec![];
            JpegEncoder::new_with_quality(&mut file, quality).encode_image(image)?;
            Ok(image::load_from_memory(&file)?.into_rgb8())
        };
        let shapes = RgbImage::from_fn(320, 200, |x, y| {
            let (dx, dy) = (x % 40, y % 40);
            Rgb(match dx * dx + dy * dy {
                0..100 => [255, 40, 0],
                400..500 => [255; 3],
                _ => [20, 90, 200],
            })
        });
        let before = save(&shapes, 85)?;
        let mut changed = before.clone();
        for (x, y) in (201..206).flat_map(|x| (101..106).map(move |y| (x, y))) {
            changed.put_pixel(x, y, Rgb([20, 130, 60]));
        }
        let [before, after] = [before, save(&changed, 70)?]
            .map(|image| image::DynamicImage::from(image).into_rgba8());
        let mut scan = Scan::new(320, 200, true);
        scan.add([&before, &after], [320 * 4; 2]);
        let found = scan.finish(Vec2::splat(1.), [Vec2::ZERO; 2]);
        let [place] = found.places[..] else {
            panic!("{:?}", found.places);
        };
        assert!(!place.faint && area(192., 96., 208., 112.).contains_rect(place.area));
        Ok(())
    }

    #[test]
    fn a_small_change_is_clear_while_the_rest_is_exactly_the_same() {
        let find = |noise: u8| {
            let stripes = (0..WIDTH * HEIGHT).map(|i| [if i % 4 < 2 { 200 } else { 50 }; 4]);
            let before: Vec<[u8; 4]> = stripes.collect();
            let mut after = before.clone();
            for (i, pixel) in after.iter_mut().enumerate() {
                let changed = (80..88).contains(&(i % WIDTH)) && (80..88).contains(&(i / WIDTH));
                pixel[1] += if changed { 12 } else { noise };
            }
            let mut scan = Scan::new(WIDTH, HEIGHT, true);
            let pair = [&before, &after].map(|pixels| pixels.as_flattened());
            scan.add(pair, [WIDTH * 4; 2]);
            scan.finish(Vec2::splat(1.), [Vec2::ZERO; 2]).places
        };
        let place = Place {
            area: area(80., 80., 88., 88.),
            faint: false,
        };
        assert_eq!(find(0), [place]);
        assert!(find(1)[0].faint);
    }

    #[test]
    fn scattered_differences_become_a_few_places() {
        let found = compare(true, |x, y, pixel| {
            if x % 40 == 0 && y % 40 == 0 {
                *pixel = [255; 4];
            }
        });
        // None of them is so large that it says nothing.
        assert!(found.places.len() <= PLACES);
        assert!(found.places.iter().all(|place| place.area.width() < 401.));
    }
}
