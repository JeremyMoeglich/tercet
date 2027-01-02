mod browser;
mod delivery;
mod language;
mod reader;
mod scan;
pub use language::navigate;
pub use scan::{Preview, Scanner};

use crate::{
    checkout::{self, Destination, Goal, Plan},
    document::{
        Request, Text,
        media::{Decoder, worker::Worker},
    },
    files::Files,
    git::{self, Compare, Snapshot},
    history, host,
    json::schema,
    language::Language as Syntax,
    links::{self, Candidates, Link},
    lsp::{self, Position, Target},
    marks,
    open::{self, Name, Opened},
    overlap::{Findings, Remaining},
    remote,
    repeats::Repeats,
    revisions::{Choice, History, Pick},
    search::{self, Hit, News, Origin},
    ssh,
    tree::Tree,
    watch::{Changes, Watch},
    work::{Generation, Ticket, answer, caught},
};
use delivery::{Emit, Inbox};
use eframe::egui;
use language::Language;
pub use reader::Loaded;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeSet, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
pub enum Issue {
    Scan,
    Program,
    Revision(String),
    /// To another computer.
    Connection,
    // With the main worktree, if that is still there.
    Removed(Option<PathBuf>),
    Watch,
    Folder,
}

pub enum Event {
    Prepared(Result<Arc<Plan>, String>),
    CheckedOut(Result<crate::location::Location, String>),
    CheckoutMatches(bool),
    ServerTip(Result<remote::Resolved, String>),
    // A worktree of the project that is being previewed.
    Clone(Option<PathBuf>),
    DefaultBranch(Option<(String, String)>),
    Remotes(Result<Vec<(String, remote::Link)>, String>),
    Listing(Result<remote::Listing, String>),
    // The function or type around each result of a text search.
    Around(Vec<Hit>),
    // With the IDs of the commits that are completely reviewed.
    Log(Result<(history::Page, HashSet<String>), String>),
    Revisions(Result<History, String>),
    Range(Result<Choice, String>),
    Folder(Result<Option<Opened>, String>),
    // There is no system dialog to choose with. Start in this folder.
    Browse(PathBuf),
    Snapshot {
        snapshot: Arc<Snapshot>,
        changes: Changes,
        tree_changed: bool,
        // If they were known in time to list the files just once.
        findings: Option<anyhow::Result<Findings>>,
        // What became of the last one.
        since: history::Since,
    },
    // These always follow the snapshot they belong to.
    Compared(anyhow::Result<Findings>),
    Disk(Changes),
    DiskWatch(Option<String>),
    /// Whether more of it can follow.
    Filtered(Tree, Vec<crate::tree::Row>, bool),
    /// The files could not be listed. What was listed before still holds.
    Unlisted(String),
    /// Which of the files listed Git ignores and which it doesn't.
    Ignored(Vec<(Arc<str>, bool)>),
    Marks(marks::Check),
    /// The review marks as another computer has them: those that hold, and
    /// those whose file has changed since.
    Reviewed(BTreeSet<String>, BTreeSet<String>),
    /// It could not be told to mark these files of that comparison, or to no
    /// longer do so.
    NotMarked(Arc<Snapshot>, Vec<Arc<str>>, bool, String),
    Done(Option<(Issue, String)>),
    Current,
    Error(String),
    Message(String),
    File(Loaded),
    Neighbor(Arc<Text>),
    Results(Result<Vec<Hit>, String>, Origin),
    /// What a search left out. Its results follow.
    Missed(search::Missed),
    // What a search has found so far.
    Partial(Vec<Hit>),
    // Always follows the files found for a query, even if it isn't a name.
    Definitions(Result<Vec<Hit>, String>),
    Uses(lsp::Uses),
    Followed(Vec<Option<(search::Hit, bool)>>),
    Hover(Arc<egui::text::LayoutJob>),
    // Under the pointer, or to open.
    Link(Option<Link>),
    Open(Option<Link>),
    Outline(Result<lsp::Outline, String>),
    Progress(String, Option<String>),
    /// What a project may do, by its folder.
    Levels(PathBuf, Result<crate::levels::State, String>),
    ProjectBranches(git::ProjectBranches),
    // Of commits by their ID.
    Subjects(Vec<(String, String)>),
    Worktrees(Result<git::Checkouts, String>),
    Summary(PathBuf, String),
}
pub enum Folder {
    Choose(PathBuf),
    ChooseFile(PathBuf),
    Open(Name),
    // Everything dropped on the window at once.
    Dropped(Vec<PathBuf>),
    Exact(Name),
    Worktree(PathBuf),
    // The project of a single file, at the same line.
    Around(PathBuf, Option<usize>, usize),
}
fn choose(start: PathBuf, pick: fn(rfd::FileDialog) -> Option<PathBuf>) -> anyhow::Result<Event> {
    Ok(
        match crate::desktop::ask(|dialog| pick(dialog.set_directory(&start))) {
            Some(Some(path)) => Event::Folder(Ok(Some(Name::from(path).open()?))),
            Some(None) => Event::Folder(Ok(None)),
            None => Event::Browse(start),
        },
    )
}

