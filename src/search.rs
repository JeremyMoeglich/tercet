pub mod follow;
pub mod paths;

use crate::{
    files::{self, Files, Walk},
    git::{self, Snapshot},
    ibm_i,
    language::{Language, Purpose},
    lsp::Position,
    pages::{ChangedLines, Source, Versions},
    tree::PathFilter,
};
use anyhow::{Result, anyhow, ensure};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use paths::{DiskPaths, Project};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    fs::FileType,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub path: String,
    pub line: Option<usize>,
    pub column: usize,
    pub preview: String,
    // The function or type around the line, if its syntax tells.
    pub within: String,
    // Zero for an individual hit. Grouped results count matching lines
    // up to LIMIT + 1, which also tells the UI when a count is a lower bound.
    pub lines: usize,
    // A zero-length regex match still counts as a search result.
    pub mark: Option<std::ops::Range<usize>>,
    pub base: bool,
    pub disk: bool,
    // On disk, a file Git ignores or doesn't know about.
    pub ignored: bool,
    // Only a language server can return a source outside the project.
    // Keep its absolute path for identity and Back, never for a Git read.
    pub external: bool,
}
impl Hit {
    pub fn external_file(&self) -> Option<(PathBuf, &str)> {
        if !self.external {
            return None;
        }
        let parent = self.relative().parent()?.to_owned();
        Some((parent, self.path.rsplit_once('/')?.1))
    }

    // Disk hits always read from the filesystem. Git can supply optional
    // actions for the same path in a live comparison, never a deletion or
    // a submodule in place of a local file.
    pub fn in_comparison(&self, snapshot: Option<&Snapshot>) -> bool {
        !self.disk
            || snapshot.is_some_and(|s| {
                s.right.is_none()
                    && s.path_key(&self.path, false).is_some()
                    && s.changes
                        .get(&self.path)
                        .is_none_or(|c| c.modes[1] != git::GITLINK)
            })
    }

    pub fn change<'a>(&self, snapshot: Option<&'a Snapshot>) -> Option<&'a git::Change> {
        let change = snapshot?.changes.get(&self.path)?;
        self.in_comparison(snapshot).then_some(change)
    }

    // Search results still use the name on the searched side of a rename.
    pub fn result_change<'a>(&self, snapshot: Option<&'a Snapshot>) -> Option<&'a git::Change> {
        if self.base {
            let s = snapshot?;
            return s.changes.get(s.path_key(&self.path, true)?);
        }
        self.change(snapshot)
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

    // A basename is enough unless the two files have the same name.
    pub fn other_name<'a>(&self, path: &'a str) -> &'a str {
        match path.rsplit_once('/') {
            Some((_, name)) if self.path.rsplit('/').next() != Some(name) => name,
            _ => path,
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

    // What a result says about its line is spent on arrival.
    pub fn take_match(&mut self) -> Option<String> {
        self.within.clear();
        let mut preview = std::mem::take(&mut self.preview);
        let mark = self.mark.take()?;
        preview.truncate(mark.end);
        preview.drain(..mark.start);
        Some(preview)
    }

    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            line: None,
            column: 0,
            preview: String::new(),
            within: String::new(),
            lines: 0,
            mark: None,
            base: false,
            disk: false,
            ignored: false,
            external: false,
        }
    }
}

pub fn fuzzy(query: &str, case: CaseMatching, config: Config) -> impl FnMut(&str) -> Option<u32> {
    let pattern = Pattern::new(query, case, Normalization::Smart, AtomKind::Fuzzy);
    let mut matcher = Matcher::new(config);
    let mut buf = vec![];
    move |text| pattern.score(Utf32Str::new(text, &mut buf), &mut matcher)
}

// The captures identify the name itself, even when looking up "f" in
// "def f()" or "n" in "fn n()". Both readers verify the same syntax.
fn declaration(word: &str) -> String {
    let w = regex::escape(word);
    let keyword = r"fn|def|func|function\*?|class|type|struct|enum|trait|const|static|interface|let|var|mod|namespace|union|macro_rules!|#define";
    let named = format!(
        r"(?:^|[\]\s;){{}}/])(?:{keyword}|func\s*\([^)]*\))\s+(?:mut\s+)?({w})(?:[^\w$]|$)"
    );
    let typed =
        format!(r"^\s*(?:[[:alnum:]_<>:,*&]*[[:alnum:]_>*&]\s+)+({w})\s*\([^;]*\)[^;]*(?:$|\{{)");
    let binding = format!(r"^\s*({w})\s*(?::(?:[^:]|$)|=(?:[^=>]|$)|\(.*\)\s*\{{)");
    // The parameters of a method can start on the next line.
    let method = format!(
        r"^\s*(?:(?:public|private|protected|static|override|async|get|set)\s+)+({w})\s*(?:<.*)?\("
    );
    format!("{named}|{typed}|{binding}|{method}")
}

