//! Files as the other computer has them. What was read stays in memory for a
//! while, so the same version isn't sent twice. Anything large only comes if
//! the reader asks for it.
use super::{Asked, Cancel, Connection, reach, unexpected};
use crate::{
    document::{self, Mode, Request},
    files::Files,
    git::Snapshot,
    host,
    pages::{Source, Spool},
    stdio::messages::{Ask, File, Named, PART, Say, Scope, WHOLE},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// Of what came by itself.
const MEMORY: usize = 32 << 20;
// Of what was downloaded, apart from the last two, which can be compared.
const DOWNLOADS: u64 = 512 << 20;
// A file that nobody has opened yet.
const AHEAD: usize = 128 << 10;
// How long a part of a download may take.
const SOON: Duration = Duration::from_millis(100);

/// The file is too large to load without asking.
#[derive(Debug)]
pub struct Withheld {
    pub host: String,
    /// Of both versions, as far as they were asked for.
    pub sizes: [Option<u64>; 2],
}

impl fmt::Display for Withheld {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let limit = WHOLE >> 20;
        write!(f, "Files over {limit} MiB aren’t loaded by themselves")
    }
}

/// There is no such file over there.
#[derive(Debug)]
pub struct Gone;

impl std::error::Error for Gone {}
impl std::error::Error for Withheld {}

impl fmt::Display for Gone {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("File not found")
    }
}

/// Where a file is: in a folder on disk, or in a comparison if there is one.
#[derive(Clone, Copy)]
pub struct At<'a> {
    root: &'a Path,
    s: Option<&'a Snapshot>,
}

impl<'a> From<&'a Files> for At<'a> {
    fn from(files: &'a Files) -> Self {
        Self {
            root: files.root(),
            s: files.comparison().map(Arc::as_ref),
        }
    }
}

impl<'a> From<&'a Snapshot> for At<'a> {
    fn from(s: &'a Snapshot) -> Self {
        Self {
            root: &s.root,
            s: Some(s),
        }
    }
}

impl<'a> From<&'a Path> for At<'a> {
    fn from(root: &'a Path) -> Self {
        Self { root, s: None }
    }
}

impl<'a> At<'a> {
    fn host(&self) -> Result<&'a str> {
        let (host, _) = host::split(self.root).context("This is not on another computer")?;
        Ok(host)
    }

    pub(super) fn scope(&self) -> Result<Scope> {
        Ok(match self.s {
            None => Scope::Folder(super::there(self.root)),
            Some(s) => {
                let (follow, scan) = s.there.context("Not connected yet")?;
                Scope::Scan { follow, scan }
            }
        })
    }

    fn scan(&self) -> Option<(u64, u64)> {
        self.s?.there
    }

    fn kind(&self, path: &str) -> char {
        let change = self.s.and_then(|s| s.changes.get(path));
        change.map_or('=', |change| change.kind)
    }

    fn named(&self, key: &Key) -> Result<Named> {
        Ok(Named {
            scope: self.scope()?,
            path: key.path.clone(),
            base: key.base,
            // What is inside an archive is read here.
            members: vec![],
        })
    }
}

#[derive(Clone, PartialEq)]
struct Key {
    root: PathBuf,
    path: String,
    base: bool,
}

#[derive(Clone)]
enum Data {
    Memory(Arc<Vec<u8>>),
    File(Arc<std::fs::File>),
}

#[derive(Clone)]
struct Held {
    key: Key,
    // The scan that it belongs to. A file on disk can change without one.
    scan: Option<(u64, u64)>,
    file: Arc<File>,
    // None if it is too large.
    data: Option<Data>,
}

impl Held {
    fn size(&self) -> u64 {
        match &self.data {
            Some(Data::Memory(data)) => data.len() as u64,
            Some(Data::File(_)) => self.file.size.unwrap_or(0),
            None => 0,
        }
    }

    fn downloaded(&self) -> bool {
        matches!(self.data, Some(Data::File(_)))
    }

