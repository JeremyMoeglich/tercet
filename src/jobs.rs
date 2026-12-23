mod browser;
mod scan;
use crate::{
    checkout::{self, Destination, Goal, Plan},
    document::{Document, Jump, Loader, Page, Request, Text},
    files::Files,
    find::{Matches, Pattern},
    git::{self, Compare, Snapshot, Stats},
    history,
    json::schema,
    language::Language as Syntax,
    lsp::{self, Position, Target},
    remote,
    revisions::{Choice, History, Pick},
    search::{self, Hit, Origin},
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
    time::{Duration, Instant},
};

pub enum Issue {
    Scan,
    Revision(String),
    Removed,
    Watch,
    Folder,
}

pub enum Event {
    Prepared(u64, Result<Option<Arc<Plan>>, String>),
    CheckedOut(Result<crate::scope::Location, String>),
    CheckoutMatches(u64, bool),
    ServerTip(u64, Result<remote::Resolved, String>),
    Qualified(u64, crate::scope::Location),
    DefaultBranch(u64, Option<String>),
    Remotes(u64, Result<Vec<(String, remote::Link)>, String>),
    Listing(u64, Result<remote::Listing, String>),
    Log(u64, Result<history::Page, String>),
    Revisions(u64, Result<History, String>),
    Range(u64, Result<Choice, String>),
    Folder(u64, Result<Option<crate::scope::Location>, String>),
    Found(u64, Result<Matches, String>),
    Snapshot {
        id: u64,
        snapshot: Arc<Snapshot>,
        changes: Changes,
        tree_changed: bool,
    },
    Moves(std::sync::Weak<Snapshot>, crate::moves::Links),
    Disk(Changes),
    DiskWatch(u64, Option<String>),
    Filtered(u64, Tree, Vec<crate::tree::Row>),
    Ignored(u64, Vec<(usize, Arc<str>)>),
    Stats(u64, Stats),
    Marks(u64, crate::marks::Check),
    Done(u64, Option<(Issue, String)>),
    Current(u64),
    Error(u64, String),
    File(
        u64,
        Document,
        Option<Box<crate::track::Remap>>,
        Option<Jump>,
        crate::pages::archive::Stack,
        Option<Arc<crate::document::Bookmark>>,
    ),
    Neighbor(u64, Arc<Text>),
    Results(u64, Result<Vec<Hit>, String>, Origin),
    Hover(u64, Arc<egui::text::LayoutJob>),
    Outline(u64, Result<lsp::Outline, String>),
    Progress(String, Option<String>),
    ProjectBranches(u64, git::ProjectBranches),
    Worktrees(u64, Result<git::Checkouts, String>),
    Summary(u64, PathBuf, String),
}
enum Language {
    Shutdown,
    Changed(PathBuf, Changes),
    Reset,
    Prepare(u64, PathBuf, PathBuf, Syntax),
    Hover(u64, PathBuf, Position),
    Schema(u64, Files, String, Arc<schema::Sources>, schema::Request),
    Navigate(u64, Files, Position, Target),
    Outline(u64, Option<(PathBuf, PathBuf)>, Syntax, Arc<Text>, bool),
}
pub enum Folder {
    Choose(PathBuf),
    Open(PathBuf),
    Exact(PathBuf),
    Worktree(PathBuf),
}
pub enum Query {
    Paths(String, bool, Vec<String>, search::paths::DiskPaths),
    Content(String, search::Options, bool, Instant),
}
struct Filter {
    id: u64,
    queued: Instant,
    files: Files,
    filter: crate::tree::Filter,
    expansion: crate::tree::Expansion,
    stats: Arc<Stats>,
    reviewed: std::collections::HashSet<String>,
}
pub struct Jobs {
    pub events: Receiver<Event>,
    pub svg: crate::document::svg::Refiner,
    filter: Sender<browser::Task>,
    pub filter_id: Arc<AtomicU64>,
    find: Sender<(u64, Arc<Text>, bool, Pattern)>,
    pub find_id: Arc<AtomicU64>,
    scan: scan::Scanner,
    load: Option<Sender<(u64, Option<Request>)>>,
    loader: Option<thread::JoinHandle<()>>,
    search: Sender<(u64, Files, Query)>,
    language: Sender<Language>,
    source_index: Option<Arc<schema::Sources>>,
    highlight: Sender<(u64, Arc<Text>, Syntax)>,
    language_worker: Option<thread::JoinHandle<()>>,
    checkout: Option<thread::JoinHandle<()>>,
    pub hover_id: Arc<AtomicU64>,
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
        let (language, language_rx) = mpsc::channel();
        let scan = scan::Scanner::new(send.clone());
        let filter_id = Arc::new(AtomicU64::new(0));
        let filter = browser::start(filter_id.clone(), send.clone());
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
        let (load, rx) = mpsc::channel::<(u64, Option<Request>)>();
        let emit = send.clone();
        let current = active_file.clone();
        let loader = thread::spawn(move || {
            let mut snapshot = None::<std::sync::Weak<Snapshot>>;
            let mut cache = std::collections::VecDeque::new();
            // The UI owns the window. Reuse a prefetched block on entry
            // without keeping an inactive book or its backing files alive.
            let mut window = Vec::<std::sync::Weak<Text>>::new();
            while let Ok(job) = rx.recv() {
                let (id, r) = std::iter::once(job)
                    .chain(rx.try_iter())
                    .inspect(|(_, request)| {
                        if request.is_none() {
                            cache.clear();
                        }
                    })
                    .last()
                    .unwrap();
                if current.load(Ordering::Relaxed) != id {
                    continue;
                }
                let Some(mut r) = r else {
                    loader.clear();
                    continue;
                };
                let next = r.files.comparison().map(Arc::downgrade);
                if !matches!((&snapshot, &next), (Some(old), Some(new)) if old.ptr_eq(new)) {
                    cache.clear();
                    snapshot = next;
                }
                let key = (
                    r.path.clone(),
                    r.mode,
                    r.options.format,
                    r.options.encoding,
                    r.ignore_space,
                );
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
                let opening = r.page.is_none();
                let seek = |book: &crate::pages::Book, page, jump| match jump {
                    Some(
                        Jump::Line { side, line, column }
                        | Jump::Restore {
                            side, line, column, ..
                        },
                    ) => book.page_for(side, (line, column), cancel),
                    Some(Jump::Gutter(first)) => book.page_for(1, (first, 0), cancel),
                    Some(Jump::Lines { side, first, .. }) => {
                        book.page_for(side, (first, 0), cancel)
                    }
                    Some(Jump::Change { back }) => book.change_page(page, back, cancel),
                    None if opening => book.available_page(page, cancel),
                    _ => Ok(page),
                };
                let result = if let Some(Page::Text(book, page)) = &r.page {
                    seek(book, *page, r.jump)
                        .and_then(|page| read(book, page))
                        .map(Document::Text)
                } else if let Some(Page::Pdf(pdf)) = &r.page {
                    loader.pdf_page(pdf, r.block)
                } else if r.members.is_empty()
                    && let Some(index) = cache.iter().position(|(k, _)| *k == key)
                    && let Some((_, text)) = cache.remove(index)
                    && !matches!(r.jump, Some(Jump::JsonField { .. }))
                {
                    Ok(Document::Text(text))
                } else {
                    loader.load(&mut r, cancel)
                };
                let mut jump = r.jump;
                let mut remap = None;
                let mut result = if let (Some(reading), Ok(Document::Text(t))) =
                    (&r.reading, &result)
                    && jump.is_none()
                    && !Arc::ptr_eq(&reading.text, t)
                {
                    reading.reload(t, cancel).map(|(text, mapping)| {
                        remap = Some(Box::new(mapping));
                        Document::Text(text)
                    })
                } else if let Ok(Document::Text(t)) = &result
                    && (r.jump.is_some() || r.block != 0)
                    && r.page.is_none()
                    && let Some(book) = &t.book
                {
                    // On entry the first block may already contain the
                    // first change. A step within this file would skip it.
                    let target = if matches!(jump, Some(Jump::Change { back: false }))
                        && t.unified.iter().any(|row| row.changed)
                    {
                        Ok(t.page)
                    } else {
                        seek(book, r.block, jump)
                    };
                    target
                        .and_then(|page| {
                            if page == t.page {
                                Ok(t.clone())
                            } else {
                                read(book, page)
                            }
                        })
                        .map(Document::Text)
                } else {
                    result
                };
                if let (Some(jump), Ok(Document::Text(t))) = (&mut jump, &mut result) {
                    jump.follow(t, cancel);
                }
                if let Ok(Document::Text(t)) = &result
                    && r.files.comparison().is_some()
                    && r.members.is_empty()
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
                if let Some(Jump::Line {
                    side: 1,
                    line,
                    column,
                }) = &mut jump
                    && let (Some(from), Ok(Document::Text(text))) = (&r.reading, &result)
                    && let Some(point) = from.on_disk(text)
                {
                    (*line, *column) = point;
                }
                if let Some(Jump::Lines { side, first, last }) = jump
                    && let Ok(Document::Text(t)) = &result
                {
                    let end = t.book.as_ref().and_then(|book| {
                        let page = book.page_for(side, (last, usize::MAX), cancel).ok()?;
                        (page != t.page).then(|| read(book, page).ok()).flatten()
                    });
                    if let Some(selection) = crate::selection::Selection::lines(
                        t,
                        end.as_deref().unwrap_or(t),
                        side,
                        first,
                        last,
                    ) {
                        jump = Some(Jump::Selection(selection));
                    }
                }
                let mut doc = match result {
                    Ok(doc) => doc,
                    Err(_) if r.files.missing(&r.path) => Document::Missing,
                    Err(e) => Document::Error(e),
                };
                doc.restore(jump, r.bookmark.as_deref());
                emit(Event::File(id, doc, remap, jump, r.archives, r.bookmark));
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
        let (search, rx) = mpsc::channel::<(u64, Files, Query)>();
        let emit = send.clone();
        let query = Arc::new(AtomicU64::new(0));
        let current = query.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let mut job = rx.try_iter().last().unwrap_or(job);
                // Only typing and watch updates need a pause. Time spent
                // cancelling the previous scan counts towards that pause.
                while let Query::Content(_, _, _, ready) = job.2
                    && let Ok(next) =
                        rx.recv_timeout(ready.saturating_duration_since(Instant::now()))
                {
                    job = rx.try_iter().last().unwrap_or(next);
                }
                let (id, s, q) = job;
                let cancel = || current.load(Ordering::Relaxed) != id;
                if cancel() {
                    continue;
                }
                let hits = match q {
                    Query::Paths(q, changes, recent, disk) => {
                        s.paths(&q, changes, recent, &disk, cancel)
                    }
                    Query::Content(p, options, base, _) => s.search(&p, base, &options, cancel),
                };
                if !cancel() {
                    emit(Event::Results(
                        id,
                        hits.map_err(|e| format!("{e:#}")),
                        Origin::Search,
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
        let repaint = ctx.clone();
        let language_worker = thread::spawn(move || {
            let mut schemas = schema::Reader::default();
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
                    Language::Schema(id, files, path, index, request) => {
                        if schemas.run(&index, &files, &path, request, || {
                            file.load(Ordering::Relaxed) != id
                        }) {
                            repaint.request_repaint();
                        }
                    }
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
                            emit(Event::Hover(id, Arc::new(text)));
                        }
                    }
                    Language::Outline(id, live, language, text, base) => {
                        let cancel = || current.load(Ordering::Relaxed) != id;
                        if !cancel() {
                            let result = session.outline(live, language, &text, base, cancel);
                            if !cancel() {
                                emit(Event::Outline(id, result.map_err(|e| e.to_string())));
                            }
                        }
                    }
                    Language::Navigate(id, s, pos, target) => {
                        let cancel = || current.load(Ordering::Relaxed) != id;
                        if cancel() {
                            continue;
                        }
                        let live = !pos.base && s.comparison().is_none_or(|s| s.right.is_none());
                        let server = live.then(|| match target {
                            Target::References => session.references(s.root(), &pos, cancel),
                            Target::Definition => session
                                .lookup(s.root(), &pos, cancel)
                                .map(|h| h.into_iter().collect()),
                        });
                        let mut origin = match target {
                            Target::Definition => Origin::Definition,
                            Target::References => Origin::References,
                        };
                        let hits = if let Some(Ok(mut hits)) = server {
                            if s.comparison().is_none() {
                                for hit in &mut hits {
                                    hit.disk = true;
                                }
                            }
                            Ok(hits)
                        } else if cancel() {
                            continue;
                        } else if pos.path.is_absolute() {
                            Ok(vec![])
                        } else {
                            origin = Origin::Words;
                            let options = match target {
                                Target::Definition => search::Options::DEFINITION,
                                Target::References => search::Options::WORD,
                            };
                            s.search(&pos.word, pos.base, &options, cancel)
                        };
                        if !cancel() {
                            emit(Event::Results(
                                id,
                                hits.map_err(|e| format!("{e:#}")),
                                origin,
                            ));
                        }
                    }
                }
            }
        });
        Self {
            events,
            filter,
            filter_id,
            find,
            find_id,
            scan,
            load: Some(load),
            loader: Some(loader),
            svg: crate::document::svg::Refiner::new(ctx, active_file.clone()),
            search,
            language,
            source_index: None,
            highlight,
            language_worker: Some(language_worker),
            checkout: None,
            hover_id,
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
        files: Files,
        filter: crate::tree::Filter,
        stats: Arc<Stats>,
        expansion: crate::tree::Expansion,
        reviewed: std::collections::HashSet<String>,
    ) {
        let id = self.filter_id.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.filter.send(browser::Task::List(Filter {
            id,
            queued: Instant::now(),
            files,
            filter,
            stats,
            expansion,
            reviewed,
        }));
    }
    pub fn clear_filter(&self) {
        self.filter_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.filter.send(browser::Task::Clear);
    }
    pub fn generation(&self) -> u64 {
        self.scan.generation.load(Ordering::Relaxed)
    }

    pub fn stop_scan(&mut self) {
        self.scan.stop();
    }
    pub fn scan(
        &mut self,
        location: crate::scope::Location,
        previous: Option<Arc<Snapshot>>,
        preview: Option<remote::Preview>,
    ) {
        // The shortcut to the default branch should never hold up a diff.
        let local = match &location {
            crate::scope::Location::Local { root, .. } => Some(root.clone()),
            _ => None,
        };
        self.scan.submit(location, previous, preview);
        if let Some(root) = local {
            self.background(&self.scan.generation, move |id, stale| {
                Event::DefaultBranch(id, git::working_base(&root, stale))
            });
        }
    }
    pub fn check_marks(&self, root: PathBuf, check: crate::marks::Check) {
        self.background(&self.scan.generation, move |id, cancel| {
            Event::Marks(id, check.run(&root, cancel))
        })
    }

    pub fn load(&mut self, r: Request) {
        if r.page.is_none() {
            let file = match &r.files {
                Files::Folder(root) => {
                    Some((root.clone(), root.join(crate::files::relative(&r.path))))
                }
                Files::Comparison(_) => None,
            };
            let _ = self.filter.send(browser::Task::File(file));
        }
        self.next_file();
        if let Some(load) = &self.load {
            let _ = load.send((self.file, Some(r)));
        }
    }
    pub fn shutdown(&mut self) {
        // The loader owns a GPU device handle. Drop it before eframe destroys
        // its painter and process exit starts unloading the graphics driver.
        self.cancel();
        self.clear_filter();
        self.scan.shutdown();
        if let Some(worker) = self.checkout.take() {
            let _ = worker.join();
        }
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
    fn next_file(&mut self) {
        self.source_index = None;
        self.file += 1;
        self.active_file.store(self.file, Ordering::Relaxed);
    }
    pub fn invalidate_file(&mut self) {
        self.next_file();
        self.cancel_find();
        self.cancel_hover();
        if let Some(load) = &self.load {
            let _ = load.send((self.file, None));
        }
    }
    pub fn reset_review(&mut self, changed_project: bool) {
        self.invalidate_file();
        self.clear_filter();
        let _ = self.filter.send(browser::Task::File(None));
        // A new comparison in the same worktree rechecks language
        // servers when the watcher reports its first scan.
        if changed_project {
            let _ = self.language.send(Language::Reset);
        }
    }
    pub fn highlight(&self, t: &Arc<Text>, language: Syntax) {
        let _ = self.highlight.send((self.file, t.clone(), language));
    }
    pub fn changed(&self, root: PathBuf, changes: Changes) {
        self.cancel_hover();
        let _ = self.language.send(Language::Changed(root, changes));
    }
    pub fn prepare(&self, s: PathBuf, path: PathBuf, syntax: Syntax) {
        let _ = self
            .language
            .send(Language::Prepare(self.file, s, path, syntax));
    }
    pub fn schema(
        &mut self,
        files: Files,
        hit: &Hit,
        member: Option<&str>,
        request: schema::Request,
    ) {
        let path = member
            .unwrap_or_else(|| {
                hit.path_on_side(files.comparison().map(Arc::as_ref), request.side == 0)
            })
            .to_owned();
        let sources = self.source_index.get_or_insert_default().clone();
        let _ = self
            .language
            .send(Language::Schema(self.file, files, path, sources, request));
    }
    pub fn hover(&self, s: PathBuf, pos: Position) {
        let id = self.hover_id.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.language.send(Language::Hover(id, s, pos));
    }
    pub fn cancel(&self) {
        self.cancel_hover();
        self.query.fetch_add(1, Ordering::Relaxed);
    }
    pub fn search(&self, s: Files, q: Query) {
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.search.send((id, s, q));
    }
    pub fn outline(
        &self,
        live: Option<(PathBuf, PathBuf)>,
        language: Syntax,
        text: Arc<Text>,
        base: bool,
    ) {
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self
            .language
            .send(Language::Outline(id, live, language, text, base));
    }
    pub fn navigate(&self, s: Files, pos: Position, target: Target) {
        let id = self.query.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.language.send(Language::Navigate(id, s, pos, target));
    }
    fn lookup(&self, task: impl FnOnce(u64, &(dyn Fn() -> bool + Sync)) -> Event + Send + 'static) {
        self.query.fetch_add(1, Ordering::Relaxed);
        self.background(&self.query, task);
    }

    fn background(
        &self,
        current: &Arc<AtomicU64>,
        task: impl FnOnce(u64, &(dyn Fn() -> bool + Sync)) -> Event + Send + 'static,
    ) {
        let emit = self.send.clone();
        let current = current.clone();
        let id = current.load(Ordering::Relaxed);
        thread::spawn(move || {
            let stale = || current.load(Ordering::Relaxed) != id;
            if stale() {
                return;
            }
            let event = task(id, &stale);
            if !stale() {
                emit(event);
            }
        });
    }
    pub fn prepare_checkout(
        &self,
        repo: PathBuf,
        goal: Goal,
        known: Vec<(PathBuf, String)>,
        update: Option<remote::Resolved>,
    ) {
        self.lookup(move |id, cancel| {
            let prepare = || {
                if let Goal::Hosted(remote) = &goal
                    && !checkout::matches_project(&repo, remote)?
                {
                    return Ok(None);
                }
                Plan::prepare(repo, goal, known, update, cancel).map(|p| Some(Arc::new(p)))
            };
            Event::Prepared(id, prepare().map_err(|e| format!("{e:#}")))
        });
    }

    pub fn apply_checkout(&mut self, plan: Arc<Plan>, dest: Destination) {
        let send = self.send.clone();
        // Once confirmed a checkout owns its result, independent of a
        // cancellable search. Shutdown waits for Git to finish.
        self.checkout = Some(thread::spawn(move || {
            send(Event::CheckedOut(
                plan.apply(&dest).map_err(|e| format!("{e:#}")),
            ));
        }));
    }

    pub fn check_server(&self, remote: remote::Remote, previous: Option<remote::Resolved>) {
        self.background(&self.scan.generation, move |id, stale| {
            let review = previous.as_ref().and_then(|r| r.review.as_ref());
            Event::ServerTip(
                id,
                remote.resolve(review, stale).map_err(|e| format!("{e:#}")),
            )
        });
    }

    pub fn remotes(&self, root: PathBuf) {
        self.lookup(move |id, _| {
            Event::Remotes(id, remote::remotes(&root).map_err(|e| e.to_string()))
        });
    }
    pub fn listing(&self, project: remote::Project, page: remote::Page, number: usize) {
        self.lookup(move |id, stale| {
            Event::Listing(
                id,
                project
                    .list(page, number, stale)
                    .map_err(|e| format!("{e:#}")),
            )
        });
    }
    pub fn log(
        &self,
        snapshot: Arc<Snapshot>,
        request: &history::Request,
        limit: usize,
        deepen: bool,
    ) {
        let request = request.clone();
        let limit = limit.max(history::INITIAL);
        self.lookup(move |id, stale| {
            let load = || {
                if deepen {
                    request.deepen(&snapshot, stale)?;
                }
                history::load(&snapshot, request, limit, stale)
            };
            Event::Log(id, load().map_err(|e| e.to_string()))
        });
    }
    pub fn revisions(&self, root: PathBuf, cmp: Compare, pick: Pick) {
        self.lookup(move |id, cancel| {
            Event::Revisions(
                id,
                History::load(&root, &cmp, pick.range(), cancel).map_err(|e| e.to_string()),
            )
        });
    }
    pub fn check_range(&self, root: PathBuf, cmp: Compare, pick: Pick) {
        self.lookup(move |id, _| {
            Event::Range(
                id,
                Choice::check(&root, cmp, pick).map_err(|e| e.to_string()),
            )
        });
    }
    pub fn desktop(&self, action: crate::desktop::Desktop, root: PathBuf, path: PathBuf) {
        let id = self.generation();
        let emit = self.send.clone();
        thread::spawn(move || {
            if let Err(e) = action.run(&root, &path) {
                emit(Event::Error(
                    id,
                    format!("{} · {} · {e}", action.label(), path.display()),
                ));
            }
        });
    }
    pub fn folder(&self, request: Folder) {
        self.lookup(move |id, _| {
            let exact = matches!(request, Folder::Exact(_));
            let dir = match request {
                Folder::Choose(start) => rfd::FileDialog::new()
                    .set_title("Open folder")
                    .set_directory(start)
                    .pick_folder(),
                Folder::Open(path) | Folder::Exact(path) => Some(path),
                Folder::Worktree(root) => {
                    return Event::Folder(id, Ok(Some(crate::scope::Location::worktree(root))));
                }
            };
            let result = dir
                .map(|dir| crate::project(&dir, exact))
                .transpose()
                .map_err(|e| e.to_string());
            Event::Folder(id, result)
        });
    }
    pub fn project_branches(&self, roots: std::collections::BTreeSet<PathBuf>) {
        self.lookup(move |id, stale| {
            Event::ProjectBranches(id, git::project_branches(roots, stale))
        });
    }

    pub fn worktrees(&self, root: PathBuf) {
        let current = self.query.clone();
        let id = current.fetch_add(1, Ordering::Relaxed) + 1;
        let emit = self.send.clone();
        thread::spawn(move || {
            let stale = || current.load(Ordering::Relaxed) != id;
            let list = git::checkouts(&root, &stale).map_err(|e| e.to_string());
            let trees = list.as_ref().map(|l| l.trees.clone()).unwrap_or_default();
            emit(Event::Worktrees(id, list));
            let bases = git::Mainline::read(&root, &stale);
            for tree in trees {
                if stale() {
                    break;
                }
                if let Ok(status) = git::summary(&tree, &bases, &stale) {
                    emit(Event::Summary(id, tree.root, status));
                }
            }
        });
    }
}
