//! Hears what changes over there and tells it like a scan or a watch here.
use super::{Asked, Cancel, Connection, connection, files::At, location_there, reach, unexpected};
use crate::{
    files::Files,
    git::{Change, Left, Snapshot},
    host,
    jobs::{Event, Issue},
    location::Location,
    overlap::Findings,
    stdio::messages::{Ask, Compared, NAMED, Say, Scan},
    tree::{Expansion, Found, Item},
    watch::Changes,
};
use anyhow::{Context, Result, anyhow, bail};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    mem::take,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

// Files that move while you read are worse than waiting a moment for their
// order, which follows the first scan.
const PATIENCE: Duration = Duration::from_millis(400);

/// Follows a comparison until that fails or nobody wants it any more. The snapshot is the last one that is known here.
pub fn follow(
    location: &Location,
    mut known: Option<Arc<Snapshot>>,
    hear: &mut dyn FnMut(Event),
    cancel: Cancel,
) -> Result<()> {
    let host = location.host().context("This is not on another computer")?;
    let connection = connection(host, cancel)?;
    let mut answers = Answers {
        asked: connection.ask(Ask::Follow {
            location: location_there(location),
            marks: true,
        })?,
        early: VecDeque::new(),
        cancel,
    };
    let mut last: Option<Arc<Snapshot>> = None;
    let mut marks = [BTreeSet::new(), BTreeSet::new()];
    loop {
        match answers.next()? {
            Say::Scan(mut scan) => {
                let since = take(&mut scan.since);
                let mut changes = match scan.touched.take() {
                    Some(paths) if last.is_some() => {
                        let paths = paths.iter().map(|path| (connection.here(path), false));
                        Changes::Paths(paths.collect())
                    }
                    _ => Changes::All,
                };
                let mut arriving = Arriving::new(*scan, last.as_deref());
                let first = known.is_none();
                let mut shown = 0;
                while arriving.coming > 0 {
                    // There is nothing else to look at yet.
                    if first && arriving.changes.len() >= 4 * shown {
                        shown = arriving.changes.len();
                        hear(Event::Snapshot {
                            snapshot: arriving.snapshot(answers.asked.id, &connection),
                            changes: std::mem::replace(&mut changes, Changes::Paths([].into())),
                            tree_changed: true,
                            findings: None,
                            since: Default::default(),
                        });
                    }
                    arriving.add(answers.find(|say| match say {
                        Say::Changes(part) => Ok(part),
                        say => Err(Box::new(say)),
                    })?);
                }
                let s = arriving.snapshot(answers.asked.id, &connection);
                let old = known.replace(s.clone());
                let tree_changed = shown > 0
                    || old.is_none_or(|old| {
                        old.files != s.files
                            || old.changes != s.changes
                            || s.unlisted && old.right != s.right
                    });
                let mut found = None;
                if first && shown == 0 {
                    match answers.asked.within(PATIENCE)?.map(|(say, _)| say) {
                        Some(Say::Compared { found: part, .. }) => {
                            found = Some(answers.findings(part)?);
                        }
                        say => answers.early.extend(say),
                    }
                }
                last = Some(s.clone());
                hear(Event::Snapshot {
                    snapshot: s,
                    changes,
                    tree_changed,
                    findings: found,
                    since,
                });
            }
            Say::Compared { found, .. } => {
                let found = answers.findings(found)?;
                hear(Event::Compared(found));
            }
            Say::Settled(issue) => hear(Event::Done(issue.map(|(issue, detail)| {
                let issue = match issue {
                    Issue::Removed(tree) => {
                        Issue::Removed(tree.map(|tree| connection.here_path(&tree)))
                    }
                    issue => issue,
                };
                (issue, detail)
            }))),
            Say::Marks(part) => {
                for (marks, part) in marks.iter_mut().zip([part.active, part.revised]) {
                    for (path, on) in part {
                        if on {
                            marks.insert(path);
                        } else {
                            marks.remove(&path);
                        }
                    }
                }
                if !part.more {
                    let [active, revised] = marks.clone();
                    hear(Event::Reviewed(active, revised));
                }
            }
            Say::Moved => {
                let name = host::name(host);
                hear(Event::Error(format!(
                    "Opened in a window on {name}, which keeps the review marks now"
                )));
            }
            Say::Fork(fork) => hear(Event::DefaultBranch(fork)),
            Say::Matches(matches) => hear(Event::CheckoutMatches(matches)),
            Say::Failed(e) => hear(Event::Error(e)),
            _ => {}
        }
    }
}