    fn source(&self, host: &str) -> Result<Source> {
        let mut source = match &self.data {
            Some(Data::Memory(data)) => Source::bytes(data.to_vec()),
            Some(Data::File(file)) => Source::file(file.try_clone()?)?,
            None => bail!(Withheld {
                host: host.into(),
                sizes: [None, self.file.size],
            }),
        };
        source.link = self.file.pointer;
        Ok(source)
    }
}

/// What arrived of a download that was interrupted.
struct Partial {
    key: Key,
    version: u64,
    size: Option<u64>,
    spool: Spool,
    done: u64,
}

#[derive(Default)]
pub struct Cache {
    // The latest first.
    held: Mutex<VecDeque<Held>>,
    partial: Mutex<Option<Partial>>,
    progress: Mutex<Option<Progress>>,
}

#[derive(Clone)]
struct Progress {
    root: PathBuf,
    path: String,
    done: u64,
    total: u64,
}

/// What was read stays when the connection is lost, so that the next one only
/// has to bring what changed.
pub(super) fn cache(host: &str) -> Arc<Cache> {
    static CACHES: Mutex<BTreeMap<String, Arc<Cache>>> = Mutex::new(BTreeMap::new());
    CACHES
        .lock()
        .unwrap()
        .entry(host.into())
        .or_default()
        .clone()
}

impl Cache {
    fn get(&self, key: &Key) -> Option<Held> {
        let mut held = self.held.lock().unwrap();
        let i = held.iter().position(|h| h.key == *key)?;
        let found = held.remove(i)?;
        held.push_front(found.clone());
        Some(found)
    }

    fn put(&self, new: Held) {
        let mut held = self.held.lock().unwrap();
        held.retain(|h| h.key != new.key);
        held.push_front(new);
        let (mut memory, mut downloads, mut count) = (0, 0, 0);
        held.retain(|h| {
            if h.downloaded() {
                downloads += h.size();
                count += 1;
                count <= 2 || downloads <= DOWNLOADS
            } else {
                // Also bounds how many there are.
                memory += h.size() as usize + 1024;
                memory <= MEMORY
            }
        });
    }
}

/// A file that is asked for, or is here already.
struct Wanted<'a> {
    at: At<'a>,
    key: Key,
    limit: usize,
    held: Option<Held>,
    // None if what is here is current.
    asked: Option<Asked>,
}

impl<'a> Wanted<'a> {
    fn new(
        connection: &Arc<Connection>,
        at: At<'a>,
        path: &str,
        base: bool,
        limit: usize,
    ) -> Result<Self> {
        let key = Key {
            root: at.root.into(),
            path: path.into(),
            base,
        };
        let held = connection.files.get(&key);
        let scan = at.scan();
        let current = |held: &Held| scan.is_some() && held.scan == scan;
        let asked = match held.as_ref().filter(|held| current(held)) {
            Some(_) => None,
            None => Some(connection.ask(Ask::Read {
                file: at.named(&key)?,
                limit,
                known: held.as_ref().map(|held| held.file.version),
            })?),
        };
        Ok(Self {
            at,
            key,
            limit,
            held,
            asked,
        })
    }

    fn wait(mut self, connection: &Connection, cancel: Cancel) -> Result<Held> {
        let Some(asked) = &mut self.asked else {
            return self.held.context("Nothing to read");
        };
        let (file, body) = match asked.next(cancel)? {
            (Say::File(file), body) => (file, body),
            (Say::Missing, _) => bail!(Gone),
            _ => bail!(unexpected()),
        };
        let data = match file.whole {
            _ if file.same => self.held.and_then(|held| held.data),
            true => Some(Data::Memory(body.into())),
            false => None,
        };
        let held = Held {
            scan: self.at.scan(),
            key: self.key,
            file: file.into(),
            data,
        };
        // It may only have been too large for a look ahead.
        if held.data.is_some() || self.limit >= WHOLE {
            connection.files.put(held.clone());
        }
        Ok(held)
    }
}

