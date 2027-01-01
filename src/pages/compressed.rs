//! Single-stream compression is part of reading a source. The decoder
//! supplies the same prefix and paged input as an ordinary file.
use super::{Input, SMALL_FILE, Source};
use anyhow::{Context, Result, ensure};
use std::io::{self, Read};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Gzip,
    Zstd,
    Xz,
    Bzip2,
    /// Nintendo's own, from the N64 to the Switch.
    Yaz0,
}

impl std::fmt::Display for Compression {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Cannot decompress {} file", self.label())
    }
}

impl Compression {
    pub fn detect(prefix: &[u8]) -> Option<Self> {
        match prefix {
            [0x1f, 0x8b, 8, ..] => Some(Self::Gzip),
            [0x28, 0xb5, 0x2f, 0xfd, ..] | [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => Some(Self::Zstd),
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Some(Self::Xz),
            // Followed by the first block, or by the end of an empty stream.
            [b'B', b'Z', b'h', b'1'..=b'9', next @ ..]
                if next.starts_with(b"1AY&SY") || next.starts_with(b"\x17rE8P\x90") =>
            {
                Some(Self::Bzip2)
            }
            // Followed by the size, so this is no text.
            [b'Y', b'a', b'z', b'0', ..0x10, _, _, _, ..] => Some(Self::Yaz0),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "Zstandard",
            Self::Xz => "xz",
            Self::Bzip2 => "bzip2",
            Self::Yaz0 => "Yaz0",
        }
    }

    pub fn inner(self, name: &str) -> &str {
        let suffixes: &[&str] = match self {
            Self::Gzip => &["gz", "gzip"],
            Self::Zstd => &["zst", "zstd"],
            Self::Xz => &["xz"],
            Self::Bzip2 => &["bz2"],
            // Games call them like what is inside.
            Self::Yaz0 => &["yaz0"],
        };
        match name.rsplit_once('.') {
            Some((stem, ext)) if suffixes.iter().any(|e| ext.eq_ignore_ascii_case(e)) => stem,
            _ => name,
        }
    }
}

// Every decoder has its own words for what can go wrong.
pub(super) struct Decoder<R> {
    inner: R,
    // Whoever reads on after an error gets it again.
    failed: Option<(io::ErrorKind, String)>,
}

// How far back a stream may refer, and so what decoding it holds in memory.
const WINDOW: u32 = 27;

impl<R: Read> Decoder<R> {
    pub fn new(inner: R) -> Self {
        let failed = None;
        Self { inner, failed }
    }
}

impl<R: Read> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some((kind, text)) = &self.failed {
            return Err(io::Error::new(*kind, text.as_str()));
        }
        let read = self.inner.read(buf).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => io::Error::new(e.kind(), "the end is missing"),
            io::ErrorKind::OutOfMemory => io::Error::new(e.kind(), "it needs too much memory"),
            _ => e,
        });
        if let Err(e) = &read
            && e.kind() != io::ErrorKind::Interrupted
        {
            self.failed = Some((e.kind(), e.to_string()));
        }
        read
    }
}

// Each bit of a byte tells whether one more byte follows or a piece of the last
// 4 KiB comes again.
struct Yaz0<R> {
    input: io::BufReader<R>,
    left: u32,
    last: [u8; 4096],
    at: usize,
    kinds: u8,
    more: u8,
    repeat: usize,
    back: usize,
}

impl<R: Read> Yaz0<R> {
    fn new(input: R) -> io::Result<Self> {
        let mut input = io::BufReader::new(input);
        let mut header = [0; 16];
        input.read_exact(&mut header)?;
        let size = header[4..8].try_into().unwrap();
        Ok(Self {
            input,
            left: u32::from_be_bytes(size),
            last: [0; 4096],
            at: 0,
            kinds: 0,
            more: 0,
            repeat: 0,
            back: 0,
        })
    }

    fn byte(&mut self) -> io::Result<u8> {
        let mut byte = [0];
        self.input.read_exact(&mut byte)?;
        Ok(byte[0])
    }

    fn next(&mut self) -> io::Result<u8> {
        if self.repeat == 0 {
            if self.more == 0 {
                (self.kinds, self.more) = (self.byte()?, 8);
            }
            self.more -= 1;
            if self.kinds >> self.more & 1 == 1 {
                return self.byte();
            }
            let (a, b) = (usize::from(self.byte()?), usize::from(self.byte()?));
            self.back = (a & 15) << 8 | b;
            self.repeat = match a >> 4 {
                0 => usize::from(self.byte()?) + 18,
                n => n + 2,
            };
        }
        self.repeat -= 1;
        Ok(self.last[self.at.wrapping_sub(self.back + 1) % 4096])
    }
}

