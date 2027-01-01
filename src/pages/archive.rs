//! Archives are file views. A member name is only ever an index key.
//! Never join it onto the worktree, extract it, or follow a member link.
use super::{
    Input, SMALL_FILE, Source, Spool,
    compressed::{LIMIT, Limited},
    secret::{Attempt, Closed, Locked, Passwords, spellings},
    source::{spool, transfer},
};
use crate::{document::Side, format::FileInfo, keys::ListKeys, work::Work};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{BufReader, Cursor, Read, Seek, SeekFrom},
    sync::{Arc, Mutex, PoisonError},
};

const MAX_FILES: usize = 1_000_000;
pub const MAX_DEPTH: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Zip,
    Tar,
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
            Self::Tar => "tar",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Cannot read {} archive", self.label())
    }
}

/// How an entry of a ZIP is encrypted.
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
    checksum: Option<u32>,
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
    /// How many can't be compared without a password.
    pub unknown: usize,
    roots: Option<[String; 2]>,
    readers: [Option<Mutex<Reader>>; 2],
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
        limit: u64,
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
        ensure!(info.size <= limit, "Entry exceeds the preview limit");
        // Every member is found anew, also after one that made a decoder panic.
        let reader = self.readers[side].as_ref().unwrap();
        let mut reader = reader.lock().unwrap_or_else(PoisonError::into_inner);
        let pos = row.positions[side];
        let secret = self.secret[side];
        let source = match &mut *reader {
            Reader::Zip(zip) if let Some(cipher) = info.locked => {
                self.unlock(zip, pos as usize, &row.name, cipher, cancel)?
            }
            Reader::Zip(zip) => {
                let entry = zip.by_index(pos as usize)?;
                collect(entry.take(info.size + 1), secret, cancel)?
            }
            Reader::Tar(input) if info.link || pos == u64::MAX => {
                // Only links and sparse files need a second header walk.
                input.rewind()?;
                let mut tar = tar::Archive::new(input);
                let mut found = None;
                for entry in tar.entries_with_seek()? {
                    ensure!(!cancel(), "Cancelled");
                    let file = entry?;
                    if crate::files::git_paths(&file.path_bytes())? == name {
                        found = Some(if info.link {
                            Source::bytes(file.link_name_bytes().unwrap_or_default().into_owned())
                        } else {
                            collect(file, secret, cancel)?
                        });
                    }
                }
                found.context("Archive changed")?
            }
            Reader::Tar(input) => {
                input.seek(SeekFrom::Start(pos))?;
                collect(input.take(info.size), secret, cancel)?
            }
        };
        ensure!(source.size == info.size, "Truncated archive entry");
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
                let size = entry.size();
                match collect(entry.take(size + 1), true, cancel) {
                    Ok(source) => return Ok(Attempt::Opened(source)),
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
    fn compare_locked(&mut self, cancel: &dyn Fn() -> bool) -> Result<()> {
        for i in 0..self.rows.len() {
            if self.rows[i].change() != '?' {
                continue;
            }
            for side in 0..2 {
                let row = &self.rows[i];
                if row.items[side].is_some_and(|item| item.checksum.is_none()) {
                    ensure!(!cancel(), "Cancelled");
                    let name = self.path_on_side(&row.name, side);
                    let Ok(Some(source)) = self.member(&name, side, LIMIT, cancel) else {
                        // Without one of them, the other is of no use.
                        break;
                    };
                    let sum = crc32fast::hash(&source.prefix);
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
                .list(kind, compare, &mut add, cancel)
                .context(Side(side))
                .context(kind)?;
            duplicates |= matches!(&reader, Reader::Zip(zip) if zip.has_duplicate_names());
            readers[side] = Some(Mutex::new(reader));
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
        let mut dir = Self {
            info,
            kind,
            unknown: 0,
            rows,
            changes: None,
            duplicates,
            roots,
            readers,
            secret,
            passwords: passwords.clone(),
        };
        if compare {
            if passwords.any() {
                dir.compare_locked(cancel)?;
            }
            let rows = dir.rows.iter().enumerate();
            let changes = rows.filter_map(|(i, r)| (r.change() != '=').then_some(i));
            dir.changes = Some(changes.collect());
            dir.unknown = dir.rows.iter().filter(|r| r.change() == '?').count();
        }
        Ok(Arc::new(dir))
    }
}

// Members borrow their container, so detach the bytes before releasing
// the reader. A large member goes straight into an anonymous file, unless it
// was encrypted.
fn collect(reader: impl Read, secret: bool, cancel: &dyn Fn() -> bool) -> Result<Source> {
    let mut reader = Limited::new(reader);
    let mut prefix = vec![];
    super::compressed::sample(&mut reader, &mut prefix, cancel)?;
    if secret {
        transfer(&mut reader, &mut prefix, cancel)?;
    }
    if secret || prefix.len() as u64 <= SMALL_FILE {
        return Ok(Source {
            secret,
            ..Source::bytes(prefix)
        });
    }
    let mut all = Cursor::new(prefix).chain(reader);
    Source::file(spool(&mut all, Spool::default(), cancel)?)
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

trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}
type InputFile = Box<dyn ReadSeek>;
enum Reader {
    Zip(zip::ZipArchive<InputFile>),
    Tar(InputFile),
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
            .context("No ZIP or tar header found")
    }

    pub fn empty_tar(&self) -> bool {
        self.prefix
            .get(..1024)
            .is_some_and(|b| b.iter().all(|n| *n == 0))
    }

    fn seekable(self, cancel: &dyn Fn() -> bool) -> Result<InputFile> {
        if matches!(self.input, Input::Empty) {
            Ok(Box::new(Cursor::new(self.prefix)))
        } else if self.secret {
            let mut all = vec![];
            self.write(&mut all, cancel)?;
            Ok(Box::new(Cursor::new(all)))
        } else {
            Ok(Box::new(BufReader::new(self.into_file(cancel)?)))
        }
    }

    fn list(
        self,
        kind: Kind,
        compare: bool,
        add: &mut dyn FnMut(&str, Item, u64) -> Result<()>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Reader> {
        // Then even the list of what is inside is encrypted.
        let flags = self
            .prefix
            .get(6..8)
            .filter(|_| self.prefix.starts_with(b"PK\x03\x04"));
        let masked = flags.is_some_and(|b| u16::from_le_bytes([b[0], b[1]]) & MASKED != 0);
        let mut input = self.seekable(cancel)?;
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

        let length = input.seek(SeekFrom::End(0))?;
        input.rewind()?;
        let mut tar = tar::Archive::new(&mut input);
        let mut buffer = vec![0; 65536];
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
                ensure!(
                    file.size() <= LIMIT,
                    "Tar entry exceeds the 1 GiB comparison limit"
                );
                let mut sum = crc32fast::Hasher::new();
                let mut n = 0;
                loop {
                    ensure!(!cancel(), "Cancelled");
                    let size = file.read(&mut buffer)?;
                    if size == 0 {
                        break;
                    }
                    n += size as u64;
                    sum.update(&buffer[..size]);
                }
                ensure!(n == item.size, "Truncated tar entry");
                item.checksum = Some(sum.finalize());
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
            dir.member("../odd.txt", side, LIMIT, &|| false)?
                .unwrap()
                .all()?,
            **want
        );
    }
    assert!(dir.member("before.txt", 1, LIMIT, &|| false)?.is_none());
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
        Ok(dir.member(name, side, LIMIT, &|| false)?.unwrap())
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
            assert!(source.secret && matches!(source.input, Input::Empty));
            let source = source.decompress(|| false)?;
            assert!(source.secret, "{name}");
        }
        // While an ordinary one this large does.
        let dir = open([None, Some(Source::bytes(inner))], &passwords)?;
        assert!(matches!(read(&dir, "large", 1)?.input, Input::File(..)));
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
