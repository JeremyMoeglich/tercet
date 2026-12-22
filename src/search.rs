use crate::{
    document::Mode,
    files::{self, Files, Walk},
    git::{self, Snapshot},
    pages::{ChangedLines, SMALL_FILE, Source},
};
use anyhow::{Context, Result, ensure};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub line: Option<usize>,
    pub column: usize,
    pub preview: String,
    pub mark: std::ops::Range<usize>,
    pub base: bool,
    pub disk: bool,
}
impl Hit {
    pub fn change<'a>(&self, snapshot: Option<&'a Snapshot>) -> Option<&'a git::Change> {
        snapshot.filter(|_| !self.disk)?.changes.get(&self.path)
    }

    pub fn relative(&self) -> std::borrow::Cow<'_, std::path::Path> {
        files::relative(&self.path)
    }

    pub fn path_on_side<'a>(&'a self, snapshot: Option<&'a Snapshot>, base: bool) -> &'a str {
        match snapshot {
            Some(s) if !self.disk => s.path_on_side(&self.path, base),
            _ => &self.path,
        }
    }

    pub fn location(&self, snapshot: Option<&Snapshot>) -> String {
        let path = self.path_on_side(snapshot, self.base);
        match self.line {
            None => path.to_owned(),
            Some(n) if self.column == 0 => format!("{path}:{}", n + 1),
            Some(n) => format!("{path}:{}:{}", n + 1, self.column + 1),
        }
    }

    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            line: None,
            column: 0,
            preview: String::new(),
            mark: 0..0,
            base: false,
            disk: false,
        }
    }
}

// A numeric suffix may be part of a filename. Try the literal name
// before interpreting one or two suffixes as line and column.
fn locations(input: &str) -> impl Iterator<Item = (&str, Option<usize>, usize)> {
    std::iter::successors(Some((input, None, 0)), |(name, line, _)| {
        let (prefix, n) = name.rsplit_once(':')?;
        Some((
            prefix,
            Some(n.parse::<usize>().ok()?.saturating_sub(1)),
            line.unwrap_or(0),
        ))
    })
    .take(3)
}

pub fn location(input: &str) -> (&str, Option<usize>, usize) {
    locations(input).last().unwrap()
}

pub fn fuzzy(query: &str, case: CaseMatching, config: Config) -> impl FnMut(&str) -> Option<u32> {
    let pattern = Pattern::new(query, case, Normalization::Smart, AtomKind::Fuzzy);
    let mut matcher = Matcher::new(config);
    let mut buf = vec![];
    move |text| pattern.score(Utf32Str::new(text, &mut buf), &mut matcher)
}

pub const PATH_LIMIT: usize = 200;

// Keep at most the best 200 paths, even when every file in a large
// dependency tree matches. Empty queries stop at the first page.
fn rank_paths(
    query: &str,
    base: bool,
    disk: bool,
    visit: impl FnOnce(&mut dyn FnMut(&str, Option<&git::Change>) -> bool),
) -> Vec<Hit> {
    let (query, line, column) = location(query);
    let hit = |path| Hit {
        line,
        column,
        base,
        disk,
        ..Hit::file(path)
    };
    if query.is_empty() {
        let mut results = Vec::new();
        visit(&mut |path, _| {
            results.push(hit(path.to_owned()));
            results.len() < PATH_LIMIT
        });
        return results;
    }
    let mut score = fuzzy(query, CaseMatching::Smart, Config::DEFAULT.match_paths());
    let mut rank = |path: &str, changed: bool| {
        // An exact path always wins. For the same filename or stem, lead
        // with the diff before considering how deeply the file is nested.
        if path == query {
            return Some((3, changed, 0));
        }
        let fuzzy = score(path)?;
        let name = path.rsplit('/').next().unwrap();
        let exact = if name.eq_ignore_ascii_case(query) {
            2
        } else if name
            .rsplit_once('.')
            .is_some_and(|(stem, _)| stem.eq_ignore_ascii_case(query))
        {
            1
        } else {
            0
        };
        Some((exact, exact > 0 && changed, fuzzy))
    };
    let mut best = std::collections::BinaryHeap::<(_, usize, String)>::new();
    visit(&mut |path, change| {
        let old = change.and_then(|c| c.old.as_deref()).filter(|p| *p != path);
        if let Some(score) = rank(path, change.is_some()).max(old.and_then(|p| rank(p, true))) {
            let rank = std::cmp::Reverse(score);
            if best.len() < PATH_LIMIT
                || best
                    .peek()
                    .is_some_and(|(r, n, p)| (rank, path.len(), path) < (*r, *n, p.as_str()))
            {
                best.push((rank, path.len(), path.to_owned()));
                if best.len() > PATH_LIMIT {
                    best.pop();
                }
            }
        }
        true
    });
    best.into_sorted_vec()
        .into_iter()
        .map(|(_, _, path)| hit(path))
        .collect()
}

