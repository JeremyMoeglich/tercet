// A file overview drawn as one cached GPU mesh. Only the viewport overlay
// moves on scroll. Small changes get a lane even between sampled lines.
use crate::{
    document::{Row, Styles, Text},
    moves::{self, Link, Mark},
    pages::{Book, ROWS},
    scroll::Extent,
    theme::*,
    wrap::Flow,
};
use eframe::egui::{Mesh, Rect, Shape, Ui, pos2, vec2};
use std::sync::{Arc, OnceLock, Weak};

#[derive(Default)]
pub struct Overview {
    mesh: Option<((Rect, f32), Arc<Mesh>)>,
    flow: Weak<Flow>,
    colored: bool,
    moves: Option<Arc<[Link]>>,
    marks_only: bool,
    tail: usize,
    book: Weak<Book>,
    count: usize,
    samples: Arc<OnceLock<Vec<Sample>>>,
}

pub enum Ink<'a> {
    Marks,
    Changes,
    Source(Option<&'a Styles>),
}

struct Sample {
    text: String,
    changes: [bool; 2],
}

impl Overview {
    fn sample(&mut self, ui: &Ui, book: &Arc<Book>, extent: Extent) {
        let key = Arc::downgrade(book);
        let done = book.count().is_ok_and(|(_, done)| done);
        if key.ptr_eq(&self.book)
            && ((extent.count == self.count && extent.tail_rows == self.tail)
                || (!done && extent.count < self.count * 2))
        {
            return;
        }
        self.book = key.clone();
        self.count = extent.count;
        self.tail = extent.tail_rows;
        self.mesh = None;
        self.samples = Arc::default();
        let slot = Arc::downgrade(&self.samples);
        let ctx = ui.ctx().clone();
        let marks_only = self.marks_only;
        std::thread::spawn(move || {
            const N: usize = 1024;
            let blocks = (extent.count - 1) as f64 + extent.tail_rows as f64 / ROWS as f64;
            let mut samples = Vec::with_capacity(N);
            for i in 0..N {
                let Some(book) = key.upgrade() else { return };
                if slot.strong_count() == 0 {
                    return;
                }
                let at = |i| blocks * i as f64 / N as f64;
                let block = at(i);
                let text = if marks_only {
                    String::new()
                } else {
                    book.sample(block as usize, block.fract())
                        .unwrap_or_default()
                };
                let first = (block * 64.) as usize;
                let end = (at(i + 1) * 64.).ceil() as usize;
                let changes = [0, 1].map(|s| book.change_at(s, first, end));
                samples.push(Sample { text, changes });
            }
            if let Some(slot) = slot.upgrade() {
                let _ = slot.set(samples);
                ctx.request_repaint();
            }
        });
    }

