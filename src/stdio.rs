//! Lets a window on another computer work with the files here. That computer
//! runs `tercet --stdio` over SSH and writes [requests](messages::Ask) to its
//! input. Everything that takes Git or many files happens here, and only what
//! the reader gets to see goes back. This opens no port, and whoever is
//! connected can do what their login allows anyway.
mod files;
mod follow;
mod language;
pub mod messages;
mod paths;
pub mod wire;

#[cfg(test)]
mod tests;

use crate::{
    app::Places,
    checkout::Plan,
    claim::Registry,
    cli, config,
    files::Files,
    git::{self, Compare},
    history, links, marks, open, overlap, remote,
    revisions::{Choice, History},
    scratch,
    search::{
        self, Hit, Origin,
        paths::{DiskPaths, Listing},
    },
    work::caught,
};
use anyhow::{Context, Result, ensure};
use follow::Follow;
use language::Language;
use messages::{
    AHEAD, Ask, Call, Checkout, Hello, PROTOCOL, Part, Picker, Place, ROWS, Reply, Say, Scope,
    WHOLE, parts,
};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use wire::{Receiver, START, Sender};

type Output = Sender<Box<dyn Write + Send>>;

pub fn run() -> Result<()> {
    thread::spawn(scratch::sweep);
    // Any window here is on another display than whoever asks.
    let display = format!("stdio-{}", std::process::id());
    let windows = Registry::open(config::windows(), vec![display]);
    let here = Here {
        marks: marks::dir(),
        windows: windows
            .inspect_err(|e| eprintln!("Could not look for windows · {e:#}"))
            .ok(),
    };
    serve(std::io::stdin().lock(), output()?, here)
}

#[cfg(unix)]
fn output() -> Result<Box<dyn Write + Send>> {
    use std::os::fd::AsFd;
    let out = std::io::stdout().as_fd().try_clone_to_owned()?;
    // Whatever else gets printed must not end up between the messages.
    rustix::stdio::dup2_stdout(std::io::stderr())?;
    Ok(Box::new(std::fs::File::from(out)))
}

#[cfg(windows)]
fn output() -> Result<Box<dyn Write + Send>> {
    use std::os::windows::io::AsHandle;
    let out = std::io::stdout().as_handle().try_clone_to_owned()?;
    Ok(Box::new(std::fs::File::from(out)))
}

/// What this shares with the windows on this computer.
struct Here {
    marks: PathBuf,
    windows: Option<Registry>,
}

/// Answers until the input ends, which is also how a lost connection looks.
fn serve(input: impl Read, mut output: Box<dyn Write + Send>, here: Here) -> Result<()> {
    let hello = Hello {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").into(),
        system: std::env::consts::OS.into(),
        home: dirs::home_dir(),
    };
    writeln!(output, "\n{START}{}", serde_json::to_string(&hello)?)?;
    output.flush()?;
    let server = Server::new(Sender::new(output)?, here);
    let mut input = Receiver::new(input)?;
    let mut work = vec![];
    let result = loop {
        match input.receive::<Call>() {
            Ok(Some((call, body))) => match server.take(call, body) {
                Ok(thread) => work.extend(thread),
                Err(e) => break Err(e),
            },
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
        work.retain(|thread: &thread::JoinHandle<()>| !thread.is_finished());
    };
    // Something that writes, such as a save or a checkout, is still completed.
    server.close();
    for thread in work {
        let _ = thread.join();
    }
    server.language.shutdown();
    result
}

/// The other end of a connection to this computer, for tests.
#[cfg(all(test, unix))]
pub fn answer(
    state: &std::path::Path,
    display: &str,
) -> Result<(std::io::PipeReader, std::io::PipeWriter)> {
    let here = Here {
        marks: state.join("marks"),
        windows: Registry::open(state.join("windows"), vec![display.into()]).ok(),
    };
    let (requests, out) = std::io::pipe()?;
    let (input, answers) = std::io::pipe()?;
    thread::spawn(move || serve(requests, Box::new(answers), here));
    Ok((input, out))
}

struct Server {
    out: Arc<Mutex<Output>>,
    jobs: Mutex<HashMap<u64, Job>>,
    language: Language,
    // What the open picker has read so far.
    listing: Mutex<(u64, Arc<Listing>)>,
    here: Here,
}

/// A request that has no last answer yet.
struct Job {
    stopped: Arc<AtomicBool>,
    way: Arc<Way>,
    working: bool,
    open: Option<Open>,
}

/// The sizes of the parts that are under way to the other end.
#[derive(Default)]
struct Way {
    parts: Mutex<VecDeque<usize>>,
    arrived: Condvar,
}

/// What is kept for later requests that name this one.
#[derive(Clone)]
enum Open {
    Follow(Arc<Follow>),
    Bytes(Arc<crate::pages::Book>),
    Text(Arc<crate::pages::Book>),
    Rows(Rows),
    Checkout(Arc<Plan>),
}

/// Some of the rows of a list, from one on and up to a number of them.
type Rows = Arc<dyn Fn(usize, usize) -> Say + Send + Sync>;

fn rows<T: Clone + Send + Sync + 'static>(
    rows: Vec<T>,
    say: impl Fn(Part<T>) -> Say + Send + Sync + 'static,
) -> Rows {
    Arc::new(move |from, count| {
        let total = rows.len();
        let from = from.min(total);
        let end = from.saturating_add(count).min(total);
        say(Part {
            from,
            total,
            rows: rows[from..end].to_vec(),
        })
    })
}