// A changed path is keyed by its name on the right, even when the
// picker is listing an older revision. Apply this to recent files too.
fn change_path<'a>(path: &'a str, change: &'a git::Change, base: bool) -> Option<&'a str> {
    if base {
        (change.kind != 'A').then_some(change.old.as_deref().unwrap_or(path))
    } else {
        Some(path)
    }
}

pub fn files(s: &Snapshot, query: &str, mode: Mode, cancel: impl Fn() -> bool) -> Vec<Hit> {
    let base = mode == Mode::Previous;
    rank_paths(query, base, false, |add| {
        // Lead with the comparison, including deletions and both names
        // of a rename. A previous-only view lists just the original names.
        if mode != Mode::Current {
            for (i, (path, change)) in s.changes.iter().enumerate() {
                if i % 1024 == 0 && cancel() {
                    return;
                }
                if let Some(path) = change_path(path, change, base)
                    && !add(path, Some(change))
                {
                    return;
                }
            }
        }
        // Both sets are sorted, so skip duplicates in one linear pass.
        let mut changed = s.changes.keys().peekable();
        for (i, path) in s.files.iter().enumerate() {
            if i % 1024 == 0 && cancel() {
                break;
            }
            if mode != Mode::Current {
                while changed.next_if(|p| *p < path).is_some() {}
                if changed.next_if_eq(&path).is_some() {
                    continue;
                }
            }
            if !add(path, None) {
                break;
            }
        }
    })
}

// One open file picker can reuse a complete listing between keystrokes.
// NUL separates every possible name without an allocation per path.
pub type DiskNames = std::sync::Arc<std::sync::OnceLock<Box<str>>>;

// Opening Go to file should work even if the root contains only folders.
// Offer shallow files first. Typing a name searches the whole tree.
fn suggestions(
    root: &Path,
    cancel: &impl Fn() -> bool,
    mut add: impl FnMut(&str) -> bool,
) -> Option<String> {
    const FOLDERS: usize = 32;
    let mut folders = vec![String::new()];
    let mut full = false;
    let mut error = None;
    for i in 0..FOLDERS {
        if i == folders.len() || full || cancel() {
            break;
        }
        let prefix = std::mem::take(&mut folders[i]);
        let dir = root.join(files::relative(&prefix));
        let warning = files::walk(&dir, cancel, |name, ty, _| {
            if ty.is_dir() {
                if folders.len() < FOLDERS && !name.starts_with('.') {
                    folders.push(format!("{prefix}{name}/"));
                }
            } else if !add(&format!("{prefix}{name}")) {
                full = true;
                return Walk::Stop;
            }
            Walk::Skip
        });
        error = error.or(warning);
    }
    error
}

