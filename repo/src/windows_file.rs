// Windows exposes positional I/O as seek_read/seek_write. Match Unix FileExt
// so concurrent paging, indexing and copying never rely on the shared cursor.
use std::{fs::File, io, os::windows::fs::FileExt as _};

pub trait FileExt {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
    fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()>;
}

impl FileExt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.seek_read(buf, offset)
    }
    fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.seek_read(buf, offset)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buf = &mut buf[n..];
            offset += n as u64;
        }
        Ok(())
    }
    fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            let n = self.seek_write(buf, offset)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            buf = &buf[n..];
            offset += n as u64;
        }
        Ok(())
    }
}

pub fn identity(file: &File) -> anyhow::Result<(u32, u32, u32)> {
    use anyhow::ensure;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the File owns the live handle and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(info.nNumberOfLinks == 1, "Hard-linked files are read-only");
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

// MoveFileEx would give the new file the directory's default ACL. ReplaceFile
// transfers the original permissions and alternate streams along with its name.
pub fn replace(
    path: &std::path::Path,
    current: File,
    temp: tempfile::NamedTempFile,
) -> anyhow::Result<()> {
    use anyhow::ensure;
    use std::{os::windows::ffi::OsStrExt, path::Path, ptr};
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }
    ensure!(
        identity(&current)? == identity(&File::open(path)?)?,
        "File replaced on disk"
    );
    drop(current);
    // Supplying a backup name keeps the old contents recoverable even on
    // partial ReplaceFile failures. On success both temporary names go away.
    let dir = tempfile::tempdir_in(temp.path().parent().unwrap())?;
    let new = dir.path().join("new");
    let old = dir.path().join("original");
    temp.into_temp_path().persist(&new)?;
    // SAFETY: the three paths are NUL-terminated and live for this call.
    if unsafe {
        ReplaceFileW(
            wide(path).as_ptr(),
            wide(&new).as_ptr(),
            wide(&old).as_ptr(),
            0,
            ptr::null(),
            ptr::null(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if old.try_exists().unwrap_or(true) {
            let _ = dir.keep();
            anyhow::bail!("{error} · Original preserved at {}", old.display());
        }
        return Err(error.into());
    }
    Ok(())
}