/// What is said about a comparison. Something else can come between the parts
/// of a long list and waits until that is complete.
struct Answers<'a> {
    asked: Asked,
    early: VecDeque<Say>,
    cancel: Cancel<'a>,
}

impl Answers<'_> {
    fn next(&mut self) -> Result<Say> {
        match self.early.pop_front() {
            Some(say) => Ok(say),
            None => Ok(self.asked.next(self.cancel)?.0),
        }
    }

    fn find<T>(&mut self, part: impl Fn(Say) -> Result<T, Box<Say>>) -> Result<T> {
        loop {
            match part(self.asked.next(self.cancel)?.0) {
                Ok(part) => return Ok(part),
                Err(say) => self.early.push_back(*say),
            }
        }
    }

    /// The counts that start with this part. The outer error is a lost
    /// connection.
    fn findings(&mut self, first: Result<Compared, String>) -> Result<Result<Findings>> {
        let mut next = first;
        let mut all = Findings::default();
        loop {
            let part = match next {
                Ok(part) => part,
                Err(e) => return Ok(Err(anyhow!(e))),
            };
            all.stats.extend(part.stats);
            all.remaining.extend(part.remaining);
            if !part.more {
                let overlaps = part.overlaps.into_iter();
                all.overlaps = overlaps.map(|(path, o)| (path, Arc::new(o))).collect();
                all.repeats = part.repeats;
                all.partial = part.partial;
                return Ok(Ok(all));
            }
            next = self.find(|say| match say {
                Say::Compared { found, .. } => Ok(found),
                say => Err(Box::new(say)),
            })?;
        }
    }
}

/// A scan whose changes come in parts.
struct Arriving {
    scan: Scan,
    changes: BTreeMap<String, Change>,
    files: Vec<String>,
    coming: usize,
}

impl Arriving {
    fn new(mut scan: Scan, last: Option<&Snapshot>) -> Self {
        let files = match scan.names.take() {
            Some(names) => names.0,
            None if scan.files > NAMED => vec![],
            None => last.map(|s| s.files.clone()).unwrap_or_default(),
        };
        let part = take(&mut scan.changes);
        let mut arriving = Self {
            changes: last.map(|s| s.changes.clone()).unwrap_or_default(),
            coming: scan.coming + part.len(),
            files,
            scan,
        };
        arriving.add(part);
        arriving
    }

    fn add(&mut self, part: BTreeMap<String, Option<Change>>) {
        self.coming = self.coming.saturating_sub(part.len());
        for (path, change) in part {
            let Some(mut change) = change else {
                self.changes.remove(&path);
                continue;
            };
            if !change.repository() {
                // It isn't what it was in the scan before, whatever else
                // stayed the same.
                change.blobs = self.scan.scan.to_string().into();
            }
            self.changes.insert(path, change);
        }
    }

