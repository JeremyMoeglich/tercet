//! Reading what Git has stored: files, symbolic links and submodules.
use super::{
    INDEX, feed, git, line, nested, nul, oid, output_line, parent_ids, resolve, run, stream,
};
use crate::files::native;
use crate::process;
use anyhow::{Context, Result, anyhow, ensure};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
};

fn batch_header(reader: &mut impl BufRead) -> Result<Vec<u8>> {
    let mut header = Vec::new();
    reader.read_until(0, &mut header)?;
    ensure!(header.pop() == Some(0), "Git batch reader stopped");
    Ok(header)
}

fn batch_bytes(reader: &mut impl Read, size: u64) -> Result<Vec<u8>> {
    let mut bytes = vec![0; size as usize + 1];
    reader.read_exact(&mut bytes)?;
    ensure!(bytes.pop() == Some(0), "Missing Git object terminator");
    Ok(bytes)
}

// One child per comparison. Ask for metadata first so a very large blob
// can be skipped without reading its contents or desynchronizing the pipe.
pub struct Objects {
    process: Child,
    output: BufReader<ChildStdout>,
}
impl Objects {
    pub fn new(root: &Path) -> Result<Self> {
        let mut process = process::spawn(
            git(root)
                .args(["cat-file", "-Z", "--batch-command"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )?;
        let output = BufReader::new(process.stdout.take().unwrap());
        Ok(Self { process, output })
    }
    fn header(&mut self, command: &str, object: &str) -> Result<Vec<u8>> {
        let stdin = self.process.stdin.as_mut().unwrap();
        write!(stdin, "{command} ")?;
        stdin.write_all(native(object).as_encoded_bytes())?;
        stdin.write_all(&[0])?;
        batch_header(&mut self.output)
    }
    pub fn read(&mut self, rev: &str, path: &str, max: u64) -> Result<Option<Vec<u8>>> {
        self.object(&format!("{rev}:{path}"), "blob", max)
    }
    pub fn has_parents(&mut self, commit: &str) -> Result<bool> {
        let Some(bytes) = self.object(commit, "commit", 1 << 20)? else {
            return Ok(false);
        };
        for parent in parent_ids(&bytes)?.split_ascii_whitespace() {
            let info = self.header("info", parent)?;
            if info.split(|&c| c == b' ').nth(1) != Some(b"commit") {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn object(&mut self, object: &str, kind: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let header = self.header("info", object)?;
        let mut info = std::str::from_utf8(&header)?.split(' ');
        let oid = info.next().context("Missing object id")?;
        if info.next() != Some(kind) {
            return Ok(None);
        }
        let size: u64 = info.next().context("Missing size")?.parse()?;
        if size > max {
            return Ok(None);
        }
        ensure!(
            self.header("contents", oid)? == header,
            "Git object changed"
        );
        batch_bytes(&mut self.output, size).map(Some)
    }
}
impl Drop for Objects {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

// The mode and object ID of one path, on several lines if it is unmerged.
fn record(root: &Path, rev: Option<&str>, path: &str) -> Result<String> {
    let format = "--format=%(objectmode) %(objectname)";
    let mut cmd = git(root);
    if let Some(rev) = rev.filter(|r| *r != INDEX) {
        cmd.args(["ls-tree", format, rev, "--"]);
    } else {
        cmd.args(["ls-files", format, "--"]);
    }
    output_line(cmd.arg(native(path)))
}

/// Where a symbolic link leads in this revision.
pub fn link(root: &Path, rev: &str, path: &str) -> Option<String> {
    let record = record(root, Some(rev), path).ok()?;
    let id = record.strip_prefix("120000 ")?;
    let text = run(git(root).args(["cat-file", "blob", id]), || false).ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

// A gitlink is a commit ID, not a blob in the parent repository. Ask
// the parent for the recorded pointer even if the submodule is absent.
// A nested repository without a commit has no pointer yet.
pub fn gitlink(root: &Path, rev: Option<&str>, path: &str) -> Result<Option<String>> {
    let nested = rev.is_none() && nested(root, path);
    let record = record(root, rev, path)?;
    let path = native(path);
    // Git has no record of a repository that was never added. An unmerged
    // index lists up to three objects. None of those stages reliably
    // identifies the submodule checkout on disk.
    if nested && (record.is_empty() || record.contains('\n')) {
        let dir = root.join(&path);
        return match resolve(&dir, "HEAD") {
            Err(_) if line(&dir, &["symbolic-ref", "-q", "HEAD"]).is_ok() => Ok(None),
            id => id.map(Some),
        };
    }
    let id = record
        .strip_prefix("160000 ")
        .context("Not a Git submodule")?;
    ensure!(
        !id.contains('\n'),
        "No checked-out submodule for this conflict"
    );
    if rev.is_none() {
        let patch = output_line(
            git(root)
                .args([
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--submodule=short",
                    "--ignore-submodules=none",
                    "--",
                ])
                .arg(path),
        )?;
        if let Some(new) = patch
            .lines()
            .find_map(|l| l.strip_prefix("+Subproject commit "))
        {
            return Ok(Some(new.into()));
        }
    }
    Ok(Some(id.into()))
}

pub enum Blob {
    Bytes(Vec<u8>),
    Large(LargeBlob),
}

pub struct LargeBlob {
    id: String,
    pub size: u64,
}

impl LargeBlob {
    // Defer opening the stream so bounded readers can reject a large
    // object without spawning a second process.
    pub fn open(self, root: &Path) -> Result<BlobReader> {
        let mut command = git(root);
        command.args(["cat-file", "blob", &self.id]);
        process::spawn(command.stdout(Stdio::piped())).map(BlobReader)
    }
}

pub struct BlobReader(Child);
impl Read for BlobReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.0.stdout.as_mut().unwrap().read(buf)?;
        if n == 0 && !self.0.wait()?.success() {
            return Err(std::io::Error::other("Git failed to read blob"));
        }
        Ok(n)
    }
}
impl Drop for BlobReader {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Git reports a path that never existed and contents that a partial clone
// left on the server the same way. Only the first has no ID.
fn absent(root: &Path, rev: &str, path: &str) -> anyhow::Error {
    let name = native(&format!("{rev}:{path}")).into_owned();
    let id = output_line(git(root).args(["rev-parse", "--verify", "-q"]).arg(name));
    let Some(id) = id.ok().filter(|id| oid(id)) else {
        return anyhow!("File not found in Git");
    };
    let promisor = line(
        root,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            r"^remote\..*\.promisor$",
        ],
    );
    match promisor.ok().as_deref().and_then(|name| {
        let name = name.lines().next()?;
        name.strip_prefix("remote.")?.strip_suffix(".promisor")
    }) {
        Some(remote) => anyhow!(
            "This partial clone hasn't downloaded these contents. To get them, run\ngit fetch {remote} {id}"
        ),
        None => anyhow!("These contents are missing from the clone · {id}"),
    }
}

// One lookup provides both the size and contents. In particular, re-staging
// a path cannot pair one blob's size with another blob's contents. Large
// inputs continue through the pager by immutable object ID.
pub fn blob(
    root: &Path,
    rev: &str,
    path: &str,
    limit: u64,
    cancel: impl Fn() -> bool,
) -> Result<Blob> {
    let request = nul(std::iter::once(format!("{rev}:{path}").as_str()));
    let mut command = git(root);
    command.args(["cat-file", "-Z", "--batch"]);
    let blob = stream(&mut command, Some(request), cancel, |out| {
        let mut reader = BufReader::new(out);
        if reader.fill_buf()?.is_empty() {
            return Ok((None, false));
        }
        let header = batch_header(&mut reader)?;
        let (id, size) = std::str::from_utf8(&header)?
            .split_once(" blob ")
            .filter(|(id, _)| oid(id))
            .ok_or_else(|| absent(root, rev, path))?;
        let size: u64 = size.parse()?;
        if size > limit {
            let id = id.into();
            return Ok((Some(Blob::Large(LargeBlob { id, size })), true));
        }
        let bytes = batch_bytes(&mut reader, size)?;
        Ok((Some(Blob::Bytes(bytes)), false))
    })?;
    blob.context("Git returned no contents")
}

fn cat_file(root: &Path, mode: &str, rev: &str, path: &str) -> Command {
    let mut cmd = git(root);
    cmd.args(["cat-file", mode])
        .arg(native(&format!("{rev}:{path}")));
    cmd
}

pub(super) fn exists(root: &Path, rev: &str, path: &str) -> bool {
    run(&mut cat_file(root, "-e", rev, path), || false).is_ok()
}

pub fn contents(root: &Path, rev: &str, path: &str) -> Result<Vec<u8>> {
    run(&mut cat_file(root, "blob", rev, path), || false)
}

/// Whether Git commits this file with LF even if its lines end in CRLF on disk.
pub fn converts_endings(root: &Path, path: &str) -> bool {
    let id = |cmd: &mut Command, text: &str| feed(cmd, text.into(), || false);
    let mut cmd = git(root);
    cmd.args(["hash-object", "--stdin"]);
    let lf = id(&mut cmd, "\n");
    let committed = id(cmd.arg("--path").arg(native(path)), "\r\n");
    committed.is_ok_and(|id| lf.is_ok_and(|lf| id == lf))
}
