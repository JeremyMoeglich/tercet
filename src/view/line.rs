use crate::{
    document::{Line, Spans},
    selection::{byte_at, columns},
    theme::*,
    wrap::Piece,
};
use eframe::egui::{text::LayoutJob, *};
use std::{ops::Range, sync::Arc};

// A scissor rect clips pixels, but egui still builds and uploads the mesh
// for every glyph. Keep a slice around the viewport for long lines.
// Measure mixed scripts with the font shaper, including font fallback.
pub(super) struct Strip {
    galley: Arc<Galley>,
    origin: Pos2,
    pub bytes: Range<usize>,
    first: usize,
    advance: f32,
    left: f32,
    cells: Vec<Rangef>,
}

// Some shaped runs (including Arabic and Thai with system fonts) produce
// more glyphs than source characters. A glyph index after such a run could
// put an edit in a different word. In this case only, map the painted words
// to their source graphemes and leave the original shaping intact.
fn cells(painter: &Painter, galley: &Galley, advance: f32) -> Vec<Rangef> {
    use unicode_bidi::{BidiClass, bidi_class};
    use unicode_segmentation::UnicodeSegmentation;
    let s = galley.text();
    if s.is_ascii() || s.chars().count() == galley.rows.first().map_or(0, |row| row.glyphs.len()) {
        return Vec::new();
    }
    let width = |part: &str| {
        if part.is_ascii() {
            part.len() as f32 * advance
        } else {
            painter
                .layout_no_wrap(part.into(), FontId::monospace(14.), CODE)
                .size()
                .x
        }
    };
    let rtl = |s: &str| s.starts_with(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL));
    let mut cells = Vec::new();
    let mut parts = s.grapheme_indices(true).peekable();
    let mut left = 0.;
    while let Some(&(start, first)) = parts.peek() {
        let reverse = rtl(first);
        let base = cells.len();
        let mut size = 0.;
        while let Some((_, g)) = parts.next_if(|&(_, g)| rtl(g) == reverse) {
            let next = size + width(g);
            cells.extend(std::iter::repeat_n(
                Rangef::new(size, next),
                g.chars().count(),
            ));
            size = next;
        }
        let end = parts.peek().map_or(s.len(), |p| p.0);
        let w = width(&s[start..end]);
        let at = |v| {
            let x = v * w / size.max(0.01);
            left + if reverse { w - x } else { x }
        };
        for cell in &mut cells[base..] {
            *cell = Rangef::new(at(cell.min), at(cell.max));
        }
        left += w;
    }
    cells
}

fn offset(g: &Galley, index: usize) -> f32 {
    g.pos_from_cursor(text::CCursor::new(index)).left()
}

// Use stable grapheme-aligned chunks when measuring past the viewport.
// The shaper can reuse a repeated block. ASCII runs need no shaping.
fn boundary(text: &str, size: usize) -> usize {
    if text.len() <= size {
        return text.len();
    }
    let end = text.floor_char_boundary(size - 1);
    unicode_segmentation::GraphemeCursor::new(end, text.len(), true)
        .next_boundary(text, 0)
        .expect("complete string")
        .unwrap_or(text.len())
}

fn prefix(painter: &Painter, raw: &str, target: f32, advance: f32) -> (usize, f32) {
    let (mut bytes, mut x) = (0, 0.);
    while bytes < raw.len() && x < target {
        let block = &raw[bytes..];
        let block = &block[..boundary(block, 512)];
        let width = if block.is_ascii() {
            columns(block) as f32 * advance
        } else {
            // ASCII IDs and numbers have fixed width. Normalize them in
            // off-screen blocks so differing records share font layout.
            let mut glyphs = String::with_capacity(block.len());
            for ch in block.chars() {
                match ch {
                    '\t' => glyphs.push_str("    "),
                    c if c.is_ascii_alphanumeric() => glyphs.push('M'),
                    _ => glyphs.push(ch),
                }
            }
            painter
                .layout_no_wrap(glyphs, FontId::monospace(14.), CODE)
                .size()
                .x
        };
        if x + width > target {
            break;
        }
        bytes += block.len();
        x += width;
    }
    (bytes, x)
}

