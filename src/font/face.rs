//! What a font says about itself: its names, axes and glyphs.
use anyhow::{Context, Result, ensure};
use read_fonts::{
    FontRef, TableProvider,
    model::{Blob, Font, Variation},
    types::{NameId, Tag},
};
use std::{ops::Range, sync::Arc};
use vello_cpu::peniko::{self, FontData};

/// Where the reader wants to be on each axis. Those of another font and those
/// that are missing don't matter.
pub type Values = Vec<(Tag, f32)>;

#[derive(Clone)]
pub struct Axis {
    pub tag: Tag,
    pub name: String,
    pub least: f32,
    pub default: f32,
    pub most: f32,
}

pub struct Instance {
    pub name: String,
    pub values: Values,
}

/// A font file with one font or a collection of them.
pub struct File {
    data: Arc<Vec<u8>>,
    pub names: Vec<String>,
}

pub struct Face {
    /// At the default location.
    font: Font,
    /// The same for what draws colors and bitmaps.
    pub data: FontData,
    pub name: String,
    pub version: Option<String>,
    /// What the font wants to be shown with.
    pub sample: Option<String>,
    pub axes: Vec<Axis>,
    pub instances: Vec<Instance>,
    /// Characters and their glyphs, in order.
    pub characters: Vec<(u32, u32)>,
    /// By glyph, if the font names them.
    pub names: Vec<Option<Box<str>>>,
    /// What is wrong with it but doesn't keep it from being shown.
    pub problems: Vec<String>,
    tables: Vec<(Tag, Range<usize>)>,
    index: u32,
}

fn text(font: &Font, id: NameId) -> Option<String> {
    let name = font.names().get(id)?.english_or_first()?.name().to_string();
    let name = crate::theme::one_line(name.trim()).into_owned();
    (!name.is_empty()).then_some(name)
}

fn title(font: &Font) -> Option<String> {
    [
        NameId::FULL_NAME,
        NameId::FAMILY_NAME,
        NameId::POSTSCRIPT_NAME,
    ]
    .into_iter()
    .find_map(|id| text(font, id))
}

impl File {
    pub fn open(data: Vec<u8>, cancel: &dyn Fn() -> bool) -> Result<Self> {
        let data = Arc::new(data);
        let count = match read_fonts::FileRef::new(&data)? {
            read_fonts::FileRef::Font(_) => 1,
            read_fonts::FileRef::Collection(fonts) => fonts.len(),
        };
        ensure!(count > 0, "The collection has no fonts");
        let mut names = vec![];
        for index in 0..count {
            ensure!(!cancel(), "Cancelled");
            let font = Font::new(Blob::Shared(data.clone()), index);
            let name = font.as_ref().and_then(title);
            names.push(name.unwrap_or_else(|| format!("Font {}", index + 1)));
        }
        Ok(Self { data, names })
    }

    /// Whether a font has the same bytes in another file.
    pub fn same(&self, index: usize, other: &Self, at: usize) -> bool {
        let tables = |file: &Self, index: usize| {
            let font = FontRef::from_index(&file.data, index as u32).ok()?;
            let records = font.table_directory().table_records().iter();
            let tables = records.map(|record| {
                let start = record.offset() as usize;
                let end = start + record.length() as usize;
                (record.tag(), start..end)
            });
            Some(tables.collect::<Vec<_>>())
        };
        let (Some(a), Some(b)) = (tables(self, index), tables(other, at)) else {
            return false;
        };
        a.len() == b.len()
            && a.into_iter()
                .zip(b)
                .all(|((tag, here), (other_tag, there))| {
                    tag == other_tag && self.data.get(here) == other.data.get(there)
                })
    }

    pub fn face(&self, index: usize, cancel: &dyn Fn() -> bool) -> Result<Face> {
        let face = Face::read(self, index as u32, cancel);
        face.with_context(|| match self.names.len() {
            1 => "Cannot read the font".to_owned(),
            n => format!(
                "Cannot read font {} of {n}, {}",
                index + 1,
                self.names[index]
            ),
        })
    }
}

