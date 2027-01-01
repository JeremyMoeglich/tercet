//! Splits a source into blocks of lines while it is read, so that any of them
//! can be shown without the rest.
use super::{HEX_BYTES, Input, ROWS, Source, Spool, hex::hex_dump, spool::Store, terminal};
use crate::work::caught;
use anyhow::{Result, bail, ensure};
use encoding_rs::{Encoding, UTF_8};
use std::{
    fs::File,
    io::{self, Cursor, Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::Duration,
};

const SEGMENT: usize = 4096;
// Longer lines go on in the next block.
const BLOCK_BYTES: usize = 512 * 1024;

// One sparse record per changed block, shared by both sides of the
// minimap and change navigation. Each mask bit covers sixteen rows.
pub struct Marks {
    pub page: usize,
    pub masks: [u64; 2],
    pub continued: bool,
    pub starts: bool,
}

// Blocks can start in the middle of a source line. Keep the line and
// UTF-16 column together so seeking and language servers agree at seams.
#[derive(Clone, Copy, Default)]
pub struct Block {
    pub offset: u64,
    pub len: usize,
    pub at: (usize, usize),
}
impl Block {
    pub fn end(&self) -> u64 {
        self.offset + self.len as u64
    }

    pub fn read(self, store: &Store, buf: &mut Vec<u8>) -> io::Result<()> {
        buf.resize(self.len, 0);
        store.read(buf, self.offset)
    }
}

// Counting leading bytes also works for a UTF-8 character split across reads.
pub fn utf16_units(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .map(|&b| usize::from(b & 0xc0 != 0x80) + usize::from(b >= 0xf0))
        .sum()
}

pub fn tail_column(previous: usize, bytes: &[u8]) -> usize {
    let tail = bytes.rsplit(|&b| b == b'\n').next().unwrap();
    let start = if tail.len() == bytes.len() {
        previous
    } else {
        0
    };
    start + utf16_units(tail)
}

#[derive(Default)]
pub struct Index {
    pub blocks: Vec<Block>,
    pub changes: Vec<Marks>, // Both sides use the aligned target index.
    pub tail_rows: usize,
    /// Set once no more blocks follow. An error leaves those before it.
    pub end: Option<Result<(), String>>,
}

#[derive(Default)]
pub struct Shared {
    index: Mutex<Index>,
    grown: Condvar,
}

/// Held by the thread that fills an index. It stops once nobody reads it.
pub struct Output(Weak<Shared>);

impl Output {
    pub fn wanted(&self) -> bool {
        self.0.strong_count() > 0
    }

    pub fn update(&self, change: impl FnOnce(&mut Index)) {
        if let Some(shared) = self.0.upgrade() {
            change(&mut shared.index.lock().unwrap());
            shared.grown.notify_all();
        }
    }

    pub fn end(&self, result: Result<(), String>) {
        self.update(|index| index.end = Some(result));
    }
}

/// One version, or a part of it that lines up with the other one.
pub struct Side {
    pub store: Store,
    /// The size of a file whose hex rows need no index.
    pub direct: Option<u64>,
    pub shared: Arc<Shared>,
    pub inks: Option<terminal::SharedInks>,
}

impl Side {
    pub fn new(mut source: Source, hex: bool, encoding: &'static Encoding) -> Result<Self> {
        if hex && let Input::File(f, _) = &source.input {
            let side = Self::over(f.try_clone()?.into(), None);
            side.index().end = Some(Ok(()));
            return Ok(Self {
                direct: Some(source.size),
                ..side
            });
        }
        let (store, mut output) = match &source.input {
            Input::File(f, _) if encoding == UTF_8 => (f.try_clone()?.into(), None),
            input => {
                let output = match input {
                    // What came from memory stays there.
                    Input::Empty => Spool::holding(u64::MAX),
                    _ => Spool::default(),
                };
                (output.reader(), Some(output))
            }
        };
        let mut start = Block::default();
        let side = Self::over(store, source.inks);
        if output.is_none()
            && let Some(last) = source.known.pop()
        {
            start = Block { len: 0, ..last };
            side.index().blocks = source.known;
        } else if source.prefix.starts_with(b"\xef\xbb\xbf") {
            start.offset = 3;
        }
        let index = side.output();
        std::thread::spawn(move || {
            let result = caught(|| match (source.input, &mut output) {
                (Input::File(live, _), None) => index_utf8(live, &index, start),
                (input, Some(output)) => {
                    let reader = Cursor::new(source.prefix).chain(input);
                    stream(reader, output, &index, hex, encoding)
                }
                (_, None) => unreachable!("only files are read in place"),
            });
            index.end(result.flatten().map_err(|e| format!("{e:#}")));
        });
        Ok(side)
    }

    /// Has no blocks yet. Its `output` takes them.
    pub fn over(store: Store, inks: Option<terminal::SharedInks>) -> Self {
        Self {
            store,
            direct: None,
            shared: Default::default(),
            inks,
        }
    }

    pub fn output(&self) -> Output {
        Output(Arc::downgrade(&self.shared))
    }

    pub fn index(&self) -> MutexGuard<'_, Index> {
        self.shared.index.lock().unwrap()
    }

    /// Returns what `find` answers as soon as it does. An incomplete version
    /// has what was read before the error, unless that is nothing or `find`
    /// has no answer without the rest. Never wait on the window's thread.
    pub fn wait<T>(
        &self,
        cancel: &impl Fn() -> bool,
        find: impl Fn(&Index) -> Option<T>,
    ) -> Result<T> {
        let mut index = self.index();
        loop {
            let found = find(&index);
            if let Some(Err(error)) = &index.end
                && (found.is_none() || index.blocks.is_empty())
            {
                bail!("{error}");
            }
            if let Some(found) = found {
                return Ok(found);
            }
            ensure!(!cancel(), "Cancelled");
            // Nothing announces that the answer is no longer wanted.
            let pause = Duration::from_millis(5);
            index = self.shared.grown.wait_timeout(index, pause).unwrap().0;
        }
    }

    /// Waits for this block, or for the end if there is none.
    pub fn reach(&self, page: usize, cancel: &impl Fn() -> bool) -> Result<()> {
        self.wait(cancel, |index| {
            (index.blocks.len() > page || index.end.is_some()).then_some(())
        })
    }

    /// For a reader who needs all of the blocks, one after the other.
    pub fn next(&self, page: usize, cancel: &impl Fn() -> bool) -> Result<Option<Block>> {
        if self.direct.is_some() {
            return Ok(self.block(page));
        }
        self.wait(cancel, |index| match index.blocks.get(page) {
            None if index.end != Some(Ok(())) => None,
            block => Some(block.copied()),
        })
    }

    pub fn count(&self) -> (usize, bool) {
        if let Some(size) = self.direct {
            return (size.div_ceil(HEX_BYTES as u64) as usize, true);
        }
        let index = self.index();
        (index.blocks.len(), index.end.is_some())
    }

    pub fn error(&self) -> Option<String> {
        self.index().end.clone()?.err()
    }

    pub fn block(&self, page: usize) -> Option<Block> {
        let Some(size) = self.direct else {
            return self.index().blocks.get(page).copied();
        };
        let offset = page as u64 * HEX_BYTES as u64;
        (offset < size).then(|| Block {
            offset,
            len: (size - offset).min(HEX_BYTES as u64) as usize,
            at: (page * ROWS, 0),
        })
    }

    pub fn read(
        &self,
        page: usize,
        hex: bool,
        endings: &mut Vec<&'static str>,
    ) -> Result<(String, Vec<(usize, usize)>)> {
        let Some(block) = self.block(page) else {
            return Ok(Default::default());
        };
        let mut buf = vec![];
        block.read(&self.store, &mut buf)?;
        if hex {
            return Ok((hex_dump(&buf, block.offset), vec![]));
        }
        let (line, mut column) = block.at;
        let data = String::from_utf8_lossy(&buf);
        let mut lines = vec![];
        let mut out = String::with_capacity(data.len());
        for (i, raw) in data.split_inclusive('\n').enumerate() {
            let (mut s, ending) = crate::document::split_ending(raw);
            while s.len() > SEGMENT {
                let cut = s.floor_char_boundary(SEGMENT);
                out.push_str(&s[..cut]);
                out.push('\n');
                lines.push((line + i, column));
                column += s[..cut].encode_utf16().count();
                endings.push("");
                s = &s[cut..];
            }
            // Preserve real line endings when building the diff. Synthetic
            // separators above only split exceptionally long source lines.
            out.push_str(s);
            out.push_str(ending);
            lines.push((line + i, column));
            column = 0;
            endings.push(ending);
        }
        Ok((out, lines))
    }
}

