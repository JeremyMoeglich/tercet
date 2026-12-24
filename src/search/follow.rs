//! Keep a list of places while the files around it change. Only the text of
//! their lines was kept, so that is how each one is found again.
use super::*;
use crate::document::Comparison;
use std::collections::{BTreeMap, HashSet};

/// Where each place is now and whether the comparison changed it. None if its
/// name no longer stands there. A hit comes with the number of lines below it
/// that belong to it.
pub fn follow(
    root: &Path,
    comparison: Option<&Snapshot>,
    places: &[(Hit, usize)],
    cancel: impl Fn() -> bool,
) -> Vec<Option<(Hit, bool)>> {
    let mut groups = BTreeMap::<&str, Vec<usize>>::new();
    for (i, (hit, _)) in places.iter().enumerate() {
        groups.entry(&hit.path).or_default().push(i);
    }
    let mut found = vec![None; places.len()];
    let mut versions = comparison.map(Versions::new);
    let text = |source: Result<Source>| {
        let data = source?.all()?;
        let text = String::from_utf8_lossy(&data);
        anyhow::Ok(text.trim_start_matches('\u{feff}').to_owned())
    };
    for (path, group) in groups {
        if cancel() {
            break;
        }
        let hits: Vec<_> = group.iter().map(|&i| &places[i].0).collect();
        let now = match &mut versions {
            Some(versions) if !hits[0].disk => versions.read(false, path, &cancel),
            _ => Source::disk(root, path),
        };
        let Ok(now) = text(now) else {
            continue;
        };
        let change = hits[0].change(comparison);
        let old = change
            .zip(versions.as_mut())
            .and_then(|(change, versions)| match change.kind {
                'A' => Some(String::new()),
                _ => text(versions.read(true, path, &cancel)).ok(),
            });
        let edits: Vec<_> = old.map_or(vec![], |old| {
            let diff = Comparison::Exact.diff(old.as_bytes(), now.as_bytes());
            let after = diff.hunks().map(|h| h.after);
            after.map(|r| r.start as usize..r.end as usize).collect()
        });
        for (&i, hit) in group.iter().zip(locate(&now, &hits)) {
            found[i] = hit.map(|hit| {
                let first = hit.line.unwrap_or(0);
                let last = first + places[i].1;
                let touched = edits.iter().any(|r| match r.is_empty() {
                    // Lines can also be missing between two others.
                    true => first < r.start && r.start <= last,
                    false => first < r.end && r.start <= last,
                });
                (hit, touched)
            });
        }
    }
    found
}

// An edited line can move this far, if what follows the name still begins the
// same way. A call then never turns into the import above it.
const NEAR: usize = 3;
// How much to compare for one name in one file.
const PAIRS: usize = 1 << 20;

