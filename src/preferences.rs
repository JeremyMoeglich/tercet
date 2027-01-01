//! How the reader likes to read. It applies to every comparison and file in
//! the window, and the next window starts with it. Nothing about a file or
//! project belongs here.
use crate::{config, tree::Order, view::Background};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{fs, path::Path};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub wrap: bool,
    pub whitespace: bool,
    pub minimap: bool,
    pub collapse: bool,
    pub ignore_space: bool,
    pub split: bool,
    // Where Split and Side by side divide the pane.
    pub divider: f32,
    pub wipe: bool,
    // A place in the pictures on screen, so it only lasts as long as the window.
    #[serde(skip)]
    pub wipe_at: f32,
    pub background: Background,
    // Show a drawing in the pixels that it has at its own size.
    pub pixels: bool,
    pub order: Order,
    pub sidebar: f32,
    // Text and controls together. Follows egui, which handles the keys.
    pub zoom: f32,
    // In percent.
    pub volume: u8,
    // Of the text that shows what a font looks like.
    pub font_size: f32,
    // What the reader typed there. It stays in this window, like all text.
    #[serde(skip)]
    pub specimen: String,
}

pub const SIDEBAR: f32 = 314.;
pub const FONT_SIZES: std::ops::RangeInclusive<f32> = 6.0..=400.0;

impl Default for Preferences {
    fn default() -> Self {
        Self {
            wrap: true,
            whitespace: false,
            minimap: true,
            collapse: false,
            ignore_space: false,
            split: false,
            divider: 0.5,
            wipe: false,
            wipe_at: 0.5,
            background: Default::default(),
            pixels: false,
            order: Default::default(),
            sidebar: SIDEBAR,
            zoom: 1.,
            volume: 100,
            font_size: 40.,
            specimen: String::new(),
        }
    }
}

impl Preferences {
    pub fn load() -> Self {
        Self::from_fields(read(&config::dir()))
    }

    // A newer Tercet can write a choice this one doesn't know. Keep the rest.
    fn from_fields(saved: Fields) -> Self {
        let mut known = Fields::new();
        let mut preferences = Self::default();
        for (name, value) in saved {
            known.insert(name.clone(), value);
            match Self::deserialize(&known) {
                Ok(p) => preferences = p,
                Err(_) => _ = known.remove(&name),
            }
        }
        preferences
    }

    fn fields(&self) -> Result<Fields> {
        Ok(serde_json::from_value(serde_json::to_value(self)?)?)
    }

    // Write only what changed here. Other windows may have chosen something
    // else since this one last read the file.
    pub fn save(&self, before: &Self) -> Result<()> {
        self.save_in(&config::dir(), before)
    }

    fn save_in(&self, dir: &Path, before: &Self) -> Result<()> {
        let before = before.fields()?;
        let mut changed = self.fields()?;
        changed.retain(|name, value| before.get(name) != Some(value));
        if changed.is_empty() {
            return Ok(());
        }
        let _lock = config::lock(dir)?;
        let mut latest = read(dir);
        latest.extend(changed);
        config::write(&dir.join(FILE), &latest)
    }
}

const FILE: &str = "preferences.json";
type Fields = Map<String, Value>;

// The file lists only what was ever changed. One that can't be read holds
// nothing worth keeping.
fn read(dir: &Path) -> Fields {
    let data = fs::read(dir.join(FILE)).unwrap_or_default();
    serde_json::from_slice(&data).unwrap_or_default()
}

#[test]
fn windows_only_save_what_they_changed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let load = |dir| Preferences::from_fields(read(dir));
    let start = load(dir);
    assert_eq!(start, Preferences::default());
    let mut first = start.clone();
    first.wrap = false;
    first.zoom = 1.3;
    first.save_in(dir, &start)?;

    // Opened before the first one saved.
    let mut second = start.clone();
    second.order = Order::Size;
    second.zoom = 0.8;
    second.save_in(dir, &start)?;
    let saved = load(dir);
    assert!(!saved.wrap);
    assert_eq!((saved.order, saved.zoom), (Order::Size, 0.8));

    // Going back to a default is a choice too.
    let before = first.clone();
    first.wrap = true;
    first.save_in(dir, &before)?;
    let saved = load(dir);
    assert!(saved.wrap);
    assert_eq!((saved.order, saved.zoom), (Order::Size, 0.8));

    // A choice this version doesn't know costs only itself.
    let file = dir.join(FILE);
    fs::write(&file, r#"{"order":"unknown","split":true,"zoom":null}"#)?;
    let known = Preferences {
        split: true,
        ..Default::default()
    };
    assert_eq!(load(dir), known);

    // The place of the wipe belongs to the pictures.
    let before = first.clone();
    first.wipe_at = 0.1;
    fs::write(&file, "{")?;
    first.save_in(dir, &before)?;
    assert_eq!(fs::read_to_string(&file)?, "{");
    first.split = true;
    first.save_in(dir, &before)?;
    assert!(load(dir).split);
    Ok(())
}