fn line_match(
    kind: Kind,
    query: &str,
    re: &regex::bytes::Regex,
    Reading { language, locals }: Reading,
    line: &[u8],
) -> Option<std::ops::Range<usize>> {
    if !matches!(kind, Kind::Declaration(_)) {
        return re.find(line).map(|m| m.range());
    }
    if language.ibm_i() {
        let line = std::str::from_utf8(line).ok()?;
        let (kind, name) = ibm_i::declared(language, line)?;
        let wanted = locals || kind.listed();
        return (wanted && ibm_i::same(&line[name.clone()], query)).then_some(name);
    }
    // Most lines in a folder scan need no capture storage.
    if !re.is_match(line) {
        return None;
    }
    let captures = re.captures(line)?;
    let name = captures.iter().skip(1).flatten().next()?;
    let prefix = std::str::from_utf8(&line[..name.start()]).ok()?.trim();
    // A return or conditional call can look like a C function signature.
    if language.0 == "Python" {
        let kind = prefix
            .strip_prefix("async")
            .and_then(|s| s.strip_prefix(char::is_whitespace))
            .unwrap_or(prefix)
            .trim_start();
        if !matches!(kind, "def" | "class" | "type" | "") {
            return None;
        }
    } else {
        let prefix = prefix.rsplit("*/").next()?.trim_start();
        let lead = prefix.split_whitespace().next().unwrap_or_default();
        let statements = [
            "return", "throw", "yield", "await", "assert", "raise", "new", "if", "else", "while",
            "for", "case", "match", "switch",
        ];
        if statements.contains(&lead)
            || ["//", "/*", "* ", "--", "# ", ">>>"]
                .iter()
                .any(|token| prefix.starts_with(token))
        {
            return None;
        }
    }
    // Asked for by name alone, a local or a field only counts if it is a
    // function, as in `const save = () => {` inside a component.
    let first = prefix.split_whitespace().next().unwrap_or_default();
    if !locals
        && line[0].is_ascii_whitespace()
        && (matches!(first, "" | "let" | "var") || first == "const" && language.0 != "Rust")
    {
        let rest = std::str::from_utf8(&line[name.end()..]).ok()?.trim();
        let value = rest.split_once('=').map_or("", |(_, value)| value.trim());
        let value = value.strip_prefix("async ").unwrap_or(value);
        if !(rest.starts_with('(')
            || value == "("
            || value.starts_with("function")
            || value.contains("=>"))
        {
            return None;
        }
    }
    Some(name.range())
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Literal,
    Regex,
    Fuzzy,
    // In code the given language can use, or anywhere in the project.
    Declaration(Option<Language>),
}

// How to look for declarations in a file.
#[derive(Clone, Copy)]
struct Reading {
    language: Language,
    // Variables and fields count as well.
    locals: bool,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Area {
    #[default]
    All,
    ChangedFiles,
    ChangedLines,
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    pub kind: Kind,
    pub case: bool,
    pub word: bool,
    pub area: Area,
    // The text of the sidebar filter when this search ran.
    pub paths: String,
    // The files whose variables a program can use, by name.
    pub included: Vec<String>,
}

impl Options {
    pub fn word(language: Language) -> Self {
        Self {
            case: language.case_sensitive(),
            word: true,
            ..Self::default()
        }
    }
    pub fn definition(language: Language) -> Self {
        Self {
            kind: Kind::Declaration(Some(language)),
            case: language.case_sensitive(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default, Serialize, Deserialize)]
pub enum Origin {
    #[default]
    Search,
    Definition,
    References,
    Words,
}

// Shows what a slow search has found so far, less often the longer it takes.
/// What a search couldn't look through, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missed {
    pub count: usize,
    /// The first of them.
    pub places: Vec<String>,
}

impl Missed {
    fn add(&mut self, place: String) {
        self.count += 1;
        if self.places.len() < 20 {
            self.places.push(place);
        }
    }

    fn merge(&mut self, other: Self) {
        let more = other.count - other.places.len();
        other.places.into_iter().for_each(|place| self.add(place));
        self.count += more;
    }

    fn tell(self, mut news: impl FnMut(News)) {
        if self.count > 0 {
            news(News::Missed(self));
        }
    }
}

/// What a search tells before it is over.
pub enum News {
    Hits(Vec<Hit>),
    /// Once at the end, if there was anything.
    Missed(Missed),
}

struct Progress<F> {
    show: F,
    last: Instant,
    pause: Duration,
    // How much was found by then. The first time, even nothing is news. The
    // rows on screen are from an earlier query.
    shown: Option<usize>,
}

impl<F: FnMut(Vec<Hit>)> Progress<F> {
    fn new(show: F) -> Self {
        Self {
            show,
            last: Instant::now(),
            pause: Duration::from_millis(200),
            shown: None,
        }
    }

    fn update(&mut self, found: usize, hits: impl FnOnce() -> Vec<Hit>) {
        if self.shown != Some(found) && self.last.elapsed() > self.pause {
            (self.show)(hits());
            self.last = Instant::now();
            self.pause = (self.pause * 2).min(Duration::from_secs(1));
            self.shown = Some(found);
        }
    }
}

pub const LIMIT: usize = 300;
pub const FILE_LIMIT: usize = 3000;

// Both readers emit the hits of a file together. Keep individual lines while
// they fit. On overflow, retain one example per file and its line count.
// Disk workers can return either form, so merging uses the same rule.
struct Matches {
    kind: Kind,
    rows: Vec<Hit>,
}

impl Matches {
    fn new(kind: Kind) -> Self {
        Self { kind, rows: vec![] }
    }

    fn full(&self) -> bool {
        self.rows.len()
            >= match self.kind {
                Kind::Fuzzy => LIMIT * 10,
                Kind::Declaration(_) => LIMIT,
                _ => FILE_LIMIT + 1,
            }
    }

    fn file_full(&self, path: &str) -> bool {
        if self.kind == Kind::Fuzzy {
            // The candidates are still grouped by file until scoring.
            self.rows
                .iter()
                .rev()
                .nth(LIMIT)
                .is_some_and(|h| h.path == path)
        } else {
            self.rows
                .last()
                .is_some_and(|h| h.lines > LIMIT && h.path == path)
        }
    }

