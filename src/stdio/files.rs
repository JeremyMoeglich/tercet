//! Reading and writing single files. A small one goes over as it is, for the
//! window to decode. Of a large one only the parts that are asked for do.
use super::{
    Answer, Caller, Open,
    messages::{File, Item, Lines, Named, Say},
};
use crate::{
    app::save,
    document::{self, Mode, Request},
    files::{self, Files},
    find,
    format::FileInfo,
    git,
    pages::{
        self, Book, HEX_BYTES, SMALL_FILE, Source, Versions,
        archive::{self, Directory},
        utf16_units,
    },
};
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    ops::Range,
    path::Path,
    sync::Arc,
};

type Edit = [Range<usize>; 2];

fn source(call: &Caller, file: Named) -> Result<(Request, Source, String)> {
    let files = call.server.files(&file.scope)?;
    let mode = [Mode::Current, Mode::Previous][usize::from(file.base)];
    let request = || {
        let mut request = Request::new(files.clone(), file.path.clone(), mode);
        request.members = file.members.iter().map(|m| m.as_str().into()).collect();
        request
    };
    let side = usize::from(!file.base);
    let (source, name) = document::stored(request(), side, || call.stopped())?;
    Ok((request(), source, name))
}

fn part(count: usize) -> usize {
    count.min(SMALL_FILE as usize)
}

pub fn read(call: &Caller, file: Named, limit: usize, known: Option<u64>) -> Result<Answer> {
    let (scope, path) = (file.scope.clone(), file.path.clone());
    let (request, mut source, name) = match source(call, file) {
        Err(_) if call.server.files(&scope)?.missing(&path) => return Ok(Say::Missing.into()),
        read => read?,
    };
    let limit = part(limit);
    source.buffer_up_to(limit as u64)?;
    let whole = source.prefix.len() <= limit;
    let single_line = || {
        let end = source.prefix.iter().position(|&b| b == b'\n');
        whole && end.is_none() && !source.prefix.is_empty()
    };
    let link = Some(&request).filter(|r| r.members.is_empty());
    let link = link.and_then(|request| document::link(request, single_line));
    let writable = link.is_none() && request.members.is_empty() && source.replaceable();
    if !whole {
        let (book, size, body) = open(call, source, limit)?;
        call.keep(Open::Bytes(book));
        let file = File {
            name,
            size,
            version: None,
            same: false,
            writable,
            link,
        };
        call.tell(Say::File(file), &body);
        return Ok(Answer::Open);
    }
    let body = std::mem::take(&mut source.prefix);
    let version = files::raw_version(&body);
    let same = known == Some(version);
    let file = File {
        name,
        size: Some(body.len() as u64),
        version: Some(version),
        same,
        writable,
        link,
    };
    let body = if same { vec![] } else { body };
    Ok(Answer::with(Say::File(file), body))
}

/// Something that isn't a file of its own there.
pub fn send(call: &Caller, mut source: Source, name: String, limit: usize) -> Result<Answer> {
    let limit = part(limit);
    let whole = source.size <= limit as u64;
    let mut file = File {
        name,
        size: Some(source.size),
        version: None,
        same: false,
        writable: false,
        link: None,
    };
    if whole {
        return Ok(Answer::with(Say::File(file), source.all()?));
    }
    let (book, size, body) = open(call, source, limit)?;
    file.size = size;
    call.keep(Open::Bytes(book));
    call.tell(Say::File(file), &body);
    Ok(Answer::Open)
}

// Hex shows the bytes as they are stored, in pages of the same length.
fn open(call: &Caller, source: Source, limit: usize) -> Result<(Arc<Book>, Option<u64>, Vec<u8>)> {
    let book = book(source, true, 0)?;
    let body = bytes(&book, 0, limit, &|| call.stopped())?;
    Ok((book.clone(), size(&book), body))
}

fn book(source: Source, hex: bool, encoding: usize) -> Result<Arc<Book>> {
    let sources = [None, Some(source)];
    let (mode, exact) = (Mode::Current, Default::default());
    Book::new(sources, mode, exact, hex, encoding, Default::default())
}

pub fn size(book: &Book) -> Option<u64> {
    book.bytes(1)
}

