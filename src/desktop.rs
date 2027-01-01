//! Explicit desktop actions for the worktree. Only Reveal may fall back to
//! the containing directory if a path no longer exists on disk.
use anyhow::{Context, Result, ensure};
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    Reveal,
    DefaultApp,
    MakeDefault,
}

impl Desktop {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Reveal => "Show in file manager",
            Self::DefaultApp => "Open with default app",
            Self::MakeDefault => "Make Tercet the default for this file type",
        }
    }

    // Returns what to tell the user when the result isn't visible.
    pub fn run(self, root: &Path, relative: &Path) -> Result<Option<String>> {
        let path = root.join(relative);
        match self {
            Self::Reveal => {
                let (path, select) = target(root, &path)?;
                reveal(path, select)?;
            }
            Self::DefaultApp => {
                check(root, relative)?;
                open(&path)?;
            }
            Self::MakeDefault => return association::take(&path).map(Some),
        }
        Ok(None)
    }
}

// Callers accept only web addresses from text.
pub fn browse(url: &url::Url) -> Result<()> {
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Only web links can be opened"
    );
    #[cfg(windows)]
    shell(url.as_str().as_ref(), windows_sys::w!("open"))?;
    #[cfg(unix)]
    ensure!(
        crate::command(opener()?)
            .arg(url.as_str())
            .status()?
            .success(),
        "Check the default browser"
    );
    Ok(())
}

// The OS can run a program for an association, including a script or a
// shortcut. Offer direct handoff for document types we recognize.
pub fn document(path: &Path) -> bool {
    const DOCUMENTS: &str = "
        txt log md rst rtf epub pdf csv tsv json xml yaml yml toml srt vtt
        doc docx docm xls xlsx xlsm xltx xltm ppt pptx odt ods odp pages key numbers
        jpg jpeg png apng webp gif bmp heic heif avif jxl jp2 tiff tif ico svg raw exr hdr
        qoi tga dds
        ttf otf ttc otc woff woff2
        psd ai kra xcf ora afphoto afdesign blend obj fbx 3ds stl 3mf gltf glb usd usdz
        mkv webm mp4 m4v mov avi flv mpg mpeg ogv wmv m2ts
        wav aif aiff mp3 flac m4a aac ogg opus wma mid midi
        db sqlite sqlite3
        zip tar gz tgz bz2 tbz2 xz txz zst zstd 7z rar";
    path.extension().is_some_and(|ext| {
        DOCUMENTS
            .split_ascii_whitespace()
            .any(|name| ext.eq_ignore_ascii_case(name))
    }) && path
        .components()
        .all(|c| matches!(c,std::path::Component::Normal(p) if !p.eq_ignore_ascii_case(".git")))
}

/// Let the system's own dialog pick a file or folder. Without a dialog there
/// is no answer, unlike when someone cancels it.
pub fn ask(pick: impl FnOnce(rfd::FileDialog) -> Option<PathBuf>) -> Option<Option<PathBuf>> {
    // Over SSH, the desktop's own service would open it on the wrong screen.
    if cfg!(target_os = "linux") && std::env::var_os("SSH_CONNECTION").is_some() {
        return None;
    }
    let asked = Instant::now();
    let path = pick(rfd::FileDialog::new());
    // A missing dialog looks like a cancelled one. Nobody cancels it this
    // quickly.
    (path.is_some() || asked.elapsed() > Duration::from_millis(300)).then_some(path)
}

