//! Archives are file views. A member name is only ever an index key.
//! Never join it onto the worktree, extract it, or follow a member link.
use super::{
    Input, SMALL_FILE, Source,
    compressed::{LIMIT, Limited},
    source::spool,
};
use crate::{document::Side, format::FileInfo, keys::ListKeys, work::Work};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{BufReader, Cursor, Read, Seek, SeekFrom},
    sync::{Arc, Mutex, PoisonError},
};

const MAX_FILES: usize = 100_000;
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

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub size: u64,
    pub locked: bool,
    pub link: bool,
    pub executable: bool,
    checksum: u32,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Row {
    pub name: Arc<str>,
    pub items: [Option<Item>; 2],
    positions: [u64; 2],
}
impl Row {
    pub fn change(&self) -> char {
        match self.items {
            [Some(a), Some(b)] if a.locked || b.locked => '?',
            [Some(a), Some(b)] if a == b => '=',
            [Some(_), Some(_)] => 'M',
            [Some(_), None] => 'D',
            _ => 'A',
        }
    }
}
pub struct Directory {
    pub info: FileInfo,
    pub kind: Kind,
    pub rows: Vec<Row>,
    pub changes: Option<Vec<usize>>,
    pub duplicates: bool,
    pub encrypted: bool,
    roots: Option<[String; 2]>,
    readers: [Option<Mutex<Reader>>; 2],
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
        ensure!(!info.locked, "Encrypted ZIP entry");
        ensure!(info.size <= limit, "Entry exceeds the preview limit");
        // Every member is found anew, also after one that made a decoder panic.
        let reader = self.readers[side].as_ref().unwrap();
        let mut reader = reader.lock().unwrap_or_else(PoisonError::into_inner);
        let pos = row.positions[side];
        let source = match &mut *reader {
            Reader::Zip(zip) => collect(zip.by_index(pos as usize)?.take(info.size + 1), cancel)?,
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
                            collect(file, cancel)?
                        });
                    }
                }
                found.context("Archive changed")?
            }
            Reader::Tar(input) => {
                input.seek(SeekFrom::Start(pos))?;
                collect(input.take(info.size), cancel)?
            }
        };
        ensure!(source.size == info.size, "Truncated archive entry");
        Ok(Some(source))
    }

    pub fn open(
        sources: [Option<Source>; 2],
        info: FileInfo,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Arc<Self>> {
        let compare = sources.iter().all(Option::is_some);
        let mut files = Members::new();
        let mut readers = [None, None];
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
                    names <= 32 << 20 && name.len() <= 65536,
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
        let changes = compare.then(|| {
            rows.iter()
                .enumerate()
                .filter_map(|(i, r)| (r.change() != '=').then_some(i))
                .collect()
        });
        Ok(Arc::new(Self {
            info,
            kind,
            encrypted: rows.iter().any(|r| r.change() == '?'),
            rows,
            changes,
            duplicates,
            roots,
            readers,
        }))
    }
}

// Members borrow their container, so detach the bytes before releasing
// the reader. A large member goes straight into an anonymous file.
fn collect(reader: impl Read, cancel: &dyn Fn() -> bool) -> Result<Source> {
    let mut reader = Limited::new(reader);
    let mut prefix = vec![];
    super::compressed::sample(&mut reader, &mut prefix, cancel)?;
    if prefix.len() as u64 <= SMALL_FILE {
        return Ok(Source::bytes(prefix));
    }
    let file = spool(&mut Cursor::new(prefix).chain(reader), cancel)?;
    let size = file.metadata()?.len();
    Source::from_input(Input::File(file, 0), size)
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
        let mut input = self.seekable(cancel)?;
        if kind == Kind::Zip {
            let zip = unzip(input)?;
            ensure!(
                zip.len() <= MAX_FILES,
                "More than {MAX_FILES} entries in archive"
            );
            for i in 0..zip.len() {
                ensure!(!cancel(), "Cancelled");
                let f = zip.by_index_data(i)?;
                if !f.is_dir() {
                    add(
                        &f.name()?,
                        Item {
                            size: f.size(),
                            checksum: f.crc32(),
                            locked: f.encrypted(),
                            link: f.is_symlink(),
                            executable: f.unix_mode().is_some_and(|mode| mode & 0o111 != 0),
                        },
                        i as u64,
                    )?;
                }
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
                item.checksum = crc32fast::hash(&target);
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
                item.checksum = sum.finalize();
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
    let dir = Directory::open(sources, info, &|| false)?;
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
