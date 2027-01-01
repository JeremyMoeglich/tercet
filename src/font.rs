//! A font as the reader's own text and all of its glyphs, next to those of its
//! other version. Nothing is installed or given to egui: the font draws into
//! a picture, away from the window, and again with every move of an axis.
mod compare;
mod draw;
mod face;
mod text;
mod unpack;
mod view;

use crate::{
    document::{Jump, Navigation, Side},
    find::Finder,
    format::FileInfo,
    scroll::Paging,
    work::{Work, caught},
};
use anyhow::{Context, Result, ensure};
use compare::Cell;
use draw::{Drawn, Look, Spot};
use face::{Axis, Face, File, Instance, Values};
use read_fonts::types::Tag;
use std::{ops::Range, sync::Arc, time::Instant};
pub use unpack::extension;
pub use view::Action;

/// One font of each version, and how their glyphs belong together.
struct Scene {
    faces: [Option<Face>; 2],
    /// Those that differ come first.
    cells: Vec<Cell>,
    changed: usize,
    sections: Vec<(String, Range<usize>)>,
    /// The axes of both versions.
    axes: Vec<Axis>,
    /// What to show as long as the reader hasn't typed anything.
    sample: String,
    /// What is wrong with a version, or is different apart from the glyphs.
    notes: Vec<(Note, String)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Note {
    Problem(usize),
    Difference,
}

/// The font of a collection to show, in each version.
struct Choice {
    name: String,
    fonts: [Option<usize>; 2],
    /// The versions don't have the same bytes in it.
    changed: bool,
}

fn count(n: usize, one: &str, many: &str) -> String {
    let n = crate::table::grouped(n);
    format!("{n} {}", if n == "1" { one } else { many })
}

impl Scene {
    fn open(
        files: &[Option<File>; 2],
        fonts: [Option<usize>; 2],
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Self> {
        let face = |side: usize| -> Result<Option<Face>> {
            let Some((file, index)) = files[side].as_ref().zip(fonts[side]) else {
                return Ok(None);
            };
            let face = caught(|| file.face(index, cancel)).flatten();
            face.map(Some).context(Side(side))
        };
        let faces = [face(0)?, face(1)?];
        let mut cells = compare::pair(faces.each_ref().map(Option::as_ref));
        let mut notes = vec![];
        let mut changed = 0;
        let mut sections = vec![];
        if let [Some(before), Some(after)] = &faces {
            let tables = compare::compare([before, after], &mut cells, cancel)?;
            cells.sort_by_key(|cell| !cell.changed);
            changed = cells.partition_point(|cell| cell.changed);
            let all = cells.len();
            let differ = match changed {
                0 => "All glyphs are the same".into(),
                n => count(n, "glyph differs", "glyphs differ"),
            };
            if changed > 0 {
                sections.push((differ, 0..changed));
                sections.push((
                    format!("{} the same", count(all - changed, "is", "are")),
                    changed..all,
                ));
            } else {
                sections.push((differ, 0..all));
            }
            if !tables.is_empty() {
                let (word, tables) = (if changed > 0 { "Also" } else { "But" }, tables.join(", "));
                let text = format!("{word} different, apart from the glyphs: {tables}");
                notes.push((Note::Difference, text));
            }
        } else {
            let characters = cells.partition_point(|cell| cell.code.is_some());
            let others = cells.len() - characters;
            sections.push((count(characters, "character", "characters"), 0..characters));
            let glyphs = count(others, "glyph", "glyphs");
            sections.push((
                format!("{glyphs} without a character"),
                characters..cells.len(),
            ));
        }
        for (side, face) in faces.iter().enumerate() {
            let problems = face.iter().flat_map(|face| &face.problems);
            notes.extend(problems.map(|text| (Note::Problem(side), text.clone())));
        }
        let mut axes: Vec<Axis> = vec![];
        for axis in faces.iter().rev().flatten().flat_map(|face| &face.axes) {
            match axes.iter_mut().find(|known| known.tag == axis.tag) {
                Some(known) => {
                    known.least = known.least.min(axis.least);
                    known.most = known.most.max(axis.most);
                }
                None => axes.push(axis.clone()),
            }
        }
        let newest = faces.iter().rev().flatten().next();
        Ok(Self {
            sample: newest.context("No such font")?.specimen(),
            faces,
            cells,
            changed,
            sections,
            axes,
            notes,
        })
    }

    fn instances(&self) -> &[Instance] {
        let mut faces = self.faces.iter().rev().flatten();
        let found = faces.find(|face| !face.instances.is_empty());
        found.map_or(&[], |face| &face.instances)
    }

    fn glyph_name(&self, cell: usize) -> Option<&str> {
        let glyphs = self.cells.get(cell)?.glyphs;
        [1, 0].into_iter().find_map(|side| {
            let face = self.faces[side].as_ref()?;
            face.name(glyphs[side]?)
        })
    }

    fn key(&self, cell: usize) -> Option<Key> {
        let cell = self.cells.get(cell)?;
        Some(Key {
            code: cell.code,
            glyph: cell.glyphs[1].or(cell.glyphs[0]),
        })
    }

    fn find(&self, key: Key) -> Option<usize> {
        self.cells.iter().position(|cell| match key.code {
            Some(_) => cell.code == key.code,
            None => cell.code.is_none() && cell.glyphs[1].or(cell.glyphs[0]) == key.glyph,
        })
    }
}

/// A glyph, also after the file has changed.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    code: Option<u32>,
    glyph: Option<u32>,
}

/// Where the reader is, and where the font is on its axes.
#[derive(Clone, PartialEq)]
pub struct Place {
    font: String,
    values: Values,
    at: Option<Key>,
    below: f32,
    selected: Option<Key>,
}

/// What is on screen, with the glyphs it was drawn from.
struct Shown {
    scene: Arc<Scene>,
    drawn: Drawn,
    textures: [Option<crate::document::media::Texture>; 2],
}

/// Another font of the collection, on its way.
struct Turn {
    choice: usize,
    /// Go to its first or last change.
    change: Option<bool>,
    scene: Work<Result<Scene, String>>,
}

pub struct Preview {
    pub info: FileInfo,
    files: Arc<[Option<File>; 2]>,
    choices: Vec<Choice>,
    choice: usize,
    scene: Arc<Scene>,
    turn: Option<Turn>,
    /// Why the font last chosen can't be shown.
    refused: Option<String>,
    values: Values,
    spot: Spot,
    selected: Option<usize>,
    /// Bring the selected glyph on screen.
    reveal: bool,
    shown: Option<Shown>,
    drawing: Work<Shown>,
    /// What keeps ending without a result.
    failed: Option<(Look, String)>,
    finder: Finder<usize>,
    bar: Paging,
    menu: Option<(usize, Option<usize>)>,
    moved: bool,
    opened: Instant,
}

fn choices(files: &[Option<File>; 2]) -> Vec<Choice> {
    let names = files
        .each_ref()
        .map(|file| file.as_ref().map_or(&[][..], |f| &f.names));
    let choice = |fonts: [Option<usize>; 2]| {
        let name = fonts[1].map_or_else(|| &names[0][fonts[0].unwrap()], |i| &names[1][i]);
        let changed = match (files, fonts) {
            ([Some(before), Some(after)], [Some(a), Some(b)]) => !before.same(a, after, b),
            ([Some(_), Some(_)], _) => true,
            _ => false,
        };
        Choice {
            name: name.clone(),
            fonts,
            changed,
        }
    };
    // A file with a single font is compared whatever it is called.
    if names.iter().all(|names| names.len() == 1) {
        return vec![choice([Some(0); 2])];
    }
    let mut left: Vec<_> = (0..names[0].len()).collect();
    let mut all = vec![];
    for (i, name) in names[1].iter().enumerate() {
        let found = left.iter().position(|&other| names[0][other] == *name);
        all.push(choice([found.map(|at| left.remove(at)), Some(i)]));
    }
    all.extend(left.into_iter().map(|i| choice([Some(i), None])));
    all
}

impl Preview {
    pub fn open(
        files: [Option<Vec<u8>>; 2],
        info: FileInfo,
        saved: Option<&Place>,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Self> {
        let mut opened = [None, None];
        for (side, (file, data)) in opened.iter_mut().zip(files).enumerate() {
            if let Some(data) = data {
                let open = || File::open(unpack::unpack(data)?, cancel);
                *file = Some(caught(open).flatten().context(Side(side))?);
            }
        }
        let choices = choices(&opened);
        ensure!(!choices.is_empty(), "The file is empty");
        let known = saved.and_then(|place| choices.iter().position(|c| c.name == place.font));
        let changed = || choices.iter().position(|choice| choice.changed);
        let choice = known.or_else(changed).unwrap_or(0);
        let scene = Scene::open(&opened, choices[choice].fonts, cancel)?;
        Ok(Self {
            info,
            files: Arc::new(opened),
            choices,
            choice,
            scene: Arc::new(scene),
            turn: None,
            refused: None,
            values: vec![],
            spot: Spot::default(),
            selected: None,
            reveal: false,
            shown: None,
            drawing: Work::Empty,
            failed: None,
            finder: Finder::default(),
            bar: Paging::default(),
            menu: None,
            moved: false,
            opened: Instant::now(),
        })
    }

    /// What the font of a version is called, and what it is.
    pub fn facts(&self, side: usize) -> Option<String> {
        let face = self.scene.faces[side].as_ref()?;
        let mut facts = vec![face.name.clone()];
        facts.extend(face.version.clone());
        facts.push(count(face.count(), "glyph", "glyphs"));
        if !face.axes.is_empty() {
            facts.push(count(face.axes.len(), "axis", "axes"));
        }
        let fonts = self.files[side].as_ref().map_or(0, |file| file.names.len());
        if fonts > 1 {
            facts.push(format!("one of {fonts} fonts"));
        }
        Some(facts.join("   ·   "))
    }

    /// Keep what is on screen until the new version has been drawn.
    pub fn follow(&mut self, old: &mut Self) {
        self.shown = old.shown.take();
    }

    pub fn take_location(&mut self) -> Option<Place> {
        std::mem::take(&mut self.moved).then(|| Place {
            font: self.choices[self.choice].name.clone(),
            values: self.values.clone(),
            at: self.spot.cell.and_then(|cell| self.scene.key(cell)),
            below: self.spot.below,
            selected: self.selected.and_then(|cell| self.scene.key(cell)),
        })
    }

    pub fn restore(&mut self, jump: Option<Jump>, saved: Option<&Place>) {
        if let Some(place) = saved {
            self.values.clone_from(&place.values);
            let choice = self.choices.iter().position(|c| c.name == place.font);
            if let Some(choice) = choice.filter(|choice| *choice != self.choice) {
                self.turn(choice, None);
            } else {
                let cell = place.at.and_then(|key| self.scene.find(key));
                if cell.is_some() || place.at.is_none() {
                    let below = place.below;
                    self.spot = Spot { cell, below };
                }
                self.selected = place.selected.and_then(|key| self.scene.find(key));
            }
        }
        if let Some(Jump::Change { back }) = jump {
            self.step_change(back, true);
        }
    }

    fn turn(&mut self, choice: usize, change: Option<bool>) {
        self.refused = None;
        self.turn = Some(Turn {
            choice,
            change,
            scene: Work::Empty,
        });
    }

    fn select(&mut self, cell: usize) {
        self.selected = Some(cell);
        self.reveal = true;
        self.moved = true;
    }

    /// Where an axis is.
    fn value(&self, axis: &Axis) -> f32 {
        let value = self.values.iter().find(|(tag, _)| *tag == axis.tag);
        value.map_or(axis.default, |(_, v)| v.clamp(axis.least, axis.most))
    }

    fn set(&mut self, tag: Tag, value: f32) {
        self.values.retain(|(known, _)| *known != tag);
        self.values.push((tag, value));
        self.moved = true;
    }

    /// The named instance that the axes are at.
    fn instance(&self) -> Option<usize> {
        let at = |instance: &Instance| {
            instance.values.iter().all(|(tag, value)| {
                let axis = self.scene.axes.iter().find(|axis| axis.tag == *tag);
                axis.is_none_or(|axis| self.value(axis) == value.clamp(axis.least, axis.most))
            })
        };
        self.scene.instances().iter().position(at)
    }
}

impl Navigation for Preview {
    fn has_changes(&self) -> bool {
        let mut others = self.choices.iter().enumerate();
        self.scene.changed > 0 || others.any(|(i, other)| i != self.choice && other.changed)
    }

