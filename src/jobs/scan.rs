use super::*;
use crate::{host, ssh};
use crate::{location::Location, pair, process, remote};
use std::{sync::Mutex, time::SystemTime};

struct Scan {
    id: Ticket,
    location: Location,
    previous: Option<Arc<Snapshot>>,
    preview: Preview,
}

/// What this window already knows about a hosted review or branch.
#[derive(Default)]
pub struct Preview {
    /// Only finish the analysis of these commits.
    pub resume: Option<Arc<Snapshot>>,
    pub review: Option<remote::PullRequest>,
    /// Recent worktrees, one of which may belong to the same project.
    pub worktrees: Vec<PathBuf>,
}

pub struct Scanner {
    pub generation: Generation,
    queue: Sender<(Scan, Receiver<()>)>,
    cancel: Option<Sender<()>>,
    session: Arc<remote::Session>,
}

// Comparing the files takes about as long as listing them. The first list
// waits a moment for it, since files that move while you read are worse.
const PATIENCE: Duration = Duration::from_millis(400);

// A worktree that is created again starts out without files. Give Git this
// long to add them, and to finish if it can't be read yet.
const RETRY: Duration = Duration::from_secs(1);

struct Analysis {
    snapshot: Arc<Snapshot>,
    // The scan it belongs to, and its place among the analyses of that scan.
    tickets: [Ticket; 2],
    found: Sender<anyhow::Result<Findings>>,
}

#[derive(Clone)]
struct Worker {
    emit: Emit,
    analyze: Sender<Analysis>,
    session: Arc<remote::Session>,
}

impl Scanner {
    pub fn new(emit: Emit) -> Self {
        let (queue, rx) = mpsc::channel::<(Scan, Receiver<()>)>();
        let rx = Arc::new(Mutex::new(rx));
        let (analyze, work) = mpsc::channel::<Analysis>();
        thread::spawn(move || {
            for Analysis {
                snapshot,
                tickets,
                found,
            } in work
            {
                let stale = || tickets.iter().any(Ticket::stale);
                if stale() {
                    continue;
                }
                let findings = caught(|| crate::overlap::find(&snapshot, stale)).flatten();
                if !stale() {
                    let _ = found.send(findings);
                }
            }
        });

        let worker = Worker {
            emit,
            analyze,
            session: Default::default(),
        };
        // One worker can take the new selection while Git finishes a slow
        // command for the previous one. Only the latest request stays live.
        for _ in 0..2 {
            let rx = rx.clone();
            let worker = worker.clone();
            thread::spawn(move || {
                loop {
                    let (scan, cancel) = {
                        let rx = rx.lock().unwrap();
                        let Ok(job) = rx.recv() else { break };
                        rx.try_iter().last().unwrap_or(job)
                    };
                    let id = scan.id.clone();
                    if let Err(e) = caught(|| worker.run(scan, cancel)) {
                        let issue = (Issue::Scan, e.to_string());
                        (worker.emit)(Some(&id), Event::Done(Some(issue)));
                    }
                }
            });
        }
        Self {
            generation: Generation::default(),
            queue,
            cancel: None,
            session: worker.session,
        }
    }

    pub fn shutdown(&mut self) {
        self.stop();
        self.session.clear();
    }

    pub fn stop(&mut self) {
        self.generation.cancel();
        self.cancel = None;
    }

    pub fn submit(
        &mut self,
        location: Location,
        previous: Option<Arc<Snapshot>>,
        preview: Preview,
    ) {
        // Parallel Git readers share the same generation as the UI. Closing
        // the channel also wakes a sleeping watcher immediately.
        let id = self.generation.start();
        let scan = Scan {
            id,
            location,
            previous,
            preview,
        };
        let (tx, rx) = mpsc::channel();
        self.cancel = Some(tx);
        let _ = self.queue.send((scan, rx));
    }
}

// Whether the folders this compares or was opened from are no longer there.
fn gone(location: &Location) -> bool {
    match location.pair() {
        Some(pair) => pair.missing().is_some(),
        None => location.comparison().is_some() && location.root().is_some_and(git::gone),
    }
}

impl Worker {
    fn preview(
        &self,
        remote: &remote::Remote,
        previous: Option<&Snapshot>,
        preview: &mut Preview,
        id: &Ticket,
    ) -> anyhow::Result<Option<Arc<Snapshot>>> {
        if let Some(s) = preview.resume.take() {
            return Ok(Some(s));
        }
        let stale = || id.stale();
        let tip = remote.resolve(preview.review.as_ref(), stale)?;
        (self.emit)(Some(id), Event::ServerTip(Ok(tip.clone())));
        let clone = preview.worktrees.iter().find(|root| {
            !stale() && checkout::matches_project(root, remote).is_ok_and(|found| found)
        });
        (self.emit)(Some(id), Event::Clone(clone.cloned()));
        let source = clone.map(PathBuf::as_path);
        self.session.load(remote, previous, &tip, source, stale)
    }

