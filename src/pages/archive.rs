//! Archives are file views. A member name is only ever an index key.
//! Never join it onto the worktree, extract it, or follow a member link.
use super::{
    Input, SMALL_FILE, Source, Spool, Store,
    compressed::Decoder,
    disc, nintendo,
    secret::{Attempt, Closed, Locked, Passwords, spellings},
    seven::Seven,
    source::transfer,
};
use crate::{document::Side, format::FileInfo, keys::ListKeys, work::Work};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    sync::{Arc, Condvar, Mutex, Weak, mpsc},
    time::Duration,
};

pub(super) const MAX_FILES: usize = 1_000_000;
pub const MAX_DEPTH: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Zip,
    Seven,
    Tar,
    Disc,
    Rarc,
}

impl Kind {
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        if matches!(
            bytes,
            [b'P', b'K', 3, 4, ..]
                | [b'P', b'K', 5, 6, ..]
                | [b'P', b'K', 6, 6, ..]
                | [b'P', b'K', 7, 8, ..]
        ) {
            return Some(Self::Zip);
        }
        if bytes.starts_with(b"7z\xbc\xaf\x27\x1c") {
            return Some(Self::Seven);
        }
        if disc::detect(bytes) {
            return Some(Self::Disc);
        }
        if nintendo::rarc(bytes) {
            return Some(Self::Rarc);
        }
        // Include old tar headers without the optional ustar marker. The
        // eight checksum bytes count as spaces in the header checksum.
        let header = bytes.get(..512)?;
        if !matches!(header[148], b' ' | b'0'..=b'7') {
            return None;
        }
        let stored = tar::Header::from_byte_slice(header).cksum().ok()?;
        let sum = header[..148]
            .iter()
            .chain(&header[156..])
            .map(|b| u32::from(*b))
            .sum::<u32>();
        (sum + 8 * 32 == stored).then_some(Self::Tar)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Seven => "7z",
            Self::Tar => "tar",
            Self::Disc => "Disc image",
            Self::Rarc => "RARC",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Disc => f.write_str("Cannot read disc image"),
            _ => write!(f, "Cannot read {} archive", self.label()),
        }
    }
}

/// How an entry is encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cipher {
    ZipCrypto,
    Aes(u16),
    /// Only known to programs of PKWARE, which call it strong. With the number
    /// of the method, if there is one.
    Strong(Option<u16>),
}

