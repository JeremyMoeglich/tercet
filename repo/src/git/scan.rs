//! Listing the files and changes of a comparison.
use super::{
    Change, Compare, GITLINK, INDEX, Kept, Left, Mainline, Operation, PARENT, Snapshot, diff,
    empty_tree, feed, git, gone, head_ref, line, nul, outlives, paths, raw, ref_label,
    remember_home, resolve, run, use_index, worktree, worktree_index,
};
use crate::files::{git_paths, native};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
    sync::Arc,
};

/// Comparing the contents of more files isn't worth the wait.
pub const COMPARED: usize = 5000;

fn generated(
    cancel: &dyn Fn() -> bool,
    root: &Path,
    right: Option<&str>,
    changes: &mut BTreeMap<String, Change>,
) -> Result<()> {
    let paths = nul(changes
        .iter()
        .filter(|(_, c)| !c.deferred)
        .map(|(p, _)| p.as_str()));
    if paths.is_empty() {
        return Ok(());
    }
    let mut c = git(root);
    c.arg("check-attr");
    if right == Some(INDEX) {
        c.arg("--cached");
    } else if let Some(hash) = right {
        c.arg(format!("--source={hash}"));
    }
    let data = feed(
        c.args(["--stdin", "-z", "linguist-generated", "generated"]),
        paths,
        cancel,
    )?;
    let names = git_paths(&data)?;
    let mut it = names.split_terminator('\0');
    while let (Some(name), Some(_), Some(value)) = (it.next(), it.next(), it.next()) {
        if matches!(value, "set" | "true" | "1")
            && let Some(ch) = changes.get_mut(name)
        {
            ch.deferred = true;
        }
    }
    Ok(())
}

// Git gives up on every file of a batch when it cannot open one of them.
fn readable(root: &Path, path: &str) -> Option<u64> {
    let path = root.join(native(path));
    let info = fs::symlink_metadata(&path).ok()?;
    (!info.is_file() || fs::File::open(path).is_ok()).then_some(info.len())
}

pub(super) struct Diff {
    pub(super) changes: BTreeMap<String, Change>,
    exact: bool,
    bulk: bool,
}

// The comparison and the worktree picker both count what this returns.
pub(super) fn changes(
    root: &Path,
    left: &str,
    right: Option<&str>,
    state: &worktree::Status,
    mut kept: Option<(&mut Kept, Option<&str>)>,
    cancel: &dyn Fn() -> bool,
) -> Result<Diff> {
    let mut temp = None;
    let mut unlisted: Vec<&String> = vec![];
    let mut bulk = false;
    if right.is_none() {
        let (new, unreadable): (Vec<_>, Vec<_>) = if state.new.len() > 4096 {
            bulk = true;
            (vec![], state.new.iter().collect())
        } else {
            state.new.iter().partition(|p| readable(root, p).is_some())
        };
        let (dir, listed) = worktree_index(root, &new, cancel)?;
        unlisted = unreadable;
        if !listed {
            bulk = true;
            unlisted.extend(new);
        }
        temp = Some(dir);
    }
    let list = |exact| {
        let mut cmd = diff(root, left, right, exact, &["--raw"]);
        if let Some(dir) = &temp {
            use_index(&mut cmd, dir);
        }
        raw(&run(&mut cmd, cancel)?, right.is_some())
    };
    let listed = match (&mut kept, &temp) {
        (Some((kept, head)), Some(index)) if !bulk => {
            kept.changes(root, left, *head, state, index, cancel)?
        }
        _ => None,
    };
    let (mut changes, exact) = if let Some(changes) = listed {
        (changes, false)
    } else {
        // Similar files are found by reading them. A partial clone may lack
        // old contents, but it always has their IDs.
        let (changes, exact) = match list(false) {
            Ok(changes) => (changes, false),
            Err(e) if cancel() => return Err(e),
            Err(_) => (list(true)?, true),
        };
        if let Some((kept, _)) = kept {
            kept.full_scan(&changes, exact || bulk);
        }
        (changes, exact)
    };
    for path in unlisted {
        changes
            .entry(path.clone())
            .and_modify(|ch| ch.kind = 'M')
            .or_insert(Change {
                kind: 'A',
                ..Default::default()
            });
    }
    for path in &state.nested {
        changes.entry(path.clone()).or_insert(Change {
            kind: 'A',
            modes: [0, GITLINK],
            nested: true,
            ..Default::default()
        });
    }
    for (path, reason) in &state.unmerged {
        let ch = changes.entry(path.clone()).or_insert_with(|| Change {
            kind: 'U',
            ..Default::default()
        });
        ch.conflict = Some(*reason);
        if left == INDEX {
            ch.kind = 'U';
        }
    }
    Ok(Diff {
        changes,
        exact,
        bulk,
    })
}

