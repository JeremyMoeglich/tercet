//! What is on a disc image: ISO 9660 with the names of Rock Ridge or Joliet,
//! UDF, and the discs of a GameCube. Files are found in place and never copied.
use super::archive::{InputFile, Item};
use anyhow::{Context, Result, bail, ensure};
use encoding_rs::{SHIFT_JIS, UTF_16BE};
use std::collections::{HashMap, HashSet};

const SECTOR: u64 = 2048;
const GAMECUBE: [u8; 4] = [0xc2, 0x33, 0x9f, 0x3d];

/// Where it starts, unless it is a gap that reads as zeros, and how long it is.
pub type Piece = (Option<u64>, u64);

pub enum Content {
    Pieces(Vec<Piece>),
    Link(Vec<u8>),
}

type Add<'a> = &'a mut dyn FnMut(&str, Item, Content) -> Result<()>;

/// What to read, for as long as somebody wants to know.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub input: &'a InputFile,
    pub cancel: &'a dyn Fn() -> bool,
}

impl Image<'_> {
    fn bytes(&self, at: u64, len: u64) -> Result<Vec<u8>> {
        self.input.bytes(at, len, self.cancel)
    }
}

pub fn detect(bytes: &[u8]) -> bool {
    bytes.get(0x1c..0x20) == Some(&GAMECUBE)
        || matches!(bytes.get(0x8001..0x8006), Some(b"CD001" | b"BEA01"))
}

pub fn list(image: Image, add: Add) -> Result<()> {
    if image.bytes(0x1c, 4)? == GAMECUBE {
        return gamecube(image, add);
    }
    // A disc with both can have only a note in ISO 9660 that it needs UDF.
    let mut volumes = [None, None];
    for sector in 16.. {
        let volume = image.bytes(sector * SECTOR, SECTOR)?;
        match (&volume[1..6], volume[0]) {
            (b"NSR02" | b"NSR03", _) => return udf(image, add),
            (b"CD001", 1) => volumes[0] = volumes[0].take().or(Some(volume)),
            (b"CD001", 2) if matches!(&volume[88..91], b"%/@" | b"%/C" | b"%/E") => {
                volumes[1] = Some(volume);
            }
            (b"CD001" | b"BEA01" | b"TEA01" | b"BOOT2", _) => (),
            _ => break,
        }
    }
    iso(image, volumes, add)
}

fn le16(data: &[u8], at: usize) -> Result<u16> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u16::from_le_bytes(*bytes.context("A record is too short")?))
}

fn le32(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u32::from_le_bytes(*bytes.context("A record is too short")?))
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    Ok(le32(data, at)?.swap_bytes())
}

// What follows the last piece without a gap belongs to it.
fn append(pieces: &mut Vec<Piece>, at: Option<u64>, len: u64) {
    match pieces.last_mut() {
        Some((start, size)) if start.map(|start| start + *size) == at => *size += len,
        _ if len == 0 => (),
        _ => pieces.push((at, len)),
    }
}

fn size(pieces: &[Piece]) -> u64 {
    pieces.iter().map(|piece| piece.1).sum()
}

// ISO 9660

