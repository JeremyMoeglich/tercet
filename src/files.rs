//! The file browser has a different source of truth from a comparison.
//! There is no directory index. Read the visible folders, or walk the
//! filesystem on demand for a filter or search.
use crate::git::Snapshot;
use std::fs;
use std::{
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
            pending[start..].sort_unstable_by(|a, b| b.0.file_name().cmp(&a.0.file_name()));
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
        let Some(path) = file.strip_prefix(root).ok().and_then(Path::to_str) else {
            unreadable.get_or_insert_with(|| {
                format!(
                    "Cannot display a non-UTF-8 path in {}",
                    file.parent().unwrap_or(root).display()
                )
            });
            continue;
        };
        #[cfg(windows)]
        let path = &path.replace('\\', "/");
        match visit(path, ty, &file) {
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
