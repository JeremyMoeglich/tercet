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
    // The comma that came with a new name says little in a list, and neither
    // does punctuation around an edit that stayed as it was.
    fn brief(&self) -> Self {
        let mut sides = self.0.each_ref().map(AsRef::as_ref);
        let one_sided = sides.contains(&"");
        let separator = |c| matches!(c, ',' | ';' | ' ');
        if let Some(name) = sides.iter_mut().find(|s| one_sided && !s.is_empty()) {
            let end = |c| separator(c) || matches!(c, '.' | ':');
            *name = name.trim_start_matches(separator).trim_end_matches(end);
        }
        while let [Some(c), Some(d)] = sides.map(|s| s.chars().next_back())
            && c == d
            && separator(c)
        {
            sides = sides.map(|s| &s[..s.len() - 1]);
        }
        Self(sides.map(Into::into))
    }

    // A rename often covers a_b, a-b, AB and Ab at the same time.
    fn key(&self) -> Self {
        let brief = self.brief();
        let fold = |s: &str| {
            let letter = |c: Option<char>| c.is_some_and(char::is_alphabetic);
            // What a new name is reached through.
            let s = if brief.0.iter().any(|s| s.is_empty()) {
                s.strip_prefix('.').unwrap_or(s).trim_start_matches(':')
            } else {
                s
            };
            let mut last = None;
            let mut rest = s.chars();
            let mut out = String::new();
            while let Some(c) = rest.next() {
                if !(matches!(c, '_' | '-') && letter(last) && letter(rest.clone().next())) {
                    out.extend(c.to_lowercase());
                }
                last = Some(c);
            }
            out.into()
        };
        let key = Self(brief.0.each_ref().map(|s| fold(s)));
        if key.0[0] == key.0[1] { brief } else { key }
    }

    // A row has a single line.
    fn name(&self) -> String {
        let text = self.brief().to_string();
        text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
    }
}

/// The tokens on both sides that differ, or their surroundings with them.
type Hunk = [Range<usize>; 2];

fn starts(h: &Hunk) -> [usize; 2] {
    h.each_ref().map(|r| r.start)
}

fn ends(h: &Hunk) -> [usize; 2] {
    h.each_ref().map(|r| r.end)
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
    fn space(&self, i: usize) -> &'a str {
        let start = i.checked_sub(1).map_or(0, |i| self.tokens[i].range.end);
        let next = self.tokens.get(i);
        &self.text[start..next.map_or(self.text.len(), |t| t.range.start)]
    }

    fn slice(&self, r: &Range<usize>) -> &'a str {
        if r.is_empty() {
            return "";
        }
        &self.text[self.tokens[r.start].range.start..self.tokens[r.end - 1].range.end]
    }

    // Its lines are indented as far as they are from the first one.
    fn text(&self, r: &Range<usize>) -> Box<str> {
        let text = self.slice(r);
        if !text.contains('\n') {
            return text.into();
        }
        let start = self.tokens[r.start].range.start;
        let line = &self.text[self.text[..start].rfind('\n').map_or(0, |i| i + 1)..];
        let indent = &line[..line.len() - line.trim_start().len()];
        text.replace(&format!("\n{indent}"), "\n").into()
    }
}

// A formatter breaks and joins lines around a longer or shorter name,
// next to some punctuation. Any other difference in space could mean
// something, also at either end of the text.
fn reflowed(sides: &[Side; 2], at: [usize; 2]) -> bool {
    let breaks = [0, 1].map(|i| sides[i].space(at[i]).contains('\n'));
    let wraps = |i: usize| {
        let Side { text, tokens } = &sides[i];
        let Some(last) = at[i].checked_sub(1).map(|n| &tokens[n]) else {
            return false;
        };
        let Some(next) = tokens.get(at[i]) else {
            return false;
        };
        // Joining a line to a comment hides it.
        let line = text[..last.range.end]
            .rsplit('\n')
            .next()
            .unwrap_or_default();
        !comments(line) && !(last.text.ends_with(word) && next.text.starts_with(word))
    };
    breaks[0] != breaks[1] && wraps(0) && wraps(1)
}

fn spaced(sides: &[Side; 2], at: [usize; 2]) -> bool {
    sides[0].space(at[0]) == sides[1].space(at[1]) || reflowed(sides, at)
}

// Whether what follows on the same line could be part of a comment.
fn comments(line: &str) -> bool {
    ["//", "#", "--"].iter().any(|mark| line.contains(mark))
}

