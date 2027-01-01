//! Puts the glyphs of two versions next to each other and finds those that are
//! drawn differently.
use super::face::Face;
use anyhow::{Result, ensure};
use read_fonts::{
    TableProvider,
    model::{
        Font, NormalizedCoord,
        glyph::{
            bitmap::Pixels,
            color::{Brush, CompositeMode, PaintSink},
            outline::{DrawMemory, DrawOptions, OutlineGlyphs, PathSink},
        },
    },
    tables::variations::ItemVariationStore,
    types::{BoundingBox, GlyphId, Matrix, Tag},
};
use std::{
    collections::{BTreeSet, HashMap},
    fmt::{Debug, Write},
};

/// A glyph in both versions, next to each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub code: Option<u32>,
    pub glyphs: [Option<u32>; 2],
    pub changed: bool,
}

/// Every character, and then the glyphs that no character leads to.
pub fn pair(faces: [Option<&Face>; 2]) -> Vec<Cell> {
    let mut cells: Vec<Cell> = vec![];
    let mut used = faces.map(|face| vec![false; face.map_or(0, Face::count)]);
    let mut characters =
        faces.map(|face| face.map_or(&[][..], |f| &f.characters).iter().peekable());
    loop {
        let next = characters
            .each_mut()
            .map(|list| list.peek().map(|(code, _)| *code));
        let Some(code) = next.into_iter().flatten().min() else {
            break;
        };
        let glyphs = characters
            .each_mut()
            .map(|list| list.next_if(|(c, _)| *c == code).map(|(_, glyph)| *glyph));
        for (used, glyph) in used.iter_mut().zip(glyphs) {
            if let Some(used) = glyph.and_then(|glyph| used.get_mut(glyph as usize)) {
                *used = true;
            }
        }
        cells.push(Cell {
            code: Some(code),
            glyphs,
            changed: false,
        });
    }
    let others = |side: usize| {
        let used = used[side].iter().enumerate();
        used.filter(|(_, used)| !**used).map(|(i, _)| i as u32)
    };
    let mut push = |glyphs| {
        cells.push(Cell {
            code: None,
            glyphs,
            changed: false,
        });
    };
    let [Some(before), Some(after)] = faces else {
        for side in 0..2 {
            for glyph in others(side) {
                let mut glyphs = [None; 2];
                glyphs[side] = Some(glyph);
                push(glyphs);
            }
        }
        return cells;
    };
    // A new glyph moves the numbers of those after it, but not their names.
    let named = |face: &Face| face.names.iter().any(Option::is_some);
    let named = named(before) && named(after);
    let mut known: HashMap<&str, u32> = HashMap::new();
    let mut numbered: BTreeSet<u32> = BTreeSet::new();
    for glyph in others(0) {
        match before.name(glyph).filter(|_| named) {
            Some(name) if !known.contains_key(name) => _ = known.insert(name, glyph),
            _ => _ = numbered.insert(glyph),
        }
    }
    let mut paired = vec![];
    for glyph in others(1) {
        let name = after.name(glyph).filter(|_| named);
        let other = match name {
            Some(name) => known.remove(name),
            None => numbered.take(&glyph),
        };
        paired.push([other, Some(glyph)]);
    }
    paired.extend(
        known
            .into_values()
            .chain(numbered)
            .map(|glyph| [Some(glyph), None]),
    );
    paired.sort_by_key(|[before, after]| (after.or(*before), after.is_none()));
    paired.into_iter().for_each(push);
    cells
}

/// Tables that only say how glyphs look, which comparing those tells better.
const GLYPHS: [&[u8; 4]; 17] = [
    b"glyf", b"loca", b"gvar", b"CFF ", b"CFF2", b"VORG", b"hmtx", b"HVAR", b"maxp", b"sbix",
    b"CBDT", b"CBLC", b"EBDT", b"EBLC", b"COLR", b"CPAL", b"head",
];