    // The other computer scans and watches. A connection that is lost is made
    // again, less often the longer that doesn't work.
    fn follow(&self, scan: Scan, cancel: Receiver<()>) {
        let id = scan.id;
        let mut known = scan.previous;
        let stale = || id.stale();
        let name = host::name(scan.location.host().unwrap_or_default()).to_owned();
        let mut pause = Duration::from_secs(1);
        while !stale() {
            let connecting = scan
                .location
                .host()
                .is_none_or(|host| ssh::ready(host).is_none());
            if connecting {
                (self.emit)(
                    Some(&id),
                    Event::Progress(name.clone(), Some("Connecting".into())),
                );
            }
            let last = known.clone();
            let mut hear = |event| {
                if let Event::Snapshot { snapshot, .. } = &event {
                    known = Some(snapshot.clone());
                    pause = Duration::from_secs(1);
                }
                (self.emit)(None, Event::Progress(name.clone(), None));
                (self.emit)(Some(&id), event);
            };
            let result = caught(|| ssh::follow(&scan.location, last, &mut hear, &stale)).flatten();
            (self.emit)(None, Event::Progress(name.clone(), None));
            if stale() {
                return;
            }
            let reason = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
            (self.emit)(Some(&id), Event::Done(Some((Issue::Connection, reason))));
            if !matches!(
                cancel.recv_timeout(pause),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                return;
            }
            pause = (2 * pause).min(Duration::from_secs(60));
        }
    }

