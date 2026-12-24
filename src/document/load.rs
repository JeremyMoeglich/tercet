//! Resolve both sides once, walk any archive members, then dispatch by
//! format. An explicit format reports errors. Automatic detection may retry
//! with a less specialized viewer.
use super::{Comparison, Document, Jump, Mode, Request, Side, Text, media};
use crate::{
    language::Language,
    pages::{Book, FileInfo, Format, Source, archive::Stack},
};
use anyhow::{Context, Result, ensure};
use std::sync::Arc;

type Sources = [Option<Source>; 2];

pub fn open(
    request: &mut Request,
    media: &mut media::Decoder,
    cancelled: impl Fn() -> bool,
) -> Result<Document> {
    let mut options = request.options;
    let root = request.files.root();
    let s = request.files.comparison();
    let path = request.path.as_str();
    let mode = request.mode;
    let block = request.block;
    let ch = s.and_then(|s| s.changes.get(path));
    let old = ch.and_then(|c| c.old.as_deref()).unwrap_or(path);
    let kind = ch.map(|c| c.kind).unwrap_or('=');
    let [read_old, read_new] = mode.sides(kind);
    if ch.is_some_and(|c| c.conflict.is_some())
        && let Some(s) = s
    {
        ensure!(
            !((read_old && s.left == crate::git::INDEX)
                || (read_new && s.right.as_deref() == Some(crate::git::INDEX))),
            "There is no single staged version of this file until the conflict is resolved."
        );
    }
    let modes = ch.map_or([0; 2], |c| c.modes);
    let source = |side: usize, rev, name| {
        if s.is_none() {
            Source::disk(root, name)
        } else if modes[side] == crate::git::GITLINK {
            Source::gitlink(root, rev, name)
        } else {
            Source::from_git(root, rev, name, &cancelled)
        }
    };
    let depth = request.members.len();
    let archives = &mut request.archives;
    let browse = options.format == Format::Archive
        || (options.format == Format::Auto
            && archives
                .get(depth)
                .is_none_or(|dir| dir.info.automatic() == Format::Archive));
    archives.truncate(depth + usize::from(browse));
    if let Some(dir) = archives.get(depth) {
        return Ok(Document::Archive(dir.listing()));
    }
    // On refresh, replay the path by name on each side. Ordinary
    // navigation can start inside the deepest still-open archive.
    let mut sources = read_sources(
        archives,
        &request.members,
        path,
        options.format,
        &cancelled,
        || {
            Ok([
                read_old
                    .then(|| source(0, s.map(|s| s.left.as_str()), old))
                    .transpose()?,
                read_new
                    .then(|| source(1, s.and_then(|s| s.right.as_deref()), path))
                    .transpose()?,
            ])
        },
    )?;
    let member = request.members.last().map(AsRef::as_ref);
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
    file_info.member = member.is_some();
    if modes
        .iter()
        .any(|&m| matches!(m, crate::git::SYMLINK | crate::git::GITLINK))
        && file_info.format == Format::Text
    {
        file_info.language = Language::PLAIN;
        file_info.table = None;
    }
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
        match crate::table::Table::load(&mut sources, file_info, options.encoding, &cancelled) {
            Ok(table) => return Ok(Document::Table(Box::new(table))),
            Err(e) if options.format == Format::Auto && e.is::<crate::table::NotWorkbook>() => {
                file_info.table = None;
                format = Format::Archive;
            }
            // Files that exceed the table limits still have the ordinary
            // paged text reader. Explicit Table requests explain the limit.
            Err(e)
                if options.format == Format::Auto
                    && kind != crate::table::Input::Workbook
                    && !e.is::<std::io::Error>() =>
            {
                format = Format::Text;
            }
            Err(e) => return Err(e.context(crate::table::Problem(kind))),
        }
    }
    if format == Format::Video {
        return media.video(sources, file_info, block, &cancelled);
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
    map_json(
        &mut sources,
        [old, path],
        &mut request.jump,
        options.encoding,
        format == Format::JsonFormatted,
        &cancelled,
    )?;
    if matches!(format, Format::Image | Format::Pdf) {
        if options.format == Format::Pdf || sources.iter().flatten().all(|s| s.size <= 64 << 20) {
            match media.preview(&mut sources, format, file_info, block) {
                Ok(doc) => return Ok(doc),
                Err(err)
                    if options.format != Format::Auto || sources.iter().all(Option::is_some) =>
                {
                    return Err(err.context("Cannot preview file"));
                }
                // The decoder consumed the inputs. Reopen for the fallback.
                Err(_) => {
                    request.options.format = Format::Hex;
                    return open(request, media, cancelled);
                }
            }
        }
        ensure!(
            options.format == Format::Auto,
            "Image exceeds the preview limit. Choose Hex or a source language."
        );
        format = Format::Hex;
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
            let (text, errors) = enc.decode_with_bom_removal(&bytes);
            if errors {
                return Err(anyhow::anyhow!("Cannot decode JSON as {encoding}")).context(Side(i));
            }
            data[i] = Some(text.into_owned());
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
        let editable = !request.read_only
            && format == Format::Text
            && file_info.source_lines()
            && encoding == "UTF-8"
            && sources[1]
                .as_ref()
                .is_some_and(|src| src.writable(&data[1]))
            && !request
                .files
                .root()
                .join(crate::files::relative(path))
                .components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"));
        // Re-read both sources on a refresh. If their decoded contents
        // match exactly, keep the diff, syntax spans and view layout.
        if let Some(old) = request.reading.as_ref().map(|r| &r.text)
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
        if format == Format::Text
            && file_info.source_lines()
            && request.files.comparison().is_none_or(|s| s.right.is_none())
        {
            text.version = sources[1]
                .as_ref()
                .map(|src| crate::files::raw_version(&src.prefix));
        }
        if editable {
            text.allow_input(mode);
        }
        text
    };
    Ok(Document::Text(Arc::new(t)))
}