// An edit says nothing about the text on either side of it. That has to keep
// its lines and their indentation.
fn undisturbed(sides: &[Side; 2], h: &Hunk) -> bool {
    let (front, back) = (starts(h), ends(h));
    let Some(i) = h.iter().position(Range::is_empty) else {
        return spaced(sides, front) && spaced(sides, back);
    };
    if sides[i].text.is_empty() {
        return true;
    }
    // There was one space where the inserted piece now has two. What follows
    // it stays on its line, or on the one that the piece now begins.
    let space = sides[i].space(front[i]);
    let [first, last] = [front, back].map(|at| sides[1 - i].space(at[1 - i]));
    if front != [0; 2] && !space.contains('\n') {
        return (!first.contains('\n') || reflowed(sides, front))
            && (!last.contains('\n') || reflowed(sides, back));
    }
    let indent = space.rsplit('\n').next();
    if last.contains('\n') {
        (first == space || last == space) && last.rsplit('\n').next() == indent
    } else {
        first == space
    }
}

// The same insertion next to a repeated token can be placed in several
// ways, "a, " or ", a". Settle on one, preferably from a space on and not
// from within a string.
fn settle(sides: &[Side; 2], h: &mut Hunk, within: Hunk) {
    let i = usize::from(h[0].is_empty());
    if !h[1 - i].is_empty() {
        return;
    }
    let t = &sides[i].tokens;
    let shift = |h: &mut Hunk, back: bool| {
        for r in h {
            *r = if back {
                r.start - 1..r.end - 1
            } else {
                r.start + 1..r.end + 1
            };
        }
    };
    while h[i].start > within[i].start && t[h[i].start - 1].text == t[h[i].end - 1].text {
        shift(h, true);
    }
    let rank = |r: &Range<usize>| {
        let space = sides[i].space(r.start);
        let quote = |t: &&Token| matches!(t.text, "\"" | "'" | "`");
        let quotes = t[..r.start].iter().filter(quote).count();
        let space = (!space.is_empty()) as u8 + space.contains('\n') as u8;
        (space, quotes.is_multiple_of(2))
    };
    let mut best = h.clone();
    while h[i].end < within[i].end && t[h[i].start].text == t[h[i].end].text {
        shift(h, false);
        if rank(&h[i]) >= rank(&best[i]) {
            best = h.clone();
        }
    }
    *h = best;
}

// Take in the same surroundings on both sides, with any other hunk there, up
// to where both meet the given space.
fn widen(sides: &[Side; 2], hunks: &[Hunk], k: usize, stop: impl Fn(&str) -> bool) -> Hunk {
    let stops = |at: [usize; 2]| stop(sides[0].space(at[0])) && stop(sides[1].space(at[1]));
    let mut start = starts(&hunks[k]);
    let mut above = hunks[..k].iter().rev().peekable();
    while start != [0; 2] && !stops(start) {
        start = match above.next_if(|h| ends(h) == start) {
            Some(h) => starts(h),
            None => start.map(|n| n - 1),
        };
    }
    let mut end = ends(&hunks[k]);
    let mut below = hunks[k + 1..].iter().peekable();
    while end != sides.each_ref().map(|s| s.tokens.len()) && !stops(end) {
        end = match below.next_if(|h| starts(h) == end) {
            Some(h) => ends(h),
            None => end.map(|n| n + 1),
        };
    }
    [start[0]..end[0], start[1]..end[1]]
}