    fn counting(&mut self, path: &str) -> Option<&mut usize> {
        self.rows
            .last_mut()
            .filter(|h| h.lines > 0 && h.path == path)
            .map(|h| &mut h.lines)
    }

    fn push(&mut self, mut hit: Hit) {
        if self.rows.last().is_some_and(|h| h.lines == 0)
            && (hit.lines > 0
                || self.rows.len() == LIMIT && matches!(self.kind, Kind::Literal | Kind::Regex))
        {
            for h in &mut self.rows {
                h.lines = 1;
            }
            self.rows.dedup_by(|next, first| {
                if next.path != first.path {
                    return false;
                }
                first.lines += 1;
                true
            });
        }
        if let Some(last) = self.rows.last_mut().filter(|h| h.lines > 0) {
            hit.lines = hit.lines.max(1);
            if last.path == hit.path {
                last.lines += hit.lines;
                return;
            }
        }
        self.rows.push(hit);
    }
}

const MAX_PATTERN: usize = 4096;
/// A longer line doesn't belong in memory, as every reader can have one.
const LONGEST: u64 = if cfg!(test) { 1 << 20 } else { 256 << 20 };
const BOM: &[u8] = b"\xef\xbb\xbf";

// Keep the preview bounded even for a match in a minified file. Both
// engines report byte offsets. The viewer navigates by UTF-16 columns.
fn too_long(path: &str, line: usize) -> String {
    let limit = LONGEST >> 20;
    format!("{path}:{} · The line is longer than {limit} MiB", line + 1)
}

fn excerpt(bytes: &[u8], span: std::ops::Range<usize>, hit: &mut Hit) {
    hit.column += crate::pages::utf16_units(&bytes[..span.start]);
    preview(hit, bytes, span);
}

// Folder search, Git and language servers all end up with the same bounded
// context. Keep the UTF-16 destination independent of the visible excerpt.
pub fn preview(hit: &mut Hit, bytes: &[u8], span: std::ops::Range<usize>) {
    let skip = span.start.saturating_sub(128);
    let before = &bytes[skip..span.start];
    let before = &before[before.iter().take_while(|&&b| b & 0xc0 == 0x80).count()..];
    if hit.column > crate::pages::utf16_units(before) {
        hit.preview.push('…');
    }
    hit.preview
        .push_str(String::from_utf8_lossy(before).trim_start());
    let start = hit.preview.len();
    let after = &bytes[span.start..(skip + 1024).min(bytes.len())];
    hit.preview
        .push_str(String::from_utf8_lossy(after).trim_end_matches(['\n', '\r']));
    let end = hit
        .preview
        .ceil_char_boundary((start + span.len()).min(hit.preview.len()));
    hit.mark = Some(start..end);
    if skip + 1024 < bytes.len() {
        hit.preview.push('…');
    }
}

// Share the same source bytes between folder searches and Git's declaration
// candidates. A single generated line can be larger than the whole project.
// None stands for one that is too long to keep.
fn source_line<'a>(
    reader: &mut impl BufRead,
    buf: &'a mut Vec<u8>,
    n: usize,
    cancel: &dyn Fn() -> bool,
) -> io::Result<Option<&'a [u8]>> {
    const MAX: u64 = LONGEST;
    buf.clear();
    let count = reader.take(MAX).read_until(b'\n', buf)?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    } else if count == MAX as usize {
        while !cancel() {
            buf.clear();
            let n = reader.take(MAX).read_until(b'\n', buf)?;
            if n < MAX as usize || buf.ends_with(b"\n") {
                break;
            }
        }
        return Ok(None);
    }
    Ok(Some(if n == 0 {
        buf.strip_prefix(BOM).unwrap_or(buf)
    } else {
        buf
    }))
}

// Git treats letters outside ASCII as separators for -w. Verify literal
// words on the original line, including later occurrences if the first
// one was inside an identifier. Retain enough overlap for any literal,
// even when a case-insensitive match uses four bytes per character.
fn git_excerpt(
    reader: &mut impl BufRead,
    byte: usize,
    word: Option<&regex::bytes::Regex>,
    bytes: &mut Vec<u8>,
    hit: &mut Hit,
) -> io::Result<bool> {
    // Git counts a UTF-8 BOM in its byte offset. The viewer removes
    // it, even when the match is far beyond the retained preview.
    bytes.clear();
    let mut from = byte;
    if hit.line == Some(0) && byte >= BOM.len() {
        bytes.resize(BOM.len(), 0);
        reader.read_exact(bytes)?;
        if bytes == BOM {
            bytes.clear();
            from -= BOM.len();
        }
    }
    let mut skip = from.saturating_sub(128 + bytes.len());
    if skip > 0 {
        hit.column = crate::pages::utf16_units(bytes);
        bytes.clear();
        from = 128;
    }
    while skip > 0 {
        let data = reader.fill_buf()?;
        if data.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let n = skip.min(data.len());
        hit.column += crate::pages::utf16_units(&data[..n]);
        reader.consume(n);
        skip -= n;
    }
    const WINDOW: usize = 8 * MAX_PATTERN;
    let size = if word.is_some() { 2 * WINDOW } else { 1024 };
    loop {
        let room = size - bytes.len();
        let n = reader.take(room as u64).read_until(b'\n', bytes)?;
        if from > bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let done = n < room || bytes.ends_with(b"\n");
        let span = match word {
            None => Some(from..from),
            Some(re) => re
                .find_at(bytes, from)
                .filter(|m| done || m.end() + 4 < size)
                .map(|m| m.range()),
        };
        if let Some(span) = span {
            excerpt(bytes, span, hit);
            if !done && reader.skip_until(b'\n')? > 1 && !hit.preview.ends_with('…') {
                hit.preview.push('…');
            }
            return Ok(true);
        }
        if done {
            return Ok(false);
        }
        hit.column += crate::pages::utf16_units(&bytes[..WINDOW]);
        bytes.drain(..WINDOW);
        from = 128;
    }
}