    fn run(&self, scan: Scan, cancel: Receiver<()>) {
        if scan.location.host().is_some() {
            return self.follow(scan, cancel);
        }
        let Scan {
            id,
            location,
            mut previous,
            mut preview,
        } = scan;
        let stale = || id.stale();
        if stale() {
            return;
        }
        let emit = |event| (self.emit)(Some(&id), event);
        let mut watch: Option<Watch> = None;
        let mut pair = location.pair().map(|pair| pair::Scanner::new(pair.clone()));
        let analyses = Generation::default();
        let mut kept = git::Kept::default();
        let mut missed_edits = false;
        let mut lost = false;
        let mut changes = Changes::All;
        while !stale() {
            let start = Instant::now();
            let started = SystemTime::now();
            lost |= gone(&location);
            if lost {
                // A new folder at the same path needs new watches.
                watch = None;
            }
            // A panic costs this scan, and the next change starts another.
            let result = caught(|| match &location {
                Location::Checkout {
                    root,
                    remote,
                    comparison,
                } => remote.index(root, comparison, &stale).map(Some),
                Location::Remote { remote } => {
                    self.preview(remote, previous.as_deref(), &mut preview, &id)
                }
                Location::Local {
                    root,
                    comparison: Some(cmp),
                } => git::scan(root, cmp, &mut kept, &stale).map(Some),
                Location::Pair(_) if let Some(pair) = &mut pair => pair.scan(&mut changes, &stale),
                _ => unreachable!("nothing to compare"),
            })
            .flatten();
            if stale() {
                return;
            }
            let refresh_refs = watch.as_ref().is_none_or(Watch::needs_update);
            let structural = changes.structural();
            let mut issue = None;
            let failed = result.is_err();
            match result {
                Ok(None) if pair.is_some() => {}
                Ok(None) => emit(Event::Current),
                Ok(Some(s)) => {
                    let tree_changed = previous
                        .as_ref()
                        .is_none_or(|old| old.files != s.files || old.changes != s.changes);
                    eprintln!(
                        "{} changes · {} files · Scan in {:.2?}",
                        s.changes.len(),
                        s.files.len(),
                        start.elapsed()
                    );
                    let (send, found) = mpsc::channel();
                    let _ = self.analyze.send(Analysis {
                        snapshot: s.clone(),
                        tickets: [id.clone(), analyses.start()],
                        found: send,
                    });
                    let findings = previous
                        .is_none()
                        .then(|| found.recv_timeout(PATIENCE).ok())
                        .flatten();
                    let waiting = findings.is_none();
                    // Without it, only the way to a commit is missing.
                    let since = previous
                        .as_ref()
                        .and_then(|old| history::Since::read(old, &s, stale).ok());
                    emit(Event::Snapshot {
                        snapshot: s.clone(),
                        changes: if missed_edits { Changes::All } else { changes },
                        tree_changed,
                        findings,
                        since: since.unwrap_or_default(),
                    });
                    missed_edits = false;
                    let head = Compare::snapshot("HEAD".into());
                    let watched = if let Location::Checkout { comparison, .. } = &location {
                        emit(Event::CheckoutMatches(
                            git::detached_head(&s.root).as_ref() == Some(&comparison.target),
                        ));
                        Some(&head)
                    } else {
                        location.comparison()
                    };
                    // Slow ignore rules must not stall the findings. The next
                    // scan waits for both, however often the files change.
                    thread::scope(|scope| {
                        scope.spawn(move || {
                            if waiting && let Ok(findings) = found.recv() {
                                emit(Event::Compared(findings));
                            }
                        });
                        if let Some(cmp) = watched
                            && let Err(e) = Watch::sync(&mut watch, &s, cmp, started, &stale)
                        {
                            issue = Some((Issue::Watch, format!("{e:#}")));
                        }
                    });
                    previous = Some(s);
                }
                Err(e) => {
                    // Include edits from the failed batch on the next successful scan.
                    missed_edits = true;
                    let cause = if e.is::<process::NotStarted>() {
                        Issue::Program
                    } else if location.remote().is_none()
                        && let Some(rev) = e.downcast_ref::<git::Unresolved>()
                    {
                        Issue::Revision(git::ref_label(&rev.0).into())
                    } else {
                        Issue::Scan
                    };
                    issue = Some((cause, format!("{e:#}")));
                }
            }
            let away = gone(&location);
            lost = away || lost && failed;
            if away {
                let main = location
                    .comparison()
                    .and_then(|_| git::worktrees(location.root()?, &stale).ok())
                    .and_then(|trees| Some(trees.into_iter().next()?.root));
                issue = Some((Issue::Removed(main), location.address().into()));
            }
            if let Some(pair) = &mut pair {
                let watching = pair.watch(structural, &stale);
                let unlisted = pair.unlisted.clone();
                issue = issue
                    .or(unlisted.map(|e| (Issue::Folder, e)))
                    .or(watching.err().map(|e| (Issue::Watch, format!("{e:#}"))));
            }
            emit(Event::Done(issue));
            // Other comparisons use the default branch only as a menu
            // shortcut. Refresh it after the diff, on Git metadata updates.
            if refresh_refs
                && let Location::Local {
                    root,
                    comparison: Some(cmp),
                } = &location
                && !cmp.auto_worktree()
                && !stale()
            {
                emit(Event::DefaultBranch(git::working_base(root, &stale)));
            }
            let mut due = || match (&mut pair, &mut watch, &previous) {
                (Some(pair), ..) => Some(pair.due()),
                (_, Some(watch), Some(s)) => Some(watch.due(s)),
                _ => None,
            };
            let mut back = Instant::now();
            changes = loop {
                match cancel.recv_timeout(Duration::from_millis(120)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if gone(&location) {
                            if !lost {
                                break Changes::All;
                            }
                            back = Instant::now();
                        } else if lost && back.elapsed() > RETRY {
                            break Changes::All;
                        }
                        match due() {
                            Some(Some(changes)) => break changes,
                            // Fixed commits only lose their worktree.
                            None if location.preview() => return,
                            _ => {}
                        }
                    }
                    _ => return,
                }
            };
        }
    }
}

