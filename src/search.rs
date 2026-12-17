use crate::git::{self, Snapshot};
use anyhow::{Result, ensure};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use std::{
    io::{BufRead, BufReader},
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub line: Option<usize>,
    pub preview: String,
    pub base: bool,
}
impl Hit {
    pub fn file(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            line: None,
            preview: String::new(),
            base: false,
        }
    }
}

pub fn files(s: &Snapshot, query: &str, base: bool, cancel: impl Fn() -> bool) -> Vec<Hit> {
    let (query, line) = query
        .rsplit_once(':')
        .and_then(|(q, n)| Some((q, n.parse::<usize>().ok()?.saturating_sub(1))))
        .map_or((query, None), |(q, n)| (q, Some(n)));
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

pub fn grep(
    s: &Snapshot,
    query: &str,
    base: bool,
    definition: bool,
    fuzzy: bool,
    cancel: impl Fn() -> bool,
) -> Result<Vec<Hit>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    let mut c = git::git(&s.root);
    c.args(["grep", "--threads=4", "-n", "-z", "-I", "--no-color"]);
    let rev = if base {
        Some(&s.left)
    } else {
        s.right.as_ref()
    };
    if rev.is_none() {
        c.args(["--untracked", "--exclude-standard"]);
    }
    if definition {
        c.args(["-E", "-e", &declaration(query)]);
    } else if fuzzy {
        let expr = query
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| regex::escape(&c.to_string()))
            .collect::<Vec<_>>()
            .join(".*");
        c.args(["-i", "-E", "-e", &expr]);
    } else {
        c.args(["-i", "-F", "-e", query]);
    }
    c.args(rev).arg("--");
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let out = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(32);
    let reader = std::thread::spawn(move || {
        let mut r = BufReader::new(out);
        loop {
            let mut path = vec![];
            let mut num = vec![];
            let mut text = vec![];
            if r.read_until(0, &mut path).unwrap_or_default() == 0
                || r.read_until(0, &mut num).unwrap_or_default() == 0
                || r.read_until(b'\n', &mut text).unwrap_or_default() == 0
            {
                break;
            }
            path.pop();
            num.pop();
            text.truncate(4096);
            if tx.send((path, num, text)).is_err() {
                break;
            }
        }
    });
    let mut results = vec![];
    let mut stopped = false;
    loop {
        if cancel() || results.len() >= if fuzzy { 3000 } else { 300 } {
            stopped = true;
            let _ = child.kill();
            break;
        }
        let (p, n, text) = match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(row) => row,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => continue,
        };
        let path = String::from_utf8_lossy(&p);
        let path = if rev.is_some() {
            path.split_once(':').map_or(&*path, |(_, p)| p)
        } else {
            &*path
        };
        let line = String::from_utf8_lossy(&n)
            .parse::<usize>()?
            .saturating_sub(1);
        let preview = String::from_utf8_lossy(&text)
            .trim()
            .chars()
            .take(400)
            .collect::<String>();
        results.push(Hit {
            path: path.into(),
            line: Some(line),
            preview,
            base,
        });
    }
    drop(rx);
    let status = child.wait()?;
    let _ = reader.join();
    ensure!(
        stopped || status.success() || status.code() == Some(1),
        "Git search failed ({status})"
    );
    if fuzzy {
        let pattern = Pattern::new(
            query,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = vec![];
        results.sort_by_cached_key(|hit| {
            std::cmp::Reverse(pattern.score(Utf32Str::new(&hit.preview, &mut buf), &mut matcher))
        });
        results.truncate(300);
    }
    Ok(results)
}