/// The tables that glyphs come from, each with what else it needs.
const GLYPHS: [&[&[u8; 4]]; 6] = [
    &[b"glyf", b"loca"],
    &[b"CFF "],
    &[b"CFF2"],
    &[b"sbix"],
    &[b"CBDT", b"CBLC"],
    &[b"EBDT", b"EBLC"],
];

impl Face {
    fn read(file: &File, index: u32, cancel: &dyn Fn() -> bool) -> Result<Self> {
        let data = &file.data;
        let font_ref = FontRef::from_index(data, index)?;
        let mut problems = vec![];
        let mut missing = vec![];
        let mut tables = vec![];
        for record in font_ref.table_directory().table_records() {
            let (tag, start) = (record.tag(), record.offset() as usize);
            let end = start + record.length() as usize;
            if end > data.len() {
                missing.push(format!("{tag} (bytes {start} to {end})"));
            }
            tables.push((tag, start..end));
        }
        if !missing.is_empty() {
            problems.push(format!(
                "The font has {} bytes, but should have more in {}",
                data.len(),
                missing.join(", ")
            ));
        }
        let damaged = |error: anyhow::Error| match problems.first() {
            None => error,
            Some(problem) => error.context(problem.clone()),
        };
        let head = font_ref.head().context("Cannot read the table head");
        let units = head.map_err(damaged)?.units_per_em();
        ensure!(units > 0, "The table head has 0 units per em");
        let count = font_ref.maxp().context("Cannot read the table maxp");
        let count = count.map_err(damaged)?.num_glyphs();
        ensure!(count > 0, "The font has no glyphs");
        let has = |tag: &&[u8; 4]| font_ref.table_data(Tag::new(tag)).is_some();
        if !GLYPHS.iter().any(|needed| needed.iter().all(has)) {
            let error = "The font has none of the tables that hold glyphs: glyf with loca, CFF, CFF2, sbix, CBDT with CBLC and EBDT with EBLC";
            return Err(damaged(anyhow::anyhow!(error)));
        }
        let font = Font::new(Blob::Shared(data.clone()), index).context("No such font")?;

        for (tag, error) in [
            ("cmap", font_ref.cmap().err()),
            ("hhea", font_ref.hhea().err()),
            ("hmtx", font_ref.hmtx().err()),
            ("name", font_ref.name().err()),
            ("fvar", font_ref.fvar().err()),
            ("avar", font_ref.avar().err()),
            ("gvar", font_ref.gvar().err()),
            ("HVAR", font_ref.hvar().err()),
            ("GSUB", font_ref.gsub().err()),
            ("GPOS", font_ref.gpos().err()),
            ("COLR", font_ref.colr().err()),
            ("CPAL", font_ref.cpal().err()),
        ] {
            let there = font_ref.table_data(Tag::new(tag.as_bytes().first_chunk().unwrap()));
            if let (Some(error), Some(_)) = (error, there) {
                problems.push(format!("Cannot read the table {tag}: {error}"));
            }
        }
        if has(&b"SVG ") && !has(&b"COLR") {
            problems.push("The colors in the table SVG aren't shown".into());
        }

        let axes = font.axes().iter().map(|axis| {
            let (least, default, most) = (axis.min_value(), axis.default_value(), axis.max_value());
            if !(least <= default && default <= most) {
                problems.push(format!(
                    "The axis {} goes from {least} to {most}, but its default is {default}",
                    axis.tag()
                ));
            }
            Axis {
                tag: axis.tag(),
                name: text(&font, axis.name()).unwrap_or_else(|| axis.tag().to_string()),
                least: least.min(default).min(most),
                default,
                most: most.max(default).max(least),
            }
        });
        let axes: Vec<_> = axes.collect();
        let instances = font.named_instances().iter().map(|instance| Instance {
            name: text(&font, instance.subfamily_name())
                .unwrap_or_else(|| format!("Instance {}", instance.index() + 1)),
            values: (instance.variations()).map(|v| (v.tag, v.value)).collect(),
        });
        let instances = instances.collect();

        let mut characters = vec![];
        for (code, glyph) in font.charmap().unicodes() {
            // Overlapping ranges can list each character over and over.
            if characters.len() > char::MAX as usize {
                problems.push("The table cmap lists more characters than there are".into());
                break;
            }
            if characters.len() % 4096 == 0 {
                ensure!(!cancel(), "Cancelled");
            }
            characters.push((code, glyph.to_u32()));
        }
        characters.sort_by_key(|(code, _)| *code);
        characters.dedup_by_key(|(code, _)| *code);
        let named = |name: read_fonts::model::name::GlyphName| {
            (!name.is_synthesized()).then(|| crate::theme::one_line(name.as_str()).into())
        };
        let names = font.glyph_names().map(|(_, name)| named(name)).collect();
        Ok(Self {
            name: file.names[index as usize].clone(),
            version: text(&font, NameId::VERSION_STRING),
            sample: text(&font, NameId::SAMPLE_TEXT),
            data: FontData::new(peniko::Blob::new(data.clone()), index),
            font,
            axes,
            instances,
            characters,
            names,
            problems,
            tables,
            index,
        })
    }

