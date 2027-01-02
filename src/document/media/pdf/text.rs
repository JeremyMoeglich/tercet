//! The text of a page and where each letter is. A PDF only places letters, so
//! lines and the spaces between words follow from the distances.
use super::Files;
use crate::work::caught;
use anyhow::{Context as _, Result};
use eframe::egui::{Pos2, Vec2, pos2, vec2};
use hayro_svg::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, SoftMask, TransformExt,
    font::{Glyph as Shape, GlyphRun},
    hayro_cmap::BfString,
    interpret_page,
    kurbo::{self, Affine, BezPath, Point, Rect},
};
use std::ops::Range;

// A letter without a width of its own, and how far one reaches above and below
// its line. All in thousandths of its size.
const WIDTH: f64 = 500.;
const ABOVE: f64 = 780.;
const BELOW: f64 = -220.;

/// A letter, or several that the font draws as one.
#[derive(Clone, Copy, Debug)]
pub struct Glyph {
    /// Where it is in the text.
    pub start: u32,
    pub end: u32,
    /// The number of its line.
    pub line: u32,
    /// The lower left corner when the page isn't turned, and the ways from
    /// there to the right and up.
    at: Pos2,
    along: Vec2,
    up: Vec2,
}

#[derive(Default, Debug)]
pub struct Page {
    pub text: String,
    pub glyphs: Vec<Glyph>,
}

/// What a file repeats on every page, such as its fonts.
pub type Cache<'a> = InterpreterCache<'a>;

impl Files {
    pub(super) fn text<'a>(&'a self, side: usize, page: usize, cache: &Cache<'a>) -> Result<Page> {
        let source = self.page(side, page).context("No such page")?;
        caught(|| {
            let (width, height) = source.render_dimensions();
            let mut state = Context::new(
                source.initial_transform(true).to_kurbo(),
                Rect::new(0., 0., width.into(), height.into()),
                cache,
                source.xref(),
                Default::default(),
            );
            let mut reader = Reader::default();
            interpret_page(source, &mut state, &mut reader);
            reader.page
        })
        .with_context(|| format!("Page {} can’t be read", page + 1))
    }
}

impl Glyph {
    pub fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    // How far to the right and up a point is, where one is all of the letter.
    fn inside(&self, point: Pos2) -> Vec2 {
        let (along, up, to) = (self.along, self.up, point - self.at);
        let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
        let area = cross(along, up);
        if area == 0. {
            return Vec2::INFINITY;
        }
        vec2(cross(to, up), cross(along, to)) / area
    }

    fn distance(&self, point: Pos2) -> f32 {
        let inside = self.inside(point);
        if !inside.is_finite() {
            return f32::INFINITY;
        }
        let over = inside - inside.clamp(Vec2::ZERO, Vec2::splat(1.));
        // Another line is further away than another word.
        (self.along * over.x).length() + 4. * (self.up * over.y).length()
    }
}

impl Page {
    /// Whether there is text at this point. The gaps in a line and between two
    /// of them belong to it.
    pub fn touches(&self, point: Pos2) -> bool {
        self.nearest(point).is_some_and(|glyph| {
            let inside = glyph.inside(point);
            let size = glyph.up.length() / glyph.along.length().max(f32::MIN_POSITIVE);
            (-0.5..=1.5).contains(&inside.y) && (-size..=1. + size).contains(&inside.x)
        })
    }

    fn nearest(&self, point: Pos2) -> Option<&Glyph> {
        let all = self.glyphs.iter();
        all.min_by(|a, b| a.distance(point).total_cmp(&b.distance(point)))
    }

    /// The place between two letters that is closest to this point.
    pub fn caret(&self, point: Pos2) -> usize {
        self.nearest(point).map_or(0, |glyph| {
            let range = glyph.range();
            if glyph.inside(point).x < 0.5 {
                range.start
            } else {
                range.end
            }
        })
    }

