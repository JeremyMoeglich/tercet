//! A save either replaces exactly the text the reader saw, returns a newer
//! working copy to merge with, or fails and leaves the file alone. The new
//! file trades places with the old one, which is checked once more before it
//! is deleted. A write that slips in at the last moment is found there.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
    time::{Duration, Instant},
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

// Whether another program has this file open for writing. The kernel
// grants a read lease only while nobody has. A filesystem without leases
// can't tell.
#[cfg(target_os = "linux")]
fn being_written(file: &fs::File) -> bool {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: the file owns this descriptor and none of these take a pointer.
    unsafe {
        // A program opening the file at this moment sends a signal, which
        // ends the process unless it is one that is ignored by default.
        const F_SETSIG: libc::c_int = 10;
        if libc::fcntl(fd, F_SETSIG, libc::SIGURG) == -1 {
            return false;
        }
        let busy = libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) == -1
            && std::io::Error::last_os_error().kind() == ErrorKind::WouldBlock;
        libc::fcntl(fd, libc::F_SETLEASE, libc::F_UNLCK);
        busy
    }
}
#[cfg(not(target_os = "linux"))]
fn being_written(_: &fs::File) -> bool {
    false
}

// Whether deleting this file would lose nothing another program did to it.
fn untouched(path: &Path, contents: &[u8], permissions: &fs::Permissions) -> bool {
    let check = || -> Result<bool> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Ok(false);
        }
        let file = fs::File::open(path)?;
        let meta = crate::files::edit_metadata(&file)?;
        if being_written(&file) || meta.permissions() != *permissions {
            return Ok(false);
        }
        let mut bytes = Vec::with_capacity(contents.len() + 1);
        file.take(contents.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes == contents)
    };
    check().unwrap_or(false)
}

// Swap the names of two files. False if the filesystem can't.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn exchange(path: &Path, temp: &Path) -> Result<bool> {
    use rustix::{
        fs::{CWD, RenameFlags, renameat_with},
        io::Errno,
    };
    // In this order the last thing a watcher hears about the path is that a
    // file arrived there, not that one left.
    match renameat_with(CWD, path, CWD, temp, RenameFlags::EXCHANGE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => Ok(false),
        done => Ok(done.map(|()| true)?),
    }
}
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn exchange(_: &Path, _: &Path) -> Result<bool> {
    Ok(false)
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
    // Respect write permissions even in a writable directory. Opening the
    // file for writing here would hide whether another program has.
    // Replacing a hard link would silently split it.
    let path = root.join(relative);
    #[cfg(unix)]
    let file = rustix::fs::access(&path, rustix::fs::Access::WRITE_OK)
        .map_err(std::io::Error::from)
        .and_then(|()| fs::File::open(&path));
    #[cfg(not(unix))]
    let file = fs::OpenOptions::new().read(true).write(true).open(&path);
    let file = file.map_err(|e| match e.kind() {
        ErrorKind::PermissionDenied => anyhow::anyhow!("File is write-protected"),
        _ => e.into(),
    })?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) == 0 {
        // Another program put a new file in its place just now.
        return open(root, relative);
    }
    let meta = crate::files::edit_metadata(&file)?;
    Ok((file, meta))
}

// Returns what is on disk instead when that isn't the old text, or the old
// text again when something else happened to the file in the meantime.
pub(super) fn replace(
    root: &Path,
    relative: &Path,
    old: &str,
    new: &str,
    bom: bool,
) -> Result<Option<String>> {
    const LIMIT: u64 = crate::pages::SMALL_FILE;
    let mark = if bom { "\u{feff}" } else { "" };
    let [before, after] = [old, new].map(|text| [mark, text].concat().into_bytes());
    ensure!(
        after.len() as u64 <= LIMIT && crate::pages::fits_in_memory(new),
        "This edit would require the paged viewer"
    );
    let (current, meta) = open(root, relative)?;
    // Many programs empty a file before they write to it. Never take what
    // they have written so far for the whole.
    let started = Instant::now();
    while being_written(&current) {
        ensure!(
            started.elapsed() < Duration::from_millis(250),
            "Another program has this file open for writing"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut bytes = Vec::with_capacity(before.len() + 1);
    (&current).take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes != before {
        // The entire read must still be a small editable file with the same encoding.
        let text = String::from_utf8(bytes)
            .ok()
            .filter(|data| {
                data.len() as u64 <= LIMIT
                    && data.starts_with('\u{feff}') == bom
                    && !data.contains('\0')
                    && crate::pages::fits_in_memory(data)
            })
            .context("File changed on disk")?;
        return Ok(Some(text[mark.len()..].to_owned()));
    }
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
    temp.write_all(&after)?;
    let permissions = meta.permissions();
    temp.as_file().set_permissions(permissions.clone())?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    preserve_attributes(&current, temp.as_file()).context("Cannot preserve file attributes")?;
    let temp = temp.into_temp_path();
    let again = Ok(Some(old.to_owned()));
    if !untouched(&path, &before, &permissions) {
        return again;
    }
    #[cfg(windows)]
    crate::windows_file::replace(&path, current, temp)?;
    #[cfg(not(windows))]
    if !exchange(&path, &temp)? {
        temp.persist(&path)?;
    } else if !untouched(&temp, &before, &permissions) {
        // Another program got there first. Put its file back, and never
        // delete ours if someone has found that one by now.
        if !exchange(&path, &temp).unwrap_or(false) || !untouched(&temp, &after, &permissions) {
            let other = temp.keep()?;
            bail!(
                "File changed twice at once · Other version kept at {}",
                other.display()
            );
        }
        return again;
    }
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

#[cfg(target_os = "linux")]
#[test]
fn programs_can_write_while_the_reader_types() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (root, path) = (dir.path(), Path::new("log"));
    fs::write(root.join(path), "saved 0\n")?;
    let file = root.join(path);
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for n in 0..3000 {
            let mut file = fs::OpenOptions::new().append(true).open(&file)?;
            // Many programs do something else between opening and writing.
            if n % 3 == 0 {
                std::thread::sleep(Duration::from_micros(50));
            }
            file.write_all(format!("written {n}\n").as_bytes())?;
            drop(file);
            std::thread::sleep(Duration::from_micros(100));
        }
        Ok(())
    });
    let mut text = "saved 0\n".to_owned();
    let mut saves = 0;
    while !writer.is_finished() {
        let rest = text.split_once('\n').map_or("", |(_, rest)| rest);
        let new = format!("saved {}\n{rest}", saves + 1);
        text = match replace(root, path, &text, &new, false) {
            Ok(None) => {
                saves += 1;
                new
            }
            Ok(Some(latest)) => latest,
            Err(_) => fs::read_to_string(root.join(path))?,
        };
    }
    writer.join().unwrap()?;
    assert!(saves > 100);
    // Two writes, one just before and one just after the files trade
    // places, leave a second version beside the first.
    let mut found = String::new();
    for file in fs::read_dir(root)? {
        found += &fs::read_to_string(file?.path())?;
    }
    let found: std::collections::HashSet<_> = found.lines().collect();
    let lost = (0..3000).filter(|n| !found.contains(format!("written {n}").as_str()));
    // On a very busy machine, about one run in ten catches the kernel halfway
    // through opening the old file. A plain rename loses dozens.
    assert!(lost.count() <= 3);
    Ok(())
}