impl Strip {
    pub fn new(
        painter: &Painter,
        line: &Line,
        piece: &Piece,
        spans: Option<&Spans>,
        clip: Rect,
        dx: f32,
        advance: f32,
    ) -> Self {
        let mut bytes = piece.bytes.clone();
        let raw = &line.raw[bytes.clone()];
        let shape = |range| painter.layout_job(layout(line, range, spans));
        let mut first = 0;
        let mut left = 0.;
        let galley = if raw.len() <= 256 {
            shape(bytes.clone())
        } else if raw.is_ascii() {
            // Round outward to stable blocks so a small scroll reuses the same galley.
            let start = ((dx / advance) as usize).saturating_sub(32) / 64 * 64;
            let end = (((dx + clip.width()) / advance) as usize + 32).next_multiple_of(64);
            if !raw.contains('\t') {
                bytes.end = bytes.start + end.min(raw.len());
                first = start.min(raw.len());
                bytes.start += first;
            } else {
                bytes.end = bytes.start + byte_at(raw, end);
                bytes.start += byte_at(raw, start);
                first = columns(&line.raw[piece.bytes.start..bytes.start]);
            }
            left = first as f32 * advance;
            shape(bytes.clone())
        } else {
            let (skip, x) = prefix(painter, raw, dx - 16., advance);
            first = columns(&raw[..skip]);
            left = x;
            bytes.start += skip;
            let mut size = 512;
            loop {
                bytes.end = bytes.start + boundary(&raw[skip..], size);
                let visible = shape(bytes.clone());
                if bytes.end == piece.bytes.end || left + visible.size().x > dx + clip.width() + 16.
                {
                    break visible;
                }
                size *= 2;
            }
        };
        let origin = pos2(
            clip.left() + 4. + piece.indent as f32 * advance + (left - dx),
            clip.center().y - galley.size().y * 0.5,
        );
        Self {
            cells: cells(painter, &galley, advance),
            galley,
            origin,
            bytes,
            first,
            advance,
            left,
        }
    }

    // Put the link in spare space after the source. It doesn't affect
    // wrapping, selection or the width of the scrollable document.
    pub fn move_label(
        &self,
        code: &Painter,
        hit: &crate::search::Hit,
        link: &crate::moves::Link,
        y: f32,
    ) -> Rect {
        let clip = code.clip_rect();
        let left = (self.x(usize::MAX) + 24.).max(clip.left() + 16.);
        let room = clip.right() - left - 8.;
        let (verb, notes) = match (link.in_place, link.edited) {
            (true, true) => ("Reindented", " · edited"),
            (true, false) => ("Reindented", ""),
            _ => ("Moved", link.notes()),
        };
        let place = if link.within {
            "line "
        } else {
            &format!("{}:", hit.other_name(&link.path))
        };
        let direction = link.direction();
        let line = link.there.start + 1;
        let text = format!("{verb} {direction} {place}{line}{notes}");
        let mut job = LayoutJob::simple_singleline(text, FontId::proportional(12.), MOVE_INK);
        job.wrap = text::TextWrapping::truncate_at_width(room);
        let title = code.layout_job(job);
        if title.elided && room < 120. {
            return Rect::NOTHING;
        }
        let rect = Rect::from_min_size(pos2(left, y - title.size().y * 0.5), title.size());
        code.galley(rect.min, title, MOVE_INK);
        rect.expand(4.)
    }

    pub fn contains(&self, x: f32) -> bool {
        x >= self.origin.x && x < self.origin.x + self.galley.size().x
    }

    // Carets snap to the nearest edge. Words and links target the
    // grapheme under the pointer, even on its trailing half.
    pub fn hit(&self, x: f32) -> (usize, usize) {
        let x = x - self.origin.x;
        if let Some((i, cell)) = self
            .cells
            .iter()
            .enumerate()
            .find(|(_, c)| c.as_positive().contains(x))
        {
            let mut end = i + 1;
            while self.cells.get(end) == Some(cell) {
                end += 1;
            }
            let edge = if (x - cell.min).abs() < (x - cell.max).abs() {
                i
            } else {
                end
            };
            return (self.first + edge, self.first + i);
        }
        let col = usize::from(
            self.galley
                .cursor_from_pos(vec2(x, self.galley.size().y * 0.5))
                .index,
        );
        let col = col.min(self.count());
        let index = col.saturating_sub(usize::from(offset(&self.galley, col) > x));
        (self.first + col, self.first + index)
    }

    pub fn span(&self, span: &Range<usize>) -> (f32, f32) {
        if !self.cells.is_empty() && span.start < span.end {
            let local = |v: usize| v.saturating_sub(self.first).min(self.cells.len());
            let pixels = self.cells[local(span.start)..local(span.end)]
                .iter()
                .map(|r| r.as_positive())
                .fold(Rangef::NOTHING, Rangef::union);
            if pixels.min <= pixels.max {
                return (self.origin.x + pixels.min, self.origin.x + pixels.max);
            }
        }
        (self.x(span.start), self.x(span.end))
    }

