//! Small edits operate on the displayed working copy. A successful input
//! batch is already on disk when it becomes visible. No drafts or journal.
use super::*;
use crate::{
    document::{Comparison, Text},
    selection::{Selection, byte_at},
};
use anyhow::{Context as _, Result, ensure};
use eframe::egui::Event as Input;
use std::{
    collections::VecDeque,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write},
    ops::Range,
};
use unicode_segmentation::UnicodeSegmentation;

// The app routes edits, shortcuts and selection movement in different
// parts of a frame. Finish the preceding gesture before routing text, even
// if e.g. Ctrl+P and the first letters of a filename arrived together.
pub(super) fn order(events: &mut Vec<Input>, pending: &mut Vec<Input>) {
    if !pending.is_empty() {
        pending.append(events);
        std::mem::swap(events, pending);
    }
    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Batch {
        Text,
        Navigation,
        Shortcut,
        Click,
    }
    use Batch::*;
    let mut previous = None;
    for (i, event) in events.iter().enumerate() {
        let batch = match event {
            Input::Text(_) | Input::Paste(_) | Input::Cut | Input::Ime(ImeEvent::Commit(_)) => Text,
            Input::PointerButton { pressed: true, .. } => Click,
            Input::PointerButton { .. } if previous == Some(Click) => continue,
            Input::PointerButton { .. } => Click,
            Input::Copy => Shortcut,
            Input::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => match key {
                _ if crate::selection::motion(*key) && !modifiers.alt => Navigation,
                Key::Delete | Key::Backspace if !modifiers.alt => Text,
                Key::Enter
                | Key::Tab
                | Key::Escape
                | Key::F1
                | Key::F3
                | Key::F4
                | Key::F12
                | Key::BrowserBack
                | Key::BrowserForward => Shortcut,
                _ if modifiers.command || modifiers.alt => Shortcut,
                _ => continue,
            },
            _ => continue,
        };
        if previous.is_some_and(|p| p != batch || matches!(p, Shortcut | Click)) {
            *pending = events.split_off(i);
            break;
        }
        previous = Some(batch);
    }
}

enum Action {
    Insert(String),
    Delete(bool),
    Cut,
    Undo(bool),
}

fn input(e: &Input) -> Option<Action> {
    match e {
        Input::Text(s) | Input::Paste(s) | Input::Ime(ImeEvent::Commit(s)) if !s.is_empty() => {
            Some(Action::Insert(s.clone()))
        }
        Input::Cut => Some(Action::Cut),
        Input::Key {
            key,
            modifiers: m,
            pressed: true,
            ..
        } if !m.alt => match key {
            Key::Z if m.command => Some(Action::Undo(m.shift)),
            Key::Y if m.command => Some(Action::Undo(true)),
            Key::Backspace | Key::Delete if !m.command => {
                Some(Action::Delete(*key == Key::Backspace))
            }
            Key::Enter if !m.command => Some(Action::Insert("\n".into())),
            _ => None,
        },
        _ => None,
    }
}

fn contents(t: &Text, side: usize) -> String {
    t.lines[side]
        .iter()
        .flat_map(|l| [l.raw.as_str(), l.ending])
        .collect()
}

fn selected(t: &Text, view: &View, s: Selection) -> Option<Range<usize>> {
    let line_start = |n| {
        t.lines[1][..n]
            .iter()
            .map(|l| l.raw.len() + l.ending.len())
            .sum::<usize>()
    };
    if let Some(side) = s.whole {
        return (side == 1).then(|| 0..line_start(t.lines[1].len()));
    }
    let rows = view.rows(t);
    let (a, b) = (s.anchor.min(s.head), s.anchor.max(s.head));
    if s.pane == Some(0) || (s.pane.is_none() && rows.get(a.0..=b.0)?.iter().any(|r| r.b.is_none()))
    {
        return None;
    }
    let byte = |(row, col): (usize, usize)| {
        let n = rows.get(row)?.b?;
        Some(line_start(n) + byte_at(&t.lines[1][n].raw, col))
    };
    Some(byte(a)?..byte(b)?)
}

