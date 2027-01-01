//! The file browser has a different source of truth from a comparison.
//! There is no directory index. Read the visible folders, or walk the
//! filesystem on demand for a filter or search.
use crate::git::Snapshot;
use anyhow::ensure;
use std::{
    borrow::Cow,
    collections::VecDeque,
    ffi::OsStr,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
};

// Shared by the reader, autosave history and review marks. The editor
// keeps the UTF-8 byte order mark separate from the decoded text.
pub fn version(data: &[u8], bom: bool) -> u64 {
    let mut hash = DefaultHasher::new();
    bom.hash(&mut hash);
    data.hash(&mut hash);
    hash.finish()
}

pub fn raw_version(bytes: &[u8]) -> u64 {
    let data = bytes.strip_prefix(b"\xef\xbb\xbf");
    version(data.unwrap_or(bytes), data.is_some())
}

#[derive(Clone)]
pub enum Files {
    Comparison(Arc<Snapshot>),
    Folder(PathBuf),
}

impl Files {
    pub fn root(&self) -> &Path {
        match self {
            Self::Comparison(s) => &s.root,
            Self::Folder(root) => root,
        }
    }

    /// It includes what is on disk now, unlike an older revision.
    pub fn live(&self) -> bool {
        self.comparison().is_none_or(|s| s.right.is_none())
    }

    pub fn missing(&self, path: &str) -> bool {
        // Whoever has the files says so when they are read.
        if crate::host::away(self.root()) {
            return false;
        }
        if let Self::Comparison(s) = self {
            if s.changes.contains_key(path) {
                return false;
            }
            if s.right.is_some() {
                return s.path_key(path, false).is_none();
            }
        }
        inspect(self.root(), &relative(path), |_| {}).is_err_and(|e| {
            matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        })
    }

    pub fn comparison(&self) -> Option<&Arc<Snapshot>> {
        match self {
            Self::Comparison(s) => Some(s),
            Self::Folder(_) => None,
        }
    }
}

// The tree, search results and Git all use the same reversible path key.
// Escape literal backslashes too, so no two byte sequences share a key.
pub fn display(path: &Path) -> Option<Cow<'_, str>> {
    #[cfg(unix)]
    {
        git_paths(path.as_os_str().as_encoded_bytes()).ok()
    }
    #[cfg(windows)]
    path.to_str().map(|s| Cow::Owned(s.replace('\\', "/")))
}

// Git separates raw path bytes with NUL. The ASCII record separators are
// untouched, so ordinary listings can be validated once and split in place.
pub fn git_paths(bytes: &[u8]) -> anyhow::Result<Cow<'_, str>> {
    #[cfg(unix)]
    {
        use std::fmt::Write;
        if let Ok(s) = std::str::from_utf8(bytes)
            && !s.contains('\\')
        {
            return Ok(Cow::Borrowed(s));
        }
        let mut name = String::with_capacity(bytes.len());
        for chunk in bytes.utf8_chunks() {
            name.push_str(&chunk.valid().replace('\\', "\\\\"));
            for b in chunk.invalid() {
                write!(name, "\\x{b:02X}").unwrap();
            }
        }
        Ok(Cow::Owned(name))
    }
    #[cfg(windows)]
    {
        Ok(std::str::from_utf8(bytes)?.into())
    }
}

pub fn relative(name: &str) -> Cow<'_, Path> {
    match native(name) {
        Cow::Borrowed(s) => Cow::Borrowed(Path::new(s)),
        Cow::Owned(s) => Cow::Owned(s.into()),
    }
}

pub fn native(name: &str) -> Cow<'_, OsStr> {
    #[cfg(unix)]
    if name.contains('\\') {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = name.as_bytes();
        let mut path = Vec::with_capacity(name.len());
        while !bytes.is_empty() {
            match bytes {
                [b'\\', b'\\', rest @ ..] => {
                    path.push(b'\\');
                    bytes = rest;
                }
                [b'\\', b'x', a, b, rest @ ..]
                    if matches!(a, b'8'..=b'9' | b'A'..=b'F') && b.is_ascii_hexdigit() =>
                {
                    let nibble = |b: u8| (b as char).to_digit(16).unwrap() as u8;
                    path.push(nibble(*a) << 4 | nibble(*b));
                    bytes = rest;
                }
                _ => {
                    path.push(bytes[0]);
                    bytes = &bytes[1..];
                }
            }
        }
        return Cow::Owned(std::ffi::OsString::from_vec(path));
    }
    Cow::Borrowed(OsStr::new(name))
}

