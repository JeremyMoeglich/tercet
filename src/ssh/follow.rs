//! Hears what changes over there and tells it like a scan or a watch here.
use super::{Asked, Cancel, Connection, connect, location_there, reach, unexpected};
use crate::{
    git::{Left, Snapshot},
    host,
    jobs::{Event, Issue},
    location::Location,
    overlap::Findings,
    stdio::messages::{Ask, Compared, NAMED, Say, Scan},
    tree::{Expansion, Found},
    watch::Changes,
};
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

// Files that move while you read are worse than waiting a moment for their
// order, which follows the first scan.
const PATIENCE: Duration = Duration::from_millis(400);

/// Connects and follows a comparison until that fails or nobody wants it any
/// more. The snapshot is the last one that is known here.
pub fn follow(
    location: &Location,
    mut known: Option<Arc<Snapshot>>,
    hear: &mut dyn FnMut(Event),
    cancel: Cancel,
) -> Result<()> {
    let host = location.host().context("This is not on another computer")?;
    let connection = connect(host, false, cancel)?;
    let mut asked = connection.ask(Ask::Follow {
        location: location_there(location),
        marks: true,
    })?;
    let mut last: Option<Arc<Snapshot>> = None;
    let mut next = None;
    loop {
        let say = match next.take() {
            Some(say) => say,
            None => asked.next(cancel)?.0,
        };
        match say {
            Say::Scan(mut scan) => {
                let since = std::mem::take(&mut scan.since);
                let changes = match scan.touched.take() {
                    Some(paths) if last.is_some() => {
                        let paths = paths.iter().map(|path| (connection.here(path), false));
                        Changes::Paths(paths.collect())
                    }
                    _ => Changes::All,
                };
                let s = snapshot(*scan, asked.id, last.as_deref(), &connection);
                let old = known.replace(s.clone());
                let tree_changed = old
                    .as_ref()
                    .is_none_or(|old| old.files != s.files || old.changes != s.changes);
                let mut found = None;
                if old.is_none() {
                    match asked.within(PATIENCE)? {
                        Some((Say::Compared { found: result, .. }, _)) => {
                            found = Some(findings(result))
                        }
                        other => next = other.map(|(say, _)| say),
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
            Say::Compared { found, .. } => hear(Event::Compared(findings(found))),
            Say::Settled(issue) => hear(Event::Done(issue.map(|(issue, detail)| {
                let issue = match issue {
                    Issue::Removed(tree) => {
                        Issue::Removed(tree.map(|tree| connection.here_path(&tree)))
                    }
                    issue => issue,
                };
                (issue, detail)
            }))),
            Say::Marks { active, revised } => hear(Event::Reviewed(active, revised)),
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

fn snapshot(
    scan: Scan,
    follow: u64,
    last: Option<&Snapshot>,
    connection: &Connection,
) -> Arc<Snapshot> {
    let mut changes = last.map(|s| s.changes.clone()).unwrap_or_default();
    for (path, change) in scan.changes {
        match change {
            Some(change) => changes.insert(path, change),
            None => changes.remove(&path),
        };
    }
    let unlisted = scan.files > NAMED;
    let files = match scan.names {
        Some(names) => names,
        None if unlisted => vec![],
        None => last.map(|s| s.files.clone()).unwrap_or_default(),
    };
    Arc::new(Snapshot {
        remote: None,
        root: connection.here_path(&scan.root),
        left: match scan.left {
            Left::Folder(folder) => Left::Folder(connection.here_path(&folder)),
            left => left,
        },
        right: scan.right,
        head: scan.head,
        branch: scan.branch,
        operation: scan.operation,
        automatic: scan.automatic,
        commit: scan.commit,
        partial: scan.partial,
        changes,
        files,
        bulk: scan.bulk,
        exact: scan.exact,
        unlisted,
        there: Some((follow, scan.scan)),
        statuses: scan.statuses,
        deferred: scan.deferred,
    })
}

fn findings(found: Result<Compared, String>) -> Result<Findings> {
    let found = found.map_err(anyhow::Error::msg)?;
    let overlaps = found.overlaps.into_iter();
    Ok(Findings {
        stats: found.stats.into_iter().collect(),
        remaining: found.remaining.into_iter().collect(),
        repeats: found.repeats,
        overlaps: overlaps.map(|(path, o)| (path, Arc::new(o))).collect(),
    })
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
    Ignored(Vec<String>),
    Changed(Changes),
}

impl Watch {
    pub fn next(&mut self) -> Result<Option<News>> {
        Ok(match self.0.within(Duration::ZERO)?.map(|(say, _)| say) {
            Some(Say::Ignored(paths)) => Some(News::Ignored(paths)),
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

/// The files in a folder on that disk, and what happens to them from now on.
pub fn tree(root: &Path, query: &str, folds: &Expansion, cancel: Cancel) -> Result<(Found, Watch)> {
    // The reader is looking at this folder, so it is worth connecting for.
    let (host, there) = host::split(root).context("This is not on another computer")?;
    let connection = connect(host, false, cancel)?;
    let mut asked = connection.ask(Ask::Tree {
        root: there.into(),
        query: query.into(),
        folds: folds.clone(),
    })?;
    match asked.next(cancel)?.0 {
        Say::Tree(found) => Ok((found, Watch(asked))),
        _ => bail!(unexpected()),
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
