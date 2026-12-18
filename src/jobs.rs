use crate::{
    document::{Document, Loader, Mode, Text},
    find::{Matches, Pattern},
    git::{self, Compare, Snapshot, Stats, Worktree},
    language::Language as Syntax,
    lsp::{self, Position},
    search::{self, Hit},
    tree::Tree,
    watch::{Changes, Watch},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

pub enum Event {
    Revisions(u64, Result<crate::revisions::History, String>),
    Range(u64, Result<Compare, String>),
    Folder(u64, Result<Option<PathBuf>, String>),
    Found(u64, Result<Matches, String>),
    Snapshot {
        id: u64,
        snapshot: Arc<Snapshot>,
        changes: Changes,
        tree_changed: bool,
    },
    Moves(std::sync::Weak<Snapshot>, crate::moves::Links),
    Filtered(u64, Tree, Vec<crate::tree::Row>),
    Stats(u64, Stats),
    Done(u64),
    Error(u64, String),
    File(u64, Result<Document, String>, Option<crate::track::Remap>),
    Neighbor(u64, Arc<Text>),
    Results(u64, Result<Vec<Hit>, String>, bool),
    Hover(u64, String),
    Progress(String, Option<String>),
    Worktrees(PathBuf, Vec<Worktree>),
    Summary(PathBuf, String),
}
enum Language {
    Shutdown,
    Changed(PathBuf, Changes),
    Reset,
    Prepare(u64, Arc<Snapshot>, String, Syntax),
    Hover(u64, Arc<Snapshot>, Position),
    Definition(u64, Arc<Snapshot>, Position),
}
pub enum Query {
    Paths(String, bool),
    Content(String, bool, bool),
}
pub struct Request {
    pub snapshot: Arc<Snapshot>,
    pub path: String,
    pub line: Option<usize>,
    pub block: usize,
    pub mode: Mode,
    pub options: crate::pages::Options,
    pub page: Option<(Arc<crate::pages::Book>, usize)>,
    pub reading: Option<crate::track::Reading>,
}
struct Filter {
    id: u64,
    snapshot: Arc<Snapshot>,
    all: bool,
    query: String,
    toggled: std::collections::HashSet<String>,
}
pub struct Jobs {
    pub events: Receiver<Event>,
    pub svg: crate::document::svg::Refiner,
    filter: Sender<Filter>,
    pub filter_id: u64,
    find: Sender<(u64, Arc<Text>, bool, Pattern)>,
    pub find_id: Arc<AtomicU64>,
    scan: Sender<(u64, PathBuf, Compare)>,
    load: Option<Sender<(u64, Request)>>,
    loader: Option<thread::JoinHandle<()>>,
    search: Sender<(u64, Arc<Snapshot>, Query)>,
    language: Sender<Language>,
    highlight: Sender<(u64, Arc<Text>, Syntax)>,
    language_worker: Option<thread::JoinHandle<()>>,
    pub hover_id: Arc<AtomicU64>,
    pub generation: u64,
    pub file: u64,
    active_file: Arc<AtomicU64>,
    pub query: Arc<AtomicU64>,
    send: Arc<dyn Fn(Event) + Send + Sync>,
}
impl Jobs {
    pub fn new(ctx: egui::Context, mut loader: Loader) -> Self {
        let (tx, events) = mpsc::channel();
        let wake = ctx.clone();
        let send = Arc::new(move |e| {
            if tx.send(e).is_ok() {
                wake.request_repaint();
            }
        });
        let (analyze, work) = mpsc::channel::<(u64, Arc<Snapshot>)>();
        let version = Arc::new(AtomicU64::new(0));
        let current = version.clone();
        let emit = send.clone();
        thread::spawn(move || {
            while let Ok(job) = work.recv() {
                let (id, snapshot) = work.try_iter().last().unwrap_or(job);
                let stale = || current.load(Ordering::Relaxed) != id;
                let links = crate::moves::detect(&snapshot, stale);
                if !stale() {
                    emit(Event::Moves(Arc::downgrade(&snapshot), links));
                }
            }
        });
        let (language, language_rx) = mpsc::channel();
        let updates = language.clone();
        let (scan, rx) = mpsc::channel::<(u64, PathBuf, Compare)>();
        let emit = send.clone();
        thread::spawn(move || {
            let mut watch: Option<Watch> = None;
            let mut previous: Option<Arc<Snapshot>> = None;
            let mut missed_edits = false;
            let mut last = None;
            loop {
                let changes = match rx.recv_timeout(Duration::from_millis(120)) {
                    Ok(job) => {
                        last = Some(rx.try_iter().last().unwrap_or(job));
                        watch = None;
                        previous = None;
                        Changes::All
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(_) => {
                        let (Some(watch), Some(s)) = (&mut watch, &previous) else {
                            continue;
                        };
                        let Some(changes) = watch.due(s) else {
                            continue;
                        };
                        changes
                    }
                };
                let Some((id, root, cmp)) = &last else {
                    continue;
                };
                let _ = updates.send(Language::Changed(root.clone(), changes.clone()));
                let start = std::time::Instant::now();
                match git::index(root, cmp) {
                    Ok(s) => {
                        let watching = Watch::sync(&mut watch, &s, &cmp.base);
                        let tree_changed = previous
                            .as_ref()
                            .is_none_or(|old| old.files != s.files || old.changes != s.changes);
                        eprintln!(
                            "{} changes · {} files · Git scan in {:.2?}",
                            s.changes.len(),
                            s.files.len(),
                            start.elapsed()
                        );
                        previous = Some(s.snapshot.clone());
                        emit(Event::Snapshot {
                            id: *id,
                            snapshot: s.snapshot.clone(),
                            changes: if missed_edits { Changes::All } else { changes },
                            tree_changed,
                        });
                        missed_edits = false;
                        if let Err(e) = watching {
                            emit(Event::Error(
                                *id,
                                format!("Live updates limited ({e}). Refresh with Ctrl+R."),
                            ));
                        }
                        let revision = version.fetch_add(1, Ordering::Relaxed) + 1;
                        let _ = analyze.send((revision, s.snapshot.clone()));
                        match git::stats(&s) {
                            Ok(stats) => emit(Event::Stats(*id, stats)),
                            Err(e) => emit(Event::Error(*id, format!("Counts: {e:#}"))),
                        }
                    }
                    Err(e) => {
                        // The next successful scan must include edits from
                        // this batch, even when it touches different paths.
                        missed_edits = true;
                        emit(Event::Error(*id, format!("{e:#}")));
                    }
                }
                emit(Event::Done(*id));
            }
        });
        let (filter, rx) = mpsc::channel::<Filter>();
        let emit = send.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                if !job.query.is_empty() {
                    thread::sleep(Duration::from_millis(55));
                }
                let f = rx.try_iter().last().unwrap_or(job);
                let tree = Tree::build(&f.snapshot, f.all, &f.query);
                let rows = tree.rows(&f.toggled, f.all);
                emit(Event::Filtered(f.id, tree, rows));
            }
        });
        let active_file = Arc::new(AtomicU64::new(0));
        let current = active_file.clone();
        let repaint = ctx.clone();
        let (highlight, rx) = mpsc::channel::<(u64, Arc<Text>, Syntax)>();
        thread::spawn(move || {
            while let Ok((id, doc, syntax)) = rx.recv() {
                if current.load(Ordering::Relaxed) != id {
                    continue;
                }
                doc.colorize(
                    syntax,
                    || current.load(Ordering::Relaxed) != id,
                    || repaint.request_repaint(),
                );
            }
        });
        let (load, rx) = mpsc::channel::<(u64, Request)>();
        let emit = send.clone();
        let current = active_file.clone();
        let loader = thread::spawn(move || {
            let mut snapshot = std::sync::Weak::new();
            let mut cache = std::collections::VecDeque::new();
            // The UI owns the window. Reuse a prefetched block on entry
            // without keeping an inactive book or its backing files alive.
            let mut window = Vec::<std::sync::Weak<Text>>::new();
            while let Ok(job) = rx.recv() {
                let (id, r) = rx.try_iter().last().unwrap_or(job);
                if current.load(Ordering::Relaxed) != id {
                    continue;
                }
                let next = Arc::downgrade(&r.snapshot);
                if !snapshot.ptr_eq(&next) {
                    cache.clear();
                    loader.clear_pdf();
                    snapshot = next;
                }
                let key = (r.path.clone(), r.mode, r.options.format, r.options.encoding);
                let cancel = || current.load(Ordering::Relaxed) != id;
                let read = |book: &Arc<crate::pages::Book>, page| {
                    if let Some(text) =
                        window
                            .iter()
                            .filter_map(std::sync::Weak::upgrade)
                            .find(|t| {
                                t.page == page
                                    && t.book.as_ref().is_some_and(|b| Arc::ptr_eq(b, book))
                            })
                    {
                        return Ok(text);
                    }
                    book.page(page, cancel).map(Arc::new)
                };
                let result = if let Some((book, page)) = &r.page {
                    read(book, *page)
                        .map(Document::Text)
                        .map_err(|e| format!("{e:#}"))
                } else if let Some(index) = cache.iter().position(|(k, _)| *k == key) {
                    loader.clear_pdf();
                    Ok(Document::Text(cache.remove(index).unwrap().1))
                } else {
                    loader
                        .load(&r.snapshot, &r.path, r.mode, r.options, r.block, cancel)
                        .map_err(|e| format!("{e:#}"))
                };
                let mut remap = None;
                let result = if let (Some(reading), Ok(Document::Text(t))) = (r.reading, &result) {
                    reading
                        .reload(t, cancel)
                        .map(|(text, mapping)| {
                            remap = Some(mapping);
                            Document::Text(text)
                        })
                        .map_err(|e| e.to_string())
                } else if let Ok(Document::Text(t)) = &result
                    && (r.line.is_some() || r.block != 0)
                    && r.page.is_none()
                    && let Some(book) = &t.book
                {
                    let side = usize::from(r.mode != Mode::Previous);
                    let page = if let Some(line) = r.line {
                        book.page_for_line(side, line, cancel)
                    } else {
                        Ok(r.block)
                    };
                    page.and_then(|page| book.page(page, cancel))
                        .map(|t| Document::Text(Arc::new(t)))
                        .map_err(|e| e.to_string())
                } else {
                    result
                };
                if let Ok(Document::Text(t)) = &result
                    && t.cacheable()
                {
                    cache.push_front((key, t.clone()));
                    cache.truncate(8);
                }
                let mut next_window = Vec::new();
                let center = match &result {
                    Ok(Document::Text(t)) => t.book.clone().map(|book| {
                        next_window.push(Arc::downgrade(t));
                        (book, t.page)
                    }),
                    _ => None,
                };
                emit(Event::File(id, result, remap));
                // Keep one block of overlap on each side. The current file
                // generation cancels both decoding and syntax work on a seek.
                if let Some((book, page)) = center {
                    for neighbor in [page.checked_add(1), page.checked_sub(1)]
                        .into_iter()
                        .flatten()
                    {
                        if cancel() {
                            break;
                        }
                        if let Ok(t) = read(&book, neighbor) {
                            next_window.push(Arc::downgrade(&t));
                            emit(Event::Neighbor(id, t));
                        }
                    }
                }
                window = next_window;
            }
        });
        let (find, rx) = mpsc::channel::<(u64, Arc<Text>, bool, Pattern)>();
        let find_id = Arc::new(AtomicU64::new(0));
        let current = find_id.clone();
        let emit = send.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let (id, t, split, pattern) = rx.try_iter().last().unwrap_or(job);
                let cancel = || current.load(Ordering::Relaxed) != id;
                if cancel() {
                    continue;
                }
                let result = pattern.scan(&t, split, cancel);
                if !cancel() {
                    emit(Event::Found(id, result));
                }
            }
        });
        let (search, rx) = mpsc::channel::<(u64, Arc<Snapshot>, Query)>();
        let emit = send.clone();
        let query = Arc::new(AtomicU64::new(0));
        let current = query.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let (id, s, q) = rx.try_iter().last().unwrap_or(job);
                let cancel = || current.load(Ordering::Relaxed) != id;
                if cancel() {
                    continue;
                }
                let hits = match q {
                    Query::Paths(p, base) => Ok(search::files(&s, &p, base, cancel)),
                    Query::Content(p, fuzzy, base) => {
                        thread::sleep(Duration::from_millis(130));
                        if cancel() {
                            continue;
                        }
                        search::grep(&s, &p, base, false, fuzzy, cancel)
                    }
                };
                if !cancel() {
                    emit(Event::Results(
                        id,
                        hits.map_err(|e| format!("{e:#}")),
                        false,
                    ));
                }
            }
        });
        let rx = language_rx;
        let hover_id = Arc::new(AtomicU64::new(0));
        let hovering = hover_id.clone();
        let current = query.clone();
        let file = active_file.clone();
        let emit = send.clone();
        let language_worker = thread::spawn(move || {
            let progress = emit.clone();
            let mut session = lsp::Session::new(Arc::new(move |name, status| {
                progress(Event::Progress(name.to_owned(), status));
            }));
            while let Ok(job) = rx.recv() {
                match job {
                    Language::Shutdown => break,
                    Language::Changed(root, changes) => {
                        let _ = session.changed(&root, changes);
                    }
                    Language::Reset => session.clear(),
                    Language::Prepare(id, s, path, syntax) => {
                        let cancel = || file.load(Ordering::Relaxed) != id;
                        if !cancel() {
                            let _ = session.prepare(&s, &path, syntax, cancel);
                        }
                    }
                    Language::Hover(id, s, pos) => {
                        let cancel = || hovering.load(Ordering::Relaxed) != id;
                        if !cancel()
                            && let Ok(text) = session.hover(&s, &pos, cancel)
                            && !cancel()
                        {
                            emit(Event::Hover(id, text));
                        }
                    }
                    Language::Definition(id, s, pos) => {
                        let cancel = || current.load(Ordering::Relaxed) != id;
                        if cancel() {
                            continue;
                        }
                        let hits = match session.lookup(&s, &pos, cancel) {
                            Ok(hit) => Ok(vec![hit]),
                            Err(_) if cancel() => continue,
                            Err(_) => search::grep(&s, &pos.word, pos.base, true, false, cancel),
                        };
                        if !cancel() {
                            emit(Event::Results(id, hits.map_err(|e| format!("{e:#}")), true));
                        }
                    }
                }
            }
        });
        Self {
            events,
            filter,
            filter_id: 0,
            find,
            find_id,
            scan,
            load: Some(load),
            loader: Some(loader),
            svg: crate::document::svg::Refiner::new(ctx, active_file.clone()),
            search,
            language,
            highlight,
            language_worker: Some(language_worker),
            hover_id,
            generation: 0,
            file: 0,
            active_file,
            query,
            send,
        }
    }
    pub fn cancel_find(&self) {
        self.find_id.fetch_add(1, Ordering::Relaxed);
    }
    pub fn find(&self, t: Arc<Text>, split: bool, pattern: Pattern) {
        let id = self.find_id.fetch_add(1, Ordering::Relaxed) + 1;
        if !pattern.query.is_empty() {
            let _ = self.find.send((id, t, split, pattern));
        }
    }
    pub fn filter(
        &mut self,
        snapshot: Arc<Snapshot>,
        all: bool,
        query: String,
        toggled: std::collections::HashSet<String>,
    ) {
        self.filter_id += 1;
        let _ = self.filter.send(Filter {
            id: self.filter_id,
            snapshot,
            all,
            query,
            toggled,
        });
    }
    pub fn scan(&mut self, root: PathBuf, cmp: Compare) {
        self.generation += 1;
        let _ = self.scan.send((self.generation, root, cmp));
    }
    pub fn load(&mut self, r: Request) {
        self.file += 1;
        self.active_file.store(self.file, Ordering::Relaxed);
        if let Some(load) = &self.load {
            let _ = load.send((self.file, r));
        }
    }
    pub fn shutdown(&mut self) {
        // The loader owns a GPU device handle. Drop it before eframe destroys
        // its painter and process exit starts unloading the graphics driver.
        self.cancel();
        self.active_file.store(u64::MAX, Ordering::Relaxed);
        self.load.take();
        let _ = self.language.send(Language::Shutdown);
        if let Some(worker) = self.language_worker.take() {
            let _ = worker.join();
        }
        self.svg.shutdown();
        if let Some(worker) = self.loader.take() {
            let _ = worker.join();
        }
    }
    pub fn cancel_hover(&self) {
        self.hover_id.fetch_add(1, Ordering::Relaxed);
    }
    pub fn reset_language(&self) {
        self.active_file.store(u64::MAX, Ordering::Relaxed);
        let _ = self.language.send(Language::Reset);
    }
    pub fn highlight(&self, t: &Arc<Text>, language: Syntax) {
        let _ = self.highlight.send((self.file, t.clone(), language));
    }
    pub fn prepare(&self, s: Arc<Snapshot>, path: String, syntax: Syntax) {
        let _ = self
            .language
            .send(Language::Prepare(self.file, s, path, syntax));
    }
    pub fn hover(&self, s: Arc<Snapshot>, pos: Position) {
        let id = self.hover_id.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.language.send(Language::Hover(id, s, pos));
    }
    pub fn cancel(&self) {
        self.cancel_hover();
        self.query.fetch_add(1, Ordering::Relaxed);
    }
    pub fn search(&self, s: Arc<Snapshot>, q: Query) {
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.search.send((id, s, q));
    }
    pub fn definition(&self, s: Arc<Snapshot>, pos: Position) {
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.language.send(Language::Definition(id, s, pos));
    }
    pub fn revisions(&self, root: PathBuf, cmp: Compare, source: bool) {
        let emit = self.send.clone();
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        thread::spawn(move || {
            let history = crate::revisions::History::load(&root, &cmp, source);
            emit(Event::Revisions(id, history.map_err(|e| e.to_string())));
        });
    }
    pub fn check_range(&self, root: PathBuf, mut cmp: Compare) {
        let emit = self.send.clone();
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        thread::spawn(move || {
            cmp.qualify(&root);
            let result = cmp.check(&root).map(|_| cmp).map_err(|e| e.to_string());
            emit(Event::Range(id, result));
        });
    }
    pub fn reveal(&self, root: PathBuf, path: String) {
        let id = self.generation;
        let emit = self.send.clone();
        thread::spawn(move || {
            if let Err(e) = crate::reveal::reveal(&root, &path) {
                emit(Event::Error(id, format!("Could not reveal {path} · {e}")));
            }
        });
    }
    pub fn folder(&self, start: PathBuf) {
        let emit = self.send.clone();
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        thread::spawn(move || {
            let result = rfd::FileDialog::new()
                .set_title("Open project")
                .set_directory(start)
                .pick_folder()
                .map(|dir| crate::root(&dir))
                .transpose()
                .map_err(|e| e.to_string());
            emit(Event::Folder(id, result));
        });
    }
    pub fn worktrees(&self, root: PathBuf) {
        let emit = self.send.clone();
        thread::spawn(move || {
            if let Ok(trees) = git::worktrees(&root) {
                let paths: Vec<_> = trees.iter().map(|w| w.root.clone()).collect();
                emit(Event::Worktrees(root, trees));
                for path in paths {
                    if let Ok(status) = git::summary(&path) {
                        emit(Event::Summary(path, status));
                    }
                }
            }
        });
    }
}