// Keep ordinary clipboard paths native. Use Git's quoted syntax when a
// one-line UTF-8 string could name a different file.
pub fn clipboard(name: &str, root: Option<&Path>) -> String {
    use std::fmt::Write;
    let raw = native(name);
    let path = match root {
        Some(root) => {
            let path = root.join(raw);
            // Whoever pastes it is likely working on that computer.
            Cow::Owned(match crate::host::split(&path) {
                Some((_, there)) => there.into(),
                None => path.into_os_string(),
            })
        }
        None => raw,
    };
    if let Some(s) = path.to_str()
        && !s.starts_with('"')
        && !s.chars().any(char::is_control)
    {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    for &b in path.as_encoded_bytes() {
        match b {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b' '..=b'~' => out.push(b as char),
            _ => write!(out, "\\{b:03o}").unwrap(),
        }
    }
    out.push('"');
    out
}

// Porcelain blame quotes unusual filenames like C strings even with -z.
// The octal escapes describe bytes, including those in a UTF-8 character.
pub fn unquote(value: &str) -> Option<Cow<'_, Path>> {
    let Some(quoted) = value.strip_prefix('"') else {
        return Some(Cow::Borrowed(Path::new(value)));
    };
    let mut bytes = quoted.strip_suffix('"')?.bytes();
    let mut path = Vec::with_capacity(quoted.len());
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            path.push(b);
            continue;
        }
        path.push(match bytes.next()? {
            c @ (b'"' | b'\\') => c,
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            c @ b'0'..=b'3' => {
                let digits = [c, bytes.next()?, bytes.next()?];
                u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 8).ok()?
            }
            _ => return None,
        });
    }
    if path.contains(&0) {
        return None;
    }
    #[cfg(unix)]
    let path = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path);
    #[cfg(windows)]
    let path = String::from_utf8(path).ok()?;
    Some(Cow::Owned(path.into()))
}

// A pasted or recently visited path can bypass walk(). Check the same
// directory boundaries, including when a parent has become a symlink.
pub fn listed_file(root: &Path, name: &str) -> bool {
    entry_type(root, &relative(name)).is_some_and(|ty| !ty.is_dir())
}

pub fn entry_type(root: &Path, path: &Path) -> Option<fs::FileType> {
    inspect(root, path, |_| {}).ok()
}

/// Where a link leads, even if nothing is there yet.
pub fn destination(link: &Path) -> Option<PathBuf> {
    let target = link.read_link().ok()?;
    link.canonicalize().ok().or_else(|| {
        let target = link.parent()?.join(target);
        let folder = target.parent()?.canonicalize().ok()?;
        Some(folder.join(target.file_name()?))
    })
}

// A directory in a previously valid path may now be a file or a link.
// The watcher needs the same boundary as the reader, including the last
// surviving folder when part of the path has disappeared.
pub fn inspect(
    root: &Path,
    path: &Path,
    mut parent: impl FnMut(&Path),
) -> std::io::Result<fs::FileType> {
    let mut parts = path.components().peekable();
    let mut file = root.to_owned();
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        parent(&file);
        file.push(part);
        let ty = file.symlink_metadata()?.file_type();
        if parts.peek().is_none() {
            return Ok(ty);
        }
        if !ty.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
    }
    Err(std::io::ErrorKind::InvalidInput.into())
}

// Use the same restrictions before offering Cut or Paste and at save
// time. A hard link created since the file opened must still block a save.
pub fn edit_metadata(file: &fs::File) -> anyhow::Result<fs::Metadata> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "Read-only file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // None are left once another program puts a new file in its place.
        ensure!(meta.nlink() <= 1, "Hard-linked files are read-only");
        ensure!(
            meta.mode() & 0o6000 == 0,
            "Files with set-ID bits are read-only"
        );
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw(),
            "Replacing this file would change its owner"
        );
    }
    #[cfg(windows)]
    crate::windows_file::identity(file)?;
    Ok(meta)
}

