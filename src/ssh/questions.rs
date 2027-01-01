//! Everything that is asked once, from a search to the history of a file.
use super::{
    Asked, Cancel, Connection, HOSTS, connect, connection,
    files::{At, Gone},
    reach, ready, there, unexpected,
};
use crate::{
    claim::Position as Place,
    files::Files,
    git::{Change, Checkouts, Compare, Counts, ProjectBranches, Snapshot},
    history::{Commit, Page, Request},
    host,
    language::Language,
    links::{Candidates, Link, Origin as From, Target},
    location::Location,
    lsp::{self, Position, Uses},
    open::Opened,
    remote,
    revisions::{Choice, History, Pick},
    search::{Hit, LIMIT, News, Options, Origin, paths},
    stdio::messages::{Ask, Item, LISTED, Picker, ROWS, Say},
    symbols::Symbol,
};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// More names than this are only worth another letter.
pub const NAMES: usize = 60;

impl Connection {
    // A file outside the project goes by its full path.
    fn found(&self, mut hits: Vec<Hit>) -> Vec<Hit> {
        for hit in hits.iter_mut().filter(|hit| hit.external) {
            hit.path = self.here(&hit.path).to_string_lossy().into_owned();
        }
        hits
    }
}

fn files_there(files: &Files, cancel: Cancel) -> Result<Arc<Connection>> {
    reach(files.root(), cancel).map(|(connection, _)| connection)
}

/// What was named on a command line or typed as a path.
pub struct Named {
    pub location: Location,
    pub chosen: bool,
    pub file: Option<Place>,
    pub source: Option<remote::Source>,
    pub project: Option<remote::Link>,
}

/// Open something on that computer the way its own command line would. This
/// connects if there is no connection.
pub fn open(host: &str, args: Vec<String>, terminal: bool, cancel: Cancel) -> Result<Named> {
    connect(host, terminal);
    let connection = connection(host, cancel)?;
    match connection.get(Ask::Open { args }, cancel)?.0 {
        Say::Place(place) => Ok(Named {
            location: here(&connection, &place.location),
            chosen: place.chosen,
            file: place.file,
            source: place.source,
            project: place.project,
        }),
        _ => bail!(unexpected()),
    }
}

fn here(connection: &Connection, location: &Location) -> Location {
    location.with_paths(|path| connection.here_path(path))
}

pub fn around(file: &Path, line: Option<usize>, column: usize) -> Result<Opened> {
    let cancel = &|| false;
    let (connection, file) = reach(file, cancel)?;
    match connection
        .get(Ask::Around { file, line, column }, cancel)?
        .0
    {
        Say::Place(place) => Ok((here(&connection, &place.location), place.file)),
        _ => bail!(unexpected()),
    }
}

/// What could come next in a path. Typing one may be the first thing that
/// happens over there, but another letter is no reason to try again.
pub fn list(folder: &Path, cancel: Cancel) -> Result<Vec<Item>> {
    let (host, folder) = host::split(folder).context("This is not on another computer")?;
    let asked = HOSTS.lock().unwrap().contains_key(host);
    if !asked {
        connect(host, false);
    }
    let connection = connection(host, cancel)?;
    let ask = Ask::List {
        folder: folder.into(),
        limit: ROWS,
    };
    let mut asked = connection.ask(ask)?;
    let mut items = vec![];
    let mut next = asked.next(cancel)?.0;
    loop {
        let part = match next {
            Say::List(part) => part,
            Say::Missing => bail!(Gone),
            _ => bail!(unexpected()),
        };
        let end = part.rows.is_empty();
        items.extend(part.rows);
        if end || items.len() >= part.total.min(LISTED) {
            return Ok(items);
        }
        let more = Ask::More {
            of: asked.id,
            from: items.len() as u64,
            count: ROWS,
        };
        next = connection.get(more, cancel)?.0;
    }
}

fn picker(disk: &paths::DiskPaths) -> Result<Picker> {
    let over = disk.comparison.clone().map(Files::Comparison);
    Ok(Picker {
        id: disk.listing.id(),
        over: over.map(|files| At::from(&files).scope()).transpose()?,
    })
}

