//! A save either replaces exactly the text the reader saw, returns
//! a newer working copy to check, or fails without writing the file.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
};

// A replacement file inherits the directory's default ACL, which can
// differ from the original's. Preserve user metadata, never transfer file
// capabilities, and stop if a protected label would change.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn preserve_attributes(current: &fs::File, temp: &fs::File) -> Result<()> {
    use rustix::fs::{
        XattrFlags, fgetxattr, fgetxattr_query, flistxattr, flistxattr_query, fremovexattr,
        fsetxattr,
    };
    use std::collections::BTreeMap;
    fn attributes(file: &fs::File) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
        let mut attrs = BTreeMap::new();
        let size = match flistxattr_query(file) {
            Ok(0) | Err(rustix::io::Errno::NOTSUP) => return Ok(attrs),
            n => n?,
        };
        let mut names = vec![0; size];
        let n = flistxattr(file, &mut names)?;
        let mut remaining = 1 << 20;
        for key in names[..n].split(|b| *b == 0).filter(|k| !k.is_empty()) {
            let size = fgetxattr_query(file, key)?;
            ensure!(
                size <= remaining,
                "File has too much extended metadata for a small edit"
            );
            remaining -= size;
            let mut value = vec![0; size];
            ensure!(
                fgetxattr(file, key, &mut value)? == size,
                "File metadata changed"
            );
            attrs.insert(key.to_vec(), value);
        }
        Ok(attrs)
    }
    let mut inherited = attributes(temp)?;
    let editable = |key: &[u8]| {
        cfg!(target_os = "macos") || key.starts_with(b"user.") || key == b"system.posix_acl_access"
    };
    for (key, value) in attributes(current)? {
        if inherited.remove(&key).as_ref() != Some(&value) {
            ensure!(editable(&key), "Cannot preserve protected file metadata");
            fsetxattr(temp, key.as_slice(), &value, XattrFlags::empty())?;
        }
    }
    for key in inherited.keys() {
        ensure!(
            editable(key),
            "Cannot replace a file with different protected metadata"
        );
        fremovexattr(temp, key.as_slice())?;
    }
    Ok(())
}

// The errors also explain why a file that was opened for reading can't be
// edited.
pub(super) fn open(root: &Path, relative: &Path) -> Result<(fs::File, fs::Metadata)> {
    match crate::files::inspect(root, relative, |_| {}) {
        Ok(ty) if ty.is_symlink() => bail!("Symbolic links are read-only"),
        Err(e) if e.kind() == ErrorKind::NotFound => bail!("File was deleted"),
        ty => ensure!(
            ty.is_ok_and(|ty| ty.is_file()),
            "This path is no longer a regular file"
        ),
    }
    // Opening without truncating also respects write permissions in a
    // writable directory. Replacing a hard link would silently split it.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join(relative))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => anyhow::anyhow!("File is write-protected"),
            _ => e.into(),
        })?;
    let meta = crate::files::edit_metadata(&file)?;
    Ok((file, meta))
}

pub(super) fn replace(
    root: &Path,
    relative: &Path,
    old: &str,
    new: &str,
    bom: bool,
) -> Result<Option<String>> {
    ensure!(
        new.len() + 3 * usize::from(bom) <= crate::pages::SMALL_FILE as usize
            && crate::pages::fits_in_memory(new),
        "This edit would require the paged viewer"
    );
    let (current, meta) = open(root, relative)?;
    let path = root.join(relative);
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing folder")?)
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => {
                anyhow::anyhow!("Cannot write to the containing folder")
            }
            _ => e.into(),
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, fchown};
        let target = temp.as_file().metadata()?;
        ensure!(
            meta.uid() == target.uid(),
            "Replacing this file would change its owner"
        );
        if meta.gid() != target.gid() {
            fchown(temp.as_file(), None, Some(meta.gid()))?;
        }
    }
    let prefix = if bom { "\u{feff}" } else { "" };
    temp.write_all(prefix.as_bytes())?;
    temp.write_all(new.as_bytes())?;
    temp.as_file().set_permissions(meta.permissions())?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    preserve_attributes(&current, temp.as_file()).context("Cannot preserve file attributes")?;
    let mut bytes = Vec::with_capacity(old.len() + prefix.len() + 1);
    (&current)
        .take(crate::pages::SMALL_FILE + 1)
        .read_to_end(&mut bytes)?;
    let fresh = fs::symlink_metadata(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            fresh.ino() == meta.ino() && fresh.dev() == meta.dev() && fresh.nlink() == 1,
            "File replaced on disk"
        );
        ensure!(
            (fresh.ctime(), fresh.ctime_nsec()) == (meta.ctime(), meta.ctime_nsec()),
            "File changed on disk"
        );
    }
    ensure!(
        fresh.is_file()
            && fresh.len() == meta.len()
            && fresh.modified()? == meta.modified()?
            && bytes.len() as u64 == fresh.len()
            && fresh.len() <= crate::pages::SMALL_FILE,
        "File changed on disk"
    );
    if bytes.strip_prefix(prefix.as_bytes()) != Some(old.as_bytes()) {
        // The entire read must still be a small editable file with the same encoding.
        let data = String::from_utf8(bytes)
            .ok()
            .context("File changed on disk")?;
        ensure!(
            data.starts_with('\u{feff}') == bom
                && !data.contains('\0')
                && crate::pages::fits_in_memory(&data),
            "File changed on disk"
        );
        return Ok(Some(if bom {
            data[prefix.len()..].to_owned()
        } else {
            data
        }));
    }
    #[cfg(windows)]
    crate::windows_file::replace(&path, current, temp)?;
    #[cfg(not(windows))]
    temp.persist(&path)?;
    Ok(None)
}

#[test]
fn saving_checks_the_displayed_bytes_including_the_bom() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = Path::new("source");
    fs::write(root.join(path), "\u{feff}one\r\n")?;
    assert!(replace(root, path, "one\r\n", "two", true)?.is_none());
    assert_eq!(fs::read_to_string(root.join(path))?, "\u{feff}two");
    fs::write(root.join(path), "\u{feff}new")?;
    assert_eq!(
        replace(root, path, "two", "lost", true)?.as_deref(),
        Some("new")
    );
    assert!(replace(root, path, "new", "lost", false).is_err());
    assert_eq!(fs::read_to_string(root.join(path))?, "\u{feff}new");
    fs::hard_link(root.join(path), root.join("other"))?;
    assert!(replace(root, path, "new", "split", true).is_err());
    Ok(())
}
