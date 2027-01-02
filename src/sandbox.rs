//! Runs a program where it only sees what it is given. Tercet starts itself
//! with a description of that, which builds the surroundings, runs the program
//! in them and ends with it. So every system has the same program to start and
//! to stop.
#[cfg(not(target_os = "linux"))]
mod container;
#[cfg(target_os = "linux")]
mod linux;
pub mod relay;
pub mod rust;
#[cfg(not(target_os = "linux"))]
use container as system;
#[cfg(target_os = "linux")]
use linux as system;

use crate::{process, scratch::Scratch};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub const FLAG: &str = "--sandbox";
/// A project can fill the disk. It ends when no more than this is left.
const LEAST_DISK: u64 = 5 << 30;

/// A program and all that it gets to see.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sandbox {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Where it starts.
    pub folder: PathBuf,
    pub env: Vec<(String, String)>,
    /// Files and folders it can read, and those it can change.
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// Files to read under another name. Only Linux has those.
    pub shown: Vec<(PathBuf, PathBuf)>,
    pub layers: Vec<Layer>,
    pub network: bool,
    /// On the disk that it must not fill.
    pub disk: PathBuf,
    parent: u32,
}

/// A folder that looks as if what is written to it was in there. Only Linux has
/// those.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Layer {
    pub at: PathBuf,
    /// The later ones cover those before them.
    pub below: Vec<PathBuf>,
    pub changes: Changes,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Changes {
    None,
    /// In memory, for as long as it runs.
    Forgotten,
    /// Here, next to an empty folder that the system needs.
    Kept(PathBuf, PathBuf),
}

impl Sandbox {
    /// The command that runs it.
    pub fn command(&self) -> Result<Command> {
        let mut command = process::command(itself()?);
        let here = Self {
            parent: std::process::id(),
            ..self.clone()
        };
        command.arg(FLAG).arg(serde_json::to_string(&here)?);
        Ok(command)
    }
}

/// This program, also after an update has replaced it.
pub fn itself() -> Result<PathBuf> {
    if cfg!(test) {
        return executable();
    }
    if cfg!(target_os = "linux") {
        return Ok("/proc/self/exe".into());
    }
    executable()
}

/// Where it is, for a sandbox to run it as well.
pub fn executable() -> Result<PathBuf> {
    let path = std::env::current_exe().context("Cannot find Tercet itself on disk")?;
    if cfg!(test) {
        // A test is another program. The real one is further up.
        let name = format!("tercet{}", std::env::consts::EXE_SUFFIX);
        let built = path.ancestors().map(|folder| folder.join(&name));
        let found = built.skip(1).find(|path| path.is_file());
        return found.context("Run cargo build before this test");
    }
    Ok(path)
}

/// Why there is no sandbox here, if there is none.
pub fn available() -> Result<(), String> {
    static FOUND: OnceLock<Result<(), String>> = OnceLock::new();
    let found = FOUND.get_or_init(|| system::check().map_err(|error| format!("{error:#}")));
    found.clone()
}

/// What the process started by [`Sandbox::command`] does.
pub fn serve(description: &str) -> ExitCode {
    let run = || -> Result<i32> {
        let sandbox: Sandbox = serde_json::from_str(description)?;
        ensure!(
            free_disk(&sandbox.disk)? > LEAST_DISK,
            "Less than 5 GB is free on the disk with {}",
            sandbox.disk.display()
        );
        let mut running = system::start(&sandbox)?;
        watch(&mut running, &sandbox)
    };
    match run() {
        Ok(code) => {
            // Windows has no other words for what it refused.
            if code as u32 >= 0xc000_0000 {
                eprintln!("Windows ended it with error {:#x}", code as u32);
            }
            std::process::exit(code)
        }
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

/// A file that ends the sandboxes next to it. Windows only takes away what it
/// has made for one if this program can still tell it to.
const STOP: &str = "stop";

/// End one, and wait for that.
pub fn stop(disk: &Path, child: &mut Child) {
    if cfg!(windows) && fs::write(disk.join(STOP), "").is_ok() {
        let end = Instant::now() + Duration::from_secs(5);
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

// What a disk can write in this time has to fit in what is left of it.
const PAUSE: Duration = Duration::from_millis(200);

fn watch(running: &mut system::Running, sandbox: &Sandbox) -> Result<i32> {
    let parent = Parent::new(sandbox.parent);
    loop {
        if let Some(code) = running.ended()? {
            return Ok(code);
        }
        let full = free_disk(&sandbox.disk).is_ok_and(|free| free <= LEAST_DISK);
        if full || parent.gone() || sandbox.disk.join(STOP).exists() {
            running.stop();
            ensure!(!full, "Stopped, because the disk was almost full");
            return Ok(1);
        }
        std::thread::sleep(PAUSE);
    }
}

/// The Tercet that started this one. Nothing should outlive it.
#[cfg(unix)]
struct Parent(u32);

#[cfg(unix)]
impl Parent {
    fn new(id: u32) -> Self {
        Self(id)
    }

    fn gone(&self) -> bool {
        std::os::unix::process::parent_id() != self.0
    }
}

#[cfg(windows)]
struct Parent(Option<std::os::windows::io::OwnedHandle>);

#[cfg(windows)]
impl Parent {
    fn new(id: u32) -> Self {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        // SAFETY: a handle that it returns belongs to nobody else.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, id) };
        Self((!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    fn gone(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };
        self.0.as_ref().is_none_or(|handle| {
            // SAFETY: the handle is open for as long as this exists.
            unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        })
    }
}

#[cfg(unix)]
pub fn free_disk(at: &Path) -> std::io::Result<u64> {
    let stat = rustix::fs::statvfs(at)?;
    Ok(stat.f_bavail * stat.f_frsize)
}

#[cfg(windows)]
pub fn free_disk(at: &Path) -> std::io::Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<_> = at.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    match unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(free),
    }
}

/// Where the files of all sandboxes are. The usual temporary folder can be in
/// memory.
pub fn folder() -> PathBuf {
    let cache = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    cache.join("tercet")
}

fn scratch() -> Result<Scratch> {
    let folder = folder();
    fs::create_dir_all(&folder)?;
    Scratch::within(&folder)
}

/// How much is in a folder.
pub fn size(folder: &Path) -> u64 {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let size = entries.map(|entry| match entry.metadata() {
        Ok(meta) if meta.is_dir() => size(&entry.path()),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    });
    size.sum()
}

/// Remove what a crash left behind.
pub fn sweep() {
    crate::scratch::sweep_in(&folder());
}

/// What this program was started for, if another Tercet did it.
pub fn role(args: &[OsString]) -> Option<ExitCode> {
    if let Some(code) = rust::stand_in(args) {
        return Some(code);
    }
    if let Some(address) = std::env::var_os(relay::ADDRESS) {
        return Some(relay::ask(Path::new(&address), args));
    }
    match args {
        [flag, description] if flag == FLAG => Some(serve(&description.to_string_lossy())),
        [flag, to, cargo @ ..] if flag == rust::COLLECT => {
            Some(rust::collect(Path::new(to), cargo))
        }
        _ => None,
    }
}