fn holds(outer: &Hunk, inner: &Hunk) -> bool {
    let within = |(a, b): (&Range<usize>, &Range<usize>)| a.start <= b.start && b.end <= a.end;
    outer.iter().zip(inner).all(within)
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

// Whether an edit can be understood without the text around it. It shouldn't
// end within a string, open a bracket or turn what follows into a comment.
fn clear(sides: &[Side; 2], h: &Hunk) -> bool {
    let depth = |s: &str| {
        let count = |set: [char; 3]| s.matches(set).count() as isize;
        count(['(', '[', '{']) - count([')', ']', '}'])
    };
    let whole = |i: usize| {
        let ends = h[i].end == sides[i].tokens.len() || sides[i].space(h[i].end).contains('\n');
        let text = sides[i].slice(&h[i]);
        text.matches(['"', '`']).count().is_multiple_of(2) && (ends || !comments(text))
    };
    let edit = [0, 1].map(|i| sides[i].slice(&h[i]));
    let telling = edit.iter().any(|s| telling(s));
    telling && depth(edit[0]) == depth(edit[1]) && whole(0) && whole(1)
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
    let mut hunks: Vec<Hunk> = diff
        .hunks()
        .map(|h| [h.before, h.after].map(|r| r.start as usize..r.end as usize))
        .collect();
    for k in 0..hunks.len() {
        // Leave a token between any two of them.
        let from = k
            .checked_sub(1)
            .map_or([0; 2], |k| ends(&hunks[k]).map(|n| n + 1));
        let to = (hunks.get(k + 1)).map_or(end, |h| starts(h).map(|n| n - 1));
        settle(sides, &mut hunks[k], [from[0]..to[0], from[1]..to[1]]);
        if !undisturbed(sides, &hunks[k]) {
            return None;
        }
    }
    // Everything in between stayed as it was.
    let mut at = [0; 2];
    let mut next = hunks.iter().peekable();
    loop {
        if let Some(h) = next.next_if(|h| starts(h) == at) {
            at = ends(h);
        } else if !spaced(sides, at) {
            return None;
        }
        if at == end {
            break;
        }
        at = at.map(|n| n + 1);
    }
    let mut named: Vec<Hunk> = vec![];
    for (k, h) in hunks.iter().enumerate() {
        // A list spread over several lines gains a comma at its end.
        let i = usize::from(h[0].is_empty());
        if h[1 - i].is_empty() && sides[i].slice(&h[i]) == "," {
            let next = sides[i].tokens.get(h[i].end).map(|t| t.text);
            if matches!(next, Some(")" | "]" | "}" | ">"))
                && sides[i].space(h[i].end).contains('\n')
                && reflowed(sides, ends(h))
            {
                continue;
            }
        }
        let mut edit = h.clone();
        if !clear(sides, &edit) {
            edit = widen(sides, &hunks, k, |space| !space.is_empty());
        }
        if !clear(sides, &edit) {
            edit = widen(sides, &hunks, k, |space| space.contains('\n'));
        }
        // Wider edits speak for the ones they took in.
        while named.pop_if(|e| holds(&edit, e)).is_some() {}
        if !named.last().is_some_and(|e| holds(e, &edit)) {
            named.push(edit);
        }
    }
    for h in &named {
        let edit = Edit([0, 1].map(|i| sides[i].text(&h[i])));
        if !edit.0.iter().any(|s| telling(s)) || edit.0.iter().any(|s| s.len() > NAME) {
            return None;
        }
        found.insert(edit);
    }
    Some(!named.is_empty())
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
        let mut found = BTreeSet::new();
        if sides[0] != sides[1] {
            let [Ok(old), Ok(new)] = sides.map(std::str::from_utf8) else {
                return None;
            };
            found = edits(old, new)?;
        }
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
            .map(|(e, _)| e.name())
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
        Some(found.iter().map(Edit::name).collect::<Vec<_>>())
    };
    for (old, new, names) in [
        ("use a::store;\n", "use a::rows;\n", &["store → rows"][..]),
        ("f(id, row, x)\n", "f(id, x)\n", &["− row"]),
        ("f('row', 'x')\n", "f('x')\n", &["− 'row'"]),
        ("f(\n    id,\n)\n", "f(\n    id,\n    now,\n)\n", &["+ now"]),
        // The formatter wrapped the longer line.
        (
            "go(ab, cd)\n",
            "travel(\n    ab,\n    cd,\n)\n",
            &["go → travel"],
        ),
        // What a value belongs to is part of the edit.
        ("on: true,\n", "on: false,\n", &["on: true → on: false"]),
        ("wait(1)\n", "wait(2)\n", &["wait(1) → wait(2)"]),
        ("x = 1\n", "x = 1;\n", &[]),
        ("name = 1\n", "name = 1;\n", &["name = 1 → name = 1;"]),
        (
            "a: string;\n",
            "a: string | null;\n",
            &["string → string | null"],
        ),
        (
            "'a'\n\"use it\"\n",
            "'a'\n\"use it\";\n",
            &["\"use it\" → \"use it\";"],
        ),
        ("    // go();\n", "    go();\n", &["// go() → go()"]),
        ("go();\n", "// off go();\n", &["go() → // off go()"]),
        (
            "return a + one\n",
            "return (a + one)\n",
            &["return a + one → return (a + one)"],
        ),
        (
            "f(1)(2, go)\n",
            "f(3)(4, go)\n",
            &["f(1)(2, go) → f(3)(4, go)"],
        ),
        (
            "let is = a < b;\n",
            "let is = a <= b;\n",
            &["let is = a < b → let is = a <= b"],
        ),
    ] {
        assert_eq!(named(old, new).unwrap_or_default(), names, "{new}");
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
        // An insertion doesn't pull code into a comment or out of it.
        ("on() // why\ngo()\n", "on() // why not go()\n"),
        ("on() // why go()\n", "on() // why not\ngo()\n"),
    ] {
        assert_eq!(named(old, new), None, "{new}");
    }
    let long = format!("{}\n", "word ".repeat(40));
    assert_eq!(named("", &long), None);
}