/// Files by their name, and then what is declared under it.
#[expect(clippy::too_many_arguments)]
pub fn names(
    files: &Files,
    query: &str,
    changes: bool,
    recent: &[String],
    disk: &paths::DiskPaths,
    mut partial: impl FnMut(Vec<Hit>),
    found: impl FnOnce(Vec<Hit>),
    cancel: Cancel,
) -> Result<Vec<Hit>> {
    let connection = files_there(files, cancel)?;
    let mut asked = connection.ask(Ask::Names {
        scope: At::from(files).scope()?,
        query: query.into(),
        changes,
        recent: recent.to_vec(),
        picker: picker(disk)?,
        limit: NAMES,
    })?;
    let mut found = Some(found);
    loop {
        match asked.next(cancel)?.0 {
            Say::Hits { hits, complete, .. } => {
                let hits = connection.found(hits.rows);
                match found.take_if(|_| complete) {
                    Some(found) => found(hits),
                    None => partial(hits),
                }
            }
            Say::Definitions(hits) => return Ok(connection.found(hits)),
            _ => bail!(unexpected()),
        }
    }
}

/// The lines of a text search, and then what each one is in. A list that is
/// longer than this shows ends with one more.
#[expect(clippy::too_many_arguments)]
pub fn search(
    files: &Files,
    query: &str,
    base: bool,
    options: &Options,
    disk: &paths::DiskPaths,
    mut news: impl FnMut(News),
    found: impl FnOnce(Vec<Hit>),
    cancel: Cancel,
) -> Result<Vec<Hit>> {
    let connection = files_there(files, cancel)?;
    let mut asked = connection.ask(Ask::Search {
        scope: At::from(files).scope()?,
        query: query.into(),
        base,
        options: options.clone(),
        picker: picker(disk)?,
        limit: LIMIT + 1,
    })?;
    let mut found = Some(found);
    let mut places = vec![];
    loop {
        match asked.next(cancel)?.0 {
            Say::Hits { hits, complete, .. } => {
                let hits = connection.found(hits.rows);
                match found.take_if(|_| complete) {
                    Some(found) => {
                        places.clone_from(&hits);
                        found(hits);
                    }
                    None => news(News::Hits(hits)),
                }
            }
            Say::Missed(missed) => news(News::Missed(missed)),
            Say::Within(names) => {
                for (hit, within) in places.iter_mut().zip(names) {
                    hit.within = within;
                }
                return Ok(places);
            }
            _ => bail!(unexpected()),
        }
    }
}

type Followed = Vec<Option<(Hit, bool)>>;

pub fn again(files: &Files, places: Vec<(Hit, usize)>, cancel: Cancel) -> Result<Followed> {
    let connection = files_there(files, cancel)?;
    let scope = At::from(files).scope()?;
    match connection.get(Ask::Again { scope, places }, cancel)?.0 {
        Say::Again(found) => Ok(found),
        _ => bail!(unexpected()),
    }
}

pub fn resolve(origin: &From, candidates: &Candidates, cancel: Cancel) -> Result<Option<Link>> {
    let connection = files_there(&origin.files, cancel)?;
    let ask = Ask::Link {
        scope: At::from(&origin.files).scope()?,
        folders: origin.folders.iter().map(|folder| there(folder)).collect(),
        candidates: candidates.clone(),
    };
    let Say::Link(link) = connection.get(ask, cancel)?.0 else {
        bail!(unexpected());
    };
    Ok(link.map(|link| Link {
        span: link.span,
        target: match link.target {
            Target::Folder(folder) => Target::Folder(connection.here_path(&folder)),
            Target::File(hit) => Target::File(connection.found(vec![hit]).remove(0)),
            target => target,
        },
    }))
}

fn position(at: &Position) -> Position {
    Position {
        path: there(&at.path),
        ..at.clone()
    }
}