    fn snapshot(&self, follow: u64, connection: &Connection) -> Arc<Snapshot> {
        let scan = &self.scan;
        Arc::new(Snapshot {
            remote: None,
            root: connection.here_path(&scan.root),
            left: match &scan.left {
                Left::Folder(folder) => Left::Folder(connection.here_path(folder)),
                left => left.clone(),
            },
            right: scan.right.clone(),
            head: scan.head.clone(),
            branch: scan.branch.clone(),
            operation: scan.operation.clone(),
            automatic: scan.automatic.clone(),
            commit: scan.commit.clone(),
            partial: scan.partial.clone(),
            changes: self.changes.clone(),
            coming: self.coming,
            files: self.files.clone(),
            bulk: scan.bulk,
            exact: scan.exact,
            unlisted: scan.files > NAMED,
            there: Some((follow, scan.scan)),
            statuses: scan.statuses.clone(),
            deferred: scan.deferred,
        })
    }
}

/// Mark files as reviewed the way they are in this snapshot. The answer comes
/// to whoever follows it.
pub fn mark(
    s: &Snapshot,
    paths: Vec<String>,
    on: bool,
    read: Option<(String, u64)>,
    cancel: Cancel,
) -> Result<()> {
    let (connection, _) = reach(&s.root, cancel)?;
    let (follow, scan) = s.there.context("Not connected yet")?;
    let ask = Ask::Mark {
        follow,
        scan,
        paths,
        on,
        read,
    };
    connection.get(ask, cancel).map(|_| ())
}

/// Tells about changes on disk until it goes away.
pub struct Watch(Asked);

pub enum News {
    /// Whether there are more of them.
    Ignored(Vec<String>, bool),
    Changed(Changes),
}

impl Watch {
    pub fn next(&mut self) -> Result<Option<News>> {
        Ok(match self.0.within(Duration::ZERO)?.map(|(say, _)| say) {
            Some(Say::Ignored { paths, more }) => Some(News::Ignored(paths, more)),
            Some(Say::Changed(None)) => Some(News::Changed(Changes::All)),
            Some(Say::Changed(Some(paths))) if !paths.is_empty() => {
                Some(News::Changed(self.changes(paths)))
            }
            _ => None,
        })
    }

    fn changes(&self, paths: BTreeMap<String, bool>) -> Changes {
        let paths = paths.into_iter();
        let paths = paths.map(|(path, moved)| (self.0.connection.here(&path), moved));
        Changes::Paths(paths.collect())
    }
}

/// What is in the unfolded folders, and what happens to it from now on if that
/// is on disk.
pub fn tree(
    files: &Files,
    query: &str,
    folds: &Expansion,
    cancel: Cancel,
    partly: &mut dyn FnMut(&[Item]),
) -> Result<(Found, Option<Watch>)> {
    let (connection, _) = reach(files.root(), cancel)?;
    let mut asked = connection.ask(Ask::Tree {
        scope: At::from(files).scope()?,
        query: query.into(),
        folds: folds.clone(),
    })?;
    let mut found = Found::default();
    loop {
        let Say::Tree(part) = asked.next(cancel)?.0 else {
            bail!(unexpected());
        };
        let mut links = part.links;
        let items = part.paths.into_iter().enumerate();
        found.items.extend(items.map(|(i, path)| {
            let name = path.strip_suffix('/');
            Item {
                folder: name.is_some(),
                link: links.remove(&i),
                path: name.unwrap_or(&path).to_owned(),
            }
        }));
        found.warning = part.warning;
        if !part.more {
            let watched = matches!(files, Files::Folder(_));
            return Ok((found, watched.then_some(Watch(asked))));
        }
        if !query.trim().is_empty() {
            partly(&found.items);
        }
    }
}

pub fn watch(root: &Path, folders: impl Iterator<Item = PathBuf>, cancel: Cancel) -> Result<Watch> {
    let (connection, there) = reach(root, cancel)?;
    let folders = folders.filter_map(|folder| {
        let inside = folder.strip_prefix(root).ok()?;
        crate::files::display(inside).map(Into::into)
    });
    let mut asked = connection.ask(Ask::Observe {
        root: there,
        folders: folders.collect(),
    })?;
    asked.next(cancel)?;
    Ok(Watch(asked))
}
