//! What a file is, how it can be shown and what each view is called.
use crate::{
    icons::Icon,
    language::Language,
    pages::{Compression, Source, archive},
    table,
};
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};

// Terminal output needs a copy without its codes. A larger file stays as it is
// until someone asks for one.
const OUTPUT: u64 = 64 << 20;

pub struct About {
    pub title: &'static str,
    /// Next to a version, on the switch and in history.
    pub short: &'static str,
    pub icon: Icon,
    pub detail: &'static str,
    /// Files with these names usually open this way.
    pub extensions: &'static [&'static str],
    /// Other terms that find the view.
    pub words: &'static [&'static str],
}

macro_rules! formats {
    ($($(#[$meta:meta])* $name:ident: $title:literal, $short:literal, $icon:ident, $detail:literal, $extensions:expr, $words:expr;)*) => {
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
        pub enum Format { $($(#[$meta])* $name),* }
        impl Format {
            pub const ALL: &[Self] = &[$(Self::$name),*];
            pub fn about(self) -> &'static About {
                const TABLE: &[About] = &[$(About {
                    title: $title,
                    short: $short,
                    icon: Icon::$icon,
                    detail: $detail,
                    extensions: &$extensions,
                    words: &$words,
                }),*];
                &TABLE[self as usize]
            }
        }
    };
}
formats! {
    #[default]
    Auto: "Automatic", "", RefreshCw, "", [], [];
    /// A position was asked for. Show the source if it has lines.
    Lines: "Automatic", "", RefreshCw, "", [], [];
    /// Called by its language.
    Text: "", "Source", CodeXml, "", [], [];
    Hex: "Hex", "Hex", Binary, "Binary", [], ["bytes"];
    Compressed: "Compressed bytes", "Compressed", Binary, "Binary", [], ["raw", "gzip", "zstd", "xz", "bzip2", "yaz0"];
    // A .dds is as often the source of a display file as a texture.
    Image: "Image preview", "Preview", Image, "",
        [
            "png", "jpeg", "jpg", "svg", "gif", "webp", "avif", "bmp", "ico", "heic", "heif",
            "jxl", "tiff", "tif", "exr", "hdr", "qoi", "tga", "psd", "jp2", "ppm", "pgm",
            "pnm", "bti", "tpl",
        ], ["photo", "picture", "texture", "dds"];
    Pdf: "PDF pages", "PDF", FileText, "", ["pdf"], [];
    Video: "Video", "Video", Play, "FFmpeg",
        ["mp4", "mkv", "webm", "mov", "avi", "mpeg", "thp"], ["h264", "hevc", "vp9", "av1", "movie"];
    Audio: "Audio", "Audio", Volume2, "FFmpeg",
        ["mp3", "m4a", "aac", "flac", "wav", "ogg", "opus", "aiff", "ast", "brstm"], ["sound", "music"];
    Font: "Font", "Font", ALargeSmall, "TrueType, OpenType, WOFF",
        ["ttf", "otf", "ttc", "otc", "woff", "woff2"], ["typeface", "glyphs", "characters", "variable"];
    Table: "Table", "Table", Table, "CSV, XLSX, SQLite",
        ["xlsx", "xlsm", "sqlite", "sqlite3", "db"],
        ["csv", "tsv", "excel", "spreadsheet", "workbook", "cells", "database"];
    Archive: "Archive", "Archive", File, "ZIP, 7z, tar, ISO", ["zip", "7z", "tar", "tgz", "tzst", "txz", "tbz2", "jar", "iso", "gcm", "arc"], ["disc"];
    JsonExplorer: "JSON explorer", "Explorer", Braces, "", [],
        ["tree", "structured", "columns", "jsonhero", "json hero"];
    /// Called by its language.
    Formatted: "", "Formatted", ListTree, "", [],
        ["pretty", "pretty print", "format", "json format", "minified"];
    Markdown: "Markdown preview", "Preview", FileText, "", [], ["md", "rendered", "readme"];
    /// Text in the colors that a program printed.
    Terminal: "Terminal output", "Preview", FileText, "", ["ansi"], ["escape codes", "colors"];
}

impl Format {
    pub fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::Formatted | Self::Terminal)
    }
    pub fn has_encoding(self) -> bool {
        self.is_text() || matches!(self, Self::JsonExplorer | Self::Markdown)
    }

    pub fn title(self, language: Language) -> &'static str {
        match self {
            Self::Text => language.0,
            Self::Formatted => crate::formatted::title(language),
            _ => self.about().title,
        }
    }

    /// Recognize the beginning of a file. Several signatures are ordinary
    /// words, such as BM, ID3 and MAC. They only count if the rest isn't text.
    pub fn detect(b: &[u8]) -> Self {
        if archive::Kind::detect(b).is_some() {
            Self::Archive
        } else if b.starts_with(b"%PDF-") {
            Self::Pdf
        } else if crate::font::extension(b).is_some() {
            Self::Font
        } else if crate::document::media::raster::pnm(b) {
            Self::Image
        } else if is_text(b) {
            if is_svg(b) { Self::Image } else { Self::Text }
        } else if crate::document::media::video::detect(b) {
            Self::Video
        } else if crate::document::media::audio::detect(b) {
            Self::Audio
        } else if crate::document::media::raster::detect(b) {
            Self::Image
        } else {
            Self::Hex
        }
    }
}

/// UTF-16 is often written without a byte order mark.
pub fn unicode(bytes: &[u8]) -> Option<&'static Encoding> {
    if let Some((encoding, _)) = Encoding::for_bom(bytes) {
        return Some(encoding);
    }
    let n = bytes.len() / 2;
    if n < 4 {
        return None;
    }
    [(1, UTF_16LE), (0, UTF_16BE)]
        .into_iter()
        .find_map(|(i, encoding)| {
            let ascii = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|p| {
                    p[i] == 0 && (p[1 - i].is_ascii_graphic() || p[1 - i].is_ascii_whitespace())
                })
                .count();
            (ascii * 4 > n * 3).then_some(encoding)
        })
}

