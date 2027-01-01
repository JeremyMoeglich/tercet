//! Where the bytes of one version come from, up to the point where they can be
//! read as text.
use super::{
    Block, FileExt, SMALL_FILE, Side, Spool, compressed::Compression, spool::Store, terminal,
};
use crate::{
    document::Text,
    format::{self, ENCODINGS},
    git, host,
};
use anyhow::{Context, Result, ensure};
use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use std::{
    fs::{self, File},
    io::{self, Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
};

pub enum Input {
    File(File, u64),
    /// A part of a file or of something in memory: from where on and how long.
    Part(Store, u64, u64),
    Git(git::BlobReader),
    /// An entry of an archive, while it is unpacked. Its size is known.
    Entry(Box<dyn Read + Send>),
    /// Nobody knows how much comes out of it.
    Expanded(Box<dyn Read + Send>),
    Empty,
}
impl Input {
    /// What can be read at any place without a copy.
    pub fn store(&self) -> Result<Option<Store>> {
        Ok(match self {
            Self::File(file, _) => Some(file.try_clone()?.into()),
            Self::Part(store, ..) => Some(store.clone()),
            _ => None,
        })
    }

    /// Read such a one from here on.
    pub fn seek(&mut self, to: u64) {
        if let Self::File(_, offset) | Self::Part(_, offset, _) = self {
            *offset = to;
        }
    }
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
            Self::Part(store, offset, size) => {
                let n = (*size - *offset).min(buf.len() as u64) as usize;
                store
                    .read(&mut buf[..n], *offset)
                    .map_err(|e| match e.kind() {
                        io::ErrorKind::UnexpectedEof => {
                            io::Error::new(e.kind(), "the end is missing")
                        }
                        _ => e,
                    })?;
                *offset += n as u64;
                Ok(n)
            }
            Self::Git(reader) => reader.read(buf),
            Self::Entry(reader) | Self::Expanded(reader) => reader.read(buf),
            Self::Empty => Ok(0),
        }
    }
}

// A disc image only tells in its seventeenth sector what it is.
const HEAD: u64 = 17 * 2048;

pub fn fits_in_memory(text: &str) -> bool {
    text.lines()
        .enumerate()
        .all(|(i, line)| i < 50000 && line.len() <= 128 * 1024)
}

pub struct Source {
    pub input: Input,
    // Only tells that it is no small file while a decompression stream is
    // still open or incomplete.
    pub size: u64,
    pub packed: Option<(Compression, u64)>,
    pub prefix: Vec<u8>,
    pub original_encoding: Option<&'static str>,
    /// Where a live file is, for readers that look beside it.
    pub path: Option<PathBuf>,
    /// This is not a file but the text of a symbolic link.
    pub link: bool,
    /// It was encrypted, so nothing of it may reach the disk.
    pub secret: bool,
    /// The colors of decoded terminal output.
    pub inks: Option<terminal::SharedInks>,
    // What an earlier read of the same file found, up to the last block.
    pub(super) known: Vec<Block>,
}
impl Source {
    // Archive directories and video decoders need random access. Use an
    // existing regular file directly, including large worktree files.
    pub fn into_file(self, cancel: &dyn Fn() -> bool) -> Result<File> {
        if let Input::File(file, _) = &self.input {
            let mut file = file.try_clone()?;
            file.rewind()?;
            return Ok(file);
        }
        Ok(self.spooled(cancel)?.finish()?)
    }

    /// All of it.
    pub(super) fn spooled(self, cancel: &dyn Fn() -> bool) -> Result<Spool> {
        let (packed, mut out) = (self.packed, self.spool());
        let read = self.write(&mut out, cancel);
        match packed {
            Some((method, _)) => read.context(method)?,
            None => read?,
        };
        Ok(out)
    }

    /// Where to put it once it is decoded. What came from memory stays there.
    pub fn spool(&self) -> Spool {
        if self.secret {
            Spool::secret()
        } else if matches!(self.input, Input::Empty) {
            Spool::holding(u64::MAX)
        } else {
            Spool::default()
        }
    }

    /// Returns how much it was.
    pub fn write(self, out: &mut impl Write, cancel: impl Fn() -> bool) -> Result<u64> {
        transfer(Cursor::new(self.prefix).chain(self.input), out, &cancel)
    }