    fn step_change(&mut self, back: bool, wrap: bool) -> bool {
        let changed = 0..self.scene.changed;
        let here = self.selected.filter(|cell| !wrap && changed.contains(cell));
        let next = match (here, back) {
            (Some(cell), false) => Some(cell + 1),
            (Some(cell), true) => cell.checked_sub(1),
            (None, false) => Some(0),
            (None, true) if wrap => changed.end.checked_sub(1),
            (None, true) => None,
        };
        if let Some(cell) = next.filter(|cell| changed.contains(cell)) {
            self.select(cell);
            return true;
        }
        // The other fonts of a collection belong to the same file.
        let differs = |choice: &usize| self.choices[*choice].changed;
        let next = match (back, wrap) {
            (false, false) => (self.choice + 1..self.choices.len()).find(differs),
            (true, false) => (0..self.choice).rev().find(differs),
            (false, true) => (0..self.choices.len()).find(differs),
            (true, true) => (0..self.choices.len()).rev().find(differs),
        };
        let next = next.filter(|choice| *choice != self.choice);
        if let Some(choice) = next {
            self.turn(choice, Some(back));
        }
        next.is_some()
    }

    fn has_matches(&self) -> bool {
        self.finder.has_matches()
    }

    fn handles_escape(&self, finding: bool) -> bool {
        !finding && self.selected.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &[u8] = include_bytes!("font/fixtures/weight.ttf");
    const CHANGED: &[u8] = include_bytes!("font/fixtures/changed.ttf");
    const NOTO: &[u8] = include_bytes!("../assets/NotoSans-Regular.ttf");

    fn open(files: [Option<&[u8]>; 2]) -> Result<Preview> {
        let files = files.map(|file| file.map(<[u8]>::to_vec));
        Preview::open(files, FileInfo::default(), None, &|| false)
    }

    fn differing(preview: &Preview) -> Vec<Option<u32>> {
        let changed = &preview.scene.cells[..preview.scene.changed];
        changed.iter().map(|cell| cell.code).collect()
    }

    // How much ink there is in each version.
    fn ink(preview: &Preview, text: &str, weight: f32) -> [usize; 2] {
        let look = Look {
            text: text.into(),
            size: 40.,
            values: vec![(Tag::new(b"wght"), weight)],
            width: 300.,
            ppp: 1.,
        };
        let window = draw::Window {
            spot: Spot::default(),
            height: 70.,
            ahead: 0.,
            most: 2048,
        };
        let drawn = draw::draw(&preview.scene, look, window, &|| false);
        drawn.versions.map(|version| {
            let Some(version) = version else { return 0 };
            assert_eq!((version.problem, version.errors.len()), (None, 0));
            let alpha = version.pixels.iter().skip(3).step_by(4);
            alpha.map(|a| usize::from(*a)).sum()
        })
    }

    #[test]
    fn packaging_for_the_web_changes_nothing() {
        for (packed, name) in [
            (&include_bytes!("font/fixtures/weight.woff")[..], "woff"),
            (&include_bytes!("font/fixtures/weight.woff2")[..], "woff2"),
        ] {
            assert_eq!(extension(packed), Some(name));
            let preview = open([Some(FIRST), Some(packed)]).unwrap();
            assert_eq!(differing(&preview), [], "{name}");
            let [before, after] = ink(&preview, "AB", 900.);
            assert!(before > 0 && before == after, "{name}");
        }
    }

    #[test]
    fn an_axis_moves_the_text_and_has_names_for_some_places() {
        let mut preview = open([None, Some(FIRST)]).unwrap();
        let [thin, regular, black] = [100., 400., 900.].map(|weight| ink(&preview, "A", weight)[1]);
        assert!(
            thin < regular && regular < black,
            "{thin} {regular} {black}"
        );
        assert_eq!(preview.instance(), Some(1));
        let weight = Tag::new(b"wght");
        preview.set(weight, 900.);
        assert_eq!(preview.instance(), Some(2));
        preview.set(weight, 650.);
        assert_eq!(preview.instance(), None);
        let place = preview.take_location().unwrap();
        let mut again = open([Some(FIRST), Some(CHANGED)]).unwrap();
        again.restore(None, Some(&place));
        assert_eq!(again.value(&again.scene.axes[0]), 650.);
    }

    #[test]
    fn a_change_between_the_ends_of_an_axis_is_found() {
        // Only how B looks halfway to the heaviest weight.
        let mut preview = open([Some(FIRST), Some(CHANGED)]).unwrap();
        assert_eq!(differing(&preview), [Some('B' as u32)]);
        for weight in [400., 900.] {
            let [before, after] = ink(&preview, "B", weight);
            assert_eq!(before, after, "{weight}");
        }
        let [before, after] = ink(&preview, "B", 650.);
        assert!(before < after);

        assert!(preview.has_changes());
        assert!(preview.step_change(false, false));
        assert_eq!(preview.selected, Some(0));
        assert!(!preview.step_change(false, false));
        assert!(!preview.step_change(true, false));
        assert!(preview.step_change(true, true));
        assert!(!open([Some(FIRST), Some(FIRST)]).unwrap().has_changes());
    }

    #[test]
    fn a_new_glyph_moves_no_others() {
        let cells = |before: &[u8], after: &[u8]| open([Some(before), Some(after)]).unwrap();
        let both = cells(FIRST, NOTO);
        let b = both
            .scene
            .cells
            .iter()
            .find(|cell| cell.code == Some('B' as u32));
        assert!(b.unwrap().glyphs.iter().all(Option::is_some));
        // Only one of them has it. It stays apart from glyphs without a name.
        let name = |cell: usize| both.scene.glyph_name(cell) == Some("B.alt");
        let alone = (0..both.scene.cells.len())
            .find(|cell| name(*cell))
            .unwrap();
        assert_eq!(both.scene.cells[alone].glyphs, [Some(4), None]);
    }

    #[test]
    fn a_broken_font_says_what_is_wrong() {
        let error = |data: &[u8]| {
            let opened = open([None, Some(data)]);
            opened
                .err()
                .map_or_else(|| "nothing".into(), |error| format!("{error:#}"))
        };
        let cut = error(&FIRST[..300]);
        assert!(
            cut.contains("has 300 bytes") && cut.contains("glyf"),
            "{cut}"
        );
        // Without all of its variations, there is still something to see.
        let preview = open([None, Some(&FIRST[..FIRST.len() - 8])]).unwrap();
        assert!(preview.scene.notes[0].1.contains("should have more in"));
        let mut woff2 = include_bytes!("font/fixtures/weight.woff2").to_vec();
        // After its header and the list of tables.
        woff2[100..].fill(0);
        let damaged = error(&woff2);
        assert!(
            damaged.contains("Cannot decompress the tables of this WOFF2"),
            "{damaged}"
        );
        woff2.truncate(40);
        assert!(error(&woff2).contains("header"), "{}", error(&woff2));
        assert!(error(b"OTTO said hello").contains("doesn't start like a font"));
    }

    #[test]
    fn text_goes_from_right_to_left_and_back() {
        let preview = open([None, Some(NOTO)]).unwrap();
        let font = preview.scene.faces[1].as_ref().unwrap().at(&[]);
        let lay_out = |text: &str| text::lay_out(&font, text, 20., 400.).unwrap();
        let latin = lay_out("ab");
        assert_eq!(latin.lines.len(), 1);
        assert!(latin.lines[0][0].x < latin.lines[0][1].x);
        // A paragraph that starts in Hebrew ends at the left.
        let hebrew = lay_out("\u{5d0}\u{5d1}");
        assert!(hebrew.lines[0].iter().all(|glyph| glyph.x > 300.));
    }
}