// The best matches go first: unchanged lines, then those that kept one side of
// the name, then whatever is near. The closest wins.
fn locate(text: &str, hits: &[&Hit]) -> Vec<Option<Hit>> {
    let mut names = BTreeMap::<&str, Vec<usize>>::new();
    for (i, hit) in hits.iter().enumerate() {
        names.entry(name(hit)).or_default().push(i);
    }
    let mut found = vec![None; hits.len()];
    for (name, group) in names {
        let places = occurrences(text, name);
        let at = |h: &Hit| (h.line, h.column);
        let mut pairs = vec![];
        let mut rest = vec![];
        for i in group {
            match places.binary_search_by_key(&at(hits[i]), at) {
                Ok(n) if sides(&places[n]) == sides(hits[i]) => pairs.push((0, 0, 0, i, n)),
                _ => rest.push(i),
            }
        }
        if rest.len() * places.len() > PAIRS {
            for i in rest.drain(..) {
                found[i] = Some(hits[i].clone());
            }
        }
        for i in rest {
            for (n, place) in places.iter().enumerate() {
                let lines = place.line.unwrap_or(0).abs_diff(hits[i].line.unwrap_or(0));
                if let Some(rank) = rank(hits[i], place, name, lines) {
                    let columns = place.column.abs_diff(hits[i].column);
                    pairs.push((rank, lines, columns, i, n));
                }
            }
        }
        pairs.sort_unstable();
        let (mut used, mut done) = (HashSet::new(), HashSet::new());
        pairs.retain(|&(.., i, n)| {
            let free = !done.contains(&i) && !used.contains(&n);
            free && done.insert(i) && used.insert(n)
        });
        // Equal lines keep their order, and so do edited ones. The closest is
        // the wrong one after several of them moved together.
        let mut equal = BTreeMap::<_, [Vec<usize>; 2]>::new();
        for (rank, .., i, n) in pairs {
            let key = (rank == 0).then(|| sides(hits[i]));
            let [old, new] = equal.entry(key).or_default();
            old.push(i);
            new.push(n);
        }
        for [mut old, mut new] in equal.into_values() {
            old.sort_by_key(|&i| at(hits[i]));
            new.sort_unstable();
            for (i, n) in old.into_iter().zip(new) {
                let Hit { line, column, .. } = places[n];
                found[i] = Some(Hit {
                    line,
                    column,
                    preview: places[n].preview.clone(),
                    mark: places[n].mark.clone(),
                    ..hits[i].clone()
                });
            }
        }
    }
    found
}

fn rank(old: &Hit, new: &Hit, name: &str, lines: usize) -> Option<usize> {
    let ((before, after), (new_before, new_after)) = (sides(old), sides(new));
    match (before == new_before, after == new_after) {
        (true, true) => Some(0),
        (true, _) if !before.is_empty() => Some(1),
        (_, true) if after.len() > name.len() => Some(1),
        _ => {
            let next = |rest: &str| rest[name.len()..].chars().next();
            (lines <= NEAR && next(after) == next(new_after)).then_some(2)
        }
    }
}

// The line before the name, and from the name on.
fn sides(hit: &Hit) -> (&str, &str) {
    let start = hit.mark.as_ref().map_or(0, |m| m.start);
    hit.preview.split_at(start)
}

// A literal without a name is known by its brace.
fn name(hit: &Hit) -> &str {
    match &hit.mark {
        Some(mark) if !mark.is_empty() => &hit.preview[mark.clone()],
        _ => {
            let rest = sides(hit).1;
            &rest[..rest.chars().next().map_or(0, char::len_utf8)]
        }
    }
}