pub fn disk_files(
    root: &std::path::Path,
    query: &str,
    names: &DiskNames,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    let mut warning = None;
    let hits = rank_paths(query, false, true, |add| {
        if location(query).0.is_empty() {
            warning = suggestions(root, &cancel, |path| add(path, None));
            return;
        }
        if let Some(list) = names.get() {
            for path in list.split_terminator('\0') {
                if cancel() || !add(path, None) {
                    break;
                }
            }
            return;
        }
        let mut list = Some(String::new());
        warning = files::walk(root, &cancel, |path, ty, _| {
            if ty.is_dir() {
                return Walk::Descend;
            }
            if let Some(buf) = &mut list {
                if buf.len() + path.len() < 8 << 20 {
                    buf.push_str(path);
                    buf.push('\0');
                } else {
                    list = None;
                }
            }
            if add(path, None) {
                Walk::Skip
            } else {
                Walk::Stop
            }
        });
        if let Some(list) = list
            && warning.is_none()
            && !cancel()
        {
            let _ = names.set(list.into_boxed_str());
        }
    });
    if hits.is_empty()
        && let Some(error) = warning
    {
        anyhow::bail!("{error}");
    }
    Ok(hits)
}

fn declaration(word: &str) -> String {
    let w = regex::escape(word);
    format!(
        r"(^|[^[:alnum:]_])(fn|def|func|function|class|type|struct|enum|trait|const|static|interface|let|var|mod|namespace|union|macro_rules!|#define)[[:space:]]+(mut[[:space:]]+)?{w}([^[:alnum:]_]|$)|^[[:space:]]*([[:alnum:]_<>:,*&]+[[:space:]]+)+{w}[[:space:]]*\([^;]*\)[^;]*($|\{{)|^[[:space:]]*{w}[[:space:]]*(:?=|:|\(.*\)[[:space:]]*\{{)"
    )
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Literal,
    Regex,
    Fuzzy,
    Declaration,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    #[default]
    All,
    ChangedFiles,
    ChangedLines,
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub kind: Kind,
    pub case: bool,
    pub word: bool,
    pub area: Area,
    pub folder: String, // root-relative, with a trailing slash when set
}

impl Options {
    pub const WORD: Self = Self {
        kind: Kind::Literal,
        case: true,
        word: true,
        area: Area::All,
        folder: String::new(),
    };
    pub const DEFINITION: Self = Self {
        kind: Kind::Declaration,
        case: true,
        word: false,
        area: Area::All,
        folder: String::new(),
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    #[default]
    Search,
    Definition,
    References,
    Words,
}

pub const LIMIT: usize = 300;

// git grep reports a one-based byte column. Count UTF-16 units while
// skipping long prefixes, then keep just an excerpt around the first hit.
// A minified file can easily have a single multi-megabyte line.
fn excerpt(reader: &mut impl BufRead, byte: usize, hit: &mut Hit) -> io::Result<()> {
    let mut skip = byte.saturating_sub(128);
    while skip > 0 {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = skip.min(bytes.len());
        hit.column += crate::pages::utf16_units(&bytes[..n]);
        reader.consume(n);
        skip -= n;
    }
    let mut bytes = vec![];
    reader.take(1024).read_until(b'\n', &mut bytes)?;
    if bytes.last() != Some(&b'\n') {
        reader.skip_until(b'\n')?;
    }
    let (before, after) = bytes.split_at(byte.min(128).min(bytes.len()));
    let before = &before[before.iter().take_while(|&&b| b & 0xc0 == 0x80).count()..];
    let before = String::from_utf8_lossy(before);
    hit.column += before.encode_utf16().count();
    let start = before.char_indices().rev().nth(24).map_or(0, |(i, _)| i);
    if start > 0 || byte > 128 {
        hit.preview.push('…');
    }
    hit.preview.push_str(before[start..].trim_start());
    hit.mark.start = hit.preview.len();
    hit.preview.push_str(
        String::from_utf8_lossy(after)
            .trim_end_matches(['\n', '\r'])
            .as_ref(),
    );
    hit.preview = hit.preview.replace('\t', " ");
    Ok(())
}

fn number(reader: &mut impl BufRead) -> Result<usize> {
    let mut buf = vec![];
    reader.read_until(0, &mut buf)?;
    buf.pop();
    Ok(std::str::from_utf8(&buf)?
        .parse::<usize>()?
        .saturating_sub(1))
}

fn read_hits(
    out: impl Read,
    historical: bool,
    base: bool,
    mut accept: impl FnMut(&str, usize) -> Result<bool>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let mut r = BufReader::new(out);
    let mut hits = vec![];
    let mut name = vec![];
    while hits.len() < limit {
        name.clear();
        if r.read_until(0, &mut name)? == 0 {
            break;
        }
        name.pop();
        let line = number(&mut r)?;
        let byte = number(&mut r)?;
        let name = files::git_paths(&name)?;
        let path = if historical && let Some((_, file)) = name.split_once(':') {
            file
        } else {
            &name
        };
        if !accept(path, line)? {
            r.skip_until(b'\n')?;
            continue;
        }
        let mut hit = Hit {
            base,
            line: Some(line),
            ..Hit::file(path)
        };
        excerpt(&mut r, byte, &mut hit)?;
        hits.push(hit);
    }
    Ok(hits)
}

fn expression(query: &str, kind: Kind) -> Result<String> {
    Ok(match kind {
        Kind::Literal | Kind::Regex => query.to_owned(),
        Kind::Declaration => declaration(query),
        Kind::Fuzzy => {
            ensure!(query.chars().count() <= 128, "Use a shorter fuzzy pattern");
            query
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| regex::escape(&c.to_string()))
                .collect::<Vec<_>>()
                .join(".*")
        }
    })
}

