//! Short-lived, read-only views of Git history. Resolve paths on the side
//! that was actually opened, including the original path of a renamed line.
use crate::{
    files::{git_paths, native},
    git::{self, Snapshot},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

pub const INITIAL: usize = 500;

/// In local time, which Git knows. Within a week, the weekday says more than
/// the date.
#[derive(Clone, Debug, Default)]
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

#[derive(Default, Clone)]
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

#[derive(Default)]
pub struct Page {
    pub rows: Vec<Commit>,
    pub shallow: bool,
    pub more: bool,
}

#[derive(Clone, Debug, Default)]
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
    pub fn matches(&self, query: &str) -> bool {
        query.split_whitespace().all(|word| {
            [
                &self.id,
                &self.author,
                &self.subject,
                &self.date.full,
                &self.body,
            ]
            .into_iter()
            .chain(&self.paths)
            .any(|s| s.to_lowercase().contains(word))
        })
    }
}

fn capture(command: &mut Command, cancel: &impl Fn() -> bool) -> Result<String> {
    let bytes = git::read(command, 16 << 20, cancel)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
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
    c.args(["-c", "core.quotePath=true", "blame"]);
    let mut blob = None;
    if source == Some(git::INDEX) {
        let mut reader = git::cat_file(&s.root, "blob", git::INDEX, current)
            .stdout(Stdio::piped())
            .spawn()?;
        c.arg("--contents=-").stdin(reader.stdout.take().unwrap());
        blob = Some(reader);
    } else if rev.is_none() && path != current {
        c.arg(native(&format!("--contents=./{current}")));
    }
    c.args(["--line-porcelain", "-L", &format!("{num},{num}")])
        .args(rev)
        .arg("--")
        .arg(native(&path));
    let result = capture(&mut c, cancel);
    drop(c);
    if let Some(mut blob) = blob {
        let _ = blob.wait();
    }
    let data = result?;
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
    read(s, request, limit, None, cancel)
}

/// The commits that added or removed this text, ignoring case.
pub fn changed_text(
    s: &Snapshot,
    request: Request,
    text: &str,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Commit>> {
    Ok(read(s, request, INITIAL, Some(text), cancel)?.rows)
}

fn read(
    s: &Snapshot,
    request: Request,
    limit: usize,
    text: Option<&str>,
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
    if let Some(text) = text {
        command
            .args(["--name-status", "-i"])
            .arg(format!("-S{text}"));
    }
    // One extra entry distinguishes a full page from the end of history.
    // Re-read from the tip on expansion so --follow carries renames across
    // the boundary. The log still has a single 16 MiB response limit.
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
    let log = git::read(&mut command, 16 << 20, &cancel)?;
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
            subject: string(field()?),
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
        if !shallow || (file.is_none() && text.is_none()) {
            if result.rows.len() == limit {
                result.more = true;
                break;
            }
            result.rows.push(entry);
        }
    }
    Ok(result)
}