    pub fn word(&self, point: Pos2) -> Range<usize> {
        use unicode_segmentation::UnicodeSegmentation;
        let Some(glyph) = self.nearest(point) else {
            return 0..0;
        };
        let at = glyph.start as usize;
        let mut words = self.text.split_word_bound_indices();
        let word = words.find(|(start, word)| (*start..start + word.len()).contains(&at));
        word.map_or(0..0, |(start, word)| start..start + word.len())
    }

    pub fn line(&self, point: Pos2) -> Range<usize> {
        let Some(line) = self.nearest(point).map(|glyph| glyph.line) else {
            return 0..0;
        };
        let start = self.glyphs.partition_point(|glyph| glyph.line < line);
        let end = self.glyphs.partition_point(|glyph| glyph.line <= line);
        self.glyphs[start].range().start..self.glyphs[end - 1].range().end
    }

    /// What to paint for this part of the text, a shape for each line.
    pub fn areas(&self, part: Range<usize>) -> Vec<[Pos2; 4]> {
        let first = (self.glyphs).partition_point(|glyph| glyph.range().end <= part.start);
        let glyphs = &self.glyphs[first..];
        let glyphs = &glyphs[..glyphs.partition_point(|glyph| glyph.range().start < part.end)];
        let lines = glyphs.chunk_by(|a, b| a.line == b.line);
        let area = |line: &[Glyph]| {
            let highest = |a: &Glyph, b: &Glyph| a.up.length_sq().total_cmp(&b.up.length_sq());
            let highest = line.iter().copied().max_by(highest).unwrap();
            let [first, last] = [line[0], line[line.len() - 1]];
            // All as high as the largest, from a common lower edge.
            let down = highest.up.normalized();
            let lowest = line.iter().map(|glyph| (glyph.at - first.at).dot(down));
            let lower = down * lowest.fold(0., f32::min);
            let start = first.at + lower;
            let end = last.at + last.along;
            let end = end + down * (start - end).dot(down);
            [start, end, end + highest.up, start + highest.up]
        };
        lines.map(area).collect()
    }
}

#[derive(Default)]
struct Reader {
    page: Page,
    // What was drawn last, the size of its letters and where their line goes. A
    // space can be a letter without any width.
    size: f32,
    way: Vec2,
    run: Vec<(String, Pos2)>,
}

fn place(transform: Affine, x: f64, y: f64) -> Pos2 {
    let point = transform * Point::new(x, y);
    pos2(point.x as f32, point.y as f32)
}

// Some fonts have a single character for letters that they draw as one.
fn letters(text: &mut String, c: char) {
    let parts = match c {
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        c if c.is_control() => "\u{fffd}",
        c if c.is_whitespace() => " ",
        c => return text.push(c),
    };
    text.push_str(parts);
}

impl Reader {
    fn add(&mut self, text: &str, at: Pos2, along: Vec2, up: Vec2, way: Vec2) {
        let size = up.length();
        let page = &mut self.page;
        let mut line = 0;
        if let Some(last) = page.glyphs.last() {
            line = last.line;
            let before = self.way;
            let step = at - (last.at + last.along);
            let (on, off) = (step.dot(before), step.dot(last.up.normalized()));
            let size = self.size.max(size);
            let turned = way.dot(before) < 0.9;
            if turned || off.abs() > 0.5 * size || on < -0.6 * size || !step.is_finite() {
                line += 1;
                // One between two words, whether the line has ended or not.
                if page.text.ends_with(' ') {
                    page.text.pop();
                    page.glyphs.pop();
                }
                if !page.text.is_empty() && !page.text.ends_with('\n') {
                    page.text.push('\n');
                }
            } else if on > 0.17 * size && !page.text.ends_with(' ') && text != " " {
                page.text.push(' ');
            }
        }
        if text == " " && (page.text.is_empty() || page.text.ends_with([' ', '\n'])) {
            return;
        }
        let start = page.text.len();
        page.text.push_str(text);
        let (Ok(start), Ok(end)) = (u32::try_from(start), u32::try_from(page.text.len())) else {
            return;
        };
        (self.size, self.way) = (size, way);
        page.glyphs.push(Glyph {
            start,
            end,
            line,
            at,
            along,
            up,
        });
    }
}