impl Files {
    fn literal(&self, name: &str, mode: Mode) -> Option<Hit> {
        match self {
            Self::Folder(root) => files::listed_file(root, name).then(|| Hit {
                disk: true,
                ..Hit::file(name)
            }),
            Self::Comparison(s) => Some(Hit {
                base: [false, true].into_iter().find(|&base| {
                    (mode == Mode::Compare || base == (mode == Mode::Previous))
                        && s.path_key(name, base).is_some()
                })?,
                ..Hit::file(name)
            }),
        }
    }

    fn resolve_path(&self, path: &Path, mode: Mode, quoted: bool) -> Result<Option<Hit>> {
        let path = if path.is_absolute() {
            path.strip_prefix(self.root())
                .context("Path is outside this scope")?
        } else {
            path.strip_prefix(".").unwrap_or(path)
        };
        let key = files::display(path).context("Invalid file path")?;
        // A literal backslash takes priority over a displayed byte escape.
        let mut hit = self.literal(&key, mode);
        if !quoted
            && hit.is_none()
            && let Some(name) = path.to_str()
            && files::native(name).to_str().is_none()
        {
            hit = self.literal(name, mode);
        }
        Ok(hit)
    }

    pub fn paths(
        &self,
        query: &str,
        mode: Mode,
        recent: Vec<String>,
        names: &DiskNames,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let path = Path::new(query);
        let quoted = query.starts_with('"');
        let explicit = quoted || path.is_absolute() || path.starts_with(".");
        // On disk an exact match also avoids walking the dependency tree.
        if explicit || query.contains(['/', ':', '\\']) {
            for (name, line, column) in locations(query) {
                let Some(path) = files::unquote(name) else {
                    continue;
                };
                if let Some(hit) = self.resolve_path(&path, mode, quoted)? {
                    return Ok(vec![Hit {
                        line,
                        column,
                        ..hit
                    }]);
                }
            }
            if explicit {
                return Ok(vec![]);
            }
        }
        #[cfg(windows)]
        let query = &query.replace('\\', "/");
        let mut hits = match self {
            Self::Comparison(s) => files(s, query, mode, &cancel),
            Self::Folder(root) => disk_files(root, query, names, &cancel)?,
        };
        if recent.is_empty() || cancel() {
            return Ok(hits);
        }
        let base = mode == Mode::Previous;
        let mut first = vec![];
        for path in recent {
            let name = match self {
                Self::Comparison(s)
                    if mode != Mode::Current
                        && let Some(change) = s.changes.get(&path) =>
                {
                    change_path(&path, change, base)
                }
                Self::Comparison(s) => s
                    .files
                    .binary_search(&path)
                    .is_ok()
                    .then_some(path.as_str()),
                Self::Folder(root) => files::listed_file(root, &path).then_some(path.as_str()),
            };
            if let Some(name) = name {
                first.push(Hit {
                    base,
                    disk: matches!(self, Self::Folder(_)),
                    preview: "Recent".into(),
                    ..Hit::file(name)
                });
            }
        }
        hits.retain(|h| !first.iter().any(|r| r.path == h.path));
        first.extend(hits);
        first.truncate(PATH_LIMIT);
        Ok(first)
    }