fn hits(found: Vec<Hit>, origin: Origin) -> Rows {
    rows(found, move |hits| Say::Hits {
        origin,
        hits,
        complete: true,
    })
}

enum Answer {
    Last(Box<Say>, Vec<u8>),
    /// All there is so far has been said.
    Open,
}

impl Answer {
    fn with(say: Say, body: Vec<u8>) -> Self {
        Self::Last(Box::new(say), body)
    }
}

impl From<Say> for Answer {
    fn from(say: Say) -> Self {
        Self::with(say, vec![])
    }
}

/// The request that something is done for.
#[derive(Clone)]
struct Caller {
    server: Arc<Server>,
    id: u64,
    stopped: Arc<AtomicBool>,
    way: Arc<Way>,
}

impl Reply {
    fn new(id: u64, open: bool, say: Say) -> Self {
        Self {
            id,
            open,
            awaited: false,
            say,
        }
    }
}

/// Returns how much it was.
fn send(out: &mut Output, mut reply: Reply, body: &[u8]) -> usize {
    out.send(&reply, body).unwrap_or_else(|e| {
        // Such as a path that JSON can't express. If the connection is gone,
        // the input ends too.
        reply.say = Say::Failed(format!("{e:#}"));
        out.send(&reply, &[]).unwrap_or_default()
    })
}

impl Server {
    fn new(out: Output, here: Here) -> Arc<Self> {
        let out = Arc::new(Mutex::new(out));
        Arc::new(Self {
            language: Language::new(out.clone()),
            out,
            jobs: Default::default(),
            listing: Default::default(),
            here,
        })
    }

