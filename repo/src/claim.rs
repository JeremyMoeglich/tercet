//! One window shows a place at a time. The lock on its file belongs to the
//! process, so a crash releases the place. A second window leaves a request
//! beside the lock. The owner removes the file once it has read it, unless
//! the request comes from another display. Nobody there would see this window,
//! so the owner gives up the place and leaves the sender to claim it.
use crate::{
    location::{Location, Place},
    remote::Source,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant, SystemTime},
};

// The owner reads requests off its drawing thread. It needs longer only
// while it is still starting.
pub const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub path: String,
    pub line: Option<usize>,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub place: Place,
    // Without a view, keep whatever the owner is showing.
    pub view: Option<Location>,
    pub file: Option<Position>,
    // Lines or a folder named by a hosted link.
    pub source: Option<Source>,
    // Permission from the desktop to take focus.
    pub token: Option<String>,
    // Filled in by the registry.
    #[serde(default)]
    pub displays: Vec<String>,
}

#[derive(Clone)]
pub struct Registry {
    dir: PathBuf,
    // Every name of the display this window is on.
    displays: Vec<String>,
}

pub struct Claim {
    key: String,
    lock: fs::File,
}

// A process being started briefly holds a copy of the file, so closing ours
// may not release the place yet.
impl Drop for Claim {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl Claim {
    pub fn is(&self, place: &Place) -> bool {
        self.key == place.key()
    }
}

pub type Watcher = notify::RecommendedWatcher;

pub struct Handoff {
    path: PathBuf,
    since: Instant,
}

impl Registry {
    pub fn open(dir: PathBuf, displays: Vec<String>) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { dir, displays })
    }

    // The lock file stays. Removing it could leave two windows holding
    // locks on different files of the same name.
    pub fn claim(&self, place: &Place) -> Result<Option<Claim>> {
        let key = place.key();
        let lock = fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(format!("{key}.lock")))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Claim { key, lock })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    // One name in common is enough. A program on a Wayland desktop may know
    // only its X11 name.
    pub fn elsewhere(&self, request: &Request) -> bool {
        let shared = |name| self.displays.contains(name);
        !self.displays.is_empty()
            && !request.displays.is_empty()
            && !request.displays.iter().any(shared)
    }

    pub fn ask(&self, request: &mut Request) -> Result<Handoff> {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        request.displays = self.displays.clone();
        let path = self.dir.join(format!(
            "{}.{}-{}.request",
            request.place.key(),
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(file.as_file(), request)?;
        file.persist(&path)?;
        Ok(Handoff {
            path,
            since: Instant::now(),
        })
    }

    /// Asks whoever has the place. None if they come forward with it instead of
    /// giving it up.
    pub fn take(&self, request: &mut Request, name: &str) -> Result<Option<Claim>> {
        let sent = self.ask(request)?;
        while !sent.accepted() {
            ensure!(
                !sent.expired(),
                "{name} is open in another window that isn’t responding."
            );
            std::thread::sleep(Duration::from_millis(8));
            if let Some(claim) = self.claim(&request.place)? {
                return Ok(Some(claim));
            }
        }
        Ok(None)
    }

    // Reading a request accepts it. One left behind by a window that gave
    // up must not reopen something much later.
    pub fn requests(&self, claim: &Claim) -> Vec<Request> {
        let mut found = vec![];
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.ends_with(".request") || name.split('.').next() != Some(&claim.key) {
                continue;
            }
            let written = entry.metadata().and_then(|m| m.modified());
            let request = fs::read(entry.path())
                .ok()
                .and_then(|data| serde_json::from_slice(&data).ok());
            let recent = written.as_ref().is_ok_and(|written| {
                SystemTime::now()
                    .duration_since(*written)
                    .is_ok_and(|age| age < 2 * PATIENCE)
            });
            let waiting = recent && request.as_ref().is_some_and(|r| self.elsewhere(r));
            // Another reader or the sender may have removed it first.
            if !waiting && fs::remove_file(entry.path()).is_err() {
                continue;
            }
            if let (true, Ok(written), Some(request)) = (recent, written, request) {
                found.push((written, request));
            }
        }
        found.sort_by_key(|(written, _)| *written);
        found.into_iter().map(|(_, request)| request).collect()
    }

    pub fn watch(&self, changed: impl Fn() + Send + 'static) -> Result<Watcher> {
        use notify::Watcher as _;
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if event.is_ok_and(|e| !e.kind.is_access() && !e.kind.is_remove()) {
                    changed()
                }
            })?;
        watcher
            .watch(&self.dir, notify::RecursiveMode::NonRecursive)
            .context("Could not watch for other windows")?;
        Ok(watcher)
    }
}

impl Handoff {
    pub fn accepted(&self) -> bool {
        !self.path.exists()
    }
    pub fn expired(&self) -> bool {
        self.since.elapsed() > PATIENCE
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn a_place_has_one_owner_and_passes_requests_to_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let registry = Registry::open(
        dir.path().join("windows"),
        vec!["wayland-0".into(), ":0".into()],
    )?;
    let place = Location::local("/work/shop".into(), None).place();
    let other = Location::file("/work/shop/prices.csv".into()).place();
    let owner = registry.claim(&place)?.unwrap();
    assert!(registry.claim(&place)?.is_none());
    // A file and the folder around it are different places.
    let file = registry.claim(&other)?.unwrap();

    let mut request = Request {
        place: place.clone(),
        view: None,
        file: Some(Position {
            path: "src/cart.rs".into(),
            line: Some(3),
            column: 0,
        }),
        source: None,
        token: Some("permission".into()),
        displays: vec![],
    };
    let handoff = registry.ask(&mut request)?;
    assert!(!handoff.accepted());
    assert!(registry.requests(&file).is_empty());
    assert_eq!(registry.requests(&owner), std::slice::from_ref(&request));
    assert!(handoff.accepted());
    assert!(registry.requests(&owner).is_empty());

    // Giving up withdraws the request.
    drop(registry.ask(&mut request)?);
    assert!(registry.requests(&owner).is_empty());

    // A program that knows only the X11 name is on the same desktop.
    let old = Registry::open(dir.path().join("windows"), vec![":0".into()])?;
    let handoff = old.ask(&mut request)?;
    assert!(!registry.elsewhere(&registry.requests(&owner)[0]));
    assert!(handoff.accepted());

    // Another display waits for the place instead of an answer.
    let away = Registry::open(dir.path().join("windows"), vec!["localhost:10.0".into()])?;
    let handoff = away.ask(&mut request)?;
    assert!(registry.elsewhere(&registry.requests(&owner)[0]));
    assert!(!handoff.accepted());
    drop(owner);
    assert!(away.claim(&place)?.is_some());
    Ok(())
}