// The same files that a text search covers.
fn has_lines(b: &[u8]) -> bool {
    unicode(b).is_some() || !b.contains(&0)
}

// Terminal output rings, backspaces and changes colors.
pub fn is_text(b: &[u8]) -> bool {
    let controls = b
        .iter()
        .filter(|c| matches!(c, 0..=6 | 14..=26 | 28..=31))
        .count();
    unicode(b).is_some() || !b.contains(&0) && controls * 32 <= b.len()
}

/// Exports of fixed-width fields can fill them up with NULs.
fn is_padded(b: &[u8]) -> bool {
    let rest: Vec<_> = b.iter().copied().filter(|c| *c != 0).collect();
    rest.len() * 2 > b.len() && is_text(&rest)
}

/// HTML and components often contain an SVG. Only the root element counts.
pub fn is_svg(b: &[u8]) -> bool {
    use quick_xml::events::Event;
    let mut xml = quick_xml::Reader::from_reader(b);
    loop {
        match xml.read_event() {
            Ok(Event::Start(tag) | Event::Empty(tag)) => {
                return tag.local_name().as_ref() == "svg";
            }
            Ok(Event::Text(text)) if text.trim().is_empty() => (),
            Ok(Event::Decl(_) | Event::PI(_) | Event::Comment(_) | Event::DocType(_)) => (),
            _ => return false,
        }
    }
}

/// What was found in a file. The view on screen can differ.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FileInfo {
    /// Original source lengths, before decoding or pretty printing.
    pub bytes: [Option<u64>; 2],
    pub packed: [Option<Compression>; 2],
    pub member: bool,
    pub table: Option<table::Input>,
    pub format: Format,
    pub language: Language,
    /// Either version can be read and searched by line.
    pub lines: bool,
    /// It holds codes that color it in a terminal.
    pub terminal: bool,
    /// This entry names a repository that is checked out here.
    pub repository: bool,
    /// Git ends the lines on disk differently, so that isn't a change.
    pub converted: bool,
}

impl FileInfo {
    // Keep quoting, delimiters and line endings visible in CSV diffs.
    pub fn automatic(self) -> Format {
        match self.table {
            Some(table::Input::Workbook | table::Input::Database) => Format::Table,
            Some(_) if self.bytes.contains(&None) => Format::Table,
            _ => self.format,
        }
    }

