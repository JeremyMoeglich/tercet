//! Many files of a large change often repeat one edit, such as a renamed
//! import. Find those files, so the list can fold them into one row. A
//! file belongs there only if the row can name everything it changes.
use crate::{
    document::Comparison,
    git::{Change, GITLINK, SYMLINK, Snapshot},
};
use imara_diff::{Algorithm, Diff, InternedInput};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    ops::Range,
    sync::Arc,
};

// Fewer files are as quick to read as the row that would replace them.
const FILES: usize = 4;
// The name of a row stays something you can take in.
const NAMES: usize = 4;
const NAME: usize = 120;
// Beyond these a file certainly has changes of its own.
const TOKENS: usize = 4000;
const EDITS: usize = 32;

/// Removed text and what took its place. Either can be empty.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edit([Box<str>; 2]);

impl fmt::Display for Edit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0.each_ref().map(AsRef::as_ref) {
            ["", new] => write!(f, "+ {new}"),
            [old, ""] => write!(f, "− {old}"),
            [old, new] => write!(f, "{old} → {new}"),
        }
    }
}

impl Edit {
    // The separator that came with a name says little in a list.
    fn brief(&self) -> Self {
        let one_sided = self.0.iter().any(|s| s.is_empty());
        let separator = |c| matches!(c, ',' | ';' | ' ') || one_sided && matches!(c, '.' | ':');
        Self(self.0.each_ref().map(|s| match s.trim_matches(separator) {
            "" => s.clone(),
            name => name.into(),
        }))
    }

    // A rename often covers a_b, a-b, AB and Ab at the same time.
    fn key(&self) -> Self {
        let brief = self.brief();
        let fold = |s: &str| s.to_lowercase().replace(['_', '-'], "").into();
        let key = Self(brief.0.each_ref().map(|s| fold(s)));
        if key.0[0] == key.0[1] { brief } else { key }
    }
}

struct Token<'a> {
    text: &'a str,
    range: Range<usize>,
}

struct Side<'a> {
    text: &'a str,
    tokens: Vec<Token<'a>>,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

impl<'a> Side<'a> {
    fn new(text: &'a str) -> Self {
        let mut tokens = vec![];
        let mut at = 0;
        while tokens.len() <= TOKENS
            && let Some(c) = text[at..].chars().next()
        {
            let rest = &text[at..];
            let len = if word(c) {
                rest.find(|c| !word(c)).unwrap_or(rest.len())
            } else {
                c.len_utf8()
            };
            if !c.is_whitespace() {
                tokens.push(Token {
                    text: &rest[..len],
                    range: at..at + len,
                });
            }
            at += len;
        }
        Self { text, tokens }
    }

    // The space in front of a token, or at the end.
    fn gap(&self, i: usize) -> Range<usize> {
        let start = i.checked_sub(1).map_or(0, |i| self.tokens[i].range.end);
        let end = self
            .tokens
            .get(i)
            .map_or(self.text.len(), |t| t.range.start);
        start..end
    }

    fn slice(&self, r: &Range<usize>) -> &'a str {
        if r.is_empty() {
            return "";
        }
        &self.text[self.tokens[r.start].range.start..self.tokens[r.end - 1].range.end]
    }

    // The same text up to where either end meets the given characters.
    fn around(&self, r: &Range<usize>, stop: impl Fn(char) -> bool) -> &'a str {
        let start = self.gap(r.start).end;
        let end = if r.is_empty() {
            start
        } else {
            self.tokens[r.end - 1].range.end
        };
        let before = self.text[..start].trim_end_matches(|c| !stop(c)).len();
        let after = &self.text[end..];
        &self.text[before..end + after.find(stop).unwrap_or(after.len())]
    }
}

