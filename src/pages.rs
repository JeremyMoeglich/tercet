// Stream large sources once. Decode a small window of blocks into lines and
// diff rows. Live binary files can be read directly by offset.
pub mod archive;
mod compressed;
use crate::{
    document::{Comparison, Mode, Text},
    git,
    language::Language,
};
use anyhow::{Result, ensure};
pub use compressed::{Compression, LIMIT as EXPANDED_LIMIT};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

#[cfg(windows)]
use crate::windows_file::FileExt;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

pub const ROWS: usize = 1024;
pub const SMALL_FILE: u64 = 2 << 20;
const HEX_BYTES: usize = ROWS * 16;
const SEGMENT: usize = 4096;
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    #[default]
    Auto,
    /// A position was asked for. Show the source if it has lines.
    Lines,
    Text,
    Hex,
    Compressed,
    Archive,
    Table,
    Image,
    Video,
    Audio,
    Pdf,
    JsonExplorer,
    JsonFormatted,
    Markdown,
}

impl Format {
    pub fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::JsonFormatted)
    }
    pub fn has_encoding(self) -> bool {
        self.is_text() || matches!(self, Self::JsonExplorer | Self::Markdown)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FileInfo {
    /// Original source lengths, before decoding or pretty printing.
    pub bytes: [Option<u64>; 2],
    pub packed: [Option<Compression>; 2],
    pub member: bool,
    pub table: Option<crate::table::Input>,
    pub format: Format,
    pub language: Language,
    /// Either version can be read and searched by line.
    pub lines: bool,
    /// This entry names a repository that is checked out here.
    pub repository: bool,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub format: Format,
    pub language: Option<Language>,
    pub encoding: usize,
}

impl Options {
    // Only the contents can tell whether a file has lines to show.
    pub fn settle(mut self, detected: FileInfo) -> Self {
        if self.format == Format::Lines {
            self.format = if detected.lines {
                Format::Text
            } else {
                Format::Auto
            };
        }
        self
    }
    pub fn resolve(self, detected: FileInfo) -> Format {
        match self.settle(detected).format {
            Format::Auto | Format::Lines => detected.automatic(),
            Format::Compressed => Format::Hex,
            format => format,
        }
    }
}

impl FileInfo {
    // Keep quoting, delimiters and line endings visible in CSV diffs.
    pub fn automatic(self) -> Format {
        match self.table {
            Some(crate::table::Input::Workbook | crate::table::Input::Database) => Format::Table,
            Some(_)
                if self.bytes.contains(&None)
                    && self
                        .bytes
                        .iter()
                        .flatten()
                        .all(|n| *n <= crate::table::SIZE) =>
            {
                Format::Table
            }
            _ => self.format,
        }
    }

    pub fn detect(path: &str, sources: &[Option<Source>; 2], encoding: usize) -> Self {
        let bytes = sources.each_ref().map(|s| {
            s.as_ref()
                .map(|s| s.packed.map_or(s.size, |(_, size)| size))
        });
        let packed = sources
            .each_ref()
            .map(|s| s.as_ref()?.packed.map(|(method, _)| method));
        let mut inputs = sources.iter().rev().flatten().filter(|s| s.size > 0);
        let Some(src) = inputs.next() else {
            return Self {
                bytes,
                packed,
                member: false,
                repository: false,
                table: crate::table::Input::detect(path, Format::Text),
                format: Format::Text,
                language: Language::detect(path, ""),
                lines: true,
            };
        };
        let detect = |source: &Source| {
            // An empty tar has no header, only zero blocks. Don't treat
            // ordinary zero-filled binary data as an archive.
            if source.empty_tar()
                && path.rsplit_once('.').is_some_and(|(_, e)| {
                    matches!(e.to_ascii_lowercase().as_str(), "tar" | "tgz" | "tzst")
                })
            {
                Format::Archive
            } else {
                source.guess()
            }
        };
        let guess = detect(src);
        let format = if inputs.any(|other| detect(other) != guess) {
            Format::Hex
        } else {
            guess
        };
        let prefix = &src.prefix[..src.prefix.len().min(512)];
        let head = src.encoding(encoding).decode_with_bom_removal(prefix).0;
        let language = if guess == Format::Image && is_svg(&src.prefix) {
            Language::XML
        } else {
            Language::detect(path, &head)
        };
        Self {
            bytes,
            packed,
            member: false,
            repository: false,
            table: crate::table::Input::detect(path, format).or_else(|| {
                let mut inputs = sources.iter().flatten().filter(|s| s.size > 0);
                let database = |s: &Source| s.prefix.starts_with(crate::table::MAGIC);
                (inputs.next().is_some_and(database) && inputs.all(database))
                    .then_some(crate::table::Input::Database)
            }),
            format,
            language,
            lines: sources.iter().flatten().any(Source::has_lines),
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
    fn from(ext: &str) -> Self {
        Self {
            format: Format::Text,
            language: Language::detect(ext, ""),
            lines: true,
            ..Default::default()
        }
    }
}

pub enum Input {
    File(File, u64),
    Git(git::BlobReader),
    Expanded(Box<dyn Read + Send>),
    Empty,
}
impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(f, offset) => {
                // Cloned file handles share a cursor. Always pass the offset,
                // including while indexing and viewing the same live file.
                let n = f.read_at(buf, *offset)?;
                *offset += n as u64;
                Ok(n)
            }
            Self::Git(reader) => reader.read(buf),
            Self::Expanded(reader) => reader.read(buf),
            Self::Empty => Ok(0),
        }
    }
}
pub fn fits_in_memory(text: &str) -> bool {
    text.lines()
        .enumerate()
        .all(|(i, line)| i < 50000 && line.len() <= 128 * 1024)
}

pub struct Source {
    pub input: Input,
    // A lower bound while a decompression stream is still open.
    pub size: u64,
    pub packed: Option<(Compression, u64)>,
    pub prefix: Vec<u8>,
    pub original_encoding: Option<&'static str>,
    /// Where a live file is, for readers that look beside it.
    pub path: Option<PathBuf>,
}
impl Source {
    // Archive directories and video decoders need random access. Use an
    // existing regular file directly, including large worktree files.
    pub fn into_file(self, cancel: &dyn Fn() -> bool) -> Result<File> {
        let mut file = if let Input::File(file, _) = &self.input {
            file.try_clone()?
        } else {
            let mut reader = compressed::Limited::new(Cursor::new(self.prefix).chain(self.input));
            spool(&mut reader, cancel)?
        };
        file.rewind()?;
        Ok(file)
    }