/// How far a drawing reaches.
#[derive(Default)]
struct Extent(Option<Rect>);

impl Extent {
    fn add(&mut self, area: Rect) {
        self.0 = Some(self.0.map_or(area, |all| all.union(area)));
    }
}

impl<'a> Device<'a> for Extent {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, _: &DrawMode) {
        self.add(
            props
                .transform
                .transform_rect_bbox(kurbo::Shape::bounding_box(path)),
        );
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let area = Rect::new(0., 0., image.width().into(), image.height().into());
        self.add(props.transform.transform_rect_bbox(area));
    }
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

impl<'a> Device<'a> for Reader {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let mut all = vec![];
        // A letter that is a drawing of its own has no common size. What is
        // drawn for it says how large it is.
        let drawn = |glyph: &Shape<'a>| match glyph {
            Shape::Outline(_) => None,
            Shape::Type3(glyph) => {
                let mut extent = Extent::default();
                let here = Affine::IDENTITY;
                glyph.interpret(&mut extent, here, here, &props.paint);
                extent.0
            }
        };
        let drawn: Vec<_> = run.glyphs().iter().map(|glyph| drawn(glyph)).collect();
        let whole = drawn.iter().flatten().copied().reduce(|a, b| a.union(b));
        let (below, above) = whole.map_or((BELOW, ABOVE), |whole| (whole.y0, whole.y1));
        for (glyph, drawn) in run.glyphs().iter().zip(drawn) {
            let transform = props.transform * glyph.transform();
            let width = match &**glyph {
                Shape::Outline(glyph) => glyph.advance_width().map_or(WIDTH, f64::from),
                Shape::Type3(_) => drawn.map_or(0., |drawn| drawn.x1),
            };
            let at = place(transform, 0., below);
            let along = place(transform, width, below) - at;
            let up = place(transform, 0., above) - at;
            let way = place(transform, 1000., below) - at;
            let mut text = String::new();
            match glyph.as_unicode() {
                Some(BfString::Char(c)) => letters(&mut text, c),
                Some(BfString::String(all)) => all.chars().for_each(|c| letters(&mut text, c)),
                None => text.push(char::REPLACEMENT_CHARACTER),
            }
            all.push((text, at, along, up, way.normalized()));
        }
        // The same text again at the same place is its outline or its shadow.
        let again = self.run.len() == all.len()
            && self.run.iter().zip(&all).all(|(old, new)| {
                old.0 == new.0 && (old.1 - new.1).length() < 0.1 * new.3.length()
            });
        if again {
            return;
        }
        self.run = (all.iter())
            .map(|(text, at, ..)| (text.clone(), *at))
            .collect();
        for (text, at, along, up, way) in all {
            self.add(&text, at, along, up, way);
        }
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Pages with these instructions. F1 is a common font, F2 draws a square
    /// for each `a`, in units of its own.
    pub fn document(pages: &[&str]) -> Vec<u8> {
        let kids: String = (0..pages.len())
            .map(|i| format!("{} 0 R ", 6 + 2 * i))
            .collect();
        let mut out = format!(
            "%PDF-1.4\n1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj\n\
             2 0 obj <</Type/Pages/MediaBox[0 0 400 200]/Kids[{kids}]/Count {}\
             /Resources<</Font<</F1 3 0 R/F2 4 0 R>>>>>> endobj\n\
             3 0 obj <</Type/Font/Subtype/Type1/BaseFont/Helvetica>> endobj\n\
             4 0 obj <</Type/Font/Subtype/Type3/FontBBox[0 0 5 5]/FontMatrix[.2 0 0 .2 0 0]\
             /CharProcs<</a 5 0 R/space 3 0 R>>/Encoding<</Type/Encoding/Differences[32/space 97/a]>>\
             /FirstChar 97/LastChar 97/Widths[5]/Resources<<>>>> endobj\n\
             5 0 obj <</Length 29>> stream\n5 0 0 0 5 5 d1 0 0 5 5 re f  \nendstream endobj\n",
            pages.len()
        );
        for (i, draw) in pages.iter().enumerate() {
            let page = 6 + 2 * i;
            let content = page + 1;
            out += &format!(
                "{page} 0 obj <</Type/Page/Parent 2 0 R/Contents {content} 0 R>> endobj\n\
                 {content} 0 obj <</Length {}>> stream\n{draw}\nendstream endobj\n",
                draw.len()
            );
        }
        (out + "trailer <</Root 1 0 R>>\n").into_bytes()
    }

    fn read(draw: &str) -> Page {
        let pdf = super::super::Pdf::new(document(&[draw])).unwrap();
        Files([None, Some(pdf)])
            .text(1, 0, &Cache::default())
            .unwrap()
    }

    #[test]
    fn distances_make_words_and_lines() {
        for (draw, text) in [
            // Moved a little to look better, and as far as a space is wide.
            (
                "BT /F1 20 Tf 20 150 Td [(W) 80 (ord) -300 (next)] TJ ET",
                "Word next",
            ),
            (
                "BT /F1 20 Tf 20 150 Td (one ) Tj 0 -24 Td (two) Tj 200 0 Td (3) Tj ET",
                "one\ntwo 3",
            ),
            // An outline around the same letters.
            ("BT /F1 20 Tf 2 Tr 20 150 Td (both) Tj ET", "both"),
            // What a scanner has recognized below its picture.
            ("BT /F1 20 Tf 3 Tr 20 150 Td (unseen) Tj ET", "unseen"),
            // Higher, but in the same line.
            (
                "BT /F1 20 Tf 20 150 Td (x) Tj 6 Ts /F1 12 Tf (2) Tj ET",
                "x2",
            ),
            (
                "BT 0 1 -1 0 200 20 Tm /F1 20 Tf (up) Tj 0 -24 Td (on) Tj ET",
                "up\non",
            ),
            ("BT /F2 20 Tf 20 150 Td (aa) Tj ET", "aa"),
            ("BT /F2 20 Tf 20 150 Td [(a ) -400 (a)] TJ ET", "a a"),
            ("20 20 50 50 re f", ""),
        ] {
            assert_eq!(read(draw).text, text, "{draw}");
        }
    }

    #[test]
    fn a_point_is_at_a_letter_wherever_the_text_goes() {
        let page = read("BT /F1 20 Tf 20 150 Td (Two words) Tj 0 -24 Td (below) Tj ET");
        // From the top of the page, as on screen.
        let (first, below) = (pos2(75., 45.), pos2(22., 70.));
        assert_eq!(&page.text[page.word(first)], "words");
        assert_eq!(&page.text[page.line(first)], "Two words");
        assert_eq!(page.caret(below), "Two words\n".len());
        assert!(page.touches(first) && page.touches(below));
        assert!(!page.touches(pos2(300., 45.)) && !page.touches(pos2(75., 120.)));
        let areas = page.areas(4..13);
        assert_eq!(areas.len(), 2);
        // It starts at the second word, 20 points high.
        assert!((areas[0][0].x - 62.).abs() < 5.);
        assert!((areas[0][0].y - areas[0][3].y - 20.).abs() < 0.1);

        let up = read("BT 0 1 -1 0 200 20 Tm /F1 20 Tf (turned) Tj ET");
        assert_eq!(&up.text[up.word(pos2(195., 160.))], "turned");
        let square = read("BT /F2 20 Tf 20 150 Td (aa) Tj ET");
        let area = square.areas(0..2);
        assert!((area[0][2] - pos2(60., 30.)).length() < 0.1, "{area:?}");
    }
}
