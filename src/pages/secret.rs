//! What is encrypted, and the passwords that the reader has entered for it.
//! Neither a password nor what it opens ever reaches the disk. An error names
//! the encryption and never the password.
use super::{FileExt, Input, Source};
use anyhow::{Result, bail};
use encoding_rs::WINDOWS_1252;
use std::{
    fmt,
    sync::{Arc, Mutex, MutexGuard},
};

/// A password would open it.
#[derive(Debug)]
pub struct Locked {
    /// Unless the file doesn't say.
    pub cipher: Option<String>,
    /// The name inside an archive.
    pub entry: Option<Arc<str>>,
    /// What is wrong with the password that was just entered.
    pub problem: Option<String>,
    /// Those entered for something else don't open it.
    pub other: bool,
}

impl Locked {
    pub fn with(cipher: Option<String>, entry: Option<Arc<str>>) -> Self {
        Self {
            cipher,
            entry,
            problem: None,
            other: false,
        }
    }
}

impl fmt::Display for Locked {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Encrypted")?;
        match &self.cipher {
            Some(cipher) => write!(f, " with {cipher}"),
            None => Ok(()),
        }
    }
}

/// It can be recognized, but nothing here opens it.
#[derive(Debug)]
pub struct Closed {
    pub what: String,
    pub why: &'static str,
}

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} · {}", self.what, self.why)
    }
}

impl std::error::Error for Locked {}
impl std::error::Error for Closed {}

/// What came of trying a password.
pub enum Attempt<T> {
    Opened(T),
    Wrong,
    /// It seemed to be right, but what comes out is broken.
    Doubtful(anyhow::Error),
}

/// Shared between the window and the reader, for as long as a place is open.
/// Each is tried on everything encrypted there, since versions, entries and
/// nested archives can all have their own.
#[derive(Clone, Default)]
pub struct Passwords(Arc<Mutex<Held>>);

#[derive(Default)]
struct Held {
    // Those that have opened something, the latest first.
    known: Vec<Arc<str>>,
    entered: Option<Arc<str>>,
}

impl Passwords {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap()
    }

    pub fn enter(&self, password: String) {
        self.held().entered = Some(password.into());
    }

    /// One that has opened nothing is of no use.
    pub fn settle(&self) {
        self.held().entered = None;
    }

    pub fn any(&self) -> bool {
        let held = self.held();
        held.entered.is_some() || !held.known.is_empty()
    }

    /// Fails with what is [Locked] if none of them opens it.
    pub fn open<T>(
        &self,
        locked: Locked,
        mut attempt: impl FnMut(&str) -> Result<Attempt<T>>,
    ) -> Result<T> {
        let (known, entered) = {
            let held = self.held();
            (held.known.clone(), held.entered.clone())
        };
        let mut doubt = None;
        for password in known.iter().chain(&entered) {
            match attempt(password)? {
                Attempt::Opened(found) => {
                    let mut held = self.held();
                    if held.entered.as_ref() == Some(password) {
                        held.entered = None;
                        held.known.retain(|known| known != password);
                        held.known.insert(0, password.clone());
                    }
                    return Ok(found);
                }
                Attempt::Wrong => (),
                Attempt::Doubtful(error) => doubt = Some(error),
            }
        }
        let problem = match doubt {
            Some(error) => Some(format!("Wrong password, or the file is damaged: {error:#}")),
            None => entered.map(|_| "Wrong password".into()),
        };
        let other = !known.is_empty();
        bail!(Locked {
            problem,
            other,
            ..locked
        })
    }
}

/// How a ZIP can have stored a password. The format never said, so programs on
/// Windows took the code page of the system or of its console. The letters of
/// Western Europe are at the same place in all versions of the latter.
pub fn spellings(password: &str) -> Vec<Vec<u8>> {
    const CONSOLE: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ";
    const MORE: &str = "áíóúñÑªº¿";
    let mut all = vec![password.as_bytes().to_vec()];
    if !password.is_ascii() {
        let (windows, _, missing) = WINDOWS_1252.encode(password);
        all.extend((!missing).then(|| windows.into_owned()));
        let console = password.chars().map(|c| {
            let at = |letters: &str, first: usize| {
                let i = letters.chars().position(|letter| letter == c)?;
                Some((first + i) as u8)
            };
            match c {
                'ß' => Some(0xe1),
                _ if c.is_ascii() => Some(c as u8),
                _ => at(CONSOLE, 0x80).or_else(|| at(MORE, 0xa0)),
            }
        });
        all.extend(console.collect::<Option<Vec<_>>>());
    }
    all
}

impl Source {
    /// A kind of file that would otherwise only be a heap of bytes.
    pub fn closed(&mut self) -> Result<Option<Closed>> {
        let closed = |what: &str, why| {
            Ok(Some(Closed {
                what: what.into(),
                why,
            }))
        };
        const ARCHIVE: &str = "Tercet can only look into ZIP and tar archives";
        if self.prefix.starts_with(b"7z\xbc\xaf\x27\x1c") {
            return closed("7z archive", ARCHIVE);
        }
        if self.prefix.starts_with(b"Rar!\x1a\x07") {
            return closed("RAR archive", ARCHIVE);
        }
        if self.office()? {
            return closed(
                "Password-protected Office document",
                "Tercet can’t decrypt this format",
            );
        }
        Ok(None)
    }