pub enum Query {
    Paths(String, bool, Vec<String>, search::paths::DiskPaths),
    Content(
        String,
        search::Options,
        bool,
        search::paths::DiskPaths,
        Instant,
    ),
}
/// What a list of files is made from.
pub struct Listing {
    pub files: Files,
    pub filter: crate::tree::Filter,
    pub order: crate::tree::Order,
    pub expansion: crate::tree::Expansion,
    pub remaining: Arc<Remaining>,
    pub repeats: Arc<Repeats>,
    pub reviewed: HashSet<String>,
}
pub struct Jobs {
    events: Inbox,
    pub pictures: Worker,
    filter: Sender<browser::Task>,
    filters: Generation,
    scan: scan::Scanner,
    load: Option<Sender<reader::Job>>,
    ahead: Vec<(String, Generation)>,
    loader: Option<thread::JoinHandle<()>>,
    search: Sender<(Ticket, Files, Query)>,
    language: Sender<Language>,
    source_index: Option<Arc<schema::Sources>>,
    highlight: Sender<(Ticket, Arc<Text>, Syntax)>,
    language_worker: Option<thread::JoinHandle<()>>,
    checkout: Option<thread::JoinHandle<()>>,
    // Every thread that still writes review marks has one of these.
    marking: Arc<()>,
    hovers: Generation,

