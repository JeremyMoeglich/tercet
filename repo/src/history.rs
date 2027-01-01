//! Short-lived, read-only views of Git history. Resolve paths on the side
//! that was actually opened, including the original path of a renamed line.
use crate::{
    files::{git_paths, native},
    git::{self, Snapshot},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, SystemTime},
};

pub const INITIAL: usize = 500;
const ARRIVED: usize = 100;

/// In local time, which Git knows. Within a week, the weekday says more than
/// the date.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Date {
    pub full: String,
    recent: Option<String>,
}

impl Date {
    pub(crate) const FORMAT: &str = "--date=format-local:%Y-%m-%d %H:%M/%w/%s";

    pub(crate) fn read(field: &str) -> Self {
        let mut parts = field.split('/');
        let full = parts.next().unwrap_or_default();
        let mut number = || parts.next()?.parse::<u64>().ok();
        let mut recent = || {
            let day = *["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].get(number()? as usize)?;
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(number()?);
            let age = SystemTime::now().duration_since(time).ok()?;
            let (_, clock) = full.split_once(' ')?;
            (age < Duration::from_hours(6 * 24)).then(|| format!("{day} {clock}"))
        };
        Self {
            recent: recent(),
            full: full.into(),
        }
    }

    pub fn short(&self) -> &str {
        self.recent.as_ref().unwrap_or(&self.full)
    }
}

/// Whoever wrote nearly everything in a list. Naming them again on every
/// row says nothing, and leaving them out makes the others stand out.
pub fn usual_author<'a>(authors: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut counts = HashMap::new();
    let mut total = 0;
    for author in authors {
        *counts.entry(author).or_insert(0) += 1;
        total += 1;
    }
    let (author, count) = counts.into_iter().max_by_key(|&(_, n)| n)?;
    (4 * count >= 3 * total).then_some(author)
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub enum Request {
    #[default]
    Range,
    History,
    File(String, bool),
    Line {
        path: String,
        base: bool,
        line: usize,
    },
    Commit(String),
}

impl Request {
    pub fn deepen(&self, s: &Snapshot, cancel: impl Fn() -> bool) -> Result<()> {
        let base = matches!(self, Self::File(_, true) | Self::Line { base: true, .. });
        let preview = s.remote.as_ref().context("No remote preview")?;
        preview.deepen(s.revision(base).context("No preview commit")?, cancel)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Page {
    pub rows: Vec<Commit>,
    pub shallow: bool,
    pub more: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    pub base: String,
    pub parent_count: usize,
    pub author: String,
    pub date: Date,
    pub subject: String,
    pub body: String,
    // The followed file under the name it had here, or every file in
    // which this commit changed the text searched for.
    pub paths: Vec<String>,
    pub line: Option<usize>,
}

impl Commit {
    pub(crate) fn read(root: &Path, id: &str, cancel: &dyn Fn() -> bool) -> Result<Self> {
        let s = Snapshot {
            root: root.into(),
            ..Default::default()
        };
        let page = load(&s, Request::Commit(id.into()), 1, cancel)?;
        page.rows.into_iter().next().context("No such commit")
    }

    /// What the author says below the subject. Who else is credited at the
    /// end says nothing about the change.
    pub fn message(&self) -> &str {
        let mut text = self.body.trim_end();
        loop {
            let (rest, last) = text.rsplit_once('\n').unwrap_or(("", text));
            let credit = last.split(':').next().unwrap_or_default();
            if !credit.eq_ignore_ascii_case("co-authored-by") {
                return text;
            }
            text = rest.trim_end();
        }
    }
}

fn blame(
    s: &Snapshot,
    path: &str,
    base: bool,
    line: usize,
    cancel: &impl Fn() -> bool,
) -> Result<(String, String, usize)> {
    let mut c = git::git(&s.root);
    let num = line + 1;
    let source = s.revision(base);
    let rev = source.filter(|r| *r != git::INDEX);
    let current = s.path_on_side(path, base);
    let path = s
        .history_path(path, base, cancel)?
        .context("This file has no committed version yet")?;
    c.args(["-c", "core.quotePath=true", "blame", "--no-textconv"]);
    let mut staged = None;
    if source == Some(git::INDEX) {
        c.arg("--contents=-");
        staged = Some(git::contents(&s.root, git::INDEX, current)?);
    } else if rev.is_none() && path != current {
        c.arg(native(&format!("--contents=./{current}")));
    }
    c.args(["--line-porcelain", "-L", &format!("{num},{num}")])
        .args(rev)
        .arg("--")
        .arg(native(&path));
    let data = match staged {
        Some(text) => git::feed(&mut c, text, cancel)?,
        None => git::run(&mut c, cancel)?,
    };
    let data = String::from_utf8_lossy(&data);
    let mut fields = data.split_ascii_whitespace();
    let id = fields.next().context("No commit for this line")?;
    ensure!(
        !id.bytes().all(|b| b == b'0'),
        "This line has uncommitted changes"
    );
    let original = fields
        .next()
        .context("Missing original line")?
        .parse::<usize>()?
        .saturating_sub(1);
    let path = if let Some(filename) = data.lines().find_map(|s| s.strip_prefix("filename ")) {
        crate::files::unquote(filename)
            .and_then(|path| crate::files::display(&path).map(|name| name.into_owned()))
            .context("Could not decode original path")?
    } else {
        path
    };
    Ok((id.into(), path, original))
}

impl Snapshot {
    // Use the tip that produced these rows even if a checkout or commit
    // races the history request. Unborn branches have no history yet.
    pub fn history_tip(&self, base: bool) -> Option<&str> {
        self.revision(base)
            .filter(|r| *r != git::INDEX)
            .or(self.head.as_deref())
    }
}

pub fn load(
    s: &Snapshot,
    request: Request,
    limit: usize,
    cancel: impl Fn() -> bool,
) -> Result<Page> {
    read(s, request, limit, &[], cancel)
}

/// What became of the changes since an earlier look.
#[derive(Default, Serialize, Deserialize)]
pub struct Since {
    /// The files that are no longer changed.
    pub left: Vec<String>,
    /// The commits made on top, the latest first and with the files in each.
    pub arrived: Vec<Commit>,
    /// The IDs of those that are gone, also if a rebase makes them again.
    pub undone: Vec<String>,
}

impl Since {
    pub fn read(old: &Snapshot, new: &Snapshot, cancel: impl Fn() -> bool) -> Result<Self> {
        let left = old.changes.keys().filter(|p| !new.changes.contains_key(*p));
        let mut since = Self {
            left: left.cloned().collect(),
            ..Self::default()
        };
        if old.head != new.head {
            since.arrived = arrived(old, new, &cancel)?;
            since.undone = undone(old, new, cancel)?;
        }
        Ok(since)
    }
}

fn undone(old: &Snapshot, new: &Snapshot, cancel: impl Fn() -> bool) -> Result<Vec<String>> {
    let Some(head) = &old.head else {
        return Ok(vec![]);
    };
    let mut command = git::git(&new.root);
    command
        .args(["rev-list", &format!("-{ARRIVED}"), head, "--not"])
        .args(&new.head);
    // Those on a branch are still there after switching to another.
    if old.branch != new.branch {
        command.arg("--branches");
    }
    command.arg("--");
    let ids = git::run(&mut command, cancel)?;
    Ok(std::str::from_utf8(&ids)?.lines().map(Into::into).collect())
}

// An amended commit counts, but only on the same branch.
fn arrived(old: &Snapshot, new: &Snapshot, cancel: impl Fn() -> bool) -> Result<Vec<Commit>> {
    let range = Snapshot {
        root: new.root.clone(),
        left: git::Left::Revision(match &old.head {
            Some(head) => head.clone(),
            None => git::empty_tree(&new.root)?,
        }),
        right: new.head.clone(),
        ..Default::default()
    };
    let files = ["-m", "--first-parent", "--name-status"].map(str::to_owned);
    let rows = read(&range, Request::Range, ARRIVED, &files, cancel)?.rows;
    // Commits that were waiting on another branch weren't made just now.
    let on_top = rows.last().map(|c| &c.base) == old.head.as_ref();
    Ok(if on_top || old.branch == new.branch {
        rows
    } else {
        vec![]
    })
}

// A commit goes by its subject everywhere, so it always has one.
fn subject(text: &str) -> String {
    let subject = Some(text).filter(|s| !s.is_empty());
    subject.unwrap_or("(no subject)").into()
}

/// The subjects of those commits that are still in the repository.
pub fn subjects(root: &Path, ids: &[String]) -> Result<Vec<(String, String)>> {
    let mut command = git::git(root);
    command
        .args([
            "log",
            "--no-walk",
            "--ignore-missing",
            "--no-show-signature",
        ])
        .args(["-z", "--format=%H%n%s"])
        .args(ids)
        .arg("--");
    let log = git::run(&mut command, || false)?;
    let log = String::from_utf8_lossy(&log);
    let rows = log.split('\0').filter_map(|row| row.split_once('\n'));
    Ok(rows.map(|(id, s)| (id.into(), subject(s))).collect())
}

/// The commits that added or removed this text, ignoring case.
pub fn changed_text(
    s: &Snapshot,
    request: Request,
    text: &str,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Commit>> {
    let find = ["--name-status".into(), "-i".into(), format!("-S{text}")];
    Ok(read(s, request, INITIAL, &find, cancel)?.rows)
}

fn read(
    s: &Snapshot,
    request: Request,
    limit: usize,
    // Which files to list with each commit, and which commits.
    files: &[String],
    cancel: impl Fn() -> bool,
) -> Result<Page> {
    let mut command = git::git(&s.root);
    command.args([
        "log",
        "--no-show-signature",
        "--no-ext-diff",
        "--no-textconv",
        "--no-decorate",
        "--no-notes",
        "--no-color",
        "-z",
        Date::FORMAT,
        "--format=%H%x00%P%x00%an%x00%ad%x00%s%x00%b",
    ]);
    command.args(files);
    // One extra entry distinguishes a full page from the end of history.
    // Re-read from the tip on expansion so --follow carries renames across
    // the boundary.
    let count = format!("-{}", limit + 1);
    let mut origin = None;
    let mut file = None;
    match request {
        Request::Line { path, base, line } => {
            let (id, name, line) = blame(s, &path, base, line, &cancel)?;
            command.args(["-1", &id, "--"]);
            origin = Some((name, line));
        }
        Request::Commit(id) => {
            command.args(["-1", &id, "--"]);
        }
        Request::History | Request::Range => {
            let Some(target) = s.history_tip(false) else {
                return Ok(Page::default());
            };
            command.arg(count).arg(target);
            if matches!(request, Request::Range)
                && let Some(left) = s.revision(true)
                && left != git::empty_tree(&s.root)?
            {
                command.arg(format!("^{left}"));
            }
            command.arg("--");
        }
        Request::File(path, base) => {
            let Some(rev) = s.history_tip(base) else {
                return Ok(Page::default());
            };
            let Some(name) = s.history_path(&path, base, &cancel)? else {
                return Ok(Page::default());
            };
            command
                .arg(count)
                .args(["--follow", "--name-status", rev, "--"])
                .arg(native(&name));
            file = Some(name);
        }
    }
    let log = git::run(&mut command, &cancel)?;
    // Commit metadata can be presented lossily. A path must be reversible.
    let mut fields = log
        .split_inclusive(|&b| b == 0)
        .map(|p| p.strip_suffix(b"\0").unwrap_or(p))
        .peekable();
    let string = |field: &[u8]| String::from_utf8_lossy(field).into_owned();
    let mut result = Page::default();
    while let Some(id) = fields.next() {
        let mut field = || fields.next().context("Incomplete Git log record");
        let id = std::str::from_utf8(id)?;
        let parents = std::str::from_utf8(field()?)?;
        let raw;
        let boundary = parents.is_empty();
        let parents = if boundary {
            raw = git::parents(&s.root, id)?;
            raw.as_str()
        } else {
            parents
        };
        let shallow = boundary && !parents.is_empty();
        result.shallow |= shallow;
        if shallow && origin.is_some() {
            // Blame reports the oldest available commit as the author.
            // It need not be the commit that actually wrote this line.
            break;
        }
        let mut entry = Commit {
            id: id.into(),
            base: match parents.split_ascii_whitespace().next() {
                Some(first) => first.into(),
                None => git::empty_tree(&s.root)?,
            },
            parent_count: parents.split_ascii_whitespace().count(),
            author: string(field()?),
            date: Date::read(&string(field()?)),
            subject: subject(&string(field()?)),
            body: String::from_utf8_lossy(field()?).trim().into(),
            paths: vec![],
            line: None,
        };
        if let Some((path, line)) = origin.take() {
            entry.paths.push(path);
            entry.line = Some(line);
        }
        // Names can follow a message. Their status is shorter than the ID of
        // the next commit. --follow lists the destination at a rename, then
        // walks the earlier history under its source name. -z preserves
        // tabs and spaces.
        while let Some(status) = fields.next_if(|s| s.trim_ascii_start().len() < 40) {
            let from = git_paths(fields.next().context("Missing history path")?)?;
            let to = if matches!(status.trim_ascii_start().first(), Some(b'R' | b'C')) {
                git_paths(fields.next().context("Missing rename destination")?)?
            } else {
                from.clone()
            };
            entry.paths.push(to.into_owned());
            if let Some(file) = &mut file {
                *file = from.into_owned();
            }
        }
        if entry.paths.is_empty() {
            entry.paths.extend(file.clone());
        }
        // Every file at the shallow boundary looks newly added.
        if !shallow || (file.is_none() && files.is_empty()) {
            if result.rows.len() == limit {
                result.more = true;
                break;
            }
            result.rows.push(entry);
        }
    }
    Ok(result)
}
