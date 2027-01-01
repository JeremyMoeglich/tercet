//! Decoded content that is read while more of it arrives. It stays in memory
//! unless it is too large for that. Only then does it go into a file, which has
//! no name or loses it when closed. What was encrypted never does.
use super::FileExt;
use crate::theme::size_label;
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    path::PathBuf,
    sync::{Arc, RwLock},
};

const MEMORY: u64 = 256 << 20;
// Files can claim to unpack to any size. Whatever else runs on the computer
// needs this much of what they would fill.
const SPARE: u64 = 1 << 30;
// How much may be written until it is checked again.
const STEP: u64 = 64 << 20;

#[derive(Debug)]
enum Content {
    Memory(Vec<u8>),
    File(File),
}

/// A file, or what a spool holds so far, from some place on.
#[derive(Clone, Debug)]
pub struct Store {
    content: Arc<RwLock<Content>>,
    start: u64,
}

impl From<File> for Store {
    fn from(file: File) -> Self {
        Content::File(file).into()
    }
}

impl From<Content> for Store {
    fn from(content: Content) -> Self {
        Self {
            content: Arc::new(RwLock::new(content)),
            start: 0,
        }
    }
}

impl Store {
    /// The same without what is before this.
    pub fn after(&self, start: u64) -> Self {
        Self {
            content: self.content.clone(),
            start: self.start + start,
        }
    }

    #[cfg(test)]
    pub fn on_disk(&self) -> bool {
        matches!(*self.content.read().unwrap(), Content::File(_))
    }

    pub fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let offset = self.start + offset;
        match &*self.content.read().unwrap() {
            Content::File(file) => file.read_exact_at(buf, offset),
            Content::Memory(held) => {
                let rest = held.get(offset as usize..).unwrap_or_default();
                let bytes = rest.get(..buf.len());
                buf.copy_from_slice(bytes.ok_or(io::ErrorKind::UnexpectedEof)?);
                Ok(())
            }
        }
    }
}

#[derive(Debug)]
pub struct Spool {
    store: Store,
    len: u64,
    // How much may stay in memory.
    memory: u64,
    // Never on disk, not even for a program that needs a file there.
    secret: bool,
    // The length from which on there may be too little room.
    check: u64,
    // How much is free and where, for whether that is on the disk.
    free: fn(bool) -> io::Result<(u64, &'static str)>,
}

impl Default for Spool {
    fn default() -> Self {
        Self::holding(MEMORY)
    }
}

impl Spool {
    pub fn holding(memory: u64) -> Self {
        Self {
            store: Content::Memory(vec![]).into(),
            len: 0,
            memory,
            secret: false,
            check: MEMORY,
            free,
        }
    }

    /// As if there were only room for this much.
    #[cfg(test)]
    pub fn full_after(len: u64) -> Self {
        Self {
            check: len,
            free: |_| Ok((0, "in memory")),
            ..Self::secret()
        }
    }