// A replacement file inherits the directory's default ACL, which can
// differ from the original's. Preserve user metadata, never transfer file
// capabilities, and stop if a protected label would change.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn preserve_attributes(current: &fs::File, temp: &fs::File) -> Result<()> {
    use rustix::fs::{
        XattrFlags, fgetxattr, fgetxattr_query, flistxattr, flistxattr_query, fremovexattr,
        fsetxattr,
    };
    fn attributes(file: &fs::File) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
        let mut attrs = BTreeMap::new();
        let size = match flistxattr_query(file) {
            Ok(0) | Err(rustix::io::Errno::NOTSUP) => return Ok(attrs),
            n => n?,
        };
        let mut names = vec![0; size];
        let n = flistxattr(file, &mut names)?;
        let mut remaining = 1 << 20;
        for key in names[..n].split(|b| *b == 0).filter(|k| !k.is_empty()) {
            let size = fgetxattr_query(file, key)?;
            ensure!(
                size <= remaining,
                "File has too much extended metadata for a small edit"
            );
            remaining -= size;
            let mut value = vec![0; size];
            ensure!(
                fgetxattr(file, key, &mut value)? == size,
                "File metadata changed"
            );
            attrs.insert(key.to_vec(), value);
        }
        Ok(attrs)
    }
    let mut inherited = attributes(temp)?;
    let editable = |key: &[u8]| {
        cfg!(target_os = "macos") || key.starts_with(b"user.") || key == b"system.posix_acl_access"
    };
    for (key, value) in attributes(current)? {
        if inherited.remove(&key).as_ref() != Some(&value) {
            ensure!(editable(&key), "Cannot preserve protected file metadata");
            fsetxattr(temp, key.as_slice(), &value, XattrFlags::empty())?;
        }
    }
    for key in inherited.keys() {
        ensure!(
            editable(key),
            "Cannot replace a file with different protected metadata"
        );
        fremovexattr(temp, key.as_slice())?;
    }
    Ok(())
}

fn replace(root: &Path, relative: &Path, old: &str, new: &str, bom: bool) -> Result<()> {
    ensure!(
        crate::files::entry_type(root, relative).is_some_and(|ty| ty.is_file()),
        "This path is no longer a regular file"
    );
    let path = root.join(relative);
    // Opening without truncating also respects write permissions in a
    // writable directory. Replacing a hard link would silently split it.
    let current = fs::OpenOptions::new().read(true).write(true).open(&path)?;
    let meta = current.metadata()?;
    ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "Read-only file"
    );
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing folder")?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, fchown};
        ensure!(meta.nlink() == 1, "Hard-linked files are read-only");
        ensure!(
            meta.mode() & 0o6000 == 0,
            "Files with set-ID bits are read-only"
        );
        let target = temp.as_file().metadata()?;
        ensure!(
            meta.uid() == target.uid(),
            "Replacing this file would change its owner"
        );
        if meta.gid() != target.gid() {
            fchown(temp.as_file(), None, Some(meta.gid()))?;
        }
    }
    let prefix = if bom { "\u{feff}" } else { "" };
    temp.write_all(prefix.as_bytes())?;
    temp.write_all(new.as_bytes())?;
    temp.as_file().set_permissions(meta.permissions())?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    preserve_attributes(&current, temp.as_file()).context("Cannot preserve file attributes")?;
    let mut bytes = Vec::new();
    (&current)
        .take((old.len() + prefix.len() + 1) as u64)
        .read_to_end(&mut bytes)?;
    let fresh = fs::symlink_metadata(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            fresh.ino() == meta.ino() && fresh.dev() == meta.dev() && fresh.nlink() == 1,
            "File replaced on disk"
        );
        ensure!(
            (fresh.ctime(), fresh.ctime_nsec()) == (meta.ctime(), meta.ctime_nsec()),
            "File changed on disk"
        );
    }
    ensure!(
        fresh.is_file()
            && fresh.len() == meta.len()
            && fresh.modified()? == meta.modified()?
            && bytes.strip_prefix(prefix.as_bytes()) == Some(old.as_bytes()),
        "File changed on disk. Your edit was stopped"
    );
    #[cfg(windows)]
    crate::windows_file::replace(&path, current, temp)?;
    #[cfg(not(windows))]
    temp.persist(&path)?;
    Ok(())
}