// A formatter breaks and joins lines around a longer or shorter name,
// next to some punctuation. Any other difference in space could mean
// something, also at either end of the text.
fn reflowed(sides: &[Side; 2], gaps: [Range<usize>; 2]) -> bool {
    let breaks = [0, 1].map(|i| sides[i].text[gaps[i].clone()].contains('\n'));
    if breaks[0] == breaks[1] {
        return false;
    }
    let i = usize::from(breaks[0]);
    let before = &sides[i].text[..gaps[i].start];
    let after = &sides[i].text[gaps[i].end..];
    let ends = [before.chars().next_back(), after.chars().next()];
    if ends.iter().any(Option::is_none) || ends.iter().flatten().all(|&c| word(c)) {
        return false;
    }
    // Joining a line to a comment hides it.
    let line = before.rsplit('\n').next().unwrap_or_default();
    !["//", "#", "--"].iter().any(|mark| line.contains(mark))
}

// What follows an inserted or removed piece can take over the space in
// front of it, but stays as far from the start of its line.
fn beside(sides: &[Side; 2], gaps: &[Range<usize>; 2]) -> bool {
    let [old, new] = [0, 1].map(|i| {
        let gap = &sides[i].text[gaps[i].clone()];
        let line = gap.rsplit_once('\n').map(|(_, indent)| indent);
        line.or((gaps[i].start == 0).then_some(gap))
    });
    old.is_none() || new.is_none() || old == new || sides.iter().any(|s| s.tokens.is_empty())
}

// The same insertion next to a repeated token can be placed in several
// ways, "a, " or ", a". Settle on one, preferably from a space on.
fn settle(sides: &[Side; 2], h: &mut [Range<usize>; 2], from: usize, to: usize) {
    let i = usize::from(h[0].is_empty());
    if !h[1 - i].is_empty() {
        return;
    }
    let t = &sides[i].tokens;
    let shift = |h: &mut [Range<usize>; 2], back: bool| {
        for r in h {
            *r = if back {
                r.start - 1..r.end - 1
            } else {
                r.start + 1..r.end + 1
            };
        }
    };
    while h[i].start > from && t[h[i].start - 1].text == t[h[i].end - 1].text {
        shift(h, true);
    }
    let rank = |r: &Range<usize>| {
        let gap = &sides[i].text[sides[i].gap(r.start)];
        (!gap.is_empty()) as u8 + gap.contains('\n') as u8
    };
    let mut best = h.clone();
    while h[i].end < to && t[h[i].start].text == t[h[i].end].text {
        shift(h, false);
        if rank(&h[i]) >= rank(&best[i]) {
            best = h.clone();
        }
    }
    *h = best;
}

// A number, a sign or a single letter means nothing on its own.
fn telling(s: &str) -> bool {
    s.split(|c| !word(c)).any(|w| {
        w.len() > 1
            && w.starts_with(|c: char| !c.is_numeric())
            && !["true", "false", "null", "none", "undefined"]
                .iter()
                .any(|v| w.eq_ignore_ascii_case(v))
    })
}

/// Every edit between two texts, or None if they can't all be named.
fn edits(old: &str, new: &str) -> Option<BTreeSet<Edit>> {
    let text = [old, new];
    let mut lines = text.map(|s| s.split_inclusive('\n'));
    let mut line = [0; 2];
    let mut at = [0; 2];
    let mut found = BTreeSet::new();
    for h in Comparison::Exact
        .diff(old.as_bytes(), new.as_bytes())
        .hunks()
    {
        let rows = [h.before, h.after];
        let sides: [Side; 2] = std::array::from_fn(|i| {
            let mut skip = |to: u32| {
                let n = (to - line[i]) as usize;
                line[i] = to;
                at[i] += lines[i].by_ref().take(n).map(str::len).sum::<usize>();
                at[i]
            };
            Side::new(&text[i][skip(rows[i].start)..skip(rows[i].end)])
        });
        if !compare(&sides, &mut found)? || found.len() > EDITS {
            return None;
        }
    }
    Some(found)
}