// Doing what the names say somewhere in the old text has to lead to the new one.
#[test]
fn the_names_account_for_every_difference() {
    fn pieces(text: &str) -> Vec<&str> {
        let mut found = vec![];
        for (i, line) in text.split('\n').enumerate() {
            found.extend((i > 0).then_some("\n"));
            found.extend(Side::new(line).tokens.iter().map(|t| t.text));
        }
        found
    }
    // Next to punctuation, but not after a comment, a line can be wrapped. The
    // last one of a list then gains a comma.
    let wraps = |text: &[&str], at: usize| {
        let line = text[..at].rsplit(|t| *t == "\n").next().unwrap();
        let ends = [at.checked_sub(1), Some(at + 1)].map(|i| text.get(i?));
        let after = text.iter().skip(at + 1).find(|t| **t != "\n");
        text[at..].starts_with(&[",", "\n"]) && after == Some(&")")
            || text.get(at) == Some(&"\n")
                && ends.iter().all(Option::is_some)
                && ends.iter().flatten().any(|t| !t.contains(word))
                && !line.windows(2).any(|w| w == ["/", "/"])
    };
    // Where a side ends up. A name may leave out what separates it.
    let ends = |text: &[&str], name: &[&str], alone: bool| {
        let extra = |text: &[&str]| {
            let separator = |t: &&&str| [",", ";", ".", ":", "\n"].contains(*t);
            let n = text.iter().take_while(separator).count();
            if alone && !name.is_empty() { n } else { 0 }
        };
        let starts = (0..=extra(text)).filter(|&n| text[n..].starts_with(name));
        let ends = starts.flat_map(|n| {
            let end = n + name.len();
            end..=end + extra(&text[end..])
        });
        ends.collect::<Vec<_>>()
    };
    let follows = |old: &[&str], new: &[&str], names: &[[Vec<&str>; 2]]| {
        let mut reached = vec![vec![false; new.len() + 1]; old.len() + 1];
        reached[0][0] = true;
        for i in 0..=old.len() {
            for j in 0..=new.len() {
                if !reached[i][j] {
                    continue;
                }
                if i < old.len() && old.get(i) == new.get(j) {
                    reached[i + 1][j + 1] = true;
                }
                if wraps(old, i) {
                    reached[i + 1][j] = true;
                }
                if wraps(new, j) {
                    reached[i][j + 1] = true;
                }
                for [from, to] in names {
                    let alone = from.is_empty() || to.is_empty();
                    for x in ends(&old[i..], from, alone) {
                        for y in ends(&new[j..], to, alone) {
                            reached[i + x][j + y] = true;
                        }
                    }
                }
            }
        }
        reached[old.len()][new.len()]
    };
    let words = [
        "go", "rows", "x", "\"", "'", "1", "2", "null", "(", ")", ",", ";", "//", "|", "!", ".",
        " ", " ", " ", "\n",
    ];
    let mut seed = 77u32;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 16) as usize % n
    };
    let mut named = 0;
    for _ in 0..40_000 {
        let mut text: Vec<_> = (0..2 + random(12))
            .map(|_| words[random(words.len())])
            .collect();
        let old = text.concat() + "\n";
        for _ in 0..1 + random(3) {
            let at = random(text.len());
            let end = at + random(2);
            let new = (0..random(3)).map(|_| words[random(words.len())]);
            text.splice(at..end, new.collect::<Vec<_>>());
            text.push(" ");
        }
        let new = text.concat().trim_end_matches(' ').to_owned() + "\n";
        let Some(found) = edits(&old, &new) else {
            continue;
        };
        named += 1;
        let names: Vec<_> = found.iter().map(Edit::brief).collect();
        let names: Vec<_> = names
            .iter()
            .map(|e| e.0.each_ref().map(|s| pieces(s)))
            .collect();
        let [a, b] = [&old, &new].map(|s| pieces(s));
        assert!(follows(&a, &b, &names), "{old:?} {new:?} {found:?}");
    }
    assert!(named > 5_000, "{named}");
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

    // A sign doesn't separate words, and a path isn't a separator.
    let key = |old, new| edits(old, new).unwrap().pop_first().unwrap().key();
    assert_ne!(key("at(-1)", "at(2)"), key("at(1)", "at(2)"));
    assert_ne!(key("'./a'", "'@/lib/a'"), key("'/a'", "'@/lib/a'"));
    assert_eq!(key("a()", "a.go()"), key("a(b)", "a(b, go)"));
    // An image that moved along holds nothing else.
    let bytes: [&[u8]; 2] = [b"\xff\0"; 2];
    let moved = File::new("rows/g.ts", &renamed, bytes, None).unwrap();
    assert_eq!(moved.edits, edits("store/g.ts", "rows/g.ts").unwrap());
    assert!(File::new("rows/g.ts", &renamed, [b"\xff\0", b"\xff\x01"], None).is_none());
}