/// One version of a file under the name that it has there.
pub fn source<'a>(at: impl Into<At<'a>>, path: &str, base: bool, cancel: Cancel) -> Result<Source> {
    let at = at.into();
    let path = at.s.and_then(|s| s.path_key(path, base)).unwrap_or(path);
    let held = look(at, path, [base, !base], cancel)?;
    let held = held
        .into_iter()
        .flatten()
        .next()
        .context("Nothing to read")?;
    held?.source(at.host()?)
}

type Both = [Option<Result<Held>>; 2];

// What is here already takes no connection.
fn look(at: At, path: &str, sides: [bool; 2], cancel: Cancel) -> Result<Both> {
    let cache = cache(at.host()?);
    let known = || {
        let mut both = [None, None];
        for (side, held) in both.iter_mut().enumerate().filter(|(i, _)| sides[*i]) {
            let key = Key {
                root: at.root.into(),
                path: path.into(),
                base: side == 0,
            };
            let found = cache.get(&key).filter(|found| found.scan == at.scan())?;
            *held = Some(Ok(found));
        }
        Some(both)
    };
    if at.s.is_some()
        && let Some(both) = known()
    {
        return Ok(both);
    }
    let connection = match reach(at.root, cancel) {
        Ok((connection, _)) => connection,
        Err(e) if cancel() => return Err(e),
        // A file on disk may have changed since, but nobody can tell now.
        Err(e) => return known().ok_or(e),
    };
    Ok(both(&connection, at, path, sides, WHOLE)?.map(|wanted| {
        let wanted = wanted?;
        Some(wanted.wait(&connection, cancel))
    }))
}

/// Both versions of what is about to be opened. They are asked for together,
/// so it takes one round trip, and also decide together whether to load.
pub fn sources(
    files: &Files,
    path: &str,
    sides: [bool; 2],
    download: bool,
    cancel: Cancel,
) -> Result<[Option<Source>; 2]> {
    let at = At::from(files);
    let host = at.host()?;
    let mut held = look(at, path, sides, cancel)?;
    let mut large = [None, None];
    for (side, held) in held.iter().enumerate() {
        if let Some(Ok(held)) = held
            && held.data.is_none()
        {
            large[side] = Some(held.file.size.unwrap_or(0));
        }
    }
    let any = large.iter().any(Option::is_some);
    ensure!(
        !any || download,
        Withheld {
            host: host.into(),
            sizes: large,
        }
    );
    if any {
        let (connection, _) = reach(at.root, cancel)?;
        let mut progress = Progress {
            root: at.root.into(),
            path: path.into(),
            done: 0,
            total: large.iter().flatten().sum(),
        };
        let mut held = held.iter_mut().flatten().flatten();
        let result: Result<()> = held.try_for_each(|held| {
            if held.data.is_none() {
                fetch(&connection, at, held, &mut progress, cancel)?;
            }
            Ok(())
        });
        *connection.files.progress.lock().unwrap() = None;
        result?;
    }
    let mut sources = [None, None];
    for (side, held) in held.into_iter().enumerate() {
        if let Some(held) = held {
            let source = held.and_then(|held| held.source(host));
            sources[side] = Some(source.context(document::Side(side))?);
        }
    }
    Ok(sources)
}

fn both<'a>(
    connection: &Arc<Connection>,
    at: At<'a>,
    path: &str,
    sides: [bool; 2],
    limit: usize,
) -> Result<[Option<Wanted<'a>>; 2]> {
    let mut wanted = [None, None];
    for (side, wanted) in wanted.iter_mut().enumerate().filter(|(i, _)| sides[*i]) {
        *wanted = Some(Wanted::new(connection, at, path, side == 0, limit)?);
    }
    Ok(wanted)
}

/// Get what is likely to be opened next, unless it is large.
pub fn ahead(request: &Request, cancel: Cancel) -> Result<()> {
    let at = At::from(&request.files);
    let (connection, _) = reach(at.root, cancel)?;
    let sides = request.mode.sides(at.kind(&request.path));
    let wanted = both(&connection, at, &request.path, sides, AHEAD)?;
    for wanted in wanted.into_iter().flatten() {
        wanted.wait(&connection, cancel)?;
    }
    Ok(())
}

