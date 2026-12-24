//! Copy a file or one Git hunk. Let Git quote names and preserve original
//! encodings, line endings, mode bits and missing-newline markers.
use super::{Snapshot, git, raw, stream, worktree_index};
use anyhow::{Context, Result, ensure};
use std::io::{self, BufRead, BufReader, Read, Write};

pub fn write(
    s: &Snapshot,
    path: &str,
    hunk: Option<(usize, usize)>,
    out: &mut (impl Write + Send),
    cancel: impl Fn() -> bool,
) -> Result<()> {
    let change = s.changes.get(path).context("No change for this file")?;
    ensure!(
        change.has_patch(hunk.is_some()),
        "No separate patch for this change"
    );
    let mut cmd = git(&s.root);
    cmd.args([
        "-c",
        "core.quotePath=true",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--submodule=short",
        "-M",
        "-l250",
        "--raw",
        "-z",
        "--patch",
        "--histogram",
        "--unified=3",
        "--inter-hunk-context=0",
    ]);
    if hunk.is_none() {
        cmd.arg("--binary");
    }
    super::diff_sides(&mut cmd, &s.left, s.right.as_deref());
    cmd.arg(crate::files::native(path))
        .args(change.old.as_deref().map(crate::files::native));
    let _index = if s.right.is_none() {
        let path = path.to_owned();
        let added = (s.bulk || matches!(change.kind, 'A' | 'R')).then_some(&path);
        let (dir, _) = worktree_index(&s.root, added.as_slice(), &cancel)?;
        super::use_index(&mut cmd, &dir);
        Some(dir)
    } else {
        None
    };
    stream(&mut cmd, cancel, false, |input| {
        let mut reader = BufReader::new(input);
        // A pathspec can also match a directory replacing the file. Verify
        // the NUL-delimited raw record before copying any patch bytes.
        let mut prefix = vec![];
        loop {
            let n = reader.read_until(0, &mut prefix)?;
            ensure!(n > 0, "No patch for this file. Refresh the comparison.");
            if n == 1 {
                prefix.pop();
                break;
            }
            ensure!(prefix.len() <= 256 * 1024, "Path matched too many files");
        }
        let files = raw(&prefix, s.right.is_some())?;
        ensure!(
            files.len() == 1
                && files
                    .get(path)
                    .is_some_and(|c| c.kind == change.kind && c.old == change.old),
            "Git returned a different set of changes. Refresh the comparison."
        );
        if let Some((side, line)) = hunk {
            let stopped = extract(&mut reader, out, side, line)?;
            Ok(((), stopped))
        } else {
            io::copy(&mut reader, out)?;
            Ok(((), false))
        }
    })
}

// @@ -old,count +new,count @@ uses one-based positions. A single line
// has no count. An empty side denotes the gap after the specified line.
fn contains(header: &[u8], side: usize, line: usize) -> Option<bool> {
    let field = header.split(|b| *b == b' ').nth(side + 1)?;
    let field = std::str::from_utf8(field.get(1..)?).ok()?;
    let (at, count) = field.split_once(',').unwrap_or((field, "1"));
    let at = at.parse::<usize>().ok()?;
    let count = count.parse::<usize>().ok()?;
    Some(if count == 0 {
        line == at
    } else {
        line + 1 >= at && line + 1 - at < count
    })
}

fn extract(
    reader: &mut impl BufRead,
    out: &mut impl Write,
    side: usize,
    line: usize,
) -> Result<bool> {
    let mut buf = vec![];
    let mut start = true;
    let mut copying = true;
    let mut found = false;
    loop {
        buf.clear();
        // Keep the buffer bounded even for minified sources.
        if reader.take(64 << 10).read_until(b'\n', &mut buf)? == 0 {
            ensure!(found, "No Git hunk here. Choose a changed line.");
            return Ok(false);
        }
        if start {
            if buf.starts_with(b"@@ ") {
                if found {
                    return Ok(true);
                }
                found = contains(&buf, side, line).context("Invalid Git hunk header")?;
                copying = found;
            } else if buf.starts_with(b"index ")
                || buf.starts_with(b"old mode ")
                || buf.starts_with(b"new mode ")
            {
                // A partial patch has a different result blob and should
                // leave an independent executable-bit change alone.
                continue;
            }
        }
        if copying {
            out.write_all(&buf)?;
        }
        start = buf.last() == Some(&b'\n');
    }
}