    pub fn from_git(
        root: &Path,
        rev: Option<&str>,
        path: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<Self> {
        let regular = || {
            let Some(rev) = rev else {
                return Self::disk(root, path);
            };
            match git::blob(root, rev, path, SMALL_FILE, &cancel)? {
                git::Blob::Bytes(data) => Ok(Self::bytes(data)),
                git::Blob::Large(blob) => {
                    let size = blob.size;
                    Self::from_input(Input::Git(blob.open(root)?), size)
                }
            }
        };
        // Unchanged submodules have no raw diff record.
        regular().or_else(|e| {
            if !cancel()
                && (rev.is_some()
                    || crate::files::entry_type(root, &crate::files::relative(path))
                        .is_some_and(|t| t.is_dir()))
            {
                Self::gitlink(root, rev, path).map_err(|_| e)
            } else {
                Err(e)
            }
        })
    }
    pub fn disk(root: &Path, path: &str) -> Result<Self> {
        let relative = crate::files::relative(path);
        let ty = crate::files::inspect(root, &relative, |_| {})?;
        let path = root.join(relative);
        if ty.is_symlink() {
            return Ok(Self::bytes(
                fs::read_link(path)?.as_os_str().as_encoded_bytes().to_vec(),
            ));
        }
        ensure!(ty.is_file(), "Not a regular file");
        let file = File::open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path: Some(path),
            ..Self::from_input(Input::File(file, 0), size)?
        })
    }
    pub fn gitlink(root: &Path, rev: Option<&str>, path: &str) -> Result<Self> {
        let text = match git::gitlink(root, rev, path)? {
            Some(id) => format!("Subproject commit {id}\n"),
            None => "No commits yet\n".into(),
        };
        Ok(Self::bytes(text.into_bytes()))
    }
    fn from_input(mut input: Input, size: u64) -> Result<Self> {
        let mut prefix = vec![];
        input.by_ref().take(16384).read_to_end(&mut prefix)?;
        Ok(Self {
            input,
            size,
            prefix,
            original_encoding: None,
            path: None,
            packed: None,
        })
    }
    // Already buffered inputs don't need a second copy of the same bytes.
    pub fn bytes(data: Vec<u8>) -> Self {
        Self {
            size: data.len() as u64,
            prefix: data,
            input: Input::Empty,
            original_encoding: None,
            path: None,
            packed: None,
        }
    }

    fn sample(&self) -> &[u8] {
        &self.prefix[..self.prefix.len().min(16384)]
    }

    // Retain the input for paging when a short file has many or very long lines.
    pub fn small_text(&mut self, enc: &'static Encoding) -> Result<Option<String>> {
        if self.size > SMALL_FILE {
            return Ok(None);
        }
        self.buffer_up_to(SMALL_FILE)?;
        if self.prefix.len() as u64 > SMALL_FILE {
            return Ok(None);
        }
        let text = enc.decode_with_bom_removal(&self.prefix).0;
        Ok(fits_in_memory(&text).then(|| text.into_owned()))
    }

    // small_text has retained the complete input. Only admit a lossless,
    // regular file, never a link target, decoded preview or Git object.
    pub fn writable(&self, decoded: &str) -> bool {
        matches!(&self.input, Input::File(file, _) if crate::files::edit_metadata(file).is_ok())
            && !decoded.contains('\0')
            && self
                .prefix
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.prefix)
                == decoded.as_bytes()
    }

    pub fn inner<'a>(&self, path: &'a str) -> &'a str {
        self.packed.map_or(path, |(method, _)| method.inner(path))
    }

    pub fn all(&mut self) -> Result<Vec<u8>> {
        self.buffer()?;
        Ok(std::mem::take(&mut self.prefix))
    }
    // Recognize a complete, ordinary Git LFS pointer. It stays readable
    // as source. Never try to fetch the object while previewing a file.
    pub fn lfs_size(&self) -> Option<u64> {
        if self.size > 1024 || self.size != self.prefix.len() as u64 {
            return None;
        }
        let mut lines = std::str::from_utf8(&self.prefix).ok()?.lines();
        if lines.next()? != "version https://git-lfs.github.com/spec/v1" {
            return None;
        }
        let id = lines.next()?.strip_prefix("oid sha256:")?;
        let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
        (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) && lines.next().is_none())
            .then_some(size)
    }

    // The same files that a text search covers.
    fn has_lines(&self) -> bool {
        let b = self.sample();
        Encoding::for_bom(b).is_some() || utf16(b).is_some() || !b.contains(&0)
    }

    pub fn guess(&self) -> Format {
        let b = self.sample();
        if archive::Kind::detect(b).is_some() {
            return Format::Archive;
        }
        if b.starts_with(crate::table::MAGIC) {
            return Format::Hex;
        }
        if b.starts_with(b"%PDF-") {
            return Format::Pdf;
        }
        if crate::document::media::video::detect(b) {
            return Format::Video;
        }
        if crate::document::media::audio::detect(b) {
            return Format::Audio;
        }
        if image::guess_format(b).is_ok() || is_svg(b) {
            return Format::Image;
        }
        if Encoding::for_bom(b).is_some() || utf16(b).is_some() {
            return Format::Text;
        }
        let controls = b
            .iter()
            .filter(|&&c| c < 32 && !matches!(c, 9 | 10 | 12 | 13))
            .count();
        if b.contains(&0) || controls * 32 > b.len() {
            Format::Hex
        } else {
            Format::Text
        }
    }
    pub fn encoding(&self, index: usize) -> &'static Encoding {
        if self.original_encoding.is_some() {
            return UTF_8;
        }
        let bytes = self.sample();
        if let Some(enc) = Encoding::for_label(ENCODINGS[index].as_bytes()) {
            return enc;
        }
        if let Some((enc, _)) = Encoding::for_bom(bytes) {
            return enc;
        }
        if let Some(enc) = utf16(bytes) {
            return enc;
        }
        if std::str::from_utf8(bytes).is_err_and(|e| e.error_len().is_some()) {
            WINDOWS_1252
        } else {
            UTF_8
        }
    }
}
fn utf16(bytes: &[u8]) -> Option<&'static Encoding> {
    let n = bytes.len() / 2;
    if n < 4 {
        return None;
    }
    for (i, encoding) in [(1, UTF_16LE), (0, UTF_16BE)] {
        if bytes
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|p| {
                p[i] == 0 && (p[1 - i].is_ascii_graphic() || p[1 - i].is_ascii_whitespace())
            })
            .count()
            * 4
            > n * 3
        {
            return Some(encoding);
        }
    }
    None
}
pub fn is_svg(b: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&b[..b.len().min(16384)]);
    head.trim_start_matches(['\u{feff}', ' ', '\r', '\n', '\t'])
        .starts_with('<')
        && head.contains("<svg")
}

// One sparse record per changed block, shared by both sides of the
// minimap and change navigation. Each mask bit covers sixteen rows.
struct Marks {
    page: usize,
    masks: [u64; 2],
    continued: bool,
    starts: bool,
}