/// Says why no window opened if nobody would read it in a terminal.
pub fn alert(title: &str, text: &str) {
    // Don't keep a script or an agent waiting for someone to close it.
    #[cfg(target_os = "linux")]
    {
        let zenity = ["--no-markup", "--error", "--title", title, "--text", text];
        let kdialog = ["--title", title, "--error", text];
        for (program, args) in [("zenity", &zenity[..]), ("kdialog", &kdialog)] {
            let mut dialog = crate::command(program);
            if dialog
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
            {
                break;
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    rfd::MessageDialog::new()
        .set_title(title)
        .set_level(rfd::MessageLevel::Error)
        .set_description(text)
        .show();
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
    for part in path.components() {
        if let std::path::Component::Normal(p) = part {
            let name = p.to_string_lossy();
            ensure!(
                !name.contains(':') && !name.ends_with([' ', '.']),
                "Invalid Windows filename"
            );
        }
    }
    // Reopening it here would be no help. Ask for another program.
    let verb = if association::ours(path) {
        windows_sys::w!("openas")
    } else {
        windows_sys::w!("open")
    };
    shell(path.as_os_str(), verb)
}

#[cfg(windows)]
fn shell(target: &std::ffi::OsStr, verb: windows_sys::core::PCWSTR) -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let wide: Vec<_> = target.encode_wide().chain([0]).collect();
    // The job owns this thread. Initialise COM for the shell handler,
    // pass a terminated path directly and supply no command line.
    let result = unsafe {
        ensure!(
            CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0,
            "Could not start the Windows shell"
        );
        let handle = ShellExecuteW(
            ptr::null_mut(),
            verb,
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
fn opener() -> Result<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    return Ok("/usr/bin/open".into());
    #[cfg(not(target_os = "macos"))]
    crate::process::on_path("xdg-open").context("Could not find xdg-open on PATH")
}

#[cfg(unix)]
fn open(path: &Path) -> Result<()> {
    #[cfg(not(target_os = "macos"))]
    if path.is_file() && association::ours(path) {
        return association::open_elsewhere(path);
    }
    ensure!(
        crate::command(opener()?).arg(path).status()?.success(),
        "Check the default application for this file type"
    );
    Ok(())
}

// Which program opens a file type. Installing Tercet only offers it. It
// becomes a default when the user asks.
#[cfg(all(unix, not(target_os = "macos")))]
mod association {
    use super::*;
    use std::{ffi::OsStr, path::PathBuf};

    const ENTRY: &str = "tercet.desktop";

    fn output(program: &str, args: &[&OsStr]) -> Result<String> {
        let path = crate::process::on_path(program)
            .with_context(|| format!("Could not find {program}"))?;
        let out = crate::command(path)
            .env("LC_ALL", "C.UTF-8")
            .args(args)
            .output()?;
        ensure!(
            out.status.success(),
            "{program} failed · {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    fn kind(path: &Path) -> Result<String> {
        let kind = output(
            "xdg-mime",
            &["query".as_ref(), "filetype".as_ref(), path.as_ref()],
        )?;
        ensure!(
            kind.contains('/'),
            "The desktop doesn’t know this file type"
        );
        Ok(kind)
    }

    fn default(kind: &str) -> Result<String> {
        output(
            "xdg-mime",
            &["query".as_ref(), "default".as_ref(), kind.as_ref()],
        )
    }

    fn installed(entry: &str) -> Option<PathBuf> {
        let shared = std::env::var_os("XDG_DATA_DIRS")
            .filter(|dirs| !dirs.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs::data_dir()
            .into_iter()
            .chain(std::env::split_paths(&shared))
            .map(|dir| dir.join("applications").join(entry))
            .find(|path| path.is_file())
    }

    pub fn ours(path: &Path) -> bool {
        kind(path)
            .and_then(|kind| default(&kind))
            .is_ok_and(|entry| entry == ENTRY)
    }

    pub fn open_elsewhere(path: &Path) -> Result<()> {
        let list = output("gio", &["mime".as_ref(), kind(path)?.as_ref()])?;
        let entry = list
            .lines()
            .map(str::trim)
            .filter(|line| line.ends_with(".desktop") && *line != ENTRY)
            .find_map(installed)
            .context(
                "Tercet is the default for this file type and no other app is listed for it",
            )?;
        output("gio", &["launch".as_ref(), entry.as_ref(), path.as_ref()])?;
        Ok(())
    }

    pub fn take(path: &Path) -> Result<String> {
        ensure!(
            installed(ENTRY).is_some(),
            "Install Tercet’s desktop entry first"
        );
        let kind = kind(path)?;
        output(
            "xdg-mime",
            &["default".as_ref(), ENTRY.as_ref(), kind.as_ref()],
        )?;
        ensure!(default(&kind)? == ENTRY, "The desktop kept its own default");
        Ok(format!("Tercet is now the default for {kind}"))
    }
}

// Windows only changes a default in its own settings.
#[cfg(windows)]
mod association {
    use super::*;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::UI::Shell::{ASSOCSTR_EXECUTABLE, AssocQueryStringW};

    pub fn ours(path: &Path) -> bool {
        let Some(name) = path.extension() else {
            return false;
        };
        let name: Vec<_> = [u16::from(b'.')]
            .into_iter()
            .chain(name.encode_wide())
            .chain([0])
            .collect();
        let mut program = [0; 1024];
        let mut length = program.len() as u32;
        let found = unsafe {
            AssocQueryStringW(
                0,
                ASSOCSTR_EXECUTABLE,
                name.as_ptr(),
                std::ptr::null(),
                program.as_mut_ptr(),
                &mut length,
            )
        };
        let end = program.iter().position(|c| *c == 0).unwrap_or(0);
        let program = std::ffi::OsString::from_wide(&program[..end]);
        found == 0
            && Path::new(&program)
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("tercet.exe"))
    }

    pub fn take(path: &Path) -> Result<String> {
        let registered = crate::command("reg.exe")
            .args([
                "query",
                r"HKCU\Software\RegisteredApplications",
                "/v",
                "Tercet",
            ])
            .output()?;
        ensure!(
            registered.status.success(),
            "The portable version isn’t registered with Windows. Use the installer."
        );
        shell(
            "ms-settings:defaultapps?registeredAppUser=Tercet".as_ref(),
            windows_sys::w!("open"),
        )?;
        let name = path.extension().unwrap_or_default().to_string_lossy();
        Ok(format!("Choose Tercet for .{name} in Windows Settings"))
    }
}

#[cfg(target_os = "macos")]
mod association {
    pub fn take(_: &std::path::Path) -> anyhow::Result<String> {
        anyhow::bail!("Choose the app in Finder under Get Info")
    }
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