pub fn bytes(book: &Book, from: u64, count: usize, stopped: &impl Fn() -> bool) -> Result<Vec<u8>> {
    let skip = (from % HEX_BYTES as u64) as usize;
    let end = skip + part(count);
    let mut page = (from / HEX_BYTES as u64) as usize;
    let mut buf = vec![];
    while buf.len() < end && book.available_page(page, stopped)? == page {
        let before = buf.len();
        book.append_bytes(1, page, &mut buf)?;
        if buf.len() == before {
            break;
        }
        page += 1;
    }
    // What could not be unpacked has no more than this.
    if buf.len() < end
        && let Some(error) = book.error()
    {
        anyhow::bail!("{error}");
    }
    buf.truncate(end);
    buf.drain(..skip.min(buf.len()));
    Ok(buf)
}

pub fn text(call: &Caller, file: Named, encoding: usize, count: usize) -> Result<Answer> {
    ensure!(
        encoding < crate::format::ENCODINGS.len(),
        "Unknown encoding"
    );
    let stopped = || call.stopped();
    let (_, source, _) = source(call, file)?;
    let book = book(source.decompress(stopped)?, false, encoding)?;
    let (said, body) = lines(&book, (0, 0), count, &stopped)?;
    call.keep(Open::Text(book));
    call.tell(Say::Lines(said), &body);
    Ok(Answer::Open)
}

pub fn lines(
    book: &Arc<Book>,
    from: (usize, usize),
    count: usize,
    stopped: &impl Fn() -> bool,
) -> Result<(Lines, Vec<u8>)> {
    let end = from.0.saturating_add(count);
    let mut body = String::new();
    let mut next = None;
    let mut page = book.page_for(1, from, stopped)?;
    'pages: while book.available_page(page, stopped)? == page {
        let text = book.page(page, stopped)?;
        // Very long lines come in pieces.
        for (line, &at) in text.lines[1].iter().zip(&text.positions[1]) {
            if at < from {
                continue;
            }
            if at.0 >= end || body.len() >= SMALL_FILE as usize {
                next = Some(at);
                break 'pages;
            }
            body.push_str(&line.raw);
            body.push_str(line.ending);
        }
        if text.lines[1].is_empty() {
            break;
        }
        page += 1;
    }
    let lines = Lines {
        from,
        next,
        total: book.lines(1),
        encoding: book.encoding.into(),
    };
    Ok((lines, body.into_bytes()))
}

pub fn find(
    book: &Book,
    pattern: &find::Pattern,
    from: usize,
    limit: usize,
    stopped: &impl Fn() -> bool,
) -> Result<Say> {
    let mut found = Matches {
        expression: pattern.compile().map_err(anyhow::Error::msg)?,
        from,
        limit,
        line: 0,
        buf: vec![],
        total: 0,
        places: vec![],
    };
    if !pattern.query.is_empty() {
        book.write_side(1, &mut found, stopped)?;
        found.line();
    }
    Ok(Say::Found {
        total: found.total,
        places: found.places,
    })
}

/// Takes a text in pieces and looks for matches in each line of it.
struct Matches {
    expression: regex::Regex,
    from: usize,
    limit: usize,
    line: usize,
    buf: Vec<u8>,
    total: usize,
    places: Vec<(usize, usize, usize)>,
}

impl Matches {
    fn line(&mut self) {
        let text = String::from_utf8_lossy(&self.buf);
        let text = document::split_ending(&text).0;
        let (mut column, mut end) = (0, 0);
        for hit in self.expression.find_iter(text) {
            self.total += 1;
            if self.line < self.from || self.places.len() >= self.limit {
                continue;
            }
            column += utf16_units(&text.as_bytes()[end..hit.start()]);
            let length = utf16_units(hit.as_str().as_bytes());
            self.places.push((self.line, column, length));
            column += length;
            end = hit.end();
        }
        self.buf.clear();
        self.line += 1;
    }
}