// Blocks can start in the middle of a source line. Keep the line and
// UTF-16 column together so seeking and language servers agree at seams.
#[derive(Clone, Copy, Default)]
struct Block {
    offset: u64,
    len: usize,
    at: (usize, usize),
}
impl Block {
    fn end(&self) -> u64 {
        self.offset + self.len as u64
    }

    fn read(self, file: &File, buf: &mut Vec<u8>) -> io::Result<()> {
        buf.resize(self.len, 0);
        file.read_exact_at(buf, self.offset)
    }
}

// Counting leading bytes also works for a UTF-8 character split across reads.
pub fn utf16_units(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .map(|&b| usize::from(b & 0xc0 != 0x80) + usize::from(b >= 0xf0))
        .sum()
}

fn tail_column(previous: usize, bytes: &[u8]) -> usize {
    let tail = bytes.rsplit(|&b| b == b'\n').next().unwrap();
    let start = if tail.len() == bytes.len() {
        previous
    } else {
        0
    };
    start + utf16_units(tail)
}

#[derive(Default)]
struct Index {
    blocks: Vec<Block>,
    changes: Vec<Marks>, // Both sides use the aligned target index.
    tail_rows: usize,
    done: bool,
    error: Option<String>,
}
struct Side {
    file: File,
    direct: Option<u64>,
    index: Arc<Mutex<Index>>,
}
fn spool(reader: &mut impl Read, cancel: &dyn Fn() -> bool) -> Result<File> {
    let mut file = scratch()?;
    let mut buffer = vec![0; 65536];
    loop {
        ensure!(!cancel(), "Cancelled");
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            return Ok(file);
        }
        file.write_all(&buffer[..n])?;
    }
}

pub fn scratch() -> Result<File> {
    let dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet");
    fs::create_dir_all(&dir)?;
    Ok(tempfile::tempfile_in(dir)?)
}
impl Side {
    fn new(source: Source, hex: bool, encoding: &'static Encoding) -> Result<Self> {
        if hex && let Input::File(f, _) = &source.input {
            return Ok(Self {
                file: f.try_clone()?,
                direct: Some(source.size),
                index: Default::default(),
            });
        }
        let (file, mut writer) = match &source.input {
            Input::File(f, _) if encoding == UTF_8 => (f.try_clone()?, None),
            _ => {
                let output = scratch()?;
                (output.try_clone()?, Some(output))
            }
        };
        let index = Arc::new(Mutex::new(Index::default()));
        let weak = Arc::downgrade(&index);
        std::thread::spawn(move || {
            let bom = source.prefix.starts_with(&[0xEF, 0xBB, 0xBF]);
            let reader = Cursor::new(source.prefix).chain(source.input);
            let result = if let Some(writer) = &mut writer {
                stream(reader, writer, &weak, hex, encoding)
            } else {
                index_utf8(reader, &weak, bom)
            };
            if let Some(index) = weak.upgrade() {
                let mut idx = index.lock().unwrap();
                idx.done = true;
                idx.error = result.err().map(|e| e.to_string());
            }
        });
        Ok(Self {
            file,
            direct: None,
            index,
        })
    }
    fn count(&self) -> Result<(usize, bool)> {
        if let Some(size) = self.direct {
            return Ok((size.div_ceil(HEX_BYTES as u64) as usize, true));
        }
        let index = self.index.lock().unwrap();
        if let Some(e) = &index.error {
            anyhow::bail!("{e}");
        }
        Ok((index.blocks.len(), index.done))
    }
    fn block(&self, page: usize) -> Option<Block> {
        if let Some(size) = self.direct {
            let offset = page as u64 * HEX_BYTES as u64;
            Some(Block {
                offset,
                len: size.saturating_sub(offset).min(HEX_BYTES as u64) as usize,
                at: (page * ROWS, 0),
            })
        } else {
            self.index.lock().unwrap().blocks.get(page).copied()
        }
    }
    fn read(
        &self,
        page: usize,
        hex: bool,
        endings: &mut Vec<&'static str>,
    ) -> Result<(String, Vec<(usize, usize)>)> {
        let Some(block) = self.block(page) else {
            return Ok(Default::default());
        };
        let mut buf = vec![];
        block.read(&self.file, &mut buf)?;
        if hex {
            return Ok((hex_dump(&buf, block.offset), vec![]));
        }
        let (line, mut column) = block.at;
        let data = String::from_utf8_lossy(&buf);
        let mut lines = vec![];
        let mut out = String::with_capacity(data.len());
        for (i, raw) in data.split_inclusive('\n').enumerate() {
            let (mut s, ending) = crate::document::split_ending(raw);
            while s.len() > SEGMENT {
                let cut = s.floor_char_boundary(SEGMENT);
                out.push_str(&s[..cut]);
                out.push('\n');
                lines.push((line + i, column));
                column += s[..cut].encode_utf16().count();
                endings.push("");
                s = &s[cut..];
            }
            // Preserve real line endings when building the diff. Synthetic
            // separators above only split exceptionally long source lines.
            out.push_str(s);
            out.push_str(ending);
            lines.push((line + i, column));
            column = 0;
            endings.push(ending);
        }
        Ok((out, lines))
    }
}

// A live UTF-8 worktree file is already seekable. Index offsets on the
// original descriptor without writing a second copy, even for sparse files.
fn index_utf8(mut reader: impl Read, weak: &Weak<Mutex<Index>>, bom: bool) -> Result<()> {
    let mut buffer = vec![0; 65536];
    let mut block = Block::default();
    if bom {
        reader.read_exact(&mut [0; 3])?;
        block.offset = 3;
    }
    let (mut line, mut column) = (0, 0);
    while weak.strong_count() > 0 {
        let n = reader.read(&mut buffer)?;
        let Some(index) = weak.upgrade() else { break };
        let publish = |block: &mut Block, at: (usize, usize)| {
            let mut idx = index.lock().unwrap();
            idx.tail_rows = at.0 - block.at.0 + usize::from(at.1 != 0);
            idx.blocks.push(*block);
            *block = Block {
                offset: block.end(),
                len: 0,
                at,
            };
        };
        if n == 0 {
            if block.len > 0 {
                publish(&mut block, (line, column));
            }
            break;
        }
        let mut start = 0;
        for (i, &byte) in buffer[..n].iter().enumerate() {
            if block.len >= 512 * 1024 && byte & 0xC0 != 0x80 && byte != b'\n' {
                column = tail_column(column, &buffer[start..i]);
                start = i;
                publish(&mut block, (line, column));
            }
            block.len += 1;
            if byte == b'\n' {
                line += 1;
                if line - block.at.0 == ROWS {
                    publish(&mut block, (line, 0));
                }
            }
        }
        column = tail_column(column, &buffer[start..n]);
    }
    Ok(())
}

