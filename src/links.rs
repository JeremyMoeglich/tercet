//! Web links and file paths in text, whether it is on screen or typed into
//! Go to file. Text alone can't tell a path from a fraction, so candidates
//! are generous and only count if a file or folder is there.
use crate::{
    files::{self, Files},
    search::Hit,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    ops::Range,
    path::{Component, Path, PathBuf},
};
use url::Url;

// Longer runs without a break are data.
const REACH: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Target {
    Url(Url),
    File(Hit),
    Folder(PathBuf),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Link {
    pub span: Range<usize>,
    pub target: Target,
}

/// Possible links at one point in a line, the most specific reading first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidates(Vec<(Range<usize>, String)>);

/// Where the text came from, which decides what a path in it can mean.
pub struct Origin {
    pub files: Files,
    /// Folders a relative path can start from, nearest first.
    pub folders: Vec<PathBuf>,
}

/// A name with the line and column that follow it, counted from zero.
type Reading<'a> = (Cow<'a, str>, Option<usize>, usize);

fn web(text: &str) -> Option<Url> {
    Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

// Leave out punctuation around a link. A closing bracket belongs to it only
// if it was opened inside, as in Wikipedia titles or file.ts(12,5).
fn trim(line: &str, mut span: Range<usize>) -> Range<usize> {
    span.start += line[span.clone()].len()
        - line[span.clone()]
            .trim_start_matches(['(', '[', '{', '*', ',', ';'])
            .len();
    loop {
        let text = &line[span.clone()];
        let Some(last) = text.chars().next_back() else {
            return span;
        };
        let open = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            _ => None,
        };
        let extra = match open {
            Some(open) => text.matches(last).count() > text.matches(open).count(),
            None => matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '*'),
        };
        if !extra {
            return span;
        }
        span.end -= last.len_utf8();
    }
}

fn around(line: &str, at: usize, stop: impl Fn(char) -> bool) -> Option<Range<usize>> {
    let start = line[..at].rfind(&stop).map_or(0, |i| {
        i + line[i..].chars().next().map_or(0, char::len_utf8)
    });
    let end = line[at..].find(&stop).map_or(line.len(), |i| at + i);
    (end - start < REACH).then(|| trim(line, start..end))
}

fn boundary(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|')
}

fn separator(c: char) -> bool {
    c == '/' || cfg!(windows) && c == '\\'
}

// A name without a folder needs an extension, and is only considered in
// prose. In code, a.b is far more likely a field.
fn path(text: &str, prose: bool) -> bool {
    if text.contains(separator) {
        return text.chars().any(char::is_alphanumeric);
    }
    let name = text.split([':', '(', '#']).next().unwrap();
    prose
        && name.rsplit_once('.').is_some_and(|(_, ext)| {
            ext.len() <= 16
                && ext.chars().all(char::is_alphanumeric)
                && ext.chars().any(char::is_alphabetic)
        })
}

// The address around the pointer. One cut off by the reach would lead
// somewhere else.
fn address(line: &str, at: usize, whole: bool) -> Option<Range<usize>> {
    let start = ["https://", "http://"]
        .iter()
        .flat_map(|scheme| line.match_indices(scheme))
        .map(|(i, _)| i)
        .filter(|&i| i <= at)
        .max()?;
    let end = line[start..]
        .find(|c| boundary(c) || matches!(c, '{' | '}' | '\\' | '^'))
        .map(|i| start + i)
        .or(whole.then_some(line.len()))?;
    // Stop where the brackets of a Markdown link close around it.
    let mut depth = 0;
    let end = line[start..end]
        .find(|c| {
            depth += i32::from(matches!(c, '(' | '[')) - i32::from(matches!(c, ')' | ']'));
            depth < 0
        })
        .map_or(end, |i| start + i);
    let span = trim(line, start..end);
    (span.contains(&at) && web(&line[span.clone()]).is_some()).then_some(span)
}

/// Every web address in a piece of prose.
pub fn addresses(text: &str) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = vec![];
    for (i, _) in text.match_indices("http") {
        if found.last().is_none_or(|last| last.end <= i)
            && let Some(span) = address(text, i, true)
        {
            found.push(span);
        }
    }
    found
}