impl Write for Matches {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        for part in data.split_inclusive(|&b| b == b'\n') {
            self.buf.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.line();
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What is in an archive, compared if there are two versions of it.
pub fn archive(
    files: &Files,
    path: &str,
    members: &[String],
    stopped: &(impl Fn() -> bool + Sync),
) -> Result<(archive::Kind, Vec<archive::Row>)> {
    let change = files.comparison().and_then(|s| s.changes.get(path));
    let wanted = Mode::Compare.sides(change.map_or('=', |change| change.kind));
    let mut sources = [None, None];
    for (side, source) in sources.iter_mut().enumerate().filter(|(i, _)| wanted[*i]) {
        let mut request = Request::new(files.clone(), path.into(), Mode::Compare);
        request.members = members.iter().map(|m| m.as_str().into()).collect();
        let (stored, _) = document::stored(request, side, stopped)?;
        *source = Some(stored.decompress(stopped)?);
    }
    let info = FileInfo::detect(path, &sources, 0);
    let list = Directory::open(sources, info, stopped)?;
    Ok((list.kind, list.rows.clone()))
}

pub fn edits(files: &Files, path: &str, stopped: &impl Fn() -> bool) -> Result<Vec<Edit>> {
    let s = files.comparison().context("Nothing to compare")?;
    let change = s.changes.get(path).context("No change for this file")?;
    let mut versions = Versions::new(s);
    let mut read = |base: bool| match (change.kind, base) {
        ('A', true) | ('D', false) => Ok(Source::bytes(vec![])),
        _ => versions.read(base, path, stopped),
    };
    pages::edits([read(true)?, read(false)?], stopped)
}

pub fn list(
    files: &Files,
    folder: &str,
    deep: bool,
    stopped: &impl Fn() -> bool,
) -> Result<Vec<Item>> {
    match files {
        Files::Comparison(s) => Ok(listed(&s.files, folder, deep)),
        Files::Folder(root) => {
            ensure!(!deep, "Folders on disk are listed one at a time");
            on_disk(&root.join(files::relative(folder)), stopped)
        }
    }
}

fn listed(files: &[String], folder: &str, deep: bool) -> Vec<Item> {
    let inside = match folder {
        "" => String::new(),
        folder => format!("{folder}/"),
    };
    let item = |name: &str, folder| Item {
        name: name.into(),
        folder,
        link: None,
        ignored: false,
    };
    let mut items: Vec<Item> = vec![];
    let start = files.partition_point(|p| *p < inside);
    for path in files[start..].iter().map_while(|p| p.strip_prefix(&inside)) {
        match path.split_once('/').filter(|_| !deep) {
            // Everything in one folder follows each other.
            Some((name, _)) if items.last().is_some_and(|i| i.folder && i.name == name) => {}
            Some((name, _)) => items.push(item(name, true)),
            None => items.push(item(path, false)),
        }
    }
    items
}

fn on_disk(dir: &Path, stopped: &impl Fn() -> bool) -> Result<Vec<Item>> {
    let mut items = vec![];
    for entry in dir.read_dir()? {
        ensure!(!stopped(), "Cancelled");
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = files::display(Path::new(&name)) else {
            continue;
        };
        let kind = entry.file_type()?;
        let link = kind.is_symlink().then(|| entry.path().read_link().ok());
        items.push(Item {
            name: name.into_owned(),
            folder: kind.is_dir() || link.is_some() && entry.path().is_dir(),
            link: link.flatten().map(|to| to.to_string_lossy().into_owned()),
            ignored: false,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    // Outside a repository nothing is.
    let names = items.iter().map(|item| files::relative(&item.name));
    if let Ok(ignored) = git::ignored(dir, names, stopped) {
        for item in &mut items {
            let name = files::relative(&item.name);
            item.ignored = ignored.contains(name.as_os_str().as_encoded_bytes());
        }
    }
    Ok(items)
}

pub fn save(
    root: &Path,
    path: &str,
    version: u64,
    range: Range<usize>,
    text: Vec<u8>,
) -> Result<Answer> {
    const MARK: &str = "\u{feff}";
    let path = files::relative(path);
    let text = String::from_utf8(text).context("Not UTF-8")?;
    let (file, _) = save::open(root, &path)?;
    let mut bytes = vec![];
    file.take(SMALL_FILE + 1).read_to_end(&mut bytes)?;
    let current = files::raw_version(&bytes);
    let old = String::from_utf8(bytes)
        .ok()
        .filter(|text| text.len() as u64 <= SMALL_FILE && !text.contains('\0'))
        .context("File changed on disk")?;
    let bom = old.starts_with(MARK);
    let old = old.strip_prefix(MARK).unwrap_or(&old);
    let differs = |version, text: String| Answer::with(Say::Differs { version }, text.into());
    if current != version {
        return Ok(differs(current, old.into()));
    }
    let around = old.get(..range.start).zip(old.get(range.end..));
    let (before, after) = around
        .filter(|_| range.start <= range.end)
        .context("This is no part of the text")?;
    let new = [before, &text, after].concat();
    let version = |text: &str| files::version(text.as_bytes(), bom);
    Ok(match save::replace(root, &path, old, &new, bom)? {
        // Something was written to it at the same moment.
        Some(now) => differs(version(&now), now),
        None => Say::Saved {
            version: version(&new),
        }
        .into(),
    })
}