    pub fn search(
        &self,
        query: &str,
        base: bool,
        options: &Options,
        cancel: impl Fn() -> bool + Sync,
    ) -> Result<Vec<Hit>> {
        match self {
            Self::Comparison(s) => grep(s, query, base, options, cancel),
            Self::Folder(root) => disk_grep(root, query, options, cancel),
        }
    }
}

pub fn grep(
    s: &Snapshot,
    query: &str,
    base: bool,
    options: &Options,
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    ensure!(query.len() <= 4096, "Search pattern is too long");
    let fuzzy = options.kind == Kind::Fuzzy;
    let limit = if fuzzy { LIMIT * 10 } else { LIMIT };
    let rev = s.revision(base);
    let mut c = git::git(&s.root);
    c.args([
        "grep",
        "--threads=4",
        "--column",
        "-n",
        "-z",
        "-I",
        "--no-color",
        "--no-textconv",
    ]);
    if rev.is_none() {
        c.args(["--untracked", "--exclude-standard"]);
    } else if rev == Some(git::INDEX) {
        c.arg("--cached");
    }
    let commit = rev.filter(|rev| *rev != git::INDEX);
    if !options.case {
        c.arg("-i");
    }
    if options.word {
        c.arg("-w");
    }
    let expr = expression(query, options.kind)?;
    c.arg(if options.kind == Kind::Literal {
        "-F"
    } else {
        "-E"
    })
    .arg("-e")
    .arg(&expr)
    .args(commit)
    .arg("--");

    let mut paths = HashMap::new();
    if options.area != Area::All {
        for (path, ch) in &s.changes {
            if (ch.unmerged && s.indexed()) || ch.kind == if base { 'A' } else { 'D' } {
                continue;
            }
            let name = if base {
                ch.old.as_deref().unwrap_or(path)
            } else {
                path
            };
            if name.starts_with(&options.folder) {
                paths.insert(name, path.as_str());
            }
        }
        if paths.is_empty() {
            return Ok(vec![]);
        }
    }
    // Large path lists are filtered in the stream before the result cap.
    if !paths.is_empty() && paths.keys().map(|p| p.len() + 3).sum::<usize>() < 16000 {
        c.args(paths.keys().map(|name| files::native(name)));
    } else if !options.folder.is_empty() {
        c.arg(files::native(&options.folder));
    }

    let results = git::stream(&mut c, &cancel, true, |out| {
        let mut blobs = None;
        let mut current: Option<(&str, ChangedLines)> = None;
        let accept = |name: &str, line: usize| {
            if options.area == Area::All {
                return Ok(true);
            }
            let Some(&path) = paths.get(name) else {
                return Ok(false);
            };
            if let Some((last, edits)) = &mut current
                && *last == path
            {
                return edits.contains(line, &cancel);
            }
            let change = &s.changes[path];
            if options.area == Area::ChangedFiles || matches!(change.kind, 'A' | 'D') {
                return Ok(true);
            }
            let reader = match &mut blobs {
                Some(reader) => reader,
                None => blobs.insert(git::Objects::new(&s.root)?),
            };
            let mut source = |rev: Option<&str>, file: &str| {
                if let Some(rev) = rev
                    && let Some(data) = reader.read(rev, file, SMALL_FILE)?
                {
                    return Source::bytes(data);
                }
                Source::open(&s.root, rev, file)
            };
            let old = source(Some(&s.left), change.old.as_deref().unwrap_or(path))?;
            let new = source(s.right.as_deref(), path)?;
            let edits = ChangedLines::new(old, new, usize::from(!base))?;
            current.insert((path, edits)).1.contains(line, &cancel)
        };
        let hits = read_hits(out, commit.is_some(), base, accept, limit)?;
        let stop = hits.len() == limit;
        Ok((hits, stop))
    })?;
    Ok(finish(results, query, options, expr))
}