// Only the characters outside the match must be non-word characters.
// The query itself may start or end in punctuation, e.g. @name or call().
pub fn whole_word(pattern: &str) -> String {
    format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}")
}

// The longest text in every match, to let Git skip most other lines.
fn required(pattern: &str) -> String {
    use regex_syntax::hir::{Hir, HirKind};
    fn longest(hir: &Hir) -> &[u8] {
        match hir.kind() {
            HirKind::Literal(text) => &text.0,
            HirKind::Capture(group) => longest(&group.sub),
            HirKind::Repetition(part) if part.min > 0 => longest(&part.sub),
            HirKind::Concat(parts) => {
                let parts = parts.iter().map(longest);
                parts.max_by_key(|text| text.len()).unwrap_or_default()
            }
            _ => &[],
        }
    }
    let mut parser = regex_syntax::ParserBuilder::new().utf8(false).build();
    let hir = parser.parse(pattern).ok();
    hir.and_then(|hir| String::from_utf8(longest(&hir).to_owned()).ok())
        .filter(|s| !s.contains(['\0', '\n', '\r']))
        .unwrap_or_default()
}

impl Options {
    fn expression(&self, query: &str) -> Result<Option<String>> {
        if query.is_empty() || (self.kind == Kind::Fuzzy && query.trim().is_empty()) {
            return Ok(None);
        }
        ensure!(query.len() <= MAX_PATTERN, "Search pattern is too long");
        Ok(Some(match self.kind {
            Kind::Literal | Kind::Regex => query.to_owned(),
            Kind::Declaration(_) => declaration(query),
            Kind::Fuzzy => {
                ensure!(query.chars().count() <= 128, "Use a shorter fuzzy pattern");
                query
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .map(|c| regex::escape(&c.to_string()))
                    .collect::<Vec<_>>()
                    .join(".*")
            }
        }))
    }

    // Leave out files in unrelated languages before the result limit.
    // Generated bindings can otherwise hide every declaration in the
    // caller's code.
    fn reading(&self, path: &str) -> Option<Reading> {
        let Kind::Declaration(source) = self.kind else {
            let language = Language::PLAIN;
            return Some(Reading {
                language,
                locals: true,
            });
        };
        let language = Language::detect(path, "");
        let relevant = match source {
            Some(source) => crate::lsp::compatible(source, language),
            None => language.code(),
        };
        let program = language.ibm_i() && language != Language::DDS;
        let locals = source.is_some() && (!program || ibm_i::is_named(path, &self.included));
        relevant.then_some(Reading { language, locals })
    }

    // What every match contains, as far as that is known.
    fn text(&self, query: &str) -> String {
        match self.kind {
            Kind::Literal | Kind::Declaration(_) => query.to_owned(),
            Kind::Regex => required(query),
            Kind::Fuzzy => String::new(),
        }
    }

    fn matcher(&self, expression: &str) -> Result<regex::bytes::Regex> {
        let mut pattern = match self.kind {
            Kind::Literal => regex::escape(expression),
            Kind::Fuzzy => expression.replace(".*", ".*?"),
            _ => expression.to_owned(),
        };
        if self.word {
            pattern = whole_word(&pattern);
        }
        regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(!self.case && !matches!(self.kind, Kind::Declaration(_)))
            .build()
            .map_err(|e| anyhow!(crate::find::fault(&e)))
    }
}

pub fn content(
    source: &Files,
    query: &str,
    base: bool,
    options: &Options,
    disk: &DiskPaths,
    partial: impl FnMut(News),
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    match source {
        Files::Comparison(s) => grep(s, query, base, options, partial, cancel),
        Files::Folder(root) => disk_grep(root, query, options, disk, partial, cancel),
    }
}

/// Where a name such as `lower` or `Session::lower()` is declared, for a
/// reader who has seen no more than that.
pub fn definitions(
    source: &Files,
    query: &str,
    base: bool,
    disk: &DiskPaths,
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    let name = query.trim_matches(|c: char| c.is_whitespace() || matches!(c, '`' | '\'' | '"'));
    let name = name.strip_suffix("()").unwrap_or(name);
    let name = name.rsplit("::").next().unwrap();
    if name.starts_with(|c: char| c.is_ascii_digit())
        || name.is_empty()
        || !name
            .chars()
            .all(|c| Language::PLAIN.name_char(c) || Language::RPG.name_char(c))
    {
        return Ok(vec![]);
    }
    let options = Options {
        kind: Kind::Declaration(None),
        // Each language decides about case. Git can only ignore that of ASCII.
        case: !name.is_ascii(),
        ..Options::default()
    };
    content(source, name, base, &options, disk, |_| {}, cancel)
}

