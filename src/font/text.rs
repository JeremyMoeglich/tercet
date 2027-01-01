//! Lays out the reader's text with the font itself. Every letter comes from it,
//! also one that it doesn't have.
use anyhow::{Context, Result};
use harfrust::{Buffer, Direction, Script, ShapeOptions, ShaperFont};
use read_fonts::model::Font;
use std::ops::Range;
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

/// Where a glyph goes, in pixels. The baseline belongs to the line.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub glyph: u32,
    pub x: f32,
    pub y: f32,
}

/// How far a line goes up and down from its baseline, and to the next one.
#[derive(Clone, Copy)]
pub struct Height {
    pub above: f32,
    pub below: f32,
    pub gap: f32,
}

impl Height {
    pub fn of(font: &Font, size: f32) -> Self {
        let scale = size / f32::from(font.units_per_em());
        let line = font.metrics().h_line().map(|line| {
            let [above, below, gap] =
                [line.ascender, -line.descender, line.line_gap].map(|v| v.to_f64() as f32 * scale);
            Self { above, below, gap }
        });
        // Without metrics, lines would lie on top of each other.
        line.filter(|line| line.total() > 0.).unwrap_or(Self {
            above: 0.9 * size,
            below: 0.3 * size,
            gap: 0.,
        })
    }

    pub fn total(self) -> f32 {
        self.above + self.below + self.gap
    }
}

pub struct Layout {
    pub lines: Vec<Vec<Placed>>,
    pub line: Height,
}

impl Layout {
    pub fn height(&self) -> f32 {
        self.lines.len() as f32 * self.line.total()
    }

    pub fn baseline(&self, line: usize) -> f32 {
        let above = self.line.gap / 2. + self.line.above;
        line as f32 * self.line.total() + above
    }
}

/// A piece that can be shaped at once. Its text goes in one direction and is in
/// one script.
struct Run {
    range: Range<usize>,
    level: Level,
    script: Script,
}

struct Shaped {
    glyph: u32,
    // Where in the text it comes from.
    at: usize,
    advance: f32,
    offset: [f32; 2],
}

fn shape(font: &ShaperFont, text: &str, run: &Run, scale: f32) -> Result<Vec<Shaped>> {
    let mut buffer = Buffer::new();
    buffer.set_pre_context(&text[..run.range.start]);
    buffer.set_post_context(&text[run.range.end..]);
    for (i, c) in text[run.range.clone()].char_indices() {
        buffer.push(c.into(), (run.range.start + i) as u32);
    }
    buffer.set_direction(match run.level.is_rtl() {
        true => Direction::RightToLeft,
        false => Direction::LeftToRight,
    });
    buffer.set_script(Some(run.script));
    harfrust::shape(font, &mut buffer, ShapeOptions::new()).context("Cannot shape the text")?;
    let glyphs = buffer.glyph_infos().iter().zip(buffer.glyph_positions());
    let shaped = glyphs.map(|(info, at)| Shaped {
        glyph: info.glyph_id,
        at: info.cluster as usize,
        advance: at.x_advance as f32 * scale,
        offset: [at.x_offset, -at.y_offset].map(|v| v as f32 * scale),
    });
    Ok(shaped.collect())
}

// Spaces and punctuation go with the script before them.
fn scripts(text: &str) -> Vec<(Range<usize>, Script)> {
    let mut found: Vec<(Range<usize>, Script)> = vec![];
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        let script = harfrust::unicode::script(c.into());
        let shared = [Script::COMMON, Script::INHERITED, Script::UNKNOWN];
        match found.last_mut() {
            Some((range, last)) if *last == script || shared.contains(&script) => range.end = end,
            Some((range, last)) if shared.contains(last) => {
                range.end = end;
                *last = script;
            }
            _ => found.push((at..end, script)),
        }
    }
    found
}

fn cut(
    scripts: &[(Range<usize>, Script)],
    range: Range<usize>,
    level: Level,
) -> impl DoubleEndedIterator<Item = Run> {
    scripts.iter().filter_map(move |(part, script)| {
        let range = part.start.max(range.start)..part.end.min(range.end);
        (range.start < range.end).then_some(Run {
            range,
            level,
            script: *script,
        })
    })
}