// A download goes on where an earlier one of the same version stopped.
fn fetch(
    connection: &Arc<Connection>,
    at: At,
    held: &mut Held,
    progress: &mut Progress,
    cancel: Cancel,
) -> Result<()> {
    let cache = &connection.files;
    let mut asked = connection.ask(Ask::Download {
        file: at.named(&held.key)?,
    })?;
    let (Say::File(file), _) = asked.next(cancel)? else {
        bail!(unexpected());
    };
    let before = cache.partial.lock().unwrap().take();
    let before = before.filter(|p| p.key == held.key && p.version == file.version);
    let mut partial = before.unwrap_or_else(|| Partial {
        key: held.key.clone(),
        version: file.version,
        size: file.size,
        spool: Spool::default(),
        done: 0,
    });
    let start = progress.done;
    let result = receive(connection, asked.id, &mut partial, cancel, |done| {
        progress.done = start + done;
        *cache.progress.lock().unwrap() = Some(progress.clone());
    });
    if let Err(e) = result {
        *cache.partial.lock().unwrap() = Some(partial);
        return Err(e);
    }
    let size = Some(partial.done);
    held.data = Some(Data::File(partial.spool.finish()?.into()));
    held.file = File { size, ..file }.into();
    cache.put(held.clone());
    Ok(())
}

fn receive(
    connection: &Arc<Connection>,
    of: u64,
    partial: &mut Partial,
    cancel: Cancel,
    mut report: impl FnMut(u64),
) -> Result<()> {
    let mut next = partial.done;
    let mut coming = VecDeque::new();
    // Ask for as much as arrives in a moment. Whatever else the reader wants
    // meanwhile has to wait for what is already on the way.
    let mut count = 16 << 10;
    let mut last = Instant::now();
    loop {
        report(partial.done);
        // More at a time keep a distant computer busy, if the line is quick.
        let several = if count < PART { 2 } else { 4 };
        while coming.len() < several && partial.size.is_none_or(|size| next < size) {
            let from = next;
            coming.push_back((count, connection.ask(Ask::More { of, from, count })?));
            next += count as u64;
        }
        let Some((asked, mut part)) = coming.pop_front() else {
            break;
        };
        let (Say::Bytes { size, .. }, body) = part.next(cancel)? else {
            bail!(unexpected());
        };
        partial.size = partial.size.or(size);
        let took = last.elapsed();
        last = Instant::now();
        if took < SOON {
            count = (2 * count).min(PART);
        } else if took > 3 * SOON {
            count = (count / 2).max(4 << 10);
        }
        if body.is_empty() {
            break;
        }
        partial.spool.write_all(&body)?;
        partial.done += body.len() as u64;
        if body.len() < asked {
            break;
        }
    }
    let complete = partial.size.is_none_or(|size| size == partial.done);
    ensure!(complete, "The file changed on the way");
    Ok(())
}

/// How much of a download has arrived, in bytes and of how many.
pub fn downloading(root: &Path, path: &str) -> Option<(u64, u64)> {
    let connection = super::ready(host::split(root)?.0)?;
    let progress = connection.files.progress.lock().unwrap().clone()?;
    let same = progress.root == root && progress.path == path;
    same.then_some((progress.done, progress.total))
}

/// Where a file that was just read leads if it is a link.
pub fn link(files: &Files, path: &str, mode: Mode) -> Option<document::Link> {
    let at = At::from(files);
    let connection = super::ready(host::split(at.root)?.0)?;
    let key = Key {
        root: at.root.into(),
        path: path.into(),
        base: mode == Mode::Previous || at.kind(path) == 'D',
    };
    let mut link = connection.files.get(&key)?.file.link.clone()?;
    link.file = link.file.map(|file| connection.here_path(&file));
    Some(link)
}

pub fn converts_endings(root: &Path, path: &str) -> bool {
    let converts = || -> Result<bool> {
        let cancel = &|| false;
        let (connection, root) = reach(root, cancel)?;
        let path = path.into();
        let answer = connection.get(Ask::Converts { root, path }, cancel)?;
        Ok(matches!(answer.0, Say::Converts(true)))
    };
    converts().unwrap_or(false)
}
