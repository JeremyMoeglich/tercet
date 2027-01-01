//! What is encrypted, and the passwords that the reader has entered for it.
//! Neither a password nor what it opens ever reaches the disk. An error names
//! the encryption and never the password.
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
}