// A live UTF-8 worktree file is already seekable. Index offsets on the
// original descriptor without writing a second copy, even for sparse files.
fn index_utf8(file: File, output: &Output, mut block: Block) -> Result<()> {
    let mut reader = Input::File(file, block.offset);
    let mut buffer = vec![0; 65536];
    let (mut line, mut column) = block.at;
    let publish = |block: &mut Block, at: (usize, usize)| {
        output.update(|index| {
            index.tail_rows = at.0 - block.at.0 + usize::from(at.1 != 0);
            index.blocks.push(*block);
        });
        *block = Block {
            offset: block.end(),
            len: 0,
            at,
        };
    };
    while output.wanted() {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            if block.len > 0 {
                publish(&mut block, (line, column));
            }
            break;
        }
        let mut start = 0;
        for (i, &byte) in buffer[..n].iter().enumerate() {
            if block.len >= BLOCK_BYTES && byte & 0xC0 != 0x80 && byte != b'\n' {
                column = tail_column(column, &buffer[start..i]);
                start = i;
                publish(&mut block, (line, column));
            }
            block.len += 1;
            if byte == b'\n' {
                line += 1;
                if line - block.at.0 == ROWS {
                    publish(&mut block, (line, 0));
                }
            }
        }
        column = tail_column(column, &buffer[start..n]);
    }
    Ok(())
}