    /// For what was encrypted.
    pub fn secret() -> Self {
        Self {
            secret: true,
            ..Self::holding(u64::MAX)
        }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn reader(&self) -> Store {
        self.store.clone()
    }

    /// Whether there is room for this much more.
    pub fn fits(&self, more: u64) -> io::Result<bool> {
        let end = self.len.saturating_add(more);
        if end <= self.check {
            return Ok(true);
        }
        let disk = end > self.memory;
        let here = disk == matches!(*self.store.content.read().unwrap(), Content::File(_));
        let needed = if here { more } else { end };
        Ok((self.free)(disk)?.0 >= needed.saturating_add(SPARE))
    }

    /// For a program or decoder that can only read a file.
    pub fn finish(self) -> io::Result<File> {
        match &*self.store.content.read().unwrap() {
            Content::Memory(held) => unnamed(held, self.secret),
            Content::File(file) => {
                let mut file = file.try_clone()?;
                file.rewind()?;
                Ok(file)
            }
        }
    }
}

impl Write for Spool {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let end = self.len + data.len() as u64;
        if end > self.check {
            let (free, place) = (self.free)(end > self.memory)?;
            if free < SPARE {
                let (read, free) = (size_label(self.len), size_label(free));
                let error = format!("Stopped after {read}, with only {free} free {place}");
                return Err(io::Error::other(error));
            }
            self.check = end + STEP;
        }
        if end <= self.memory {
            if let Content::Memory(held) = &mut *self.store.content.write().unwrap() {
                held.extend_from_slice(data);
            }
        } else {
            // Readers go on with the memory until all of it is on disk.
            let moved = match &*self.store.content.read().unwrap() {
                Content::Memory(held) => {
                    let file = disk()?;
                    file.write_all_at(held, 0)?;
                    file.write_all_at(data, self.len)?;
                    Some(file)
                }
                Content::File(file) => {
                    file.write_all_at(data, self.len)?;
                    None
                }
            };
            if let Some(file) = moved {
                *self.store.content.write().unwrap() = Content::File(file);
            }
        }
        self.len = end;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A file with this content that nobody else can find. Linux keeps it in memory.
/// Elsewhere there is none for what must not be on disk.
pub fn unnamed(data: &[u8], secret: bool) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    let mut file = {
        let _ = secret;
        File::from(rustix::fs::memfd_create(
            "tercet",
            rustix::fs::MemfdFlags::CLOEXEC,
        )?)
    };
    #[cfg(not(target_os = "linux"))]
    let mut file = if secret {
        return Err(io::Error::other(
            "FFmpeg needs a file on disk, where nothing that was encrypted may go. Save a copy to open it elsewhere.",
        ));
    } else {
        disk()?
    };
    file.write_all(data)?;
    file.rewind()?;
    Ok(file)
}

fn free(disk: bool) -> io::Result<(u64, &'static str)> {
    Ok(match disk {
        true => (free_disk()?, "on the disk with the cache folder"),
        false => (free_memory()?, "in memory"),
    })
}

// The usual temporary folder may itself be in memory.
fn disk() -> io::Result<File> {
    tempfile::tempfile_in(folder()?)
}

fn folder() -> io::Result<PathBuf> {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn free_disk() -> io::Result<u64> {
    let stat = rustix::fs::statvfs(folder()?)?;
    Ok(stat.f_bavail * stat.f_frsize)
}

#[cfg(windows)]
fn free_disk() -> io::Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<_> = folder()?.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    match unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null_mut(), null_mut()) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(free),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn free_memory() -> io::Result<u64> {
    let info = fs::read_to_string("/proc/meminfo")?;
    let free = info.lines().find_map(|line| {
        let size = line.strip_prefix("MemAvailable:")?.strip_suffix("kB")?;
        Some(size.trim().parse::<u64>().ok()? << 10)
    });
    free.ok_or_else(|| io::Error::other("/proc/meminfo doesn't tell how much memory is free"))
}

#[cfg(windows)]
pub(super) fn free_memory() -> io::Result<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(status.ullAvailPhys),
    }
}

// It moves what doesn't fit to the disk with the system, for as long as there
// is room.
#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn free_memory() -> io::Result<u64> {
    let stat = rustix::fs::statvfs("/")?;
    Ok(stat.f_bavail * stat.f_frsize)
}

#[test]
fn readers_keep_their_place_when_content_outgrows_memory() -> io::Result<()> {
    let mut spool = Spool::holding(8);
    let reader = spool.reader();
    let mut buf = [0; 6];
    assert!(reader.read(&mut buf, 0).is_err());
    spool.write_all(b"secret")?;
    reader.read(&mut buf, 0)?;
    assert_eq!(&buf, b"secret");
    assert!(matches!(
        *reader.content.read().unwrap(),
        Content::Memory(_)
    ));
    spool.write_all(b" and more")?;
    reader.read(&mut buf, 5)?;
    assert_eq!(&buf, b"t and ");
    assert!(matches!(*reader.content.read().unwrap(), Content::File(_)));
    assert_eq!(io::read_to_string(spool.finish()?)?, "secret and more");
    Ok(())
}