    // Office puts an encrypted document into a container like those of its
    // older formats, where it is called EncryptedPackage.
    fn office(&mut self) -> Result<bool> {
        const SIZE: u64 = 64 << 20;
        if !self.prefix.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
            return Ok(false);
        }
        if !matches!(self.input, Input::File(..)) && self.size <= SIZE {
            self.buffer_up_to(SIZE)?;
        }
        // A part that is missing only means that this is something else.
        let read = |at: u64, len: usize| {
            let mut buf = vec![0; len];
            match &self.input {
                Input::File(file, _) => file.read_exact_at(&mut buf, at).ok()?,
                _ => buf.copy_from_slice(self.prefix.get(at as usize..)?.get(..len)?),
            }
            Some(buf)
        };
        let number = |at: u64| Some(u32::from_le_bytes(read(at, 4)?.try_into().ok()?));
        let listed = || {
            let shift = *self.prefix.get(30)?;
            if !matches!(shift, 9 | 12) {
                return None;
            }
            let start = |sector: u32| (u64::from(sector) + 1) << shift;
            let mut name = [0; 34];
            for (at, unit) in name
                .as_chunks_mut()
                .0
                .iter_mut()
                .zip("EncryptedPackage".encode_utf16())
            {
                *at = unit.to_le_bytes();
            }
            // Each sector of the directory names the next in a table, the parts
            // of which are listed in the header.
            let mut sector = number(48)?;
            for _ in 0..1024 {
                let entries = read(start(sector), 1 << shift)?;
                if entries.chunks(128).any(|entry| entry.starts_with(&name)) {
                    return Some(());
                }
                let part = sector >> (shift - 2);
                let table = number(76 + 4 * u64::from(part)).filter(|_| part < 109)?;
                let place = sector & ((1 << (shift - 2)) - 1);
                sector = number(start(table) + 4 * u64::from(place))?;
            }
            None
        };
        Ok(listed().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_is_kept_only_once_it_has_opened_something() {
        let passwords = Passwords::default();
        let open = |right: &str| {
            let locked = Locked::with(Some("AES-256".into()), None);
            let result = passwords.open(locked, |password| {
                Ok(match password == right {
                    true => Attempt::Opened(()),
                    false => Attempt::Wrong,
                })
            });
            result.map_err(|e| {
                // Neither may tell what was entered.
                assert!(!format!("{e:?}").contains("hunter"));
                let locked = e.downcast::<Locked>().unwrap();
                (locked.problem, locked.other)
            })
        };
        let wrong = || Some("Wrong password".to_owned());
        assert_eq!(open("hunter2"), Err((None, false)));
        passwords.enter("hunter1".into());
        assert_eq!(open("hunter2"), Err((wrong(), false)));
        passwords.settle();
        assert!(!passwords.any());
        passwords.enter("hunter2".into());
        assert_eq!(open("hunter2"), Ok(()));
        passwords.settle();
        assert_eq!(open("hunter2"), Ok(()));
        // The other version has its own.
        assert_eq!(open("hunter3"), Err((None, true)));
        passwords.enter("hunter3".into());
        assert_eq!((open("hunter3"), open("hunter2")), (Ok(()), Ok(())));
    }

    #[test]
    fn letters_are_tried_as_older_programs_wrote_them() {
        assert_eq!(spellings("plain"), [b"plain"]);
        assert_eq!(
            spellings("Füße"),
            [&b"F\xc3\xbc\xc3\x9fe"[..], b"F\xfc\xdfe", b"F\x81\xe1e"]
        );
        assert_eq!(spellings("ключ").len(), 1);
    }

    #[test]
    fn closed_formats_are_named() -> Result<()> {
        let name = |data: &[u8]| {
            let closed = Source::bytes(data.to_vec()).closed();
            anyhow::Ok(closed?.map(|closed| closed.what))
        };
        // A table of sectors and two sectors of a directory, which the second
        // entry of the table links.
        let office = |last: &str| {
            let mut file = vec![0; 512 * 4];
            file[..8].copy_from_slice(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1");
            file[30] = 9;
            file[48] = 1;
            file[512 + 4] = 2;
            file[512 + 8..][..4].fill(0xff);
            for (at, text) in [(1024, "Root Entry"), (1536 + 128, last)] {
                let text: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                file[at..][..text.len()].copy_from_slice(&text);
            }
            file
        };
        let protected = Some("Password-protected Office document".to_owned());
        assert_eq!(name(&office("EncryptedPackage"))?, protected);
        assert_eq!(name(&office("WordDocument"))?, None);
        assert_eq!(name(&office("EncryptedPackage")[..1024])?, None);
        assert_eq!(name(b"7z\xbc\xaf\x27\x1c\0\x04")?.unwrap(), "7z archive");
        assert_eq!(name(b"7z is a program")?, None);
        Ok(())
    }
}