fn finish(mut results: Vec<Hit>, query: &str, options: &Options, expr: String) -> Vec<Hit> {
    if options.kind == Kind::Fuzzy {
        let case = if options.case {
            CaseMatching::Respect
        } else {
            CaseMatching::Ignore
        };
        let mut score = fuzzy(query, case, Config::DEFAULT);
        results.sort_by_cached_key(|hit| std::cmp::Reverse(score(&hit.preview)));
        results.truncate(LIMIT);
    }
    // Git determines membership and the exact start. Its extended regular
    // expressions can differ from Rust's, so the highlight is best effort.
    let pattern = match options.kind {
        Kind::Literal | Kind::Declaration => regex::escape(query),
        Kind::Fuzzy => expr.replace(".*", ".*?"),
        Kind::Regex => expr,
    };
    let pattern = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case)
        .build()
        .ok();
    for hit in &mut results {
        let start = hit.mark.start;
        if let Some(m) = pattern
            .as_ref()
            .and_then(|re| re.find_at(&hit.preview, start))
            && (m.start() == start || options.kind == Kind::Declaration)
        {
            if options.kind == Kind::Declaration {
                hit.column += hit.preview[start..m.start()].encode_utf16().count();
            }
            hit.mark = m.range();
        } else {
            hit.mark.end = hit
                .preview
                .ceil_char_boundary((start + 1).min(hit.preview.len()));
        }
    }
    results
}

struct DiskSearch<'a> {
    re: regex::bytes::Regex,
    folder: &'a str,
    limit: usize,
    cancel: &'a (dyn Fn() -> bool + Sync),
}