impl<R: Read> Read for Yaz0<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(self.left as usize);
        for (i, out) in buf[..len].iter_mut().enumerate() {
            *out = match self.next() {
                Ok(byte) => byte,
                // Whoever reads on gets the error.
                Err(_) if i > 0 => return Ok(i),
                Err(error) => return Err(error),
            };
            self.last[self.at] = *out;
            self.at = (self.at + 1) % 4096;
            self.left -= 1;
        }
        Ok(len)
    }
}

/// An error leaves what was read before it.
fn sample(reader: &mut impl Read, prefix: &mut Vec<u8>, cancel: &dyn Fn() -> bool) -> Result<()> {
    while prefix.len() as u64 <= SMALL_FILE {
        ensure!(!cancel(), "Cancelled");
        if reader.by_ref().take(65536).read_to_end(prefix)? < 65536 {
            break;
        }
    }
    Ok(())
}

impl Source {
    pub fn decompress(self, cancel: impl Fn() -> bool) -> Result<Self> {
        let Some(method) = Compression::detect(&self.prefix) else {
            return Ok(self);
        };
        let (size, secret) = (self.size, self.secret);
        let input = io::Cursor::new(self.prefix).chain(self.input);
        let mut output = match method {
            Compression::Gzip => Self::decoded(flate2::read::MultiGzDecoder::new(input), cancel),
            Compression::Zstd => {
                let mut decoder = zstd::Decoder::new(input).context(method)?;
                decoder.window_log_max(WINDOW).context(method)?;
                Self::decoded(decoder, cancel)
            }
            Compression::Xz => {
                // A little more than the window itself, in KiB.
                let limit = (1 << (WINDOW - 10)) + 1024;
                let decoder = lzma_rust2::XzReader::new_mem_limit(input, true, limit);
                Self::decoded(decoder, cancel)
            }
            Compression::Bzip2 => Self::decoded(bzip2::read::MultiBzDecoder::new(input), cancel),
            Compression::Yaz0 => Self::decoded(Yaz0::new(input).context(method)?, cancel),
        }
        .context(method)?;
        output.packed = Some((method, size));
        output.secret = secret;
        Ok(output)
    }

    // Only buffer enough to decide whether to use the ordinary text viewer.
    // Once over the threshold, the pager continues directly from the stream.
    // It also shows what there is of an incomplete one, however short.
    fn decoded(reader: impl Read + Send + 'static, cancel: impl Fn() -> bool) -> Result<Self> {
        let mut reader = Decoder::new(reader);
        let mut prefix = vec![];
        match sample(&mut reader, &mut prefix, &cancel) {
            Ok(()) if prefix.len() as u64 <= SMALL_FILE => return Ok(Self::bytes(prefix)),
            Err(error) if prefix.is_empty() || !error.is::<io::Error>() => return Err(error),
            _ => (),
        }
        let size = (prefix.len() as u64).max(SMALL_FILE + 1);
        Ok(Self::new(Input::Expanded(Box::new(reader)), prefix, size))
    }

    pub fn buffer_up_to(&mut self, max: u64) -> Result<()> {
        let left = (max + 1).saturating_sub(self.prefix.len() as u64);
        let read = self.input.by_ref().take(left).read_to_end(&mut self.prefix);
        match self.packed {
            Some((method, _)) => read.context(method)?,
            None => read?,
        };
        self.size = self.size.max(self.prefix.len() as u64);
        Ok(())
    }

    pub fn buffer(&mut self) -> Result<()> {
        if matches!(self.input, Input::Expanded(_)) {
            const MAX: u64 = 64 << 20;
            self.buffer_up_to(MAX)?;
            ensure!(
                self.size <= MAX,
                "Expanded preview exceeds 64 MiB. Choose source or Hex."
            );
            self.input = Input::Empty;
        } else {
            self.input.read_to_end(&mut self.prefix)?;
        }
        self.size = self.prefix.len() as u64;
        Ok(())
    }
}

