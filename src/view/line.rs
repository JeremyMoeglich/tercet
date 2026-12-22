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
    measured: Option<Arc<Galley>>,
}

fn column(g: &Galley, x: f32) -> usize {
    usize::from(g.cursor_from_pos(vec2(x, g.size().y * 0.5)).index)
}

fn offset(g: &Galley, index: usize) -> f32 {
    g.pos_from_cursor(text::CCursor::new(index)).left()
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
        let mut measured = None;
        if raw.len() > 256 {
            if !raw.is_ascii() {
                measured = Some(shape(bytes.clone()));
            }
            // Round outward to stable blocks so a small scroll reuses the same galley.
            let at = |x| {
                measured
                    .as_ref()
                    .map_or_else(|| (x / advance) as usize, |g| column(g, x))
            };
            let start = at(dx).saturating_sub(32) / 64 * 64;
            let end = (at(dx + clip.width()) + 32).next_multiple_of(64);
            if measured.is_none() && !raw.contains('\t') {
                bytes.end = bytes.start + end.min(raw.len());
                first = start.min(raw.len());
                bytes.start += first;
            } else {
                bytes.end = bytes.start + byte_at(raw, end);
                bytes.start += byte_at(raw, start);
                first = columns(&line.raw[piece.bytes.start..bytes.start]);
            }
            left = measured
                .as_ref()
                .map_or_else(|| first as f32 * advance, |g| offset(g, first));
        }
        let galley = if bytes == piece.bytes
            && let Some(full) = measured.take()
        {
            full
        } else {
            shape(bytes.clone())
        };
        let origin = pos2(
            clip.left() + 4. + piece.indent as f32 * advance + (left - dx),
            clip.center().y - galley.size().y * 0.5,
        );
        Self {
            galley,
            origin,
            bytes,
            first,
            advance,
            measured,
        }
    }

    // Put the link in spare space after the source. It doesn't affect
    // wrapping, selection or the width of the scrollable document.
    pub fn move_label(&self, code: &Painter, link: &crate::moves::Link, y: f32) -> Rect {
        let clip = code.clip_rect();
        let left = (self.x(usize::MAX) + 24.).max(clip.left() + 16.);
        if clip.right() - left < 64. {
            return Rect::NOTHING;
        }
        let text = format!(
            "Moved {} {}:{}{}",
            link.direction(),
            link.path,
            link.there.start + 1,
            if link.edited { " · edited" } else { "" }
        );
        let title = code.layout_no_wrap(text, FontId::proportional(12.), MOVE_INK);
        if left + title.size().x + 8. > clip.right() {
            return Rect::NOTHING;
        }
        let rect = Rect::from_min_size(pos2(left, y - title.size().y * 0.5), title.size());
        code.galley(rect.min, title, MOVE_INK);
        rect.expand(4.)
    }

    pub fn contains(&self, x: f32) -> bool {
        x >= self.origin.x && x < self.origin.x + self.galley.size().x
    }

    pub fn column(&self, x: f32) -> usize {
        self.first + column(&self.galley, x - self.origin.x)
    }

    pub fn x(&self, index: usize) -> f32 {
        if index == usize::MAX {
            return self.origin.x + self.galley.size().x + 5.;
        }
        // Jumps, End and Find must also place targets outside the slice.
        if index >= self.first
            && index - self.first <= self.galley.rows.first().map_or(0, |row| row.glyphs.len())
        {
            return self.origin.x + offset(&self.galley, index - self.first);
        }
        let dx = match &self.measured {
            Some(g) => offset(g, index) - offset(g, self.first),
            None => (index as f32 - self.first as f32) * self.advance,
        };
        self.origin.x + dx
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