/// Where a name in source text is declared, as far as the text tells.
pub fn declarations(
    source: &Files,
    at: &Position,
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    let mut options = Options::definition(at.language);
    let mut opened = vec![];
    // A program hides what others declare.
    if at.language.ibm_i()
        && let Some(path) = files::display(&at.path)
        && let mut versions = source.comparison().map(|s| Versions::new(s))
        && let Ok(text) = contents(source, &mut versions, at.base, &path, &cancel)
    {
        let own = ibm_i::resolve(at.language, &text, &at.word, at.line);
        if !own.is_empty() {
            let hit = |symbol: ibm_i::Symbol| {
                let mut hit = Hit {
                    line: Some(symbol.line),
                    base: at.base,
                    disk: source.comparison().is_none(),
                    ..Hit::file(&*path)
                };
                let line = text.lines().nth(symbol.line).unwrap_or_default();
                excerpt(line.as_bytes(), symbol.name, &mut hit);
                hit
            };
            return Ok(own.into_iter().map(hit).collect());
        }
        [options.included, opened] = ibm_i::files(&text);
    }
    let disk = Default::default();
    if at.prose {
        return definitions(source, &at.word, at.base, &disk, cancel);
    }
    let mut hits = content(source, &at.word, at.base, &options, &disk, |_| {}, cancel)?;
    if at.language.ibm_i() && hits.len() > 1 {
        // From a prototype, go on to the procedure.
        hits.retain(|hit| !at.at(hit));
        // Many tables have a field of the same name. Begin with those of this
        // program, then with what is near.
        let from = at.path.to_string_lossy();
        hits.sort_by_cached_key(|hit| {
            let shared = hit.path.bytes().zip(from.bytes());
            let near = shared.take_while(|(a, b)| a == b).count();
            let used = ibm_i::is_named(&hit.path, &opened);
            (!used, std::cmp::Reverse(near))
        });
    }
    Ok(hits)
}

/// The function or type around each hit, if the syntax of its file tells.
pub fn around(source: &Files, hits: &[Hit], cancel: impl Fn() -> bool) -> Vec<String> {
    let mut names = vec![String::new(); hits.len()];
    let mut versions = source.comparison().map(|s| Versions::new(s));
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (i, hit) in hits.iter().enumerate().filter(|(_, h)| h.lines == 0) {
        groups.entry(&hit.path).or_default().push(i);
    }
    for (path, group) in groups {
        let language = Language::detect(path, "");
        if cancel() || !crate::usage::reads(language) {
            continue;
        }
        let base = hits[group[0]].base;
        let Ok(text) = contents(source, &mut versions, base, path, &cancel) else {
            continue;
        };
        if let Some(tree) = crate::usage::Source::parse_until(language, &text, &cancel) {
            for i in group {
                let at = (hits[i].line.unwrap_or(0), hits[i].column);
                names[i] = tree.around(at).unwrap_or_default();
            }
        }
    }
    names
}

fn contents(
    source: &Files,
    versions: &mut Option<Versions>,
    base: bool,
    path: &str,
    cancel: &impl Fn() -> bool,
) -> Result<String> {
    let version = match versions {
        Some(versions) => versions.read(base, path, cancel)?,
        None => Source::disk(source.root(), path)?,
    };
    ensure!(version.size <= 16 << 20, "Too large");
    decoded(Ok(version))
}

