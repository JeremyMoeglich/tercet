//! Some records of a file, or all of them in another order. Both can be too
//! many for memory, so only where they start is kept, and that in a spool. An
//! order is made up of sorted parts, which go there too if there is more than
//! one.
use super::order::{Key, compare_bytes};
use crate::pages::{Spool, Store};
use anyhow::{Result, ensure};
use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    io::{self, BufReader, BufWriter, Read, Write},
    ops::Range,
};

/// How much is sorted at a time.
const PART: usize = if cfg!(test) { 64 << 10 } else { 256 << 20 };
const STEP: usize = 8 << 10;

pub struct Chosen {
    offsets: Store,
    pub len: usize,
    /// They are in the order of the file.
    filed: bool,
}

impl Chosen {
    /// Where these start, as far as there are as many.
    pub fn get(&self, rows: Range<usize>) -> io::Result<Vec<u64>> {
        let rows = rows.start.min(self.len)..rows.end.min(self.len);
        let mut bytes = vec![0; rows.len() * 8];
        self.offsets.read(&mut bytes, rows.start as u64 * 8)?;
        let (offsets, _) = bytes.as_chunks();
        Ok(offsets.iter().map(|b| u64::from_le_bytes(*b)).collect())
    }

    fn each(&self, mut visit: impl FnMut(usize, u64) -> Result<()>) -> Result<()> {
        for start in (0..self.len).step_by(STEP) {
            let offsets = self.get(start..start + STEP)?;
            (start..)
                .zip(offsets)
                .try_for_each(|(i, at)| visit(i, at))?;
        }
        Ok(())
    }

    /// Tell the row of each of these places, which are in the order of the file.
    pub fn find(
        &self,
        places: &[(u64, u32)],
        cancel: &dyn Fn() -> bool,
        found: &mut dyn FnMut(usize, usize),
    ) -> Result<()> {
        self.each(|row, offset| {
            ensure!(!row.is_multiple_of(STEP) || !cancel(), "Cancelled");
            let from = places.partition_point(|(at, _)| *at < offset);
            let here = places[from..].iter().take_while(|(at, _)| *at == offset);
            here.for_each(|(_, col)| found(row, *col as usize));
            Ok(())
        })
    }

    /// Which of them starts here.
    pub fn position(&self, offset: u64) -> io::Result<Option<usize>> {
        if self.filed {
            let mut rows = 0..self.len;
            while !rows.is_empty() {
                let middle = rows.start + rows.len() / 2;
                match self.get(middle..middle + 1)?[0].cmp(&offset) {
                    Ordering::Less => rows.start = middle + 1,
                    Ordering::Equal => return Ok(Some(middle)),
                    Ordering::Greater => rows.end = middle,
                }
            }
            return Ok(None);
        }
        for start in (0..self.len).step_by(STEP) {
            let offsets = self.get(start..start + STEP)?;
            if let Some(i) = offsets.iter().position(|at| *at == offset) {
                return Ok(Some(start + i));
            }
        }
        Ok(None)
    }
}

/// Takes the records in the order of the file.
pub struct Chooser {
    out: BufWriter<Spool>,
    len: usize,
    sorter: Option<Sorter>,
}

impl Chooser {
    /// What was encrypted stays in memory, even if it takes more than that.
    pub fn new(descending: Option<bool>, secret: bool) -> Self {
        Self {
            out: BufWriter::new(spool(secret)),
            len: 0,
            sorter: descending.map(|descending| Sorter {
                descending,
                secret,
                ..Default::default()
            }),
        }
    }

    /// Those without a key come before all others.
    pub fn push(&mut self, offset: u64, key: Option<&Key>) -> Result<()> {
        self.len += 1;
        match (&mut self.sorter, key) {
            (Some(sorter), Some(key)) => sorter.push(offset, key),
            _ => Ok(self.out.write_all(&offset.to_le_bytes())?),
        }
    }

    pub fn finish(mut self, cancel: &dyn Fn() -> bool) -> Result<Chosen> {
        let filed = self.sorter.is_none();
        if let Some(sorter) = self.sorter {
            sorter.finish(&mut self.out, cancel)?;
        }
        Ok(Chosen {
            offsets: self.out.into_inner()?.reader(),
            len: self.len,
            filed,
        })
    }
}

struct Entry {
    key: Range<usize>,
    offset: u64,
}

fn spool(secret: bool) -> Spool {
    if secret {
        Spool::secret()
    } else {
        Spool::default()
    }
}

#[derive(Default)]
struct Sorter {
    descending: bool,
    secret: bool,
    keys: Vec<u8>,
    entries: Vec<Entry>,
    /// Sorted parts, one after the other.
    parts: Vec<Range<u64>>,
    spool: Option<BufWriter<Spool>>,
    written: u64,
}

impl Sorter {
    fn push(&mut self, offset: u64, key: &Key) -> Result<()> {
        let start = self.keys.len();
        key.write(&mut self.keys);
        let key = start..self.keys.len();
        self.entries.push(Entry { key, offset });
        if self.keys.len() + self.entries.len() * size_of::<Entry>() > PART {
            self.part()?;
        }
        Ok(())
    }

