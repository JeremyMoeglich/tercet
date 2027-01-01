//! 7z archives. Files in one are packed together in blocks, where each can only
//! be reached through those before it. What was passed on the way is kept for the
//! blocks that were read last, and unpacking goes on from there.
use super::{
    Input, SMALL_FILE, Source, Spool, Store,
    archive::{Cipher, InputFile, Item, MAX_FILES, unpack},
    compressed::Decoder,
    secret::{Attempt, Locked, Passwords},
    source::HEAD,
    spool::free_memory,
};
use crate::theme::size_label;
use anyhow::{Result, anyhow, bail, ensure};
use sevenz_rust2::{Archive, Block, BlockDecoder, EncoderMethod, Error, Password};
use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard},
};

// For the list, which a small file can claim to be huge.
const LIST: usize = 512 << 20;
// What a dictionary may always take, and a little for the rest of a decoder.
const DICTIONARY: u64 = 129 << 20;
// How much of a block stays in memory unless it was encrypted.
const HELD: u64 = 64 << 20;
// Programs are packed in a block of their own, between which and the others a
// list goes back and forth. Each one that isn't finished holds its dictionary.
const BLOCKS: usize = 2;
// How far to unpack before somebody asks for it.
const AHEAD: u64 = 1 << 20;
// Compressed data that was decrypted with a wrong password breaks off before.
const PROOF: u64 = 1 << 20;

/// Another password wouldn't help.
#[derive(Debug)]
struct Unable(String);

impl fmt::Display for Unable {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unable {}

// The library prints its errors as it would for a debugger.
fn explain(error: Error) -> anyhow::Error {
    match error {
        Error::Io(error, note) if !note.is_empty() => explain_io(error).context(note),
        Error::Io(error, _) | Error::MaybeBadPassword(error) => explain_io(error),
        Error::Other(why) => match &*why {
            "next header offset out of range" | "Cannot handle next_header_size" => {
                anyhow!("the end is missing")
            }
            _ => anyhow!("{why}"),
        },
        Error::Unsupported(why) => Unable(why.into()).into(),
        Error::UnsupportedCompressionMethod(name) => {
            // One without a name comes as the list of its bytes.
            let id = serde_json::from_str::<Vec<u8>>(&name);
            let name = id.map_or(name, |id| {
                let id = id.iter().map(|byte| format!("{byte:02x}"));
                format!("0x{}", id.collect::<String>())
            });
            Unable(format!("Compression method not supported: {name}")).into()
        }
        Error::MaxMemLimited { max_kb, actaul_kb } => {
            let [max, needed] = [max_kb, actaul_kb].map(|kb| size_label((kb as u64) << 10));
            let text = format!("It needs {needed} of memory, and may take no more than {max}");
            Unable(text).into()
        }
        Error::UnsupportedVersion { major, minor } => {
            Unable(format!("Version {major}.{minor} of 7z is not supported")).into()
        }
        Error::ChecksumVerificationFailed => anyhow!("The checksum doesn’t match"),
        Error::NextHeaderCrcMismatch => anyhow!("the list of files is damaged"),
        other => anyhow!("the list of files is damaged: {other:?}"),
    }
}

fn explain_io(error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        return anyhow!("the end is missing");
    }
    match error.downcast::<Error>() {
        Ok(error) => explain(error),
        Err(error) => error.into(),
    }
}

/// Where the contents of a file are.
struct Place {
    block: usize,
    start: u64,
    size: u64,
    checksum: Option<u32>,
}

impl Place {
    fn end(&self) -> u64 {
        self.start + self.size
    }
}

/// What the threads that unpack it share.
struct Packed {
    input: InputFile,
    archive: Archive,
    // For each file that isn't empty.
    places: Vec<Option<Place>>,
}

pub struct Seven {
    packed: Arc<Packed>,
    // Whether the archive or the list in it was encrypted.
    secret: bool,
    // What opens a block, or the list.
    keys: Mutex<HashMap<Option<usize>, Password>>,
    // The latest first.
    solid: Mutex<Vec<Arc<Solid>>>,
}