fn decoded(source: Result<Source>) -> Result<String> {
    let data = source?.all()?;
    let text = String::from_utf8_lossy(&data);
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

pub fn grep(
    s: &Snapshot,
    query: &str,
    base: bool,
    options: &Options,
    mut partial: impl FnMut(News),
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    let Some(revision) = s.revision(base) else {
        let root = s.folder(base).unwrap_or(&s.root);
        let area = options.area;
        let compared = Compared { s, base, area };
        let project = Project::default();
        return disk_matches(
            root,
            query,
            options,
            project,
            Some(&compared),
            partial,
            cancel,
        );
    };
    let Some(expr) = options.expression(query)? else {
        return Ok(vec![]);
    };
    // Git finds the lines that contain a text. What a regular expression, a
    // word or a capital é means there depends on its build and the locale,
    // so the matcher of every other search decides those.
    let (text, word) = match options.kind {
        Kind::Regex => (required(query), false),
        // In columns, a name can touch what stands before it. A short one is
        // part of too many others to look for those as well.
        Kind::Declaration(source) => {
            let columns = source.is_none_or(Language::ibm_i);
            (query.to_owned(), !columns || query.len() < 3)
        }
        Kind::Literal | Kind::Fuzzy => (expr.clone(), options.word),
    };
    let any = text.is_empty() || !options.case && !text.is_ascii();
    let exact = match options.kind {
        Kind::Literal => !word,
        Kind::Fuzzy => true,
        Kind::Regex | Kind::Declaration(_) => false,
    };
    let verify = (any || !exact)
        .then(|| options.matcher(&expr))
        .transpose()?;
    let filter = PathFilter::new(&options.paths);
    let grep = git::Grep {
        revision,
        // Every line contains the empty text.
        expression: if any { "" } else { &text },
        literal: any || options.kind != Kind::Fuzzy,
        case_sensitive: options.case,
        whole_word: word && !any,
        // Bound Git's per-file output, including its internal buffers for a
        // huge log. A later filter must be allowed to reject an entire prefix.
        max_per_file: (verify.is_none() && options.area != Area::ChangedLines).then_some(LIMIT + 1),
        // A renamed file can come from anywhere.
        folder: if base { "" } else { filter.folder() },
    };
    let mut paths = HashMap::new();
    if options.area != Area::All {
        for (path, ch) in &s.changes {
            if (ch.conflict.is_some() && s.indexed()) || ch.kind == if base { 'A' } else { 'D' } {
                continue;
            }
            let name = if base {
                ch.old.as_deref().unwrap_or(path)
            } else {
                path
            };
            if filter.matches(path, ch.old.as_deref()) {
                paths.insert(name, path.as_str());
            }
        }
        if paths.is_empty() {
            return Ok(vec![]);
        }
    }
    let mut versions = Versions::new(s);
    let mut current: Option<(&str, Option<ChangedLines>)> = None;
    let mut listed = (String::new(), true);
    let mut accept = |name: &str, line: usize| {
        if options.area == Area::All {
            if listed.0 != name {
                // The sidebar lists a renamed file under either name.
                let path = s.path_key(name, base).unwrap_or(name);
                let old = s.changes.get(path).and_then(|c| c.old.as_deref());
                listed = (name.to_owned(), filter.matches(path, old));
            }
            return Ok(listed.1);
        }
        let Some(&path) = paths.get(name) else {
            return Ok(false);
        };
        if options.area == Area::ChangedFiles {
            return Ok(true);
        }
        if current.as_ref().is_none_or(|(last, _)| *last != path) {
            current = Some((path, versions.edits(base, path, &cancel)?));
        }
        match &mut current {
            Some((_, Some(edits))) => edits.contains(line, &cancel),
            _ => Ok(true),
        }
    };
    let kind = options.kind;
    let highlight = verify.is_none().then_some(expr.as_str());
    let finish = |hits| finish(hits, query, options, highlight);
    let progress = RefCell::new(Progress::new(|hits| partial(News::Hits(hits))));
    let mut missed = Missed::default();
    let found = Mutex::new(Matches::new(kind));
    // Asked again and again while Git is searching.
    let waiting = || {
        let hits = found.lock().unwrap();
        let rows = || finish(hits.rows.clone());
        progress.borrow_mut().update(hits.rows.len(), rows);
        cancel()
    };
    let mut bytes = Vec::new();
    let mut reading = (String::new(), None);
    grep.run(
        &s.root,
        paths.keys().copied(),
        waiting,
        |path, line, byte, mut r| {
            let mut hits = found.lock().unwrap();
            if hits.file_full(path) || !accept(path, line)? {
                r.skip_until(b'\n')?;
                return Ok(hits.full());
            }
            // Already verified grouped lines need neither an excerpt nor a column.
            if verify.is_none()
                && let Some(n) = hits.counting(path)
            {
                *n += 1;
                r.skip_until(b'\n')?;
                return Ok(hits.full());
            }
            let hit = || Hit {
                base,
                line: Some(line),
                ..Hit::file(path)
            };
            // Most lines Git passes on may turn out not to match.
            if let Some(re) = verify.as_ref().filter(|_| any || kind != Kind::Literal) {
                if reading.0 != path {
                    reading = (path.to_owned(), options.reading(path));
                }
                let text = source_line(&mut r, &mut bytes, line, &|| false)?;
                if text.is_none() {
                    missed.add(too_long(path, line));
                }
                if let Some(text) = text
                    && let Some(reading) = reading.1
                    && let Some(span) = line_match(kind, query, re, reading, text)
                {
                    let mut hit = hit();
                    excerpt(text, span, &mut hit);
                    hits.push(hit);
                }
                return Ok(hits.full());
            }
            let mut hit = hit();
            if git_excerpt(&mut r, byte, verify.as_ref(), &mut bytes, &mut hit)? {
                hits.push(hit);
            }
            Ok(hits.full())
        },
    )?;
    missed.tell(partial);
    Ok(finish(found.into_inner().unwrap().rows))
}

// The preview leaves out the spaces that a line begins with.
fn declares(hit: &Hit) -> Option<ibm_i::Kind> {
    let spaces = hit.column.saturating_sub(hit.mark.as_ref()?.start);
    let line = " ".repeat(spaces) + &hit.preview;
    Some(ibm_i::declared(Language::detect(&hit.path, ""), &line)?.0)
}

fn finish(
    mut results: Vec<Hit>,
    query: &str,
    options: &Options,
    git_pattern: Option<&str>,
) -> Vec<Hit> {
    if results.is_empty() {
        return results;
    }
    if options.kind != Kind::Fuzzy {
        // Like a sorted list of files, whichever way the folder was read.
        let place = |hit: &Hit| (hit.ignored, Purpose::of(&hit.path), hit.path.clone());
        results.sort_by_cached_key(place);
        if matches!(options.kind, Kind::Declaration(_)) {
            use ibm_i::Kind::{Procedure, Prototype};
            let procedures = results.iter().filter(|h| declares(h) == Some(Procedure));
            let mut procedures: HashSet<_> = procedures.map(|h| h.path.clone()).collect();
            // Prototypes only repeat a procedure. The line of a long name is
            // the same where the procedure ends.
            let found = !procedures.is_empty();
            results.retain(|hit| match declares(hit) {
                Some(Prototype) => !found,
                Some(Procedure) => procedures.remove(&hit.path),
                _ => true,
            });
        }
    } else {
        let case = if options.case {
            CaseMatching::Respect
        } else {
            CaseMatching::Ignore
        };
        let mut score = fuzzy(query, case, Config::DEFAULT);
        results.sort_by_cached_key(|hit| (hit.ignored, std::cmp::Reverse(score(&hit.preview))));
        if results.len() > LIMIT {
            // Keep the highest-scoring line from each file ahead of
            // repeats. A popular spelling in one fixture can otherwise
            // crowd out even exact matches in the rest of the project.
            let mut seen = HashSet::new();
            let rest: Vec<_> = results
                .extract_if(.., |h| !seen.insert(h.path.clone()))
                .collect();
            results.extend(rest);
            results.truncate(LIMIT + 1);
        }

        // The subsequence can start in a different word even when the
        // exact name is on this line. Land on the name in that case.
        let literal = Options {
            kind: Kind::Literal,
            ..options.clone()
        };
        if let Ok(re) = literal.matcher(query) {
            for hit in &mut results {
                if let Some(mark) = &mut hit.mark
                    && let Some(m) = re.find_at(hit.preview.as_bytes(), mark.start)
                {
                    hit.column += hit.preview[mark.start..m.start()].encode_utf16().count();
                    *mark = m.range();
                }
            }
        }
    }
    // Git reports where a match starts but not where it ends.
    let pattern = match (options.kind, git_pattern) {
        (Kind::Literal, Some(_)) => regex::escape(query),
        (Kind::Fuzzy, Some(expr)) => expr.replace(".*", ".*?"),
        _ => return results,
    };
    let pattern = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case)
        .build()
        .ok();
    for hit in &mut results {
        let Some(mark) = &mut hit.mark else { continue };
        let start = mark.start;
        if let Some(m) = pattern
            .as_ref()
            .and_then(|re| re.find_at(&hit.preview, start))
            && m.start() == start
        {
            *mark = m.range();
        } else {
            mark.end = hit
                .preview
                .ceil_char_boundary((start + 1).min(hit.preview.len()));
        }
    }
    results
}

