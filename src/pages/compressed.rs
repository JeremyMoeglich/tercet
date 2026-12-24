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
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Zstd => "Zstandard",
            Self::Xz => "xz",
            Self::Bzip2 => "bzip2",
        }
    }

    pub fn inner(self, name: &str) -> &str {
        let suffixes: &[&str] = match self {
            Self::Gzip => &["gz", "gzip"],
            Self::Zstd => &["zst", "zstd"],
            Self::Xz => &["xz"],
            Self::Bzip2 => &["bz2"],
        };
        match name.rsplit_once('.') {
            Some((stem, ext)) if suffixes.iter().any(|e| ext.eq_ignore_ascii_case(e)) => stem,
            _ => name,
        }
    }
}

// Count actual output, regardless of the advertised size or number of
// concatenated frames. Check for EOF rather than silently truncating.
pub struct Limited<R> {
    inner: R,
    left: u64,
}

pub const LIMIT: u64 = 1 << 30;
// How far back a stream may refer, and so what decoding it holds in memory.
const WINDOW: u32 = 27;

impl<R: Read> Limited<R> {
    pub fn new(inner: R) -> Self {
        Self { inner, left: LIMIT }
    }
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.by_ref().take(self.left + 1).read(buf);
        // Every decoder has its own words for these.
        let n = read.map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => io::Error::new(e.kind(), "the end is missing"),
            io::ErrorKind::OutOfMemory => io::Error::new(e.kind(), "it needs too much memory"),
            _ => e,
        })?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("Expanded data exceeds 1 GiB"))?;
        Ok(n)
    }
}

pub(super) fn sample(reader: &mut impl Read, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let mut prefix = Vec::new();
    while prefix.len() as u64 <= SMALL_FILE {
        ensure!(!cancel(), "Cancelled");
        if reader.by_ref().take(65536).read_to_end(&mut prefix)? < 65536 {
            break;
        }
    }
    Ok(prefix)
}

impl Source {
    pub fn decompress(self, cancel: impl Fn() -> bool) -> Result<Self> {
        let Some(method) = Compression::detect(&self.prefix) else {
            return Ok(self);
        };
        let size = self.size;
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
        }
        .context(method)?;
        output.packed = Some((method, size));
        Ok(output)
    }

    // Only buffer enough to decide whether to use the ordinary text viewer.
    // Once over the threshold, the pager continues directly from the stream.
    fn decoded(reader: impl Read + Send + 'static, cancel: impl Fn() -> bool) -> Result<Self> {
        let mut reader = Limited::new(reader);
        let prefix = sample(&mut reader, &cancel)?;
        if prefix.len() as u64 <= SMALL_FILE {
            return Ok(Self::bytes(prefix));
        }
        Ok(Self {
            known: vec![],
            input: Input::Expanded(Box::new(reader)),
            size: prefix.len() as u64,
            prefix,
            original_encoding: None,
            path: None,
            link: false,
            packed: None,
            inks: None,
        })
    }

    pub fn buffer_up_to(&mut self, max: u64) -> Result<()> {
        self.input
            .by_ref()
            .take((max + 1).saturating_sub(self.prefix.len() as u64))
            .read_to_end(&mut self.prefix)?;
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
fn concatenated_streams_are_read_only_and_limit_is_checked_at_eof() -> Result<()> {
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
    let mut over = Limited {
        inner: &b"abc"[..],
        left: 2,
    };
    assert!(over.read_to_end(&mut vec![]).is_err());
    let mut exact = Limited {
        inner: &b"abc"[..],
        left: 3,
    };
    assert_eq!(exact.read_to_end(&mut vec![])?, 3);
    Ok(())
}
