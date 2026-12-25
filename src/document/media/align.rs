//! Where one picture lies on another one of a different size.
use super::Cancel;
use eframe::egui::Vec2;
use std::thread;

// How many places to compare in each direction.
const GRID: usize = 16;
// A prime above the number of all places.
const STRIDE: usize = 1009;
// Looking everywhere for a small part of a huge picture takes too long.
const OFFSETS: usize = 1 << 21;

struct Image<'a> {
    pixels: &'a [[u8; 4]],
    size: [usize; 2],
}

/// Two neighboring pixels that stand out from each other.
struct Edge {
    at: [usize; 2],
    next: [usize; 2],
    colors: [[u8; 4]; 2],
    tolerance: u8,
}

impl Image<'_> {
    fn pixel(&self, [x, y]: [usize; 2]) -> Option<[u8; 4]> {
        let [width, height] = self.size;
        (x < width && y < height).then(|| self.pixels[y * width + x])
    }

    // The clearest edge in every part. An even area fits anywhere.
    fn edges(&self) -> Vec<Edge> {
        let [columns, rows] = self.size.map(|size| size.div_ceil(GRID));
        let mut best: Vec<Option<Edge>> = (0..GRID * GRID).map(|_| None).collect();
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                let color = self.pixels[y * self.size[0] + x];
                let best = &mut best[y / rows * GRID + x / columns];
                for next in [[x + 1, y], [x, y + 1]] {
                    let Some(other) = self.pixel(next) else {
                        continue;
                    };
                    let contrast = distance(color, other);
                    let tolerance = 16 + contrast / 4;
                    if contrast >= 32 && best.as_ref().is_none_or(|e| tolerance > e.tolerance) {
                        *best = Some(Edge {
                            at: [x, y],
                            next,
                            colors: [color, other],
                            tolerance,
                        });
                    }
                }
            }
        }
        best.into_iter().flatten().collect()
    }
}

fn distance(a: [u8; 4], b: [u8; 4]) -> u8 {
    (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap()
}

/// Where both start in the smallest space with room for them. In each
/// direction, the smaller one lies within the larger one. None if too little
/// of them is the same.
pub fn align(pixels: [&[[u8; 4]]; 2], widths: [usize; 2], cancel: Cancel) -> Option<[Vec2; 2]> {
    let images = [0, 1].map(|i| Image {
        pixels: pixels[i],
        size: [widths[i], pixels[i].len() / widths[i]],
    });
    let small = usize::from(pixels[1].len() < pixels[0].len());
    let (part, whole) = (&images[small], &images[1 - small]);
    let edges = part.edges();
    if edges.len() < GRID / 2 {
        return None;
    }
    let within: [bool; 2] = [0, 1].map(|axis| whole.size[axis] >= part.size[axis]);
    let room: [usize; 2] = [0, 1].map(|axis| whole.size[axis].abs_diff(part.size[axis]));
    let misses = |offset: [usize; 2], most: usize| {
        let place = |at: [usize; 2]| {
            let [x, y] = [0, 1].map(|axis| match within[axis] {
                true => Some(at[axis] + offset[axis]),
                false => at[axis].checked_sub(offset[axis]),
            });
            Some([x?, y?])
        };
        let mut missed = 0;
        for seen in 0..edges.len() {
            // From all over the picture, so that most offsets fail early.
            let edge = &edges[seen * STRIDE % edges.len()];
            let fits = [edge.at, edge.next].into_iter().zip(edge.colors);
            let fits = fits.map(|(at, color)| Some((whole.pixel(place(at)?)?, color)));
            let close = |pair| matches!(pair, Some((a, b)) if distance(a, b) <= edge.tolerance);
            missed += usize::from(!{ fits }.all(close));
            if missed >= most || missed > 6 + seen / 2 {
                return most;
            }
        }
        missed
    };
    let search = |offsets: &mut dyn Iterator<Item = [usize; 2]>, most: usize| {
        let mut best = (most, None);
        for offset in offsets {
            let missed = misses(offset, best.0);
            if missed < best.0 {
                best = (missed, Some(offset));
            }
            if missed == 0 {
                break;
            }
        }
        best
    };
    // Most often something was added at the end, or on both sides.
    let likely = room.map(|room| [0, room, room / 2]);
    let mut likely = likely[1].iter().flat_map(|&y| likely[0].map(|x| [x, y]));
    let mut best = search(&mut likely, edges.len() / 3 + 1);
    if best.0 > 0 && (room[0] + 1) * (room[1] + 1) <= OFFSETS {
        let threads = thread::available_parallelism().map_or(1, usize::from);
        let (search, most) = (&search, best.0);
        let found = thread::scope(|scope| {
            let started = (0..threads).map(|first| {
                scope.spawn(move || {
                    let rows = (first..=room[1]).step_by(threads);
                    let rows = rows.take_while(|_| !cancel());
                    let mut offsets = rows.flat_map(|y| (0..=room[0]).map(move |x| [x, y]));
                    search(&mut offsets, most)
                })
            });
            let started: Vec<_> = started.collect();
            started.into_iter().map(|part| part.join().unwrap()).min()
        });
        best = best.min(found?);
    }
    let offset = best.1?;
    let mut corners = [Vec2::ZERO; 2];
    for axis in 0..2 {
        let later = if within[axis] { small } else { 1 - small };
        corners[later][axis] = offset[axis] as f32;
    }
    Some(corners)
}

#[test]
fn a_part_is_found_where_it_was() {
    // Lines of something like text, which repeats itself in part.
    let page = |x: usize, y: usize| {
        let ink = ((x / 5 * 7919) ^ (y / 9 * 104_729)) % 97 < 40 && y % 9 < 6;
        [if ink { 230 } else { 20 }; 4]
    };
    let cut = |[left, top]: [usize; 2], [width, height]: [usize; 2]| -> Vec<[u8; 4]> {
        let rows = top..top + height;
        rows.flat_map(|y| (left..left + width).map(move |x| page(x, y)))
            .collect()
    };
    let find = |a: &[[u8; 4]], b: &[[u8; 4]], widths| align([a, b], widths, &|| false);
    let whole = cut([0, 0], [300, 200]);
    let part = cut([37, 61], [160, 90]);
    let at = Vec2::new(37., 61.);
    assert_eq!(find(&whole, &part, [300, 160]), Some([Vec2::ZERO, at]));
    assert_eq!(find(&part, &whole, [160, 300]), Some([at, Vec2::ZERO]));

    // Narrower and with more below, and a fifth of it is new.
    let mut other = cut([37, 0], [200, 240]);
    other[..200 * 48].fill([90; 4]);
    let at = Vec2::new(37., 0.);
    assert_eq!(find(&whole, &other, [300, 200]), Some([Vec2::ZERO, at]));

    // Drawn twice as large.
    let large: Vec<_> = (0..400 * 600)
        .map(|i| page(i % 600 / 2, i / 1200))
        .collect();
    assert_eq!(find(&whole, &large, [300, 600]), None);
}
