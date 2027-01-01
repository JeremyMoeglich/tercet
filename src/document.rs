//! Types exchanged between the file reader, review and viewers. Keep
//! decoder state, GPU resources and text layout inside their owners.
mod load;
pub mod media;
mod text;

use crate::{
    files::Files,
    format::{FileInfo, Options},
    pages::{Book, secret::Passwords},
    table::{Entry, Table, Values},
};
pub use load::{link, open, stored};
use media::Pictures;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
pub(crate) use text::{Comparison, Line, Row, Spans, Styles, Text, set_lines, size, split_ending};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Previous,
    #[default]
    Compare,
    Current,
}
impl Mode {
    pub fn only(kind: char) -> Option<Self> {
        match kind {
            'A' => Some(Self::Current),
            'D' => Some(Self::Previous),
            _ => None,
        }
    }
    pub fn sides(self, kind: char) -> [bool; 2] {
        let before =
            self != Self::Current && kind != 'A' && (kind != '=' || self == Self::Previous);
        let after = self != Self::Previous && kind != 'D';
        [before, after]
    }
}

/// Whoever was asked for the file failed, and might not the next time. What
/// was read but makes no sense stays that way.
#[derive(Debug)]
pub struct Unread;

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cannot read file")
    }
}

// Keep the failing side attached until the UI can name the actual revision.
#[derive(Debug)]
pub struct Side(pub usize);

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(["Previous version", "Current version"][self.0])
    }
}

pub enum Document {
    Missing,
    Error {
        /// None if nothing could be read.
        info: Option<FileInfo>,
        error: anyhow::Error,
        /// The other version can be read without this one.
        other: bool,
    },
    Text(Arc<Text>),
    Images(Pictures),
    Pdf(Box<media::pdf::Preview>),
    Font(Box<crate::font::Preview>),
    Json(Box<crate::json::Explorer>),
    Archive(crate::pages::archive::Listing),
    Table(Box<crate::table::Table>),
    Markdown(Box<crate::markdown::Preview>),
}

#[derive(PartialEq)]
pub enum Bookmark {
    Json(crate::json::Location),
    Table(Arc<crate::table::Location>),
    Markdown(crate::markdown::Location),
    Pdf(media::pdf::Place),
    Font(crate::font::Place),
}

/// Structured viewers own their selection and matches. A step that reaches
/// the edge returns false so the review can try another file before wrapping.
pub trait Navigation {
    fn has_changes(&self) -> bool;
    fn step_change(&mut self, back: bool, wrap: bool) -> bool;
    fn has_matches(&self) -> bool;
    /// What Find starts with.
    fn selected_text(&self) -> Option<String> {
        None
    }
    /// Escape closes Find before the viewer gets it, unless the reader is
    /// typing somewhere else.
    fn handles_escape(&self, finding: bool) -> bool;
}

