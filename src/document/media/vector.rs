//! A drawing for the graphics card. Vello works in buffers of a fixed size and
//! draws nothing at all once one is full. What fits depends on how much is on
//! top of each other on screen, so a full picture is drawn in several pieces.
use eframe::egui::{Pos2, Rect, Vec2};
use std::sync::Arc;
use vello::{
    Scene,
    kurbo::{self, Affine},
};

// From vello_encoding's BufferSizes and the shaders.
const TILE: f32 = 16.;
const BIN: f32 = 256.;
const TILES: usize = 1 << 21;
const BINS: usize = 1 << 18;
const COMMANDS: usize = 1 << 23;
const COMMANDS_FIRST: usize = 64;
const COMMANDS_MORE: usize = 256;
// The most that one object takes in a tile.
const COMMAND: usize = 8;
// Each curve becomes up to about eight lines, and there is room for 1 << 21.
const CURVES: usize = 1 << 18;

#[derive(Default)]
pub struct Vector {
    pub scene: Scene,
    // Where each object is, in units of the file.
    objects: Vec<Rect>,
    pub source: Arc<[u8]>,
}

/// A scene with the places of what is in it.
#[derive(Default)]
pub struct Builder {
    pub scene: Scene,
    objects: Vec<Rect>,
}

impl Builder {
    pub fn object(&mut self, [left, top, right, bottom]: [f32; 4]) {
        let (min, max) = (Pos2::new(left, top), Pos2::new(right, bottom));
        self.objects.push(Rect::from_min_max(min, max));
    }

    /// None if it has more to draw than there ever is room for.
    pub fn finish(self, source: Arc<[u8]>) -> Option<Vector> {
        let fits = self.scene.encoding().path_tags.len() <= CURVES;
        fits.then_some(Vector {
            scene: self.scene,
            objects: self.objects,
            source,
        })
    }
}

impl Vector {
    /// The pieces to draw it in, in pixels of a target of this size. `origin`
    /// and `scale` are where the drawing is in there.
    pub fn pieces(&self, target: Vec2, origin: Vec2, scale: Vec2) -> Vec<Rect> {
        let place = |rect: &Rect| {
            // A little more, as rounding can touch another tile.
            Rect::from_min_max(
                (rect.min.to_vec2() * scale + origin).to_pos2(),
                (rect.max.to_vec2() * scale + origin).to_pos2(),
            )
            .expand(1.)
        };
        let all = Rect::from_min_size(Pos2::ZERO, target);
        let objects: Vec<_> = self.objects.iter().map(place).collect();
        let mut pieces = vec![];
        split(all, &objects, &mut pieces);
        pieces
    }

    /// The scene for a piece.
    pub fn piece(&self, piece: Rect, origin: Vec2, scale: Vec2) -> Scene {
        let origin = origin - piece.min.to_vec2();
        let place = Affine::translate(kurbo::Vec2::new(origin.x.into(), origin.y.into()))
            * Affine::scale_non_uniform(scale.x.into(), scale.y.into());
        let mut scene = Scene::new();
        scene.append(&self.scene, Some(place));
        scene
    }
}

fn split(piece: Rect, objects: &[Rect], pieces: &mut Vec<Rect>) {
    let longest = piece.size().max_elem();
    if longest <= BIN || fits(piece, objects) {
        pieces.push(piece);
        return;
    }
    // Whole tiles, so that the pieces meet at the same pixels.
    let half = (longest / 2. / TILE).ceil() * TILE;
    let [a, b] = if piece.width() == longest {
        piece.split_left_right_at_x(piece.left() + half).into()
    } else {
        piece.split_top_bottom_at_y(piece.top() + half).into()
    };
    split(a, objects, pieces);
    split(b, objects, pieces);
}

fn fits(piece: Rect, objects: &[Rect]) -> bool {
    let cells = |area: Rect, size: f32| {
        let (min, max) = (area.min - piece.min, area.max - piece.min);
        [min.x, min.y, max.x, max.y].map(|at| at / size)
    };
    let columns = (piece.width() / TILE).ceil() as usize;
    let rows = (piece.height() / TILE).ceil() as usize;
    // How many objects begin and end at each tile, to add up afterwards.
    let width = columns + 1;
    let mut edges = vec![0i32; width * (rows + 1)];
    let (mut tiles, mut bins) = (0, 0);
    for object in objects {
        let area = object.intersect(piece);
        if !area.is_positive() {
            continue;
        }
        let [x0, y0, x1, y1] = cells(area, BIN);
        bins += (x1.ceil() - x0.floor()) as usize * (y1.ceil() - y0.floor()) as usize;
        let [x0, y0, x1, y1] = cells(area, TILE);
        let (x0, y0) = (x0.floor() as usize, y0.floor() as usize);
        let (x1, y1) = (
            (x1.ceil() as usize).min(columns),
            (y1.ceil() as usize).min(rows),
        );
        tiles += (x1 - x0) * (y1 - y0);
        for (at, change) in [
            (y0 * width + x0, 1),
            (y0 * width + x1, -1),
            (y1 * width + x0, -1),
            (y1 * width + x1, 1),
        ] {
            edges[at] += change;
        }
        if tiles > TILES || bins > BINS {
            return false;
        }
    }
    let mut above = vec![0i32; width];
    let mut commands = columns * rows * COMMANDS_FIRST;
    for row in edges.chunks_exact(width).take(rows) {
        let mut count = 0;
        for (above, edge) in above.iter_mut().zip(row).take(columns) {
            *above += edge;
            count += *above;
            // One that doesn't fit at the end of a block goes to the next.
            let more = (count as usize * COMMAND).saturating_sub(COMMANDS_FIRST - COMMAND);
            commands += more.div_ceil(COMMANDS_MORE - COMMAND) * COMMANDS_MORE;
        }
    }
    commands <= COMMANDS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(target: Vec2, objects: usize) -> Vec<Rect> {
        let page = Rect::from_min_size(Pos2::ZERO, Vec2::new(600., 800.));
        let vector = Vector {
            scene: Scene::new(),
            objects: vec![page; objects],
            source: [].into(),
        };
        vector.pieces(target, Vec2::ZERO, target / page.size())
    }

    #[test]
    fn a_picture_is_drawn_in_as_many_pieces_as_it_needs() {
        let large = Vec2::new(3840., 2160.);
        assert_eq!(pieces(large, 3).len(), 1);
        assert_eq!(pieces(Vec2::new(600., 400.), 600).len(), 1);
        // Each of these covers all of it.
        let all = pieces(large, 600);
        assert!(all.len() > 4);
        let area: f32 = all.iter().map(Rect::area).sum();
        assert_eq!(area, large.x * large.y);
        for piece in &all {
            assert_eq!([piece.min.x % TILE, piece.min.y % TILE], [0.; 2]);
            let tiles = (piece.size() / TILE).ceil();
            assert!((tiles.x * tiles.y) as usize * 600 <= TILES);
        }
    }
}