#[test]
fn concatenated_streams_are_read_only() -> Result<()> {
    use std::io::Write;
    let gzip = |s: &[u8]| -> Result<Vec<u8>> {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(s)?;
        Ok(writer.finish()?)
    };
    // Written by the programs of that name.
    let xz = [
        &b"\
        \xfd7zXZ\x00\x00\x04\xe6\xd6\xb4F\x02\x00!\x01\x0c\x00\x00\x00\x8f\x98A\x9c\
        \x01\x00\x02abc\x00\x00'v'\x1aJ\x09\xd8,\x00\x01\x1b\x03\x0b/\xb9\x10\x1f\xb6\
        \xf3}\x01\x00\x00\x00\x00\x04YZ\
        "[..],
        b"\
        \xfd7zXZ\x00\x00\x04\xe6\xd6\xb4F\x02\x00!\x01\x0c\x00\x00\x00\x8f\x98A\x9c\
        \x01\x00\x02def\x00\x00:d\xf0\x0b\xc4!D\x1b\x00\x01\x1b\x03\x0b/\xb9\x10\x1f\
        \xb6\xf3}\x01\x00\x00\x00\x00\x04YZ\
        ",
    ];
    let bzip2 = [
        &b"\
        BZh91AY&SYd\x8c\xbbs\x00\x00\x00\x01\x008\x00\x20\x00!\x98\x19\x84aw$S\x85\x09\
        \x06H\xcb\xb70\
        "[..],
        b"\
        BZh91AY&SYB<\xb0\xf9\x00\x00\x00\x01\x00\x07\x00\x20\x00!\x98\x19\x84aw$S\x85\
        \x09\x04#\xcb\x0f\x90\
        ",
    ];
    for bytes in [
        xz.concat(),
        bzip2.concat(),
        [gzip(b"abc")?, gzip(b"def")?].concat(),
        [
            zstd::encode_all(&b"abc"[..], 1)?,
            zstd::encode_all(&b"def"[..], 1)?,
        ]
        .concat(),
    ] {
        let mut source = Source::bytes(bytes).decompress(|| false)?;
        assert_eq!(
            source.small_text(encoding_rs::UTF_8)?.as_deref(),
            Some("abcdef")
        );
        assert!(!source.writable("abcdef"));
    }
    Ok(())
}

#[test]
fn yaz0_repeats_what_came_before() -> Result<()> {
    let header = |size: u8| [&b"Yaz0\0\0\0"[..], &[size], &[0; 8]].concat();
    // Two bytes, five from two back, and then twenty of the last one.
    let data = [&header(28)[..], b"\xd0ab\x30\x01x\x00\x00\x02"].concat();
    let mut source = Source::bytes(data.clone()).decompress(|| false)?;
    let text = ["abababa", "x", &"x".repeat(20)].concat();
    assert_eq!(source.all()?, text.as_bytes());
    let cut = Source::bytes(data[..data.len() - 1].to_vec()).decompress(|| false)?;
    assert_eq!(cut.prefix, b"abababax");
    assert!(Compression::detect(b"Yaz0 is a format").is_none());
    Ok(())
}

#[test]
fn a_short_incomplete_stream_keeps_what_was_read() -> Result<()> {
    use super::{Book, ROWS};
    use crate::document::Mode;
    use std::io::Write;
    let text: String = (0..3 * ROWS).map(|i| format!("line {i}\n")).collect();
    let mut writer = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
    writer.write_all(text.as_bytes())?;
    let gzip = writer.finish()?;
    let cut = Source::bytes(gzip[..gzip.len() * 9 / 10].to_vec()).decompress(|| false)?;
    // The complete version goes on where the other one breaks off.
    let whole = Source::bytes(gzip).decompress(|| false)?;
    let info = Default::default();
    let sources = [Some(whole), Some(cut)];
    let book = Book::new(sources, Mode::Compare, Default::default(), false, 0, info)?;
    let mut read = [String::new(), String::new()];
    let last = book.available_page(usize::MAX, || false)?;
    for page in 0..=last {
        let page = book.page(page, || false)?;
        for (read, lines) in read.iter_mut().zip(&page.lines) {
            read.extend(lines.iter().map(|line| line.raw.clone() + "\n"));
        }
    }
    let [old, new] = read;
    assert_eq!(old, text);
    assert!(new.len() > text.len() / 2 && new.len() < text.len());
    assert!(text.starts_with(new.trim_end()));
    assert_eq!(book.error().as_deref(), Some("the end is missing"));
    assert!(
        Source::bytes(b"\x1f\x8b\x08\0".to_vec())
            .decompress(|| false)
            .is_err()
    );
    Ok(())
}
