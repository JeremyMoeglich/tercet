//! Decoded content that is read while more of it arrives. It stays in memory
//! unless it is too large for that. Only then does it go into a file, which has
//! no name or loses it when closed. What was encrypted never does.
use super::FileExt;
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    sync::{Arc, RwLock},
};

const MEMORY: u64 = 256 << 20;

#[derive(Debug)]
enum Content {
    Memory(Vec<u8>),
    File(File),
}

/// A file, or what a spool holds so far.
#[derive(Clone, Debug)]
pub struct Store(Arc<RwLock<Content>>);

impl From<File> for Store {
    fn from(file: File) -> Self {
        Self(Arc::new(RwLock::new(Content::File(file))))
    }
}

impl Store {
    pub fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        match &*self.0.read().unwrap() {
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
}

impl Default for Spool {
    fn default() -> Self {
        Self::holding(MEMORY)
    }
}

impl Spool {
    pub fn holding(memory: u64) -> Self {
        Self {
            store: Store(Arc::new(RwLock::new(Content::Memory(vec![])))),
            len: 0,
            memory,
            secret: false,
        }
    }

    /// For what was encrypted.
    pub fn secret() -> Self {
        Self {
            secret: true,
            ..Self::holding(u64::MAX)
        }
    }

    pub fn reader(&self) -> Store {
        self.store.clone()
    }

    /// For a program or decoder that can only read a file.
    pub fn finish(self) -> io::Result<File> {
        match &*self.store.0.read().unwrap() {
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
        if end <= self.memory {
            if let Content::Memory(held) = &mut *self.store.0.write().unwrap() {
                held.extend_from_slice(data);
            }
        } else {
            // Readers go on with the memory until all of it is on disk.
            let moved = match &*self.store.0.read().unwrap() {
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
                *self.store.0.write().unwrap() = Content::File(file);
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

// The usual temporary folder may itself be in memory.
fn disk() -> io::Result<File> {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    fs::create_dir_all(&dir)?;
    tempfile::tempfile_in(dir)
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
    assert!(matches!(*reader.0.read().unwrap(), Content::Memory(_)));
    spool.write_all(b" and more")?;
    reader.read(&mut buf, 5)?;
    assert_eq!(&buf, b"t and ");
    assert!(matches!(*reader.0.read().unwrap(), Content::File(_)));
    assert_eq!(io::read_to_string(spool.finish()?)?, "secret and more");
    Ok(())
}
