//! The file browser has a different source of truth from a comparison.
//! There is no directory index. Read the visible folders, or walk the
//! filesystem on demand for a filter or search.
use crate::git::Snapshot;
use anyhow::ensure;
use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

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

    pub fn comparison(&self) -> Option<&Arc<Snapshot>> {
        match self {
            Self::Comparison(s) => Some(s),
            Self::Folder(_) => None,
        }
    }
}

// Disk names double literal backslashes and escape non-UTF-8 bytes.
// This keeps the tree, path picker and content search on the same unique
// string key without a path lookup table or a lossy replacement character.
pub fn display(path: &Path) -> Option<Cow<'_, str>> {
    #[cfg(unix)]
    {
        use std::{fmt::Write, os::unix::ffi::OsStrExt};
        if let Some(s) = path.to_str()
            && !s.contains('\\')
        {
            return Some(Cow::Borrowed(s));
        }
        let mut name = String::new();
        for chunk in path.as_os_str().as_bytes().utf8_chunks() {
            name.push_str(&chunk.valid().replace('\\', "\\\\"));
            for b in chunk.invalid() {
                write!(name, "\\x{b:02X}").unwrap();
            }
        }
        Some(Cow::Owned(name))
    }
    #[cfg(windows)]
    path.to_str().map(|s| Cow::Owned(s.replace('\\', "/")))
}

pub fn relative(name: &str, disk: bool) -> Cow<'_, Path> {
    #[cfg(unix)]
    if disk && name.contains('\\') {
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
        return Cow::Owned(std::ffi::OsString::from_vec(path).into());
    }
    #[cfg(windows)]
    let _ = disk;
    Cow::Borrowed(Path::new(name))
}

// Copy native spelling where possible. Keep the reversible display form
// for names the text clipboard cannot represent.
pub fn clipboard(name: &str, disk: bool) -> Cow<'_, str> {
    if let Cow::Owned(path) = relative(name, disk)
        && let Ok(s) = path.into_os_string().into_string()
    {
        return Cow::Owned(s);
    }
    Cow::Borrowed(name)
}

// Pasted paths come from the OS as well as Tercet. Resolve literal
// backslashes before considering escapes for non-UTF-8 bytes.
pub fn pasted(root: &Path, name: &str) -> Option<String> {
    let path = Path::new(name);
    if entry_type(root, path).is_some_and(|ty| !ty.is_dir()) {
        return Some(display(path)?.into_owned());
    }
    (relative(name, true).to_str().is_none() && listed_file(root, name)).then(|| name.to_owned())
}

// A pasted or recently visited path can bypass walk(). Check the same
// directory boundaries, including when a parent has become a symlink.
pub fn listed_file(root: &Path, name: &str) -> bool {
    entry_type(root, &relative(name, true)).is_some_and(|ty| !ty.is_dir())
}

pub fn entry_type(root: &Path, path: &Path) -> Option<fs::FileType> {
    let mut parts = path.components().peekable();
    let mut file = root.to_owned();
    while let Some(std::path::Component::Normal(part)) = parts.next() {
        file.push(part);
        let ty = file.symlink_metadata().ok()?.file_type();
        if parts.peek().is_none() {
            return Some(ty);
        }
        if !ty.is_dir() {
            break;
        }
    }
    None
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
        ensure!(meta.nlink() == 1, "Hard-linked files are read-only");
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

// Keep an unreadable directory visible and continue with its siblings.
// Symlinks are entries in their own right. Never descend through one.
pub fn walk(
    root: &Path,
    cancelled: impl Fn() -> bool,
    mut visit: impl FnMut(&str, fs::FileType, &Path) -> Walk,
) -> Option<String> {
    let mut warning = None;
    let mut pending = vec![];
    let mut children =
        |dir: &Path, pending: &mut Vec<(PathBuf, fs::FileType)>| -> std::io::Result<()> {
            let start = pending.len();
            for entry in fs::read_dir(dir)? {
                if cancelled() {
                    break;
                }
                match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                    Ok(pair) => pending.push(pair),
                    Err(e) => {
                        warning.get_or_insert_with(|| format!("{} · {e}", dir.display()));
                    }
                }
            }
            // Siblings share the same prefix. Compare native strings without
            // parsing each path again on every comparison.
            pending[start..].sort_unstable_by(|a, b| b.0.as_os_str().cmp(a.0.as_os_str()));
            Ok(())
        };
    if let Err(e) = children(root, &mut pending) {
        return Some(format!("{} · {e}", root.display()));
    }
    let mut unreadable = None;
    while let Some((file, ty)) = pending.pop() {
        if cancelled() {
            break;
        }
        let Some(path) = file.strip_prefix(root).ok().and_then(display) else {
            unreadable.get_or_insert_with(|| {
                format!(
                    "Cannot display a non-UTF-8 path in {}",
                    file.parent().unwrap_or(root).display()
                )
            });
            continue;
        };
        match visit(&path, ty, &file) {
            Walk::Stop => break,
            Walk::Descend if ty.is_dir() => {
                if let Err(e) = children(&file, &mut pending) {
                    unreadable.get_or_insert_with(|| format!("{} · {e}", file.display()));
                }
            }
            _ => {}
        }
    }
    unreadable.or(warning)
}
