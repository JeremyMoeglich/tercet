// Stream large sources once. Only the visible block is expanded into lines,
// diff rows and galleys. Live binary files can be read directly by offset.
use crate::{
    document::{Mode, Text},
    git,
};
use anyhow::{Result, ensure};
use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    os::unix::fs::FileExt,
    path::Path,
    process::{Child, Stdio},
    sync::{Arc, Mutex, Weak},
};

pub const ROWS: usize = 1024;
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
    Text,
    Hex,
    Image,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub format: Format,
    pub encoding: usize,
}

pub enum Input {
    File(File),
    Git(Child),
    Bytes(Cursor<Vec<u8>>),
}
impl Input {
    pub fn open(root: &Path, rev: Option<&str>, path: &str) -> Result<Self> {
        if let Some(rev) = rev {
            let child = git::git(root)
                .args(["cat-file", "blob", &format!("{rev}:{path}")])
                .stdout(Stdio::piped())
                .stdin(Stdio::null())
                .spawn()?;
            return Ok(Self::Git(child));
        }
        let file = root.join(path);
        let meta = fs::symlink_metadata(&file)?;
        if meta.is_symlink() {
            return Ok(Self::Bytes(Cursor::new(
                fs::read_link(file)?.as_os_str().as_encoded_bytes().to_vec(),
            )));
        }
        ensure!(meta.is_file(), "Not a regular file");
        Ok(Self::File(File::open(file)?))
    }
}
impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Git(child) => {
                let n = child.stdout.as_mut().unwrap().read(buf)?;
                if n == 0 && !child.wait()?.success() {
                    return Err(io::Error::other("Git failed to read blob"));
                }
                Ok(n)
            }
            Self::File(f) => f.read(buf),
            Self::Bytes(b) => b.read(buf),
        }
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        if let Self::Git(child) = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub struct Source {
    pub input: Input,
    pub size: u64,
    pub prefix: Vec<u8>,
}
impl Source {
    pub fn open(root: &Path, rev: Option<&str>, path: &str) -> Result<Self> {
        let size = git::size(root, rev, path)?;
        let mut input = Input::open(root, rev, path)?;
        let mut prefix = vec![];
        input.by_ref().take(16384).read_to_end(&mut prefix)?;
        Ok(Self {
            input,
            size,
            prefix,
        })
    }
    pub fn all(&mut self) -> Result<Vec<u8>> {
        self.input.read_to_end(&mut self.prefix)?;
        Ok(std::mem::take(&mut self.prefix))
    }
    pub fn guess(&self) -> Format {
        let b = &self.prefix;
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
        let bytes = &self.prefix;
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

#[derive(Default)]
struct Index {
    blocks: Vec<(u64, usize, usize)>, // byte offset, byte length, original line
    done: bool,
    error: Option<String>,
}
struct Side {
    file: File,
    direct: Option<u64>,
    index: Arc<Mutex<Index>>,
}
fn scratch() -> Result<File> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("bough");
    fs::create_dir_all(&dir)?;
    Ok(tempfile::tempfile_in(dir)?)
}
impl Side {
    fn new(source: Source, hex: bool, encoding: &'static Encoding) -> Result<Self> {
        if hex && let Input::File(f) = &source.input {
            return Ok(Self {
                file: f.try_clone()?,
                direct: Some(source.size),
                index: Default::default(),
            });
        }
        let (file, mut writer) = match &source.input {
            Input::File(f) if encoding == UTF_8 => (f.try_clone()?, None),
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
    fn read(&self, page: usize, hex: bool) -> Result<(String, Vec<usize>)> {
        let (offset, len, line) = if let Some(size) = self.direct {
            let offset = (page * HEX_BYTES) as u64;
            (
                offset,
                size.saturating_sub(offset).min(HEX_BYTES as u64) as usize,
                0,
            )
        } else {
            let Some(block) = self.index.lock().unwrap().blocks.get(page).copied() else {
                return Ok(Default::default());
            };
            block
        };
        let mut buf = vec![0; len];
        self.file.read_exact_at(&mut buf, offset)?;
        if hex {
            return Ok((hex_dump(&buf, offset), vec![]));
        }
        let data = String::from_utf8_lossy(&buf);
        let mut lines = vec![];
        let mut out = String::with_capacity(data.len());
        for (i, raw) in data.lines().enumerate() {
            let mut s = raw;
            while s.len() > SEGMENT {
                let cut = s.floor_char_boundary(SEGMENT);
                out.push_str(&s[..cut]);
                out.push('\n');
                lines.push(line + i);
                s = &s[cut..];
            }
            out.push_str(s);
            out.push('\n');
            lines.push(line + i);
        }
        Ok((out, lines))
    }
}

// A live UTF-8 worktree file is already seekable. Index offsets on the
// original descriptor without writing a second copy, even for sparse files.
fn index_utf8(mut reader: impl Read, weak: &Weak<Mutex<Index>>, bom: bool) -> Result<()> {
    let mut buffer = vec![0; 65536];
    let mut start = if bom { 3 } else { 0_u64 };
    let (mut offset, mut first, mut line) = (0_u64, 0, 0);
    while weak.strong_count() > 0 {
        let n = reader.read(&mut buffer)?;
        let Some(index) = weak.upgrade() else { break };
        let publish = |start: &mut u64, first: &mut usize, end: u64, next: usize| {
            if end > *start {
                index
                    .lock()
                    .unwrap()
                    .blocks
                    .push((*start, (end - *start) as usize, *first));
                *first = next;
                *start = end;
            }
        };
        if n == 0 {
            publish(&mut start, &mut first, offset, line);
            break;
        }
        for &byte in &buffer[..n] {
            if offset.saturating_sub(start) >= 512 * 1024 && byte & 0xC0 != 0x80 && byte != b'\n' {
                publish(&mut start, &mut first, offset, line);
            }
            offset += 1;
            if byte == b'\n' {
                line += 1;
                if line - first == ROWS {
                    publish(&mut start, &mut first, offset, line);
                }
            }
        }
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
    let mut line = 0;
    let mut block = Vec::new();
    let mut rows = 0;
    let mut flush = |block: &mut Vec<u8>, line: usize| -> Result<()> {
        if !block.is_empty()
            && let Some(index) = weak.upgrade()
        {
            file.write_all(block)?;
            index
                .lock()
                .unwrap()
                .blocks
                .push((offset, block.len(), line));
            offset += block.len() as u64;
            block.clear();
        }
        Ok(())
    };
    let mut start = 0;
    while weak.strong_count() > 0 {
        let n = input.read(&mut raw)?;
        if hex {
            let mut bytes = &raw[..n];
            while !bytes.is_empty() {
                let len = (HEX_BYTES - block.len()).min(bytes.len());
                block.extend_from_slice(&bytes[..len]);
                bytes = &bytes[len..];
                if block.len() == HEX_BYTES {
                    flush(&mut block, 0)?;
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
                    line += 1;
                }
                if rows == ROWS || block.len() >= 512 * 1024 {
                    flush(&mut block, start)?;
                    start = line;
                    rows = 0;
                }
            }
        }
        if n == 0 {
            flush(&mut block, start)?;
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

pub struct Book {
    sides: [Option<Side>; 2],
    mode: Mode,
    same: bool,
    pub hex: bool,
    pub encoding: &'static str,
    ext: String,
}
impl Book {
    pub fn new(
        sources: [Option<Source>; 2],
        mode: Mode,
        same: bool,
        hex: bool,
        encoding: usize,
        ext: String,
    ) -> Result<Arc<Self>> {
        let mut name = "";
        let mut sides = [None, None];
        for (i, src) in sources.into_iter().enumerate() {
            if let Some(src) = src {
                let enc = src.encoding(encoding);
                name = enc.name();
                sides[i] = Some(Side::new(src, hex, enc)?);
            }
        }
        Ok(Arc::new(Self {
            sides,
            mode,
            same,
            hex,
            encoding: name,
            ext,
        }))
    }
    pub fn count(&self) -> Result<(usize, bool)> {
        let mut ready = usize::MAX;
        let mut total = 0;
        for side in self.sides.iter().flatten() {
            let (n, done) = side.count()?;
            if !done {
                ready = ready.min(n);
            }
            total = total.max(n);
        }
        Ok((total.min(ready), ready == usize::MAX))
    }
    pub fn page_for_line(
        &self,
        side: usize,
        line: usize,
        cancel: impl Fn() -> bool,
    ) -> Result<usize> {
        let Some(side) = &self.sides[side] else {
            return Ok(0);
        };
        if self.hex {
            return Ok(0);
        }
        loop {
            let idx = side.index.lock().unwrap();
            let page = idx.blocks.partition_point(|b| b.2 < line);
            if idx.blocks.get(page).is_some_and(|b| b.2 == line) {
                return Ok(page);
            }
            if idx.done || page < idx.blocks.len() {
                return Ok(page.saturating_sub(1));
            }
            drop(idx);
            ensure!(!cancel(), "Cancelled");
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
    }
    pub fn page(self: &Arc<Self>, page: usize, cancelled: impl Fn() -> bool) -> Result<Text> {
        loop {
            let (n, done) = self.count()?;
            if n > page || done {
                ensure!(page < n.max(1), "End of file");
                break;
            }
            ensure!(!cancelled(), "Cancelled");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let mut data = [String::new(), String::new()];
        let mut numbers = [vec![], vec![]];
        for (i, side) in self.sides.iter().enumerate() {
            if let Some(side) = side {
                (data[i], numbers[i]) = side.read(page, self.hex)?;
            }
        }
        if self.same {
            numbers[0] = numbers[1].clone();
        }
        let mut t = Text::from_sides(
            &data,
            self.mode,
            self.same,
            if self.hex { "" } else { &self.ext },
        );
        t.numbers = numbers;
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
        let src = Source::open(dir.path(), None, "input")?;
        Ok((dir, src))
    }

    #[test]
    fn hex_has_random_access_past_four_gibibytes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let f = File::create(dir.path().join("sparse"))?;
        let offset = 1u64 << 32;
        f.write_all_at(b"\x00Hi!", offset)?;
        let src = Source::open(dir.path(), None, "sparse")?;
        assert_eq!(src.guess(), Format::Hex);
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            false,
            true,
            0,
            String::new(),
        )?;
        let t = b.page(offset as usize / HEX_BYTES, || false)?;
        assert!(t.lines[1][0].raw.starts_with("100000000  00 48 69 21"));
        assert!(t.lines[1][0].raw.ends_with(".Hi!"));
        Ok(())
    }

    #[test]
    fn wide_unicode_lines_remain_readable_across_blocks() -> Result<()> {
        let long = "東京ü".repeat(100_000);
        let bytes = format!("\u{feff}{long}\nend\n");
        let (_dir, src) = live(bytes.as_bytes())?;
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            false,
            false,
            0,
            String::new(),
        )?;
        let target = b.page_for_line(1, 1, || false)?;
        assert_eq!(target, 1);
        assert_eq!(b.page_for_line(1, 0, || false)?, 0);
        let mut full = String::new();
        for n in 0..=target {
            let t = b.page(n, || false)?;
            for (i, l) in t.lines[1].iter().enumerate() {
                if t.number(1, i) == 0 {
                    full.push_str(&l.raw)
                } else {
                    assert_eq!(l.raw, "end");
                }
            }
        }
        assert_eq!(full, long);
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
        src.input = Input::Bytes(Cursor::new(src.prefix.split_off(5)));
        let b = Book::new(
            [Some(src), None],
            Mode::Previous,
            false,
            false,
            2,
            String::new(),
        )?;
        let t = b.page(1, || false)?;
        assert_eq!(t.number(0, 0), ROWS);
        assert_eq!(t.lines[0][0].raw, "café 臺灣");
        Ok(())
    }
}