fn stream(
    mut input: impl Read,
    file: &mut File,
    weak: &Weak<Mutex<Index>>,
    hex: bool,
    encoding: &'static Encoding,
) -> Result<()> {
    let mut raw = vec![0; 65536];
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let mut data = String::with_capacity(raw.len() * 4 + 16);
    let mut offset = 0;
    let mut at = (0, 0);
    let mut block = Vec::new();
    let mut rows = 0;
    let mut flush = |block: &mut Vec<u8>, at: (usize, usize), rows: usize| -> Result<()> {
        if !block.is_empty()
            && let Some(index) = weak.upgrade()
        {
            file.write_all_at(block, offset)?;
            let mut index = index.lock().unwrap();
            index.blocks.push(Block {
                offset,
                len: block.len(),
                at,
            });
            index.tail_rows = rows + usize::from(!block.ends_with(b"\n"));
            offset += block.len() as u64;
            block.clear();
        }
        Ok(())
    };
    let mut start = at;
    while weak.strong_count() > 0 {
        let n = match input.read(&mut raw) {
            Ok(n) => n,
            Err(error) => {
                flush(&mut block, start, rows)?;
                return Err(error.into());
            }
        };
        if hex {
            let mut bytes = &raw[..n];
            while !bytes.is_empty() {
                let len = (HEX_BYTES - block.len()).min(bytes.len());
                block.extend_from_slice(&bytes[..len]);
                bytes = &bytes[len..];
                if block.len() == HEX_BYTES {
                    flush(&mut block, (0, 0), 0)?;
                }
            }
        } else {
            data.clear();
            let (result, read, _) = decoder.decode_to_string(&raw[..n], &mut data, n == 0);
            ensure!(
                read == n && result == encoding_rs::CoderResult::InputEmpty,
                "Decoder buffer exhausted"
            );
            for s in data.split_inclusive('\n') {
                block.extend_from_slice(s.as_bytes());
                if s.ends_with('\n') {
                    rows += 1;
                    at = (at.0 + 1, 0);
                } else {
                    at.1 += s.encode_utf16().count();
                }
                if rows == ROWS || block.len() >= 512 * 1024 {
                    flush(&mut block, start, rows)?;
                    start = at;
                    rows = 0;
                }
            }
        }
        if n == 0 {
            flush(&mut block, start, rows)?;
            break;
        }
    }
    Ok(())
}

pub fn hex_dump(data: &[u8], offset: u64) -> String {
    let mut text = String::with_capacity(data.len() * 5);
    for (i, row) in data.chunks(16).enumerate() {
        let _ = write!(text, "{:08X}  ", offset + (16 * i) as u64);
        for j in 0..16 {
            if j == 8 {
                text.push(' ');
            }
            if let Some(b) = row.get(j) {
                let _ = write!(text, "{b:02X} ");
            } else {
                text.push_str("   ");
            }
        }
        text.push(' ');
        for b in row {
            text.push(if b.is_ascii_graphic() || *b == 32 {
                *b as char
            } else {
                '.'
            });
        }
        text.push('\n');
    }
    text
}