impl Packed {
    /// Calls `each` with the files of a block until it returns false.
    fn decode(
        &self,
        block: usize,
        key: &Password,
        mut each: impl FnMut(usize, &mut dyn Read) -> Result<bool>,
    ) -> Result<()> {
        let limit = (free_memory()? / 4).max(DICTIONARY) >> 10;
        let mut input = self.input.clone();
        let (mut next, mut failed) = (self.archive.stream_map.block_first_file_index[block], None);
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        BlockDecoder::new_with_memory_limit(1, limit, block, &self.archive, key, &mut input)
            .for_each_entries(&mut |_, reader| {
                next += 1;
                Ok(each(next - 1, reader).unwrap_or_else(|error| {
                    failed = Some(error);
                    false
                }))
            })
            .map_err(explain)?;
        failed.map_or(Ok(()), Err)
    }

    /// Hands over all of a file, and then compares the checksum.
    fn file(
        &self,
        index: usize,
        reader: &mut dyn Read,
        mut out: impl FnMut(&[u8]) -> Result<bool>,
    ) -> Result<bool> {
        let mut sum = crc32fast::Hasher::new();
        let mut buffer = vec![0; 65536];
        loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(explain_io(e)),
            };
            sum.update(&buffer[..n]);
            if !out(&buffer[..n])? {
                return Ok(false);
            }
        }
        let place = self.places[index].as_ref();
        let wanted = place.and_then(|place| place.checksum);
        ensure!(
            wanted.is_none_or(|wanted| wanted == sum.finalize()),
            "The checksum doesn’t match"
        );
        Ok(true)
    }

    fn block(&self, index: usize) -> &Block {
        &self.archive.blocks[index]
    }

    // No password would help with these.
    fn supported(&self, block: usize) -> Result<()> {
        for coder in &self.block(block).coders {
            let id = coder.encoder_method_id();
            let name = match EncoderMethod::by_id(id) {
                None => format!("{id:?}"),
                Some(method) => match method.id() {
                    EncoderMethod::ID_DEFLATE64
                    | EncoderMethod::ID_LZS
                    | EncoderMethod::ID_LIZARD => method.name().into(),
                    _ => continue,
                },
            };
            return Err(explain(Error::UnsupportedCompressionMethod(name)));
        }
        Ok(())
    }

    /// The format has nothing that tells a wrong password but what comes out.
    fn opens(&self, block: usize, key: &Password, cancel: &dyn Fn() -> bool) -> Result<()> {
        // Anything can come out of the others.
        let strict = self.block(block).coders.iter().any(|coder| {
            matches!(
                coder.encoder_method_id(),
                EncoderMethod::ID_LZMA
                    | EncoderMethod::ID_LZMA2
                    | EncoderMethod::ID_BZIP2
                    | EncoderMethod::ID_DEFLATE
                    | EncoderMethod::ID_ZSTD
                    | EncoderMethod::ID_BROTLI
                    | EncoderMethod::ID_LZ4
            )
        });
        let mut read = 0;
        self.decode(block, key, |index, reader| {
            let more = self.file(index, reader, |data| {
                ensure!(!cancel(), "Cancelled");
                read += data.len() as u64;
                Ok(!strict || read < PROOF)
            })?;
            let place = self.places[index].as_ref();
            let checked = place.is_some_and(|place| place.checksum.is_some());
            Ok(more && !checked)
        })
    }
}