pub fn at(line: &str, at: usize, prose: bool) -> Option<Candidates> {
    let from = line.floor_char_boundary(at.saturating_sub(REACH));
    let to = line.floor_char_boundary(at + REACH);
    let at = line.floor_char_boundary(at) - from;
    let whole = to == line.len();
    let line = &line[from..to];
    let place = |span: Range<usize>| span.start + from..span.end + from;
    if let Some(span) = address(line, at, whole) {
        let text = line[span.clone()].to_owned();
        return Some(Candidates(vec![(place(span), text)]));
    }
    let mut list: Vec<(Range<usize>, String)> = vec![];
    let mut add = |span: Range<usize>, number: &str| {
        let mut text = line[span.clone()].to_owned();
        if !span.contains(&at) || !path(&text, prose) {
            return;
        }
        if !number.is_empty() {
            text = format!("{text}:{number}");
        }
        if !list.iter().any(|(_, t)| *t == text) {
            list.push((place(span), text));
        }
    };
    // Quotes can hold a path with spaces. Python names the line after them.
    for quote in ['"', '\'', '`'] {
        if let Some(start) = line[..at].rfind(quote)
            && let Some(end) = line[at..].find(quote).map(|i| at + i)
        {
            let rest = line[end + 1..].strip_prefix(", line ").unwrap_or("");
            add(start + 1..end, digits(rest));
        }
    }
    let bracket =
        |c| boundary(c) || matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '=' | ',' | ';');
    for span in [
        around(line, at, boundary),
        around(line, at, bracket),
        around(line, at, |c| bracket(c) || c == ':'),
    ]
    .into_iter()
    .flatten()
    {
        add(span, "");
    }
    (!list.is_empty()).then_some(Candidates(list))
}

fn digits(text: &str) -> &str {
    let end = text.find(|c: char| !c.is_ascii_digit());
    &text[..end.unwrap_or(text.len())]
}

// The ways to split off a position. The literal name comes first, because
// any of this can be part of a filename.
fn positions(text: &str) -> Vec<Reading<'_>> {
    let number = |s: &str| s.parse::<usize>().ok().map(|n| n.saturating_sub(1));
    let mut list: Vec<Reading> = vec![(text.into(), None, 0)];
    let (mut name, mut line) = (text, None);
    for _ in 0..2 {
        let Some((rest, n)) = name.rsplit_once(':') else {
            break;
        };
        // A range opens at its first line.
        let n = match n.split_once('-') {
            Some((first, last)) if number(last).is_some() => first,
            _ => n,
        };
        let Some(n) = number(n) else { break };
        list.push((rest.into(), Some(n), line.unwrap_or(0)));
        (name, line) = (rest, Some(n));
    }
    if let Some((name, at)) = text.strip_suffix(')').and_then(|t| t.rsplit_once('('))
        // A lone number is more often a copy, such as report(1).
        && (at.contains(',') || name.contains('.'))
    {
        let (line, column) = at.split_once(',').unwrap_or((at, "1"));
        if let (Some(line), Some(column)) = (number(line.trim()), number(column.trim())) {
            list.push((name.into(), Some(line), column));
        }
    }
    if let Some((name, anchor)) = text.rsplit_once('#') {
        let at = anchor.strip_prefix('L').unwrap_or("");
        let line = digits(at);
        let column = at[line.len()..].strip_prefix('C').map_or("", digits);
        list.push((name.into(), number(line), number(column).unwrap_or(0)));
    }
    list
}

/// The ways to read a path with a position, the most literal first.
pub fn readings(text: &str) -> Vec<Reading<'_>> {
    let mut list = positions(text);
    for i in 0..list.len() {
        let (name, line, column) = list[i].clone();
        if name.contains('%')
            && let Ok(decoded) = percent_encoding::percent_decode_str(&name).decode_utf8()
        {
            list.push((decoded.into_owned().into(), line, column));
        }
    }
    for i in 0..list.len() {
        let (name, line, column) = list[i].clone();
        // Git puts these in front of the two sides of a patch.
        if let Some(name) = name.strip_prefix("a/").or(name.strip_prefix("b/")) {
            list.push((name.to_owned().into(), line, column));
        }
        // The address of a file on GitHub or GitLab, after the revision.
        if name.starts_with("https://")
            && let Some((_, name)) = name.split_once("/blob/")
            && let Some((_, name)) = name.split_once('/')
        {
            list.push((name.replace("?plain=1", "").into(), line, column));
        }
    }
    list
}

