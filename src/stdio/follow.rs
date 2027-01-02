//! Keeps the other end up to date with a place. Each scan says only what is
//! different from the one before.
use super::{
    Answer, Caller, Open,
    messages::{Compared, LISTED, Listed, Marked, NAMED, Names, ROWS, Say, Scan, parts},
};
use crate::{
    app::Places,
    claim::{Claim, Registry, Request, Watcher},
    files::Files,
    git::{Change, Snapshot},
    history::Since,
    jobs::{Event, Preview, Scanner},
    location::Location,
    marks::Marks,
    overlap::Findings,
    repeats::Repeats,
    tree::{Expansion, Filter, Found, Item, Pace},
    watch::{Changes, MAX_DIRS, Observer},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    iter,
    mem::take,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, SystemTime},
};

// A request can still be about the scan before the one that just arrived.
const KEPT: usize = 3;
// Reading a file again costs little if it is the same. Naming each of a
// thousand doesn't.
const TOUCHED: usize = 256;
// How many moved lines are worth sending where they come from.
const MOVED: usize = 10_000;

pub struct Follow {
    location: Location,
    call: Caller,
    scanner: Mutex<Option<Scanner>>,
    state: Mutex<State>,
    // Marks are told as what is different from the last time, so in order.
    telling: Mutex<()>,
}

#[derive(Default)]
struct State {
    scans: VecDeque<Scanned>,
    // Until another window takes the place.
    marks: Option<Kept>,
}

#[derive(Clone)]
pub struct Scanned {
    number: u64,
    pub snapshot: Arc<Snapshot>,
    // Since the one before.
    changes: Changes,
    findings: Option<Arc<Findings>>,
}

/// The review marks, which only the owner of a place writes.
struct Kept {
    marks: Marks,
    windows: Registry,
    claim: Claim,
    _watcher: Option<Watcher>,
    said: Option<[BTreeSet<String>; 2]>,
}

impl Kept {
    /// What to say about them, if that is news.
    fn news(&mut self, s: &Snapshot) -> Vec<Say> {
        if let Err(e) = self.marks.save() {
            let e = format!("Could not save review marks · {e:#}");
            return vec![Say::Failed(e)];
        }
        // They would be gone for a moment.
        if self.marks.checking() {
            return vec![];
        }
        let revised = s.changes.keys().filter(|p| self.marks.changed(p));
        let revised: BTreeSet<_> = revised.cloned().collect();
        let active: BTreeSet<_> = self.marks.active.iter().cloned().collect();
        let now = [active, revised];
        if self.said.as_ref() == Some(&now) {
            return vec![];
        }
        let before = self.said.take().unwrap_or_default();
        let [active, revised] = [0, 1].map(|i| {
            let new = now[i].difference(&before[i]).map(|p| (p.clone(), true));
            let gone = before[i].difference(&now[i]).map(|p| (p.clone(), false));
            new.chain(gone).collect::<BTreeMap<_, _>>()
        });
        self.said = Some(now);
        let marks = beside(active, revised);
        let marks = marks.map(|(active, revised, more)| Marked {
            active,
            revised,
            more,
        });
        marks.map(Say::Marks).collect()
    }
}

/// Parts of two lists that belong together, with whether more follow.
fn beside<A, B>(
    a: BTreeMap<String, A>,
    b: BTreeMap<String, B>,
) -> impl Iterator<Item = (BTreeMap<String, A>, BTreeMap<String, B>, bool)> {
    let count = a.len().max(b.len()).div_ceil(ROWS).max(1);
    let (mut a, mut b) = (parts(a), parts(b));
    (1..=count).map(move |n| {
        let (a, b) = (a.next(), b.next());
        (a.unwrap_or_default(), b.unwrap_or_default(), n < count)
    })
}