/// Marks the cells whose glyphs differ and names the other tables that do.
pub fn compare(
    faces: [&Face; 2],
    cells: &mut [Cell],
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<String>> {
    let [before, after] = faces;
    let contents = |face: &Face| {
        let tables = face.contents();
        let tables = tables.map(|(tag, data)| (tag, data.map(<[u8]>::to_vec)));
        tables.collect::<std::collections::BTreeMap<_, _>>()
    };
    let tables = faces.map(contents);
    let tags: BTreeSet<Tag> = tables.iter().flat_map(|t| t.keys().copied()).collect();
    let (glyphs, others): (Vec<_>, Vec<_>) = tags
        .into_iter()
        .filter(|tag| tables[0].get(tag) != tables[1].get(tag))
        .partition(|tag| GLYPHS.iter().any(|known| *tag == Tag::new(known)));
    // Signatures and dates are different each time.
    let others = others.iter().filter(|tag| **tag != Tag::new(b"DSIG"));
    let others = others.map(ToString::to_string).collect();
    drop(tables);

    let same = glyphs.iter().all(|tag| *tag == Tag::new(b"head"))
        && before.default_font().units_per_em() == after.default_font().units_per_em();
    let places = places(faces, cancel)?;
    let fonts: Vec<[Font; 2]> = places
        .into_iter()
        .map(|place| {
            let mut sides = place.into_iter().zip(faces);
            [(); 2].map(|()| {
                let (coords, face) = sides.next().unwrap();
                let font = face.default_font();
                match coords.iter().all(|c| *c == NormalizedCoord::ZERO) {
                    true => font.clone(),
                    false => font.instance_builder().normalized_coords(coords).build(),
                }
            })
        })
        .collect();
    // Units of the other version make both comparable without rounding.
    let units = faces.map(|face| f64::from(face.default_font().units_per_em()));
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let part = cells.len().div_ceil(threads).max(64);
    let stopped = std::thread::scope(|scope| {
        let work = |cells: &mut [Cell]| {
            let mut drawn = [Drawing::default(), Drawing::default()];
            for (i, pair) in fonts.iter().enumerate() {
                let outlines = [0, 1].map(|side| pair[side].outline_glyphs());
                for (n, cell) in cells.iter_mut().enumerate() {
                    if n % 64 == 0 && cancel() {
                        return true;
                    }
                    let [Some(a), Some(b)] = cell.glyphs else {
                        cell.changed = true;
                        continue;
                    };
                    if cell.changed || same && a == b {
                        continue;
                    }
                    for (side, glyph) in [a, b].into_iter().enumerate() {
                        let scale = units[1 - side];
                        let glyph = GlyphId::new(glyph);
                        drawn[side].record(&pair[side], &outlines[side], glyph, scale, i == 0);
                    }
                    cell.changed = !drawn[0].same(&drawn[1]);
                }
            }
            false
        };
        let parts: Vec<_> = (cells.chunks_mut(part))
            .map(|cells| scope.spawn(move || crate::work::caught(|| work(cells))))
            .collect();
        parts
            .into_iter()
            .map(|part| part.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?;
    ensure!(!stopped.contains(&true), "Cancelled");
    Ok(others)
}

/// Where to compare two variable fonts. How a glyph moves is stored for some
/// places of the design, and everything between them follows from those.
struct Places {
    /// The axes that both versions have, by their index in each.
    shared: Vec<[usize; 2]>,
    found: BTreeSet<Vec<i16>>,
}

impl Places {
    fn add(&mut self, side: usize, at: impl Iterator<Item = NormalizedCoord>) {
        let at: Vec<i16> = at.map(NormalizedCoord::to_bits).collect();
        let shared = |axis: usize| self.shared.iter().any(|pair| pair[side] == axis);
        // It can't be reached in the other version.
        if (0..at.len()).any(|axis| at[axis] != 0 && !shared(axis)) {
            return;
        }
        let of = |pair: &[usize; 2]| at.get(pair[side]).copied().unwrap_or(0);
        self.found.insert(self.shared.iter().map(of).collect());
    }

    fn store(&mut self, side: usize, store: &ItemVariationStore) {
        let Ok(list) = store.variation_region_list() else {
            return;
        };
        for region in list.variation_regions().iter().flatten() {
            let axes = region.region_axes();
            self.add(side, axes.iter().map(|axis| axis.start_coord()));
            self.add(side, axes.iter().map(|axis| axis.peak_coord()));
            self.add(side, axes.iter().map(|axis| axis.end_coord()));
        }
    }
}

/// The same places on the axes of both versions, with the default one first.
fn places(faces: [&Face; 2], cancel: &dyn Fn() -> bool) -> Result<Vec<[Vec<NormalizedCoord>; 2]>> {
    let [before, after] = faces.map(|face| &face.axes);
    let shared = before.iter().enumerate().filter_map(|(a, axis)| {
        let b = after.iter().position(|other| other.tag == axis.tag)?;
        Some([a, b])
    });
    let mut places = Places {
        shared: shared.collect(),
        found: BTreeSet::new(),
    };
    if !places.shared.is_empty() {
        for (side, face) in faces.into_iter().enumerate() {
            let tables = face.tables();
            if let Ok(gvar) = tables.gvar() {
                for glyph in 0..face.count() as u32 {
                    if glyph % 256 == 0 {
                        ensure!(!cancel(), "Cancelled");
                    }
                    let Ok(Some(data)) = gvar.glyph_variation_data(GlyphId::new(glyph)) else {
                        continue;
                    };
                    for tuple in data.tuples() {
                        let parts = [
                            Some(tuple.peak()),
                            tuple.intermediate_start(),
                            tuple.intermediate_end(),
                        ];
                        for part in parts.into_iter().flatten() {
                            let coords = (0..part.len()).filter_map(|i| part.get(i));
                            places.add(side, coords);
                        }
                    }
                }
            }
            let outlines = face.default_font().outline_glyphs();
            if let Some(store) = outlines.cff_font().and_then(|cff| cff.var_store()) {
                places.store(side, store);
            }
            if let Ok(Ok(store)) = tables.hvar().map(|hvar| hvar.item_variation_store()) {
                places.store(side, &store);
            }
            if let Ok(Some(Ok(store))) = tables.colr().map(|colr| colr.item_variation_store()) {
                places.store(side, &store);
            }
        }
    }
    let Places { shared, mut found } = places;
    let origin = vec![0; shared.len()];
    found.remove(&origin);
    let counts = [before.len(), after.len()];
    let place = |at: Vec<i16>| {
        [0, 1].map(|side| {
            let mut coords = vec![NormalizedCoord::ZERO; counts[side]];
            for (pair, value) in shared.iter().zip(&at) {
                coords[pair[side]] = NormalizedCoord::from_bits(*value);
            }
            coords
        })
    };
    Ok(std::iter::once(origin).chain(found).map(place).collect())
}

/// All that decides how a glyph looks, to compare it with another.
#[derive(Default)]
struct Drawing {
    path: Path,
    // How its colors are painted, and what can't be drawn.
    notes: String,
    bitmaps: Vec<u8>,
}

#[derive(Default)]
struct Path {
    numbers: Vec<f64>,
    scale: f64,
}

impl Path {
    fn push<const N: usize>(&mut self, kind: f64, at: [f32; N]) {
        self.numbers.push(kind);
        self.numbers.extend(at.map(|v| f64::from(v) * self.scale));
    }
}

impl PathSink for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.push(0., [x, y]);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.push(1., [x, y]);
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.push(2., [a, b, x, y]);
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.push(3., [a, b, c, d, x, y]);
    }
    fn close(&mut self) {
        self.push(4., []);
    }
}

impl Drawing {
    fn same(&self, other: &Self) -> bool {
        self.path.numbers == other.path.numbers
            && self.notes == other.notes
            && self.bitmaps == other.bitmaps
    }

    fn record(
        &mut self,
        font: &Font,
        outlines: &OutlineGlyphs,
        glyph: GlyphId,
        scale: f64,
        bitmaps: bool,
    ) {
        self.path.numbers.clear();
        self.path.scale = scale;
        self.notes.clear();
        self.bitmaps.clear();
        self.path.push(5., [font.glyph_metrics().h_advance(glyph)]);
        self.outline(outlines, glyph);
        if let Some(color) = font.color_glyphs().get(glyph) {
            let palettes = font.palettes();
            let palette = palettes.get(0);
            let mut paint = Paint {
                drawing: self,
                outlines,
                colors: palette.as_ref().map_or(&[], |p| p.colors()),
            };
            if let Err(error) = color.paint(&mut paint) {
                self.note(error);
            }
        }
        // They are the same wherever a font is on its axes.
        if !bitmaps {
            return;
        }
        for bitmap in font
            .bitmap_strikes()
            .iter()
            .filter_map(|strike| strike.get(glyph))
        {
            let data = match bitmap.pixels() {
                Pixels::Png(data) => data,
                Pixels::Bgra(pixels) => pixels.data(),
                Pixels::Mask(mask) => mask.data(),
            };
            self.note((bitmap.ppem(), bitmap.extents(), data.len()));
            self.bitmaps.extend_from_slice(data);
        }
    }

    fn outline(&mut self, outlines: &OutlineGlyphs, glyph: GlyphId) {
        if let Some(outline) = outlines.get(glyph)
            && let Err(error) =
                outline.draw(&DrawOptions::new(), DrawMemory::Scratch, &mut self.path)
        {
            self.note(error);
        }
    }

    fn note(&mut self, what: impl Debug) {
        // Writing to a string doesn't fail.
        let _ = writeln!(self.notes, "{what:?}");
    }
}

struct Paint<'a> {
    drawing: &'a mut Drawing,
    outlines: &'a OutlineGlyphs<'a>,
    colors: &'a [read_fonts::model::glyph::color::Color],
}

impl PaintSink for Paint<'_> {
    fn push_transform(&mut self, transform: Matrix<f32>) {
        self.drawing.note(transform);
    }
    fn pop_transform(&mut self) {
        self.drawing.note("pop transform");
    }
    // The glyph can have another number.
    fn push_clip_glyph(&mut self, glyph: GlyphId) {
        self.drawing.note("clip glyph");
        self.drawing.outline(self.outlines, glyph);
    }
    fn push_clip_box(&mut self, clip_box: BoundingBox<f32>) {
        self.drawing.note(clip_box);
    }
    fn pop_clip(&mut self) {
        self.drawing.note("pop clip");
    }
    fn fill(&mut self, brush: Brush<'_>) {
        let used: Vec<_> = match &brush {
            Brush::Solid { palette_index, .. } => vec![*palette_index],
            Brush::LinearGradient { color_stops, .. }
            | Brush::RadialGradient { color_stops, .. }
            | Brush::SweepGradient { color_stops, .. } => {
                color_stops.iter().map(|stop| stop.palette_index).collect()
            }
        };
        for index in used {
            self.drawing.note(self.colors.get(usize::from(index)));
        }
        self.drawing.note(brush);
    }
    fn push_layer(&mut self, composite_mode: CompositeMode) {
        self.drawing.note(composite_mode);
    }
    fn pop_layer(&mut self) {
        self.drawing.note("pop layer");
    }
}