fn stream(
    mut input: impl Read,
    output: &mut Spool,
    index: &Output,
    hex: bool,
    encoding: &'static Encoding,
) -> Result<()> {
    let mut raw = vec![0; 65536];
    let mut decoder = encoding.new_decoder_with_bom_removal();
    let mut data = String::with_capacity(raw.len() * 4 + 16);
    let mut offset = 0;
    let mut at = (0, 0);
    let mut block = Vec::new();
    let mut rows = 0;
    let mut flush = |block: &mut Vec<u8>, at: (usize, usize), rows: usize| -> Result<()> {
        if !block.is_empty() {
            output.write_all(block)?;
            index.update(|index| {
                index.blocks.push(Block {
                    offset,
                    len: block.len(),
                    at,
                });
                index.tail_rows = rows + usize::from(!block.ends_with(b"\n"));
            });
            offset += block.len() as u64;
            block.clear();
        }
        Ok(())
    };
    let mut start = at;
    while index.wanted() {
        let n = match input.read(&mut raw) {
            Ok(n) => n,
            Err(error) => {
                flush(&mut block, start, rows)?;
                return Err(error.into());
            }
        };
        if hex {
            let mut bytes = &raw[..n];
            while !bytes.is_empty() {
                let len = (HEX_BYTES - block.len()).min(bytes.len());
                block.extend_from_slice(&bytes[..len]);
                bytes = &bytes[len..];
                if block.len() == HEX_BYTES {
                    flush(&mut block, (0, 0), 0)?;
                }
            }
        } else {
            data.clear();
            let (result, read, _) = decoder.decode_to_string(&raw[..n], &mut data, n == 0);
            ensure!(
                read == n && result == encoding_rs::CoderResult::InputEmpty,
                "Decoder buffer exhausted"
            );
            for mut s in data.split_inclusive('\n') {
                // At the same places as in a file, however little of it the
                // input returns at a time.
                while block.len() + s.len() > BLOCK_BYTES {
                    let end = s.ceil_char_boundary(BLOCK_BYTES.saturating_sub(block.len()));
                    if matches!(&s[end..], "" | "\n") {
                        break;
                    }
                    block.extend_from_slice(&s.as_bytes()[..end]);
                    at.1 += s[..end].encode_utf16().count();
                    s = &s[end..];
                    flush(&mut block, start, rows)?;
                    start = at;
                    rows = 0;
                }
                block.extend_from_slice(s.as_bytes());
                if s.ends_with('\n') {
                    rows += 1;
                    at = (at.0 + 1, 0);
                } else {
                    at.1 += s.encode_utf16().count();
                }
                if rows == ROWS {
                    flush(&mut block, start, rows)?;
                    start = at;
                    rows = 0;
                }
            }
        }
        if n == 0 {
            flush(&mut block, start, rows)?;
            break;
        }
    }
    Ok(())
}
