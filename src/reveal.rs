//! Reveal a working-tree path in the user's file manager. For a historical
//! path with no disk entry, open the closest surviving directory instead.
use anyhow::{Context, Result};
use std::path::Path;

fn target<'a>(root: &'a Path, path: &'a Path) -> Result<(&'a Path, bool)> {
    anyhow::ensure!(
        path.starts_with(root)
            && path
                .components()
                .all(|c| c != std::path::Component::ParentDir),
        "Path outside project"
    );
    if path.symlink_metadata().is_ok() {
        return Ok((path, true));
    }
    let dir = path
        .ancestors()
        .skip(1)
        .take_while(|p| p.starts_with(root))
        .find(|p| p.is_dir())
        .context("Folder no longer exists")?;
    Ok((dir, false))
}

pub fn reveal(root: &Path, path: &Path) -> Result<()> {
    let path = root.join(path);
    let (path, select) = target(root, &path)?;
    show(path, select)
}

#[cfg(windows)]
fn show(path: &Path, select: bool) -> Result<()> {
    let mut cmd = crate::command("explorer.exe");
    if select {
        cmd.arg("/select,");
    }
    // Explorer can return a nonzero status after handing off to an existing window.
    cmd.arg(path.components().collect::<std::path::PathBuf>())
        .status()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn show(path: &Path, select: bool) -> Result<()> {
    let mut cmd = crate::command("open");
    if select {
        cmd.arg("-R");
    }
    anyhow::ensure!(
        cmd.arg(path).status()?.success(),
        "Finder could not reveal the item"
    );
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn show(path: &Path, select: bool) -> Result<()> {
    let mut dir = path;
    if select {
        let uri =
            url::Url::from_file_path(path).map_err(|_| anyhow::anyhow!("Invalid file path"))?;
        // gdbus accepts an array of quoted strings. A single argument keeps
        // punctuation, quotes and spaces in the filename unambiguous.
        let items = serde_json::to_string(&[uri.as_str()])?;
        if crate::command("gdbus")
            .args([
                "call",
                "--session",
                "--timeout",
                "4",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &items,
                "",
            ])
            .output()
            .is_ok_and(|r| r.status.success())
        {
            return Ok(());
        }
        dir = path.parent().context("No containing folder")?;
    }
    anyhow::ensure!(
        crate::command("xdg-open").arg(dir).status()?.success(),
        "Could not open the containing folder"
    );
    Ok(())
}

#[test]
fn existing_and_deleted_targets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let folder = root.join("lib & utils");
    std::fs::create_dir(&folder)?;
    let path = folder.join("name with 'quotes'.rs");
    std::fs::write(&path, "")?;
    assert_eq!(target(root, &path)?, (path.as_path(), true));
    assert_eq!(target(root, &folder)?, (folder.as_path(), true));
    assert_eq!(
        target(root, &folder.join("gone/test.rs"))?,
        (folder.as_path(), false)
    );
    assert!(target(root, &root.join("../outside")).is_err());
    Ok(())
}
