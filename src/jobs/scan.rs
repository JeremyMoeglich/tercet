use super::*;
use crate::{location::Location, pair, process, remote};
use std::sync::{Mutex, mpsc::SyncSender};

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

pub(super) struct Scanner {
    pub generation: Generation,
    queue: Sender<(Scan, Receiver<()>)>,
    cancel: Option<Sender<()>>,
    analysis: Arc<Mutex<Option<Sender<()>>>>,
    session: Arc<remote::Session>,
}

// Comparing the files and counting their lines takes about as long as listing
// them. The first list waits a moment for both, since files that move while
// you read are worse.
const PATIENCE: Duration = Duration::from_millis(400);

struct Analysis {
    snapshot: Arc<Snapshot>,
    cancel: Receiver<()>,
    // Nobody receives here once the snapshot is out.
    early: SyncSender<Repeats>,
}

#[derive(Clone)]
struct Worker {
    emit: Emit,
    analyze: Sender<Analysis>,
    analysis: Arc<Mutex<Option<Sender<()>>>>,
    session: Arc<remote::Session>,
}

impl Scanner {
    pub fn new(emit: Emit) -> Self {
        let (queue, rx) = mpsc::channel::<(Scan, Receiver<()>)>();
        let rx = Arc::new(Mutex::new(rx));
        let (analyze, work) = mpsc::channel::<Analysis>();
        let send = emit.clone();
        thread::spawn(move || {
            while let Ok(job) = work.recv() {
                let Analysis {
                    snapshot,
                    cancel,
                    early,
                } = work.try_iter().last().unwrap_or(job);
                let cancel = Mutex::new(cancel);
                let stale = || cancelled(&cancel.lock().unwrap());
                let id = Arc::downgrade(&snapshot);
                let links = crate::overlap::find(&snapshot, stale, |repeats| {
                    if let Err(mpsc::SendError(repeats)) = early.send(repeats) {
                        send(None, Event::Repeats(id.clone(), repeats));
                    }
                });
                if !stale() {
                    send(None, Event::Moves(id, links));
                }
            }
        });

        let worker = Worker {
            emit,
            analyze,
            analysis: Default::default(),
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
                    worker.run(scan, cancel);
                }
            });
        }
        Self {
            generation: Generation::default(),
            queue,
            cancel: None,
            analysis: worker.analysis,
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
        *self.analysis.lock().unwrap() = None;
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
        let mut analysis = self.analysis.lock().unwrap();
        self.cancel = Some(tx);
        *analysis = None;
        let _ = self.queue.send((scan, rx));
    }
}

fn cancelled(cancel: &Receiver<()>) -> bool {
    matches!(cancel.try_recv(), Err(mpsc::TryRecvError::Disconnected))
}

impl Worker {
    fn preview(
        &self,
        remote: &remote::Remote,
        previous: Option<&Snapshot>,
        preview: &mut Preview,
        id: &Ticket,
    ) -> anyhow::Result<Option<git::Index>> {
        if let Some(s) = preview.resume.take() {
            return Ok(Some(git::Index::committed(s)));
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

    fn run(&self, scan: Scan, cancel: Receiver<()>) {
        let Scan {
            id,
            mut location,
            mut previous,
            mut preview,
        } = scan;
        let stale = || id.stale();
        if stale() {
            return;
        }
        let emit = |event| (self.emit)(Some(&id), event);
        if previous.is_none() && matches!(location, Location::Local { .. }) {
            location.qualify();
            emit(Event::Qualified(location.clone()));
        }
        let mut watch: Option<Watch> = None;
        let mut pair = location.pair().map(|pair| pair::Scanner::new(pair.clone()));
        let mut missed_edits = false;
        let mut changes = Changes::All;
        while !stale() {
            let start = std::time::Instant::now();
            let result = match &location {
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
                } => git::scan(root, cmp, &stale).map(Some),
                Location::Pair(_) if let Some(pair) = &mut pair => {
                    let s = pair.scan(&mut changes, &stale);
                    s.map(|s| s.map(Into::into))
                }
                _ => return,
            };
            if stale() {
                return;
            }
            let refresh_refs = watch.as_ref().is_none_or(Watch::needs_update);
            let structural = changes.structural();
            let mut issue = None;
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
                    let early = {
                        let mut analysis = self.analysis.lock().unwrap();
                        if stale() {
                            return;
                        }
                        let (tx, cancel) = mpsc::channel();
                        *analysis = Some(tx);
                        // Without a buffer, a result is either received
                        // or left for the worker to deliver itself.
                        let (early, rx) = mpsc::sync_channel(0);
                        let _ = self.analyze.send(Analysis {
                            snapshot: s.snapshot.clone(),
                            cancel,
                            early,
                        });
                        rx
                    };
                    let mut count = || match &mut pair {
                        Some(pair) => Ok(pair.count(&s, crate::diff::counts, &stale)),
                        None => git::scan_stats(&s, &stale),
                    };
                    let head = Compare::snapshot("HEAD".into());
                    // Line counts and watcher setup are independent. In
                    // particular, slow ignore rules must not stall the diff.
                    thread::scope(|scope| {
                        let (done, counted) = mpsc::channel();
                        scope.spawn(move || {
                            emit(Event::Stats(count().map_err(|e| format!("{e:#}"))));
                            let _ = done.send(());
                        });
                        let mut repeats = None;
                        if previous.is_none() {
                            let until = Instant::now() + PATIENCE;
                            repeats = early.recv_timeout(PATIENCE).ok();
                            let left = until.saturating_duration_since(Instant::now());
                            let _ = counted.recv_timeout(left);
                        }
                        emit(Event::Snapshot {
                            snapshot: s.snapshot.clone(),
                            changes: if missed_edits { Changes::All } else { changes },
                            tree_changed,
                            repeats,
                        });
                        drop(early);
                        previous = Some(s.snapshot.clone());
                        missed_edits = false;
                        let watched = if let Location::Checkout { comparison, .. } = &location {
                            emit(Event::CheckoutMatches(
                                git::detached_head(&s.root).as_ref() == Some(&comparison.target),
                            ));
                            Some(&head)
                        } else {
                            location.comparison()
                        };
                        if let Some(cmp) = watched
                            && let Err(e) = Watch::sync(&mut watch, &s, cmp, &stale)
                        {
                            issue = Some((Issue::Watch, format!("{e:#}")));
                        }
                    });
                }
                Err(e) => {
                    // Include edits from the failed batch on the next successful scan.
                    missed_edits = true;
                    let cause = if location
                        .root()
                        .is_some_and(|p| matches!(p.try_exists(), Ok(false)))
                        || location.pair().is_some_and(|p| p.missing().is_some())
                    {
                        Issue::Removed
                    } else if e.is::<process::NotStarted>() {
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
            changes = loop {
                match cancel.recv_timeout(Duration::from_millis(120)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        match due() {
                            Some(Some(changes)) => break changes,
                            Some(None) => {}
                            // Nothing here can change.
                            None => return,
                        }
                    }
                    _ => return,
                }
            };
        }
    }
}

#[test]
fn returning_does_not_wait_for_previous_work_or_skip_content_changes() {
    let dir = tercet_repo::fixtures::init();
    let root = dir.path();
    let cmp = Compare {
        base: "HEAD".into(),
        target: String::new(),
    };
    std::fs::write(root.join("file"), "first").unwrap();
    let previous = git::index(root, &cmp).unwrap().snapshot;
    let (events, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let mut scanner = Scanner::new(Arc::new(move |ticket, event| {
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
}