    active_file: Generation,
    query: Generation,
    send: Emit,
}
impl Jobs {
    pub fn new(ctx: egui::Context, loader: Decoder) -> Self {
        let wake = ctx.clone();
        let (events, send) = Inbox::new(move || wake.request_repaint());
        let (language, language_rx) = mpsc::channel();
        let scan = scan::Scanner::logged(send.clone());
        let filters = Generation::default();
        let filter = browser::start(filters.clone(), send.clone());
        let active_file = Generation::default();
        let repaint = ctx.clone();
        let (highlight, rx) = mpsc::channel::<(Ticket, Arc<Text>, Syntax)>();
        thread::spawn(move || {
            while let Ok((id, doc, syntax)) = rx.recv() {
                if id.stale() {
                    continue;
                }
                let _ =
                    caught(|| doc.colorize(syntax, || id.stale(), || repaint.request_repaint()));
            }
        });
        let (load, rx) = mpsc::channel();
        let textures = loader.textures();
        let emit = send.clone();
        let loader = thread::spawn(move || reader::run(loader, rx, emit));
        let progress = send.clone();
        ssh::report(move |name, status| progress(None, Event::Progress(name, status)));
        let (search, rx) = mpsc::channel::<(Ticket, Files, Query)>();
        let emit = send.clone();
        let query = Generation::default();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let mut job = rx.try_iter().last().unwrap_or(job);
                // Only typing and watch updates need a pause. Time spent
                // cancelling the previous scan counts towards that pause.
                while let Query::Content(_, _, _, _, ready) = job.2
                    && let Ok(next) =
                        rx.recv_timeout(ready.saturating_duration_since(Instant::now()))
                {
                    job = rx.try_iter().last().unwrap_or(next);
                }
                let (id, s, q) = job;
                let cancel = || id.stale();
                if cancel() {
                    continue;
                }
                let partial = |hits| emit(Some(&id), Event::Partial(hits));
                if host::away(s.root()) {
                    let listed = Cell::new(false);
                    let found = |hits| {
                        listed.set(true);
                        emit(Some(&id), Event::Results(Ok(hits), Origin::Search));
                    };
                    let names = matches!(q, Query::Paths(..));
                    let last = match q {
                        Query::Paths(q, changes, recent, disk) => answer(|| {
                            ssh::names(&s, &q, changes, &recent, &disk, partial, found, &cancel)
                        })
                        .map(|hits| Event::Definitions(Ok(hits))),
                        Query::Content(p, options, base, disk, _) => answer(|| {
                            let news = |news| match news {
                                News::Hits(hits) => partial(hits),
                                News::Missed(missed) => emit(Some(&id), Event::Missed(missed)),
                            };
                            ssh::search(&s, &p, base, &options, &disk, news, found, &cancel)
                        })
                        .map(Event::Around),
                    };
                    // What was found before the connection was lost stays.
                    if let Err(e) = &last
                        && !listed.get()
                    {
                        emit(Some(&id), Event::Results(Err(e.clone()), Origin::Search));
                    }
                    match last {
                        Ok(last) => emit(Some(&id), last),
                        Err(e) if names => emit(Some(&id), Event::Definitions(Err(e))),
                        Err(_) => {}
                    }
                    continue;
                }
                let hits = match q {
                    Query::Paths(q, changes, recent, disk) => {
                        let hits = answer(|| {
                            search::paths::lookup(&s, &q, changes, &recent, &disk, partial, cancel)
                        });
                        emit(Some(&id), Event::Results(hits, Origin::Search));
                        let hits = answer(|| search::definitions(&s, &q, false, &disk, cancel));
                        emit(Some(&id), Event::Definitions(hits));
                        continue;
                    }
                    Query::Content(p, options, base, disk, _) => {
                        let news = |news| match news {
                            News::Hits(hits) => partial(hits),
                            News::Missed(missed) => emit(Some(&id), Event::Missed(missed)),
                        };
                        answer(|| search::content(&s, &p, base, &options, &disk, news, cancel))
                    }
                };
                // The places are worth no wait.
                let mut places = hits.as_ref().map_or(vec![], Clone::clone);
                emit(Some(&id), Event::Results(hits, Origin::Search));
                let around = caught(|| search::around(&s, &places, cancel)).unwrap_or_default();
                for (hit, within) in places.iter_mut().zip(around) {
                    hit.within = within;
                }
                emit(Some(&id), Event::Around(places));
            }
        });
        let hovers = Generation::default();
        let emit = send.clone();
        let repaint = ctx.clone();
        let language_worker = thread::spawn(move || language::run(language_rx, emit, repaint));
        Self {
            events,
            filter,
            filters,
            scan,
            load: Some(load),
            ahead: vec![],
            loader: Some(loader),
            pictures: Worker::new(ctx, textures),
            search,
            language,
            source_index: None,
            highlight,
            language_worker: Some(language_worker),
            checkout: None,
            marking: Default::default(),
            hovers,
            active_file,
            query,
            send,
        }
    }
    pub fn next_event(&self) -> Option<Event> {
        self.events.next()
    }
    pub fn event_before(&self, until: Instant) -> Option<Event> {
        self.events.next_before(until)
    }

    pub fn filter(&self, listing: Listing) {
        let id = self.filters.start();
        let task = browser::Task::List(id, Instant::now(), listing);
        let _ = self.filter.send(task);
    }
    pub fn clear_filter(&self) {
        self.filters.cancel();
        let _ = self.filter.send(browser::Task::Clear);
    }
    pub fn stop_scan(&mut self) {
        self.scan.stop();
    }
    pub fn scan(
        &mut self,
        location: crate::location::Location,
        previous: Option<Arc<Snapshot>>,
        preview: scan::Preview,
    ) {
        self.scan.submit(location, previous, preview);
    }
    /// For this computer. Another one checks its own.
    pub fn check_marks(&self, s: Arc<Snapshot>, check: marks::Check) {
        self.background(self.scan.generation.current(), move |cancel| {
            Event::Marks(check.run(&s, cancel))
        })
    }

    /// Whether review marks are still being written, here or over there.
    pub fn keeping_marks(&self) -> bool {
        Arc::strong_count(&self.marking) > 1
    }

    /// Mark files on another computer. What holds then comes back as an event.
    /// Only some of them may be new.
    pub fn mark(
        &self,
        s: Arc<Snapshot>,
        paths: Vec<String>,
        new: Vec<Arc<str>>,
        on: bool,
        read: Option<(String, u64)>,
    ) {
        let (emit, marking) = (self.send.clone(), self.marking.clone());
        thread::spawn(move || {
            let _marking = marking;
            if let Err(e) = ssh::mark(&s, paths, on, read, &|| false) {
                let e = format!("Review marks not saved · {e:#}");
                emit(None, Event::NotMarked(s, new, on, e));
            }
        });
    }

    /// Take review marks along into the commits that hold the same changes,
    /// wherever the reader goes in the meantime.
    pub fn follow_marks(
        &self,
        marks: marks::Marks,
        location: crate::location::Location,
        root: PathBuf,
        commits: Vec<history::Commit>,
    ) {
        // Whoever keeps the marks does this over there.
        if host::away(&root) {
            return;
        }
        let (emit, marking) = (self.send.clone(), self.marking.clone());
        thread::spawn(move || {
            let _marking = marking;
            if let Err(e) = marks.follow_all(&marks::dir(), &location, &root, &commits) {
                emit(None, Event::Error(format!("{e:#}")));
            }
        });
    }

    /// Show a file, then decode the images that a step could open next.
    pub fn load(&mut self, r: Request, ahead: Vec<Request>) {
        if r.page.is_none() {
            let file = r.files.live().then(|| browser::Open {
                root: r.files.root().to_owned(),
                file: r.files.root().join(crate::files::relative(&r.path)),
                scanned: r.files.comparison().is_some(),
                at: std::time::SystemTime::now(),
            });
            let _ = self.filter.send(browser::Task::File(file));
        }
        // An image that is being decoded ahead goes on if it's opened now.
        self.cancel_ahead(Some(&r.path));
        let ahead = ahead
            .into_iter()
            .map(|r| {
                let work = Generation::default();
                let ticket = work.current();
                self.ahead.push((r.path.clone(), work));
                (ticket, r)
            })
            .collect();
        self.read(Some(r), ahead);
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
        self.active_file.cancel();
        self.cancel_ahead(None);
        self.load.take();
        let _ = self.language.send(Language::Shutdown);
        if let Some(worker) = self.language_worker.take() {
            let _ = worker.join();
        }
        self.pictures.shutdown();
        if let Some(worker) = self.loader.take() {
            let _ = worker.join();
        }
    }
    pub fn cancel_hover(&self) {
        self.hovers.cancel();
    }
    fn next_file(&mut self) -> Ticket {
        self.source_index = None;
        self.active_file.start()
    }
    fn cancel_ahead(&mut self, except: Option<&str>) {
        self.ahead.retain(|(path, work)| {
            let keep = except == Some(path);
            if !keep {
                work.cancel();
            }
            keep
        });
    }
    fn read(&mut self, request: Option<Request>, ahead: Vec<(Ticket, Request)>) {
        let ticket = self.next_file();
        if let Some(load) = &self.load {
            let _ = load.send(reader::Job {
                ticket,
                request,
                ahead,
            });
        }
    }
    pub fn invalidate_file(&mut self) {
        self.cancel_ahead(None);
        self.read(None, vec![]);
        self.cancel_hover();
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
        if t.start_coloring(language) {
            let _ = self
                .highlight
                .send((self.active_file.current(), t.clone(), language));
        }
    }
    pub fn changed(&self, root: PathBuf, changes: Changes) {
        self.cancel_hover();
        let _ = self.language.send(Language::Changed(root, changes));
    }
    pub fn prepare(&self, files: Files, path: PathBuf, syntax: Syntax) {
        let _ = self.language.send(Language::Prepare(
            self.active_file.current(),
            files,
            path,
            syntax,
        ));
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
        let _ = self.language.send(Language::Schema(
            self.active_file.current(),
            files,
            path,
            sources,
            request,
        ));
    }
    /// Asks how much code of a project may do, and changes it first if it should.
    pub fn levels(&self, project: PathBuf, change: Option<crate::levels::Change>) {
        if change.is_some() {
            // What runs may have been allowed more than it is now.
            let _ = self.language.send(Language::Reset);
        }
        let emit = self.send.clone();
        thread::spawn(move || {
            let state = answer(|| match host::away(&project) {
                true => ssh::levels(&project, change, &|| false),
                false => crate::levels::ask(&project, change),
            });
            emit(None, Event::Levels(project, state));
        });
    }

    pub fn hover(&self, files: Files, pos: Position) {
        let id = self.hovers.start();
        let _ = self.language.send(Language::Hover(id, files, pos));
    }
    pub fn find_link(&self, origin: links::Origin, candidates: Candidates) {
        self.background(self.hovers.start(), move |stale| {
            Event::Link(candidates.resolve(&origin, stale))
        });
    }
    pub fn open_link(&self, origin: links::Origin, candidates: Candidates) {
        self.lookup(
            |link| Event::Open(link.ok().flatten()),
            move |stale| Ok(candidates.resolve(&origin, stale)),
        );
    }
    pub fn hand_off(
        &self,
        name: String,
        open: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    ) {
        self.background(self.scan.generation.current(), move |_| {
            let e = open().err()?;
            Some(Event::Error(format!("Could not open {name} · {e:#}")))
        });
    }
    pub fn cancel(&self) {
        self.cancel_hover();
        self.query.cancel();
    }
    pub fn search(&self, s: Files, q: Query) {
        let id = self.query.start();
        let _ = self.search.send((id, s, q));
    }
    pub fn outline(
        &self,
        source: Option<(Files, PathBuf)>,
        language: Syntax,
        text: Arc<Text>,
        base: bool,
    ) {
        let id = self.query.start();
        let _ = self
            .language
            .send(Language::Outline(id, source, language, text, base));
    }
    pub fn navigate(&self, s: Files, pos: Position, target: Target) {
        let id = self.query.start();
        let _ = self.language.send(Language::Navigate(id, s, pos, target));
    }
    pub fn follow(
        &self,
        root: PathBuf,
        comparison: Option<Arc<Snapshot>>,
        places: Vec<(search::Hit, usize)>,
    ) {
        let event = |found| match found {
            Ok(found) => Event::Followed(found),
            Err(e) => Event::Results(Err(e), Origin::References),
        };
        self.lookup(event, move |cancel| {
            if host::away(&root) {
                let files = comparison.map_or(Files::Folder(root), Files::Comparison);
                return ssh::again(&files, places, cancel);
            }
            let comparison = comparison.as_deref();
            Ok(search::follow::follow(&root, comparison, &places, cancel))
        });
    }
    /// Something the reader waits for, so it always gets an answer.
    fn lookup<T: 'static>(
        &self,
        event: fn(Result<T, String>) -> Event,
        task: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> anyhow::Result<T> + Send + 'static,
    ) {
        self.background(self.query.start(), move |stale| {
            event(answer(|| task(stale)))
        });
    }

    // Always runs, since it may be something the user asked the desktop to do.
    // Only the result is dropped when nobody waits for it any more.
    fn background<E: Into<Option<Event>>>(
        &self,
        ticket: Ticket,
        task: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> E + Send + 'static,
    ) {
        let emit = self.send.clone();
        thread::spawn(move || {
            if let Some(event) = task(&|| ticket.stale()).into() {
                emit(Some(&ticket), event);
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
        self.lookup(Event::Prepared, move |cancel| {
            anyhow::ensure!(
                !host::away(&repo),
                "Checking out over SSH isn’t possible yet"
            );
            Plan::prepare(repo, goal, known, update, cancel).map(Arc::new)
        });
    }

    pub fn apply_checkout(&mut self, plan: Arc<Plan>, dest: Destination) {
        let send = self.send.clone();
        // Once confirmed a checkout owns its result, independent of a
        // cancellable search. Shutdown waits for Git to finish.
        self.checkout = Some(thread::spawn(move || {
            send(None, Event::CheckedOut(answer(|| plan.apply(&dest))));
        }));
    }

    pub fn check_server(&self, remote: remote::Remote, previous: Option<remote::Resolved>) {
        self.background(self.scan.generation.current(), move |stale| {
            let review = previous.as_ref().and_then(|r| r.review.as_ref());
            Event::ServerTip(answer(|| remote.resolve(review, stale)))
        });
    }

    pub fn remotes(&self, root: PathBuf) {
        self.lookup(Event::Remotes, move |cancel| {
            if host::away(&root) {
                return ssh::remotes(&root, cancel);
            }
            remote::remotes(&root)
        });
    }
    pub fn listing(&self, project: remote::Project, page: remote::Page, number: usize) {
        self.lookup(Event::Listing, move |stale| {
            project.list(page, number, stale)
        });
    }
    pub fn log(
        &self,
        location: crate::location::Location,
        snapshot: Arc<Snapshot>,
        request: &history::Request,
        limit: usize,
        deepen: bool,
    ) {
        let request = request.clone();
        self.lookup(Event::Log, move |stale| {
            if host::away(&snapshot.root) {
                return ssh::log(&snapshot, request, limit, stale);
            }
            let limit = limit.max(history::INITIAL);
            if deepen {
                request.deepen(&snapshot, stale)?;
            }
            let page = history::load(&snapshot, request, limit, stale)?;
            let reviewed = marks::reviewed(&marks::dir(), &location, &page.rows);
            Ok((page, reviewed))
        });
    }
    pub fn revisions(&self, root: PathBuf, cmp: Compare, pick: Pick) {
        self.lookup(Event::Revisions, move |cancel| {
            if host::away(&root) {
                return ssh::revisions(&root, &cmp, pick, cancel);
            }
            History::load(&root, &cmp, pick.range(), cancel)
        });
    }
    pub fn check_range(&self, root: PathBuf, cmp: Compare, pick: Pick) {
        self.lookup(Event::Range, move |cancel| {
            if host::away(&root) {
                return ssh::check(&root, cmp, pick, cancel);
            }
            Choice::check(&root, cmp, pick)
        });
    }
    pub fn desktop(&self, action: crate::desktop::Desktop, root: PathBuf, path: PathBuf) {
        self.background(self.scan.generation.current(), move |_| {
            match action.run(&root, &path) {
                Ok(message) => message.map(Event::Message),
                Err(e) => {
                    let (label, path) = (action.label(), path.display());
                    Some(Event::Error(format!("{label} · {path} · {e:#}")))
                }
            }
        });
    }
    pub fn folder(&self, request: Folder) {
        let event = |event: Result<_, _>| event.unwrap_or_else(|e| Event::Folder(Err(e)));
        self.lookup(event, move |_| {
            let opened = match request {
                Folder::Choose(start) => {
                    return choose(start, |d| d.set_title("Open folder").pick_folder());
                }
                Folder::ChooseFile(start) => {
                    return choose(start, |d| d.set_title("Open file").pick_file());
                }
                Folder::Open(name) => name.open()?,
                Folder::Dropped(paths) => open::dropped(paths)?,
                Folder::Exact(name) => name.folder()?,
                Folder::Worktree(root) => (crate::location::Location::worktree(root), None),
                Folder::Around(file, line, column) => open::around(&file, line, column)?,
            };
            Ok(Event::Folder(Ok(Some(opened))))
        });
    }
    pub fn project_branches(&self, roots: std::collections::BTreeSet<PathBuf>) {
        self.lookup(
            |branches| Event::ProjectBranches(branches.unwrap_or_default()),
            move |stale| {
                let (there, here) = roots.into_iter().partition(|root| host::away(root));
                let mut names = git::project_branches(here, stale);
                names.extend(ssh::projects(there, stale));
                Ok(names)
            },
        );
    }

    /// What these commits are called, by the folder of their repository.
    pub fn subjects(&self, commits: std::collections::BTreeMap<PathBuf, Vec<String>>) {
        let emit = self.send.clone();
        thread::spawn(move || {
            for (root, ids) in commits {
                let subjects = if host::away(&root) {
                    ssh::subjects(&root, ids)
                } else {
                    history::subjects(&root, &ids).ok()
                };
                if let Some(subjects) = subjects {
                    emit(None, Event::Subjects(subjects));
                }
            }
        });
    }

    pub fn worktrees(&self, root: PathBuf) {
        let id = self.query.start();
        let emit = self.send.clone();
        thread::spawn(move || {
            let stale = || id.stale();
            if host::away(&root) {
                let list = |list| emit(Some(&id), Event::Worktrees(Ok(list)));
                let summary = |root, status| emit(Some(&id), Event::Summary(root, status));
                if let Err(e) = answer(|| ssh::worktrees(&root, list, summary, &stale)) {
                    emit(Some(&id), Event::Worktrees(Err(e)));
                }
                return;
            }
            let list = answer(|| git::checkouts(&root, &stale));
            let trees = list.as_ref().map(|l| l.trees.clone()).unwrap_or_default();
            emit(Some(&id), Event::Worktrees(list));
            let bases = git::Mainline::read(&root, &stale);
            for tree in trees {
                if stale() {
                    break;
                }
                if let Ok(status) = git::summary(&tree, &bases, &stale) {
                    emit(Some(&id), Event::Summary(tree.root, status));
                }
            }
        });
    }
}