struct Change {
    at: usize,
    removed: String,
    added: String,
}

#[derive(Default)]
pub(super) struct History {
    path: PathBuf,
    version: u64,
    changes: VecDeque<Change>,
    next: usize,
    typing: bool,
    pub saved: Option<Instant>,
    pub error: Option<String>,
}

fn version(s: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    s.hash(&mut hash);
    hash.finish()
}

impl History {
    fn record(&mut self, change: Change) {
        self.changes.truncate(self.next);
        let join = !change.added.is_empty() && !change.added.contains('\n');
        if join
            && change.removed.is_empty()
            && self.typing
            && self
                .saved
                .is_some_and(|i| i.elapsed() < Duration::from_millis(750))
            && let Some(last) = self.changes.back_mut()
            && last.at + last.added.len() == change.at
        {
            last.added.push_str(&change.added);
        } else {
            self.changes.push_back(change);
        }
        self.typing = join;
        let mut bytes: usize = self
            .changes
            .iter()
            .map(|c| c.removed.len() + c.added.len())
            .sum();
        while self.changes.len() > 100 || bytes > 4 << 20 {
            let removed = self.changes.pop_front().unwrap();
            bytes -= removed.removed.len() + removed.added.len();
        }
        self.next = self.changes.len();
    }

    fn apply(
        &mut self,
        ctx: &Context,
        r: &Review,
        t: &Text,
        mut range: Range<usize>,
        actions: Vec<Action>,
    ) -> Result<Option<(Arc<Text>, usize, usize)>> {
        let hit = r.current.as_ref().unwrap();
        let relative = hit.relative();
        let root = r.location.root().context("Remote snapshot is read-only")?;
        let path = root.join(&relative);
        let old = contents(t, 1);
        let bom = t.file_info.bytes[1] == Some(old.len() as u64 + 3);
        if self.path != path || self.version != version(&old) {
            *self = Self {
                path,
                ..Default::default()
            };
        }
        let mut value = old.clone();
        let mut cut = None;
        let mut next = self.next;
        let (caret, record) = if let Action::Undo(redo) = actions[0] {
            if (redo && next == self.changes.len()) || (!redo && next == 0) {
                return Ok(None);
            }
            let index = if redo { next } else { next - 1 };
            let change = &self.changes[index];
            let (before, after) = if redo {
                (&change.removed, &change.added)
            } else {
                (&change.added, &change.removed)
            };
            value.replace_range(change.at..change.at + before.len(), after);
            next = if redo { index + 1 } else { index };
            (change.at + after.len(), None)
        } else {
            let mut at = range.start;
            let mut tail = value.len() - range.end;
            let newline = if value[range.start..]
                .split_once('\n')
                .is_some_and(|(line, _)| line.ends_with('\r'))
                || t.endings[1] == "CRLF"
            {
                "\r\n"
            } else {
                "\n"
            };
            for action in actions {
                let added = match action {
                    Action::Undo(_) => break,
                    Action::Insert(s) => {
                        ensure!(
                            s.len() <= crate::pages::SMALL_FILE as usize && !s.contains('\0'),
                            "Only small text edits are supported"
                        );
                        if s.contains('\n') {
                            s.replace("\r\n", "\n").replace('\n', newline)
                        } else {
                            s
                        }
                    }
                    Action::Cut => {
                        if !range.is_empty() {
                            cut = Some(value[range.clone()].to_owned());
                        }
                        String::new()
                    }
                    Action::Delete(back) => {
                        if range.is_empty() {
                            if back {
                                range.start -= value[..range.start]
                                    .graphemes(true)
                                    .next_back()
                                    .map_or(0, str::len);
                            } else {
                                range.end += value[range.end..]
                                    .graphemes(true)
                                    .next()
                                    .map_or(0, str::len);
                            }
                        }
                        String::new()
                    }
                };
                at = at.min(range.start);
                tail = tail.min(value.len() - range.end);
                value.replace_range(range.clone(), &added);
                let pos = range.start + added.len();
                range = pos..pos;
            }
            if value == old {
                return Ok(None);
            }
            ensure!(
                value.len() + 3 * usize::from(bom) <= crate::pages::SMALL_FILE as usize
                    && crate::pages::fits_in_memory(&value),
                "This edit would require the paged viewer"
            );
            let change = Change {
                at,
                removed: old[at..old.len() - tail].into(),
                added: value[at..value.len() - tail].into(),
            };
            (range.start, Some(change))
        };
        replace(root, &relative, &old, &value, bom)?;
        if let Some(cut) = cut {
            ctx.copy_text(cut);
        }
        if let Some(change) = record {
            self.record(change);
        } else {
            self.next = next;
            self.typing = false;
        }
        self.version = version(&value);
        self.saved = Some(Instant::now());

        let line = value[..caret].bytes().filter(|&b| b == b'\n').count();
        let col = value[..caret]
            .rsplit('\n')
            .next()
            .unwrap()
            .encode_utf16()
            .count();
        let mut info = t.file_info;
        info.bytes[1] = Some(value.len() as u64 + 3 * u64::from(bom));
        let comparison = if r.view.mode == Mode::Compare && t.comparison == Comparison::Same {
            Comparison::Exact
        } else {
            t.comparison
        };
        let mut after = Text::from_sides(&[contents(t, 0), value], r.view.mode, comparison, info);
        after.encoding = t.encoding;
        after.allow_input(r.view.mode);
        Ok(Some((Arc::new(after), line, col)))
    }
}

