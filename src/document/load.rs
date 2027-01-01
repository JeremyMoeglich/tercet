//! Resolve both sides once, walk any archive members, then dispatch by
//! format. An explicit format reports errors. Automatic detection may retry
//! with a less specialized viewer.
use super::{Bookmark, Comparison, Document, Jump, Link, Mode, Request, Side, Text, Unread, media};
use crate::{
    files::Files,
    format::{FileInfo, Format},
    host,
    language::Language,
    pages::{
        Book, Source,
        archive::Stack,
        secret::{Closed, Locked, Passwords},
    },
    table::{Entry, Table},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
};

type Sources = [Option<Source>; 2];

/// Whether a file is a link. The text of one is a single line without an end.
/// Whoever read the file can tell, which saves asking Git about every file of a
/// revision.
pub fn link(request: &Request, single_line: impl FnOnce() -> bool) -> Option<Link> {
    let files = &request.files;
    if host::away(files.root()) {
        return crate::ssh::link(files, &request.path, request.mode);
    }
    let s = files.comparison();
    let change = s.and_then(|s| s.changes.get(&request.path));
    let base = request.mode == Mode::Previous || change.is_some_and(|c| c.kind == 'D');
    let path = s.map_or(request.path.as_str(), |s| {
        s.path_on_side(&request.path, base)
    });
    let folder = s.map_or(Some(files.root()), |s| s.folder(base));
    if let Some(folder) = folder {
        let file = folder.join(crate::files::relative(path));
        return Some(Link {
            target: file.read_link().ok()?.to_string_lossy().into_owned(),
            file: crate::files::destination(&file),
        });
    }
    let possible = match change {
        Some(change) => change.modes[usize::from(!base)] == crate::git::SYMLINK,
        None => single_line(),
    };
    let target = crate::git::link(files.root(), s?.revision(base).filter(|_| possible)?, path)?;
    Some(Link { target, file: None })
}

/// Both versions of a file, as a comparison knows them.
struct Versions<'a> {
    files: &'a Files,
    names: [&'a str; 2],
    kind: char,
    modes: [u16; 2],
}

impl<'a> Versions<'a> {
    fn new(files: &'a Files, path: &'a str) -> Self {
        let change = files.comparison().and_then(|s| s.changes.get(path));
        let old = change.and_then(|c| c.old.as_deref());
        Self {
            files,
            names: [old.unwrap_or(path), path],
            kind: change.map_or('=', |c| c.kind),
            modes: change.map_or([0; 2], |c| c.modes),
        }
    }

    fn source(&self, side: usize, name: &str, cancelled: impl Fn() -> bool) -> Result<Source> {
        let root = self.files.root();
        match self.files.comparison() {
            None => Source::follow(root, name),
            Some(s) if self.modes[side] == crate::git::GITLINK => {
                Source::gitlink(root, s.revision(side == 0), name)
            }
            Some(s) => Source::version(s, side == 0, name, cancelled),
        }
    }
}