// The possible paths in a line that an agent or a compiler printed.
fn mentions(text: &str) -> impl Iterator<Item = String> {
    let text = &text[..text.floor_char_boundary(REACH)];
    let word = char::is_alphanumeric;
    text.char_indices()
        .filter(move |&(i, c)| word(c) && !text[..i].ends_with(word))
        .filter_map(|(i, _)| at(text, i, true))
        .flat_map(|found| found.0)
        .map(|(_, text)| text)
}

/// The name to look for if there is no such path from the top of the project.
/// A position sets it apart from the words around it.
pub fn place(text: &str) -> Reading<'_> {
    fn positioned(text: &str) -> Option<Reading<'_>> {
        let mut list = positions(text).into_iter().rev();
        list.find(|(_, line, _)| line.is_some())
    }
    let edge = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '-');
    // The start of a position that is still being typed isn't in the name.
    let text = text.trim_matches(edge).trim_end_matches([':', '(', '#']);
    positioned(text)
        .or_else(|| {
            mentions(text).find_map(|text| {
                let (name, line, column) = positioned(&text)?;
                Some((name.into_owned().into(), line, column))
            })
        })
        .unwrap_or((text.into(), None, 0))
}

impl Origin {
    fn find(&self, name: &str, line: Option<usize>, column: usize) -> Option<Target> {
        // Asking Windows about a network path signs in to that server.
        if name.is_empty()
            || name.contains('\0')
            || name.starts_with("//")
            || name.starts_with(r"\\")
        {
            return None;
        }
        let path = match name.strip_prefix("~/") {
            Some(rest) => dirs::home_dir()?.join(rest),
            None => files::unquote(name)?.into_owned(),
        };
        let place = |target| match target {
            Target::File(hit) => Target::File(Hit {
                line,
                column,
                ..hit
            }),
            target => target,
        };
        if path.is_absolute() {
            return self.locate(&path, true).map(place);
        }
        self.folders
            .iter()
            .find_map(|folder| self.locate(&folder.join(&path), false))
            .map(place)
    }

    fn locate(&self, path: &Path, absolute: bool) -> Option<Target> {
        let mut full = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    full.pop();
                }
                Component::CurDir => {}
                part => full.push(part),
            }
        }
        let root = self.files.root();
        let real = crate::open::canonical(&full).ok();
        // A link to a folder is only a way to get there.
        if self.files.live() && full.is_symlink() && full.is_dir() {
            return real.map(Target::Folder);
        }
        // The way to the project, or to a file in it, can lead through a link.
        for path in [Some(&full), real.as_ref()].into_iter().flatten() {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            // A literal backslash takes priority over a displayed byte escape.
            let escaped = relative
                .to_str()
                .filter(|name| files::native(name).to_str().is_none());
            let keys = [files::display(relative), escaped.map(Cow::Borrowed)];
            if let Some(hit) = keys.iter().flatten().find_map(|key| self.listed(key)) {
                return Some(Target::File(hit));
            }
            if let Files::Comparison(s) = &self.files
                && !self.files.live()
                && files::display(relative).is_some_and(|key| s.has_folder(&key))
            {
                return Some(Target::Folder(path.to_owned()));
            }
        }
        // An older revision can't vouch for what the project has on disk.
        if !self.files.live() && !(absolute && !full.starts_with(root)) {
            return None;
        }
        let kind = full.metadata().ok()?;
        if kind.is_dir() {
            return real.map(Target::Folder);
        }
        let key = files::display(&full).filter(|_| kind.is_file())?;
        Some(Target::File(Hit {
            disk: true,
            external: true,
            ..Hit::file(key)
        }))
    }

    fn listed(&self, key: &str) -> Option<Hit> {
        if let Files::Comparison(s) = &self.files
            && let Some(base) = [false, true]
                .into_iter()
                .find(|&base| s.path_key(key, base).is_some())
        {
            return Some(Hit {
                base,
                ..Hit::file(key)
            });
        }
        (self.files.live() && files::listed_file(self.files.root(), key)).then(|| Hit {
            disk: true,
            ..Hit::file(key)
        })
    }

    /// The file a typed or pasted line stands for, or the first one in it.
    /// A name without a folder or position is a search instead.
    pub fn file(&self, text: &str, cancel: impl Fn() -> bool) -> Option<Hit> {
        std::iter::once(text.trim().to_owned())
            .chain(mentions(text))
            .filter(|text| text.contains(['/', '\\', ':', '(', '#']))
            .take_while(|_| !cancel())
            .find_map(|text| {
                readings(&text).iter().find_map(|(name, line, column)| {
                    match self.find(name, *line, *column) {
                        Some(Target::File(hit)) => Some(hit),
                        _ => None,
                    }
                })
            })
    }
}

