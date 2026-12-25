//! Resolve both sides once, walk any archive members, then dispatch by
//! format. An explicit format reports errors. Automatic detection may retry
//! with a less specialized viewer.
use super::{Comparison, Document, Jump, Link, Mode, Request, Side, Text, media};
use crate::{
    format::{FileInfo, Format},
    language::Language,
    pages::{Book, Source, archive::Stack},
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

/// Whether the file on screen is a link. The document that was read for it
/// saves asking Git about every file of a revision.
pub fn link(request: &Request, doc: Option<&Document>) -> Option<Link> {
    let files = &request.files;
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
    let possible = match (change, doc) {
        (Some(change), _) => change.modes[usize::from(!base)] == crate::git::SYMLINK,
        // The text of a link is a single line without an end.
        (None, Some(Document::Text(t))) => {
            let one = |side: usize| t.lines[side].len() == 1 && t.missing_newline(side);
            one(0) || one(1)
        }
        _ => false,
    };
    let target = crate::git::link(files.root(), s?.revision(base).filter(|_| possible)?, path)?;
    Some(Link { target, file: None })
}

pub fn open(
    request: &mut Request,
    media: &mut media::Decoder,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Document> {
    let mut options = request.options;
    let root = request.files.root();
    let s = request.files.comparison();
    let path = request.path.as_str();
    let mode = request.mode;
    let entry = request.entry.clone();
    let entry = entry.as_deref();
    let block = request.block;
    let ch = s.and_then(|s| s.changes.get(path));
    let old = ch.and_then(|c| c.old.as_deref()).unwrap_or(path);
    let kind = ch.map(|c| c.kind).unwrap_or('=');
    // One version of a cell can still come from the comparison of a table.
    let compared = entry.is_some_and(|entry| entry.only.is_some());
    let [read_old, read_new] = if compared { Mode::Compare } else { mode }.sides(kind);
    if ch.is_some_and(|c| c.conflict.is_some())
        && let Some(s) = s
    {
        ensure!(
            !((read_old && s.revision(true) == Some(crate::git::INDEX))
                || (read_new && s.revision(false) == Some(crate::git::INDEX))),
            "There is no single staged version of this file until the conflict is resolved."
        );
    }
    let modes = ch.map_or([0; 2], |c| c.modes);
    let source = |side: usize, name: &str| match s {
        None => Source::follow(root, name),
        Some(s) if modes[side] == crate::git::GITLINK => {
            Source::gitlink(root, s.revision(side == 0), name)
        }
        Some(s) => Source::version(s, side == 0, name, &cancelled),
    };
    let read = |side, name| {
        source(side, name)
            .context("Cannot read file")
            .context(Side(side))
    };
    let depth = request.members.len();
    let archives = &mut request.archives;
    let browse = entry.is_none()
        && match options.format {
            Format::Archive => true,
            Format::Auto => {
                (archives.get(depth)).is_none_or(|dir| dir.info.automatic() == Format::Archive)
            }
            _ => false,
        };
    archives.truncate(depth + usize::from(browse));
    if let Some(dir) = archives.get(depth) {
        return Ok(Document::Archive(dir.listing()));
    }
    // On refresh, replay the path by name on each side. Ordinary
    // navigation can start inside the deepest still-open archive.
    let format = entry.map_or(options.format, |entry| entry.options.format);
    let mut outer = || {
        read_sources(archives, &request.members, path, format, &cancelled, || {
            Ok([
                read_old.then(|| read(0, old)).transpose()?,
                read_new.then(|| read(1, path)).transpose()?,
            ])
        })
    };
    let member = request.members.last().map(AsRef::as_ref);
    let mut sources = match entry {
        Some(entry) => {
            let values = match &request.values {
                Some(values) => values.read()?,
                None => read_again(entry, member.unwrap_or(path), outer()?, &cancelled)?,
            };
            read_entry(entry, values, mode, options.format, &cancelled)?
        }
        None => outer()?,
    };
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
        && s.is_some_and(|s| s.in_git() && s.right.is_none())
        && crate::git::converts_endings(root, path);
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
    let nested = matches!(format, Format::Video | Format::Audio | Format::Archive);
    ensure!(
        entry.is_none() || !nested,
        "A value in a table can't be opened this way"
    );
    if matches!(format, Format::Video | Format::Audio) {
        return media.video(sources, file_info, block, &cancelled);
    }
    if format == Format::Markdown {
        let mut images = Images::default();
        let mut picture = |side: usize, url: &str| {
            let folder = s.map_or(Some(root), |s| s.folder(side == 0));
            let root = folder.unwrap_or(root);
            let place = place(root, [old, path][side], url).filter(|_| member.is_none())?;
            let source = if let Ok(inside) = place.strip_prefix(root) {
                source(side, &crate::files::display(inside)?)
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
        let dir = crate::pages::archive::Directory::open(sources, file_info, &cancelled)?;
        archives.push(dir.clone());
        return Ok(Document::Archive(dir.listing()));
    }
    if file_info.member
        && matches!(
            format,
            Format::JsonFormatted | Format::JsonExplorer | Format::Pdf
        )
    {
        ensure!(
            sources.iter().flatten().all(|s| s.size <= 64 << 20),
            "Entry exceeds the 64 MiB preview limit. Choose source or Hex."
        );
    }
    let guess = entry.is_some() && request.options.format == Format::Auto;
    let json = guess && format == Format::JsonFormatted;
    // Formatting replaces each side in turn, but both or neither should be.
    let plain = json.then(|| sources.each_ref().map(|s| Some(s.as_ref()?.prefix.clone())));
    let mapped = map_json(
        &mut sources,
        [old, path],
        &mut request.jump,
        options.encoding,
        format == Format::JsonFormatted,
        &cancelled,
    );
    if let (Err(_), Some(plain), false) = (&mapped, plain, cancelled()) {
        sources = plain.map(|data| data.map(Source::bytes));
        file_info.format = Format::Text;
        format = Format::Text;
    } else {
        mapped?;
    }
    if matches!(format, Format::Image | Format::Pdf) {
        let limit = request.largest_image;
        let large = |s: &Option<Source>| s.as_ref().is_some_and(|s| s.size > limit);
        if let Some(i) = sources.iter().position(large) {
            let limit = limit >> 20;
            return Err(anyhow::anyhow!("The file is larger than {limit} MiB")).context(Side(i));
        }
        let result = media.preview(&mut sources, format, file_info, &cancelled);
        if result.is_err() && options.format == Format::Auto && file_info.lines {
            // The decoder consumed the inputs. Reopen to show the source.
            request.options.format = Format::Text;
            return open(request, media, cancelled);
        }
        return result.context("Cannot preview file");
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

// The table is no longer open, or its file has changed since.
fn read_again(
    entry: &Entry,
    name: &str,
    mut sources: Sources,
    cancelled: &dyn Fn() -> bool,
) -> Result<Sources> {
    let info = FileInfo::detect(name, &sources, 0);
    Table::load(&mut sources, info, entry.options.encoding, cancelled)
        .context("Cannot show table")?
        .values(&entry.location)?
        .read()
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
    ensure!(shown, "This value no longer exists");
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

// The name of a column says little. JSON in a table is hardly ever formatted,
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
        Format::Text if info.language == Language::JSON && small => Format::JsonFormatted,
        Format::Archive | Format::Video | Format::Audio => Format::Hex,
        format => format,
    };
    info.table = info.table.filter(|_| info.lines);
}

// Limit what one document can load. Equal images share a texture.
#[derive(Default)]
struct Images {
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
        if self.bytes > 64 << 20 || self.pixels > (64 << 20) as f32 {
            return None;
        }
        let data = source.all().ok()?;
        let mut key = DefaultHasher::new();
        data.hash(&mut key);
        let key = key.finish();
        let picture = self.opened.entry(key).or_insert_with(|| {
            let picture = media.pictures([Some(data), None], cancel).ok()?[0].take()?;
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
    cancelled: &dyn Fn() -> bool,
    initial: impl Fn() -> Result<Sources>,
) -> Result<Sources> {
    let depth = members.len();
    loop {
        let at = archives.len();
        let mut pair = if let Some(dir) = archives.last() {
            let key = &members[at - 1];
            let read = |side| {
                dir.member(
                    &dir.path_on_side(key, side),
                    side,
                    crate::pages::EXPANDED_LIMIT,
                    cancelled,
                )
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
            pair, info, cancelled,
        )?);
    }
}

fn map_json(
    sources: &mut Sources,
    [old, path]: [&str; 2],
    jump: &mut Option<Jump>,
    encoding: usize,
    render: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    if render || matches!(*jump, Some(Jump::JsonField { .. })) {
        for (i, (src, path)) in sources.iter_mut().zip([old, path]).enumerate() {
            let Some(source) = src else { continue };
            let point = match *jump {
                Some(Jump::JsonField { side, line, column }) if i == side => Some((line, column)),
                _ if render => None,
                _ => continue,
            };
            ensure!(!cancelled(), "Cancelled");
            let target = crate::json::format::source(
                source,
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
            let bytes = src.all()?;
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
}
