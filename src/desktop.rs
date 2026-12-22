//! Explicit desktop actions for the worktree. Only Reveal may fall back to
//! the containing directory if a path no longer exists on disk.
use anyhow::{Context, Result, ensure};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Reveal,
    DefaultApp,
}

impl Desktop {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Reveal => "Show in file manager",
            Self::DefaultApp => "Open with default app",
        }
    }

    pub fn run(self, root: &Path, relative: &Path) -> Result<()> {
        let path = root.join(relative);
        match self {
            Self::Reveal => {
                let (path, select) = target(root, &path)?;
                reveal(path, select)
            }
            Self::DefaultApp => {
                check(root, relative)?;
                open(&path)
            }
        }
    }
}

// The OS can run a program for an association, including a script or a
// shortcut. Offer direct handoff for document types we recognize.
pub fn document(path: &Path) -> bool {
    const DOCUMENTS: &str = "
        txt log md rst rtf epub pdf csv tsv json xml yaml yml toml srt vtt
        doc docx docm xls xlsx xlsm xltx xltm ppt pptx odt ods odp pages key numbers
        jpg jpeg png apng webp gif bmp heic heif avif tiff tif ico svg raw exr hdr
        psd ai kra xcf ora afphoto afdesign blend obj fbx 3ds stl 3mf gltf glb usd usdz
        mkv webm mp4 m4v mov avi flv mpg mpeg ogv wmv m2ts
        wav aif aiff mp3 flac m4a aac ogg opus wma mid midi
        zip tar gz tgz bz2 xz zst zstd 7z rar";
    path.extension().is_some_and(|ext| {
        DOCUMENTS
            .split_ascii_whitespace()
            .any(|name| ext.eq_ignore_ascii_case(name))
    }) && path
        .components()
        .all(|c| matches!(c,std::path::Component::Normal(p) if !p.eq_ignore_ascii_case(".git")))
}

fn check(root: &Path, relative: &Path) -> Result<()> {
    ensure!(
        root.is_absolute() && document(relative),
        "Choose a document in the worktree"
    );
    ensure!(
        crate::files::inspect(root, relative, |_| {})?.is_file(),
        "Only regular files on disk can be opened"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            root.join(relative).symlink_metadata()?.permissions().mode() & 0o111 == 0,
            "This file is executable. Use Show in file manager to inspect it."
        );
    }
    Ok(())
}

#[cfg(windows)]
fn open(path: &Path) -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    for part in path.components() {
        if let std::path::Component::Normal(p) = part {
            let name = p.to_string_lossy();
            ensure!(
                !name.contains(':') && !name.ends_with([' ', '.']),
                "Invalid Windows filename"
            );
        }
    }
    // The job owns this thread. Initialise COM for the shell handler,
    // pass a terminated path directly and supply no command line.
    let result = unsafe {
        ensure!(
            CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0,
            "Could not start the Windows shell"
        );
        let handle = ShellExecuteW(
            ptr::null_mut(),
            windows_sys::w!("open"),
            wide.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
        CoUninitialize();
        handle as isize
    };
    ensure!(
        result > 32,
        "Windows could not open this document (shell error {result})"
    );
    Ok(())
}

#[cfg(unix)]
fn open(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    let program = std::path::PathBuf::from("/usr/bin/open");
    #[cfg(not(target_os = "macos"))]
    let program = crate::process::on_path("xdg-open").context("Could not find xdg-open on PATH")?;
    ensure!(
        crate::command(program).arg(path).status()?.success(),
        "Check the default application for this file type"
    );
    Ok(())
}

fn target<'a>(root: &'a Path, path: &'a Path) -> Result<(&'a Path, bool)> {
    ensure!(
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

#[cfg(windows)]
fn reveal(path: &Path, select: bool) -> Result<()> {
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
fn reveal(path: &Path, select: bool) -> Result<()> {
    let mut cmd = crate::command("/usr/bin/open");
    if select {
        cmd.arg("-R");
    }
    ensure!(
        cmd.arg(path).status()?.success(),
        "Finder could not reveal the item"
    );
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn reveal(path: &Path, select: bool) -> Result<()> {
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
    open(dir)
}

#[test]
fn existing_and_deleted_targets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let folder = root.join("lib & utils");
    std::fs::create_dir(&folder)?;
    let path = folder.join("name with 'quotes'.BLEND");
    std::fs::write(&path, "")?;
    assert_eq!(target(root, &path)?, (path.as_path(), true));
    assert_eq!(target(root, &folder)?, (folder.as_path(), true));
    assert_eq!(
        target(root, &folder.join("gone/test.xlsx"))?,
        (folder.as_path(), false)
    );
    assert!(target(root, &root.join("../outside")).is_err());
    check(root, path.strip_prefix(root)?)?;
    assert!(check(root, Path::new("gone/test.xlsx")).is_err());
    assert!(check(root, Path::new("../outside")).is_err());
    assert!(check(root, Path::new("lib & utils")).is_err());
    for name in [
        "chart.pdf.LnK",
        "example.bat",
        "tool.pyz",
        "task.terminal",
        "readme",
        ".git/icon.png",
    ] {
        assert!(!document(Path::new(name)), "{name}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, root.join("link.xlsx"))?;
        assert!(check(root, Path::new("link.xlsx")).is_err());
    }
    Ok(())
}