impl App {
    pub(super) fn edit_input(&mut self, ctx: &Context) {
        if self.dialog.is_some()
            || self.transfer.modal()
            || ctx.egui_wants_keyboard_input()
            || Popup::is_any_open(ctx)
            || ctx.current_pass_index() != 0
            || self.edits.error.is_some()
        {
            return;
        }
        let r = &self.review;
        let (Some(Ok(Document::Text(t))), Some(sel)) = (&r.doc, r.view.selection) else {
            return;
        };
        if sel.dragging || r.view.find.open || r.pending {
            return;
        }
        let actions = ctx.input(|i| i.events.iter().filter_map(input).collect::<Vec<_>>());
        if actions.is_empty() {
            return;
        }
        let range = (t.editable && !r.snapshot() && r.view.mode != Mode::Previous)
            .then(|| selected(t, &r.view, sel))
            .flatten();
        let Some(range) = range else {
            self.lookup = Some(Lookup {
                word: String::new(),
                message: Some("Read-only selection · Select only text in the working file".into()),
                since: Instant::now(),
            });
            return;
        };
        match self.edits.apply(ctx, r, t, range, actions) {
            Ok(Some((after, line, col))) => {
                self.jobs.invalidate_file();
                self.loading = false;
                let r = &mut self.review;
                let view = &mut r.view;
                view.hover = None;
                view.find.invalidate();
                view.occurrences = Default::default();
                view.place(&after, line, false, col);
                view.anchor.row = view
                    .anchor
                    .row
                    .min(view.rows(&after).len().saturating_sub(1));
                view.reveal_caret = true;
                r.search.invalidate();
                self.jobs.highlight(
                    &after,
                    view.options.language.unwrap_or(after.file_info.language),
                );
                r.doc = Some(Ok(Document::Text(after)));
                self.lookup = None;
            }
            Ok(None) => {}
            Err(e) => self.edits.error = Some(format!("Could not save · {e:#} · Ctrl+R to reload")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saving_checks_the_displayed_bytes_including_the_bom() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = Path::new("source");
        fs::write(root.join(path), "\u{feff}one\r\n")?;
        replace(root, path, "one\r\n", "two", true)?;
        assert_eq!(fs::read_to_string(root.join(path))?, "\u{feff}two");
        fs::write(root.join(path), "\u{feff}new")?;
        assert!(replace(root, path, "two", "lost", true).is_err());
        assert_eq!(fs::read_to_string(root.join(path))?, "\u{feff}new");
        fs::hard_link(root.join(path), root.join("other"))?;
        assert!(replace(root, path, "new", "split", true).is_err());
        Ok(())
    }
}