    pub fn paint(
        &mut self,
        ui: &Ui,
        rect: Rect,
        (text, rows, links): (&Text, &[Row], Option<&Arc<[Link]>>),
        ink: Ink<'_>,
        flow: &Arc<Flow>,
        extent: Extent,
    ) {
        let painter = ui.painter().with_clip_rect(rect);

        let marks_only = matches!(ink, Ink::Marks);
        let styles = match ink {
            Ink::Source(styles) => styles,
            _ => None,
        };
        let paged = extent.count > 1;
        if marks_only != self.marks_only {
            *self = Self {
                marks_only,
                ..Default::default()
            };
        }
        if paged {
            self.sample(ui, text.book.as_ref().unwrap(), extent);
            if self.samples.get().is_none() {
                return;
            }
        } else {
            let key = Arc::downgrade(flow);
            let colored = styles.is_some_and(|s| s.complete());
            let ends = |links: Option<&Arc<[Link]>>| links.map(Arc::as_ptr);
            if !self.flow.ptr_eq(&key)
                || colored != self.colored
                || ends(self.moves.as_ref()) != ends(links)
                || self.count != 0
            {
                *self = Self {
                    flow: key,
                    colored,
                    moves: links.cloned(),
                    marks_only,
                    ..Default::default()
                };
            }
        }
        let pixel = 1. / painter.pixels_per_point();
        let key = (rect, pixel);
        if self.mesh.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut mesh = Mesh::default();
            let total = if paged {
                self.samples.get().unwrap().len()
            } else {
                flow.start(rows.len())
            };
            // These are raw mesh quads. A subpixel stroke can miss every
            // pixel center for hundreds of consecutive rows on resize.
            let pixels = (rect.height() / pixel).max(1.) as usize;
            let n = total.min(pixels);
            let step = rect.height() / n.max(1) as f32;
            let height = if n == pixels {
                step
            } else {
                (step * 0.69).min(2.).max(pixel)
            };
            let mut changes = vec![[Mark::Same; 2]; n];
            // The samples of a paged file know its changes but not its moves.
            if !paged {
                let links = links.map_or(&[][..], |links| links);
                let compare = !matches!(ink, Ink::Source(_));
                for (i, row) in rows.iter().enumerate() {
                    let marks = [0, 1].map(|side| {
                        row.line(side).map_or(Mark::Same, |n| {
                            let diff = compare.then_some(row.changed);
                            moves::mark(links, side, text.number(side, n), diff).0
                        })
                    });
                    if marks == [Mark::Same; 2] {
                        continue;
                    }
                    let start = flow.start(i) * n / total;
                    let end = (flow.start(i + 1) * n).div_ceil(total);
                    for lanes in &mut changes[start..end] {
                        for side in 0..2 {
                            lanes[side] = lanes[side].max(marks[side]);
                        }
                    }
                }
            }
            let lane = if marks_only {
                rect.left() + 1.
            } else {
                rect.right() - 7.
            };
            let samples = self.samples.get();
            for (i, mut changed) in changes.into_iter().enumerate() {
                let first = i * total / n;
                let last = (i + 1) * total / n;
                let y = rect.top() + i as f32 * step;
                if let Some(samples) = samples {
                    for sample in &samples[first..last] {
                        for side in 0..2 {
                            if sample.changes[side] {
                                changed[side] = Mark::Changed;
                            }
                        }
                    }
                }
                for side in 0..2 {
                    if changed[side] != Mark::Same {
                        mesh.add_colored_rect(
                            Rect::from_min_size(
                                pos2(lane + side as f32 * 3., y),
                                vec2(2.5, step.max(2.)),
                            ),
                            if changed[side] == Mark::Moved {
                                MOVE_INK.gamma_multiply(0.6)
                            } else {
                                DIFF[side].sign
                            },
                        );
                    }
                }
                if marks_only {
                    continue;
                }
                let (raw, colors, offset, indent) = if let Some(samples) = samples {
                    (samples[first].text.as_str(), None, 0, 0)
                } else {
                    let row = flow.row(first);
                    if flow.hidden(row).is_some() && changed == [Mark::Same; 2] {
                        continue;
                    }
                    let part = first - flow.start(row);
                    let r = rows[row];
                    let side =
                        usize::from(r.b.is_some() && (r.a.is_none() || flow.pieces(row, 1) > part));
                    let index = r.line(side).unwrap();
                    let line = &text.lines[side][index];
                    let piece = flow.piece(row, side, part, line.raw.len());
                    let start = piece.bytes.start;
                    (
                        &line.raw[piece.bytes],
                        styles.and_then(|s| s.get(side, index)),
                        start,
                        piece.indent,
                    )
                };
                let ink = match changed {
                    [Mark::Changed, Mark::Changed] => ACCENT.gamma_multiply(0.82),
                    [Mark::Changed, _] => MINUS.gamma_multiply(0.82),
                    [_, Mark::Changed] => PLUS.gamma_multiply(0.82),
                    [Mark::Same, Mark::Same] => DIM.gamma_multiply(0.45),
                    _ => MOVE_INK.gamma_multiply(0.6),
                };
                let cell = ((rect.width() - 13.) / 92.).max(0.65);
                let mut x = rect.left() + 6. + indent as f32 * cell;
                let mut run = None;
                for (byte, ch) in raw.char_indices().chain(std::iter::once((raw.len(), ' '))) {
                    let full = x + cell > rect.right() - 8.;
                    if ch.is_whitespace() || full {
                        if let Some((start, color)) = run.take() {
                            mesh.add_colored_rect(
                                Rect::from_min_size(
                                    pos2(start, y + (step - height) * 0.5),
                                    vec2(x - start, height),
                                ),
                                color,
                            );
                        }
                        if full {
                            break;
                        }
                    } else if run.is_none() {
                        let color = colors
                            .and_then(|c| {
                                c.get(c.partition_point(|&(end, _)| end <= byte + offset))
                            })
                            .map_or(ink, |&(_, c)| c.gamma_multiply(0.55));
                        run = Some((x, color));
                    }
                    x += if ch == '\t' { 4. * cell } else { cell };
                }
            }
            self.mesh = Some((key, Arc::new(mesh)));
        }
        painter.add(Shape::Mesh(self.mesh.as_ref().unwrap().1.clone()));
    }
}