// Look ahead on both sides, then cut the next page at the same *diff row*.
// An insertion consumes only target lines. Carry the unused source lines
// forward instead of restarting both inputs at a multiple of ROWS.
#[derive(Default)]
struct Window {
    data: Vec<u8>,
    next: usize,
    offset: u64,
    line: usize,
    column: usize,
}
impl Window {
    fn fill(&mut self, side: &Side, cancelled: &impl Fn() -> bool) -> Result<()> {
        let mut lines = self.data.iter().filter(|&&b| b == b'\n').count();
        while lines < 2 * ROWS && self.data.len() < 1024 * 1024 {
            if cancelled() {
                return Ok(());
            }
            let (n, done) = side.count()?;
            if self.next >= n {
                if done {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            let Block { offset, len, .. } = side.index.lock().unwrap().blocks[self.next];
            if self.next == 0 {
                self.offset = offset;
            }
            self.next += 1;
            let at = self.data.len();
            self.data.resize(at + len, 0);
            side.file.read_exact_at(&mut self.data[at..], offset)?;
            lines += self.data[at..].iter().filter(|&&b| b == b'\n').count();
        }
        Ok(())
    }
    fn take(&mut self, rows: usize) -> (Block, usize) {
        let len = self
            .data
            .split_inclusive(|&b| b == b'\n')
            .take(rows)
            .map(<[u8]>::len)
            .sum();
        let block = Block {
            offset: self.offset,
            len,
            at: (self.line, self.column),
        };
        self.offset = block.end();
        self.column = tail_column(self.column, &self.data[..len]);
        self.line += self.data[..len].iter().filter(|&&b| b == b'\n').count();
        let rows = self.line - block.at.0 + usize::from(len > 0 && self.data[len - 1] != b'\n');
        self.data.drain(..len);
        (block, rows)
    }
}
fn aligned_cut(
    old: &[u8],
    new: &[u8],
    comparison: Comparison,
    mut edit: impl FnMut([usize; 2], [usize; 2]),
) -> ([usize; 2], [u64; 2]) {
    if old == new {
        return ([ROWS; 2], [0; 2]);
    }
    let diff = comparison.diff(old, new);
    let (mut a, mut b, mut left) = (0, 0, ROWS);
    let mut changes = [0u64; 2];
    for h in diff.hunks() {
        let common = h.before.start as usize - a;
        if common >= left {
            break;
        }
        a += common;
        b += common;
        left -= common;
        let first = (ROWS - left) * 64 / ROWS;
        for (mask, n) in changes.iter_mut().zip([h.before.len(), h.after.len()]) {
            if n > 0 {
                let last = (ROWS - left + n.min(left) - 1) * 64 / ROWS;
                *mask |= (u64::MAX << first) & (u64::MAX >> (63 - last));
            }
        }
        edit([a, b], [h.before.len().min(left), h.after.len().min(left)]);
        a += h.before.len().min(left);
        b += h.after.len().min(left);
        left = left.saturating_sub(h.before.len().max(h.after.len()));
        if left == 0 {
            break;
        }
    }
    ([a + left, b + left], changes)
}
// Git grep delivers matches in line order. Diff only the file it is
// currently reporting and retain at most one page of large-file edits.
pub struct ChangedLines {
    side: usize,
    ranges: Vec<std::ops::Range<usize>>,
    rolling: Option<([Side; 2], [Window; 2])>,
}

impl ChangedLines {
    pub fn new(mut a: Source, mut b: Source, side: usize) -> Result<Self> {
        let (left, right) = (a.encoding(0), b.encoding(0));
        let mut ranges = Vec::new();
        let rolling = if let Some(old) = a.small_text(left)?
            && let Some(new) = b.small_text(right)?
        {
            let diff = Comparison::Exact.diff(old.as_bytes(), new.as_bytes());
            for h in diff.hunks() {
                let r = if side == 0 { h.before } else { h.after };
                if !r.is_empty() {
                    ranges.push(r.start as usize..r.end as usize);
                }
            }
            None
        } else {
            Some((
                [Side::new(a, false, left)?, Side::new(b, false, right)?],
                Default::default(),
            ))
        };
        Ok(Self {
            side,
            ranges,
            rolling,
        })
    }

    pub fn contains(&mut self, line: usize, cancel: &impl Fn() -> bool) -> Result<bool> {
        let side = self.side;
        if let Some((inputs, windows)) = &mut self.rolling {
            while line >= windows[side].line {
                // Very long lines can span several blocks.
                if self.ranges.last().is_some_and(|r| r.contains(&line)) {
                    return Ok(true);
                }
                for (window, source) in windows.iter_mut().zip(inputs.iter()) {
                    window.fill(source, cancel)?;
                }
                if cancel() || windows.iter().all(|w| w.data.is_empty()) {
                    return Ok(false);
                }
                self.ranges.clear();
                let (cut, _) = aligned_cut(
                    &windows[0].data,
                    &windows[1].data,
                    Comparison::Exact,
                    |at, count| {
                        let start = windows[side].line + at[side];
                        if count[side] > 0 {
                            self.ranges.push(start..start + count[side]);
                        }
                    },
                );
                for (window, n) in windows.iter_mut().zip(cut) {
                    window.take(n);
                }
            }
        }
        let i = self.ranges.partition_point(|r| r.end <= line);
        Ok(self.ranges.get(i).is_some_and(|r| r.contains(&line)))
    }
}

// Use the same rolling diff as Compare, but leave the current book's
// original page boundaries intact. A deleted block consumes no visible rows.
pub fn current_changes(
    old: Source,
    encoding: &'static Encoding,
    text: &Text,
    new: Vec<u8>,
    cancel: impl Fn() -> bool,
    mut publish: impl FnMut(Vec<crate::gutter::Edit>),
) -> Result<()> {
    let book = text.book.as_deref();
    let previous = Side::new(old, false, encoding)?;
    let mut a = Window::default();
    let mut b = Window {
        data: new,
        ..Default::default()
    };
    let mut eof = 0;
    while !cancel() {
        a.fill(&previous, &cancel)?;
        if let Some(side) = book.and_then(|book| book.sides[1].as_ref()) {
            b.fill(side, &cancel)?;
        }
        if cancel() || (a.data.is_empty() && b.data.is_empty()) {
            break;
        }
        let mut batch = Vec::new();
        let ([left, right], _) = aligned_cut(
            &a.data,
            &b.data,
            text.comparison,
            |[_, offset], [before, after]| {
                batch.push(crate::gutter::Edit {
                    start: b.line.max(eof) + offset,
                    before,
                    after,
                });
            },
        );
        a.take(left);
        let (block, rows) = b.take(right);
        // An unterminated last line consumes one row but no newline.
        // Old-only pages beyond it still attach to the same EOF boundary.
        if b.data.is_empty()
            && book
                .and_then(|book| book.sides[1].as_ref())
                .is_none_or(|side| side.count().is_ok_and(|(n, done)| done && b.next == n))
        {
            eof = eof.max(block.at.0 + rows);
        }
        publish(batch);
    }
    Ok(())
}

fn align(sides: &mut [Option<Side>; 2], comparison: Comparison) -> Result<()> {
    let [Some(a), Some(b)] = sides else {
        return Ok(());
    };
    let swap = |side: &mut Side| -> Result<Side> {
        let output = Side {
            file: side.file.try_clone()?,
            direct: None,
            index: Default::default(),
        };
        Ok(std::mem::replace(side, output))
    };
    let input = [swap(a)?, swap(b)?];
    let outputs = [Arc::downgrade(&a.index), Arc::downgrade(&b.index)];
    std::thread::spawn(move || {
        let cancel = || outputs[0].strong_count() == 0;
        let result = (|| -> Result<()> {
            let mut windows = [Window::default(), Window::default()];
            let mut at_boundary = false;
            while !cancel() {
                for (window, side) in windows.iter_mut().zip(&input) {
                    window.fill(side, &cancel)?;
                }
                if windows.iter().all(|w| w.data.is_empty()) || cancel() {
                    break;
                }
                let mut last_end = None;
                let mut continued = false;
                let mut starts = false;
                let (cut, masks) = aligned_cut(
                    &windows[0].data,
                    &windows[1].data,
                    comparison,
                    |[_, at], [_, added]| {
                        if last_end.is_none() && at_boundary && at == 0 {
                            continued = true;
                        } else {
                            starts = true;
                        }
                        last_end = Some(at + added);
                    },
                );
                at_boundary = last_end == Some(cut[1]);
                for i in 0..2 {
                    let (block, rows) = windows[i].take(cut[i]);
                    if let Some(idx) = outputs[i].upgrade() {
                        let mut idx = idx.lock().unwrap();
                        if i == 1 && last_end.is_some() {
                            let page = idx.blocks.len();
                            idx.changes.push(Marks {
                                page,
                                masks,
                                continued,
                                starts,
                            });
                        }
                        idx.blocks.push(block);
                        idx.tail_rows = rows;
                    }
                }
            }
            Ok(())
        })();
        for output in outputs {
            if let Some(index) = output.upgrade() {
                let mut idx = index.lock().unwrap();
                idx.done = true;
                idx.error = result.as_ref().err().map(|e| e.to_string());
            }
        }
    });
    Ok(())
}

pub struct Book {
    sides: [Option<Side>; 2],
    mode: Mode,
    comparison: Comparison,
    pub hex: bool,
    pub encoding: &'static str,
    file_info: FileInfo,
}
impl Book {
    pub fn new(
        sources: [Option<Source>; 2],
        mode: Mode,
        comparison: Comparison,
        hex: bool,
        encoding: usize,
        file_info: FileInfo,
    ) -> Result<Arc<Self>> {
        let mut name = "";
        let mut sides = [None, None];
        for (i, src) in sources.into_iter().enumerate() {
            if let Some(src) = src {
                let enc = src.encoding(encoding);
                name = src.original_encoding.unwrap_or(enc.name());
                sides[i] = Some(Side::new(src, hex, enc)?);
            }
        }
        if !hex && mode == Mode::Compare && comparison != Comparison::Same {
            align(&mut sides, comparison)?;
        }
        Ok(Arc::new(Self {
            sides,
            mode,
            comparison,
            hex,
            encoding: name,
            file_info,
        }))
    }
    // Keep already published pages readable after an interrupted stream.
    // The full-file copy and diff workers still require a complete input.
    pub fn count(&self) -> Result<(usize, bool)> {
        self.extent(true)
    }

    pub fn status(&self) -> Result<(usize, bool)> {
        self.extent(false)
    }

    fn extent(&self, partial: bool) -> Result<(usize, bool)> {
        let mut ready = usize::MAX;
        let mut total = 0;
        for side in self.sides.iter().flatten() {
            let (n, done) = side.count().or_else(|e| {
                let n = side.index.lock().unwrap().blocks.len();
                if partial && n != 0 {
                    Ok((n, true))
                } else {
                    Err(e)
                }
            })?;
            if !done {
                ready = ready.min(n);
            }
            total = total.max(n);
        }
        Ok((total.min(ready), ready == usize::MAX))
    }
    fn input(&self, side: usize) -> Option<&Side> {
        if self.comparison == Comparison::Same && self.mode == Mode::Compare {
            self.sides[1].as_ref()
        } else {
            self.sides[side].as_ref()
        }
    }

    pub fn at_end(&self, side: usize, page: usize) -> bool {
        let Some(side) = self.input(side) else {
            return true;
        };
        let idx = side.index.lock().unwrap();
        idx.done && idx.blocks.get(page).map(Block::end) == idx.blocks.last().map(Block::end)
    }
    // Find needs only a count for blocks outside the viewport. Read
    // complete lines of one decoded version into a reusable buffer. Keep
    // split lines, hex dumps and comparisons on the display path.
    pub fn whole_lines<'a>(
        &self,
        page: usize,
        buf: &'a mut Vec<u8>,
    ) -> Result<Option<std::borrow::Cow<'a, str>>> {
        if self.hex || (self.mode == Mode::Compare && self.comparison != Comparison::Same) {
            return Ok(None);
        }
        let Some(side) = self.input(usize::from(self.mode != Mode::Previous)) else {
            return Ok(None);
        };
        let Some(block) = side.block(page).filter(|b| b.at.1 == 0) else {
            return Ok(None);
        };
        block.read(&side.file, buf)?;
        Ok(buf.ends_with(b"\n").then(|| String::from_utf8_lossy(buf)))
    }