#[test]
fn returning_does_not_wait_for_previous_work_or_skip_anything() {
    let dir = tercet_repo::fixtures::init();
    let root = dir.path();
    let cmp = Compare {
        base: "HEAD".into(),
        target: String::new(),
    };
    std::fs::write(root.join("file"), "first").unwrap();
    let previous = git::index(root, &cmp).unwrap();
    let (events, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (compared, analyzed) = mpsc::channel();
    let mut scanner = Scanner::new(Arc::new(move |ticket, event| {
        if let Event::Compared(_) = &event {
            let _ = compared.send(ticket.unwrap().id);
        }
        if let Event::Snapshot {
            snapshot,
            changes,
            tree_changed,
            ..
        } = event
        {
            let id = ticket.unwrap().id;
            let _ = events.send((id, snapshot, changes, tree_changed));
            if id == 1 {
                // Hold the first worker until the second returns a usable snapshot.
                let _ = gate.lock().unwrap().recv();
            }
        }
    }));
    let location = Location::local(root.into(), Some(cmp));
    let timeout = Duration::from_secs(10);
    scanner.submit(location.clone(), Some(previous.clone()), Preview::default());
    assert_eq!(rx.recv_timeout(timeout).unwrap().0, 1);
    std::fs::write(root.join("file"), "other").unwrap();
    scanner.submit(location.clone(), Some(previous.clone()), Preview::default());
    let (id, fresh, changes, tree_changed) = rx.recv_timeout(timeout).unwrap();
    release.send(()).unwrap();
    assert_eq!(id, 2);
    assert!(!tree_changed);
    assert!(changes.affects(&previous, &fresh, "file"));
    std::fs::write(root.join("new"), "new").unwrap();
    scanner.submit(location.clone(), Some(previous.clone()), Preview::default());
    let (id, _, _, tree_changed) = rx.recv_timeout(timeout).unwrap();
    assert_eq!(id, 3);
    assert!(tree_changed);
    // However many scans were replaced, the last one is analyzed.
    while analyzed.recv_timeout(timeout).unwrap() != 3 {}
}

#[test]
fn a_worktree_can_be_deleted_and_created_again() {
    let dir = tercet_repo::fixtures::init();
    let main = dir.path();
    std::fs::write(main.join("file"), "first").unwrap();
    tercet_repo::fixtures::commit(main);
    let other = tempfile::tempdir().unwrap();
    let root = other.path().join("agent");
    let path = root.to_str().unwrap();
    let git = |args: &[&str]| tercet_repo::fixtures::run(main, args);
    git(&["worktree", "add", "-q", path]);
    let (events, rx) = mpsc::channel();
    let mut scanner = Scanner::new(Arc::new(move |_, event| {
        let _ = events.send(event);
    }));
    let timeout = Duration::from_secs(10);
    let next = || loop {
        if let Event::Done(issue) = rx.recv_timeout(timeout).unwrap() {
            break issue;
        }
    };
    // Fixed commits need no watch and are read without the worktree.
    let fixed = git::resolve(main, "HEAD").unwrap();
    for cmp in [Compare::branch(), Compare::commit(fixed)] {
        let live = cmp.live();
        let location = Location::local(root.clone(), Some(cmp));
        scanner.submit(location, None, Preview::default());
        assert!(next().is_none());
        git(&["worktree", "remove", "--force", path]);
        loop {
            // Git deletes the files one at a time.
            if let Some((Issue::Removed(tree), _)) = next() {
                assert_eq!(tree.unwrap().file_name(), main.file_name());
                break;
            }
        }
        git(&["worktree", "add", "-q", path]);
        while next().is_some() {}
        std::fs::write(root.join("file"), "second").unwrap();
        while live
            && !matches!(rx.recv_timeout(timeout).unwrap(),
                Event::Snapshot { snapshot, .. } if snapshot.changes.contains_key("file"))
        {}
        std::fs::write(root.join("file"), "first").unwrap();
    }
}

#[test]
fn findings_follow_the_snapshot_they_belong_to() {
    let dir = tercet_repo::fixtures::init();
    let root = dir.path();
    let body = "fn total(prices: &[f64]) {\n    prices.iter().sum::<f64>()\n    * discount_of_today()\n}\n";
    std::fs::write(root.join("a.rs"), format!("mod kept;\n{body}")).unwrap();
    std::fs::write(root.join("b.rs"), "mod other;\n").unwrap();
    tercet_repo::fixtures::commit(root);
    std::fs::write(root.join("a.rs"), "mod kept;\n").unwrap();
    std::fs::write(root.join("b.rs"), format!("mod other;\n{body}")).unwrap();
    let (events, rx) = mpsc::channel();
    let (done, watching) = mpsc::channel();
    let mut scanner = Scanner::new(Arc::new(move |_, event| match event {
        Event::Snapshot { findings, .. } => {
            // A busy machine can hold up this thread, but not the order.
            thread::sleep(Duration::from_millis(100));
            let _ = events.send(if findings.is_some() {
                "both"
            } else {
                "snapshot"
            });
        }
        Event::Compared(findings) => {
            assert_eq!(findings.unwrap().overlaps.len(), 2);
            let _ = events.send("findings");
        }
        Event::Done(_) => {
            let _ = done.send(());
        }
        _ => {}
    }));
    let cmp = Compare::branch();
    scanner.submit(
        Location::local(root.into(), Some(cmp)),
        None,
        Preview::default(),
    );
    let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(next(), "both");
    watching.recv_timeout(Duration::from_secs(10)).unwrap();
    std::fs::write(root.join("b.rs"), format!("mod others;\n{body}")).unwrap();
    assert_eq!([next(), next()], ["snapshot", "findings"]);
}
