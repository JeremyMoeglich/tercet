use crate::git::{self, Snapshot};
use anyhow::{Result, ensure};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Read},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub line: Option<usize>,
    pub column: usize,
    pub preview: String,
    pub mark: std::ops::Range<usize>,
    pub base: bool,
}
impl Hit {
    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            line: None,
            column: 0,
            preview: String::new(),
            mark: 0..0,
            base: false,
        }
    }
}

/// Parse suffixes from the right so drive letters and colons in paths survive.
pub fn location(input: &str) -> (&str, Option<usize>, usize) {
    fn suffix(s: &str) -> Option<(&str, usize)> {
        let (prefix, n) = s.rsplit_once(':')?;
        Some((prefix, n.parse::<usize>().ok()?.saturating_sub(1)))
    }
    let Some((path, last)) = suffix(input) else {
        return (input, None, 0);
    };
    match suffix(path) {
        Some((path, line)) => (path, Some(line), last),
        None => (path, Some(last), 0),
    }
}

pub fn files(s: &Snapshot, query: &str, base: bool, cancel: impl Fn() -> bool) -> Vec<Hit> {
    let (query, line, column) = location(query);
    let pattern = Pattern::new(
        query,
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut buf = vec![];
    let mut scored = vec![];
    let deleted = s
        .changes
        .iter()
        .filter(|(_, c)| c.kind == 'D')
        .map(|(p, _)| p);
    let paths = s
        .files
        .iter()
        .chain(base.then_some(deleted).into_iter().flatten());
    for (i, p) in paths.enumerate() {
        if i % 1024 == 0 && cancel() {
            return vec![];
        }
        let p = if base && let Some(ch) = s.changes.get(p) {
            if ch.kind == 'A' {
                continue;
            }
            ch.old.as_ref().unwrap_or(p)
        } else {
            p
        };
        if let Some(score) = pattern.score(Utf32Str::new(p, &mut buf), &mut matcher) {
            scored.push((std::cmp::Reverse(score), p.len(), p));
            if query.is_empty() && scored.len() == 200 {
                break;
            }
        }
    }
    if scored.len() > 200 {
        scored.select_nth_unstable(200);
        scored.truncate(200);
    }
    scored.sort_unstable();
    scored
        .into_iter()
        .map(|(_, _, p)| Hit {
            line,
            column,
            base,
            ..Hit::file(p)
        })
        .collect()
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
pub struct Options {
    pub kind: Kind,
    pub case: bool,
    pub word: bool,
    pub changed: bool,
}

impl Options {
    pub const DEFINITION: Self = Self {
        kind: Kind::Declaration,
        case: true,
        word: false,
        changed: false,
    };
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
        // Each leading byte starts one code point. Four-byte UTF-8 needs
        // a surrogate pair, including when a sequence straddles buffers.
        for &b in &bytes[..n] {
            hit.column += usize::from(b & 0xc0 != 0x80) + usize::from(b >= 0xf0);
        }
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
    paths: Option<&HashSet<&str>>,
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
        let path = std::str::from_utf8(&name).ok().map(|name| {
            if historical && let Some((_, file)) = name.split_once(':') {
                file
            } else {
                name
            }
        });
        let Some(path) = path.filter(|path| paths.is_none_or(|set| set.contains(path))) else {
            r.skip_until(b'\n')?;
            continue;
        };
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

pub fn grep(
    s: &Snapshot,
    query: &str,
    base: bool,
    options: Options,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    ensure!(query.len() <= 4096, "Search pattern is too long");
    let fuzzy = options.kind == Kind::Fuzzy;
    let limit = if fuzzy { LIMIT * 10 } else { LIMIT };
    let rev = if base {
        Some(&s.left)
    } else {
        s.right.as_ref()
    };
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
    }
    if !options.case {
        c.arg("-i");
    }
    if options.word {
        c.arg("-w");
    }
    let expr = match options.kind {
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
    };
    c.arg(if options.kind == Kind::Literal {
        "-F"
    } else {
        "-E"
    })
    .arg("-e")
    .arg(&expr)
    .args(rev)
    .arg("--");

    let mut paths = None;
    if options.changed {
        let changed: HashSet<_> = s
            .changes
            .iter()
            .filter(|(_, c)| c.kind != if base { 'A' } else { 'D' })
            .map(|(p, c)| {
                if base {
                    c.old.as_deref().unwrap_or(p)
                } else {
                    p.as_str()
                }
            })
            .collect();
        if changed.is_empty() {
            return Ok(vec![]);
        }
        // Limit the argument vector on all platforms. For large changes
        // filter the stream before counting results against the budget.
        if changed.iter().map(|p| p.len() + 3).sum::<usize>() < 16000 {
            c.args(&changed);
        } else {
            paths = Some(changed);
        }
    }
    let mut results = git::stream(&mut c, cancel, move |out| {
        let hits = read_hits(out, rev.is_some(), base, paths.as_ref(), limit)?;
        let stop = hits.len() == limit;
        Ok((hits, stop))
    })?;
    if fuzzy {
        let pattern = Pattern::new(
            query,
            if options.case {
                CaseMatching::Respect
            } else {
                CaseMatching::Ignore
            },
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = vec![];
        results.sort_by_cached_key(|hit| {
            std::cmp::Reverse(pattern.score(Utf32Str::new(&hit.preview, &mut buf), &mut matcher))
        });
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
    Ok(results)
}
