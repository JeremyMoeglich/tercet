//! Short-lived, read-only views of Git history. Resolve paths on the side
//! that was actually opened, including the original path of a renamed line.
use crate::git::{self, Compare, Snapshot};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    process::{Command, Stdio},
};

pub const LIMIT: usize = 500;

#[derive(Default, Clone)]
pub enum Request {
    #[default]
    Range,
    Snapshot,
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
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub id: String,
    pub base: String,
    pub parent_count: usize,
    pub author: String,
    pub date: String,
    pub subject: String,
    pub body: String,
    pub path: Option<String>,
    pub line: Option<usize>,
}

impl Commit {
    pub fn comparison(&self) -> Compare {
        Compare::commit(self.id.clone())
    }

    pub fn matches(&self, query: &str) -> bool {
        query.split_whitespace().all(|word| {
            [
                &self.id,
                &self.author,
                &self.subject,
                &self.date,
                &self.body,
            ]
            .iter()
            .any(|s| s.to_lowercase().contains(word))
                || self
                    .path
                    .as_ref()
                    .is_some_and(|p| p.to_lowercase().contains(word))
        })
    }
}

fn capture(command: &mut Command, cancel: &impl Fn() -> bool) -> Result<String> {
    git::stream(command, cancel, |out| {
        let mut bytes = vec![];
        const MAX: u64 = 16 << 20;
        out.take(MAX + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX, "Git history exceeds 16 MiB");
        Ok((String::from_utf8_lossy(&bytes).into_owned(), false))
    })
}

fn path_on_side<'a>(s: &'a Snapshot, path: &'a str, base: bool) -> &'a str {
    let Some(change) = s.changes.get(path) else {
        return path;
    };
    if let Some(old) = &change.old
        && (base
            || (matches!(s.right.as_deref(), None | Some(git::INDEX))
                && git::size(&s.root, Some("HEAD"), path).is_err()))
    {
        old
    } else {
        path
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
    let current = path;
    let path = path_on_side(s, path, base);
    if rev.is_none() && git::size(&s.root, Some("HEAD"), path).is_err() {
        bail!("This file has no committed version yet");
    }
    c.args(["-c", "core.quotePath=false", "blame"]);
    let mut blob = None;
    if source == Some(git::INDEX) {
        let name = if base { path } else { current };
        let mut reader = git::git(&s.root)
            .args(["cat-file", "blob", &format!("{}:{name}", git::INDEX)])
            .stdout(Stdio::piped())
            .spawn()?;
        c.arg("--contents=-").stdin(reader.stdout.take().unwrap());
        blob = Some(reader);
    } else if rev.is_none() && path != current {
        c.arg(format!("--contents=./{current}"));
    }
    c.args(["--line-porcelain", "-L", &format!("{num},{num}")])
        .args(rev)
        .args(["--", path]);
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
    let filename = data
        .lines()
        .find_map(|s| s.strip_prefix("filename "))
        .unwrap_or(path);
    let path = if filename.starts_with('"') {
        serde_json::from_str(filename).context("Could not decode original path")?
    } else {
        filename.to_owned()
    };
    Ok((id.into(), path, original))
}

pub fn load(s: &Snapshot, request: Request, cancel: impl Fn() -> bool) -> Result<Page> {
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
        "--format=%H%x00%P%x00%an%x00%as%x00%s%x00%b",
    ]);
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
        Request::Snapshot => {
            let target = s.right.as_deref().context("No snapshot selected")?;
            command.arg(format!("-{LIMIT}")).args([target, "--"]);
        }
        Request::Range => {
            let target = s
                .right
                .as_deref()
                .filter(|r| *r != git::INDEX)
                .unwrap_or("HEAD");
            if s.left == git::INDEX || (target == "HEAD" && git::resolve(&s.root, "HEAD").is_err())
            {
                return Ok(Page::default());
            }
            command.arg(format!("-{LIMIT}")).arg(target);
            if s.left != git::empty_tree(&s.root)? {
                command.arg(format!("^{}", s.left));
            }
            command.arg("--");
        }
        Request::File(path, base) => {
            let rev = s
                .revision(base)
                .filter(|r| *r != git::INDEX)
                .unwrap_or("HEAD");
            if rev == "HEAD" && git::resolve(&s.root, rev).is_err() {
                return Ok(Page::default());
            }
            let name = path_on_side(s, &path, base);
            command
                .arg(format!("-{LIMIT}"))
                .args(["--follow", "--name-status", rev, "--", name]);
            file = Some(name.to_string());
        }
    }
    let log = capture(&mut command, &cancel)?;
    let mut fields = log.split_terminator('\0').peekable();
    let mut result = Page::default();
    while let Some(id) = fields.next() {
        let mut field = || fields.next().context("Incomplete Git log record");
        let parents = field()?;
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
            author: field()?.into(),
            date: field()?.into(),
            subject: field()?.into(),
            body: field()?.trim().into(),
            path: file.clone(),
            line: None,
        };
        if let Some((path, line)) = origin.take() {
            entry.path = Some(path);
            entry.line = Some(line);
        }
        // --follow lists the destination at the rename, then walks the
        // earlier history under its source name. -z preserves tabs and spaces.
        if file.is_some() && fields.peek().is_some_and(|s| s.starts_with('\n')) {
            let status = fields.next().unwrap().trim_start();
            let from = fields.next().context("Missing history path")?;
            let to = if status.starts_with(['R', 'C']) {
                fields.next().context("Missing rename destination")?
            } else {
                from
            };
            entry.path = Some(to.into());
            file = Some(from.into());
        }
        // Every file at the shallow boundary looks newly added to --follow.
        if !shallow || file.is_none() {
            result.rows.push(entry);
        }
    }
    Ok(result)
}