// Whatever was asked for, from inside any archives and tables. Only the
// compressed format leaves it as it is stored.
fn read(
    request: &mut Request,
    format: Format,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<Sources> {
    let versions = Versions::new(&request.files, &request.path);
    let entry = request.entry.as_deref();
    // One version of a cell can still come from the comparison of a table.
    let compared = entry.is_some_and(|entry| entry.only.is_some());
    let mode = if compared {
        Mode::Compare
    } else {
        request.mode
    };
    let wanted = mode.sides(versions.kind);
    if let Some(s) = request.files.comparison()
        && (s.changes.get(&request.path)).is_some_and(|c| c.conflict.is_some())
    {
        ensure!(
            !(0..2).any(|i| wanted[i] && s.revision(i == 0) == Some(crate::git::INDEX)),
            "There is no single staged version of this file until the conflict is resolved."
        );
    }
    let file = |side: usize| {
        let source = versions.source(side, versions.names[side], cancelled);
        source.context(Side(side))
    };
    let (path, download) = (&request.path, request.download);
    let files = || {
        if host::away(request.files.root()) {
            return crate::ssh::sources(&request.files, path, wanted, download, cancelled);
        }
        Ok([
            wanted[0].then(|| file(0)).transpose()?,
            wanted[1].then(|| file(1)).transpose()?,
        ])
    };
    let files = || files().context(Unread);
    // On refresh, replay the path by name on each side. Ordinary
    // navigation can start inside the deepest still-open archive.
    let mut outer = |format| {
        read_sources(
            &mut request.archives,
            &request.members,
            &request.path,
            format,
            &request.passwords,
            cancelled,
            files,
        )
    };
    let Some(entry) = entry else {
        return outer(format);
    };
    let mut values = match &request.values {
        Some(values) => values.read()?,
        None => {
            let name = request.members.last().map_or(&*request.path, AsRef::as_ref);
            // The table is no longer open, or its file has changed since.
            let mut sources = outer(entry.options.format)?;
            let info = FileInfo::detect(name, &sources, 0);
            let table = Table::load(&mut sources, info, entry.options.encoding, cancelled)
                .context("Cannot show table")?;
            let table = request.table.insert(Box::new(table));
            table.values(&entry.location, cancelled)?.read()?
        }
    };
    // The table can come from an entry that was encrypted.
    let secret = !request.members.is_empty() && request.passwords.any();
    for value in values.iter_mut().flatten() {
        value.secret = secret;
    }
    read_entry(entry, values, request.mode, format, cancelled)
}

/// One version of what a request would show, byte for byte, and what to call
/// it on its own.
pub fn stored(
    mut request: Request,
    side: usize,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<(Source, String)> {
    request.archives.truncate(request.members.len());
    let sources = read(&mut request, Format::Compressed, &cancelled);
    let sources = sources.map_err(|error| match error.is::<Locked>() {
        true => error.context("Open this entry first to enter its password"),
        false => error,
    })?;
    let info = FileInfo::detect("", &sources, 0);
    let source = sources.into_iter().nth(side).flatten();
    let source = source.context("This version no longer exists")?;
    let Some(entry) = &request.entry else {
        let versions = Versions::new(&request.files, &request.path);
        let member = request.members.last().map(AsRef::as_ref);
        let path = member.unwrap_or(versions.names[side]);
        return Ok((source, path.rsplit('/').next().unwrap().to_owned()));
    };
    // A value has no name of its own, only a place in its table.
    let mut name = entry.name.replace(['/', '\\', '\n'], "-");
    let kind = match info.format {
        _ if name.ends_with(".sql") => None,
        Format::Image if info.language == Language::XML => Some("svg"),
        Format::Image => image::guess_format(source.sample())
            .ok()
            .and_then(|kind| kind.extensions_str().first().copied()),
        Format::Pdf => Some("pdf"),
        Format::Font => crate::font::extension(source.sample()),
        Format::Text if info.language == Language::JSON => Some("json"),
        Format::Text => Some("txt"),
        _ => None,
    };
    if let Some(kind) = kind {
        name = name + "." + kind;
    }
    Ok((source, name))
}

pub fn open(
    request: &mut Request,
    media: &mut media::Decoder,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Document> {
    let mut options = request.options;
    let entry = request.entry.clone();
    let entry = entry.as_deref();
    let depth = request.members.len();
    let browse = entry.is_none()
        && match options.format {
            Format::Archive => true,
            Format::Auto => (request.archives.get(depth))
                .is_none_or(|dir| dir.info.automatic() == Format::Archive),
            _ => false,
        };
    request.archives.truncate(depth + usize::from(browse));
    if let Some(dir) = request.archives.get(depth) {
        return Ok(Document::Archive(dir.listing()));
    }
    let mut sources = read(request, options.format, &cancelled)?;
    let root = request.files.root();
    let versions = Versions::new(&request.files, &request.path);
    let Versions {
        kind,
        modes,
        names: [old, path],
        ..
    } = versions;
    let mode = request.mode;
    let member = request.members.last().map(AsRef::as_ref);
    let member = entry.map(|entry| entry.name.as_str()).or(member);
    let old = member.unwrap_or(old);
    let path = member.unwrap_or(path);
    let name = if mode == Mode::Previous { old } else { path };
    let name = sources
        .iter()
        .rev()
        .flatten()
        .next()
        .map_or(name, |src| src.inner(name));
    let mut file_info = FileInfo::detect(name, &sources, options.encoding);
    if entry.is_some() {
        describe_entry(&mut file_info, name, &sources, options.encoding);
    }
    // A link such as `latest` can leave the kind of file to its target.
    if member.is_none()
        && file_info.language == Language::PLAIN
        && super::extension(name).is_empty()
        && let Some(path) = sources[1].as_ref().and_then(|src| src.path.as_ref())
        && !path.ends_with(name)
    {
        file_info = FileInfo::detect(&path.to_string_lossy(), &sources, options.encoding);
    }
    file_info.member = member.is_some();
    file_info.repository =
        modes[1] == crate::git::GITLINK && crate::git::nested(root, &request.path);
    let crlf = |s: &Source| s.sample().windows(2).any(|w| w == b"\r\n");
    file_info.converted = member.is_none()
        && matches!(&sources, [Some(a), Some(b)] if crlf(a) != crlf(b))
        && versions
            .files
            .comparison()
            .is_some_and(|s| s.in_git() && s.right.is_none())
        && if host::away(root) {
            crate::ssh::converts_endings(root, path)
        } else {
            crate::git::converts_endings(root, path)
        };
    let pointer = |&m: &u16| matches!(m, crate::git::SYMLINK | crate::git::GITLINK);
    if (modes.iter().any(pointer) || sources.iter().flatten().any(|s| s.link))
        && file_info.format == Format::Text
    {
        file_info.language = Language::PLAIN;
        file_info.table = None;
    }
    request.detected = Some(file_info);
    options = options.settle(file_info);
    let mut format = options.resolve(file_info);
    if options.format == Format::Auto
        && format == Format::Hex
        && let [Some(a), Some(b)] = &sources
        && let Some((i, size)) = a
            .lfs_size()
            .map(|n| (0, n))
            .or_else(|| b.lfs_size().map(|n| (1, n)))
    {
        return Err(anyhow::anyhow!(
            "This version contains only a Git LFS pointer to a {size}-byte file."
        ))
        .context(Side(i));
    }
    if format == Format::Table {
        let kind = crate::table::Input::of(file_info);
        match Table::load(&mut sources, file_info, options.encoding, &cancelled) {
            Ok(table) => return Ok(Document::Table(Box::new(table))),
            Err(e) if options.format == Format::Auto && e.is::<crate::table::NotWorkbook>() => {
                file_info.table = None;
                request.detected = Some(file_info);
                format = Format::Archive;
            }
            // Whatever is not a table can still be text. Explicit Table
            // requests explain why it isn't.
            Err(e)
                if options.format == Format::Auto
                    && matches!(kind, crate::table::Input::Csv | crate::table::Input::Tsv)
                    && !e.is::<std::io::Error>() =>
            {
                // Reading a single version has consumed it.
                request.options.format = Format::Text;
                return open(request, media, cancelled);
            }
            Err(e) => return Err(e.context("Cannot show table")),
        }
    }
    if options.format == Format::Auto && format == Format::Hex {
        for (side, source) in sources.iter_mut().enumerate() {
            if let Some(source) = source
                && let Some(closed) = source.closed()?
            {
                return Err(closed).context(Side(side));
            }
        }
    }
    let nested = matches!(format, Format::Video | Format::Audio | Format::Archive);
    ensure!(
        entry.is_none() || !nested,
        "A value in a table can't be opened this way"
    );
    if matches!(format, Format::Video | Format::Audio) {
        let known = &request.clips;
        return media.video(sources, file_info, request.block, known, &cancelled);
    }
    if format == Format::Markdown {
        let mut images = Images {
            limit: if host::away(root) { 2 << 20 } else { 64 << 20 },
            ..Default::default()
        };
        let mut picture = |side: usize, url: &str| {
            let comparison = request.files.comparison();
            let folder = comparison.map_or(Some(root), |s| s.folder(side == 0));
            let root = folder.unwrap_or(root);
            let place = place(root, [old, path][side], url).filter(|_| member.is_none())?;
            if images.bytes > images.limit {
                return None;
            }
            let source = if let Ok(inside) = place.strip_prefix(root) {
                versions.source(side, &crate::files::display(inside)?, &cancelled)
            } else if folder.is_some() {
                Source::disk(
                    place.parent()?,
                    &crate::files::display(place.file_name()?.as_ref())?,
                )
            } else {
                return None;
            };
            images.open(source.ok()?, media, &cancelled)
        };
        let page = crate::markdown::Preview::load(
            &mut sources,
            file_info,
            options.encoding,
            &mut picture,
            &cancelled,
        )?;
        return Ok(Document::Markdown(Box::new(page)));
    }
    if format == Format::Archive {
        let dir = crate::pages::archive::Directory::open(
            sources,
            file_info,
            &request.passwords,
            &cancelled,
        )?;
        request.archives.push(dir.clone());
        return Ok(Document::Archive(dir.listing()));
    }
    let guess = entry.is_some() && request.options.format == Format::Auto;
    let guessed = guess && format == Format::Formatted;
    // Formatting replaces each side in turn, but both or neither should be.
    let plain = guessed.then(|| {
        sources.each_ref().map(|s| {
            let source = s.as_ref()?;
            let mut plain = Source::bytes(source.prefix.clone());
            plain.secret = source.secret;
            Some(plain)
        })
    });
    let mapped = reformat(
        &mut sources,
        options.language_of(file_info),
        [old, path],
        &mut request.jump,
        options.encoding,
        format == Format::Formatted,
        &cancelled,
    );
    if let (Err(_), Some(plain), false) = (&mapped, plain, cancelled()) {
        sources = plain;
        file_info.format = Format::Text;
        format = Format::Text;
    } else {
        mapped?;
    }
    if matches!(format, Format::Image | Format::Pdf | Format::Font) {
        let limit = request.largest_image;
        let large = |s: &Option<Source>| s.as_ref().is_some_and(|s| s.size > limit);
        if let Some(i) = sources.iter().position(large) {
            let limit = limit >> 20;
            return Err(anyhow::anyhow!("The file is larger than {limit} MiB")).context(Side(i));
        }
        if format == Format::Font {
            let place = match request.bookmark.as_deref() {
                Some(Bookmark::Font(place)) => Some(place),
                _ => None,
            };
            let files = media::contents(&mut sources)?;
            let font = crate::font::Preview::open(files, file_info, place, &cancelled)?;
            return Ok(Document::Font(Box::new(font)));
        }
        // An animated image plays like a video. Without FFmpeg, or when asked
        // for as an image, it shows its first frame.
        if options.format == Format::Auto && media::raster::playable(&mut sources)? {
            let known = &request.clips;
            let player = media.video(sources, file_info, request.block, known, &cancelled);
            if player.is_ok() || cancelled() {
                return player;
            }
            request.options.format = Format::Image;
            return open(request, media, cancelled);
        }
        let result = media.preview(
            &mut sources,
            format,
            file_info,
            &request.passwords,
            &cancelled,
        );
        let encrypted = |e: &anyhow::Error| e.is::<Locked>() || e.is::<Closed>();
        if result.as_ref().is_err_and(|e| !encrypted(e))
            && options.format == Format::Auto
            && file_info.lines
        {
            // The decoder consumed the inputs. Reopen to show the source.
            request.options.format = Format::Text;
            return open(request, media, cancelled);
        }
        return result;
    }
    if format == Format::JsonExplorer {
        return explorer(
            sources,
            file_info,
            name,
            request.jump,
            options.encoding,
            &cancelled,
        );
    }
    text(request, sources, file_info, format, kind, &cancelled)
}

// Whatever a value unpacks to stays in memory as well.
fn read_entry(
    entry: &Entry,
    mut values: Sources,
    mode: Mode,
    format: Format,
    cancelled: &impl Fn() -> bool,
) -> Result<Sources> {
    // A table on its own doesn't know which version it is.
    if entry.only.is_none() && mode == Mode::Previous && values[0].is_none() {
        values.swap(0, 1);
    }
    let shown = match mode {
        Mode::Previous => values[0].is_some(),
        Mode::Compare => values.iter().any(Option::is_some),
        Mode::Current => values[1].is_some(),
    };
    ensure!(shown, "This row has no value here");
    if format == Format::Compressed {
        return Ok(values);
    }
    for (side, value) in values.iter_mut().enumerate() {
        if let Some(stored) = value.take() {
            let mut unpacked = stored.decompress(cancelled).context(Side(side))?;
            unpacked.buffer().context(Side(side))?;
            *value = Some(unpacked);
        }
    }
    Ok(values)
}

// The name of a column says little. Data in a table is hardly ever laid out,
// and what would need another file to open is shown as it is stored.
fn describe_entry(info: &mut FileInfo, name: &str, sources: &Sources, encoding: usize) {
    let contents = FileInfo::detect("", sources, encoding);
    // A single letter is also the name of several languages.
    let letter = name.rsplit('/').next().is_some_and(|name| name.len() == 1);
    if contents.language != Language::PLAIN || contents.terminal || letter {
        *info = contents;
    }
    let small = sources.iter().flatten().all(|s| s.size <= 64 << 20);
    info.format = match info.format {
        Format::Text if crate::formatted::data(info.language) && small => Format::Formatted,
        Format::Archive | Format::Video | Format::Audio => Format::Hex,
        format => format,
    };
    info.table = info.table.filter(|_| info.lines);
}

// Limit what one document can load. Equal images share a texture.
#[derive(Default)]
struct Images {
    limit: u64,
    bytes: u64,
    pixels: f32,
    opened: HashMap<u64, Option<Arc<media::Picture>>>,
}

impl Images {
    fn open(
        &mut self,
        mut source: Source,
        media: &mut media::Decoder,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Option<(Arc<media::Picture>, u64)> {
        self.bytes += source.size;
        if self.bytes > self.limit || self.pixels > (64 << 20) as f32 {
            return None;
        }
        let data = source.all().ok()?;
        let mut key = DefaultHasher::new();
        data.hash(&mut key);
        let key = key.finish();
        let picture = self.opened.entry(key).or_insert_with(|| {
            let picture = media
                .pictures([Some(data), None], [source.secret, false], cancel)
                .ok()?[0]
                .take()?;
            self.pixels += picture.size.x * picture.size.y;
            Some(picture)
        });
        Some((picture.clone()?, key))
    }
}

// Where an address in a document points on disk. A leading slash means the
// top of the project. Never touch other hosts, not even network shares.
fn place(root: &Path, from: &str, url: &str) -> Option<PathBuf> {
    let url = url.split(['?', '#']).next()?;
    let url = percent_encoding::percent_decode_str(url)
        .decode_utf8()
        .ok()?;
    if url.is_empty() || url.starts_with("//") || url.contains(['\\', ':', '\0']) {
        return None;
    }
    let mut full = root.to_owned();
    if !url.starts_with('/') {
        full.push(crate::files::relative(from));
        full.pop();
    }
    for part in url.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    Some(full)
}

fn read_sources(
    archives: &mut Stack,
    members: &[Arc<str>],
    path: &str,
    format: Format,
    passwords: &Passwords,
    cancelled: &dyn Fn() -> bool,
    initial: impl Fn() -> Result<Sources>,
) -> Result<Sources> {
    let depth = members.len();
    loop {
        let at = archives.len();
        let mut pair = if let Some(dir) = archives.last() {
            let key = &members[at - 1];
            let read = |side| {
                dir.member(&dir.path_on_side(key, side), side, cancelled)
                    .context(Side(side))
            };
            let pair = [read(0)?, read(1)?];
            ensure!(
                pair.iter().any(Option::is_some),
                "This version of the archive does not contain {key}"
            );
            pair
        } else {
            initial()?
        };
        if at != depth || format != Format::Compressed {
            for (i, side) in pair.iter_mut().enumerate() {
                *side = side
                    .take()
                    .map(|src| src.decompress(cancelled).context(Side(i)))
                    .transpose()?;
            }
        }
        if at == depth {
            return Ok(pair);
        }
        let name = at.checked_sub(1).map_or(path, |i| members[i].as_ref());
        let mut info = FileInfo::detect(name, &pair, 0);
        info.member = at != 0;
        archives.push(crate::pages::archive::Directory::open(
            pair, info, passwords, cancelled,
        )?);
    }
}

fn reformat(
    sources: &mut Sources,
    language: Language,
    [old, path]: [&str; 2],
    jump: &mut Option<Jump>,
    encoding: usize,
    render: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    if render || matches!(*jump, Some(Jump::Formatted { .. })) {
        for (i, (src, path)) in sources.iter_mut().zip([old, path]).enumerate() {
            let Some(source) = src else { continue };
            let point = match *jump {
                Some(Jump::Formatted { side, line, column }) if i == side => Some((line, column)),
                _ if render => None,
                _ => continue,
            };
            ensure!(!cancelled(), "Cancelled");
            let target = crate::formatted::source(
                source,
                language,
                encoding,
                source.inner(path),
                render,
                point,
                cancelled,
            )
            .context(Side(i))?;
            if point.is_some() {
                *jump = Some(target.map_or(Jump::Start, |(line, column)| Jump::Line {
                    side: i,
                    line,
                    column,
                }));
            }
        }
    }

    Ok(())
}

fn explorer(
    mut sources: Sources,
    file_info: FileInfo,
    name: &str,
    jump: Option<Jump>,
    encoding_index: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<Document> {
    let mut data = [None, None];
    let mut encoding = "";
    for (i, src) in sources.iter_mut().enumerate() {
        if let Some(src) = src {
            let enc = src.encoding(encoding_index);
            encoding = enc.name();
            let bytes = src.all().context(Side(i))?;
            data[i] = Some(enc.decode_with_bom_removal(&bytes).0.into_owned());
        }
    }
    let mut explorer = crate::json::Explorer::parse(
        data,
        file_info,
        encoding,
        crate::json::input::lines_path(name),
        cancelled,
    )
    .context("Cannot show JSON explorer")?;
    if let Some(Jump::Line { side, line, column }) = jump {
        explorer.select_source(side, line, column);
    }
    Ok(Document::Json(Box::new(explorer)))
}

fn text(
    request: &Request,
    mut sources: Sources,
    file_info: FileInfo,
    format: Format,
    kind: char,
    cancelled: &dyn Fn() -> bool,
) -> Result<Document> {
    let options = request.options;
    let mode = request.mode;
    let path = &request.path;
    let terminal = options.terminal(file_info);
    if terminal {
        sources = sources.map(|source| {
            source.map(|source| {
                let encoding = source.encoding(options.encoding);
                source.terminal(encoding)
            })
        });
        if request.entry.is_some() {
            for source in sources.iter_mut().flatten() {
                source.buffer()?;
            }
        }
    }
    let mut data = [String::new(), String::new()];
    let mut encoding = "";
    let mut paged = format == Format::Hex
        || sources
            .iter()
            .flatten()
            .any(|s| s.size > crate::pages::SMALL_FILE);
    if !paged {
        for (i, src) in sources.iter_mut().enumerate() {
            if let Some(src) = src {
                let enc = src.encoding(options.encoding);
                encoding = src.original_encoding.unwrap_or(enc.name());
                let Some(text) = src.small_text(enc)? else {
                    paged = true;
                    break;
                };
                data[i] = text;
            }
        }
    }
    let comparison = if kind == '=' && request.files.comparison().is_some() {
        Comparison::Same
    } else if request.ignore_space && format.is_text() && mode != Mode::Previous && kind != 'A' {
        Comparison::IgnoreSpace
    } else {
        Comparison::Exact
    };
    let t = if paged {
        if let Some(reading) = &request.reading
            && let [None, Some(source)] = &mut sources
        {
            source.keep_index(&reading.text)?;
        }
        Book::new(
            sources,
            mode,
            comparison,
            format == Format::Hex,
            options.encoding,
            file_info,
        )?
        .page(0, cancelled)?
    } else {
        let file = request.files.root().join(crate::files::relative(path));
        let editable = !request.read_only
            && format == Format::Text
            && file_info.source_lines()
            && encoding == "UTF-8"
            && sources[1]
                .as_ref()
                .is_some_and(|src| src.writable(&data[1]))
            && !file.is_symlink()
            && !file
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"));
        // Re-read both sources on a refresh. If their decoded contents
        // match exactly, keep the diff, syntax spans and view layout.
        if !terminal
            && let Some(old) = request.reading.as_ref().map(|r| &r.text)
            && old.book.is_none()
            && old.file_info == file_info
            && old.encoding == encoding
            && old.editable == editable
            && old.comparison == comparison
            && old.matches(&data, mode, comparison == Comparison::Same)
        {
            return Ok(Document::Text(old.clone()));
        }
        let mut text = Text::from_sides(&data, mode, comparison, file_info);
        text.encoding = encoding;
        if terminal {
            let same = comparison == Comparison::Same;
            text.color([0, 1].map(|i| {
                let source = sources[if same { 1 } else { i }].as_ref()?;
                Some((source.inks.clone()?, 0))
            }));
        } else if format == Format::Text && file_info.source_lines() && request.files.live() {
            // The contents behind a link are another file's version.
            text.version = sources[1]
                .as_ref()
                .filter(|src| src.path.as_ref().is_none_or(|path| *path == file))
                .map(|src| crate::files::raw_version(&src.prefix));
        }
        if editable {
            text.allow_input(mode);
        }
        text
    };
    Ok(Document::Text(Arc::new(t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_only_come_from_local_paths() {
        let at = |url| place(Path::new("/p"), "docs/a.md", url);
        for (url, expected) in [
            ("b%20c.png?raw=true#x", "/p/docs/b c.png"),
            ("../b.png", "/p/b.png"),
            ("/b.png", "/p/b.png"),
        ] {
            assert_eq!(at(url).as_deref(), Some(Path::new(expected)), "{url}");
        }
        for url in [
            "https://a.dev/b.png",
            "//a.dev/b.png",
            "%2F%2Fa/b",
            r"\\a\b",
            "data:,",
            "",
        ] {
            assert_eq!(at(url), None, "{url}");
        }
    }

    #[test]
    fn a_copy_is_what_is_stored_in_the_version_on_screen() -> Result<()> {
        use std::io::Write;
        use tercet_repo::fixtures::*;
        let dir = init();
        let root = dir.path();
        // Compressed itself, and inside an archive.
        let zip = |text: &str| -> Result<[Vec<u8>; 2]> {
            let mut gz = flate2::write::GzEncoder::new(vec![], Default::default());
            gz.write_all(text.as_bytes())?;
            let gz = gz.finish()?;
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
            zip.start_file("a/log.gz", zip::write::SimpleFileOptions::default())?;
            zip.write_all(&gz)?;
            Ok([gz, zip.finish()?.into_inner()])
        };
        let ([old, before], [new, after]) = (zip("before")?, zip("after")?);
        std::fs::write(root.join("old.zip"), &before)?;
        commit(root);
        std::fs::write(root.join("old.zip"), &after)?;
        let s = crate::git::index(root, &crate::git::Compare::since("HEAD"))?;
        let copy = |side: usize, members: &[&str]| -> Result<_> {
            let files = Files::Comparison(s.clone());
            let request = Request {
                members: members.iter().map(|&m| m.into()).collect(),
                ..Request::new(files, "old.zip".into(), Mode::Compare)
            };
            let (source, name) = stored(request, side, || false)?;
            let mut out = vec![];
            source.write(&mut out, || false)?;
            Ok((name, out))
        };
        assert_eq!(copy(0, &[])?, ("old.zip".into(), before));
        assert_eq!(copy(0, &["a/log.gz"])?, ("log.gz".into(), old));
        assert_eq!(copy(1, &["a/log.gz"])?, ("log.gz".into(), new));
        Ok(())
    }
}
