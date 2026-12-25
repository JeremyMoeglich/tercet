//! The folder for what every window shares. Files are replaced as a whole,
//! so only a window that changes one needs the lock.
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet")
}

/// Where windows find each other. Nothing in it outlives a login.
pub fn windows() -> PathBuf {
    dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet-windows")
}

// Replacing a file would also replace a lock on it. Hold a stable, empty
// neighbor for the full read, change and write.
pub fn lock(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("places.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub fn write(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    std::io::Write::write_all(&mut file.as_file(), &serde_json::to_vec_pretty(value)?)?;
    file.persist(path)?;
    Ok(())
}