fn iso(image: Image, [primary, joliet]: [Option<Vec<u8>>; 2], add: Add) -> Result<()> {
    let primary = primary.context("It has no primary volume")?;
    let block = u64::from(le16(&primary, 128)?);
    ensure!(block.is_power_of_two(), "Blocks of {block} bytes");
    let start = |record: &[u8]| -> Result<u64> {
        Ok((u64::from(le32(record, 2)?) + u64::from(record[1])) * block)
    };
    // The first record of the first folder tells how the others are extended.
    let root = image.bytes(start(&primary[156..190])?, SECTOR)?;
    let extra = root.get(34..root[0].into()).unwrap_or_default();
    let rock = extra.starts_with(b"SP").then(|| usize::from(extra[6]));
    let joliet = joliet.filter(|_| rock.is_none());
    let record = &joliet.as_ref().unwrap_or(&primary)[156..190];
    let mut folders = vec![(String::new(), start(record)?, le32(record, 10)?)];
    let mut seen = HashSet::new();
    while let Some((folder, at, len)) = folders.pop() {
        if !seen.insert(at) {
            continue;
        }
        let mut pieces = vec![];
        for sector in 0..u64::from(len).div_ceil(SECTOR) {
            let data = image.bytes(at + sector * SECTOR, SECTOR)?;
            let mut rest = &data[..];
            // No record goes on in the next sector.
            while let Some(&len @ 1..) = rest.first() {
                let record = rest.split_off(..len.into());
                let record = record.context("A folder is damaged")?;
                let name = 33 + usize::from(*record.get(32).context("A folder is damaged")?);
                let (name, extra) = (record.get(33..name), record.get(name + name % 2..));
                let name = name.context("A folder is damaged")?;
                // The folder itself and the one around it.
                if matches!(name, [0] | [1]) {
                    continue;
                }
                let flags = record[25];
                ensure!(record[26] == 0, "Its files are interleaved");
                let (start, size) = (start(record)?, le32(record, 10)?);
                let extra = match rock {
                    Some(skip) => {
                        let extra = extra.and_then(|extra| extra.get(skip..));
                        Extra::read(image, extra.unwrap_or_default(), block)?
                    }
                    None => Extra::default(),
                };
                let name = match &extra.name {
                    Some(name) => crate::files::git_paths(name)?.into_owned(),
                    None => {
                        let name = match joliet {
                            Some(_) => UTF_16BE.decode_without_bom_handling(name).0,
                            None => String::from_utf8_lossy(name),
                        };
                        let name = name.rsplit_once(';').map_or(&*name, |(name, _)| name);
                        name.strip_suffix('.').unwrap_or(name).to_owned()
                    }
                };
                let path = folder.clone() + &name;
                if let Some(child) = extra.child {
                    // Folders too deep for the format are kept elsewhere.
                    let at = u64::from(child) * block;
                    let len = le32(&image.bytes(at, 34)?, 10)?;
                    folders.push((path + "/", at, len));
                } else if flags & 2 != 0 {
                    if !extra.moved {
                        folders.push((path + "/", start, size));
                    }
                } else if let Some(target) = extra.link {
                    let item = Item {
                        size: target.len() as u64,
                        link: true,
                        ..Item::default()
                    };
                    add(&path, item, Content::Link(target))?;
                } else if flags & 4 == 0 {
                    append(&mut pieces, Some(start), size.into());
                    // More of a file over 4 GiB follows.
                    if flags & 0x80 == 0 {
                        let pieces = std::mem::take(&mut pieces);
                        let item = Item {
                            size: self::size(&pieces),
                            executable: extra.mode & 0o111 != 0,
                            ..Item::default()
                        };
                        add(&path, item, Content::Pieces(pieces))?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// What Rock Ridge says about a file.
#[derive(Default)]
struct Extra {
    name: Option<Vec<u8>>,
    link: Option<Vec<u8>>,
    mode: u32,
    child: Option<u32>,
    moved: bool,
}

impl Extra {
    fn read(image: Image, area: &[u8], block: u64) -> Result<Self> {
        let mut extra = Self::default();
        let mut area = area.to_vec();
        // Whether the last part of a link goes on.
        let mut open = true;
        for _ in 0..256 {
            let mut next = None;
            let mut rest = &area[..];
            while let [a, b, len, _, ..] = *rest {
                let field = rest.split_off(..usize::from(len).max(4));
                let field = field.context("A Rock Ridge record is too short")?;
                match &[a, b] {
                    b"CE" => next = Some((le32(field, 4)?, le32(field, 12)?, le32(field, 20)?)),
                    b"NM" => {
                        let name = field.get(5..).unwrap_or_default();
                        extra.name.get_or_insert_default().extend(name);
                    }
                    b"PX" => extra.mode = le32(field, 4)?,
                    b"CL" => extra.child = Some(le32(field, 4)?),
                    b"RE" => extra.moved = true,
                    b"SL" => {
                        let link = extra.link.get_or_insert_default();
                        let mut parts = field.get(5..).unwrap_or_default();
                        while let [flags, len, ..] = *parts {
                            let part = parts.split_off(..2 + usize::from(len));
                            let part = &part.context("A Rock Ridge link is too short")?[2..];
                            if !open && !link.ends_with(b"/") {
                                link.push(b'/');
                            }
                            link.extend(match flags & 0xe {
                                2 => &b"."[..],
                                4 => b"..",
                                8 => b"/",
                                _ => part,
                            });
                            open = flags & 1 != 0;
                        }
                    }
                    b"ST" => break,
                    _ => (),
                }
            }
            let Some((at, skip, len)) = next else {
                return Ok(extra);
            };
            area = image.bytes(u64::from(at) * block + u64::from(skip), len.into())?;
        }
        bail!("Its Rock Ridge records never end")
    }
}

// UDF

struct Udf<'a> {
    image: Image<'a>,
    // By the number that addresses use.
    partitions: Vec<u64>,
}

/// A file or folder and its contents.
struct Node {
    kind: u8,
    pieces: Vec<Piece>,
}

fn udf(image: Image, add: Add) -> Result<()> {
    let anchor = image.bytes(256 * SECTOR, SECTOR)?;
    ensure!(le16(&anchor, 0)? == 2, "UDF has no anchor at sector 256");
    let (len, start) = (le32(&anchor, 16)?, le32(&anchor, 20)?);
    let mut starts = HashMap::new();
    let mut volume = None;
    for sector in 0..u64::from(len) / SECTOR {
        let data = image.bytes((u64::from(start) + sector) * SECTOR, SECTOR)?;
        match le16(&data, 0)? {
            5 => {
                starts.insert(le16(&data, 22)?, u64::from(le32(&data, 188)?));
            }
            6 => volume = Some(data),
            8 => break,
            _ => (),
        }
    }
    let volume = volume.context("UDF has no volume")?;
    let block = le32(&volume, 212)?;
    ensure!(
        u64::from(block) == SECTOR,
        "UDF has blocks of {block} bytes"
    );
    let mut partitions = vec![];
    let mut maps = &volume[440..];
    for _ in 0..le32(&volume, 268)? {
        let len = *maps.get(1).context("UDF has a damaged partition map")?;
        let map = maps.split_off(..len.into());
        let map = map.context("UDF has a damaged partition map")?;
        if map.first() != Some(&1) {
            let name = map.get(5..28).unwrap_or_default();
            let name = String::from_utf8_lossy(name);
            bail!("{} isn’t supported", name.trim_matches(['\0', '*']));
        }
        let start = starts.get(&le16(map, 4)?);
        partitions.push(*start.context("UDF lacks a partition")?);
    }
    let udf = Udf { image, partitions };
    let set = image.bytes(udf.place(le32(&volume, 252)?, le16(&volume, 256)?)?, SECTOR)?;
    ensure!(le16(&set, 0)? == 256, "UDF has no file set");
    let mut folders = vec![(String::new(), le32(&set, 404)?, le16(&set, 408)?)];
    let mut seen = HashSet::new();
    while let Some((folder, at, partition)) = folders.pop() {
        if !seen.insert((at, partition)) {
            continue;
        }
        let node = udf.node(at, partition)?;
        let mut data = vec![];
        for (at, len) in node.pieces {
            data.extend(image.bytes(at.context("A folder is damaged")?, len)?);
        }
        let mut rest = &data[..];
        while !rest.is_empty() {
            ensure!(le16(rest, 0)? == 257, "A folder is damaged");
            let (flags, len) = (rest[18], usize::from(rest[19]));
            let (at, partition) = (le32(rest, 24)?, le16(rest, 28)?);
            let name = 38 + usize::from(le16(rest, 36)?);
            let entry = rest.split_off(..(name + len).next_multiple_of(4));
            let name = &entry.context("A folder is damaged")?[name..][..len];
            // Deleted, or the folder around it.
            if flags & 0xc != 0 {
                continue;
            }
            let path = folder.clone() + &compressed_unicode(name);
            if flags & 2 != 0 {
                folders.push((path + "/", at, partition));
                continue;
            }
            let Node { kind, pieces } = udf.node(at, partition)?;
            let mut item = Item {
                size: size(&pieces),
                ..Item::default()
            };
            let content = if kind == 12 {
                let mut target = vec![];
                for (at, len) in pieces {
                    target.extend(image.bytes(at.context("A link is damaged")?, len)?);
                }
                let target = target_of(&target)?;
                item.link = true;
                item.size = target.len() as u64;
                Content::Link(target)
            } else {
                Content::Pieces(pieces)
            };
            add(&path, item, content)?;
        }
    }
    Ok(())
}

impl Udf<'_> {
    fn place(&self, block: u32, partition: u16) -> Result<u64> {
        let start = self.partitions.get(usize::from(partition));
        Ok((start.context("UDF lacks a partition")? + u64::from(block)) * SECTOR)
    }

    fn node(&self, block: u32, partition: u16) -> Result<Node> {
        let place = self.place(block, partition)?;
        let data = self.image.bytes(place, SECTOR)?;
        let fixed = match le16(&data, 0)? {
            261 => 176,
            266 => 216,
            tag => bail!("UDF has a record of kind {tag} instead of a file"),
        };
        let len = u64::from(le32(&data, 56)?) | u64::from(le32(&data, 60)?) << 32;
        let start = fixed + le32(&data, fixed - 8)? as usize;
        let used = le32(&data, fixed - 4)? as usize;
        let mut list = data.get(start..).and_then(|rest| rest.get(..used));
        let mut pieces = vec![];
        let long = match data[34] & 7 {
            0 => false,
            1 => true,
            3 => {
                append(&mut pieces, Some(place + start as u64), len);
                list = None;
                false
            }
            kind => bail!("UDF has a file with addresses of kind {kind}"),
        };
        let mut list = list.unwrap_or_default().to_vec();
        let mut lists = HashSet::new();
        let mut left = len;
        'lists: loop {
            for entry in list.chunks_exact(if long { 16 } else { 8 }) {
                let (size, block) = (le32(entry, 0)?, le32(entry, 4)?);
                let (kind, size) = (size >> 30, u64::from(size & ((1 << 30) - 1)));
                let partition = if long { le16(entry, 8)? } else { partition };
                if size == 0 {
                    break;
                }
                let place = match kind {
                    1 | 2 => None,
                    _ => Some(self.place(block, partition)?),
                };
                if let (3, Some(place)) = (kind, place) {
                    ensure!(lists.insert(place), "UDF has a file that never ends");
                    let more = self.image.bytes(place, size)?;
                    ensure!(le16(&more, 0)? == 258, "UDF has a damaged file");
                    let used = le32(&more, 20)? as usize;
                    let more = more.get(24..).and_then(|rest| rest.get(..used));
                    list = more.context("UDF has a damaged file")?.to_vec();
                    continue 'lists;
                }
                append(&mut pieces, place, size.min(left));
                left -= size.min(left);
            }
            break;
        }
        ensure!(size(&pieces) == len, "UDF has a file without an end");
        Ok(Node {
            kind: data[27],
            pieces,
        })
    }
}

fn compressed_unicode(name: &[u8]) -> String {
    match name {
        [16, name @ ..] => UTF_16BE.decode_without_bom_handling(name).0.into_owned(),
        [_, name @ ..] => name.iter().map(|&b| char::from(b)).collect(),
        [] => String::new(),
    }
}

fn target_of(mut parts: &[u8]) -> Result<Vec<u8>> {
    let mut target = String::new();
    while let [kind, len, ..] = *parts {
        let part = parts.split_off(..4 + usize::from(len));
        let part = &part.context("A link is damaged")?[4..];
        if !target.is_empty() && !target.ends_with('/') {
            target.push('/');
        }
        match kind {
            1 | 2 => target.push('/'),
            3 => target.push_str(".."),
            4 => target.push('.'),
            _ => target.push_str(&compressed_unicode(part)),
        }
    }
    Ok(target.into_bytes())
}

// GameCube

fn gamecube(image: Image, add: Add) -> Result<()> {
    let header = image.bytes(0, 0x440)?;
    let (program, table) = (be32(&header, 0x420)?, be32(&header, 0x424)?);
    let table_size = be32(&header, 0x428)?;
    let loader = image.bytes(0x2440, 0x20)?;
    let loader = 0x20 + u64::from(be32(&loader, 0x14)?) + u64::from(be32(&loader, 0x18)?);
    // Eighteen sections, each with its place and its size.
    let sections = image.bytes(program.into(), 0x100)?;
    let mut end = 0x100;
    for i in 0..18 {
        let (at, size) = (be32(&sections, 4 * i)?, be32(&sections, 0x90 + 4 * i)?);
        end = end.max(u64::from(at) + u64::from(size));
    }
    let mut file = |name: &str, at: u64, size: u64| {
        let item = Item {
            size,
            ..Item::default()
        };
        add(name, item, Content::Pieces(vec![(Some(at), size)]))
    };
    // Other programs call them the same.
    for (name, at, size) in [
        ("sys/boot.bin", 0, 0x440),
        ("sys/bi2.bin", 0x440, 0x2000),
        ("sys/apploader.img", 0x2440, loader),
        ("sys/main.dol", program.into(), end),
        ("sys/fst.bin", table.into(), table_size.into()),
    ] {
        file(name, at, size)?;
    }
    let table = image.bytes(table.into(), table_size.into())?;
    let count = be32(&table, 8)? as usize;
    let (entries, names) = (count.checked_mul(12))
        .and_then(|len| table.split_at_checked(len))
        .context("The list of files is damaged")?;
    // The folders around an entry and where each of them ends.
    let mut folders = vec![("files/".to_owned(), count)];
    for (i, entry) in entries.as_chunks::<12>().0.iter().enumerate().skip(1) {
        while folders.pop_if(|(_, end)| *end <= i).is_some() {}
        let name = names.get((be32(entry, 0)? & 0xff_ffff) as usize..);
        let name = name.context("The list of files is damaged")?;
        let name = name.split(|&b| b == 0).next().unwrap_or_default();
        let name = match std::str::from_utf8(name) {
            Ok(name) => name.into(),
            Err(_) => SHIFT_JIS.decode_without_bom_handling(name).0,
        };
        let folder = folders.last().context("The list of files is damaged")?;
        let path = format!("{}{name}", folder.0);
        let (at, size) = (be32(entry, 4)?, be32(entry, 8)?);
        match entry[0] {
            0 => file(&path, at.into(), size.into())?,
            _ => folders.push((path + "/", size as usize)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::{
        Source,
        archive::{Directory, Kind},
    };

    fn open(data: &[u8]) -> Result<Vec<String>> {
        let sources = [None, Some(Source::bytes(data.to_vec()))];
        let none = Default::default();
        let dir = Directory::open(sources, Default::default(), &none, &|| false)?;
        assert_eq!(dir.kind, Kind::Disc);
        let mut files = vec![];
        for row in &dir.rows {
            let item = row.items[1].unwrap();
            let mut source = dir.member(&row.name, 1, &|| false)?.unwrap();
            let text = String::from_utf8(source.all()?)?;
            let sign = match item {
                Item { link: true, .. } => '>',
                Item {
                    executable: true, ..
                } => '*',
                _ => ':',
            };
            assert_eq!(item.size, text.len() as u64);
            files.push(format!("{}{sign}{}", row.name, text.trim_end()));
        }
        Ok(files)
    }

    #[test]
    fn a_disc_is_read_by_the_best_list_it_has() -> Result<()> {
        // genisoimage -R -J -udf
        let mut disc = zstd::decode_all(&include_bytes!("disc.iso.zst")[..])?;
        let files = [
            "Grüße, ein langer Name.txt:hello",
            "a/b/c/d/e/f/g/h/i/deep file.txt:deep",
            "link>../a/b",
            "run.sh:#!/bin/sh",
        ];
        assert_eq!(open(&disc)?, files);
        let mut hide = |what: &[u8]| {
            let at = disc.windows(what.len()).position(|w| w == what).unwrap();
            disc[at] = b'-';
            open(&disc)
        };
        // Rock Ridge also knows what can be executed.
        let rock = hide(b"NSR02")?;
        assert_eq!(rock[..3], files[..3]);
        assert_eq!(rock[3], "run.sh*#!/bin/sh");
        // Joliet has no links.
        let joliet = hide(b"SP\x07\x01\xbe\xef")?;
        assert_eq!(joliet, [files[0], files[1], "link:", files[3]]);
        let plain = hide(b"%/E")?;
        assert!(plain.contains(&"RUN.SH:#!/bin/sh".into()), "{plain:?}");
        disc.truncate(200 * SECTOR as usize);
        assert!(open(&disc).is_err());
        Ok(())
    }

    #[test]
    fn a_gamecube_disc_has_folders_within_folders() -> Result<()> {
        let mut disc = vec![b'.'; 0x3000];
        let mut put = |at: usize, data: &[u8]| disc[at..at + data.len()].copy_from_slice(data);
        let numbers =
            |numbers: &[u32]| -> Vec<u8> { numbers.iter().flat_map(|n| n.to_be_bytes()).collect() };
        put(0x1c, &GAMECUBE);
        put(0x2440, &[b' '; 0x20]);
        put(0x2440 + 0x14, &numbers(&[0, 0]));
        put(0x2600, &[0; 0x100]);
        put(0x2f00, b"onetwothree");
        let folder = 1 << 24;
        let list = [
            numbers(&[folder, 0, 6]),
            numbers(&[folder, 0, 4]),
            numbers(&[folder | 2, 1, 4]),
            numbers(&[4, 0x2f00, 3]),
            numbers(&[6, 0x2f03, 3]),
            numbers(&[8, 0x2f06, 5]),
            b"a\0b\0c\0d\0\x83\x5c\0".to_vec(),
        ]
        .concat();
        put(0x2800, &list);
        put(0x420, &numbers(&[0x2600, 0x2800, list.len() as u32]));
        let input = [None, Some(Source::bytes(disc))];
        let none = Default::default();
        let dir = Directory::open(input, Default::default(), &none, &|| false)?;
        let read = |name: &str| dir.member(name, 1, &|| false)?.context("Missing")?.all();
        assert_eq!(read("files/a/b/c")?, b"one");
        assert_eq!(read("files/d")?, b"two");
        assert_eq!(read("files/ソ")?, b"three");
        assert_eq!(read("sys/main.dol")?, [0; 0x100]);
        assert_eq!(dir.rows.len(), 8);
        Ok(())
    }
}