// One side of a comparison whose files are on disk.
struct Compared<'a> {
    s: &'a Snapshot,
    base: bool,
    area: Area,
}

impl Compared<'_> {
    // The names on this side, with the name of each file in the comparison.
    // They are read in the order of the results, so that rows only get added.
    fn files(&self) -> Vec<(&str, &str)> {
        let (s, base, all) = (self.s, self.base, self.area == Area::All);
        // The snapshot lists the newer side.
        let kept = s.files.iter().filter(|_| all);
        let mut files: Vec<_> = kept
            .filter(|path| !base || !s.changes.contains_key(*path))
            .map(|path| (path.as_str(), path.as_str()))
            .collect();
        let changes = s.changes.iter().filter(|(_, c)| {
            (base || !all)
                && c.kind != if base { 'A' } else { 'D' }
                && (all || c.conflict.is_none() || !s.indexed())
        });
        files.extend(changes.map(|(path, _)| (s.path_on_side(path, base), path.as_str())));
        files.sort_by_cached_key(|&(name, _)| (Purpose::of(name), name));
        files
    }
}

struct DiskSearch<'a> {
    query: &'a str,
    re: regex::bytes::Regex,
    // Found in every file that has a match, but not only in those.
    text: regex::bytes::Regex,
    project: Project<'a>,
    options: &'a Options,
    compared: Option<&'a Compared<'a>>,
    // To tell which lines changed, if that matters.
    versions: Option<Versions<'a>>,
    missed: Missed,
    cancel: &'a (dyn Fn() -> bool + Sync),
}