    fn take(
        self: &Arc<Self>,
        Call { id, ask }: Call,
        body: Vec<u8>,
    ) -> Result<Option<thread::JoinHandle<()>>> {
        let ask = serde_json::from_str(ask.get());
        match ask {
            Ok(Ask::Cancel) => {
                self.cancel(id);
                return Ok(None);
            }
            Ok(Ask::Go) => {
                let way = (self.jobs.lock().unwrap().get(&id)).map(|job| job.way.clone());
                if let Some(way) = way {
                    way.parts.lock().unwrap().pop_front();
                    way.arrived.notify_all();
                }
                return Ok(None);
            }
            _ => {}
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let way = Arc::new(Way::default());
        let job = Job {
            stopped: stopped.clone(),
            way: way.clone(),
            working: true,
            open: None,
        };
        let used = self.jobs.lock().unwrap().insert(id, job);
        ensure!(used.is_none(), "Request {id} is still open");
        let caller = Caller {
            server: self.clone(),
            id,
            stopped,
            way,
        };
        Ok(Some(thread::spawn(move || {
            let reply = ask
                .context("This version of Tercet can’t do that")
                .and_then(|ask| caught(|| caller.answer(ask, body)).flatten());
            caller.finish(reply);
        })))
    }

    fn cancel(&self, id: u64) {
        let mut jobs = self.jobs.lock().unwrap();
        let Some(job) = jobs.get_mut(&id) else { return };
        job.stopped.store(true, Ordering::Relaxed);
        let way = job.way.clone();
        // Whoever works on it says the last word once they notice.
        let ended = (!job.working).then(|| jobs.remove(&id));
        drop(jobs);
        // Nobody can be about to wait between these two.
        drop(way.parts.lock().unwrap());
        way.arrived.notify_all();
        if let Some(job) = ended {
            let reply = Reply::new(id, false, Say::Cancelled);
            send(&mut self.out.lock().unwrap(), reply, &[]);
            drop(job);
        }
    }

    fn close(&self) {
        let ids: Vec<_> = self.jobs.lock().unwrap().keys().copied().collect();
        for id in ids {
            self.cancel(id);
        }
    }

    fn opened(&self, id: u64) -> Result<Open> {
        let jobs = self.jobs.lock().unwrap();
        let open = jobs.get(&id).and_then(|job| job.open.clone());
        open.context("This is no longer open")
    }

    fn follow(&self, id: u64) -> Result<Arc<Follow>> {
        match self.opened(id)? {
            Open::Follow(follow) => Ok(follow),
            _ => anyhow::bail!("This is not a comparison"),
        }
    }

    fn files(&self, scope: &Scope) -> Result<Files> {
        Ok(match scope {
            Scope::Folder(root) => Files::Folder(root.clone()),
            Scope::Scan { follow, scan } => {
                Files::Comparison(self.follow(*follow)?.scan(*scan)?.snapshot)
            }
        })
    }

    fn disk(&self, picker: &Picker) -> Result<DiskPaths> {
        let over = picker.over.as_ref().map(|scope| self.files(scope));
        let mut listing = self.listing.lock().unwrap();
        if listing.0 != picker.id {
            *listing = (picker.id, Default::default());
        }
        Ok(DiskPaths {
            listing: listing.1.clone(),
            comparison: over
                .transpose()?
                .and_then(|files| files.comparison().cloned()),
        })
    }
}

impl Caller {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// Something that isn't the last answer.
    fn say(&self, say: Say) {
        self.tell(say, &[]);
    }

    fn tell(&self, say: Say, body: &[u8]) {
        let mut out = self.server.out.lock().unwrap();
        // Nothing follows the last answer.
        if !self.stopped() {
            send(&mut out, Reply::new(self.id, true, say), body);
        }
    }

    /// Something long, in parts. Each waits until most of those before it have
    /// arrived. A slow connection would be busy with them for a while, and what
    /// the reader wants meanwhile should get through.
    fn stream(&self, parts: impl IntoIterator<Item = Say>) {
        let mut parts = parts.into_iter().peekable();
        while let Some(say) = parts.next() {
            if parts.peek().is_none() {
                return self.say(say);
            }
            let mut way = self.way.parts.lock().unwrap();
            while way.iter().sum::<usize>() >= AHEAD && !self.stopped() {
                way = self.way.arrived.wait(way).unwrap();
            }
            let mut out = self.server.out.lock().unwrap();
            if self.stopped() {
                return;
            }
            let mut reply = Reply::new(self.id, true, say);
            reply.awaited = true;
            way.push_back(send(&mut out, reply, &[]));
        }
    }

    /// Keep this for later requests, before anything is said about it.
    fn keep(&self, open: Open) {
        if let Some(job) = self.server.jobs.lock().unwrap().get_mut(&self.id) {
            job.open = Some(open);
        }
    }

    fn finish(&self, reply: Result<Answer>) {
        let mut jobs = self.server.jobs.lock().unwrap();
        if matches!(reply, Ok(Answer::Open)) && !self.stopped() {
            if let Some(job) = jobs.get_mut(&self.id) {
                job.working = false;
            }
            return;
        }
        let job = jobs.remove(&self.id);
        drop(jobs);
        let (say, body) = match reply {
            _ if self.stopped() => (Say::Cancelled, vec![]),
            Ok(Answer::Last(say, body)) => (*say, body),
            Ok(Answer::Open) => (Say::Done, vec![]),
            Err(e) => (Say::Failed(format!("{e:#}")), vec![]),
        };
        let reply = Reply::new(self.id, false, say);
        send(&mut self.server.out.lock().unwrap(), reply, &body);
        drop(job);
    }