impl std::fmt::Display for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let method = match self {
            Self::ZipCrypto => return f.write_str("ZipCrypto"),
            Self::Aes(bits) => return write!(f, "AES-{bits}"),
            Self::Strong(method) => *method,
        };
        f.write_str("PKWARE strong encryption")?;
        match method {
            None => Ok(()),
            Some(0x6601) => f.write_str(" (DES)"),
            Some(0x6603 | 0x6609) => f.write_str(" (Triple DES)"),
            Some(0x660e) => f.write_str(" (AES-128)"),
            Some(0x660f) => f.write_str(" (AES-192)"),
            Some(0x6610) => f.write_str(" (AES-256)"),
            Some(0x6602 | 0x6702) => f.write_str(" (RC2)"),
            Some(0x6720) => f.write_str(" (Blowfish)"),
            Some(0x6721) => f.write_str(" (Twofish)"),
            Some(0x6801) => f.write_str(" (RC4)"),
            Some(other) => write!(f, " (method {other:#06x})"),
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Item {
    pub size: u64,
    pub locked: Option<Cipher>,
    pub link: bool,
    pub executable: bool,
    // Newer encryption hides it, since it helps to guess what is inside.
    pub(super) checksum: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Row {
    pub name: Arc<str>,
    pub items: [Option<Item>; 2],
    positions: [u64; 2],
}
impl Row {
    pub fn change(&self) -> char {
        let [a, b] = match self.items {
            [Some(a), Some(b)] => [a, b],
            [Some(_), None] => return 'D',
            _ => return 'A',
        };
        let facts = |item: Item| {
            let locked = item.locked.is_some();
            (item.size, item.link, item.executable, locked)
        };
        match (a.checksum, b.checksum) {
            _ if facts(a) != facts(b) => 'M',
            (Some(a), Some(b)) if a == b => '=',
            (Some(_), Some(_)) => 'M',
            _ => '?',
        }
    }
}
pub struct Directory {
    pub info: FileInfo,
    pub kind: Kind,
    pub rows: Vec<Row>,
    pub changes: Option<Vec<usize>>,
    pub duplicates: bool,
    /// How many can't be compared, most often without a password.
    pub unknown: usize,
    /// How much of a large disc image its files are, if less than half.
    pub covered: Option<(u64, u64)>,
    roots: Option<[String; 2]>,
    readers: [Option<Reader>; 2],
    // Whether the archive itself was encrypted.
    secret: [bool; 2],
    passwords: Passwords,
}

// Only the open file holds readers. A visit in Back/Forward carries
// names and list positions, never the open archives.
pub type Stack = Vec<Arc<Directory>>;

pub struct Listing {
    pub index: Arc<Directory>,
    pub visible: Work<Vec<usize>>,
    pub filter: Work<Vec<usize>>,
    pub keys: ListKeys,
    pub focus_search: bool,
}

type Members = BTreeMap<Arc<str>, ([Option<Item>; 2], [u64; 2])>;

// A released source package often puts everything under library-1.2.3/.
// Require both a package name and a dotted version, and one root per side.
fn release(path: &str) -> Option<(&str, &str)> {
    let (dir, rest) = path.strip_prefix("./").unwrap_or(path).split_once('/')?;
    let (name, version) = dir.rsplit_once('-')?;
    let version = version.strip_prefix('v').unwrap_or(version);
    if name.is_empty()
        || dir.len() > 255
        || !version.contains('.')
        || !version
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some((name, &path[..path.len() - rest.len()]))
}

fn align_releases(files: &mut Members, compare: bool) -> Option<[String; 2]> {
    let root = |side: usize| {
        let mut names = files
            .iter()
            .filter(|(_, (items, _))| !compare || items[side].is_some());
        let (name, dir) = release(names.next()?.0)?;
        // Sorted names with the same first and last prefix all share it.
        names
            .next_back()
            .is_none_or(|(last, _)| last.starts_with(dir))
            .then_some((name, dir))
    };
    if !compare {
        let (_, name) = root(0)?;
        return Some([name.into(), name.into()]);
    }
    let (a, before) = root(0)?;
    let (b, after) = root(1)?;
    if a != b || before == after {
        return None;
    }
    let roots: [String; 2] = [before.into(), after.into()];
    let [before, after] = &roots;
    // Keep the new path for pairs and the original path for a deletion.
    let mut previous = files.split_off(before.max(after).as_str());
    if before < after {
        std::mem::swap(&mut previous, files);
    }
    for (name, (items, positions)) in previous {
        let target = format!("{after}{}", &name[before.len()..]);
        if let Some((pair, offsets)) = files.get_mut(target.as_str()) {
            pair[0] = items[0];
            offsets[0] = positions[0];
        } else {
            files.insert(name, (items, positions));
        }
    }
    Some(roots)
}

impl Directory {
    pub fn changed(&self) -> Option<usize> {
        self.changes.as_ref().map(Vec::len)
    }

    pub fn changed_root(&self) -> Option<(&str, &str)> {
        let [a, b] = self.roots.as_ref()?;
        (a != b).then_some((a, b))
    }

    // Only navigation may follow an entry across releases. A schema
    // reference, for instance, must name a real file on that side.
    pub fn path_on_side<'a>(&self, path: &'a str, side: usize) -> Cow<'a, str> {
        if let Some(roots) = &self.roots
            && !path.starts_with(&roots[side])
            && let Some((stem, dir)) = release(path)
            && release(&roots[side]).is_some_and(|(other, _)| stem == other)
        {
            return format!("{}{}", roots[side], &path[dir.len()..]).into();
        }
        path.into()
    }

    pub fn listing(self: &Arc<Self>) -> Listing {
        Listing {
            index: self.clone(),
            visible: Work::Empty,
            filter: Work::Empty,
            keys: ListKeys::default(),
            focus_search: false,
        }
    }

    pub fn row(&self, name: &str) -> Option<&Row> {
        let find = |path: &str| {
            self.rows
                .binary_search_by(|row| row.name.as_ref().cmp(path))
                .ok()
                .map(|i| &self.rows[i])
        };
        find(name).or_else(|| {
            let Cow::Owned(other) = self.path_on_side(name, 1) else {
                return None;
            };
            find(&other)
        })
    }

    /// Not for an entry that nobody has entered a password for.
    pub fn may_open(&self, item: &Item) -> bool {
        match item.locked {
            None => true,
            Some(Cipher::Strong(_)) => false,
            Some(_) => self.passwords.any(),
        }
    }

    pub fn member(
        &self,
        name: &str,
        side: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Source>> {
        if self
            .roots
            .as_ref()
            .is_some_and(|roots| !name.starts_with(&roots[side]))
        {
            return Ok(None);
        }
        let Some(row) = self.row(name) else {
            return Ok(None);
        };
        let Some(info) = row.items[side] else {
            return Ok(None);
        };
        let (pos, size) = (row.positions[side], info.size);
        let mut source = match self.readers[side].as_ref().unwrap() {
            Reader::Zip(zip) if let Some(cipher) = info.locked => {
                self.unlock(&mut zip.clone(), pos as usize, &row.name, cipher, cancel)?
            }
            Reader::Zip(zip) => {
                let mut zip = zip.clone();
                unpack(size, cancel, move |out, cancel| {
                    exactly(zip.by_index(pos as usize)?, size, out, cancel)
                })?
            }
            Reader::Seven(seven) => {
                seven.member(pos as usize, &row.name, &self.passwords, cancel)?
            }
            // Only links and sparse files need a second header walk.
            Reader::Tar(input) if info.link => {
                let (mut input, mut target) = (input.clone(), None);
                input.find(name, cancel, |file| {
                    target = file.link_name_bytes().map(Cow::into_owned);
                    Ok(())
                })?;
                Source::bytes(target.unwrap_or_default())
            }
            Reader::Tar(input) if pos == u64::MAX => {
                let (mut input, name) = (input.clone(), name.to_owned());
                unpack(size, cancel, move |out, cancel| {
                    input.find(&name, cancel, |file| exactly(file, size, out, cancel))
                })?
            }
            Reader::Tar(input) => Source::part(input.store.after(pos), size)?,
            Reader::Places(input, files) => match &files[pos as usize] {
                disc::Content::Link(target) => Source::bytes(target.clone()),
                disc::Content::Pieces(pieces) => input.pieces(pieces, size, cancel)?,
            },
        };
        source.secret |= self.secret[side];
        Ok(Some(source))
    }

    fn unlock(
        &self,
        zip: &mut zip::ZipArchive<InputFile>,
        index: usize,
        name: &Arc<str>,
        cipher: Cipher,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Source> {
        use zip::{SUPPORTED_COMPRESSION_METHODS, ZipReadOptions, result::ZipError};
        if let Cipher::Strong(_) = cipher {
            bail!(Closed {
                what: format!("Encrypted with {cipher}"),
                why: "Only programs of PKWARE can decrypt it",
            });
        }
        // No password would help with these.
        let method = zip.by_index_data(index)?.compression();
        ensure!(
            SUPPORTED_COMPRESSION_METHODS.contains(&method),
            "Compression method not supported: {method}"
        );
        let locked = Locked::with(Some(cipher.to_string()), Some(name.clone()));
        self.passwords.open(locked, |password| {
            let mut result = Attempt::Wrong;
            for password in spellings(password) {
                ensure!(!cancel(), "Cancelled");
                let options = ZipReadOptions::new().password(Some(&password));
                let entry = match zip.by_index_with_options(index, options) {
                    Err(ZipError::InvalidPassword) => continue,
                    entry => entry?,
                };
                let (size, mut out) = (entry.size(), Spool::secret());
                match exactly(entry, size, &mut out, cancel) {
                    Ok(()) => {
                        let mut source = Source::part(out.reader(), size)?;
                        source.secret = true;
                        return Ok(Attempt::Opened(source));
                    }
                    // One in 256 wrong passwords gets this far.
                    Err(e) if cipher == Cipher::ZipCrypto && !cancel() => {
                        result = Attempt::Doubtful(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(result)
        })
    }

    // Find out which entries are the same if only their contents can tell.
    fn compare_contents(&mut self, cancel: &dyn Fn() -> bool) -> Result<()> {
        for i in 0..self.rows.len() {
            if self.rows[i].change() != '?' {
                continue;
            }
            for side in 0..2 {
                let row = &self.rows[i];
                if let Some(item) = row.items[side].filter(|item| item.checksum.is_none()) {
                    ensure!(!cancel(), "Cancelled");
                    let name = self.path_on_side(&row.name, side);
                    let read = || checksum(self.member(&name, side, cancel).ok()??, cancel).ok();
                    let Some(sum) = self.may_open(&item).then(read).flatten() else {
                        // Without one of them, the other is of no use.
                        break;
                    };
                    if let Some(item) = &mut self.rows[i].items[side] {
                        item.checksum = Some(sum);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn open(
        sources: [Option<Source>; 2],
        info: FileInfo,
        passwords: &Passwords,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Arc<Self>> {
        let compare = sources.iter().all(Option::is_some);
        let mut files = Members::new();
        let mut readers = [None, None];
        let secret = sources
            .each_ref()
            .map(|s| s.as_ref().is_some_and(|s| s.secret));
        let mut duplicates = false;
        let mut kind = Kind::Tar;
        let mut names = 0usize;
        for (side, src) in sources.into_iter().enumerate() {
            let Some(source) = src else { continue };
            if compare && source.size == 0 {
                continue;
            }
            kind = source.archive_kind().context(Side(side))?;
            let mut add = |name: &str, item: Item, position: u64| -> Result<()> {
                names += name.len();
                ensure!(
                    names <= 256 << 20 && name.len() <= 65536,
                    "Archive paths too large"
                );
                let (items, positions) = files.entry(Arc::from(name)).or_default();
                positions[side] = position;
                let previous = items[side].replace(item);
                duplicates |= previous.is_some();
                ensure!(
                    files.len() <= MAX_FILES,
                    "More than {MAX_FILES} files in archive"
                );
                Ok(())
            };
            let reader = source
                .list(kind, compare, passwords, &mut add, cancel)
                .context(Side(side))
                .context(kind)?;
            duplicates |= matches!(&reader, Reader::Zip(zip) if zip.has_duplicate_names());
            readers[side] = Some(reader);
        }
        let roots = align_releases(&mut files, compare);
        let rows: Vec<_> = files
            .into_iter()
            .map(|(name, (items, positions))| Row {
                name,
                items,
                positions,
            })
            .collect();
        // Games and films can have most of theirs where no list leads to.
        let side = usize::from(readers[1].is_some());
        let covered = match &readers[side] {
            Some(Reader::Places(input, _)) if kind == Kind::Disc => {
                let files = rows.iter().filter_map(|row: &Row| row.items[side]);
                let files = files.map(|item| item.size).sum::<u64>();
                let most = files >= input.size / 2 || input.size < 16 << 20;
                (!most).then_some((files, input.size))
            }
            _ => None,
        };
        let mut dir = Self {
            info,
            kind,
            unknown: 0,
            rows,
            changes: None,
            duplicates,
            covered,
            roots,
            readers,
            secret,
            passwords: passwords.clone(),
        };
        if compare {
            dir.compare_contents(cancel)?;
            let rows = dir.rows.iter().enumerate();
            let changes = rows.filter_map(|(i, r)| (r.change() != '=').then_some(i));
            dir.changes = Some(changes.collect());
            dir.unknown = dir.rows.iter().filter(|r| r.change() == '?').count();
        }
        Ok(Arc::new(dir))
    }
}

// Entries borrow their archive. A large one is unpacked on a thread of its own,
// so that the start of it can be shown before the rest is there.
pub(super) fn unpack(
    size: u64,
    cancel: &dyn Fn() -> bool,
    work: impl FnOnce(&mut dyn Write, &dyn Fn() -> bool) -> Result<()> + Send + 'static,
) -> Result<Source> {
    if size <= SMALL_FILE {
        let mut data = vec![];
        work(&mut data, cancel)?;
        return Ok(Source::bytes(data));
    }
    let (sender, parts) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut out = Sender(sender);
        if let Err(error) = crate::work::answer(|| work(&mut out, &|| false)) {
            let _ = out.0.send(Err(error));
        }
    });
    let pipe = Pipe(parts, Cursor::new(vec![]));
    Source::from_input(Input::Entry(Box::new(Decoder::new(pipe))), size)
}

// Once nobody reads on, the next part has nowhere to go and ends the thread.
struct Sender(mpsc::SyncSender<Result<Vec<u8>, String>>);

impl Write for Sender {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let sent = self.0.send(Ok(data.to_vec()));
        sent.map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Pipe(mpsc::Receiver<Result<Vec<u8>, String>>, Cursor<Vec<u8>>);

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.1.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.1 = match self.0.recv() {
                Ok(part) => Cursor::new(part.map_err(io::Error::other)?),
                Err(_) => return Ok(0),
            };
        }
    }
}

// Reading up to the end also compares the checksum.
fn exactly(
    entry: impl Read,
    size: u64,
    out: &mut (impl Write + ?Sized),
    cancel: &dyn Fn() -> bool,
) -> Result<()> {
    let read = transfer(Decoder::new(entry).take(size + 1), out, cancel)?;
    ensure!(read >= size, "It ends after {read} of {size} bytes");
    ensure!(read == size, "It is longer than {size} bytes");
    Ok(())
}

/// A file whose parts are not next to each other.
struct Pieces(std::vec::IntoIter<Input>);

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(piece) = self.0.as_mut_slice().first_mut() {
            let n = piece.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.0.next();
        }
        Ok(0)
    }
}

struct Sum(crc32fast::Hasher);

impl Write for Sum {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn checksum(source: Source, cancel: &dyn Fn() -> bool) -> Result<u32> {
    let mut sum = Sum(crc32fast::Hasher::new());
    source.write(&mut sum, cancel)?;
    Ok(sum.0.finalize())
}

// The kind of encryption and whether the checksum counts.
fn cipher(entry: &zip::read::ZipFileEntry) -> Option<(Cipher, bool)> {
    use zip::HasZipMetadata;
    if !entry.encrypted() {
        return None;
    }
    if entry.flags().as_u16() & STRONG != 0 {
        return Some((Cipher::Strong(None), true));
    }
    Some(match entry.get_metadata().aes_settings() {
        Some((mode, version)) => {
            let bits = 64 + 64 * u16::from(mode.as_u8());
            (Cipher::Aes(bits), !version.is_ae2_encrypted())
        }
        None => (Cipher::ZipCrypto, true),
    })
}

// Flags of an entry.
const STRONG: u16 = 1 << 6;
const MASKED: u16 = 1 << 13;

// The method is in a record of its own.
fn strong_method(zip: &mut zip::ZipArchive<InputFile>, index: usize) -> Option<u16> {
    let extra = zip.by_index_raw(index).ok()?.extra_data()?;
    let mut rest = &extra[..];
    while let [a, b, c, d, next @ ..] = rest {
        let (data, next) = next.split_at_checked(u16::from_le_bytes([*c, *d]).into())?;
        if u16::from_le_bytes([*a, *b]) == 0x17 {
            return Some(u16::from_le_bytes(*data.get(2..)?.first_chunk()?));
        }
        rest = next;
    }
    None
}

/// An archive that is read in place. Each clone is at a place of its own.
#[derive(Clone)]
pub struct InputFile {
    store: Store,
    size: u64,
    at: u64,
    // While it is still unpacked.
    filling: Option<Arc<Filling>>,
    // What was read last, and from where. Headers take many small reads.
    buffer: Vec<u8>,
    start: u64,
}

impl InputFile {
    /// Wait until it is there up to this place.
    fn reach(&self, end: Option<u64>, cancel: &dyn Fn() -> bool) -> Result<()> {
        let end = end.filter(|end| *end <= self.size);
        let end = end.context("the end is missing")?;
        let Some(filling) = &self.filling else {
            return Ok(());
        };
        let mut filled = filling.filled.lock().unwrap();
        while filled.size < end {
            ensure!(!cancel(), "Cancelled");
            if let Some(error) = &filled.error {
                bail!("{error}");
            }
            // Nothing announces that the answer is no longer wanted.
            let pause = Duration::from_millis(5);
            filled = filling.grown.wait_timeout(filled, pause).unwrap().0;
        }
        Ok(())
    }

    pub fn bytes(&self, at: u64, len: u64, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        self.reach(at.checked_add(len), cancel)?;
        let mut bytes = vec![0; len as usize];
        self.store.read(&mut bytes, at)?;
        Ok(bytes)
    }

    fn pieces(
        &self,
        pieces: &[disc::Piece],
        size: u64,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Source> {
        for (at, size) in pieces {
            if let Some(at) = at {
                self.reach(at.checked_add(*size), cancel)?;
            }
        }
        if let [(Some(at), _)] = pieces {
            return Source::part(self.store.after(*at), size);
        }
        let pieces = pieces.iter().map(|&(at, size)| match at {
            Some(at) => Input::Part(self.store.after(at), 0, size),
            None => Input::Entry(Box::new(io::repeat(0).take(size))),
        });
        let pieces = Pieces(pieces.collect::<Vec<_>>().into_iter());
        Source::from_input(Input::Entry(Box::new(pieces)), size)
    }

    // The last one of this name in a tar counts.
    fn find(
        &mut self,
        name: &str,
        cancel: &dyn Fn() -> bool,
        found: impl FnOnce(&mut tar::Entry<&mut Self>) -> Result<()>,
    ) -> Result<()> {
        let mut last = None;
        for read in [false, true] {
            self.rewind()?;
            let mut tar = tar::Archive::new(&mut *self);
            for (i, entry) in tar.entries_with_seek()?.enumerate() {
                ensure!(!cancel(), "Cancelled");
                let mut file = entry?;
                if read && last == Some(i) {
                    return found(&mut file);
                }
                if !read && crate::files::git_paths(&file.path_bytes())? == name {
                    last = Some(i);
                }
            }
        }
        bail!("Archive changed")
    }
}

impl Read for InputFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        const AHEAD: usize = 8192;
        let held = (self.at.checked_sub(self.start))
            .and_then(|at| self.buffer.get(at as usize..))
            .unwrap_or_default();
        let mut n = held.len().min(buf.len());
        if n > 0 {
            buf[..n].copy_from_slice(&held[..n]);
        } else {
            let left = self.size.saturating_sub(self.at);
            n = left.min(buf.len() as u64) as usize;
            if n >= AHEAD {
                self.store.read(&mut buf[..n], self.at)?;
            } else if n > 0 {
                self.buffer.resize(left.min(AHEAD as u64) as usize, 0);
                self.start = self.at;
                let read = self.store.read(&mut self.buffer, self.at);
                read.inspect_err(|_| self.buffer.clear())?;
                buf[..n].copy_from_slice(&self.buffer[..n]);
            }
        }
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for InputFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.size.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[derive(Default)]
struct Filling {
    filled: Mutex<Filled>,
    grown: Condvar,
}

#[derive(Default)]
struct Filled {
    size: u64,
    error: Option<String>,
}

// Stops once nobody has the archive open.
struct Fill(Spool, Weak<Filling>);

impl Fill {
    fn update(&self, change: impl FnOnce(&mut Filled)) -> io::Result<()> {
        let filling = self.1.upgrade().ok_or(io::ErrorKind::BrokenPipe)?;
        change(&mut filling.filled.lock().unwrap());
        filling.grown.notify_all();
        Ok(())
    }
}

impl Write for Fill {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.write_all(data)?;
        self.update(|filled| filled.size = self.0.len())?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Reader {
    Zip(zip::ZipArchive<InputFile>),
    Seven(Seven),
    Tar(InputFile),
    /// Files that are stored as they are.
    Places(InputFile, Vec<disc::Content>),
}

/// The list of what a ZIP contains is at its end.
pub fn unzip<R: Read + Seek>(input: R) -> Result<zip::ZipArchive<R>> {
    use zip::result::ZipError;
    zip::ZipArchive::new(input).map_err(|error| match error {
        ZipError::InvalidArchive(why) if why == "Could not find EOCD" => {
            anyhow::anyhow!("Cannot read ZIP archive: the end is missing")
        }
        error => error.into(),
    })
}

impl Source {
    pub fn archive_kind(&self) -> Result<Kind> {
        Kind::detect(&self.prefix)
            .or_else(|| self.empty_tar().then_some(Kind::Tar))
            .context("This is no archive or disc image that Tercet knows")
    }

    pub fn empty_tar(&self) -> bool {
        self.prefix
            .get(..1024)
            .is_some_and(|b| b.iter().all(|n| *n == 0))
    }

    pub(super) fn seekable(self, cancel: &dyn Fn() -> bool) -> Result<InputFile> {
        let (store, size) = match self.input.store()? {
            Some(store) => (store, self.size),
            None => {
                let all = self.spooled(cancel)?;
                (all.reader(), all.len())
            }
        };
        Ok(InputFile {
            store,
            size,
            at: 0,
            filling: None,
            buffer: vec![],
            start: 0,
        })
    }

    // The list of a disc is near its start, and files can be read before the
    // last one is there.
    fn growing(self) -> InputFile {
        let (size, out) = (self.size, self.spool());
        let store = out.reader();
        let filling = Arc::new(Filling::default());
        let mut out = Fill(out, Arc::downgrade(&filling));
        std::thread::spawn(move || {
            let read = crate::work::answer(|| self.write(&mut out, || false));
            let error = match read {
                Ok(read) if read >= size => return,
                Ok(_) => "the end is missing".into(),
                Err(error) => error,
            };
            let _ = out.update(|filled| filled.error = Some(error));
        });
        InputFile {
            store,
            size,
            at: 0,
            filling: Some(filling),
            buffer: vec![],
            start: 0,
        }
    }

    fn list(
        self,
        kind: Kind,
        compare: bool,
        passwords: &Passwords,
        add: &mut dyn FnMut(&str, Item, u64) -> Result<()>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Reader> {
        // Then even the list of what is inside is encrypted.
        let flags = self
            .prefix
            .get(6..8)
            .filter(|_| self.prefix.starts_with(b"PK\x03\x04"));
        let masked = flags.is_some_and(|b| u16::from_le_bytes([b[0], b[1]]) & MASKED != 0);
        let secret = self.secret;
        let mut input = match self.input {
            Input::Entry(_) | Input::Git(_) if kind == Kind::Disc => self.growing(),
            _ => self.seekable(cancel)?,
        };
        if kind == Kind::Seven {
            let seven = Seven::list(input, secret, passwords, add, cancel)?;
            return Ok(Reader::Seven(seven));
        }
        if kind == Kind::Zip {
            if masked {
                bail!(Closed {
                    what: format!("Encrypted with {}", Cipher::Strong(None)),
                    why: "Only programs of PKWARE can decrypt it",
                });
            }
            let mut zip = unzip(input)?;
            ensure!(
                zip.len() <= MAX_FILES,
                "More than {MAX_FILES} entries in archive"
            );
            for i in 0..zip.len() {
                ensure!(!cancel(), "Cancelled");
                let f = zip.by_index_data(i)?;
                if f.is_dir() {
                    continue;
                }
                let cipher = cipher(&f);
                let mut item = Item {
                    size: f.size(),
                    checksum: cipher.is_none_or(|(_, sum)| sum).then(|| f.crc32()),
                    locked: cipher.map(|(cipher, _)| cipher),
                    link: f.is_symlink(),
                    executable: f.unix_mode().is_some_and(|mode| mode & 0o111 != 0),
                };
                let name = f.name()?.into_owned();
                if let Some(Cipher::Strong(method)) = &mut item.locked {
                    *method = strong_method(&mut zip, i);
                }
                add(&name, item, i as u64)?;
            }
            return Ok(Reader::Zip(zip));
        }
        if matches!(kind, Kind::Disc | Kind::Rarc) {
            let mut files = vec![];
            let mut add = |name: &str, mut item: Item, content: disc::Content| {
                if compare {
                    item.checksum = Some(match &content {
                        disc::Content::Link(target) => crc32fast::hash(target),
                        disc::Content::Pieces(pieces) => {
                            let source = input.pieces(pieces, item.size, cancel);
                            let sum = source.and_then(|source| checksum(source, cancel));
                            sum.with_context(|| format!("Cannot read {name}"))?
                        }
                    });
                }
                files.push(content);
                add(name, item, files.len() as u64 - 1)
            };
            let image = disc::Image {
                input: &input,
                cancel,
            };
            match kind {
                Kind::Rarc => nintendo::archive(image, &mut add)?,
                _ => disc::list(image, &mut add)?,
            }
            return Ok(Reader::Places(input, files));
        }

        let length = input.seek(SeekFrom::End(0))?;
        input.rewind()?;
        let mut tar = tar::Archive::new(&mut input);
        for entry in tar.entries_with_seek()? {
            ensure!(!cancel(), "Cancelled");
            let mut file = entry?;
            let ty = file.header().entry_type();
            let link = ty.is_symlink() || ty.is_hard_link();
            if !ty.is_file() && !ty.is_contiguous() && !ty.is_gnu_sparse() && !link {
                continue;
            }
            let mut item = Item {
                size: file.size(),
                link,
                executable: file.header().mode().unwrap_or_default() & 0o111 != 0,
                ..Item::default()
            };
            if !ty.is_gnu_sparse() {
                ensure!(
                    file.raw_file_position()
                        .checked_add(file.size())
                        .is_some_and(|p| p <= length),
                    "Truncated tar entry"
                );
            }
            if link {
                let target = file.link_name_bytes().unwrap_or_default();
                item.size = target.len() as u64;
                item.checksum = Some(crc32fast::hash(&target));
            } else if compare {
                let mut sum = Sum(crc32fast::Hasher::new());
                let n = transfer(&mut file, &mut sum, cancel)?;
                ensure!(n == item.size, "Truncated tar entry");
                item.checksum = Some(sum.0.finalize());
            }
            let pos = if ty.is_gnu_sparse() {
                u64::MAX
            } else {
                file.raw_file_position()
            };
            add(&crate::files::git_paths(&file.path_bytes())?, item, pos)?;
        }
        Ok(Reader::Tar(input))
    }
}

#[test]
fn compare_members_by_name_on_both_sides_without_extracting() -> Result<()> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("../odd.txt", "old"),
        ("before.txt", "gone"),
        ("same", "unchanged"),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        use std::io::Write;
        zip.write_all(data.as_bytes())?;
    }
    let before = Source::bytes(zip.finish()?.into_inner());
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [
        ("same", "unchanged"),
        ("after.txt", "new"),
        ("../odd.txt", "new"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        tar.append(&header, data.as_bytes())?;
    }
    let after = Source::bytes(tar.into_inner()?);
    let sources = [Some(before), Some(after)];
    let info = FileInfo::detect("release.docx", &sources, 0);
    assert_eq!(info.format, crate::format::Format::Archive);
    let dir = Directory::open(sources, info, &Passwords::default(), &|| false)?;
    assert_eq!(dir.changed(), Some(3));
    assert_eq!(dir.rows.iter().map(Row::change).collect::<String>(), "MAD=");
    for (side, want) in [b"old", b"new"].iter().enumerate() {
        assert_eq!(
            dir.member("../odd.txt", side, &|| false)?.unwrap().all()?,
            **want
        );
    }
    assert!(dir.member("before.txt", 1, &|| false)?.is_none());
    Ok(())
}

#[test]
fn a_large_entry_is_shown_while_it_is_unpacked() -> Result<()> {
    use super::{Book, HEX_BYTES};
    let data: Vec<u8> = (0..SMALL_FILE as u32).flat_map(u32::to_le_bytes).collect();
    let options = zip::write::SimpleFileOptions::default();
    let mut zip = zip::ZipWriter::new(Cursor::new(vec![]));
    zip.start_file("large", options)?;
    zip.write_all(&data)?;
    let mut zip = zip.finish()?.into_inner();
    let book = |zip: &[u8]| -> Result<_> {
        let sources = [None, Some(Source::bytes(zip.to_vec()))];
        let info = FileInfo::default();
        let dir = Directory::open(sources, info, &Passwords::default(), &|| false)?;
        let source = dir.member("large", 1, &|| false)?.unwrap();
        assert!(matches!(source.input, Input::Entry(_)));
        assert_eq!(source.size, data.len() as u64);
        let (mode, comparison) = (crate::document::Mode::Current, Default::default());
        Book::new([None, Some(source)], mode, comparison, true, 0, info)
    };
    let whole = book(&zip)?;
    let last = whole.available_page(usize::MAX, || false)?;
    assert_eq!(last, data.len() / HEX_BYTES - 1);
    let mut bytes = vec![];
    whole.append_bytes(1, last, &mut bytes)?;
    assert_eq!(bytes, data[last * HEX_BYTES..]);
    assert_eq!(whole.error(), None);
    // What is before the damage can still be read.
    let middle = zip.len() / 2;
    zip[middle..middle + 64].fill(0xff);
    let damaged = book(&zip)?;
    damaged.page(0, || false)?;
    damaged.available_page(usize::MAX, || false)?;
    assert!(damaged.error().is_some());
    Ok(())
}

#[cfg(test)]
mod encrypted {
    use super::*;
    use std::io::Write;
    use zip::{
        AesMode, ZipWriter,
        unstable::write::FileOptionsExt,
        write::{FileOptions, SimpleFileOptions},
    };

    type Options<'a> = FileOptions<'a, 'a, ()>;

    fn aes(password: &str) -> Options<'_> {
        SimpleFileOptions::default().with_aes_encryption(AesMode::Aes256, password)
    }

    fn crypto(password: &[u8]) -> Options<'_> {
        let options = SimpleFileOptions::default();
        options.with_deprecated_encryption(password).unwrap()
    }

    fn pack(files: &[(&str, &[u8], Options)]) -> Source {
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        for (name, data, options) in files {
            zip.start_file(*name, *options).unwrap();
            zip.write_all(data).unwrap();
        }
        Source::bytes(zip.finish().unwrap().into_inner())
    }

    fn open(sources: [Option<Source>; 2], passwords: &Passwords) -> Result<Arc<Directory>> {
        Directory::open(sources, FileInfo::default(), passwords, &|| false)
    }

    fn changes(dir: &Directory) -> String {
        dir.rows.iter().map(Row::change).collect()
    }

    fn read(dir: &Directory, name: &str, side: usize) -> Result<Source> {
        Ok(dir.member(name, side, &|| false)?.unwrap())
    }

    fn locked(dir: &Directory, name: &str, side: usize) -> Locked {
        let error = read(dir, name, side).err().unwrap();
        error.downcast::<Locked>().unwrap()
    }

    #[test]
    fn versions_with_their_own_passwords_are_compared() -> Result<()> {
        let plain = SimpleFileOptions::default();
        let sources = || {
            let before: &[(&str, &[u8], Options)] = &[
                ("crc.txt", b"old", crypto(b"one")),
                ("hidden.txt", b"old", aes("one")),
                ("same.txt", b"same", aes("one")),
                ("was plain.txt", b"same", plain),
            ];
            let after: &[(&str, &[u8], Options)] = &[
                ("crc.txt", b"new", crypto(b"two")),
                ("hidden.txt", b"new", aes("two")),
                ("same.txt", b"same", aes("two")),
                ("was plain.txt", b"same", aes("two")),
            ];
            [Some(pack(before)), Some(pack(after))]
        };
        let passwords = Passwords::default();
        let dir = open(sources(), &passwords)?;
        // Older encryption leaves the checksum readable.
        assert_eq!((changes(&dir).as_str(), dir.unknown), ("M??M", 2));
        let first = locked(&dir, "crc.txt", 0);
        assert_eq!(first.to_string(), "Encrypted with ZipCrypto");
        assert_eq!(
            locked(&dir, "hidden.txt", 1).to_string(),
            "Encrypted with AES-256"
        );
        for (side, password, text) in [(0, "one", b"old"), (1, "two", b"new")] {
            passwords.enter("three".into());
            assert!(locked(&dir, "hidden.txt", side).problem.is_some());
            passwords.enter(password.into());
            for name in ["hidden.txt", "crc.txt"] {
                assert_eq!(read(&dir, name, side)?.all()?, text);
            }
        }
        assert_eq!(changes(&*open(sources(), &passwords)?), "MM=M");
        Ok(())
    }

    #[test]
    fn nothing_of_an_encrypted_entry_goes_into_a_file() -> Result<()> {
        let large = vec![b'a'; SMALL_FILE as usize * 2];
        let mut packed = flate2::write::GzEncoder::new(vec![], Default::default());
        packed.write_all(&large)?;
        let packed = packed.finish()?;
        let plain = SimpleFileOptions::default();
        let inner: [(&str, &[u8], Options); 2] =
            [("large", &large, plain), ("large.gz", &packed, plain)];
        let inner = pack(&inner).all()?;
        let outer = pack(&[("inner.zip", &inner, aes("pw"))]);
        let passwords = Passwords::default();
        passwords.enter("pw".into());
        let outer = open([None, Some(outer)], &passwords)?;
        let dir = open([None, Some(read(&outer, "inner.zip", 1)?)], &passwords)?;
        for name in ["large", "large.gz"] {
            let source = read(&dir, name, 1)?;
            assert!(source.secret && !matches!(source.input, Input::File(..)));
            let source = source.decompress(|| false)?;
            assert!(source.secret, "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_damaged_entry_and_a_wrong_password_can_look_the_same() -> Result<()> {
        let pack = || pack(&[("a", b"some text", crypto("Füße".as_bytes()))]).all();
        let mut data = pack()?;
        let passwords = Passwords::default();
        passwords.enter("Füße".into());
        let dir = open([None, Some(Source::bytes(data.clone()))], &passwords)?;
        assert_eq!(read(&dir, "a", 1)?.all()?, b"some text");
        // After the header and the name come the twelve bytes that tell
        // whether the password is right.
        data[30 + 1 + 12 + 3] ^= 0xff;
        let dir = open([None, Some(Source::bytes(data))], &passwords)?;
        let problem = locked(&dir, "a", 1).problem.unwrap();
        assert!(problem.contains("damaged"), "{problem}");

        // The code page of a console on Windows.
        let old = self::pack(&[("a", b"some text", crypto(b"F\x81\xe1e"))]);
        let dir = open([None, Some(old)], &passwords)?;
        assert_eq!(read(&dir, "a", 1)?.all()?, b"some text");
        Ok(())
    }

    #[test]
    fn strong_encryption_is_named_and_asks_for_nothing() -> Result<()> {
        let mut data = pack(&[("a", b"text", crypto(b"pw"))]).all()?;
        let central = data.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        data[6] |= STRONG as u8;
        data[central + 8] |= STRONG as u8;
        let dir = open(
            [None, Some(Source::bytes(data.clone()))],
            &Passwords::default(),
        )?;
        let error = read(&dir, "a", 1).err().unwrap();
        let closed = error.downcast::<Closed>().unwrap();
        assert_eq!(closed.what, "Encrypted with PKWARE strong encryption");
        data[7] |= (MASKED >> 8) as u8;
        let error = open([None, Some(Source::bytes(data))], &Passwords::default());
        assert!(error.err().unwrap().is::<Closed>());
        Ok(())
    }
}