    // Find can start a match on the last row of one block and finish on
    // the next. Read only the continuation of that line, with bounded overlap.
    pub fn line_tail(
        &self,
        side: usize,
        page: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<String> {
        const OVERLAP: u64 = 64 * 1024;
        let Some(side) = self.input(side) else {
            return Ok(String::new());
        };
        let Some(block) = side.block(page) else {
            return Ok(String::new());
        };
        let len = loop {
            let idx = side.index.lock().unwrap();
            if idx.blocks.is_empty()
                && let Some(error) = &idx.error
            {
                anyhow::bail!("{error}")
            }
            let available = idx.blocks.last().unwrap().end() - block.end();
            if idx.done || available >= OVERLAP {
                break available.min(OVERLAP) as usize;
            }
            drop(idx);
            ensure!(!cancel(), "Cancelled");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        let mut bytes = vec![0; len];
        side.file.read_exact_at(&mut bytes, block.end())?;
        let first = bytes
            .split_inclusive(|&b| b == b'\n')
            .next()
            .unwrap_or_default();
        let first = match std::str::from_utf8(first) {
            Err(e) if e.error_len().is_none() => &first[..e.valid_up_to()],
            _ => first,
        };
        Ok(
            crate::document::split_ending(&String::from_utf8_lossy(first))
                .0
                .to_owned(),
        )
    }
    // Estimate the final block's share of the track without running a diff
    // or loading its contents. Exact for ordinary single-side text and hex.
    pub fn tail_rows(&self, count: usize) -> usize {
        self.sides
            .iter()
            .flatten()
            .map(|side| {
                if let Some(size) = side.direct {
                    return size
                        .div_ceil(16)
                        .saturating_sub((count - 1) as u64 * ROWS as u64)
                        as usize;
                }
                let idx = side.index.lock().unwrap();
                if idx.blocks.len() != count {
                    return 0;
                }
                if self.hex {
                    idx.blocks.last().map_or(0, |b| b.len.div_ceil(16))
                } else {
                    idx.tail_rows
                }
            })
            .max()
            .unwrap_or_default()
            .clamp(1, ROWS)
    }
    // A bounded sample of indexed data, read off the UI thread. Avoid building
    // Texts, diffing again or walking every block when the file is huge.
    pub fn sample(&self, page: usize, within: f64) -> Option<String> {
        let read = |s: &Side| {
            let Block { offset, len, .. } = s.block(page)?;
            if len == 0 {
                return None;
            }
            if self.hex {
                let start = ((within * ROWS as f64) as usize * 16).min((len - 1) / 16 * 16);
                let mut bytes = [0; 16];
                let row = &mut bytes[..(len - start).min(16)];
                s.file.read_exact_at(row, offset + start as u64).ok()?;
                return Some(hex_dump(row, offset + start as u64));
            }
            let start = (within * len as f64) as usize;
            let mut buf = [0; 256];
            let buf = &mut buf[..(len - start).min(256)];
            s.file.read_exact_at(buf, offset + start as u64).ok()?;
            let mut lines = buf.split(|&b| b == b'\n');
            let partial = lines.next()?;
            Some(String::from_utf8_lossy(lines.next().unwrap_or(partial)).into_owned())
        };
        self.sides.iter().rev().flatten().find_map(read)
    }

    // The target index is published after the corresponding base block.
    // Wait on the loader, never the UI, when alignment is still in flight.
    pub fn change_page(
        &self,
        start: usize,
        back: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<usize> {
        let Some(target) = self.sides[1]
            .as_ref()
            .filter(|_| self.comparison != Comparison::Same)
        else {
            return Ok(start);
        };
        if self.hex {
            return self.hex_change(start, back, cancel);
        }
        loop {
            ensure!(!cancel(), "Cancelled");
            let idx = target.index.lock().unwrap();
            if idx.blocks.is_empty()
                && let Some(error) = &idx.error
            {
                anyhow::bail!("{error}");
            }
            let pages = &idx.changes;
            let next = if back {
                let i = pages.partition_point(|m| m.page < start);
                pages[..i].iter().rfind(|m| m.starts)
            } else {
                let i = pages.partition_point(|m| m.page <= start);
                pages[i..].iter().find(|m| m.starts)
            };
            if let Some(m) = next {
                return Ok(m.page);
            }
            if idx.done {
                let wrap = if back {
                    pages.iter().rfind(|m| m.starts)
                } else {
                    pages.first()
                };
                return Ok(wrap.map_or(start, |m| m.page));
            }
            drop(idx);
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }

    // Hex has no alignment index. Reuse two raw buffers across the scan.
    fn hex_change(&self, start: usize, back: bool, cancel: impl Fn() -> bool) -> Result<usize> {
        let mut page = start;
        let mut buffers = [[0; HEX_BYTES]; 2];
        loop {
            ensure!(!cancel(), "Cancelled");
            let (count, done) = self.count()?;
            page = if back && page > 0 {
                page - 1
            } else if !back && page + 1 < count {
                page + 1
            } else if !done {
                std::thread::sleep(std::time::Duration::from_millis(3));
                continue;
            } else if back {
                count.saturating_sub(1)
            } else {
                0
            };
            if page == start {
                return Ok(start);
            }
            let mut len = [0; 2];
            for (i, input) in self.sides.iter().enumerate() {
                if let Some(side) = input
                    && let Some(Block { offset, len: n, .. }) = side.block(page)
                {
                    side.file.read_exact_at(&mut buffers[i][..n], offset)?;
                    len[i] = n;
                }
            }
            if buffers[0][..len[0]] != buffers[1][..len[1]] {
                return Ok(page);
            }
        }
    }

    pub fn continued(&self, page: usize) -> bool {
        let Some(target) = &self.sides[1] else {
            return false;
        };
        let idx = target.index.lock().unwrap();
        idx.changes
            .binary_search_by_key(&page, |m| m.page)
            .is_ok_and(|i| idx.changes[i].continued)
    }

    pub fn change_at(&self, side: usize, first: usize, end: usize) -> bool {
        let Some(target) = &self.sides[1] else {
            return false;
        };
        let idx = target.index.lock().unwrap();
        let start = idx.changes.partition_point(|m| m.page < first / 64);
        for m in &idx.changes[start..] {
            let page = m.page;
            let mask = m.masks[side];
            if page * 64 >= end {
                break;
            }
            let lo = first.saturating_sub(page * 64);
            let hi = (end - page * 64).min(64);
            if mask & (u64::MAX << lo) & (u64::MAX >> (64 - hi)) != 0 {
                return true;
            }
        }
        false
    }

    // Emit decoded source bytes, not the visual segments inserted for layout.
    // Avoid re-running the diff when all of a single side was selected.
    pub fn write_side(
        &self,
        side: usize,
        out: &mut impl Write,
        cancel: &impl Fn() -> bool,
    ) -> Result<()> {
        let Some(input) = self.input(side) else {
            return Ok(());
        };
        let mut buf = vec![];
        let mut i = 0;
        loop {
            ensure!(!cancel(), "Cancelled");
            let (n, done) = input.count()?;
            if i >= n {
                if done {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            if self.hex {
                out.write_all(input.read(i, true, &mut vec![])?.0.as_bytes())?;
            } else {
                let block = input.index.lock().unwrap().blocks[i];
                block.read(&input.file, &mut buf)?;
                out.write_all(String::from_utf8_lossy(&buf).as_bytes())?;
            }
            i += 1;
        }
        Ok(())
    }

    pub fn bytes(&self, side: usize) -> Option<u64> {
        let input = self.input(side)?;
        let index = input.index.lock().unwrap();
        let size = if let Some(size) = input.direct {
            size
        } else {
            if !index.done || index.error.is_some() {
                return None;
            }
            index.blocks.last()?.end() - index.blocks[0].offset
        };
        Some(size)
    }

    pub fn output_size(&self, side: usize) -> Option<u64> {
        let size = self.bytes(side)?;
        if !self.hex {
            return Some(size);
        }
        // Hex offsets have at least eight digits, followed by hex and ASCII.
        let rows = size.div_ceil(16);
        let mut len = rows * 61 + size;
        for digits in 8..16 {
            len += rows.saturating_sub(1u64 << (digits * 4 - 4));
        }
        Some(len)
    }
    pub fn page_for(
        &self,
        side: usize,
        at: (usize, usize),
        cancel: impl Fn() -> bool,
    ) -> Result<usize> {
        let Some(side) = self.input(side) else {
            return Ok(0);
        };
        if self.hex {
            return Ok(at.0 / ROWS);
        }
        loop {
            let idx = side.index.lock().unwrap();
            if idx.blocks.is_empty()
                && let Some(error) = &idx.error
            {
                anyhow::bail!("{error}");
            }
            let end = idx.blocks.partition_point(|b| b.at <= at);
            // Aligned insertions and deletions can have zero length on this side.
            let page = idx.blocks[..end].iter().rposition(|b| b.len != 0);
            if idx.done || end < idx.blocks.len() || page.is_some_and(|p| idx.blocks[p].at == at) {
                return Ok(page.unwrap_or(0));
            }
            drop(idx);
            ensure!(!cancel(), "Cancelled");
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }
    // A saved position can point past EOF after a file shrinks. Wait only
    // until the requested block exists or the index reaches the new end.
    pub fn available_page(&self, page: usize, cancelled: impl Fn() -> bool) -> Result<usize> {
        loop {
            let (n, done) = self.count()?;
            if done || n > page {
                return Ok(page.min(n.saturating_sub(1)));
            }
            ensure!(!cancelled(), "Cancelled");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub fn page(self: &Arc<Self>, page: usize, cancelled: impl Fn() -> bool) -> Result<Text> {
        let available = self.available_page(page, cancelled)?;
        ensure!(available == page || page == usize::MAX, "End of file");
        let page = available;
        let mut data = [String::new(), String::new()];
        let mut positions = [vec![], vec![]];
        let mut endings = [vec![], vec![]];
        for (i, side) in self.sides.iter().enumerate() {
            if let Some(side) = side {
                (data[i], positions[i]) = side.read(page, self.hex, &mut endings[i])?;
            }
        }
        if self.comparison == Comparison::Same && self.mode == Mode::Compare {
            positions[0] = positions[1].clone();
            endings[0] = endings[1].clone();
        }
        let mut t = Text::from_sides(&data, self.mode, self.comparison, self.file_info);
        for (lines, endings) in t.lines.iter_mut().zip(endings) {
            for (line, ending) in lines.iter_mut().zip(endings) {
                line.ending = ending;
            }
        }
        t.update_endings();
        t.positions = positions;
        t.page = page;
        t.book = Some(self.clone());
        t.encoding = self.encoding;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn live(data: &[u8]) -> Result<(tempfile::TempDir, Source)> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("input"), data)?;
        let src = Source::disk(dir.path(), "input")?;
        Ok((dir, src))
    }

    #[test]
    fn automatic_view_and_source_language_are_independent() {
        let input = |data: &[u8]| Source::bytes(data.to_vec());
        let svg = FileInfo::detect("drawing", &[None, Some(input(b"<svg></svg>"))], 0);
        assert_eq!(svg.format, Format::Image);
        assert_eq!(svg.language, Language::XML);
        assert_eq!(
            Options {
                format: Format::Text,
                ..Default::default()
            }
            .resolve(svg),
            Format::Text
        );
        let pdf = input(b"%PDF-1.6\n%pdf");
        assert_eq!(pdf.guess(), Format::Pdf);
        assert_eq!(
            FileInfo::detect("pair", &[Some(pdf), Some(input(b"plain"))], 0).format,
            Format::Hex
        );
        // A position in a file only opens the source if there is one.
        let at = |data: &[u8]| {
            let options = Options {
                format: Format::Lines,
                ..Default::default()
            };
            options.resolve(FileInfo::detect("input", &[None, Some(input(data))], 0))
        };
        assert_eq!(at(b"<svg></svg>"), Format::Text);
        assert_eq!(at(b"\x1b[1m\x1b[0m\n"), Format::Text);
        assert_eq!(at(b"\x7fELF\0\n\xb5\x91\n"), Format::Hex);
        assert_eq!(at(b"\x89PNG\r\n\x1a\n\0"), Format::Image);
        let json = FileInfo::detect("data.json", &[None, Some(input(b"{}"))], 0);
        assert_eq!(json.format, Format::Text);
        assert_eq!(json.language, Language::JSON);
    }

    #[test]
    fn hex_has_random_access_past_four_gibibytes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let f = File::create(dir.path().join("sparse"))?;
        let offset = 1u64 << 32;
        f.write_all_at(b"\x00Hi!", offset)?;
        let src = Source::disk(dir.path(), "sparse")?;
        assert_eq!(src.guess(), Format::Hex);
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            Default::default(),
            true,
            0,
            Default::default(),
        )?;
        let t = b.page(offset as usize / HEX_BYTES, || false)?;
        assert!(t.lines[1][0].raw.starts_with("100000000  00 48 69 21"));
        assert!(t.lines[1][0].raw.ends_with(".Hi!"));
        assert_eq!(b.tail_rows(t.page + 1), 1);
        assert!(
            b.sample(t.page, 0.)
                .unwrap()
                .starts_with("100000000  00 48 69 21")
        );
        Ok(())
    }

    #[test]
    fn last_block_weight_includes_unterminated_line() -> Result<()> {
        for (tail, expected) in [("", ROWS), ("a", 1), ("a\nb\n", 2), ("a\nb", 2)] {
            let (_dir, src) = live(("text\n".repeat(ROWS) + tail).as_bytes())?;
            let book = Book::new(
                [None, Some(src)],
                Mode::Current,
                Default::default(),
                false,
                0,
                Default::default(),
            )?;
            let last = book.page(usize::MAX, || false)?;
            assert_eq!(book.tail_rows(last.page + 1), expected);
        }
        Ok(())
    }

    #[test]
    fn wide_unicode_lines_remain_readable_across_blocks() -> Result<()> {
        let long = "東京ü".repeat(100_000);
        let bytes = format!("\u{feff}title\n{long}\nend\n");
        let (_dir, src) = live(bytes.as_bytes())?;
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            Default::default(),
            false,
            0,
            Default::default(),
        )?;
        let target = b.page_for(1, (2, 0), || false)?;
        assert_eq!(target, 1);
        assert_eq!(b.page_for(1, (1, 0), || false)?, 0);
        let mut full = String::new();
        for n in 0..=target {
            let t = b.page(n, || false)?;
            for (i, l) in t.lines[1].iter().enumerate() {
                if t.number(1, i) == 0 {
                    assert_eq!(l.raw, "title");
                } else if t.number(1, i) == 1 {
                    full.push_str(&l.raw)
                } else {
                    assert_eq!(l.raw, "end");
                }
            }
        }
        assert_eq!(full, long);
        let first = b.page(0, || false)?;
        let units: usize = first.lines[1]
            .iter()
            .skip(1)
            .map(|l| l.raw.encode_utf16().count())
            .sum();
        assert_eq!(b.page_for(1, (1, units - 1), || false)?, 0);
        assert_eq!(b.page_for(1, (1, units + 8), || false)?, 1);
        assert_eq!(b.page(1, || false)?.position(1, 0), (1, units));
        Ok(())
    }

    #[test]
    fn decoder_handles_split_utf16_and_manual_override() -> Result<()> {
        let text = "one\n".repeat(ROWS) + "café 臺灣";
        let bytes: Vec<_> = std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let (_dir, mut src) = live(&bytes)?;
        assert_eq!(src.guess(), Format::Text);
        assert_eq!(src.encoding(0), UTF_16LE);
        assert_eq!(src.encoding(1), UTF_8);
        let Input::File(_, offset) = &mut src.input else {
            unreachable!()
        };
        src.prefix.truncate(5);
        *offset = 5;
        let b = Book::new(
            [Some(src), None],
            Mode::Previous,
            Default::default(),
            false,
            2,
            Default::default(),
        )?;
        let t = b.page(1, || false)?;
        assert_eq!(t.number(0, 0), ROWS);
        assert_eq!(t.lines[0][0].raw, "café 臺灣");
        assert_eq!(b.tail_rows(2), 1);
        Ok(())
    }
}

#[test]
fn inserted_lines_do_not_repeat_at_page_boundaries() -> Result<()> {
    let original: String = (0..6500).map(|i| format!("unique line {i}\n")).collect();
    let changed = original.replacen("unique line 1021\n", &"extra\n".repeat(10), 1);
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("old"), &original)?;
    fs::write(dir.path().join("new"), &changed)?;
    let source = |p| Source::disk(dir.path(), p).map(Some);
    let b = Book::new(
        [source("old")?, source("new")?],
        Mode::Compare,
        Default::default(),
        false,
        0,
        Default::default(),
    )?;
    let mut output = [String::new(), String::new()];
    let mut count = 0;
    for page in 0..7 {
        let t = b.page(page, || false)?;
        count += t.unified.iter().filter(|r| r.changed).count();
        if page > 1 {
            assert!(t.split.iter().all(|r| !r.changed));
        }
        for (i, s) in output.iter_mut().enumerate() {
            for l in &t.lines[i] {
                s.push_str(&l.raw);
                s.push('\n');
            }
        }
    }
    assert_eq!(output, [original, changed]);
    assert_eq!(count, 11);
    assert!(!b.change_at(0, 0, 63));
    assert!(b.change_at(0, 63, 64));
    assert!(b.change_at(1, 63, 64));
    assert!(b.change_at(1, 64, 65));
    assert!(!b.change_at(1, 65, 448));
    assert!(b.continued(1));
    assert_eq!(b.change_page(0, false, || false)?, 0);
    assert_eq!(b.change_page(6, true, || false)?, 0);
    assert_eq!(b.page_for(0, (2040, 0), || false)?, 2);
    Ok(())
}