pub enum Walk {
    Descend,
    Skip,
    Stop,
}

pub fn walk(
    root: &Path,
    cancelled: impl Fn() -> bool,
    visit: impl FnMut(&str, fs::FileType, &Path) -> Walk,
) -> Option<String> {
    walk_first(root, |_, _| true, cancelled, visit)
}

// Keep an unreadable directory visible and continue with its siblings. This has
// the first problem and how many others there were.
#[derive(Default)]
struct Problems(Option<(String, usize)>);

impl Problems {
    fn add(&mut self, text: String) {
        match &mut self.0 {
            Some((_, more)) => *more += 1,
            None => self.0 = Some((text, 0)),
        }
    }

    fn text(self) -> Option<String> {
        self.0.map(|(text, more)| match more {
            0 => text,
            more => format!("{text} · and {more} more like it"),
        })
    }

    fn name<'a>(&mut self, root: &Path, file: &'a Path) -> Option<Cow<'a, str>> {
        let path = file.strip_prefix(root).ok().and_then(display);
        if path.is_none() {
            self.add(format!(
                "Cannot display a non-UTF-8 path in {}",
                file.parent().unwrap_or(root).display()
            ));
        }
        path
    }

    // Siblings share the same prefix. Compare native strings without parsing
    // each path again on every comparison.
    fn children(
        &mut self,
        dir: &Path,
        cancelled: &impl Fn() -> bool,
    ) -> Vec<(PathBuf, fs::FileType)> {
        let mut children = vec![];
        match fs::read_dir(dir) {
            Ok(entries) => {
                for entry in entries {
                    if cancelled() {
                        break;
                    }
                    match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                        Ok(pair) => children.push(pair),
                        Err(e) => self.add(format!("{} · {e}", dir.display())),
                    }
                }
            }
            Err(e) => self.add(format!("{} · {e}", dir.display())),
        }
        children.sort_unstable_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
        children
    }
}

// Visit whatever isn't wanted first once everything else is done.
// Symlinks are entries in their own right. Never descend through one.
pub fn walk_first(
    root: &Path,
    first: impl Fn(&str, fs::FileType) -> bool,
    cancelled: impl Fn() -> bool,
    mut visit: impl FnMut(&str, fs::FileType, &Path) -> Walk,
) -> Option<String> {
    let mut problems = Problems::default();
    let mut pending = problems.children(root, &cancelled);
    pending.reverse();
    let mut later = Some(vec![]);
    loop {
        let Some((file, ty)) = pending.pop() else {
            let Some(rest) = later.take() else { break };
            pending = rest;
            pending.reverse();
            continue;
        };
        if cancelled() {
            break;
        }
        let Some(path) = problems.name(root, &file) else {
            continue;
        };
        if let Some(later) = &mut later
            && !first(&path, ty)
        {
            later.push((file, ty));
            continue;
        }
        match visit(&path, ty, &file) {
            Walk::Stop => break,
            Walk::Descend if ty.is_dir() => {
                pending.extend(problems.children(&file, &cancelled).into_iter().rev());
            }
            _ => {}
        }
    }
    problems.text()
}

/// Level by level, so that whatever is near the top comes first however much
/// there is further down.
pub fn walk_levels(
    root: &Path,
    cancelled: impl Fn() -> bool,
    mut visit: impl FnMut(&str, fs::FileType, &Path) -> Walk,
) -> Option<String> {
    let mut problems = Problems::default();
    let mut folders = VecDeque::from([root.to_owned()]);
    while let Some(folder) = folders.pop_front() {
        for (file, ty) in problems.children(&folder, &cancelled) {
            if cancelled() {
                return problems.text();
            }
            let Some(path) = problems.name(root, &file) else {
                continue;
            };
            match visit(&path, ty, &file) {
                Walk::Stop => return problems.text(),
                Walk::Descend if ty.is_dir() => folders.push_back(file),
                _ => {}
            }
        }
    }
    problems.text()
}