// Whether the hunk has an edit at all. Otherwise only its layout changed.
fn compare(sides: &[Side; 2], found: &mut BTreeSet<Edit>) -> Option<bool> {
    let end = [0, 1].map(|i| sides[i].tokens.len());
    if end[0] + end[1] > TOKENS {
        return None;
    }
    let mut input = InternedInput::default();
    input.update_before(sides[0].tokens.iter().map(|t| t.text));
    input.update_after(sides[1].tokens.iter().map(|t| t.text));
    let diff = Diff::compute(Algorithm::Myers, &input);
    let mut hunks = diff
        .hunks()
        .map(|h| [h.before, h.after].map(|r| r.start as usize..r.end as usize))
        .chain([end.map(|n| n..n)])
        .peekable();
    let mut named = false;
    let mut done = [0; 2];
    let mut after = false;
    while let Some(mut h) = hunks.next() {
        let last = h[0].start == end[0] && h[1].start == end[1];
        if let Some(next) = hunks.peek() {
            let i = usize::from(h[0].is_empty());
            settle(sides, &mut h, done[i], next[i].start);
        }
        // Removing "x " from "(x y)" takes a space from its neighbour.
        let edge = !last && h.iter().any(Range::is_empty);
        let same = h[0].start - done[0];
        for k in 0..=same {
            let gaps = [0, 1].map(|i| sides[i].gap(done[i] + k));
            if sides[0].text[gaps[0].clone()] != sides[1].text[gaps[1].clone()]
                && !((k == 0 && after || k == same && edge) && beside(sides, &gaps))
                && !reflowed(sides, gaps)
            {
                return None;
            }
        }
        after = edge;
        done = [h[0].end, h[1].end];
        if last {
            break;
        }
        let mut edit = [0, 1].map(|i| sides[i].slice(&h[i]));
        // A list spread over several lines gains a comma at its end.
        let i = usize::from(edit[0].is_empty());
        if edit[1 - i].is_empty() && edit[i] == "," {
            let gaps = [0, 1].map(|i| sides[i].gap(h[i].end));
            let next = sides[i].tokens.get(h[i].end).map(|t| t.text);
            if matches!(next, Some(")" | "]" | "}" | ">")) && reflowed(sides, gaps) {
                continue;
            }
        }
        if !edit.iter().any(|s| telling(s)) {
            edit = [0, 1].map(|i| sides[i].around(&h[i], char::is_whitespace));
        }
        if !edit.iter().any(|s| telling(s)) {
            edit = [0, 1].map(|i| sides[i].around(&h[i], |c| c == '\n'));
        }
        if !edit.iter().any(|s| telling(s)) {
            return None;
        }
        let edit = edit.map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
        if edit.iter().any(|s| s.len() > NAME) {
            return None;
        }
        found.insert(Edit(edit.map(String::into_boxed_str)));
        named = true;
    }
    Some(named)
}

/// One changed file and its edits.
pub struct File<'a> {
    path: &'a str,
    // What was read from disk. Marks belong to these contents.
    version: Option<u64>,
    edits: BTreeSet<Edit>,
}