fn occurrences(text: &str, name: &str) -> Vec<Hit> {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let named = name.starts_with(word);
    let mut found = vec![];
    for (n, line) in text.lines().enumerate().filter(|_| !name.is_empty()) {
        let (mut column, mut counted) = (0, 0);
        for (at, _) in line.match_indices(name) {
            let end = at + name.len();
            if named && (line[..at].ends_with(word) || line[end..].starts_with(word)) {
                continue;
            }
            column += crate::pages::utf16_units(&line.as_bytes()[counted..at]);
            counted = at;
            let mut hit = Hit {
                line: Some(n),
                column,
                ..Hit::file("")
            };
            preview(&mut hit, line.as_bytes(), at..if named { end } else { at });
            found.push(hit);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    // Follow every ‹name› to where it is now, as "line:column".
    fn moved(old: &str, new: &str) -> Vec<String> {
        let text = old.replace(['‹', '›'], "");
        let mut hits = vec![];
        for (n, line) in old.lines().enumerate() {
            for (nth, (at, _)) in line.match_indices('‹').enumerate() {
                let name = line[at..]
                    .trim_start_matches('‹')
                    .split('›')
                    .next()
                    .unwrap();
                let at = line[..at].replace(['‹', '›'], "").len();
                let named = name.starts_with(char::is_alphabetic);
                let line = text.lines().nth(n).unwrap();
                let mut hit = Hit {
                    line: Some(n),
                    column: line[..at].encode_utf16().count(),
                    ..Hit::file(format!("{nth}"))
                };
                let end = if named { at + name.len() } else { at };
                preview(&mut hit, line.as_bytes(), at..end);
                hits.push(hit);
            }
        }
        let places = locate(new, &hits.iter().collect::<Vec<_>>());
        let place = |h: Hit| format!("{}:{}", h.line.unwrap(), h.column);
        let places = places.into_iter();
        places.map(|h| h.map_or("-".into(), place)).collect()
    }

    #[test]
    fn a_use_is_followed_through_edits_until_its_name_is_gone() {
        let calls = "‹go›(1);\n‹go›(1);\n\n‹go›(1);\n";
        // Equal lines that move together stay in order.
        assert_eq!(
            moved(calls, "use x;\ngo(1);\ngo(1);\n\ngo(1);\n"),
            ["1:0", "2:0", "4:0"]
        );
        assert_eq!(
            moved(calls, "go(1, 2);\ngo(1);\n\ngo(1);\n"),
            ["0:0", "1:0", "3:0"]
        );
        assert_eq!(
            moved(calls, "run(1);\ngo(1);\n\ngo(1);\n"),
            ["-", "1:0", "3:0"]
        );
        assert_eq!(moved("‹go›(1);\n", "golf(1); // forgo(1);\n"), ["-"]);
        let import = "import { go } from 'go';\n\n";
        assert_eq!(moved("‹go›(1);\n", &format!("{import}go(1, 2);")), ["2:0"]);
        assert_eq!(moved("‹go›(1);\n", &format!("{import}run(1);")), ["-"]);
        // Far away, some of the line has to be left.
        let far = "\n".repeat(9);
        let call = "let a = ‹go›(1);\n";
        assert_eq!(moved(call, &format!("{far}  let a = go(2);")), ["9:10"]);
        assert_eq!(moved(call, &format!("{far}let b = go(2);")), ["-"]);
        // Several on a line, after a character of two UTF-16 units.
        let nested = "/*🪶*/ ‹go›(‹go›(1));";
        assert_eq!(moved(nested, "run; /*🪶*/ go(go(2));"), ["0:12", "0:15"]);
        // A literal that has no name.
        assert_eq!(moved("f(‹{›‹x›: 1 });", "\nf({ x: 1, y: 2 });")[0], "1:2");
    }

    #[test]
    fn a_use_is_touched_by_any_line_of_its_call() -> Result<()> {
        use crate::git::{Compare, index};
        use tercet_repo::fixtures::{commit, init};
        let dir = init();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "go(\n1,\n2,\n);\ngo(\n1,\n);\ngo();\n")?;
        commit(root);
        std::fs::write(
            root.join("a.rs"),
            "go(\n1,\n);\ngo(\n1,\n);\ngo();\nnew();\n",
        )?;
        std::fs::write(root.join("b.rs"), "go();\n")?;
        let s = index(root, &Compare::since("HEAD"))?.snapshot;
        let place = |path: &str, line, below| {
            let mut hit = Hit {
                line: Some(line),
                ..Hit::file(path)
            };
            preview(&mut hit, b"go();", 0..2);
            (hit, below)
        };
        let mut places = [
            place("a.rs", 0, 2),
            place("a.rs", 3, 2),
            place("a.rs", 6, 0),
            place("b.rs", 0, 0),
            place("gone.rs", 0, 0),
        ];
        for disk in [false, true] {
            places.iter_mut().for_each(|(hit, _)| hit.disk = disk);
            let found = follow(root, Some(&s), &places, || false);
            let touched: Vec<_> = found.iter().map(|f| f.as_ref().map(|f| f.1)).collect();
            assert_eq!(
                touched,
                [Some(true), Some(false), Some(false), Some(true), None]
            );
        }
        Ok(())
    }
}