    pub fn x(&self, index: usize) -> f32 {
        if index == usize::MAX {
            return self.origin.x + self.galley.size().x + 5.;
        }
        if self.measured(index) {
            let local = index - self.first;
            if !self.cells.is_empty() {
                return self.origin.x
                    + self
                        .cells
                        .get(local)
                        .map_or(self.galley.size().x, |cell| cell.min);
            }
            return self.origin.x + offset(&self.galley, local);
        }
        self.origin.x + (index as f32 - self.first as f32) * self.advance
    }

    fn count(&self) -> usize {
        if self.cells.is_empty() {
            self.galley.rows.first().map_or(0, |row| row.glyphs.len())
        } else {
            self.cells.len()
        }
    }

    fn measured(&self, index: usize) -> bool {
        index >= self.first && index - self.first <= self.count()
    }

    // Only a jump needs the exact width of offscreen text. Painting a
    // selection or change that crosses the viewport only needs its direction.
    pub fn target(&self, painter: &Painter, raw: &str, index: usize) -> f32 {
        if index == usize::MAX || self.measured(index) || raw.is_ascii() {
            return self.x(index);
        }
        let before = &raw[..byte_at(raw, index)];
        self.origin.x - self.left + prefix(painter, before, f32::INFINITY, self.advance).1
    }

    pub fn paint(self, code: &Painter, line: &Line, y: f32, spaces: bool, missing: bool) {
        if spaces {
            self.whitespace(code, line, y);
        }
        if missing && self.bytes.end == line.raw.len() {
            let at = pos2(self.x(usize::MAX), y);
            let text = code.layout_no_wrap("No newline".into(), FontId::proportional(11.), DIM);
            if at.x + text.size().x + 6. <= code.clip_rect().right() {
                code.galley(at + vec2(4., -text.size().y * 0.5), text, DIM);
            } else if at.x <= code.clip_rect().right() - 5. {
                let center = pos2((at.x + 3.).min(code.clip_rect().right() - 5.), y);
                code.circle_stroke(center, 4., Stroke::new(1.25, DIM));
                code.hline((center.x - 2.)..=(center.x + 2.), y, Stroke::new(1.25, DIM));
            }
        }
        code.galley(self.origin, self.galley, CODE);
    }

    fn whitespace(&self, p: &Painter, line: &Line, y: f32) {
        let raw = &line.raw[self.bytes.clone()];
        let trailing = line.raw.trim_end_matches([' ', '\t']).len();
        let mut col = self.first;
        for (i, ch) in raw.char_indices() {
            let start = col;
            col += if ch == '\t' { 4 } else { 1 };
            if !matches!(ch, ' ' | '\t') {
                continue;
            }
            let a = self.x(start);
            if a > p.clip_rect().right() {
                break;
            }
            let b = self.x(col);
            if b < p.clip_rect().left() {
                continue;
            }
            let color = if self.bytes.start + i >= trailing {
                MINUS
            } else {
                GUTTER.gamma_multiply(0.75)
            };
            if ch == '\t' {
                let right = pos2(b - 4., y);
                p.line_segment([pos2(a + 4., y), right], Stroke::new(1., color));
                for dy in [-3., 3.] {
                    p.line_segment([right, right + vec2(-4., dy)], Stroke::new(1., color));
                }
            } else {
                p.circle_filled(pos2((a + b) * 0.5, y), 1.15, color);
            }
        }
        if self.bytes.end == line.raw.len() && !line.ending.is_empty() {
            let ending = if line.ending == "\r\n" { "CRLF" } else { "LF" };
            p.text(
                pos2(self.x(usize::MAX), y),
                Align2::LEFT_CENTER,
                ending,
                FontId::monospace(9.5),
                GUTTER,
            );
        }
    }
}

fn layout(line: &Line, bytes: Range<usize>, spans: Option<&Spans>) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut append = |s: &str, c: Color32| {
        let format = TextFormat::simple(FontId::monospace(14.), c);
        if s.contains('\t') {
            job.append(&s.replace('\t', "    "), 0., format);
        } else {
            job.append(s, 0., format);
        }
    };
    let mut start = bytes.start;
    let spans = spans.map(Vec::as_slice).unwrap_or_default();
    for &(end, color) in &spans[spans.partition_point(|&(end, _)| end <= start)..] {
        let end = end.min(bytes.end);
        if start < end {
            append(&line.raw[start..end], color);
            start = end;
        }
        if start == bytes.end {
            break;
        }
    }
    if start < bytes.end || bytes.is_empty() {
        append(&line.raw[start..bytes.end], CODE);
    }
    job
}
