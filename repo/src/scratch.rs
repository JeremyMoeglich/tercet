//! Temporary folders. A killed process can't remove its own, so each holds a
//! lock that the system releases, and the next window removes what is left.
use anyhow::Result;
use std::{fs, path::Path};

const PREFIX: &str = "tercet-";
const LOCK: &str = "in-use";

// The lock is released first, since Windows keeps open files in their folder.
#[derive(Debug)]
pub struct Scratch {
    _lock: fs::File,
    dir: tempfile::TempDir,
}

impl Scratch {
    pub fn new() -> Result<Self> {
        Self::within(&std::env::temp_dir())
    }

    fn within(parent: &Path) -> Result<Self> {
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
        let _lock = lock.persist(dir.path().join(LOCK))?;
        Ok(Self { _lock, dir })
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

/// Remove what a crash, Ctrl+C or a kill left behind.
pub fn sweep() {
    sweep_in(&std::env::temp_dir());
}

fn sweep_in(parent: &Path) {
    for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().starts_with(PREFIX) {
            continue;
        }
        let dir = entry.path();
        let lock = fs::File::options().write(true).open(dir.join(LOCK));
        if lock.is_ok_and(|lock| lock.try_lock().is_ok()) {
            let _ = fs::remove_dir_all(dir);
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
    Ok(())
}
