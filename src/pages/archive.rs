//! Archives are file views. A member name is only ever an index key.
//! Never join it onto the worktree, extract it, or follow a member link.
use super::{
    FileInfo, Input, SMALL_FILE, Source,
    compressed::{LIMIT, Limited},
    scratch,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    io::{BufReader, Cursor, Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex},
};

const MAX_FILES: usize = 100_000;
pub const MAX_DEPTH: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Item {
    pub size: u64,
    pub locked: bool,
    pub link: bool,
    pub executable: bool,
    checksum: u32,
}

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
    pub changed: Option<usize>,
    pub duplicates: bool,
    pub encrypted: bool,
    readers: [Option<Mutex<Reader>>; 2],
}

// Only the open file holds readers. A visit in Back/Forward carries
// names and list positions, never the open archives.
pub type Stack = Vec<Arc<Directory>>;

pub struct Listing {
    pub index: Arc<Directory>,
    pub visible: Option<Vec<usize>>,
    pub focus_search: bool,
}

impl Directory {
    pub fn listing(self: &Arc<Self>) -> Listing {
        Listing {
            index: self.clone(),
            visible: None,
            focus_search: false,
        }
    }

    pub fn member(
        &self,
        name: &str,
        side: usize,
        limit: u64,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Source>> {
        let Ok(at) = self
            .rows
            .binary_search_by(|row| row.name.as_ref().cmp(name))
        else {
            return Ok(None);
        };
        let row = &self.rows[at];
        let Some(info) = row.items[side] else {
            return Ok(None);
        };
        ensure!(!info.locked, "Encrypted ZIP entry");
        ensure!(info.size <= limit, "Entry exceeds the preview limit");
        let mut reader = self.readers[side].as_ref().unwrap().lock().unwrap();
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
        let mut files = BTreeMap::<Arc<str>, ([Option<Item>; 2], [u64; 2])>::new();
        let mut readers = [None, None];
        let mut duplicates = false;
        let mut kind = Kind::Tar;
        let mut names = 0usize;
        for (side, src) in sources.into_iter().enumerate() {
            let Some(source) = src else { continue };
            if compare && source.size == 0 {
                continue;
            }
            kind = source.archive_kind()?;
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
            let reader = source.list(kind, compare, &mut add, cancel).context(kind)?;
            duplicates |= matches!(&reader, Reader::Zip(zip) if zip.has_duplicate_names());
            readers[side] = Some(Mutex::new(reader));
        }
        let rows: Vec<_> = files
            .into_iter()
            .map(|(name, (items, positions))| Row {
                name,
                items,
                positions,
            })
            .collect();
        let changed = compare.then(|| rows.iter().filter(|r| r.change() != '=').count());
        Ok(Arc::new(Self {
            info,
            kind,
            encrypted: rows.iter().any(|r| r.change() == '?'),
            rows,
            changed,
            duplicates,
            readers,
        }))
    }
}

// Git pipes and compressed streams cannot seek to a ZIP's directory. Keep
// small inputs in memory and spill larger ones to an anonymous file. Use
// the same path for a selected member borrowed from the archive reader.
fn collect(reader: impl Read, cancel: &dyn Fn() -> bool) -> Result<Source> {
    let mut reader = Limited::new(reader);
    let mut buffer = super::compressed::sample(&mut reader, cancel)?;
    if buffer.len() as u64 <= SMALL_FILE {
        return Ok(Source::bytes(buffer));
    }
    let mut file = scratch()?;
    file.write_all(&buffer)?;
    let mut size = buffer.len() as u64;
    loop {
        ensure!(!cancel(), "Cancelled");
        let n = reader.read(&mut buffer[..65536])?;
        if n == 0 {
            break;
        }
        file.write_all(&buffer[..n])?;
        size += n as u64;
    }
    file.rewind()?;
    Source::from_input(Input::File(file, 0), size)
}

trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}
type InputFile = Box<dyn ReadSeek>;
enum Reader {
    Zip(zip::ZipArchive<InputFile>),
    Tar(InputFile),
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
        match &self.input {
            Input::File(file, _) => {
                let mut input = file.try_clone()?;
                input.rewind()?;
                Ok(Box::new(BufReader::new(input)))
            }
            Input::Empty => Ok(Box::new(Cursor::new(self.prefix))),
            _ => {
                let reader = Cursor::new(self.prefix).chain(self.input);
                collect(reader, cancel)?.seekable(cancel)
            }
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
            let zip = zip::ZipArchive::new(input)?;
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
    assert_eq!(info.format, super::Format::Archive);
    let dir = Directory::open(sources, info, &|| false)?;
    assert_eq!(dir.changed, Some(3));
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
