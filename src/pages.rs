//! Any part of a file of any size as lines or rows of a comparison. Large
//! sources are read once, and only the blocks on screen are decoded.
pub mod archive;
mod changes;
mod compressed;
mod disc;
mod hex;
mod index;
mod nintendo;
pub mod secret;
mod seven;
mod source;
mod spool;
pub mod terminal;
mod versions;
use crate::{
    document::{Comparison, Mode, Spans, Text},
    format::FileInfo,
};
use anyhow::{Result, bail, ensure};
use changes::align;
pub use changes::{ChangedLines, current_changes, edits};
pub use compressed::Compression;
use hex::hex_dump;
pub use hex::{Cells, byte_at, hex_columns, printable};
use index::{Block, Side};
pub use index::{tail_column, utf16_units};
pub use source::{Input, Source, fits_in_memory};
pub use spool::{Spool, Store, unnamed};
use std::{
    borrow::Cow,
    collections::HashMap,
    io::Write,
    ops::Range,
    sync::{Arc, Mutex},
};
pub use versions::Versions;

#[cfg(windows)]
use crate::windows_file::FileExt;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

pub const ROWS: usize = 1024;
pub const SMALL_FILE: u64 = 2 << 20;
pub const HEX_BYTES: usize = ROWS * 16;

type Parts = Vec<Range<usize>>;

// Where lines of the older version are in the text of a page. Not for one with
// a line that is shown in pieces, which can match across them.
fn parts(t: &Text, lines: Vec<usize>) -> Option<Parts> {
    if t.positions.iter().flatten().any(|at| at.1 != 0) {
        return None;
    }
    let old = &t.lines[0];
    let mut parts: Parts = vec![];
    let (mut next, mut end) = (0, 0);
    for n in lines {
        let start = end + crate::document::size(&old[next..n]);
        end = start + crate::document::size(&old[n..=n]);
        next = n + 1;
        match parts.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => parts.push(start..end),
        }
    }
    Some(parts)
}

pub struct Book {
    sides: [Option<Side>; 2],
    mode: Mode,
    comparison: Comparison,
    pub hex: bool,
    pub encoding: &'static str,
    file_info: FileInfo,
    // By page and whether both versions are next to each other.
    removed: Mutex<HashMap<(usize, bool), Parts>>,
}
impl Book {
    pub fn new(
        sources: [Option<Source>; 2],
        mode: Mode,
        comparison: Comparison,
        hex: bool,
        encoding: usize,
        file_info: FileInfo,
    ) -> Result<Arc<Self>> {
        let mut name = "";
        let mut sides = [None, None];
        for (i, src) in sources.into_iter().enumerate() {
            if let Some(src) = src {
                let enc = src.encoding(encoding);
                name = src.original_encoding.unwrap_or(enc.name());
                sides[i] = Some(Side::new(src, hex, enc)?);
            }
        }
        if !hex && mode == Mode::Compare && comparison != Comparison::Same {
            align(&mut sides, comparison);
        }
        Ok(Arc::new(Self {
            sides,
            mode,
            comparison,
            hex,
            encoding: name,
            file_info,
            removed: Default::default(),
        }))
    }
    /// How many pages can be read, and whether that is all of them. Those
    /// before an error count, but a copy of the whole file fails.
    pub fn count(&self) -> Result<(usize, bool)> {
        let mut ready = usize::MAX;
        let mut total = 0;
        for side in self.sides.iter().flatten() {
            let (n, done) = side.count();
            if !done {
                ready = ready.min(n);
            } else if n == 0
                && let Some(error) = side.error()
            {
                bail!("{error}");
            }
            total = total.max(n);
        }
        Ok((total.min(ready), ready == usize::MAX))
    }

    /// Why the rest is missing.
    pub fn error(&self) -> Option<String> {
        self.sides.iter().flatten().find_map(Side::error)
    }

    fn input(&self, side: usize) -> Option<&Side> {
        if self.comparison == Comparison::Same && self.mode == Mode::Compare {
            self.sides[1].as_ref()
        } else {
            self.sides[side].as_ref()
        }
    }

