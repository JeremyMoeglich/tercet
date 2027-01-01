//! Temporary folders. A killed process can't remove its own, so each holds a
//! lock that the system releases, and the next window removes what is left.
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

const PREFIX: &str = "tercet-";
const LOCK: &str = "in-use";

#[derive(Debug)]
pub struct Scratch {
    lock: Option<fs::File>,
    dir: PathBuf,
}

impl Scratch {
    pub fn new() -> Result<Self> {
        Self::within(&std::env::temp_dir())
    }

    pub fn within(parent: &Path) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(PREFIX);
        // Other users can list the temporary folder.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir_in(parent)?;
        // Named once it is locked, so that a sweep never finds it free.
        let lock = tempfile::NamedTempFile::new_in(&dir)?;
        lock.as_file().lock()?;
        let lock = Some(lock.persist(dir.path().join(LOCK))?);
        Ok(Self {
            lock,
            dir: dir.keep(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Closing isn't enough while a program that is just starting still has
        // a copy of the file. Windows keeps open files in their folder.
        if let Some(lock) = self.lock.take() {
            let _ = lock.unlock();
        }
        remove(&self.dir);
    }
}

// A program may outlive its window for a moment and still write here. Leave
// what couldn't be removed to a later sweep, which looks for a lock.
fn remove(dir: &Path) {
    #[cfg(unix)]
    open_up(dir);
    if fs::remove_dir_all(dir).is_err() {
        let _ = fs::File::create(dir.join(LOCK));
    }
}

/// Layers of a file system leave folders that not even their owner can list.
#[cfg(unix)]
pub fn open_up(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if meta.permissions().mode() & 0o700 == 0 {
                let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700));
            }
            open_up(&entry.path());
        }
    }
}

/// Remove what a crash, Ctrl+C or a kill left behind.
pub fn sweep() {
    sweep_in(&std::env::temp_dir());
}

pub fn sweep_in(parent: &Path) {
    for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let dir = entry.path();
        let lock = fs::File::options().write(true).open(dir.join(LOCK));
        if lock.is_ok_and(|lock| lock.try_lock().is_ok()) {
            remove(&dir);
        }
    }
}

#[test]
fn a_sweep_removes_only_what_nobody_uses() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let used = Scratch::within(parent.path())?;
    let left = parent.path().join("tercet-left");
    let other = parent.path().join("tercet-windows");
    for dir in [&left, &other] {
        fs::create_dir(dir)?;
        fs::write(dir.join("file"), "")?;
    }
    fs::write(left.join(LOCK), "")?;
    sweep_in(parent.path());
    assert!(used.path().exists() && other.exists() && !left.exists());

    // Someone still works in a folder that is no longer needed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let busy = used.path().join("busy");
        let allow = |mode| fs::set_permissions(&busy, fs::Permissions::from_mode(mode));
        fs::create_dir(&busy)?;
        fs::write(busy.join("file"), "")?;
        allow(0o500)?;
        drop(used);
        allow(0o700)?;
        assert!(busy.exists());
        sweep_in(parent.path());
        assert!(!busy.exists());
    }
    Ok(())
}