impl Candidates {
    /// Exactly this path, as in a symbolic link.
    pub fn path(text: &str) -> Self {
        Self(vec![(0..0, text.to_owned())])
    }

    /// The destination of a link in a document, where a leading slash
    /// usually means the top of the project.
    pub fn exact(url: &str) -> Self {
        let inside = url.strip_prefix('/').filter(|rest| !rest.starts_with('/'));
        let list = inside.into_iter().chain([url]);
        Self(list.map(|text| (0..0, text.to_owned())).collect())
    }

    pub fn name(&self) -> &str {
        &self.0[0].1
    }

    pub fn resolve(&self, origin: &Origin, cancel: impl Fn() -> bool) -> Option<Link> {
        if crate::host::away(origin.files.root())
            && !self.0.iter().any(|(_, text)| web(text).is_some())
        {
            return crate::ssh::resolve(origin, self, &cancel).ok().flatten();
        }
        self.0.iter().find_map(|(span, text)| {
            let target = if let Some(url) = web(text) {
                Some(Target::Url(url))
            } else {
                readings(text)
                    .iter()
                    .take_while(|_| !cancel())
                    .find_map(|(name, line, column)| origin.find(name, *line, *column))
            }?;
            Some(Link {
                span: span.clone(),
                target,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::Snapshot;
    use anyhow::Result;
    use std::{fs, sync::Arc};

    // The part of the text between the bars holds the pointer.
    fn point(text: &str) -> (String, usize) {
        (text.replacen('|', "", 1), text.find('|').unwrap())
    }

    #[test]
    fn web_links_end_with_the_address() {
        let url = |text| {
            let (line, i) = point(text);
            at(&line, i, true)
                .and_then(|c| web(c.name()))
                .map(String::from)
        };
        for (text, expected) in [
            ("see https://a.dev/x|/y?q=1#z.", "https://a.dev/x/y?q=1#z"),
            ("[docs](https://a.dev/|b), next", "https://a.dev/b"),
            ("(https://a.dev/|w_(x))", "https://a.dev/w_(x)"),
            (r#"<a href="http://a.dev/|b">"#, "http://a.dev/b"),
            (r#""https://a.dev/|b\n""#, "https://a.dev/b"),
        ] {
            assert_eq!(url(text).as_deref(), Some(expected), "{text}");
        }
        assert_eq!(url("https://a.dev/b then| this"), None);
        assert_eq!(url("javascript://a.dev/|b"), None);
        assert_eq!(url(&format!("https://a.dev/|{}", "x".repeat(9000))), None);
    }

    #[test]
    fn paths_are_links_only_if_something_is_there() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("project");
        for name in [
            "app/src/main.rs",
            "app/[id]/a b.ts",
            "docs/guide.md",
            "top.txt",
        ] {
            fs::create_dir_all(root.join(name).parent().unwrap())?;
            fs::write(root.join(name), "")?;
        }
        fs::write(dir.path().join("outside.log"), "")?;
        let origin = |files| Origin {
            files,
            folders: vec![root.join("app/src"), root.join("app"), root.clone()],
        };
        let folder = || origin(Files::Folder(root.clone()));
        let place = |hit: Hit| match hit.line {
            _ if hit.external => "outside".into(),
            Some(n) => format!("{}:{}:{}", hit.path, n + 1, hit.column + 1),
            None => hit.path,
        };
        let find = |text: &str, prose| {
            let (line, i) = point(text);
            let link = at(&line, i, prose)?.resolve(&folder(), || false)?;
            Some(match link.target {
                Target::File(hit) => place(hit),
                Target::Folder(path) => format!("{}/", path.file_name()?.display()),
                Target::Url(url) => url.into(),
            })
        };
        for (text, expected) in [
            // Relative to this file, a parent folder and the project.
            ("mod ma|in.rs", "app/src/main.rs"),
            ("  --> src/ma|in.rs:12:5", "app/src/main.rs:12:5"),
            ("at docs/gu|ide.md.", "docs/guide.md"),
            ("app/src/main.rs(3,|7): error", "app/src/main.rs:3:7"),
            (
                r#"File "app/src/ma|in.rs", line 9, in f"#,
                "app/src/main.rs:9:1",
            ),
            ("[g](../../docs/gu|ide.md#L4-L6)", "docs/guide.md:4:1"),
            ("out=docs/gu|ide.md", "docs/guide.md"),
            ("\"app/[id]/a |b.ts\"", "app/[id]/a b.ts"),
            ("(app/[id]/a%20|b.ts)", "app/[id]/a b.ts"),
            ("in do|cs/ now", "docs/"),
            ("../../../out|side.log", "outside"),
        ] {
            assert_eq!(find(text, true).as_deref(), Some(expected), "{text}");
        }
        assert_eq!(find("and|/or", true), None);
        assert_eq!(find("//app/src|/main.rs", true), None);
        // In code this reads a field. A folder makes it a path again.
        assert_eq!(find("top.t|xt", false), None);
        assert!(find("./top.t|xt", false).is_some());
        let (line, i) = point("../../../out|side.log");
        let old = Files::Comparison(Arc::new(Snapshot {
            root: root.clone(),
            right: Some("HEAD".into()),
            ..Default::default()
        }));
        let old = at(&line, i, true).unwrap().resolve(&origin(old), || false);
        assert!(old.is_none());

        // Go to file reads the same places, alone or in a pasted line.
        let origin = Origin {
            folders: vec![root.clone()],
            ..folder()
        };
        let outside = dir.path().join("outside.log:3");
        for (text, expected) in [
            ("app/src/main.rs#L12-L20", "app/src/main.rs:12:1"),
            ("app/src/main.rs#L12C5-L20C10", "app/src/main.rs:12:5"),
            (" `app/src/main.rs(3,7)` ", "app/src/main.rs:3:7"),
            ("b/app/src/main.rs", "app/src/main.rs"),
            ("app/[id]/a b.ts:4", "app/[id]/a b.ts:4:1"),
            (
                "app/src/main.rs(3,7): error TS1: No.",
                "app/src/main.rs:3:7",
            ),
            (" --> app/src/main.rs:12:5", "app/src/main.rs:12:5"),
            ("- [g](docs/guide.md#L4): 1/2", "docs/guide.md:4:1"),
            (
                r#"File "app/src/main.rs", line 9, in f"#,
                "app/src/main.rs:9:1",
            ),
            (
                "https://github.com/o/r/blob/main/docs/guide.md?plain=1#L4",
                "docs/guide.md:4:1",
            ),
            (
                "https://github.com/o/r/blob/main/app/%5Bid%5D/a%20b.ts#L4",
                "app/[id]/a b.ts:4:1",
            ),
            (outside.to_str().unwrap(), "outside"),
        ] {
            let found = origin.file(text, || false).map(place);
            assert_eq!(found.as_deref(), Some(expected), "{text}");
        }
        // These name a folder or could be any of several files.
        for text in ["docs/", "top.txt", "a/c", "src/main.rs"] {
            assert!(origin.file(text, || false).is_none(), "{text}");
        }
        for (text, expected) in [
            ("main.rs:12:5", ("main.rs", Some(11), 4)),
            ("`main.rs`", ("main.rs", None, 0)),
            ("main.rs:", ("main.rs", None, 0)),
            ("--> src/main.rs:12:5", ("src/main.rs", Some(11), 4)),
            ("at f (main.ts:12:5)", ("main.ts", Some(11), 4)),
            ("report(1)", ("report(1)", None, 0)),
            ("main.cpp(12)", ("main.cpp", Some(11), 0)),
            ("#L12", ("", Some(11), 0)),
        ] {
            let (name, line, column) = super::place(text);
            assert_eq!((name.as_ref(), line, column), expected, "{text}");
        }
        Ok(())
    }
}