impl DiskSearch<'_> {
    fn file(
        &self,
        path: &str,
        file: &Path,
        line: &mut Vec<u8>,
        hits: &mut Vec<Hit>,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(std::fs::File::open(file)?);
        if reader.fill_buf()?.contains(&0) {
            return Ok(());
        }
        for n in 0.. {
            if (self.cancel)() {
                return Ok(());
            }
            line.clear();
            const MAX: u64 = 16 << 20;
            let count = reader.by_ref().take(MAX).read_until(b'\n', line)?;
            if count == 0 {
                break;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            } else if count == MAX as usize {
                // A minified or generated file can contain gigabytes without a newline.
                while !(self.cancel)() {
                    line.clear();
                    let n = reader.by_ref().take(MAX).read_until(b'\n', line)?;
                    if n < MAX as usize || line.ends_with(b"\n") {
                        break;
                    }
                }
                continue;
            }
            if let Some(m) = self.re.find(line) {
                let mut hit = Hit {
                    disk: true,
                    line: Some(n),
                    ..Hit::file(format!("{}{path}", self.folder))
                };
                excerpt(&mut line.as_slice(), m.start(), &mut hit)?;
                hits.push(hit);
                if hits.len() == self.limit {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn scan(&self, files: &[(String, PathBuf)]) -> (Vec<Hit>, Option<String>) {
        let mut line = Vec::new();
        let mut hits = Vec::new();
        let mut error = None;
        for (path, file) in files {
            if hits.len() == self.limit || (self.cancel)() {
                break;
            }
            if let Err(e) = self.file(path, file, &mut line, &mut hits) {
                error.get_or_insert_with(|| format!("{path} · {e}"));
            }
        }
        (hits, error)
    }
}

// A folder search works regardless of the index, ignore rules or the
// selected revisions. Read regular files only and bound each line buffer.
pub fn disk_grep(
    root: &Path,
    query: &str,
    options: &Options,
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    ensure!(query.len() <= 4096, "Search pattern is too long");
    let limit = if options.kind == Kind::Fuzzy {
        LIMIT * 10
    } else {
        LIMIT
    };
    let expr = expression(query, options.kind)?;
    let mut pattern = match options.kind {
        Kind::Literal => regex::escape(query),
        Kind::Fuzzy => expr.replace(".*", ".*?"),
        _ => expr.clone(),
    };
    if options.word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    let re = regex::bytes::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case)
        .build()?;
    let folder = files::relative(&options.folder);
    if !folder.as_os_str().is_empty() {
        ensure!(
            files::entry_type(root, &folder).is_some_and(|ty| ty.is_dir()),
            "Folder no longer available"
        );
    }
    let hits = disk_matches(&root.join(folder), re, &options.folder, limit, cancel)?;
    Ok(finish(hits, query, options, expr))
}

fn disk_matches(
    root: &Path,
    re: regex::bytes::Regex,
    folder: &str,
    limit: usize,
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    let mut hits = Vec::new();
    let mut error = None;
    // A fixed number of small batches may be in flight. Collect them in
    // walk order so worker timing cannot change the top 300 results.
    let stop = AtomicBool::new(false);
    let stopped = || cancel() || stop.load(Ordering::Relaxed);
    let warning = std::thread::scope(|scope| {
        const READERS: usize = 4;
        let mut readers = [(); READERS].map(|_| {
            let (send, input) = mpsc::channel::<Vec<(String, PathBuf)>>();
            let (reply, output) = mpsc::channel();
            let reader = DiskSearch {
                re: re.clone(),
                limit,
                folder,
                cancel: &stopped,
            };
            scope.spawn(move || {
                for files in input {
                    if stopped() || reply.send(reader.scan(&files)).is_err() {
                        break;
                    }
                }
            });
            (send, output, false)
        });
        let mut batch = Vec::new();
        let mut n = 0;
        // Each reader can start on the next batch before we collect its
        // previous one. An empty batch only collects the pending result.
        let mut advance = |files: Vec<(String, PathBuf)>| {
            let (send, output, busy) = &mut readers[0];
            let submit = !files.is_empty();
            if submit && send.send(files).is_err() {
                return Walk::Stop;
            }
            if std::mem::replace(busy, submit) {
                let Ok((found, err)) = output.recv() else {
                    return Walk::Stop;
                };
                hits.extend(found.into_iter().take(limit - hits.len()));
                error = error.take().or(err);
                if hits.len() == limit {
                    stop.store(true, Ordering::Relaxed);
                    return Walk::Stop;
                }
            }
            readers.rotate_left(1);
            Walk::Skip
        };
        let warning = files::walk(root, stopped, |path, ty, file| {
            if !ty.is_file() {
                return Walk::Descend;
            }
            batch.push((path.to_owned(), file.to_owned()));
            n += 1;
            // Start with individual files for small folders or big logs.
            if n > 16 && batch.len() < 96 {
                return Walk::Skip;
            }
            advance(std::mem::take(&mut batch))
        });
        if !batch.is_empty() && !stopped() {
            advance(batch);
        }
        for _ in 0..READERS {
            if stopped() {
                break;
            }
            advance(Vec::new());
        }
        warning
    });
    if hits.is_empty()
        && let Some(e) = warning.or(error)
    {
        anyhow::bail!("{e}");
    }
    Ok(hits)
}
