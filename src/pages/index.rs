//! Splits a source into blocks of lines while it is read, so that any of them
//! can be shown without the rest.
use super::{HEX_BYTES, Input, ROWS, Source, Spool, hex::hex_dump, spool::Store, terminal};
use crate::work::caught;
use anyhow::{Result, ensure};
use encoding_rs::{Encoding, UTF_8};
use std::{
    fs::File,
    io::{self, Cursor, Read, Write},
    sync::{Arc, Mutex, Weak},
};

const SEGMENT: usize = 4096;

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
    pub done: bool,
    pub error: Option<String>,
}
pub struct Side {
    pub store: Store,
    pub direct: Option<u64>,
    pub index: Arc<Mutex<Index>>,
    pub inks: Option<terminal::SharedInks>,
}

impl Side {
    pub fn new(mut source: Source, hex: bool, encoding: &'static Encoding) -> Result<Self> {
        if hex && let Input::File(f, _) = &source.input {
            return Ok(Self {
                store: f.try_clone()?.into(),
                direct: Some(source.size),
                index: Default::default(),
                inks: None,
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
        let inks = source.inks.clone();
        let mut start = Block::default();
        let mut blocks = vec![];
        if output.is_none()
            && let Some(last) = source.known.pop()
        {
            start = Block { len: 0, ..last };
            blocks = std::mem::take(&mut source.known);
        } else if source.prefix.starts_with(b"\xef\xbb\xbf") {
            start.offset = 3;
        }
        let index = Arc::new(Mutex::new(Index {
            blocks,
            ..Default::default()
        }));
        let weak = Arc::downgrade(&index);
        std::thread::spawn(move || {
            let result = caught(|| match (source.input, &mut output) {
                (Input::File(live, _), None) => index_utf8(live, &weak, start),
                (input, Some(output)) => {
                    let reader = Cursor::new(source.prefix).chain(input);
                    stream(reader, output, &weak, hex, encoding)
                }
                (_, None) => unreachable!("only files are read in place"),
            })
            .flatten();
            if let Some(index) = weak.upgrade() {
                let mut idx = index.lock().unwrap();
                idx.done = true;
                idx.error = result.err().map(|e| e.to_string());
            }
        });
        Ok(Self {
            store,
            direct: None,
            index,
            inks,
        })
    }
    pub fn count(&self) -> Result<(usize, bool)> {
        if let Some(size) = self.direct {
            return Ok((size.div_ceil(HEX_BYTES as u64) as usize, true));
        }
        let index = self.index.lock().unwrap();
        if let Some(e) = &index.error {
            anyhow::bail!("{e}");
        }
        Ok((index.blocks.len(), index.done))
    }
    pub fn block(&self, page: usize) -> Option<Block> {
        if let Some(size) = self.direct {
            let offset = page as u64 * HEX_BYTES as u64;
            Some(Block {
                offset,
                len: size.saturating_sub(offset).min(HEX_BYTES as u64) as usize,
                at: (page * ROWS, 0),
            })
        } else {
            self.index.lock().unwrap().blocks.get(page).copied()
        }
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
fn index_utf8(file: File, weak: &Weak<Mutex<Index>>, mut block: Block) -> Result<()> {
    let mut reader = Input::File(file, block.offset);
    let mut buffer = vec![0; 65536];
    let (mut line, mut column) = block.at;
    while weak.strong_count() > 0 {
        let n = reader.read(&mut buffer)?;
        let Some(index) = weak.upgrade() else { break };
        let publish = |block: &mut Block, at: (usize, usize)| {
            let mut idx = index.lock().unwrap();
            idx.tail_rows = at.0 - block.at.0 + usize::from(at.1 != 0);
            idx.blocks.push(*block);
            *block = Block {
                offset: block.end(),
                len: 0,
                at,
            };
        };
        if n == 0 {
            if block.len > 0 {
                publish(&mut block, (line, column));
            }
            break;
        }
        let mut start = 0;
        for (i, &byte) in buffer[..n].iter().enumerate() {
            if block.len >= 512 * 1024 && byte & 0xC0 != 0x80 && byte != b'\n' {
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
    weak: &Weak<Mutex<Index>>,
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
        if !block.is_empty()
            && let Some(index) = weak.upgrade()
        {
            output.write_all(block)?;
            let mut index = index.lock().unwrap();
            index.blocks.push(Block {
                offset,
                len: block.len(),
                at,
            });
            index.tail_rows = rows + usize::from(!block.ends_with(b"\n"));
            offset += block.len() as u64;
            block.clear();
        }
        Ok(())
    };
    let mut start = at;
    while weak.strong_count() > 0 {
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
            for s in data.split_inclusive('\n') {
                block.extend_from_slice(s.as_bytes());
                if s.ends_with('\n') {
                    rows += 1;
                    at = (at.0 + 1, 0);
                } else {
                    at.1 += s.encode_utf16().count();
                }
                if rows == ROWS || block.len() >= 512 * 1024 {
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