pub fn prepare(files: &Files, path: &Path, language: Language, cancel: Cancel) -> Result<()> {
    let connection = files_there(files, cancel)?;
    let path = there(path);
    let ask = Ask::Prepare {
        scope: At::from(files).scope()?,
        path: crate::files::display(&path)
            .context("Invalid file path")?
            .into(),
        language,
    };
    connection.get(ask, cancel).map(|_| ())
}

pub fn hover(files: &Files, at: &Position, cancel: Cancel) -> Result<serde_json::Value> {
    let connection = files_there(files, cancel)?;
    let ask = Ask::Hover {
        scope: At::from(files).scope()?,
        at: position(at),
    };
    match connection.get(ask, cancel)?.0 {
        Say::Hover(contents) => Ok(contents),
        _ => bail!(unexpected()),
    }
}

pub enum Places {
    Uses(Uses),
    Hits(Vec<Hit>, Origin),
}

pub fn navigate(
    files: &Files,
    at: &Position,
    target: lsp::Target,
    cancel: Cancel,
) -> Result<Places> {
    let connection = files_there(files, cancel)?;
    let (scope, at, limit) = (At::from(files).scope()?, position(at), LIMIT + 1);
    let ask = match target {
        lsp::Target::Definition => Ask::Definition { scope, at, limit },
        lsp::Target::References => Ask::References { scope, at, limit },
    };
    match connection.get(ask, cancel)?.0 {
        Say::Hits { hits, origin, .. } => Ok(Places::Hits(connection.found(hits.rows), origin)),
        Say::Uses { about, uses } => {
            let about = about.context("Unexpected answer")?;
            Ok(Places::Uses(Uses {
                kind: about.kind,
                members: about.members,
                owner: about.owner,
                limited: about.limited || uses.rows.len() < uses.total,
                items: uses.rows,
            }))
        }
        _ => bail!(unexpected()),
    }
}

pub fn levels(
    project: &Path,
    change: Option<crate::levels::Change>,
    cancel: Cancel,
) -> Result<crate::levels::State> {
    use crate::levels::Change;
    let (connection, project) = reach(project, cancel)?;
    let change = change.map(|change| match change {
        Change::Folder(folder, level) => Change::Folder(there(&folder), level),
        change => change,
    });
    match connection.get(Ask::Levels { project, change }, cancel)?.0 {
        Say::Levels(state) => Ok(state),
        _ => bail!(unexpected()),
    }
}

/// None if only the text can tell, which is here.
pub fn outline(
    files: &Files,
    path: &Path,
    language: Language,
    base: bool,
    cancel: Cancel,
) -> Result<Option<Vec<Symbol>>> {
    let connection = files_there(files, cancel)?;
    let path = there(path);
    let ask = Ask::Outline {
        scope: At::from(files).scope()?,
        path: crate::files::display(&path)
            .context("Invalid file path")?
            .into(),
        language,
        base,
    };
    match connection.get(ask, cancel)?.0 {
        Say::Outline(symbols) => Ok(symbols),
        _ => bail!(unexpected()),
    }
}

pub fn log(
    s: &Arc<Snapshot>,
    request: Request,
    limit: usize,
    cancel: Cancel,
) -> Result<(Page, HashSet<String>)> {
    let files = Files::Comparison(s.clone());
    let ask = Ask::Log {
        scope: At::from(&files).scope()?,
        request,
        limit,
        deepen: false,
    };
    match files_there(&files, cancel)?.get(ask, cancel)?.0 {
        Say::Log { page, reviewed } => Ok((page, reviewed.into_iter().collect())),
        _ => bail!(unexpected()),
    }
}

pub fn mentions(
    s: &Arc<Snapshot>,
    request: Request,
    text: &str,
    cancel: Cancel,
) -> Result<(Vec<Commit>, HashSet<String>)> {
    let files = Files::Comparison(s.clone());
    let ask = Ask::Mentions {
        scope: At::from(&files).scope()?,
        request,
        text: text.into(),
    };
    match files_there(&files, cancel)?.get(ask, cancel)?.0 {
        Say::Commits { rows, reviewed } => Ok((rows, reviewed.into_iter().collect())),
        _ => bail!(unexpected()),
    }
}

pub type Touched = BTreeMap<String, (Change, Option<Counts>)>;

