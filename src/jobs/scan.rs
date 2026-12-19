use super::*;
use std::sync::Mutex;

pub(super) struct Scan {
    pub id: u64,
    pub root: PathBuf,
    pub cmp: Option<Compare>,
    pub previous: Option<Arc<Snapshot>>,
}

pub(super) struct Scanner {
    queue: Sender<(Scan, Receiver<()>)>,
    cancel: Option<Sender<()>>,
    analysis: Arc<Mutex<Option<Sender<()>>>>,
}

#[derive(Clone)]
struct Worker {
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    updates: Sender<Language>,
    analyze: Sender<(Arc<Snapshot>, Receiver<()>)>,
    analysis: Arc<Mutex<Option<Sender<()>>>>,
}

impl Scanner {
    pub fn new(emit: Arc<dyn Fn(Event) + Send + Sync>, updates: Sender<Language>) -> Self {
        let (queue, rx) = mpsc::channel::<(Scan, Receiver<()>)>();
        let rx = Arc::new(Mutex::new(rx));
        let (analyze, work) = mpsc::channel::<(Arc<Snapshot>, Receiver<()>)>();
        let send = emit.clone();
        thread::spawn(move || {
            while let Ok(job) = work.recv() {
                let (snapshot, cancel) = work.try_iter().last().unwrap_or(job);
                let stale = || cancelled(&cancel);
                let links = crate::moves::detect(&snapshot, stale);
                if !stale() {
                    send(Event::Moves(Arc::downgrade(&snapshot), links));
                }
            }
        });

        let worker = Worker {
            emit,
            updates,
            analyze,
            analysis: Default::default(),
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
            queue,
            cancel: None,
            analysis: worker.analysis,
        }
    }

    pub fn stop(&mut self) {
        self.cancel = None;
        *self.analysis.lock().unwrap() = None;
    }

    pub fn submit(&mut self, scan: Scan) {
        // Disconnecting wakes a sleeping watcher immediately. Serialize
        // cancellation with submitting move analysis from either worker.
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
    fn run(&self, scan: Scan, cancel: Receiver<()>) {
        let Scan {
            id,
            root,
            cmp,
            mut previous,
        } = scan;
        if cancelled(&cancel) {
            return;
        }
        let emit = &self.emit;
        let cmp = if let Some(mut cmp) = cmp {
            if previous.is_none() {
                let input = cmp.clone();
                cmp.qualify(&root);
                if cmp != input {
                    emit(Event::Comparison(id, cmp.clone()));
                }
            }
            cmp
        } else {
            let cmp = Compare::default_for(&root);
            emit(Event::Comparison(id, cmp.clone()));
            cmp
        };
        let mut watch = None;
        let mut missed_edits = false;
        let mut changes = Changes::All;
        while !cancelled(&cancel) {
            let _ = self
                .updates
                .send(Language::Changed(root.clone(), changes.clone()));
            let start = std::time::Instant::now();
            let result = git::index(&root, &cmp);
            if cancelled(&cancel) {
                return;
            }
            match result {
                Ok(s) => {
                    let tree_changed = previous
                        .as_ref()
                        .is_none_or(|old| old.files != s.files || old.changes != s.changes);
                    eprintln!(
                        "{} changes · {} files · Git scan in {:.2?}",
                        s.changes.len(),
                        s.files.len(),
                        start.elapsed()
                    );
                    emit(Event::Snapshot {
                        id,
                        snapshot: s.snapshot.clone(),
                        changes: if missed_edits { Changes::All } else { changes },
                        tree_changed,
                    });
                    previous = Some(s.snapshot.clone());
                    missed_edits = false;
                    if let Err(e) = Watch::sync(&mut watch, &s, &cmp.base) {
                        emit(Event::Error(
                            id,
                            format!("Live updates limited ({e}). Refresh with Ctrl+R."),
                        ));
                    }
                    {
                        let mut analysis = self.analysis.lock().unwrap();
                        if cancelled(&cancel) {
                            return;
                        }
                        let (tx, rx) = mpsc::channel();
                        *analysis = Some(tx);
                        let _ = self.analyze.send((s.snapshot.clone(), rx));
                    }
                    match git::stats(&s) {
                        Ok(stats) => emit(Event::Stats(id, stats)),
                        Err(e) => emit(Event::Error(id, format!("Counts: {e:#}"))),
                    }
                }
                Err(e) => {
                    // Include edits from the failed batch on the next successful scan.
                    missed_edits = true;
                    emit(Event::Error(id, format!("{e:#}")));
                }
            }
            emit(Event::Done(id));
            let (Some(watch), Some(s)) = (&mut watch, &previous) else {
                return;
            };
            changes = loop {
                match cancel.recv_timeout(Duration::from_millis(120)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(changes) = watch.due(s) {
                            break changes;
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
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git::line(root, &["init", "-q", "-b", "main"]).unwrap();
    let cmp = Compare {
        base: "HEAD".into(),
        target: String::new(),
    };
    std::fs::write(root.join("file"), "first").unwrap();
    let previous = git::index(root, &cmp).unwrap().snapshot;
    let (events, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let (updates, _) = mpsc::channel();
    let mut scanner = Scanner::new(
        Arc::new(move |event| {
            if let Event::Snapshot {
                id,
                snapshot,
                changes,
                tree_changed,
                ..
            } = event
            {
                let _ = events.send((id, snapshot, changes, tree_changed));
                if id == 1 {
                    // Hold the first worker until the second returns a usable snapshot.
                    let _ = gate.lock().unwrap().recv();
                }
            }
        }),
        updates,
    );
    let request = |id| Scan {
        id,
        root: root.into(),
        cmp: Some(cmp.clone()),
        previous: Some(previous.clone()),
    };
    let timeout = Duration::from_secs(10);
    scanner.submit(request(1));
    assert_eq!(rx.recv_timeout(timeout).unwrap().0, 1);
    std::fs::write(root.join("file"), "other").unwrap();
    scanner.submit(request(2));
    let (id, fresh, changes, tree_changed) = rx.recv_timeout(timeout).unwrap();
    release.send(()).unwrap();
    assert_eq!(id, 2);
    assert!(!tree_changed);
    assert!(changes.affects(&previous, &fresh, "file"));
    std::fs::write(root.join("new"), "new").unwrap();
    scanner.submit(request(3));
    let (id, _, _, tree_changed) = rx.recv_timeout(timeout).unwrap();
    assert_eq!(id, 3);
    assert!(tree_changed);
}