impl DiskSearch<'_> {
    fn file(
        &mut self,
        path: &str,
        file: &Path,
        [start, line]: &mut [Vec<u8>; 2],
        hits: &mut Matches,
    ) -> Result<()> {
        // A listed path can be a repository or gone by now. In Git, a link
        // isn't the file it leads to.
        if let Some(Compared { s, .. }) = self.compared {
            let meta = if s.in_git() {
                file.symlink_metadata()
            } else {
                file.metadata()
            };
            if !meta.is_ok_and(|m| m.is_file()) {
                return Ok(());
            }
        }
        let Some(reading) = self.options.reading(path) else {
            return Ok(());
        };
        let mut file = std::fs::File::open(file)?;
        start.clear();
        (&mut file).take(1 << 13).read_to_end(start)?;
        if start.contains(&0) {
            return Ok(());
        }
        // Most files are done without a look at their lines.
        const REST: usize = 1 << 20;
        let count = (&mut file).take(REST as u64).read_to_end(start)?;
        if count < REST && !self.text.is_match(start) {
            return Ok(());
        }
        let mut reader = BufReader::new(start.chain(file));
        // Diff the two versions once a line matches.
        let mut edits = None;
        for n in 0.. {
            if (self.cancel)() || reader.fill_buf()?.is_empty() {
                return Ok(());
            }
            let Some(text) = source_line(&mut reader, line, n, self.cancel)? else {
                self.missed.add(too_long(path, n));
                continue;
            };
            let kind = self.options.kind;
            if let Some(span) = line_match(kind, self.query, &self.re, reading, text) {
                if let Some(versions) = &mut self.versions
                    && let Some(&Compared { s, base, .. }) = self.compared
                {
                    let edits = match &mut edits {
                        Some(edits) => edits,
                        None => {
                            let path = s.path_key(path, base).unwrap_or(path);
                            edits.insert(versions.edits(base, path, &self.cancel)?)
                        }
                    };
                    if let Some(edits) = edits
                        && !edits.contains(n, &self.cancel)?
                    {
                        continue;
                    }
                }
                if let Some(n) = hits.counting(path) {
                    *n += 1;
                    if *n > LIMIT {
                        break;
                    }
                    continue;
                }
                let mut hit = Hit {
                    disk: self.compared.is_none(),
                    base: self.compared.is_some_and(|c| c.base),
                    ignored: self.compared.is_none() && !self.project.has(path),
                    line: Some(n),
                    ..Hit::file(path)
                };
                excerpt(text, span, &mut hit);
                hits.push(hit);
                if hits.full() || hits.file_full(path) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn scan(&mut self, files: &[(String, PathBuf)]) -> (Vec<Hit>, Missed) {
        let mut buffers = Default::default();
        let mut hits = Matches::new(self.options.kind);
        for (path, file) in files {
            if hits.full() || (self.cancel)() {
                break;
            }
            if let Err(e) = self.file(path, file, &mut buffers, &mut hits) {
                self.missed.add(format!("{path} · {e}"));
            }
        }
        (hits.rows, std::mem::take(&mut self.missed))
    }
}

// A folder search works regardless of the index, ignore rules or the
// selected revisions. Those only decide which files it reads first, so a
// dependency can't use up the results before the project's own files.
// Read regular files only and bound each line buffer.
pub fn disk_grep(
    root: &Path,
    query: &str,
    options: &Options,
    disk: &DiskPaths,
    partial: impl FnMut(News),
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    let project = disk.project(root, &cancel);
    disk_matches(root, query, options, project, None, partial, cancel)
}

fn disk_matches(
    root: &Path,
    query: &str,
    options: &Options,
    project: Project,
    compared: Option<&Compared>,
    mut partial: impl FnMut(News),
    cancel: impl Fn() -> bool + Sync,
) -> Result<Vec<Hit>> {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    let Some(expr) = options.expression(query)? else {
        return Ok(vec![]);
    };
    let re = options.matcher(&expr)?;
    let text = Options {
        kind: Kind::Literal,
        word: false,
        ..options.clone()
    }
    .matcher(&options.text(query))?;
    let finish = |hits| finish(hits, query, options, None);
    let mut progress = Progress::new(|hits| partial(News::Hits(hits)));
    let mut hits = Matches::new(options.kind);
    let mut missed = Missed::default();
    let filter = PathFilter::new(&options.paths);
    // A fixed number of small batches may be in flight. Collect them in
    // walk order so worker timing cannot change the results.
    let stop = AtomicBool::new(false);
    let stopped = || cancel() || stop.load(Ordering::Relaxed);
    let warning = std::thread::scope(|scope| {
        let count = std::thread::available_parallelism().map_or(4, |n| n.get().min(16));
        let reader = |_| {
            let (send, input) = mpsc::channel::<Vec<(String, PathBuf)>>();
            let (reply, output) = mpsc::channel();
            let mut reader = DiskSearch {
                query,
                re: re.clone(),
                text: text.clone(),
                options,
                project,
                compared,
                versions: compared
                    .filter(|c| c.area == Area::ChangedLines)
                    .map(|c| Versions::new(c.s)),
                missed: Missed::default(),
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
        };
        let mut readers: Vec<_> = (0..count).map(reader).collect();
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
                let Ok((found, unread)) = output.recv() else {
                    return Walk::Stop;
                };
                missed.merge(unread);
                for hit in found {
                    hits.push(hit);
                    if hits.full() {
                        stop.store(true, Ordering::Relaxed);
                        return Walk::Stop;
                    }
                }
                progress.update(hits.rows.len(), || finish(hits.rows.clone()));
            }
            readers.rotate_left(1);
            Walk::Skip
        };
        let first = |path: &str, ty: FileType| {
            if ty.is_dir() {
                project.has_folder(path)
            } else {
                project.has(path)
            }
        };
        // The declarations of a name are those in the project's own code.
        let named = options.kind == Kind::Declaration(None);
        let mut submit = |path: &str, file: PathBuf| {
            if options.reading(path).is_none() {
                return Walk::Skip;
            }
            batch.push((path.to_owned(), file));
            n += 1;
            // Start with individual files for small folders or big logs.
            if n > 16 && batch.len() < 96 {
                return Walk::Skip;
            }
            advance(std::mem::take(&mut batch))
        };
        let warning = if let Some(compared) = compared {
            for (name, path) in compared.files() {
                let file = root.join(files::relative(name));
                let old = Some(compared.s.path_on_side(path, true));
                if filter.matches(path, old) && matches!(submit(name, file), Walk::Stop) {
                    break;
                }
            }
            // Files that are gone have no matches, but this tells more.
            if compared.s.in_git() {
                git::gone(root).then(|| "Worktree no longer available".into())
            } else {
                let missing = root.metadata().err();
                missing.map(|e| format!("{} · {e}", root.display()))
            }
        } else {
            files::walk_first(root, first, stopped, |path, ty, file| {
                if named && !first(path, ty) {
                    return Walk::Skip;
                }
                if ty.is_dir() && filter.enters(&format!("{path}/")) {
                    return Walk::Descend;
                }
                if !ty.is_file() || !filter.matches(path, None) {
                    return Walk::Skip;
                }
                submit(path, file.to_owned())
            })
        };
        if !batch.is_empty() && !stopped() {
            advance(batch);
        }
        for _ in 0..count {
            if stopped() {
                break;
            }
            advance(Vec::new());
        }
        warning
    });
    warning.into_iter().for_each(|e| missed.add(e));
    if hits.rows.is_empty() && missed.count == 1 {
        anyhow::bail!("{}", missed.places[0]);
    }
    missed.tell(partial);
    Ok(finish(hits.rows))
}

#[cfg(unix)]
#[test]
fn a_search_tells_what_it_left_out() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("a"), "here\n")?;
    fs::write(
        root.join("long"),
        format!("{}here\nhere\n", "x".repeat(LONGEST as usize)),
    )?;
    fs::write(root.join("locked"), "here\n")?;
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000))?;
    let mut missed = Missed::default();
    let news = |news| {
        if let News::Missed(found) = news {
            missed = found;
        }
    };
    let (options, disk) = Default::default();
    let hits = disk_grep(root, "here", &options, &disk, news, || false)?;
    let found: Vec<_> = hits.iter().map(|h| (h.path.as_str(), h.line)).collect();
    // Nothing is locked for the administrator.
    if fs::read(root.join("locked")).is_err() {
        assert_eq!(found, [("a", Some(0)), ("long", Some(1))]);
        assert_eq!(missed.count, 2);
        assert_eq!(missed.places[0], "locked · Permission denied (os error 13)");
        assert_eq!(missed.places[1], "long:1 · The line is longer than 1 MiB");
    }
    Ok(())
}