    fn sort(&mut self) {
        let (keys, descending) = (&self.keys, self.descending);
        self.entries.sort_unstable_by(|a, b| {
            let keys = [a, b].map(|entry| &keys[entry.key.clone()]);
            compare_bytes(keys[0], keys[1], descending).then(a.offset.cmp(&b.offset))
        });
    }

    fn part(&mut self) -> Result<()> {
        self.sort();
        let out = (self.spool).get_or_insert_with(|| BufWriter::new(spool(self.secret)));
        let start = self.written;
        for Entry { key, offset } in self.entries.drain(..) {
            out.write_all(&(key.len() as u64).to_le_bytes())?;
            out.write_all(&offset.to_le_bytes())?;
            self.written += 16 + key.len() as u64;
            out.write_all(&self.keys[key])?;
        }
        self.keys.clear();
        self.parts.push(start..self.written);
        Ok(())
    }

    fn finish(mut self, out: &mut impl Write, cancel: &dyn Fn() -> bool) -> Result<()> {
        if self.parts.is_empty() {
            self.sort();
            for entry in self.entries {
                out.write_all(&entry.offset.to_le_bytes())?;
            }
            return Ok(());
        }
        self.part()?;
        // Merging takes from each part only what comes next.
        (self.keys, self.entries) = Default::default();
        let Some(spool) = self.spool else {
            return Ok(());
        };
        let spool = spool.into_inner()?;
        let parts = self.parts.into_iter().map(|range| {
            let store = spool.reader();
            BufReader::with_capacity(64 << 10, Part { store, range })
        });
        let mut parts: Vec<_> = parts.collect();
        let count = parts.len();
        let mut next = |part: usize, mut key: Vec<u8>| -> io::Result<Option<Head>> {
            let (input, mut number) = (&mut parts[part], [0; 8]);
            if input.get_ref().range.is_empty() && input.buffer().is_empty() {
                return Ok(None);
            }
            input.read_exact(&mut number)?;
            key.resize(u64::from_le_bytes(number) as usize, 0);
            input.read_exact(&mut number)?;
            input.read_exact(&mut key)?;
            let (offset, descending) = (u64::from_le_bytes(number), self.descending);
            Ok(Some(Head {
                key,
                offset,
                part,
                descending,
            }))
        };
        let mut heads = BinaryHeap::new();
        for part in 0..count {
            heads.extend(next(part, vec![])?);
        }
        while let Some(head) = heads.pop() {
            ensure!(!cancel(), "Cancelled");
            out.write_all(&head.offset.to_le_bytes())?;
            heads.extend(next(head.part, head.key)?);
        }
        Ok(())
    }
}

struct Part {
    store: Store,
    range: Range<u64>,
}

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.range.end - self.range.start;
        let n = buf.len().min(left as usize);
        self.store.read(&mut buf[..n], self.range.start)?;
        self.range.start += n as u64;
        Ok(n)
    }
}

/// The next record of a part.
struct Head {
    key: Vec<u8>,
    offset: u64,
    part: usize,
    descending: bool,
}

impl Ord for Head {
    /// A heap has its largest item on top, which here is the first.
    fn cmp(&self, other: &Self) -> Ordering {
        let order = compare_bytes(&other.key, &self.key, self.descending);
        order.then(other.offset.cmp(&self.offset))
    }
}

impl PartialOrd for Head {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Eq for Head {}

impl PartialEq for Head {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

#[test]
fn an_order_in_parts_is_the_same_as_one_in_memory() -> Result<()> {
    use super::order::places;
    let keys = || {
        (0..20_000i64).map(|i| match i * 7919 % 10 {
            0 => Key::Empty,
            1 | 2 => Key::from(rusqlite::types::ValueRef::Integer(i * 7919 % 97 - 50)),
            3 => Key::number((i * 7919 % 97 - 50) as f64 / 3.),
            n => {
                let text = "x".repeat(n as usize) + &(i * 7919 % 1009).to_string();
                Key::from(rusqlite::types::ValueRef::Text(text.as_bytes()))
            }
        })
    };
    for descending in [false, true] {
        let mut chooser = Chooser::new(Some(descending), false);
        chooser.push(7, None)?;
        for (i, key) in keys().enumerate() {
            chooser.push(100 + i as u64, Some(&key))?;
        }
        assert!(chooser.sorter.as_ref().unwrap().parts.len() > 3);
        let chosen = chooser.finish(&|| false)?;
        let places = places(keys().collect(), descending);
        let expected = places.iter().map(|place| 100 + u64::from(*place));
        let expected: Vec<_> = [7].into_iter().chain(expected).collect();
        assert!(chosen.get(0..usize::MAX)? == expected);
        assert_eq!(chosen.position(expected[9000])?, Some(9000));
    }
    Ok(())
}