/// The size and the width are in pixels.
pub fn lay_out(font: &Font, text: &str, size: f32, width: f32) -> Result<Layout> {
    let line = Height::of(font, size);
    let scale = size / f32::from(font.units_per_em());
    let font = ShaperFont::new(font);
    let bidi = BidiInfo::new(text, None);
    let scripts = scripts(text);
    let mut lines = vec![];
    for paragraph in &bidi.paragraphs {
        let whole = paragraph.range.clone();
        // How far each place is from the start, in the order it is read.
        let mut reach = vec![0.; whole.len() + 1];
        let (levels, runs) = bidi.visual_runs(paragraph, whole.clone());
        for run in runs {
            let level = levels[run.start];
            for run in cut(&scripts, run, level) {
                for glyph in shape(&font, text, &run, scale)? {
                    reach[glyph.at - whole.start + 1] += glyph.advance;
                }
            }
        }
        let mut total = 0.;
        for at in &mut reach {
            total += *at;
            *at = total;
        }
        let across = |range: Range<usize>| {
            // Spaces at the end may stand over the edge.
            let end = range.start + text[range.clone()].trim_end().len();
            reach[end - whole.start] - reach[range.start - whole.start]
        };
        for range in wrap(&text[whole.clone()], |range| {
            across(range.start + whole.start..range.end + whole.start) <= width
        }) {
            let range = range.start + whole.start..range.end + whole.start;
            let mut placed = vec![];
            let mut x = 0.;
            let (levels, runs) = bidi.visual_runs(paragraph, range.clone());
            for run in runs {
                let level = levels[run.start];
                let mut parts: Vec<_> = cut(&scripts, run, level).collect();
                if level.is_rtl() {
                    parts.reverse();
                }
                for part in parts {
                    for glyph in shape(&font, text, &part, scale)? {
                        placed.push(Placed {
                            glyph: glyph.glyph,
                            x: x + glyph.offset[0],
                            y: glyph.offset[1],
                        });
                        x += glyph.advance;
                    }
                }
            }
            if paragraph.level.is_rtl() {
                placed.iter_mut().for_each(|glyph| glyph.x += width - x);
            }
            lines.push(placed);
        }
    }
    Ok(Layout { lines, line })
}

/// The lines that text breaks into. A word without enough room breaks too.
fn wrap(text: &str, fits: impl Fn(Range<usize>) -> bool) -> Vec<Range<usize>> {
    let mut lines = vec![];
    let mut start = 0;
    let mut last = 0;
    for (end, kind) in unicode_linebreak::linebreaks(text) {
        if !fits(start..end) && last > start {
            lines.push(start..last);
            start = last;
        }
        while !fits(start..end) {
            let places = text[start..end].grapheme_indices(true).skip(1);
            let places = places.map(|(at, _)| start + at);
            let mut places = places.take_while(|&at| fits(start..at));
            // One of them has to go somewhere.
            let first = text[start..end].graphemes(true).next();
            let first = start + first.map_or(0, str::len);
            let at = places.by_ref().last().unwrap_or(first);
            if at >= end {
                break;
            }
            lines.push(start..at);
            start = at;
        }
        last = end;
        if kind == unicode_linebreak::BreakOpportunity::Mandatory {
            lines.push(start..end);
            start = end;
        }
    }
    lines
}

#[test]
fn lines_break_between_words_and_else_within_them() {
    let wrapped = |text: &str, width: usize| -> Vec<String> {
        let lines = wrap(text, |range| {
            text[range].trim_end().chars().count() <= width
        });
        lines
            .into_iter()
            .map(|line| text[line].to_owned())
            .collect()
    };
    assert_eq!(wrapped("to be or not", 6), ["to be ", "or not"]);
    assert_eq!(
        wrapped("a wonderful day", 5),
        ["a ", "wonde", "rful ", "day"]
    );
    assert_eq!(wrapped("日本語。文字", 3), ["日本", "語。文", "字"]);
    assert_eq!(wrapped("abc", 0), ["a", "b", "c"]);
    assert!(wrapped("", 5).is_empty());
}