    pub fn detect(path: &str, sources: &[Option<Source>; 2], encoding: usize) -> Self {
        let extension = crate::document::extension(path);
        let bytes = sources.each_ref().map(|s| {
            s.as_ref()
                .map(|s| s.packed.map_or(s.size, |(_, size)| size))
        });
        let packed = sources
            .each_ref()
            .map(|s| s.as_ref()?.packed.map(|(method, _)| method));
        let inputs = || sources.iter().rev().flatten().filter(|s| s.size > 0);
        let delimited = table::Input::detect(path, Format::Text).is_some();
        let is_text = |b: &[u8]| is_text(b) || delimited && is_padded(b);
        let detect = |source: &Source| {
            // An empty tar has no header, only zero blocks. Don't treat
            // ordinary zero-filled binary data as an archive.
            if source.empty_tar()
                && matches!(extension.as_str(), "tar" | "tgz" | "tzst" | "txz" | "tbz2")
            {
                Format::Archive
            } else if archive::Kind::detect(&source.prefix).is_some() {
                // A disc image tells later than in the sample what it is.
                Format::Archive
            } else if crate::document::media::raster::named(&extension, source.sample()) {
                Format::Image
            } else {
                match Format::detect(source.sample()) {
                    Format::Hex if is_text(source.sample()) => Format::Text,
                    format => format,
                }
            }
        };
        let mut format = match inputs().next().map(detect) {
            Some(format) if inputs().all(|s| detect(s) == format) => format,
            Some(_) if !inputs().all(|s| is_text(s.sample())) => Format::Hex,
            _ => Format::Text,
        };
        let head = inputs().next().map_or("".into(), |src| {
            let head = src.sample();
            src.encoding(encoding)
                .decode_with_bom_removal(&head[..head.len().min(512)])
                .0
        });
        let mut language = Language::detect(path, &head);
        if inputs().next().is_some_and(|s| is_svg(s.sample())) {
            if language == Language::PLAIN {
                language = Language::XML;
            } else if language != Language::XML && format == Format::Image {
                // A component or a template can be a single icon.
                format = Format::Text;
            }
        }
        let table = table::Input::detect(path, format);
        let codes = |s: &Source| {
            let text = s.encoding(encoding).decode(s.sample()).0;
            text.contains("\x1b[")
        };
        let terminal = format == Format::Text && language.output() && inputs().any(codes);
        // Colors can hide a change, so a comparison starts with the codes.
        if terminal && sources.iter().any(Option::is_none) && inputs().all(|s| s.size <= OUTPUT) {
            format = Format::Terminal;
        }
        let database = |s: &Source| s.prefix.starts_with(table::MAGIC);
        Self {
            bytes,
            packed,
            member: false,
            terminal,
            repository: false,
            converted: false,
            table: table.or_else(|| {
                (inputs().next().is_some() && inputs().all(database))
                    .then_some(table::Input::Database)
            }),
            format,
            language,
            lines: format.is_text() || sources.iter().flatten().any(|s| has_lines(s.sample())),
        }
    }

    /// The likely result, to keep the header still while a file is read.
    pub fn expect(path: &str) -> Self {
        let extension = crate::document::extension(path);
        let format = Format::ALL
            .iter()
            .copied()
            .find(|f| f.about().extensions.contains(&extension.as_str()))
            .unwrap_or(Format::Text);
        let language = Language::detect(path, "");
        Self {
            format,
            language,
            lines: format == Format::Text || language != Language::PLAIN,
            ..Default::default()
        }
    }

    pub fn source_lines(self) -> bool {
        !self.member && !self.compressed()
    }
    pub fn compressed(self) -> bool {
        self.packed.iter().any(Option::is_some)
    }
}

#[cfg(test)]
impl From<&str> for FileInfo {
    fn from(path: &str) -> Self {
        Self::expect(path)
    }
}

/// What the reader chose for a file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub format: Format,
    pub language: Option<Language>,
    /// An index into [ENCODINGS].
    pub encoding: usize,
}

impl Options {
    // Only the contents can tell whether there are lines to show, or JSON to
    // format.
    pub fn settle(mut self, detected: FileInfo) -> Self {
        self.format = match self.format {
            // Terminal output has the same ones.
            Format::Lines if detected.lines && detected.format != Format::Terminal => Format::Text,
            Format::Lines => Format::Auto,
            Format::Auto if detected.format == Format::Formatted => detected.format,
            format => format,
        };
        self
    }
    pub fn resolve(self, detected: FileInfo) -> Format {
        match self.settle(detected).format {
            Format::Auto | Format::Lines => detected.automatic(),
            Format::Compressed => Format::Hex,
            format => format,
        }
    }
    pub fn language_of(self, detected: FileInfo) -> Language {
        if self.terminal(detected) {
            return Language::TERMINAL;
        }
        self.language.unwrap_or(detected.language)
    }
    /// Whether to show what the text looked like in a terminal.
    pub fn terminal(self, detected: FileInfo) -> bool {
        self.resolve(detected) == Format::Terminal
    }
}

