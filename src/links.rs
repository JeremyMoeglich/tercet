//! Web links and file paths in text. Text alone can't tell a path from a
//! fraction, so candidates are generous and only become links if a file or
//! folder is there.
use crate::{
    files::{self, Files},
    search::{Hit, paths},
};
use std::{
    borrow::Cow,
    ops::Range,
    path::{Component, Path, PathBuf},
};
use url::Url;

// Longer runs without a break are data.
const REACH: usize = 4096;

#[derive(Clone, Debug)]
pub enum Target {
    Url(Url),
    File(Hit),
    Folder(PathBuf),
}

#[derive(Clone)]
pub struct Link {
    pub span: Range<usize>,
    pub target: Target,
}

/// Possible links at one point in a line, the most specific reading first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidates(Vec<(Range<usize>, String)>);

/// Where the text came from, which decides what a path in it can mean.
pub struct Origin {
    pub files: Files,
    /// Folders a relative path can start from, nearest first.
    pub folders: Vec<PathBuf>,
    /// The text is current, so files outside the comparison count as well.
    pub live: bool,
}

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

// The ways to read a path with a position, the literal name first.
fn readings(text: &str) -> Vec<(Cow<'_, str>, Option<usize>, usize)> {
    let number = |s: &str| s.trim().parse::<usize>().ok().map(|n| n.saturating_sub(1));
    let mut list: Vec<_> = paths::locations(text)
        .map(|(name, line, column)| (Cow::Borrowed(name), line, column))
        .collect();
    if let Some((name, at)) = text.strip_suffix(')').and_then(|t| t.rsplit_once('(')) {
        let (line, column) = at.split_once(',').unwrap_or((at, "1"));
        if let (Some(line), Some(column)) = (number(line), number(column)) {
            list.push((name.into(), Some(line), column));
        }
    }
    if let Some((name, anchor)) = text.split_once('#') {
        let line = anchor.strip_prefix('L').and_then(|n| number(digits(n)));
        list.push((name.into(), line, 0));
    }
    for i in 0..list.len() {
        let (name, line, column) = &list[i];
        if name.contains('%')
            && let Ok(decoded) = percent_encoding::percent_decode_str(name).decode_utf8()
        {
            let decoded = Cow::Owned(decoded.into_owned());
            list.push((decoded, *line, *column));
        }
    }
    list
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
            None => PathBuf::from(name),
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
            return self.locate(&path).map(place);
        }
        self.folders
            .iter()
            .find_map(|folder| self.locate(&folder.join(&path)))
            .map(place)
    }

    fn locate(&self, path: &Path) -> Option<Target> {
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
        if let Ok(relative) = full.strip_prefix(self.files.root())
            && let Some(key) = files::display(relative)
            && !key.is_empty()
        {
            if let Some(hit) = paths::literal(&self.files, &key, true) {
                return Some(Target::File(hit));
            }
            if self.live && files::listed_file(self.files.root(), &key) {
                return Some(Target::File(Hit {
                    disk: true,
                    ..Hit::file(key)
                }));
            }
        }
        // An older revision can't vouch for what is on disk now.
        let kind = full.metadata().ok().filter(|_| self.live)?;
        if kind.is_dir() {
            return Some(Target::Folder(full));
        }
        let key = files::display(&full).filter(|_| kind.is_file())?;
        Some(Target::File(Hit {
            disk: true,
            external: true,
            ..Hit::file(key)
        }))
    }
}

impl Candidates {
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
    use anyhow::Result;
    use std::fs;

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
        let origin = |live| Origin {
            files: Files::Folder(root.clone()),
            folders: vec![root.join("app/src"), root.join("app"), root.clone()],
            live,
        };
        let find = |text: &str, prose| {
            let (line, i) = point(text);
            let link = at(&line, i, prose)?.resolve(&origin(true), || false)?;
            Some(match link.target {
                Target::File(hit) if hit.external => "outside".into(),
                Target::File(hit) => match hit.line {
                    Some(n) => format!("{}:{}:{}", hit.path, n + 1, hit.column + 1),
                    None => hit.path,
                },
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
        let old = at(&line, i, true)
            .unwrap()
            .resolve(&origin(false), || false);
        assert!(old.is_none());
        Ok(())
    }
}