    pub fn at_end(&self, side: usize, page: usize) -> bool {
        let Some(side) = self.input(side) else {
            return true;
        };
        let (count, done) = side.count();
        let end = |page| side.block(page).as_ref().map(Block::end);
        done && end(page) == count.checked_sub(1).and_then(end)
    }
    // The text of one version if no line of it goes on in another block.
    fn whole_lines<'a>(
        &self,
        side: usize,
        page: usize,
        buf: &'a mut Vec<u8>,
    ) -> Result<Option<Cow<'a, str>>> {
        let input = self.input(side);
        let Some((input, block)) = input.and_then(|side| Some((side, side.block(page)?))) else {
            return Ok(Some("".into()));
        };
        block.read(&input.store, buf)?;
        let whole = block.at.1 == 0 && buf.ends_with(b"\n") || buf.is_empty();
        Ok(whole.then(|| String::from_utf8_lossy(buf)))
    }

    /// Count what Find looks for on a page without laying it out, unless a
    /// line is split or it isn't known yet what the older version adds.
    pub fn tally(
        &self,
        page: usize,
        split: bool,
        [old, new]: &mut [Vec<u8>; 2],
        count: impl Fn(&str) -> usize,
    ) -> Result<Option<usize>> {
        if self.hex {
            return Ok(None);
        }
        let newer = usize::from(self.mode != Mode::Previous);
        let Some(new) = self.whole_lines(newer, page, new)? else {
            return Ok(None);
        };
        if self.mode != Mode::Compare || self.comparison == Comparison::Same {
            return Ok(Some(count(&new)));
        }
        let Some(old) = self.whole_lines(0, page, old)? else {
            return Ok(None);
        };
        let removed = if old == new || count(&old) == 0 {
            0
        } else if let Some(parts) = self.removed.lock().unwrap().get(&(page, split)) {
            // A file on disk can have changed since.
            let parts = parts.iter().filter_map(|part| old.get(part.clone()));
            parts.map(&count).sum()
        } else {
            return Ok(None);
        };
        Ok(Some(count(&new) + removed))
    }

    /// Find out for `tally` which lines of the older version some pages show
    /// as rows of their own. That is most of the work of laying them out.
    pub fn learn(
        self: &Arc<Self>,
        pages: Range<usize>,
        split: bool,
        older: impl Fn(&Text) -> Vec<usize> + Sync,
        cancel: &(impl Fn() -> bool + Sync),
    ) {
        if self.mode != Mode::Compare {
            return;
        }
        std::thread::scope(|scope| {
            for page in pages {
                let known = self.removed.lock().unwrap().contains_key(&(page, split));
                let (book, older) = (self.clone(), &older);
                scope.spawn(move || {
                    // Whatever fails here fails again where it is reported.
                    if !known
                        && !cancel()
                        && let Ok(t) = book.page(page, cancel)
                        && let Some(parts) = parts(&t, older(&t))
                    {
                        let mut removed = book.removed.lock().unwrap();
                        removed.insert((page, split), parts);
                    }
                });
            }
        });
    }

    // Find can start a match on the last row of one block and finish on
    // the next. Read only the continuation of that line, with bounded overlap.
    pub fn line_tail(
        &self,
        side: usize,
        page: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<String> {
        const OVERLAP: u64 = 64 * 1024;
        let Some(side) = self.input(side) else {
            return Ok(String::new());
        };
        let Some(block) = side.block(page) else {
            return Ok(String::new());
        };
        let len = side.wait(cancel, |index| {
            let available = index.blocks.last()?.end() - block.end();
            (index.end.is_some() || available >= OVERLAP).then(|| available.min(OVERLAP) as usize)
        })?;
        let mut bytes = vec![0; len];
        side.store.read(&mut bytes, block.end())?;
        let first = bytes
            .split_inclusive(|&b| b == b'\n')
            .next()
            .unwrap_or_default();
        let first = match std::str::from_utf8(first) {
            Err(e) if e.error_len().is_none() => &first[..e.valid_up_to()],
            _ => first,
        };
        Ok(
            crate::document::split_ending(&String::from_utf8_lossy(first))
                .0
                .to_owned(),
        )
    }
    // Estimate the final block's share of the track without running a diff
    // or loading its contents. Exact for ordinary single-side text and hex.
    pub fn tail_rows(&self, count: usize) -> usize {
        self.sides
            .iter()
            .flatten()
            .map(|side| {
                if let Some(size) = side.direct {
                    return size
                        .div_ceil(16)
                        .saturating_sub((count - 1) as u64 * ROWS as u64)
                        as usize;
                }
                let idx = side.index();
                if idx.blocks.len() != count {
                    return 0;
                }
                if self.hex {
                    idx.blocks.last().map_or(0, |b| b.len.div_ceil(16))
                } else {
                    idx.tail_rows
                }
            })
            .max()
            .unwrap_or_default()
            .clamp(1, ROWS)
    }
    // A bounded sample of indexed data, read off the UI thread. Avoid building
    // Texts, diffing again or walking every block when the file is huge.
    pub fn sample(&self, page: usize, within: f64) -> Option<(String, Option<Spans>)> {
        let read = |s: &Side| {
            let Block { offset, len, .. } = s.block(page)?;
            if len == 0 {
                return None;
            }
            if self.hex {
                let start = ((within * ROWS as f64) as usize * 16).min((len - 1) / 16 * 16);
                let mut bytes = [0; 16];
                let row = &mut bytes[..(len - start).min(16)];
                s.store.read(row, offset + start as u64).ok()?;
                let (text, inks) = hex::sample(row, offset + start as u64);
                return Some((text, Some(inks)));
            }
            let start = (within * len as f64) as usize;
            let mut buf = [0; 256];
            let buf = &mut buf[..(len - start).min(256)];
            s.store.read(buf, offset + start as u64).ok()?;
            let mut lines = buf.split(|&b| b == b'\n');
            let partial = lines.next()?;
            let line = String::from_utf8_lossy(lines.next().unwrap_or(partial));
            Some((line.into_owned(), None))
        };
        self.sides.iter().rev().flatten().find_map(read)
    }

    // The target index is published after the corresponding base block.
    // Wait on the loader, never the UI, when alignment is still in flight.
    // The way back leads to the end of a change.
    pub fn change_page(
        &self,
        start: usize,
        back: bool,
        cancel: impl Fn() -> bool,
    ) -> Result<usize> {
        let [Some(_), Some(target)] = &self.sides else {
            // One version on its own was added or deleted as a whole.
            return self.available_page(if back { usize::MAX } else { 0 }, cancel);
        };
        if self.comparison == Comparison::Same {
            return Ok(start);
        }
        if self.hex {
            return self.hex_change(start, back, cancel);
        }
        target.wait(&cancel, |index| {
            let pages = &index.changes;
            let next = if back {
                let i = pages.partition_point(|m| m.page < start);
                pages[..i].last()
            } else {
                let i = pages.partition_point(|m| m.page <= start);
                pages[i..].iter().find(|m| m.starts)
            };
            let next = match next {
                None if index.end.is_none() => return None,
                None if back => pages.last(),
                None => pages.first(),
                next => next,
            };
            Some(next.map_or(start, |m| m.page))
        })
    }

    // What is behind a page of a hex view. All but the last are HEX_BYTES long.
    pub fn append_bytes(&self, side: usize, page: usize, buf: &mut Vec<u8>) -> Result<()> {
        if let Some(side) = self.input(side)
            && let Some(block) = side.block(page)
        {
            let at = buf.len();
            buf.resize(at + block.len, 0);
            side.store.read(&mut buf[at..], block.offset)?;
        }
        Ok(())
    }

    // Hex has no alignment index. Reuse two raw buffers across the scan.
    fn hex_change(&self, start: usize, back: bool, cancel: impl Fn() -> bool) -> Result<usize> {
        // The file can have become shorter.
        let start = self.available_page(start, &cancel)?;
        let mut page = start;
        let mut buffers = [vec![], vec![]];
        loop {
            ensure!(!cancel(), "Cancelled");
            page = if !back {
                let next = self.available_page(page + 1, &cancel)?;
                if next == page { 0 } else { next }
            } else if page > 0 {
                page - 1
            } else {
                self.available_page(usize::MAX, &cancel)?
            };
            if page == start {
                return Ok(start);
            }
            for (side, buf) in buffers.iter_mut().enumerate() {
                buf.clear();
                self.append_bytes(side, page, buf)?;
            }
            if buffers[0] != buffers[1] {
                return Ok(page);
            }
        }
    }

    pub fn continued(&self, page: usize) -> bool {
        let Some(target) = &self.sides[1] else {
            return false;
        };
        let idx = target.index();
        idx.changes
            .binary_search_by_key(&page, |m| m.page)
            .is_ok_and(|i| idx.changes[i].continued)
    }

    pub fn change_at(&self, side: usize, first: usize, end: usize) -> bool {
        let Some(target) = &self.sides[1] else {
            return false;
        };
        let idx = target.index();
        let start = idx.changes.partition_point(|m| m.page < first / 64);
        for m in &idx.changes[start..] {
            let page = m.page;
            let mask = m.masks[side];
            if page * 64 >= end {
                break;
            }
            let lo = first.saturating_sub(page * 64);
            let hi = (end - page * 64).min(64);
            if mask & (u64::MAX << lo) & (u64::MAX >> (64 - hi)) != 0 {
                return true;
            }
        }
        false
    }

    // Emit decoded source bytes, not the visual segments inserted for layout.
    // Avoid re-running the diff when all of a single side was selected.
    pub fn write_side(
        &self,
        side: usize,
        out: &mut impl Write,
        cancel: &impl Fn() -> bool,
    ) -> Result<()> {
        let Some(input) = self.input(side) else {
            return Ok(());
        };
        let mut buf = vec![];
        let mut page = 0;
        while let Some(block) = input.next(page, cancel)? {
            ensure!(!cancel(), "Cancelled");
            block.read(&input.store, &mut buf)?;
            if self.hex {
                out.write_all(hex_dump(&buf, block.offset).as_bytes())?;
            } else {
                out.write_all(String::from_utf8_lossy(&buf).as_bytes())?;
            }
            page += 1;
        }
        Ok(())
    }

    pub fn bytes(&self, side: usize) -> Option<u64> {
        let input = self.input(side)?;
        if input.direct.is_some() {
            return input.direct;
        }
        let index = input.index();
        let complete = index.end == Some(Ok(()));
        complete.then_some(index.blocks.last()?.end() - index.blocks[0].offset)
    }

    /// How many lines one version has, once all of it has been read.
    pub fn lines(&self, side: usize) -> Option<usize> {
        let index = self.input(side)?.index();
        index.end.as_ref()?;
        let last = index.blocks.last();
        Some(last.map_or(0, |block| block.at.0 + index.tail_rows))
    }

    pub fn output_size(&self, side: usize) -> Option<u64> {
        let size = self.bytes(side)?;
        if !self.hex {
            return Some(size);
        }
        // Hex offsets have at least eight digits, followed by hex and ASCII.
        let rows = size.div_ceil(16);
        let mut len = rows * 61 + size;
        for digits in 8..16 {
            len += rows.saturating_sub(1u64 << (digits * 4 - 4));
        }
        Some(len)
    }
    pub fn page_for(
        &self,
        side: usize,
        at: (usize, usize),
        cancel: impl Fn() -> bool,
    ) -> Result<usize> {
        let Some(side) = self.input(side) else {
            return Ok(0);
        };
        if self.hex {
            return Ok(at.0 / ROWS);
        }
        side.wait(&cancel, |index| {
            let blocks = &index.blocks;
            let end = blocks.partition_point(|b| b.at <= at);
            // Aligned insertions and deletions can have zero length on this side.
            let page = blocks[..end].iter().rposition(|b| b.len != 0);
            (index.end.is_some() || end < blocks.len() || page.is_some_and(|p| blocks[p].at == at))
                .then_some(page.unwrap_or(0))
        })
    }
    // A saved position can point past EOF after a file shrinks. Wait only
    // until the requested block exists or the index reaches the new end.
    pub fn available_page(&self, page: usize, cancel: impl Fn() -> bool) -> Result<usize> {
        for side in self.sides.iter().flatten() {
            side.reach(page, &cancel)?;
        }
        Ok(page.min(self.count()?.0.saturating_sub(1)))
    }

    pub fn page(self: &Arc<Self>, page: usize, cancelled: impl Fn() -> bool) -> Result<Text> {
        let available = self.available_page(page, cancelled)?;
        ensure!(available == page || page == usize::MAX, "End of file");
        let page = available;
        if self.hex {
            return hex::page(self, page);
        }
        let mut data = [String::new(), String::new()];
        let mut positions = [vec![], vec![]];
        let mut endings = [vec![], vec![]];
        for (i, side) in self.sides.iter().enumerate() {
            if let Some(side) = side {
                (data[i], positions[i]) = side.read(page, &mut endings[i])?;
            }
        }
        if self.comparison == Comparison::Same && self.mode == Mode::Compare {
            positions[0] = positions[1].clone();
            endings[0] = endings[1].clone();
        }
        let mut t = Text::from_sides(&data, self.mode, self.comparison, self.file_info);
        for (lines, endings) in t.lines.iter_mut().zip(endings) {
            for (line, ending) in lines.iter_mut().zip(endings) {
                line.ending = ending;
            }
        }
        t.update_endings();
        t.positions = positions;
        t.page = page;
        let sides = [0, 1].map(|i| self.input(i));
        if sides.iter().flatten().any(|side| side.inks.is_some()) {
            t.color(sides.map(|side| {
                let side = side?;
                Some((side.inks.clone()?, side.block(page)?.offset))
            }));
        }
        t.book = Some(self.clone());
        t.encoding = self.encoding;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Format;
    use encoding_rs::{UTF_8, WINDOWS_1252};
    use std::fs::{self, File};
    fn live(data: &[u8]) -> Result<(tempfile::TempDir, Source)> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("input"), data)?;
        let src = Source::disk(dir.path(), "input")?;
        Ok((dir, src))
    }

    #[test]
    fn hex_has_random_access_past_four_gibibytes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let f = File::create(dir.path().join("sparse"))?;
        let offset = 1u64 << 32;
        f.write_all_at(b"\x00Hi!", offset)?;
        let src = Source::disk(dir.path(), "sparse")?;
        assert_eq!(Format::detect(src.sample()), Format::Hex);
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            Default::default(),
            true,
            0,
            Default::default(),
        )?;
        let t = b.page(offset as usize / HEX_BYTES, || false)?;
        assert!(t.lines[1][0].raw.starts_with("100000000  00 48 69 21"));
        assert!(t.lines[1][0].raw.ends_with(".Hi!"));
        assert_eq!(b.tail_rows(t.page + 1), 1);
        assert!(
            b.sample(t.page, 0.)
                .unwrap()
                .0
                .starts_with("100000000  00 48 69 21")
        );
        Ok(())
    }

    #[test]
    fn what_was_in_memory_is_paged() -> Result<()> {
        let data = "line\n".repeat(4 * ROWS).into_bytes();
        for (hex, expected) in [(true, "00004000  "), (false, "line")] {
            let source = Source::bytes(data.clone());
            let info = Default::default();
            let sources = [None, Some(source)];
            let book = Book::new(sources, Mode::Current, Default::default(), hex, 0, info)?;
            let text = book.page(usize::from(hex), || false)?;
            assert!(text.lines[1][0].raw.starts_with(expected));
        }
        Ok(())
    }

    #[test]
    fn long_lines_are_cut_at_the_same_places_wherever_they_come_from() -> Result<()> {
        struct Pipe(std::io::Cursor<Vec<u8>>);
        impl std::io::Read for Pipe {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(4099);
                self.0.read(&mut buf[..n])
            }
        }
        let line = "東京ü 🦀 item ".repeat(300) + "\n";
        let text = line.repeat(400) + &line.trim_end().repeat(300) + "\n\nend";
        let (_dir, file) = live(text.as_bytes())?;
        let pipe = Input::Expanded(Box::new(Pipe(std::io::Cursor::new(text.into()))));
        let [file, pipe] = [file, Source::new(pipe, vec![], 0)].map(|src| {
            let side = Side::new(src, false, UTF_8)?;
            side.reach(usize::MAX, &|| false)?;
            let index = side.index();
            let blocks = index.blocks.iter().map(|b| (b.offset, b.len, b.at));
            anyhow::Ok((blocks.collect::<Vec<_>>(), index.tail_rows))
        });
        let file = file?;
        assert!(file.0.len() > 4);
        assert_eq!(file, pipe?);
        Ok(())
    }

    #[test]
    fn an_error_leaves_what_was_read_before_it() -> Result<()> {
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("the end is missing"))
            }
        }
        let broken = |pages| {
            let input = Input::Expanded(Box::new(Broken));
            Source::new(input, "line\n".repeat(pages * ROWS).into_bytes(), 0)
        };
        let open = |sources, mode| {
            let info = Default::default();
            Book::new(sources, mode, Default::default(), false, 0, info)
        };
        let book = open([None, Some(broken(3))], Mode::Current)?;
        assert_eq!(book.available_page(usize::MAX, || false)?, 2);
        assert_eq!(book.error().as_deref(), Some("the end is missing"));
        assert!(book.write_side(1, &mut vec![], &|| false).is_err());
        let book = open([None, Some(broken(0))], Mode::Current)?;
        assert!(book.page(0, || false).is_err());
        let book = open([Some(broken(5)), Some(broken(5))], Mode::Compare)?;
        assert_eq!(book.change_page(1, false, || false)?, 1);
        assert!(book.error().is_some());
        Ok(())
    }

    #[test]
    fn a_step_in_a_file_that_became_shorter_comes_to_an_end() -> Result<()> {
        let (_a, old) = live(&[0; 2 * HEX_BYTES])?;
        let (_b, new) = live(&[0; 2 * HEX_BYTES])?;
        let info = Default::default();
        let sources = [Some(old), Some(new)];
        let book = Book::new(sources, Mode::Compare, Default::default(), true, 0, info)?;
        assert_eq!(book.change_page(9, false, || false)?, 1);
        assert_eq!(book.change_page(9, true, || false)?, 1);
        assert_eq!([0, 1].map(|page| book.at_end(1, page)), [false, true]);
        Ok(())
    }

    #[test]
    fn last_block_weight_includes_unterminated_line() -> Result<()> {
        for (tail, expected) in [("", ROWS), ("a", 1), ("a\nb\n", 2), ("a\nb", 2)] {
            let (_dir, src) = live(("text\n".repeat(ROWS) + tail).as_bytes())?;
            let book = Book::new(
                [None, Some(src)],
                Mode::Current,
                Default::default(),
                false,
                0,
                Default::default(),
            )?;
            let last = book.page(usize::MAX, || false)?;
            assert_eq!(book.tail_rows(last.page + 1), expected);
        }
        Ok(())
    }

    #[test]
    fn a_growing_file_keeps_its_index_only_while_the_last_page_is_in_place() -> Result<()> {
        let text = "\u{feff}".to_owned() + &"line\n".repeat(ROWS * 2) + "last";
        let (dir, src) = live(text.as_bytes())?;
        let open = |src| {
            Book::new(
                [None, Some(src)],
                Mode::Current,
                Default::default(),
                false,
                0,
                Default::default(),
            )
        };
        let last = open(src)?.page(usize::MAX, || false)?;
        assert_eq!(last.page, 2);
        let written = |data: &str| -> Result<_> {
            fs::write(dir.path().join("input"), data)?;
            let mut src = Source::disk(dir.path(), "input")?;
            src.keep_index(&last)?;
            let known = src.known.len();
            Ok((known, open(src)?.page(usize::MAX, || false)?))
        };
        let (known, after) = written(&(text.clone() + " words\n" + &"more\n".repeat(ROWS)))?;
        assert_eq!((known, after.page), (3, 3));
        assert_eq!(after.number(1, 0), ROWS * 3);
        assert_eq!(after.lines[1].len(), 1);
        for other in [
            text.replacen("line", "longer line", 1),
            text.replacen("line\n", "", 1),
            "short".into(),
        ] {
            let (known, after) = written(&other)?;
            assert_eq!(known, 0);
            let end = after.number(1, after.lines[1].len() - 1);
            assert_eq!(end + 1, other.lines().count());
        }
        Ok(())
    }

    #[test]
    fn wide_unicode_lines_remain_readable_across_blocks() -> Result<()> {
        let long = "東京ü".repeat(100_000);
        let bytes = format!("\u{feff}title\n{long}\nend\n");
        let (_dir, src) = live(bytes.as_bytes())?;
        let b = Book::new(
            [None, Some(src)],
            Mode::Current,
            Default::default(),
            false,
            0,
            Default::default(),
        )?;
        let target = b.page_for(1, (2, 0), || false)?;
        assert_eq!(target, 1);
        assert_eq!(b.page_for(1, (1, 0), || false)?, 0);
        let mut full = String::new();
        for n in 0..=target {
            let t = b.page(n, || false)?;
            for (i, l) in t.lines[1].iter().enumerate() {
                if t.number(1, i) == 0 {
                    assert_eq!(l.raw, "title");
                } else if t.number(1, i) == 1 {
                    full.push_str(&l.raw)
                } else {
                    assert_eq!(l.raw, "end");
                }
            }
        }
        assert_eq!(full, long);
        let first = b.page(0, || false)?;
        let units: usize = first.lines[1]
            .iter()
            .skip(1)
            .map(|l| l.raw.encode_utf16().count())
            .sum();
        assert_eq!(b.page_for(1, (1, units - 1), || false)?, 0);
        assert_eq!(b.page_for(1, (1, units + 8), || false)?, 1);
        assert_eq!(b.page(1, || false)?.position(1, 0), (1, units));
        Ok(())
    }

    #[test]
    fn decoder_handles_split_utf16_and_manual_override() -> Result<()> {
        let text = "one\n".repeat(ROWS) + "café 臺灣";
        let bytes: Vec<_> = std::iter::once(0xfeff)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let (_dir, mut src) = live(&bytes)?;
        assert_eq!(Format::detect(src.sample()), Format::Text);
        assert_eq!(src.encoding(0), encoding_rs::UTF_16LE);
        assert_eq!(src.encoding(1), UTF_8);
        let Input::File(_, offset) = &mut src.input else {
            unreachable!()
        };
        src.prefix.truncate(5);
        *offset = 5;
        let b = Book::new(
            [Some(src), None],
            Mode::Previous,
            Default::default(),
            false,
            2,
            Default::default(),
        )?;
        let t = b.page(1, || false)?;
        assert_eq!(t.number(0, 0), ROWS);
        assert_eq!(t.lines[0][0].raw, "café 臺灣");
        assert_eq!(b.tail_rows(2), 1);
        Ok(())
    }

    #[test]
    fn a_bad_byte_does_not_change_the_encoding() {
        for (bytes, encoding) in [
            (&b"gr\xc3\xbcn \xe2\x94 rot\n"[..], UTF_8),
            (b"gr\xc3\xbcn \xff\n", UTF_8),
            (b"half a character \xe2\x94", UTF_8),
            (b"gr\xfcn\n", WINDOWS_1252),
            // The quote after the sharp s reads as one character in UTF-8.
            (b"\x84Gru\xdf\x93, sch\xf6n\n", WINDOWS_1252),
        ] {
            assert_eq!(Source::bytes(bytes.into()).encoding(0), encoding);
        }
    }
}