pub const ENCODINGS: &[&str] = &[
    "Auto",
    "UTF-8",
    "UTF-16LE",
    "UTF-16BE",
    "windows-1252",
    "windows-1251",
    "windows-1250",
    "ISO-8859-2",
    "ISO-8859-15",
    "Shift_JIS",
    "EUC-JP",
    "EUC-KR",
    "GB18030",
    "Big5",
    "KOI8-R",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(path: &str, sides: [Option<&[u8]>; 2]) -> FileInfo {
        FileInfo::detect(path, &sides.map(|s| Some(Source::bytes(s?.to_vec()))), 0)
    }

    #[test]
    fn contents_decide_between_text_and_previews() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg'/>";
        for (data, expected) in [
            (svg.to_owned(), Format::Image),
            (
                format!(
                    "\u{feff}<?xml version='1.0'?>\n<!-- <html> -->\n<!DOCTYPE svg [<!ENTITY a \"b\">]>\n{svg}"
                ),
                Format::Image,
            ),
            (
                "<x:svg xmlns:x='http://www.w3.org/2000/svg'>".into(),
                Format::Image,
            ),
            (format!("<!DOCTYPE html>\n<html>{svg}</html>"), Format::Text),
            (
                format!("<script>let a = 1 < 2;</script>\n{svg}"),
                Format::Text,
            ),
            ("P1: fix the login\nP2: docs\n".into(), Format::Text),
            ("P5 rename 3 files\n".into(), Format::Text),
            ("P6\n# Gray\n2 1\n255\n<<<<<<".into(), Format::Image),
            ("BMI calculator".into(), Format::Text),
            ("ID3 tag notes".into(), Format::Text),
            ("\x1b[1m\x1b[31merror\x1b(B\x1b[m\n".into(), Format::Text),
            ("%PDF-1.6\n".into(), Format::Pdf),
            (
                "BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".into(),
                Format::Image,
            ),
            ("BM\0\0\0\0".into(), Format::Hex),
            (
                "\0\x01\0\0\0\x0a\0\x40\0\x03\0\x20GDEF".into(),
                Format::Font,
            ),
            ("\0\x01\0\0Standard Jet DB\0".into(), Format::Hex),
            ("OTTO\0\x09\0\x40\0\x03\0\x10CFF ".into(), Format::Font),
            ("OTTO said hello again".into(), Format::Text),
            ("ttcf\0\x01\0\0\0\0\0\x02".into(), Format::Font),
            ("wOFF\0\x01\0\0\0\0\x01\0\0\x01\0\0".into(), Format::Font),
            ("wOF2OTTO\0\0\x01\0\0\x01\0\0".into(), Format::Font),
            ("ID3\x03\0\0\0".into(), Format::Audio),
            ("\0\0\0\x18ftypavif\0\0\0\0avifmif1".into(), Format::Image),
            ("\0\0\0\x18ftypmif1\0\0\0\0mif1heic".into(), Format::Image),
            ("\0\0\0\x18ftypisom\0\0\0\0isomavc1".into(), Format::Video),
            ("DDS |\0\0\0".into(), Format::Image),
            ("DDS is a database".into(), Format::Text),
            ("\x7fELF\0\n".into(), Format::Hex),
        ] {
            assert_eq!(Format::detect(data.as_bytes()), expected, "{data:?}");
        }
        // Two kinds of text still have a diff.
        let format = |a: &[u8], b: &[u8]| detect("icon.svg", [Some(a), Some(b)]).format;
        assert_eq!(format(svg.as_bytes(), b"todo"), Format::Text);
        assert_eq!(format(b"%PDF-1.6\n\0", b"plain"), Format::Hex);
        // TGA has no signature, so the name has to agree.
        let tga = b"\0\0\x02\0\0\0\0\0\0\0\0\0\x10\0\x10\0\x20\x08";
        assert_eq!(detect("a.tga", [None, Some(tga)]).format, Format::Image);
        assert_eq!(detect("a.bin", [None, Some(tga)]).format, Format::Hex);
        // NULs in a table are padding, unless there is little else.
        let format = |name: &str, data: &[u8]| detect(name, [None, Some(data)]).format;
        assert_eq!(format("a.csv", b"id,name\n1,Bob\0\0\0\n"), Format::Text);
        assert_eq!(format("a.bin", b"id,name\n1,Bob\0\0\0\n"), Format::Hex);
        assert_eq!(format("a.csv", b"\x1f\x8b\x08\0\0\0\0\0"), Format::Hex);
    }

    #[test]
    fn views_and_languages_are_independent() {
        let svg = detect("drawing", [None, Some(b"<svg></svg>")]);
        assert_eq!(svg.format, Format::Image);
        assert_eq!(svg.language, Language::XML);
        let component = detect("Icon.svelte", [None, Some(b"<svg></svg>")]);
        assert_eq!(component.format, Format::Text);
        // A position in a file only opens the source if there is one.
        let at = |data: &[u8]| {
            let options = Options {
                format: Format::Lines,
                ..Default::default()
            };
            options.resolve(detect("input", [None, Some(data)]))
        };
        assert_eq!(at(b"\x1b[32mok\x1b[m\n"), Format::Terminal);
        assert_eq!(at(b"<svg></svg>"), Format::Text);
        assert_eq!(at(b"\x01\x02\x03\n"), Format::Text);
        assert_eq!(at(b"\x7fELF\0\n\xb5\x91\n"), Format::Hex);
        let png = b"\x89PNG\r\n\x1a\n\0\x1b[";
        assert_eq!(at(png), Format::Image);
        assert_eq!(detect("a.png", [None, Some(png)]).language, Language::PLAIN);
    }
}