    /// The first rows of a list. It stays open for the others.
    fn rows<T: Clone + Send + Sync + 'static>(
        &self,
        list: Vec<T>,
        limit: usize,
        say: impl Fn(Part<T>) -> Say + Send + Sync + 'static,
    ) -> Answer {
        self.list(list.len(), limit, rows(list, say))
    }

    fn list(&self, total: usize, limit: usize, rows: Rows) -> Answer {
        let limit = limit.min(ROWS);
        let more = total > limit;
        let first = rows(0, limit);
        if more {
            self.keep(Open::Rows(rows));
        }
        self.after(more, first)
    }

    fn answer(&self, ask: Ask, body: Vec<u8>) -> Result<Answer> {
        let server = &self.server;
        let stopped = || self.stopped();
        Ok(match ask {
            Ask::Cancel | Ask::Go | Ask::Ping => Say::Done.into(),
            Ask::More { of, from, count } => match server.opened(of)? {
                Open::Rows(rows) => rows(from as usize, count.min(ROWS)).into(),
                Open::Bytes(book) => {
                    let body = files::bytes(&book, from, count, &stopped)?;
                    let size = files::size(&book);
                    Answer::with(Say::Bytes { from, size }, body)
                }
                _ => anyhow::bail!("There is no more of this"),
            },

            Ask::Open { args } => {
                let args: Vec<_> = args.into_iter().map(Into::into).collect();
                ensure!(
                    !cli::prints(&args),
                    "This prints something and opens nothing"
                );
                let opening = cli::parse(args)?.context("Nothing to open")?;
                Say::Place(Box::new(Place {
                    location: opening.location,
                    chosen: opening.request.view.is_some(),
                    file: opening.request.file,
                    source: opening.request.source,
                    project: opening.project,
                }))
                .into()
            }
            Ask::Around { file, line, column } => {
                let (location, file) = open::around(&file, line, column)?;
                Say::Place(Box::new(Place {
                    location,
                    chosen: false,
                    file,
                    source: None,
                    project: None,
                }))
                .into()
            }
            Ask::Recent => Say::Recent(Places::load()).into(),
            Ask::Worktrees { root } => {
                let list = git::checkouts(&root, &stopped)?;
                let trees = list.trees.clone();
                self.say(Say::Worktrees(list));
                let bases = git::Mainline::read(&root, &stopped);
                for tree in trees {
                    if stopped() {
                        break;
                    }
                    if let Ok(text) = git::summary(&tree, &bases, &stopped) {
                        let root = tree.root;
                        self.say(Say::Summary { root, text });
                    }
                }
                Say::Done.into()
            }
            Ask::Projects { roots } => Say::Projects(git::project_branches(roots, &stopped)).into(),
            Ask::List { folder, limit } => match files::list(&folder, &stopped) {
                Err(e) if files::absent(&e) => Say::Missing.into(),
                items => self.rows(items?, limit, Say::List),
            },
            Ask::Tree {
                scope,
                query,
                folds,
            } => follow::tree(self, server.files(&scope)?, query, folds)?,

            Ask::Follow { location, marks } => follow::start(self, location, marks)?,
            Ask::Observe { root, folders } => follow::observe(self, root, folders)?,
            Ask::Mark {
                follow,
                scan,
                paths,
                on,
                read,
            } => {
                server
                    .follow(follow)?
                    .mark(scan, paths, on, read, &stopped)?;
                Say::Done.into()
            }

            Ask::Read { file, limit, known } => files::read(self, file, limit, known)?,
            Ask::Download { file } => files::download(self, file)?,
            Ask::Archive {
                scope,
                path,
                members,
                limit,
            } => {
                let files = server.files(&scope)?;
                let (kind, rows) = files::archive(&files, &path, &members, &stopped)?;
                self.rows(rows, limit, move |rows| Say::Archive { kind, rows })
            }
            Ask::Text {
                file,
                encoding,
                count,
            } => files::text(self, file, encoding, count)?,
            Ask::Lines { of, from, count } => {
                let (lines, body) = files::lines(&self.text(of)?, from, count, &stopped)?;
                Answer::with(Say::Lines(lines), body)
            }
            Ask::Find {
                of,
                pattern,
                from,
                limit,
            } => {
                let book = self.text(of)?;
                files::find(&book, &pattern, from, limit, &stopped)?.into()
            }
            Ask::Edits { scope, path, limit } => {
                let edits = files::edits(&server.files(&scope)?, &path, &stopped)?;
                self.rows(edits, limit, Say::Edits)
            }
            Ask::Patch { scope, path, hunk } => {
                let files = server.files(&scope)?;
                let s = files.comparison().context("Nothing to compare")?;
                let mut patch = vec![];
                git::patch::write(s, &path, hunk, &mut patch, stopped)?;
                ensure!(patch.len() <= WHOLE, "The patch is larger than 1 MiB");
                Answer::with(Say::Patch, patch)
            }
            Ask::Converts { root, path } => {
                Say::Converts(git::converts_endings(&root, &path)).into()
            }
            Ask::Save {
                root,
                path,
                version,
                range,
            } => files::save(&root, &path, version, range, body)?,

            Ask::Names {
                scope,
                query,
                changes,
                recent,
                picker,
                limit,
            } => {
                let files = server.files(&scope)?;
                let disk = server.disk(&picker)?;
                let partial = |hits| self.partly(hits, limit);
                let found = search::paths::lookup(
                    &files, &query, changes, &recent, &disk, partial, stopped,
                )?;
                let more = self.found(found, limit);
                let mut found = search::definitions(&files, &query, false, &disk, stopped)?;
                found.truncate(limit.min(ROWS));
                self.after(more, Say::Definitions(found))
            }
            Ask::Search {
                scope,
                query,
                base,
                options,
                picker,
                limit,
            } => {
                let files = server.files(&scope)?;
                let disk = server.disk(&picker)?;
                let news = |news| match news {
                    search::News::Hits(hits) => self.partly(hits, limit),
                    search::News::Missed(missed) => self.say(Say::Missed(missed)),
                };
                let mut found =
                    search::content(&files, &query, base, &options, &disk, news, stopped)?;
                let more = self.found(found.clone(), limit);
                // The names around them are worth no wait.
                let mut within = search::around(&files, &found, stopped);
                for (hit, within) in found.iter_mut().zip(&within) {
                    hit.within.clone_from(within);
                }
                if more {
                    self.keep(Open::Rows(hits(found, Origin::Search)));
                }
                within.truncate(limit.min(ROWS));
                self.after(more, Say::Within(within))
            }
            Ask::Again { scope, places } => {
                let files = server.files(&scope)?;
                let s = files.comparison().map(Arc::as_ref);
                Say::Again(search::follow::follow(files.root(), s, &places, stopped)).into()
            }
            Ask::Link {
                scope,
                folders,
                candidates,
            } => {
                let files = server.files(&scope)?;
                let origin = links::Origin { files, folders };
                Say::Link(candidates.resolve(&origin, stopped)).into()
            }

            Ask::Prepare {
                scope,
                path,
                language,
            } => language::prepare(self, server.files(&scope)?, path, language)?,
            Ask::Hover { scope, at } => language::hover(self, server.files(&scope)?, at)?,
            Ask::Definition { scope, at, limit } => {
                let target = crate::lsp::Target::Definition;
                language::navigate(self, server.files(&scope)?, at, target, limit)?
            }
            Ask::References { scope, at, limit } => {
                let target = crate::lsp::Target::References;
                language::navigate(self, server.files(&scope)?, at, target, limit)?
            }
            Ask::Levels { project, change } => {
                let changed = change.is_some();
                let state = crate::levels::ask(&project, change)?;
                if changed {
                    server.language.clear();
                }
                Say::Levels(state).into()
            }
            Ask::Outline {
                scope,
                path,
                language,
                base,
            } => language::outline(self, server.files(&scope)?, path, language, base)?,

            Ask::Log {
                scope,
                request,
                limit,
                deepen,
            } => {
                let s = self.compared(&scope)?;
                if deepen {
                    request.deepen(&s, stopped)?;
                }
                // Older ones only come one click at a time.
                let page = history::load(&s, request, limit, stopped)?;
                let reviewed = self.reviewed(&scope, &page.rows)?;
                Say::Log { page, reviewed }.into()
            }
            Ask::Mentions {
                scope,
                request,
                text,
            } => {
                let s = self.compared(&scope)?;
                let mut rows = history::changed_text(&s, request, &text, stopped)?;
                rows.truncate(ROWS);
                let reviewed = self.reviewed(&scope, &rows)?;
                Say::Commits { rows, reviewed }.into()
            }
            Ask::Commit { root, base, id } => {
                let s = git::touched(&root, &base, &id, &stopped)?;
                let stats = overlap::count(&s, stopped)?;
                let files = s.changes.iter().map(|(path, change)| {
                    let counts = stats.get(path).copied();
                    (path.clone(), (follow::brief(change), counts))
                });
                self.stream(parts(files.collect()).map(Say::Commit));
                Say::Done.into()
            }
            Ask::Subjects { root, ids } => Say::Subjects(history::subjects(&root, &ids)?).into(),
            Ask::Revisions {
                root,
                compare,
                pick,
            } => {
                let list = History::load(&root, &compare, pick.range(), &stopped)?;
                Say::Revisions(Box::new(list)).into()
            }
            Ask::Check {
                root,
                compare,
                pick,
            } => Say::Choice(Choice::check(&root, compare, pick)?).into(),

            Ask::Remotes { root } => Say::Remotes(remote::remotes(&root)?).into(),
            Ask::Checkout { repo, goal, update } => {
                let known = Places::load().checkouts();
                let plan = Arc::new(Plan::prepare(repo, goal, known, update, stopped)?);
                let choices = Say::Checkout(Box::new(Checkout {
                    resolved: plan.resolved.clone(),
                    choices: plan.choices.clone(),
                    existing: plan.existing_branch().map(Into::into),
                    suggested: plan.suggested_path(),
                }));
                self.keep(Open::Checkout(plan));
                self.say(choices);
                Answer::Open
            }
            Ask::Apply { of, destination } => {
                let Open::Checkout(plan) = server.opened(of)? else {
                    anyhow::bail!("This is not a checkout");
                };
                Say::Place(Box::new(Place {
                    location: plan.apply(&destination)?,
                    chosen: true,
                    file: None,
                    source: None,
                    project: None,
                }))
                .into()
            }
        })
    }

