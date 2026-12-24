//! Streaming search of a revision, index, or worktree. Keep command flags,
//! path limits, record framing and Git's no-match exit code together.
use super::{INDEX, found, git, stream};
use crate::files::{git_paths, native};
use anyhow::Result;
use std::{
    io::{BufRead, BufReader},
    path::Path,
};

pub struct Grep<'a> {
    pub revision: Option<&'a str>,
    pub expression: &'a str,
    /// Otherwise a POSIX extended regular expression, which has no \d.
    pub literal: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub max_per_file: Option<usize>,
    pub folder: &'a str,
}

impl Grep<'_> {
    /// Pass zero-based line and byte offsets. The visitor consumes one
    /// newline-terminated line and returns true to stop the search. Candidates
    /// may include other paths in the folder when the path list is too long.
    pub fn run<'a>(
        &self,
        root: &Path,
        paths: impl Iterator<Item = &'a str> + Clone,
        cancel: impl Fn() -> bool,
        mut visit: impl FnMut(&str, usize, usize, &mut dyn BufRead) -> Result<bool> + Send,
    ) -> Result<()> {
        let mut c = git(root);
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
        let commit = match self.revision {
            None => {
                c.args(["--untracked", "--exclude-standard"]);
                None
            }
            Some(INDEX) => {
                c.arg("--cached");
                None
            }
            other => other,
        };
        if !self.case_sensitive {
            c.arg("-i");
        }
        if self.whole_word {
            c.arg("-w");
        }
        if let Some(max) = self.max_per_file {
            c.arg(format!("--max-count={max}"));
        }
        c.arg(if self.literal { "-F" } else { "-E" })
            .arg("-e")
            .arg(self.expression)
            .args(commit)
            .arg("--");
        let length = paths.clone().map(|p| p.len() + 3).sum::<usize>();
        if (1..16000).contains(&length) {
            c.args(paths.map(native));
        } else if !self.folder.is_empty() {
            c.arg(native(self.folder));
        }

        found(stream(&mut c, None, cancel, |out| {
            let mut reader = BufReader::with_capacity(1 << 16, out);
            let mut name = Vec::new();
            let mut bytes = Vec::new();
            loop {
                name.clear();
                if reader.read_until(0, &mut name)? == 0 {
                    return Ok(((), false));
                }
                name.pop();
                let line = number(&mut reader, &mut bytes)?;
                let byte = number(&mut reader, &mut bytes)?;
                let name = git_paths(&name)?;
                let path = if commit.is_some()
                    && let Some((_, file)) = name.split_once(':')
                {
                    file
                } else {
                    &name
                };
                if visit(path, line, byte, &mut reader)? {
                    return Ok(((), true));
                }
            }
        }))
        .map(drop)
    }
}

fn number(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<usize> {
    buf.clear();
    reader.read_until(0, buf)?;
    buf.pop();
    Ok(std::str::from_utf8(buf)?
        .parse::<usize>()?
        .saturating_sub(1))
}