impl Seven {
    pub fn list(
        input: InputFile,
        secret: bool,
        passwords: &Passwords,
        add: &mut dyn FnMut(&str, Item, u64) -> Result<()>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let read =
            |key: &Password| Archive::read_with_memory_limit(&mut input.clone(), key, LIST >> 10);
        let aes = Cipher::Aes(256);
        let mut keys = HashMap::new();
        let mut archive = match read(&Password::empty()) {
            Err(Error::PasswordRequired) => {
                let locked = Locked::with(Some(aes.to_string()), None);
                let (archive, key) = passwords.open(locked, |password| {
                    ensure!(!cancel(), "Cancelled");
                    let key = password.into();
                    attempt(read(&key).map_err(explain).map(|archive| (archive, key)))
                })?;
                keys.insert(None, key);
                archive
            }
            archive => archive.map_err(explain)?,
        };
        ensure!(
            archive.files.len() <= MAX_FILES,
            "More than {MAX_FILES} entries in archive"
        );
        let mut places: Vec<Option<Place>> = vec![];
        for (i, file) in archive.files.iter().enumerate() {
            ensure!(!cancel(), "Cancelled");
            let block = archive.stream_map.file_block_index[i].filter(|_| file.has_stream);
            let checksum = file.has_crc.then_some(file.crc as u32);
            places.push(block.map(|block| {
                let last = places.iter().rev().flatten().next();
                let start = last
                    .filter(|last| last.block == block)
                    .map_or(0, Place::end);
                Place {
                    block,
                    start,
                    // No block is that large.
                    size: file.size.min(u64::MAX - start),
                    checksum,
                }
            }));
            if file.is_directory {
                continue;
            }
            // Programs for Unix put its mode there.
            let attributes = Some(file.windows_attributes).filter(|n| n & 0x8000 != 0);
            let mode = attributes.map_or(0, |n| n >> 16);
            let item = Item {
                size: file.size,
                locked: (block.is_some() && archive.is_file_encrypted(i)).then_some(aes),
                link: mode & 0o170000 == 0o120000,
                executable: mode & 0o170000 == 0o100000 && mode & 0o111 != 0,
                checksum: if block.is_some() { checksum } else { Some(0) },
            };
            add(&file.name, item, i as u64)?;
        }
        // One damaged file would otherwise end the whole block.
        for file in &mut archive.files {
            file.has_crc = false;
        }
        Ok(Self {
            packed: Arc::new(Packed {
                input,
                archive,
                places,
            }),
            secret: secret || !keys.is_empty(),
            keys: Mutex::new(keys),
            solid: Default::default(),
        })
    }