    fn text(&self, id: u64) -> Result<Arc<crate::pages::Book>> {
        match self.server.opened(id)? {
            Open::Text(book) => Ok(book),
            _ => anyhow::bail!("This is not an open text"),
        }
    }

    // The commits with a mark on every file.
    fn reviewed(&self, scope: &Scope, rows: &[history::Commit]) -> Result<BTreeSet<String>> {
        let Scope::Scan { follow, .. } = scope else {
            return Ok(Default::default());
        };
        let follow = self.server.follow(*follow)?;
        let reviewed = marks::reviewed(&self.server.here.marks, follow.location(), rows);
        Ok(reviewed.into_iter().collect())
    }

    // A folder on its own has the history that led to its files.
    fn compared(&self, scope: &Scope) -> Result<Arc<git::Snapshot>> {
        match self.server.files(scope)? {
            Files::Comparison(s) => Ok(s),
            Files::Folder(root) => git::index(&root, &Compare::since("HEAD")),
        }
    }

    // What a slow search has found so far.
    fn partly(&self, mut rows: Vec<Hit>, limit: usize) {
        let total = rows.len();
        rows.truncate(limit.min(ROWS));
        self.say(Say::Hits {
            origin: Origin::Search,
            hits: Part {
                from: 0,
                total,
                rows,
            },
            complete: false,
        });
    }

    // Says the first results. Returns whether there are more to ask for.
    fn found(&self, found: Vec<Hit>, limit: usize) -> bool {
        let limit = limit.min(ROWS);
        let more = found.len() > limit;
        let rows = hits(found, Origin::Search);
        let first = rows(0, limit);
        if more {
            self.keep(Open::Rows(rows));
        }
        self.say(first);
        more
    }

    // The last thing to say, unless more can be asked for.
    fn after(&self, more: bool, say: Say) -> Answer {
        if !more {
            return say.into();
        }
        self.say(say);
        Answer::Open
    }
}
