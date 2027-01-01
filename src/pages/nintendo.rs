//! Files that Nintendo's own tools made for the games of many studios: the disc
//! of a GameCube and RARC, the archive most of its games use.
use super::{
    archive::Item,
    disc::{Add, Content, Image},
};
use anyhow::{Context, Result};
use encoding_rs::SHIFT_JIS;
use std::{borrow::Cow, collections::HashSet};

const GAMECUBE: [u8; 4] = [0xc2, 0x33, 0x9f, 0x3d];
// Where the program that loads a game starts.
const LOADER: usize = 0x2440;

/// Its header can also be a file of its own.
pub fn disc(bytes: &[u8]) -> bool {
    bytes.get(0x1c..0x20) == Some(&GAMECUBE) && bytes.len() > LOADER
}

/// The size of its header is always the same.
pub fn rarc(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RARC") && bytes.get(8..12) == Some(&[0, 0, 0, 0x20])
}

fn be16(data: &[u8], at: usize) -> Result<u16> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u16::from_be_bytes(*bytes.context("A record is too short")?))
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..).and_then(<[u8]>::first_chunk);
    Ok(u32::from_be_bytes(*bytes.context("A record is too short")?))
}

// A name ends with a zero byte.
fn text(names: &[u8], at: usize) -> Result<Cow<'_, str>> {
    let name = names.get(at..).context("The list of files is damaged")?;
    let name = name.split(|&b| b == 0).next().unwrap_or_default();
    Ok(match std::str::from_utf8(name) {
        Ok(name) => name.into(),
        Err(_) => SHIFT_JIS.decode_without_bom_handling(name).0,
    })
}

/// The files of a GameCube disc.
pub fn gamecube(image: Image, add: Add) -> Result<()> {
    let header = image.bytes(0, 0x440)?;
    let (program, table) = (be32(&header, 0x420)?, be32(&header, 0x424)?);
    let table_size = be32(&header, 0x428)?;
    let loader = image.bytes(LOADER as u64, 0x20)?;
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
        ("sys/apploader.img", LOADER as u64, loader),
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
        let name = text(names, (be32(entry, 0)? & 0xff_ffff) as usize)?;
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

/// A folder is a range of entries, some of which are folders in turn.
pub fn archive(image: Image, add: Add) -> Result<()> {
    // All places count from behind the header.
    const HEADER: u64 = 0x20;
    let header = image.bytes(0, 2 * HEADER)?;
    let data = HEADER + u64::from(be32(&header, 12)?);
    let read = |at: usize, size: u64| image.bytes(HEADER + u64::from(be32(&header, at)?), size);
    let folders = read(0x24, 16 * u64::from(be32(&header, 0x20)?))?;
    let entries = read(0x2c, 20 * u64::from(be32(&header, 0x28)?))?;
    let names = read(0x34, be32(&header, 0x30)?.into())?;
    let mut open = vec![(String::new(), 0)];
    let mut seen = HashSet::new();
    while let Some((path, folder)) = open.pop() {
        if !seen.insert(folder) {
            continue;
        }
        let folder = folders.get(16 * folder as usize..);
        let folder = folder.context("The list of files is damaged")?;
        let first = be32(folder, 12)? as usize;
        for i in first..first + usize::from(be16(folder, 10)?) {
            let entry = entries.get(20 * i..);
            let entry = entry.context("The list of files is damaged")?;
            let kind = be32(entry, 4)?;
            let name = text(&names, (kind & 0xff_ffff) as usize)?;
            let (at, size) = (be32(entry, 8)?, be32(entry, 12)?);
            if kind >> 24 & 2 == 0 {
                let item = Item {
                    size: size.into(),
                    ..Item::default()
                };
                let piece = (Some(data + u64::from(at)), item.size);
                add(&format!("{path}{name}"), item, Content::Pieces(vec![piece]))?;
            } else if !matches!(&*name, "." | "..") {
                open.push((format!("{path}{name}/"), at));
            }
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
    use std::sync::Arc;

    fn open(data: Vec<u8>) -> Result<Arc<Directory>> {
        let input = [None, Some(Source::bytes(data))];
        Directory::open(input, Default::default(), &Default::default(), &|| false)
    }

    fn read(dir: &Directory, name: &str) -> Result<Vec<u8>> {
        dir.member(name, 1, &|| false)?.context("Missing")?.all()
    }

    fn numbers(numbers: &[u32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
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
        assert!(!super::disc(&disc[..0x440]));
        let dir = open(disc)?;
        let read = |name| read(&dir, name);
        assert_eq!(read("files/a/b/c")?, b"one");
        assert_eq!(read("files/d")?, b"two");
        assert_eq!(read("files/ソ")?, b"three");
        assert_eq!(read("sys/main.dol")?, [0; 0x100]);
        assert_eq!(dir.rows.len(), 8);
        Ok(())
    }

    #[test]
    fn an_archive_has_folders_that_lead_to_each_other() -> Result<()> {
        // Two folders with their parents, as every writer lists them.
        let mut names = b".\0..\0root\0sub\0a\0b".to_vec();
        names.resize(32, 0);
        let (file, folder) = (0x11 << 24, 2 << 24);
        let data = [
            b"RARC".to_vec(),
            numbers(&[0x114, 0x20, 0xec, 8, 0, 0, 0]),
            numbers(&[2, 0x20, 7, 0x40, 32, 0xcc, 0, 0]),
            b"ROOT".to_vec(),
            numbers(&[5, 4, 0]),
            b"SUB ".to_vec(),
            numbers(&[10, 3, 4]),
            [
                [0, file | 14, 0, 3, 0],
                [u32::MAX, folder | 10, 1, 16, 0],
                [u32::MAX, folder, 0, 16, 0],
                [u32::MAX, folder | 2, u32::MAX, 16, 0],
                [1, file | 16, 3, 5, 0],
                [u32::MAX, folder, 1, 16, 0],
                [u32::MAX, folder | 2, 0, 16, 0],
            ]
            .iter()
            .flat_map(|entry| numbers(entry))
            .collect(),
            names,
            b"onethree".to_vec(),
        ];
        let data = data.concat();
        assert!(rarc(&data));
        let dir = open(data)?;
        assert_eq!(dir.kind, Kind::Rarc);
        assert_eq!(dir.rows.len(), 2);
        assert_eq!(read(&dir, "a")?, b"one");
        assert_eq!(read(&dir, "sub/b")?, b"three");
        Ok(())
    }
}
