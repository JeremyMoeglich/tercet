//! Reads both versions of many files in one comparison.
use super::{ChangedLines, SMALL_FILE, Source};
use crate::git::{Objects, Snapshot};
use anyhow::Result;

/// Files go by their name in the comparison. One Git process, which starts
/// with the first of them, answers for all.
pub struct Versions<'a> {
    snapshot: &'a Snapshot,
    objects: Option<Objects>,
}

impl<'a> Versions<'a> {
    pub fn new(snapshot: &'a Snapshot) -> Self {
        let objects = None;
        Self { snapshot, objects }
    }

    pub fn read(&mut self, base: bool, path: &str, cancel: &impl Fn() -> bool) -> Result<Source> {
        if let Some(data) = self.object(base, path, SMALL_FILE)? {
            return Ok(Source::bytes(data));
        }
        let s = self.snapshot;
        Source::version(s, base, s.path_on_side(path, base), cancel)
    }

    /// None if it is larger than this, without reading any of it.
    pub fn up_to(
        &mut self,
        max: u64,
        base: bool,
        path: &str,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Source>> {
        if self.snapshot.revision(base).is_some() {
            return Ok(self.object(base, path, max)?.map(Source::bytes));
        }
        let source = self.read(base, path, cancel)?;
        Ok((source.size <= max).then_some(source))
    }

    /// Which lines of one side changed. None stands for all of them, because
    /// the file was added or deleted.
    pub fn edits(
        &mut self,
        base: bool,
        path: &str,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<ChangedLines>> {
        let change = self.snapshot.changes.get(path);
        if change.is_none_or(|c| matches!(c.kind, 'A' | 'D')) {
            return Ok(None);
        }
        let old = self.read(true, path, cancel)?;
        let new = self.read(false, path, cancel)?;
        ChangedLines::new(old, new, usize::from(!base)).map(Some)
    }

    fn object(&mut self, base: bool, path: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let s = self.snapshot;
        let Some(rev) = s.revision(base) else {
            return Ok(None);
        };
        let objects = match &mut self.objects {
            Some(objects) => objects,
            None => self.objects.insert(Objects::new(&s.root)?),
        };
        objects.read(rev, s.path_on_side(path, base), max)
    }
}