pub fn touched(root: &Path, base: &str, id: &str, cancel: Cancel) -> Result<Touched> {
    let (connection, root) = reach(root, cancel)?;
    let (base, id) = (base.into(), id.into());
    let mut asked = connection.ask(Ask::Commit { root, base, id })?;
    let mut files = Touched::new();
    loop {
        match asked.next(cancel)?.0 {
            Say::Commit(part) => files.extend(part),
            Say::Done => return Ok(files),
            _ => bail!(unexpected()),
        }
    }
}

/// What commits are called, if that takes no new connection.
pub fn subjects(root: &Path, ids: Vec<String>) -> Option<Vec<(String, String)>> {
    let (host, root) = host::split(root)?;
    let root = root.into();
    let answer = ready(host)?.get(Ask::Subjects { root, ids }, &|| false);
    match answer.ok()?.0 {
        Say::Subjects(subjects) => Some(subjects),
        _ => None,
    }
}

/// The same for worktrees.
pub fn projects(roots: BTreeSet<PathBuf>, cancel: Cancel) -> ProjectBranches {
    let mut hosts: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for root in &roots {
        if let Some((host, root)) = host::split(root) {
            hosts.entry(host.into()).or_default().insert(root.into());
        }
    }
    let mut all = ProjectBranches::new();
    for (host, roots) in hosts {
        if let Some(connection) = ready(&host)
            && let Ok((Say::Projects(names), _)) = connection.get(Ask::Projects { roots }, cancel)
        {
            let names = names.into_iter();
            all.extend(names.map(|(root, name)| (connection.here_path(&root), name)));
        }
    }
    all
}

/// The worktrees, and then what is changed in each of them.
pub fn worktrees(
    root: &Path,
    list: impl FnOnce(Checkouts),
    mut summary: impl FnMut(PathBuf, String),
    cancel: Cancel,
) -> Result<()> {
    let (connection, root) = reach(root, cancel)?;
    let mut asked: Asked = connection.ask(Ask::Worktrees { root })?;
    let (Say::Worktrees(mut found), _) = asked.next(cancel)? else {
        bail!(unexpected());
    };
    for tree in &mut found.trees {
        tree.root = connection.here_path(&tree.root);
    }
    list(found);
    while let (Say::Summary { root, text }, _) = asked.next(cancel)? {
        summary(connection.here_path(&root), text);
    }
    Ok(())
}

pub fn revisions(root: &Path, compare: &Compare, pick: Pick, cancel: Cancel) -> Result<History> {
    let (connection, root) = reach(root, cancel)?;
    let ask = Ask::Revisions {
        root,
        compare: compare.clone(),
        pick,
    };
    match connection.get(ask, cancel)?.0 {
        Say::Revisions(history) => Ok(*history),
        _ => bail!(unexpected()),
    }
}

pub fn check(root: &Path, compare: Compare, pick: Pick, cancel: Cancel) -> Result<Choice> {
    let (connection, root) = reach(root, cancel)?;
    let ask = Ask::Check {
        root,
        compare,
        pick,
    };
    match connection.get(ask, cancel)?.0 {
        Say::Choice(choice) => Ok(choice),
        _ => bail!(unexpected()),
    }
}

pub fn remotes(root: &Path, cancel: Cancel) -> Result<Vec<(String, remote::Link)>> {
    let (connection, root) = reach(root, cancel)?;
    match connection.get(Ask::Remotes { root }, cancel)?.0 {
        Say::Remotes(remotes) => Ok(remotes),
        _ => bail!(unexpected()),
    }
}

pub fn patch(
    s: &Arc<Snapshot>,
    path: &str,
    hunk: Option<(usize, usize)>,
    cancel: Cancel,
) -> Result<Vec<u8>> {
    let files = Files::Comparison(s.clone());
    let ask = Ask::Patch {
        scope: At::from(&files).scope()?,
        path: path.into(),
        hunk,
    };
    match files_there(&files, cancel)?.get(ask, cancel)? {
        (Say::Patch, patch) => Ok(patch),
        _ => bail!(unexpected()),
    }
}