impl Document {
    // Following an identifier across versions can scan a whole sheet
    // or JSON array. Resolve it while the file is still on the reader, which
    // can tell when nobody waits for it any more.
    pub fn restore(
        &mut self,
        jump: Option<Jump>,
        saved: Option<&Bookmark>,
        stale: Option<crate::table::Stop>,
    ) {
        match (self, jump, saved) {
            (Self::Json(e), Some(Jump::Change { back }), _) => e.edge(back),
            (Self::Json(e), _, Some(Bookmark::Json(path))) => e.restore(path),
            (Self::Table(table), jump, Some(Bookmark::Table(cell))) => {
                table.restore(jump, Some(cell), stale)
            }
            (Self::Table(table), jump, _) => table.restore(jump, None, stale),
            (Self::Markdown(page), jump, Some(Bookmark::Markdown(place))) => {
                page.restore(jump, Some(place))
            }
            (Self::Markdown(page), jump, _) => page.restore(jump, None),
            (Self::Pdf(pages), jump, Some(Bookmark::Pdf(place))) => {
                pages.restore(jump, Some(place))
            }
            (Self::Pdf(pages), jump, _) => pages.restore(jump, None),
            (Self::Font(font), jump, Some(Bookmark::Font(place))) => {
                font.restore(jump, Some(place))
            }
            (Self::Font(font), jump, _) => font.restore(jump, None),
            _ => (),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Jump {
    Start,
    Lines {
        side: usize,
        first: usize,
        last: usize,
    },
    Selection(crate::selection::Selection),
    Line {
        side: usize,
        line: usize,
        column: usize,
    },
    // Resolve this position between JSON source and its formatted
    // presentation on the loader, before finding the destination page.
    Formatted {
        side: usize,
        line: usize,
        column: usize,
    },
    // When changing comparisons, prefer this line if it is still a change.
    Related {
        side: usize,
        line: usize,
        column: usize,
        context: crate::track::LineContext,
    },
    Restore {
        side: usize,
        line: usize,
        column: usize,
        caret: crate::track::Caret,
        context: Option<crate::track::LineContext>,
    },
    // Current knows the next changed line. A diff may need to find
    // the next hunk across page boundaries. Neither places a caret.
    Gutter {
        line: usize,
        back: bool,
    },
    Change {
        back: bool,
    },
}

/// Where a file leads that is a symbolic link.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Link {
    /// As the link has it.
    pub target: String,
    /// The path on disk that this comes down to.
    pub file: Option<PathBuf>,
}

// A page turn reads the open document. A refresh always opens a new one.
pub struct Page(pub Arc<Book>, pub usize);

pub struct Request {
    pub files: Files,
    pub read_only: bool,
    pub path: String,
    pub bookmark: Option<Arc<Bookmark>>,
    pub members: Vec<Arc<str>>,
    /// One value of a table, and what it says if that table is still open.
    pub entry: Option<Arc<Entry>>,
    pub values: Option<Values>,
    /// Filled in by the reader if it had to open the table again.
    pub table: Option<Box<Table>>,
    pub archives: crate::pages::archive::Stack,
    pub jump: Option<Jump>,
    pub ignore_space: bool,
    pub block: usize,
    pub mode: Mode,
    pub options: Options,
    pub page: Option<Page>,
    pub reading: Option<crate::track::Reading>,
    /// The video or sound on screen, in case this reads the same file again.
    pub clips: media::video::Clips,
    /// Filled in by the reader, also for a file it then fails to show.
    pub detected: Option<FileInfo>,
    /// Known from an earlier read of the same file, or filled in by the reader.
    pub link: Option<Link>,
    /// In bytes of the file.
    pub largest_image: u64,
    /// The reader asked for a file that is too large to come by itself.
    pub download: bool,
    pub passwords: Passwords,
}

impl Request {
    pub fn new(files: Files, path: String, mode: Mode) -> Self {
        Self {
            files,
            path,
            mode,
            read_only: false,
            bookmark: None,
            members: vec![],
            entry: None,
            values: None,
            table: None,
            archives: Default::default(),
            jump: None,
            ignore_space: false,
            block: 0,
            options: Options::default(),
            page: None,
            reading: None,
            clips: Default::default(),
            detected: None,
            link: None,
            largest_image: 512 << 20,
            download: false,
            passwords: Default::default(),
        }
    }

    /// Only one version of the same.
    pub fn alone(&self, mode: Mode) -> Self {
        Self {
            members: self.members.clone(),
            entry: self.entry.clone(),
            options: self.options,
            largest_image: self.largest_image,
            download: self.download,
            passwords: self.passwords.clone(),
            ..Self::new(self.files.clone(), self.path.clone(), mode)
        }
    }
}

pub fn extension(p: &str) -> String {
    let name = p.rsplit('/').next().unwrap_or(p);
    let name = crate::language::versions(name).last().unwrap_or(name);
    Path::new(name)
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