    pub fn member(
        &self,
        index: usize,
        name: &Arc<str>,
        passwords: &Passwords,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Source> {
        let packed = &self.packed;
        let Some(place) = &packed.places[index] else {
            return Ok(Source::bytes(vec![]));
        };
        let (block, size) = (place.block, place.size);
        packed.supported(block)?;
        let locked = packed.archive.is_file_encrypted(index);
        let key = match locked {
            true => self.key(block, name, passwords, cancel)?,
            false => Password::empty(),
        };
        let secret = self.secret || locked;
        let files = packed.places.iter().flatten();
        let alone = files.filter(|place| place.block == block).nth(1).is_none();
        let mut source = if alone {
            let packed = packed.clone();
            unpack(size, cancel, move |out, cancel| {
                packed.decode(block, &key, |index, reader| {
                    packed.file(index, reader, |data| {
                        ensure!(!cancel(), "Cancelled");
                        out.write_all(data)?;
                        Ok(true)
                    })
                })
            })?
        } else {
            loop {
                let solid = self.solid(place, key.clone(), secret);
                // For lack of room, it may have been dropped just now.
                if let Some(source) = solid.file(index, cancel)? {
                    break source;
                }
            }
        };
        source.secret = secret;
        Ok(source)
    }

    fn key(
        &self,
        block: usize,
        name: &Arc<str>,
        passwords: &Passwords,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Password> {
        let known = self.keys.lock().unwrap().clone();
        if let Some(key) = known.get(&Some(block)) {
            return Ok(key.clone());
        }
        let locked = Locked::with(Some(Cipher::Aes(256).to_string()), Some(name.clone()));
        let key = passwords.open(locked, |password| {
            let key = Password::from(password);
            // It takes a while to work out what is derived from one.
            let key = known
                .values()
                .find(|known| **known == key)
                .cloned()
                .unwrap_or(key);
            let opened = self.packed.opens(block, &key, cancel);
            ensure!(!cancel(), "Cancelled");
            attempt(opened.map(|()| key))
        })?;
        self.keys.lock().unwrap().insert(Some(block), key.clone());
        Ok(key)
    }

    /// The block with this file, unpacked up to some place before it.
    fn solid(&self, place: &Place, key: Password, secret: bool) -> Arc<Solid> {
        let mut all = self.solid.lock().unwrap();
        let found = all.iter().position(|solid| {
            solid.block == place.block && solid.shared.state().from <= place.start
        });
        let solid = match found {
            Some(i) => all.remove(i),
            None => {
                all.retain(|solid| solid.block != place.block);
                let spool = match secret {
                    true => Spool::secret,
                    false => || Spool::holding(HELD),
                };
                Solid::start(&self.packed, place.block, key, spool)
            }
        };
        all.insert(0, solid.clone());
        all.truncate(BLOCKS);
        solid
    }
}

// Whether it was the password that is to blame.
fn attempt<T>(result: Result<T>) -> Result<Attempt<T>> {
    match result {
        Ok(found) => Ok(Attempt::Opened(found)),
        Err(error) if error.is::<Unable>() => Err(error),
        Err(error) => match error.downcast_ref::<io::Error>() {
            Some(io) if io.raw_os_error().is_some() => Err(error),
            _ => Ok(Attempt::Doubtful(error)),
        },
    }
}

/// A block of several files. A thread unpacks it as far as somebody reads, and
/// ends with the last one who could.
struct Solid {
    block: usize,
    packed: Arc<Packed>,
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

// All places are counted from the start of the block.
struct State {
    wanted: u64,
    end: u64,
    /// What was unpacked, from some place on.
    kept: Spool,
    from: u64,
    spool: fn() -> Spool,
    // Files before this one are complete.
    file: usize,
    // Up to where a file can be read, and why no further.
    broken: HashMap<usize, (u64, String)>,
    // The same for the one that ended it all.
    failed: Option<String>,
    closed: bool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Returns false once nobody can want it any more.
    fn push(&self, packed: &Packed, file: usize, data: &[u8]) -> Result<bool> {
        let idle = |state: &mut State| !state.closed && state.end >= state.wanted;
        let mut state = self.changed.wait_while(self.state(), idle).unwrap();
        if state.closed {
            return Ok(false);
        }
        let place = packed.places[file].as_ref();
        if let Some(place) = place.filter(|place| place.start == state.end)
            && !state.kept.fits(place.size)?
        {
            // Without room for all of the block, go on with this file alone.
            state.kept = (state.spool)();
            state.from = state.end;
        }
        if let Err(error) = state.kept.write_all(data) {
            let end = state.end;
            state.broken.insert(file, (end, error.to_string()));
            state.kept = (state.spool)();
            state.from = end;
            state.kept.write_all(data)?;
        }
        state.end += data.len() as u64;
        self.changed.notify_all();
        Ok(true)
    }

    fn run(&self, packed: &Packed, block: usize, key: &Password) -> Result<()> {
        packed.decode(block, key, |index, reader| {
            self.state().file = index;
            let mut broken = None;
            let more = packed.file(index, reader, |data| self.push(packed, index, data));
            let more = more.or_else(|error| {
                // It is complete but not what it should be, and those after it
                // can still be fine.
                let place = packed.places[index].as_ref();
                let end = self.state().end;
                if place.is_none_or(|place| place.end() != end) {
                    return Err(error);
                }
                broken = Some((end, format!("{error:#}")));
                Ok(true)
            })?;
            let mut state = self.state();
            if let Some(broken) = broken {
                state.broken.entry(index).or_insert(broken);
            }
            state.file = index + usize::from(more);
            self.changed.notify_all();
            Ok(more)
        })
    }
}

impl Solid {
    fn start(packed: &Arc<Packed>, block: usize, key: Password, spool: fn() -> Spool) -> Arc<Self> {
        let state = State {
            wanted: 0,
            end: 0,
            kept: spool(),
            from: 0,
            spool,
            file: packed.archive.stream_map.block_first_file_index[block],
            broken: Default::default(),
            failed: None,
            closed: false,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
        });
        let solid = Arc::new(Self {
            block,
            packed: packed.clone(),
            shared: shared.clone(),
        });
        let packed = packed.clone();
        std::thread::spawn(move || {
            let run = crate::work::answer(|| shared.run(&packed, block, &key));
            if let Err(error) = run {
                shared.state().failed = Some(error);
                shared.changed.notify_all();
            }
        });
        solid
    }

    /// Up to where a file can be read for now. An error is for what follows.
    fn reached(&self, state: &State, index: usize) -> (u64, Option<Result<(), String>>) {
        let place = self.packed.places[index].as_ref().unwrap();
        if let Some((end, error)) = state.broken.get(&index) {
            return (*end, Some(Err(error.clone())));
        }
        let end = state.end.clamp(place.start, place.end());
        let done = match &state.failed {
            _ if state.file > index => Some(Ok(())),
            Some(error) if state.file == index || state.end == 0 => Some(Err(error.clone())),
            Some(error) => {
                let name = &self.packed.archive.files[state.file].name;
                Some(Err(format!("{error}, in {name}, which comes before it")))
            }
            None => None,
        };
        (end, done)
    }

    /// Nothing if it was there and is no longer.
    fn file(self: Arc<Self>, index: usize, cancel: &dyn Fn() -> bool) -> Result<Option<Source>> {
        let place = self.packed.places[index].as_ref().unwrap();
        let (start, size) = (place.start, place.size);
        let near = match size <= SMALL_FILE {
            true => place.end(),
            false => start + HEAD,
        };
        let mut state = self.shared.state();
        let done = loop {
            let (end, done) = self.reached(&state, index);
            if done.is_some() || end >= near && size > SMALL_FILE {
                break done;
            }
            if cancel() {
                // Others say again what they want.
                state.wanted = state.end;
                self.shared.changed.notify_all();
                bail!("Cancelled");
            }
            self.want(&mut state, near);
            // Nothing announces that the answer is no longer wanted.
            let pause = std::time::Duration::from_millis(5);
            state = self.shared.changed.wait_timeout(state, pause).unwrap().0;
        };
        let Some(start) = start.checked_sub(state.from) else {
            return match done {
                Some(Err(error)) => bail!(error),
                _ => Ok(None),
            };
        };
        let store = state.kept.reader().after(start);
        drop(state);
        let source = match done {
            Some(Ok(())) => Source::part(store, size),
            Some(Err(error)) if size <= SMALL_FILE => bail!(error),
            _ => {
                let rest = Rest {
                    solid: self,
                    index,
                    store,
                    at: 0,
                };
                Source::from_input(Input::Entry(Box::new(Decoder::new(rest))), size)
            }
        };
        source.map(Some)
    }

    fn want(&self, state: &mut State, to: u64) {
        if to > state.wanted {
            state.wanted = to;
            self.shared.changed.notify_all();
        }
    }
}

impl Drop for Solid {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.changed.notify_all();
    }
}

/// A file while it is unpacked.
struct Rest {
    solid: Arc<Solid>,
    index: usize,
    store: Store,
    at: u64,
}

impl Read for Rest {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let place = self.solid.packed.places[self.index].as_ref().unwrap();
        let at = place.start + self.at;
        let ahead = (at + AHEAD).min(place.end());
        let mut state = self.solid.shared.state();
        let end = loop {
            let (end, done) = self.solid.reached(&state, self.index);
            if end > at {
                break end;
            }
            match done {
                Some(Ok(())) => return Ok(0),
                Some(Err(error)) => return Err(io::Error::other(error)),
                None => (),
            }
            self.solid.want(&mut state, ahead);
            state = self.solid.shared.changed.wait(state).unwrap();
        };
        self.solid.want(&mut state, ahead);
        drop(state);
        let n = (end - at).min(buf.len() as u64) as usize;
        self.store.read(&mut buf[..n], self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::archive::{Directory, Row};
    use sevenz_rust2::{
        ArchiveEntry, ArchiveWriter, EncoderConfiguration, SourceReader,
        encoder_options::AesEncoderOptions,
    };
    use std::io::Cursor;

    type Files<'a> = &'a [(&'a str, &'a [u8])];

    fn pack(solid: bool, methods: Vec<EncoderConfiguration>, files: Files) -> Vec<u8> {
        let mut writer = ArchiveWriter::new(Cursor::new(vec![])).unwrap();
        // Otherwise the list is encrypted as soon as anything else is.
        writer.set_encrypt_header(files.iter().any(|(name, _)| name.contains("secret")));
        writer.set_content_methods(methods);
        let entries = files.iter().map(|(name, _)| ArchiveEntry::new_file(name));
        let readers = files.iter().map(|(_, data)| *data);
        if solid {
            let readers = readers.map(SourceReader::new).collect();
            writer
                .push_archive_entries(entries.collect(), readers)
                .unwrap();
        } else {
            for (entry, reader) in entries.zip(readers) {
                writer.push_archive_entry(entry, Some(reader)).unwrap();
            }
        }
        writer.finish().unwrap().into_inner()
    }

    fn aes(password: &str, method: EncoderMethod) -> Vec<EncoderConfiguration> {
        let mut options = AesEncoderOptions::new(password.into());
        options.num_cycles_power = 4;
        vec![options.into(), method.into()]
    }

    fn lzma() -> Vec<EncoderConfiguration> {
        vec![EncoderMethod::LZMA2.into()]
    }

    fn open(versions: [Option<&[u8]>; 2], passwords: &Passwords) -> Result<Arc<Directory>> {
        let sources = versions.map(|data| Some(Source::bytes(data?.to_vec())));
        Directory::open(sources, Default::default(), passwords, &|| false)
    }

    fn read(dir: &Directory, name: &str, side: usize) -> Result<Source> {
        Ok(dir.member(name, side, &|| false)?.unwrap())
    }

    fn locked<T>(result: Result<T>) -> Locked {
        result.err().unwrap().downcast().unwrap()
    }

    fn changes(dir: &Directory) -> String {
        dir.rows.iter().map(Row::change).collect()
    }

    // The list on its own, without the names of a directory around it.
    fn list(data: Vec<u8>) -> Result<Seven> {
        let input = Source::bytes(data).seekable(&|| false)?;
        let passwords = Passwords::default();
        Seven::list(input, false, &passwords, &mut |_, _, _| Ok(()), &|| false)
    }

    fn noise(len: u32) -> Vec<u8> {
        let words = (0..len / 4).map(|i| i.wrapping_mul(0x9e37_79b9) ^ i >> 7);
        words.flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn a_solid_block_is_unpacked_once_and_only_as_far_as_needed() -> Result<()> {
        let large = noise(SMALL_FILE as u32 * 4);
        let files: [(&str, &[u8]); 5] = [
            ("a", b"first"),
            ("b", &large),
            ("c", b"third"),
            ("d", &large),
            ("e", b"last"),
        ];
        let seven = list(pack(true, vec![EncoderMethod::COPY.into()], &files))?;
        let (name, passwords) = ("".into(), Passwords::default());
        let read = |i: usize| seven.member(i, &name, &passwords, &|| false);
        let end = || {
            let all = seven.solid.lock().unwrap();
            assert_eq!(all.len(), 1);
            all[0].shared.state().end
        };
        assert_eq!(read(0)?.all()?, b"first");
        assert!(end() <= 65536 + 5);
        // The start of a large one is there before the rest.
        let mut source = read(1)?;
        assert!(matches!(source.input, Input::Entry(_)));
        assert!(end() < large.len() as u64 / 2);
        assert!(source.all()? == large);
        assert_eq!(read(2)?.all()?, b"third");
        let before = end();
        assert!(before < large.len() as u64 * 3 / 2);
        let mut source = read(1)?;
        assert!(matches!(source.input, Input::Part(..)));
        assert!(source.all()? == large);
        assert_eq!(read(0)?.all()?, b"first");
        assert_eq!(end(), before);
        assert_eq!(read(4)?.all()?, b"last");
        assert!(read(3)?.all()? == large);
        Ok(())
    }

    #[test]
    fn a_solid_block_without_enough_room_can_still_be_read() -> Result<()> {
        let parts: Vec<_> = (1..=6).map(|i| vec![i; 100_000]).collect();
        let names = ["a", "b", "c", "d", "e", "f"];
        let files: Vec<_> = names
            .into_iter()
            .zip(parts.iter().map(|p| &p[..]))
            .collect();
        let seven = list(pack(true, lzma(), &files))?;
        let solid = Solid::start(&seven.packed, 0, Password::empty(), || {
            Spool::full_after(250_000)
        });
        let read = |i: usize| solid.clone().file(i, &|| false);
        for (i, part) in parts.iter().enumerate() {
            assert!(read(i)?.unwrap().all()? == *part);
        }
        // It has to be unpacked again.
        assert!(read(0)?.is_none());
        let solid = Solid::start(&seven.packed, 0, Password::empty(), || {
            Spool::full_after(80_000)
        });
        let error = solid.file(1, &|| false).err().unwrap().to_string();
        assert!(error.starts_with("Stopped after"), "{error}");
        Ok(())
    }

    #[test]
    fn a_damaged_file_leaves_the_others() -> Result<()> {
        let large = noise(SMALL_FILE as u32 * 2);
        let files: [(&str, &[u8]); 4] = [
            ("a", b"first"),
            ("b", b"second"),
            ("c", &large),
            ("d", b"last"),
        ];
        let whole = pack(true, vec![EncoderMethod::COPY.into()], &files);
        let mut data = whole.clone();
        // The contents start after the header.
        data[32 + 5] ^= 1;
        data[32 + 11 + large.len() - 1] ^= 1;
        let dir = open([None, Some(&data)], &Passwords::default())?;
        let error = read(&dir, "b", 1).err().unwrap().to_string();
        assert_eq!(error, "The checksum doesn’t match");
        assert_eq!(read(&dir, "a", 1)?.all()?, b"first");
        assert_eq!(read(&dir, "d", 1)?.all()?, b"last");
        let error = read(&dir, "c", 1)?.all().unwrap_err().to_string();
        assert_eq!(error, "The checksum doesn’t match");

        // What is compressed ends at the first error.
        let some: Vec<_> = noise(200_000).iter().map(|byte| byte & 7).collect();
        let files = [files[0], files[1], ("c", &some[..]), files[3]];
        let mut data = pack(true, lzma(), &files);
        let middle = data.len() / 2;
        data[middle..][..64].fill(0xff);
        let dir = open([None, Some(&data)], &Passwords::default())?;
        assert_eq!(read(&dir, "b", 1)?.all()?, b"second");
        let error = read(&dir, "d", 1).err().unwrap().to_string();
        assert!(error.ends_with("in c, which comes before it"), "{error}");

        let cut = open(
            [None, Some(&whole[..whole.len() / 2])],
            &Passwords::default(),
        );
        let error = format!("{:#}", cut.err().unwrap());
        assert!(error.ends_with("the end is missing"), "{error}");
        Ok(())
    }

    #[test]
    fn versions_are_compared_by_their_checksums() -> Result<()> {
        let old: Files = &[("changed", b"old"), ("gone", b""), ("same", b"same")];
        let new: Files = &[("added", b""), ("changed", b"new"), ("same", b"same")];
        let old = pack(true, aes("one", EncoderMethod::LZMA2), old);
        let new = pack(false, aes("two", EncoderMethod::PPMD), new);
        let passwords = Passwords::default();
        let dir = open([Some(&old), Some(&new)], &passwords)?;
        assert_eq!((changes(&dir).as_str(), dir.unknown), ("AMD=", 0));
        for (side, password, text) in [(0, "one", b"old"), (1, "two", b"new")] {
            let error = locked(read(&dir, "changed", side));
            assert_eq!(error.to_string(), "Encrypted with AES-256");
            passwords.enter("three".into());
            assert!(locked(read(&dir, "changed", side)).problem.is_some());
            passwords.enter(password.into());
            assert_eq!(read(&dir, "changed", side)?.all()?, text);
        }
        Ok(())
    }

    #[test]
    fn nothing_of_what_was_encrypted_goes_into_a_file() -> Result<()> {
        let large = vec![b'a'; HELD as usize + 1];
        let data = pack(
            true,
            vec![EncoderMethod::COPY.into()],
            &[("first", &large), ("last", b"text")],
        );
        for secret in [true, false] {
            let input = Source::bytes(data.clone()).seekable(&|| false)?;
            let passwords = Passwords::default();
            let seven = Seven::list(input, secret, &passwords, &mut |_, _, _| Ok(()), &|| false)?;
            let source = seven.member(1, &"last".into(), &passwords, &|| false)?;
            assert_eq!(source.secret, secret);
            assert_eq!(source.input.store()?.unwrap().on_disk(), !secret);
        }
        let inner = pack(true, lzma(), &[("first", b"more"), ("last", b"text")]);
        let middle = pack(false, lzma(), &[("inner.7z", &inner)]);
        for method in [EncoderMethod::COPY, EncoderMethod::LZMA2] {
            for name in ["middle.7z", "secret.7z"] {
                let outer = pack(false, aes("pw", method), &[(name, &middle)]);
                let passwords = Passwords::default();
                if name == "secret.7z" {
                    let error = locked(open([None, Some(&outer)], &passwords));
                    assert!(error.entry.is_none());
                }
                passwords.enter("pw".into());
                let mut dir = open([None, Some(&outer)], &passwords)?;
                for name in [name, "inner.7z"] {
                    let source = read(&dir, name, 1)?;
                    assert!(source.secret);
                    dir = Directory::open(
                        [None, Some(source)],
                        Default::default(),
                        &passwords,
                        &|| false,
                    )?;
                }
                let mut source = read(&dir, "last", 1)?;
                assert!(source.secret);
                assert_eq!(source.all()?, b"text");
            }
        }
        Ok(())
    }

    #[test]
    fn a_method_that_cannot_be_read_is_named() -> Result<()> {
        // Written by 7-Zip.
        let data = b"\
            \x37\x7a\xbc\xaf\x27\x1c\x00\x04\x2b\x3b\x49\xe8\x10\x00\x00\x00\x00\x00\
            \x00\x00\x36\x00\x00\x00\x00\x00\x00\x00\x25\x81\xc5\x65\x2b\xce\xcf\x4d\
            \x55\x28\x49\xad\x28\xd1\x51\x20\xc0\xe4\x02\x00\x01\x04\x06\x00\x01\x09\
            \x10\x00\x07\x0b\x01\x00\x01\x03\x04\x01\x09\x0c\x2b\x00\x08\x0a\x01\x57\
            \xcc\xe0\x18\x00\x00\x05\x01\x19\x0c\x00\x00\x00\x00\x00\x00\x00\x00\x00\
            \x00\x00\x00\x11\x05\x00\x61\x00\x00\x00\x00\x00\
        ";
        let dir = open([None, Some(data)], &Passwords::default())?;
        let error = read(&dir, "a", 1).err().unwrap().to_string();
        assert_eq!(error, "Compression method not supported: DEFLATE64");
        Ok(())
    }
}