    /// One side of a comparison.
    pub fn version(
        s: &git::Snapshot,
        base: bool,
        path: &str,
        cancel: impl Fn() -> bool,
    ) -> Result<Self> {
        if host::away(&s.root) {
            return crate::ssh::source(s, path, base, &cancel);
        }
        let rev = s.revision(base);
        let root = s.folder(base).unwrap_or(&s.root);
        let regular = || {
            let Some(rev) = rev else {
                // What changed about a link in Git is where it leads.
                return if s.in_git() && s.changes.contains_key(path) {
                    Self::disk(root, path)
                } else {
                    Self::follow(root, path)
                };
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
            if s.in_git()
                && !cancel()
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
    /// What a reader expects under this name. A link stands for the file it
    /// leads to, if there is one.
    pub fn follow(root: &Path, path: &str) -> Result<Self> {
        if host::away(root) {
            return crate::ssh::source(root, path, false, &|| false);
        }
        let relative = crate::files::relative(path);
        let link = crate::files::entry_type(root, &relative).is_some_and(|ty| ty.is_symlink());
        let file = root.join(relative);
        if link && file.is_file() {
            return Self::live(file.canonicalize()?);
        }
        Self::disk(root, path)
    }
    pub fn disk(root: &Path, path: &str) -> Result<Self> {
        if host::away(root) {
            return Self::follow(root, path);
        }
        let relative = crate::files::relative(path);
        let ty = crate::files::inspect(root, &relative, |_| {})?;
        let path = root.join(relative);
        if ty.is_symlink() {
            let target = fs::read_link(path)?;
            return Ok(Self {
                link: true,
                ..Self::bytes(target.as_os_str().as_encoded_bytes().to_vec())
            });
        }
        ensure!(ty.is_file(), "Not a regular file");
        Self::live(path)
    }
    /// What was downloaded or unpacked into a file without a name.
    pub fn file(file: File) -> Result<Self> {
        let size = file.metadata()?.len();
        Self::from_input(Input::File(file, 0), size)
    }
    /// A part of something that is already there.
    pub fn part(store: Store, size: u64) -> Result<Self> {
        Self::from_input(Input::Part(store, 0, size), size)
    }
    fn live(path: PathBuf) -> Result<Self> {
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
    pub(super) fn from_input(mut input: Input, size: u64) -> Result<Self> {
        let mut prefix = vec![];
        input.by_ref().take(HEAD).read_to_end(&mut prefix)?;
        Ok(Self::new(input, prefix, size))
    }
    pub(super) fn new(input: Input, prefix: Vec<u8>, size: u64) -> Self {
        Self {
            input,
            size,
            prefix,
            original_encoding: None,
            path: None,
            link: false,
            packed: None,
            secret: false,
            inks: None,
            known: vec![],
        }
    }
    // Already buffered inputs don't need a second copy of the same bytes.
    pub fn bytes(data: Vec<u8>) -> Self {
        let size = data.len() as u64;
        Self::new(Input::Empty, data, size)
    }

    // Following a large log shouldn't read all of it again for each line.
    // While its last page is still in the same place, assume that it only
    // grew. Any change that moves lines above moves that page as well.
    pub fn keep_index(&mut self, last: &Text) -> Result<()> {
        if let Input::File(file, _) = &self.input
            && let Some(book) = &last.book
            && let [None, Some(side)] = &book.sides
            && !book.hex
            && book.encoding == UTF_8.name()
            && book.at_end(1, last.page)
        {
            let now = Side {
                shared: side.shared.clone(),
                ..Side::over(file.try_clone()?.into(), None)
            };
            // The file may be shorter than before.
            let same = now
                .read(last.page, false, &mut vec![])
                .is_ok_and(|(data, _)| {
                    let lines = last.lines[1].iter().map(|l| l.raw.as_str());
                    data.split_inclusive('\n')
                        .map(|s| crate::document::split_ending(s).0)
                        .eq(lines)
                });
            if same {
                self.known = side.index().blocks[..=last.page].to_vec();
            }
        }
        Ok(())
    }

    /// Enough to recognize the file.
    pub fn sample(&self) -> &[u8] {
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
        self.replaceable()
            && !decoded.contains('\0')
            && self
                .prefix
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.prefix)
                == decoded.as_bytes()
    }

    /// Whether this is a file on disk that a save could replace.
    pub fn replaceable(&self) -> bool {
        matches!(&self.input, Input::File(file, _) if crate::files::edit_metadata(file).is_ok())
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

    pub fn encoding(&self, index: usize) -> &'static Encoding {
        if self.original_encoding.is_some() {
            return UTF_8;
        }
        let bytes = self.sample();
        if let Some(enc) = Encoding::for_label(ENCODINGS[index].as_bytes()) {
            return enc;
        }
        if let Some(enc) = format::unicode(bytes) {
            return enc;
        }
        // A few bad bytes, such as half a character where some output was cut,
        // don't make it another encoding. All parts but the last end at one.
        // The last can end within a character, as the sample does.
        let (mut parts, mut characters) = (0, 0);
        for part in bytes.utf8_chunks() {
            parts += 1;
            characters += part.valid().chars().filter(|c| !c.is_ascii()).count();
        }
        if parts > characters + 1 {
            WINDOWS_1252
        } else {
            UTF_8
        }
    }
}

pub(super) fn transfer(
    mut reader: impl Read,
    out: &mut (impl Write + ?Sized),
    cancel: &dyn Fn() -> bool,
) -> Result<u64> {
    let mut buffer = vec![0; 65536];
    let mut size = 0;
    loop {
        ensure!(!cancel(), "Cancelled");
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            return Ok(size);
        }
        out.write_all(&buffer[..n])?;
        size += n as u64;
    }
}