pub fn start(call: &Caller, location: Location, marks: bool) -> Result<Answer> {
    ensure!(location.scanned(), "There is nothing to compare here");
    let follow = Arc::new(Follow {
        location: location.clone(),
        call: call.clone(),
        scanner: Default::default(),
        state: Default::default(),
        telling: Default::default(),
    });
    call.keep(Open::Follow(follow.clone()));
    if marks && let Err(e) = follow.own() {
        call.say(Say::Failed(format!("Review marks won’t be saved · {e:#}")));
    }
    let preview = Preview {
        worktrees: Places::load().worktrees(),
        ..Default::default()
    };
    let hearer = Arc::downgrade(&follow);
    let mut scanner = Scanner::new(Arc::new(move |_, event| {
        if let Some(follow) = hearer.upgrade() {
            follow.hear(event);
        }
    }));
    scanner.submit(location, None, preview);
    *follow.scanner.lock().unwrap() = Some(scanner);
    Ok(Answer::Open)
}

impl Drop for Follow {
    fn drop(&mut self) {
        if let Some(scanner) = self.scanner.get_mut().unwrap() {
            scanner.shutdown();
        }
    }
}

impl Follow {
    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn scan(&self, number: u64) -> Result<Scanned> {
        self.state().scan(number).cloned()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    // The place moves here, as it does to a window on another display.
    fn own(self: &Arc<Self>) -> Result<()> {
        let windows = &self.call.server.here.windows;
        let windows = windows.clone().context("Could not look for windows")?;
        let place = self.location.place();
        let mut request = Request {
            place: place.clone(),
            view: None,
            file: None,
            source: None,
            token: None,
            displays: vec![],
        };
        let claim = match windows.claim(&place)? {
            None => windows.take(&mut request, &self.location.name())?,
            claim => claim,
        };
        let Some(claim) = claim else {
            self.call.say(Say::Moved);
            return Ok(());
        };
        let hearer = Arc::downgrade(self);
        let watcher = windows.watch(move || {
            if let Some(follow) = hearer.upgrade() {
                follow.give_up();
            }
        });
        self.state().marks = Some(Kept {
            marks: Marks::default(),
            windows,
            claim,
            _watcher: watcher.inspect_err(|e| eprintln!("{e:#}")).ok(),
            said: None,
        });
        // Someone may have asked before this was watching.
        self.give_up();
        Ok(())
    }

    // To a window whose reader is back at that computer, for example.
    fn give_up(&self) {
        let mut state = self.state();
        let asked = |kept: &mut Kept| !kept.windows.requests(&kept.claim).is_empty();
        let Some(kept) = state.marks.take_if(asked) else {
            return;
        };
        drop(state);
        // This may be the watcher's own thread, which can't wait for its end.
        thread::spawn(move || drop(kept));
        self.call.say(Say::Moved);
    }

    fn hear(self: &Arc<Self>, event: Event) {
        self.call.say(match event {
            Event::Snapshot {
                snapshot,
                changes,
                findings,
                since,
                ..
            } => {
                self.scanned(snapshot, changes, since);
                if let Some(found) = findings {
                    self.compared(found);
                }
                return;
            }
            Event::Compared(found) => return self.compared(found),
            Event::Done(issue) => Say::Settled(issue),
            Event::Current => Say::Current,
            Event::ServerTip(tip) => Say::Tip(tip),
            Event::Clone(root) => Say::Clone(root),
            Event::CheckoutMatches(matches) => Say::Matches(matches),
            Event::DefaultBranch(fork) => Say::Fork(fork),
            _ => return,
        });
    }

    fn scanned(self: &Arc<Self>, s: Arc<Snapshot>, changes: Changes, since: Since) {
        let mut state = self.state();
        let last = state.scans.back().cloned();
        let number = last.as_ref().map_or(1, |last| last.number + 1);
        state.scans.push_back(Scanned {
            number,
            snapshot: s.clone(),
            changes: changes.clone(),
            findings: None,
        });
        if state.scans.len() > KEPT {
            state.scans.pop_front();
        }
        drop(state);

        let old = last.map(|last| last.snapshot);
        // The disk behind a fixed version isn't watched. Another version is
        // the time to make up for that.
        let same = old.as_ref().is_some_and(|old| old.right == s.right);
        let written = if same { changes.clone() } else { Changes::All };
        self.call.server.language.changed(s.root.clone(), written);
        let mut scan = describe(number, old.as_deref(), &s, &changes, since);
        let arrived = scan.since.arrived.clone();
        let mut changed = parts(take(&mut scan.changes));
        scan.changes = changed.next().unwrap_or_default();
        scan.coming -= scan.changes.len();
        let first = iter::once(Say::Scan(Box::new(scan)));
        self.call.stream(first.chain(changed.map(Say::Changes)));

        let told = self.telling.lock().unwrap();
        let mut state = self.state();
        let Some(kept) = &mut state.marks else { return };
        if let Err(e) = kept
            .marks
            .read(&self.call.server.here.marks, &self.location)
        {
            let e = format!("Review marks won’t be saved · {e:#}");
            self.call.say(Say::Failed(e));
        }
        if !arrived.is_empty() {
            // A commit of what was reviewed is reviewed as well.
            let (marks, follow, root) = (kept.marks.clone(), self.clone(), s.root.clone());
            thread::spawn(move || {
                let dir = &follow.call.server.here.marks;
                if let Err(e) = marks.follow_all(dir, &follow.location, &root, &arrived) {
                    follow.call.say(Say::Failed(format!("{e:#}")));
                }
            });
        }
        let check = kept.marks.refresh(&s, &changes);
        let news = kept.news(&s);
        drop(state);
        self.call.stream(news);
        drop(told);
        if let Some(check) = check {
            let follow = self.clone();
            thread::spawn(move || {
                let check = check.run(&s, &|| follow.call.stopped());
                follow.checked(&s, check);
            });
        }
    }

    fn checked(&self, s: &Snapshot, check: crate::marks::Check) {
        let _told = self.telling.lock().unwrap();
        let mut state = self.state();
        let Some(kept) = &mut state.marks else { return };
        kept.marks.checked(check);
        let news = kept.news(s);
        drop(state);
        self.call.stream(news);
    }

    fn compared(&self, found: Result<Findings>) {
        let mut state = self.state();
        let Some(last) = state.scans.back_mut() else {
            return;
        };
        let scan = last.number;
        let found = found.map(|found| {
            let mut left = MOVED;
            let overlaps = found.overlaps.iter().filter_map(|(path, overlap)| {
                left = left.checked_sub(overlap.lines())?;
                Some((path.clone(), overlap.as_ref().clone()))
            });
            let stats = found.stats.iter().map(|(p, c)| (p.clone(), *c));
            let remaining = found.remaining.iter().map(|(p, n)| (p.clone(), *n));
            let counts = beside(stats.collect(), remaining.collect());
            let mut compared: Vec<_> = counts
                .map(|(stats, remaining, more)| Compared {
                    stats,
                    remaining,
                    more,
                    ..Default::default()
                })
                .collect();
            let end = compared.last_mut().expect("always one part");
            end.overlaps = overlaps.collect();
            end.partial = found.partial || end.overlaps.len() < found.overlaps.len();
            end.repeats = found.repeats.clone();
            last.findings = Some(Arc::new(found));
            compared
        });
        drop(state);
        let parts = match found {
            Ok(compared) => compared.into_iter().map(Ok).collect(),
            Err(e) => vec![Err(format!("{e:#}"))],
        };
        let parts = parts.into_iter();
        self.call
            .stream(parts.map(|found| Say::Compared { scan, found }));
    }

    /// Mark files as reviewed. One that has changed since the scan that the
    /// reader saw is left out.
    pub fn mark(
        &self,
        scan: u64,
        mut paths: Vec<String>,
        on: bool,
        read: Option<(String, u64)>,
        stopped: &(impl Fn() -> bool + Sync),
    ) -> Result<()> {
        let asked = paths.clone();
        let told = self.telling.lock().unwrap();
        let mut state = self.state();
        let seen = state.scan(scan)?.clone();
        ensure!(seen.number == scan, "The files have changed since");
        let seen = seen.snapshot;
        let last = state.scans.back().context("Nothing to mark yet")?.clone();
        let s = last.snapshot;
        // An edit on disk makes no other change of it. After a Git command
        // anything may be different, which says nothing about this file.
        let written = |path: &str| {
            let path = s.root.join(crate::files::relative(path));
            let mut later = state.scans.iter().filter(|s| s.number > scan);
            later.any(|scan| {
                matches!(scan.changes, Changes::Paths(_)) && scan.changes.touches(&path)
            })
        };
        paths.retain(|p| seen.changes.get(p) == s.changes.get(p) && !written(p));
        let kept = state.marks.as_mut();
        let kept = kept.context("This place is open on another display")?;
        let paths: Vec<Arc<str>> = paths.into_iter().map(Into::into).collect();
        let read = read
            .as_ref()
            .map(|(path, version)| (path.as_str(), *version));
        let none = Repeats::default();
        let repeats = last.findings.as_ref().map_or(&none, |found| &found.repeats);
        let check = kept.marks.set(&s, &paths, on, read, repeats);
        if let Some(check) = check {
            // Whether they hold is known in a moment.
            drop(state);
            drop(told);
            self.checked(&s, check.run(&s, stopped));
        } else {
            let news = kept.news(&s);
            drop(state);
            self.call.stream(news);
            drop(told);
        }
        // Whoever asked shows it already, and hears nothing if all stays as it
        // was.
        let _told = self.telling.lock().unwrap();
        let state = self.state();
        let holds = |marks: &Marks| asked.iter().all(|p| marks.active.contains(p) == on);
        let wrong = (state.marks.as_ref()).is_some_and(|kept| !holds(&kept.marks));
        drop(state);
        if wrong {
            self.call.say(Say::Marks(Marked::default()));
        }
        Ok(())
    }
}

impl State {
    fn scan(&self, number: u64) -> Result<&Scanned> {
        // An older one is about to be replaced on screen. Whoever still reads it
        // gets the closest.
        let scan = self.scans.iter().find(|scan| scan.number >= number);
        scan.context("The files have changed since")
    }
}

/// A change without the IDs of its files. They hardly compress, and only the
/// commits of a repository are ever looked at elsewhere.
pub fn brief(change: &Change) -> Change {
    let blobs = if change.repository() {
        change.blobs.clone()
    } else {
        Default::default()
    };
    Change {
        kind: change.kind,
        old: change.old.clone(),
        blobs,
        ..*change
    }
}

fn describe(
    scan: u64,
    old: Option<&Snapshot>,
    s: &Snapshot,
    changes: &Changes,
    since: Since,
) -> Scan {
    let before = |path: &str| old.and_then(|old| old.changes.get(path));
    let now = s.changes.iter();
    let now = now.filter(|(path, change)| before(path) != Some(change));
    let now = now.map(|(path, change)| (path.clone(), Some(brief(change))));
    let gone = old.into_iter().flat_map(|old| old.changes.keys());
    let gone = gone.filter(|path| !s.changes.contains_key(*path));
    let different: BTreeMap<_, _> = now.chain(gone.map(|path| (path.clone(), None))).collect();
    Scan {
        scan,
        root: s.root.clone(),
        left: s.left.clone(),
        right: s.right.clone(),
        head: s.head.clone(),
        branch: s.branch.clone(),
        operation: s.operation.clone(),
        automatic: s.automatic.clone(),
        commit: s.commit.clone(),
        project: s.remote.as_ref().map(|remote| remote.project.clone()),
        partial: s.partial.clone(),
        files: s.files.len(),
        names: (s.files.len() <= NAMED && old.is_none_or(|old| old.files != s.files))
            .then(|| Names(s.files.clone())),
        coming: different.len(),
        changes: different,
        statuses: s.statuses.clone(),
        deferred: s.deferred,
        bulk: s.bulk,
        exact: s.exact,
        since,
        touched: touched(changes).map(|paths| paths.into_keys().collect()),
    }
}

// Git's own files say nothing that the scan doesn't.
fn touched(changes: &Changes) -> Option<BTreeMap<String, bool>> {
    let Changes::Paths(paths) = changes else {
        return None;
    };
    let git = |path: &Path| path.components().any(|part| part.as_os_str() == ".git");
    let paths = paths.iter().filter(|(path, _)| !git(path));
    let paths = paths.map(|(path, moved)| Some((crate::files::display(path)?.into(), *moved)));
    let paths: BTreeMap<_, _> = paths.collect::<Option<_>>()?;
    (paths.len() <= TOUCHED).then_some(paths)
}

pub fn observe(call: &Caller, root: PathBuf, folders: BTreeSet<String>) -> Result<Answer> {
    let start = SystemTime::now();
    let mut observer = Observer::new()?;
    let folders = folders.iter().take(MAX_DIRS);
    let folders = folders.map(|folder| root.join(crate::files::relative(folder)));
    observer.follow(folders.collect(), start)?;
    call.say(Say::Changed(Some(BTreeMap::new())));
    Ok(watch(call, &root, observer))
}

fn watch(call: &Caller, root: &Path, mut observer: Observer) -> Answer {
    while !call.stopped() {
        if let Some(changes) = observer.due() {
            let paths = touched(&changes);
            call.server.language.changed(root.to_owned(), changes);
            call.say(Say::Changed(paths));
        }
        thread::sleep(Duration::from_millis(120));
    }
    Say::Done.into()
}

fn listed(found: Found) -> impl Iterator<Item = Say> {
    let mut warning = found.warning;
    let mut items = parts(found.items).peekable();
    iter::from_fn(move || {
        let part = items.next()?;
        let more = items.peek().is_some();
        let warning = warning.take_if(|_| !more);
        Some(Say::Tree(list(&part, warning, more)))
    })
}

fn list(items: &[Item], warning: Option<String>, more: bool) -> Listed {
    let links = items.iter().enumerate();
    let links = links.filter_map(|(i, item)| Some((i, item.link.clone()?)));
    Listed {
        links: links.collect(),
        paths: (items.iter())
            .map(|item| item.path.clone() + if item.folder { "/" } else { "" })
            .collect(),
        warning,
        more,
    }
}

pub fn tree(call: &Caller, files: Files, query: String, folds: Expansion) -> Result<Answer> {
    let start = SystemTime::now();
    let stopped = || call.stopped();
    let mut folders = HashSet::new();
    let limit = if query.trim().is_empty() {
        LISTED
    } else {
        ROWS
    };
    let filter = Filter {
        query,
        ..Default::default()
    };
    let root = match files {
        Files::Folder(root) => root,
        Files::Comparison(s) => {
            call.stream(listed(filter.look(&s.files, &folds, limit)));
            return Ok(Say::Done.into());
        }
    };
    let mut visit = |folder: &Path| {
        if folders.len() < MAX_DIRS {
            folders.insert(folder.to_owned());
        }
    };
    let mut pace = Pace::new();
    let mut partly = |items: &[Item]| {
        pace.show(items.len(), |sent| {
            call.say(Say::Tree(list(&items[sent..], None, true)));
        });
    };
    let mut found = filter.read(&root, &folds, limit, stopped, &mut visit, &mut partly);
    let paths: Vec<_> = found.items.iter().map(|item| item.path.clone()).collect();
    found.items.drain(..pace.shown());
    call.stream(listed(found));
    // A repository inside this one has rules of its own. Those files are only
    // not set apart here.
    let names = paths.iter().map(|path| crate::files::relative(path));
    if let Ok(ignored) = crate::git::ignored(&root, names, stopped) {
        let known = |path: &String| {
            let path = crate::files::relative(path);
            ignored.contains(path.as_os_str().as_encoded_bytes())
        };
        let ignored: Vec<_> = paths.into_iter().filter(known).collect();
        let mut ignored = parts(ignored).peekable();
        call.stream(iter::from_fn(move || {
            let paths = ignored.next()?;
            let more = ignored.peek().is_some();
            Some(Say::Ignored { paths, more })
        }));
    }
    let mut observer = Observer::new()?;
    observer.follow(folders, start)?;
    Ok(watch(call, &root, observer))
}
