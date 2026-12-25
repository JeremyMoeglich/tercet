//! Asking Git which files differ. Every reader of a comparison, including the
//! export of a patch, has to ask in the same way.
use super::{Change, Conflict, INDEX, feed, git, git_dir, nul};
use crate::files::{git_paths, native};
use crate::scratch::Scratch;
use anyhow::{Context, Result};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

pub(super) fn raw(data: &[u8], has_target: bool) -> Result<BTreeMap<String, Change>> {
    let mut out = BTreeMap::new();
    let names = git_paths(data)?;
    let mut parts = names.split_terminator('\0');
    while let Some(header) = parts.next() {
        let mut fields = header.trim_start_matches(':').splitn(3, ' ');
        let mut mode = || {
            u16::from_str_radix(fields.next().context("Missing file mode")?, 8)
                .context("Invalid file mode")
        };
        let modes = [mode()?, mode()?];
        let (ids, status) = fields
            .next()
            .and_then(|s| s.rsplit_once(' '))
            .context("Missing diff status")?;
        let (before, after) = ids.split_once(' ').context("Missing diff object")?;
        let kind = status.chars().next().context("Empty diff status")?;
        let mut path = parts.next().context("Missing diff path")?;
        let mut old = None;
        if matches!(kind, 'R' | 'C') {
            old = Some(path.to_owned());
            path = parts.next().context("Missing rename path")?;
        }
        let blobs = match kind {
            'A' => after,
            'D' => before,
            _ => ids,
        };
        let change = Change {
            kind,
            old,
            modes,
            blobs: blobs.into(),
            similarity: matches!(kind, 'R' | 'C')
                .then(|| status[1..].parse().ok())
                .flatten(),
            conflict: (kind == 'U').then_some(Conflict::Unresolved),
            deferred: false,
            nested: false,
        };
        let change = if has_target {
            change
        } else {
            change.uncommitted()
        };
        out.insert(path.to_owned(), change);
    }
    Ok(out)
}

// How many deleted and added files Git compares with each other.
pub(super) const RENAMES: usize = 250;

// All diff consumers, including patch export, must use the same pair.
pub(super) fn diff_sides(c: &mut Command, left: &str, right: Option<&str>) {
    if left == INDEX || right == Some(INDEX) {
        c.arg("--ita-invisible-in-index");
    }
    if right == Some(INDEX) {
        c.args(["--cached", left]);
    } else if left != INDEX {
        c.arg(left).args(right);
    }
    c.arg("--");
}

pub(super) fn diff(
    root: &Path,
    left: &str,
    right: Option<&str>,
    exact: bool,
    format: &[&str],
) -> Command {
    let mut c = git(root);
    c.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
        if exact { "-M100%" } else { "-M" },
        &format!("-l{RENAMES}"),
        "--no-abbrev",
    ])
    .args(format);
    diff_sides(&mut c, left, right);
    c
}

pub(super) fn use_index(command: &mut Command, dir: &Scratch) {
    command.env("GIT_INDEX_FILE", dir.path().join("index"));
}

// Even with --no-optional-locks, git diff can refresh the index after
// a file was rewritten with identical contents. Disabling refresh reports
// spurious changes. Let raw, stats and patch reads refresh a private copy.
// Returns whether the new paths could be added to it.
pub(super) fn worktree_index(
    root: &Path,
    new: &[&String],
    cancel: &dyn Fn() -> bool,
) -> Result<(Scratch, bool)> {
    let dir = Scratch::new()?;
    let git_dir = git_dir(root, cancel)?;
    let src = git_dir.join("index");
    let dst = dir.path().join("index");
    if src.try_exists()? {
        // Git rechecks same-size edits as new as the index. A fresh copy
        // timestamp makes those entries look safely older than the index.
        let mut original = fs::File::open(src)?;
        let mut copy = fs::File::create(&dst)?;
        std::io::copy(&mut original, &mut copy)?;
        copy.set_modified(original.metadata()?.modified()?)?;
    }
    // Intent-to-add includes new paths in rename detection without
    // staging their contents.
    if new.is_empty() {
        return Ok((dir, true));
    }
    // Git saves an empty object along with them. Keep it out of the
    // repository, which may also be read-only.
    let shared = fs::read_to_string(git_dir.join("commondir")).unwrap_or_default();
    let objects = dir.path().join("objects");
    fs::create_dir_all(objects.join("info"))?;
    fs::write(
        objects.join("info/alternates"),
        git_dir
            .join(shared.trim_end())
            .join("objects")
            .as_os_str()
            .as_encoded_bytes(),
    )?;
    let mut add = git(root);
    use_index(&mut add, &dir);
    add.env("GIT_OBJECT_DIRECTORY", objects);
    add.args([
        "-c",
        "core.splitIndex=false",
        "add",
        "-N",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ]);
    let added = insist(cancel, || {
        let there = |p: &&str| root.join(native(p)).symlink_metadata().is_ok();
        let paths = nul(new.iter().map(|p| p.as_str()).filter(there));
        feed(&mut add, paths, cancel)
    });
    Ok((dir, added.is_ok()))
}

// Git gives up on every file if one goes away while it is looking.
fn insist<T>(cancel: &dyn Fn() -> bool, mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let mut result = read();
    for _ in 0..3 {
        if result.is_ok() || cancel() {
            break;
        }
        result = read();
    }
    result
}