pub fn index(root: &Path, compare: &Compare) -> Result<Arc<Snapshot>> {
    scan(root, compare, &mut Kept::default(), &|| false)
}

/// List a comparison. What is kept makes the next scan of the same one faster.
pub fn scan(
    root: &Path,
    compare: &Compare,
    kept: &mut Kept,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<Arc<Snapshot>> {
    ensure!(
        !gone(root) || outlives(root, compare),
        "Not a Git worktree · {}",
        root.display()
    );
    remember_home(root);
    // Git status provides both layers, missing files and untracked paths
    // in a single traversal. Read the tracked names straight from the index.
    std::thread::scope(|scope| {
        let tracked = compare.live().then(|| {
            scope.spawn(|| {
                let listing = run(git(root).args(["ls-files", "-z", "-t", "--cached"]), cancel)?;
                // A sparse checkout keeps index entries for the files it
                // leaves out. Git tags them S.
                let present = |path| root.join(native(path)).symlink_metadata().is_ok();
                anyhow::Ok(
                    git_paths(&listing)?
                        .split_terminator('\0')
                        .filter_map(|row| row.split_once(' '))
                        .filter(|&(tag, path)| tag != "S" || present(path))
                        .map(|(_, path)| path.to_owned())
                        .collect::<Vec<_>>(),
                )
            })
        });
        let large = kept.large;
        let state = compare.live().then(|| {
            scope.spawn(move || {
                // Git reads HEAD on its own. Know which commit that was.
                let head = || large.then(|| head_ref(root)).flatten().map(|(id, _)| id);
                let before = head();
                let state = worktree::status(root, cancel)?;
                anyhow::Ok((state, before.filter(|id| head().as_ref() == Some(id))))
            })
        });
        let operation = if compare.live() || compare.target == INDEX {
            Operation::read(root, cancel)
        } else {
            Operation::default()
        };
        let (head, branch) = {
            // A new repository has a branch name but no commit yet.
            let (id, name) = head_ref(root).unzip();
            let name = operation
                .rebasing
                .clone()
                .or(name)
                .or_else(|| line(root, &["symbolic-ref", "-q", "HEAD"]).ok())
                .filter(|n| n != "HEAD");
            let label = match (&name, &id) {
                (Some(name), _) => ref_label(name).to_owned(),
                (None, Some(id)) => worktree::detached(id),
                (None, None) => String::new(),
            };
            // Two fixed versions have nothing to do with the commit that is
            // checked out. The reader still sees which branch is on disk.
            let fixed = compare.shared() && !compare.automatic();
            (id.filter(|_| !fixed), label)
        };
        let (automatic, left, right) = if compare.automatic() {
            // Resolve the branch once. The fork, diff and list of files all
            // refer to this commit even if the ref moves during the scan.
            let right = (!compare.live())
                .then(|| resolve(root, &compare.target))
                .transpose()?;
            let (base, id) = Mainline::read(root, cancel).resolve(
                root,
                &operation,
                right.as_deref().map(|id| (compare.target.as_str(), id)),
                cancel,
            );
            // With no usable fork, show the selected branch as a snapshot.
            // A live worktree falls back to Uncommitted changes instead.
            let left = match id.or_else(|| right.clone()).or_else(|| head.clone()) {
                Some(id) => id,
                None => {
                    base.view
                        .endpoints(root, false, None, &operation, cancel)?
                        .0
                }
            };
            (Some(base), left, right)
        } else {
            let (left, right) =
                compare.endpoints(root, false, head.as_deref(), &operation, cancel)?;
            (None, left, right)
        };
        let (state, compared) = state
            .map(|s| s.join().unwrap())
            .transpose()?
            .unwrap_or_default();
        let mut files = if right.as_deref() == Some(INDEX) {
            // Stage zero, excluding intent-to-add placeholders and unresolved
            // paths. ls-files lists both even though neither has staged content.
            paths(run(
                git(root).args([
                    "diff",
                    "--cached",
                    "--ita-invisible-in-index",
                    "--no-renames",
                    "--diff-filter=A",
                    "--name-only",
                    "-z",
                    &empty_tree(root)?,
                    "--",
                ]),
                cancel,
            )?)?
        } else if let Some(r) = &right {
            paths(run(
                git(root).args(["ls-tree", "-r", "--name-only", "-z", r]),
                cancel,
            )?)?
        } else {
            [state.new.as_slice(), &state.nested].concat()
        };
        let Diff {
            mut changes,
            exact,
            bulk,
        } = changes(
            root,
            &left,
            right.as_deref(),
            &state,
            Some((kept, compared.as_deref())),
            cancel,
        )?;
        if let Some(tracked) = tracked {
            files.extend(tracked.join().unwrap()?);
            // A staged addition can disappear without producing any diff
            // against the base.
            if !state.missing.is_empty() {
                files.retain(|p| !state.missing.contains(p));
            }
        }
        let commit = right
            .as_deref()
            .filter(|_| compare.base == PARENT)
            .map(|id| crate::history::Commit::read(root, id, cancel))
            .transpose()?;
        ensure!(!cancel(), "Cancelled");
        // The untracked paths and index entries are each already sorted.
        files.sort();
        files.dedup();
        // A whole generated extension can account for almost the entire
        // comparison. Don't pipe those paths through check-attr at all.
        if changes.len() > COMPARED {
            let mut freq = HashMap::new();
            for p in changes.keys() {
                *freq
                    .entry(Path::new(p).extension().unwrap_or_default())
                    .or_insert(0usize) += 1;
            }
            let common: HashSet<_> = freq
                .into_iter()
                .filter(|(_, n)| *n > 1000)
                .map(|(ext, _)| ext.to_owned())
                .collect();
            for (p, c) in &mut changes {
                c.deferred = common.contains(Path::new(p).extension().unwrap_or_default());
            }
        }
        generated(cancel, root, right.as_deref(), &mut changes)?;
        let mut statuses = BTreeMap::new();
        let mut deferred = 0;
        for change in changes.values() {
            *statuses.entry(change.status()).or_default() += 1;
            deferred += usize::from(change.deferred);
        }
        Ok(Arc::new(Snapshot {
            remote: None,
            root: root.into(),
            left: Left::Revision(left),
            right,
            head,
            branch,
            operation: operation.label,
            automatic,
            commit,
            partial: state.partial,
            changes,
            files,
            bulk,
            exact,
            statuses,
            deferred,
            ..Default::default()
        }))
    })
}

/// What changed between two commits, without the rest of a scan.
pub fn touched(
    root: &Path,
    left: &str,
    right: &str,
    cancel: &dyn Fn() -> bool,
) -> Result<Snapshot> {
    let mut c = diff(root, left, Some(right), false, &["--raw"]);
    Ok(Snapshot {
        root: root.into(),
        left: Left::Revision(left.into()),
        right: Some(right.into()),
        changes: raw(&run(&mut c, cancel)?, true)?,
        ..Default::default()
    })
}