impl<'a> File<'a> {
    pub fn new(
        path: &'a str,
        change: &Change,
        sides: [&[u8]; 2],
        version: Option<u64>,
    ) -> Option<Self> {
        let [old, new] = change.modes;
        if !matches!(change.kind, 'M' | 'R') || old != new || matches!(new, SYMLINK | GITLINK) {
            return None;
        }
        let [Ok(old), Ok(new)] = sides.map(std::str::from_utf8) else {
            return None;
        };
        let mut found = edits(old, new)?;
        if let Some(from) = &change.old {
            found.extend(edits(from, path)?);
        }
        (!found.is_empty()).then_some(Self {
            path,
            version,
            edits: found,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// Each edit with the number of files that have it, most common first.
    pub edits: Vec<(Edit, usize)>,
    /// The same without variants and separators.
    pub names: Vec<String>,
    files: BTreeMap<String, Option<u64>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Repeats(pub Vec<Arc<Group>>);

impl Repeats {
    pub fn find(files: &[File]) -> Self {
        let mut ids = HashMap::new();
        let mut uses = vec![];
        // Files with the same edits stay together.
        let mut sets: BTreeMap<Vec<usize>, Vec<&File>> = BTreeMap::new();
        for file in files {
            let set: BTreeSet<usize> = file
                .edits
                .iter()
                .map(|e| {
                    let next = ids.len();
                    *ids.entry(e.key()).or_insert(next)
                })
                .collect();
            uses.resize(ids.len(), 0);
            for &id in &set {
                uses[id] += 1;
            }
            sets.entry(set.into_iter().collect())
                .or_default()
                .push(file);
        }
        sets.retain(|set, _| set.iter().all(|&id| uses[id] >= FILES));
        let mut left: Vec<_> = sets.into_iter().collect();
        let mut groups = vec![];
        while let Some(names) = names(&left) {
            let (group, rest) = left
                .into_iter()
                .partition(|(set, _)| set.iter().all(|id| names.contains(id)));
            left = rest;
            let files = group.into_iter().flat_map(|(_, f)| f).collect();
            groups.push(Arc::new(Group::new(files)));
        }
        groups.sort_by_key(|g: &Arc<Group>| std::cmp::Reverse(g.files.len()));
        Self(groups)
    }

    pub fn group(&self, path: &str) -> Option<usize> {
        self.0.iter().position(|g| g.files.contains_key(path))
    }

    pub fn same_files(&self, other: &Self) -> bool {
        let same = |(a, b): (&Arc<Group>, &Arc<Group>)| {
            a.names == b.names && a.files.keys().eq(b.files.keys())
        };
        self.0.len() == other.0.len() && self.0.iter().zip(&other.0).all(same)
    }

    /// The version on disk that was compared.
    pub fn version(&self, path: &str) -> Option<u64> {
        self.0.iter().find_map(|g| *g.files.get(path)?)
    }

    /// Until the files are compared again, only trust the ones that
    /// are still the same change.
    pub fn keep(&mut self, old: &Snapshot, new: &Snapshot) {
        for group in &mut self.0 {
            Arc::make_mut(group)
                .files
                .retain(|p, _| old.changes.get(p) == new.changes.get(p));
        }
    }
}

impl Group {
    fn new(files: Vec<&File>) -> Self {
        let mut count: HashMap<&Edit, usize> = HashMap::new();
        for edit in files.iter().flat_map(|f| &f.edits) {
            *count.entry(edit).or_default() += 1;
        }
        let mut edits: Vec<_> = count.into_iter().map(|(e, n)| (e.clone(), n)).collect();
        edits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut seen = BTreeSet::new();
        let names = edits
            .iter()
            .filter(|(e, _)| seen.insert(e.key()))
            .map(|(e, _)| e.brief().to_string())
            .collect();
        let files = files.iter().map(|f| (f.path.to_owned(), f.version));
        Self {
            edits,
            names,
            files: files.collect(),
        }
    }
}

// Choose the few edits that together explain the most files. All of the
// files share the first one, which names the group.
fn names(sets: &[(Vec<usize>, Vec<&File>)]) -> Option<Vec<usize>> {
    let mut uses: BTreeMap<usize, usize> = BTreeMap::new();
    for (set, files) in sets {
        for &id in set {
            *uses.entry(id).or_default() += files.len();
        }
    }
    let mut leads: Vec<_> = uses.into_iter().filter(|l| l.1 >= FILES).collect();
    leads.sort_by_key(|l| std::cmp::Reverse(l.1));
    let mut best = (FILES - 1, vec![]);
    for (lead, uses) in leads {
        if uses <= best.0 {
            break;
        }
        let mut names = vec![lead];
        let mut rest: Vec<(Vec<usize>, usize)> = sets
            .iter()
            .filter(|(set, _)| set.contains(&lead))
            .map(|(set, files)| (set.clone(), files.len()))
            .collect();
        let mut covered = 0;
        loop {
            for (set, _) in &mut rest {
                set.retain(|id| !names.contains(id));
            }
            rest.retain(|(set, n)| {
                covered += if set.is_empty() { *n } else { 0 };
                !set.is_empty()
            });
            // Prefer the most files for each further name.
            let next = rest
                .iter()
                .filter(|(set, _)| names.len() + set.len() <= NAMES)
                .map(|(set, _)| {
                    let gain = rest
                        .iter()
                        .filter(|(s, _)| s.iter().all(|e| set.contains(e)));
                    (gain.map(|(_, n)| n).sum::<usize>(), set)
                })
                .max_by_key(|&(gain, set)| (gain * NAMES / set.len(), std::cmp::Reverse(set)));
            match next {
                Some((gain, set)) if gain > 1 => names.extend(set.clone()),
                _ => break,
            }
        }
        if covered > best.0 {
            best = (covered, names);
        }
    }
    (!best.1.is_empty()).then_some(best.1)
}

#[test]
fn an_edit_is_named_in_full_or_not_at_all() {
    let named = |old: &str, new: &str| {
        let found = edits(old, new)?;
        Some(found.iter().map(Edit::to_string).collect::<Vec<_>>())
    };
    for (old, new, names) in [
        ("use a::store;\n", "use a::rows;\n", &["store → rows"][..]),
        ("f(id, row, x)\n", "f(id, x)\n", &["− row,"]),
        (
            "f(\n    id,\n)\n",
            "f(\n    id,\n    now,\n)\n",
            &["+ now,"],
        ),
        // The formatter wrapped the longer line.
        (
            "go(ab, cd)\n",
            "travel(\n    ab,\n    cd,\n)\n",
            &["go → travel"],
        ),
        // What a value belongs to is part of the edit.
        ("on: true,\n", "on: false,\n", &["on: true, → on: false,"]),
        ("wait(1)\n", "wait(2)\n", &["wait(1) → wait(2)"]),
        (
            "let is = a < b;\n",
            "let is = a <= b;\n",
            &["let is = a < b; → let is = a <= b;"],
        ),
    ] {
        assert_eq!(named(old, new).unwrap(), names, "{new}");
    }
    for (old, new) in [
        // Space can carry meaning, whether or not something else changed.
        ("if go:\n    a\nb\n", "if go:\n    a\n    b\n"),
        ("go()\n    b\n", "run()\nb\n"),
        ("go(\"a b\", c)\n", "run(\"a  b\", c)\n"),
        ("go() // why\nb()\n", "run() // why b()\n"),
        ("go(\n    a\n    b)\n", "run(a b)\n"),
        ("go(a)", "run(a)\n"),
        ("    go()\n    a\n", "a\n"),
        ("}\n", ")\n"),
    ] {
        assert_eq!(named(old, new), None, "{new}");
    }
    let long = format!("{}\n", "word ".repeat(40));
    assert_eq!(named("", &long), None);
}

#[test]
fn only_files_with_nothing_else_are_grouped() {
    let change = |kind, old: Option<&str>| Change {
        kind,
        old: old.map(Into::into),
        ..Default::default()
    };
    let modified = change('M', None);
    let renamed = change('R', Some("store/g.ts"));
    let mode = Change {
        modes: [0o100644, 0o100755],
        ..modified.clone()
    };
    let old = "import store;\nrun(1);\n";
    let new = "import rows;\nrun(1);\n";
    let also = "import rows;\nrun(2);\n";
    let files = [
        ("a.ts", &modified, old, new),
        ("b.ts", &modified, old, new),
        ("c.ts", &modified, old, also),
        ("d.ts", &modified, "import Store;\n", "import Rows;\n"),
        ("e.ts", &mode, old, new),
        ("rows/g.ts", &renamed, old, new),
        ("h.ts", &modified, "let other = 1;\n", "let another = 1;\n"),
    ];
    let files = files.iter().filter_map(|(path, change, old, new)| {
        File::new(path, change, [old.as_bytes(), new.as_bytes()], Some(7))
    });
    let files: Vec<_> = files.collect();
    let found = Repeats::find(&files);
    assert_eq!(found.0.len(), 1);
    assert_eq!(found.0[0].names, ["store → rows"]);
    let listed: Vec<_> = found.0[0].files.keys().map(String::as_str).collect();
    assert_eq!(listed, ["a.ts", "b.ts", "d.ts", "rows/g.ts"]);
    assert!(Repeats::find(&files[..3]).0.is_empty());
}