    /// The font at one place of its design.
    pub fn at(&self, values: &[(Tag, f32)]) -> Font {
        if self.axes.is_empty() {
            return self.font.clone();
        }
        let values = values
            .iter()
            .map(|&(tag, value)| Variation::new(tag, value));
        self.font.instance_builder().variations(values).build()
    }

    pub fn default_font(&self) -> &Font {
        &self.font
    }

    pub fn tables(&self) -> FontRef<'_> {
        // It has been read like this before.
        FontRef::from_index(self.data.data.data(), self.index).unwrap()
    }

    /// The names of its tables, and the contents of those that are complete.
    pub fn contents(&self) -> impl Iterator<Item = (Tag, Option<&[u8]>)> {
        let data = self.data.data.data();
        let tables = self.tables.iter();
        tables.map(|(tag, range)| (*tag, data.get(range.clone())))
    }

    pub fn count(&self) -> usize {
        self.font.num_glyphs() as usize
    }

    pub fn name(&self, glyph: u32) -> Option<&str> {
        self.names.get(glyph as usize)?.as_deref()
    }

    /// A text that shows what the font is for.
    pub fn specimen(&self) -> String {
        const PANGRAM: &str = "The quick brown fox jumps over the lazy dog.";
        let covered = |text: &&str| text.chars().all(|c| self.has(c));
        let long = PANGRAM.to_owned() + " 1234567890";
        let known = [self.sample.as_deref(), Some(&long), Some(PANGRAM)];
        if let Some(text) = known.into_iter().flatten().find(covered) {
            return text.to_owned();
        }
        // The first letters, or pictures if it has more of those. Most fonts
        // also have some signs of ASCII.
        let codes = self
            .characters
            .iter()
            .filter_map(|(code, _)| char::from_u32(*code));
        // Marks need something to stand on.
        let mark = |c: char| unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::NSM;
        let shown = |c: &char| !c.is_control() && !c.is_whitespace() && !mark(*c);
        let (letters, signs): (Vec<_>, Vec<_>) =
            codes.filter(shown).partition(|c| c.is_alphabetic());
        let mut text = if letters.len() >= signs.len() {
            letters
        } else {
            signs
        };
        text.sort_by_key(char::is_ascii);
        text.truncate(40);
        let gap = if self.has(' ') { " " } else { "" };
        let text: Vec<String> = text.into_iter().map(String::from).collect();
        text.join(gap)
    }

    pub fn has(&self, c: char) -> bool {
        let found = self
            .characters
            .binary_search_by_key(&(c as u32), |(code, _)| *code);
        found.is_ok()
    }
}
