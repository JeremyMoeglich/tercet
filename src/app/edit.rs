//! Small edits operate on the displayed working copy. A successful input
//! batch is already on disk when it becomes visible. No drafts or journal.
use super::*;
use crate::document::Text;
use anyhow::{Context as _, Result, ensure};
use eframe::egui::Event as Input;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    ops::Range,
};

// The app routes edits, shortcuts and selection movement in different
// parts of a frame. Finish the preceding gesture before routing text, even
// if e.g. Ctrl+P and the first letters of a filename arrived together.
// Returns whether this frame carries a user action.
pub(super) fn order(events: &mut Vec<Input>, pending: &mut Vec<Input>) -> bool {
    // egui-winit can emit Key(Alt+C) immediately followed by Text("c").
    // Discard the paired text even for unbound shortcuts. Leave AltGr
    // (also reported as Ctrl+Alt on some layouts), IME commits and the
    // next key alone. On macOS Option is itself used for typing.
    let mut shortcut = false;
    events.retain(|e| {
        let skip = shortcut && matches!(e, Input::Text(_));
        shortcut = keys::press(e).is_some_and(|(key, m, _)| {
            m.alt
                && !m.ctrl
                && !m.command
                && (!cfg!(target_os = "macos") || commands::bindings(key, m).next().is_some())
        });
        !skip
    });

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
            Input::Text(_) | Input::Ime(ImeEvent::Commit(_)) => Text,
            // egui hit-tests at the last pointer position in a frame. Keep
            // the press on its original row when a quick drag crosses lines.
            Input::PointerMoved(_) if previous == Some(Click) => Click,
            Input::PointerButton { pressed: true, .. } => Click,
            Input::PointerButton { .. } if previous == Some(Click) => continue,
            Input::PointerButton { .. } => Click,
            Input::Copy | Input::Cut | Input::Paste(_) => Shortcut,
            Input::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => match key {
                // Modifier presses are part of the shortcut, never separate
                // actions to delay by one frame apiece.
                Key::ControlLeft
                | Key::ControlRight
                | Key::ShiftLeft
                | Key::ShiftRight
                | Key::AltLeft
                | Key::AltRight
                | Key::SuperLeft
                | Key::SuperRight => continue,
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
    previous.is_some()
}

enum Action {
    Insert(String),
    Paste(String),
    Delete { back: bool, word: bool },
    Newline,
    Cut,
    Undo(bool),
}

fn input(e: &Input) -> Option<Action> {
    match e {
        Input::Paste(s) if !s.is_empty() => Some(Action::Paste(s.clone())),
        Input::Text(s) | Input::Ime(ImeEvent::Commit(s)) if !s.is_empty() => {
            Some(Action::Insert(s.clone()))
        }
        Input::Cut => Some(Action::Cut),
        Input::Key {
            key,
            modifiers: m,
            pressed: true,
            repeat,
            ..
        } if !m.alt => match key {
            Key::Z if keys::matches(e, keys::UNDO) => Some(Action::Undo(false)),
            Key::Z if keys::matches(e, keys::REDO) => Some(Action::Undo(true)),
            Key::Y if m.command_only() => Some(Action::Undo(true)),
            Key::Backspace | Key::Delete => Some(Action::Delete {
                back: *key == Key::Backspace,
                word: m.command,
            }),
            // A held Enter can outlive the picker it confirmed. Only the
            // original press may write a newline to the working file.
            Key::Enter if !m.command && !repeat => Some(Action::Newline),
            _ => None,
        },
        _ => None,
    }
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
    let meta = crate::files::edit_metadata(&current)?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing folder")?)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                anyhow::anyhow!("Cannot write to the containing folder")
            }
            _ => e.into(),
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, fchown};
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
    let mut bytes = Vec::with_capacity(old.len() + prefix.len() + 1);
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
        "File changed on disk"
    );
    #[cfg(windows)]
    crate::windows_file::replace(&path, current, temp)?;
    #[cfg(not(windows))]
    temp.persist(&path)?;
    Ok(())
}

struct Edit {
    data: Option<(String, u64)>,
    bom: bool,
    line: usize,
    col: usize,
}

impl Edit {
    fn at(value: &str, caret: usize, bom: bool) -> Self {
        let prefix = &value[..caret];
        Self {
            data: None,
            bom,
            line: prefix.bytes().filter(|&b| b == b'\n').count(),
            col: prefix.rsplit('\n').next().unwrap().encode_utf16().count(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Typing,
    Backspace,
    Delete,
}

struct Change {
    at: usize,
    removed: String,
    added: String,
}

#[derive(Default)]
struct FileEdits {
    path: PathBuf,
    version: u64,
    changes: VecDeque<Change>,
    next: usize,
}

#[derive(Default)]
pub(super) struct History {
    files: VecDeque<FileEdits>,
    group: Option<Group>,
    pub saved: Option<Instant>,
    pub undone: bool,
}

impl FileEdits {
    fn available(&self, redo: bool) -> bool {
        if redo {
            self.next < self.changes.len()
        } else {
            self.next != 0
        }
    }

    fn record(&mut self, change: Change, group: Option<Group>, extend: bool) {
        self.changes.truncate(self.next);
        let last = self.changes.back_mut().filter(|_| extend);
        match (last, group) {
            (Some(last), Some(Group::Typing))
                if change.removed.is_empty() && last.at + last.added.len() == change.at =>
            {
                last.added.push_str(&change.added)
            }
            (Some(last), Some(Group::Backspace)) if change.at + change.removed.len() == last.at => {
                last.at = change.at;
                last.removed.insert_str(0, &change.removed);
            }
            (Some(last), Some(Group::Delete)) if change.at == last.at => {
                last.removed.push_str(&change.removed)
            }
            _ => self.changes.push_back(change),
        }
        self.next = self.changes.len();
    }
}

impl History {
    pub fn leave_file(&mut self) {
        self.saved = None;
        self.group = None;
    }

    // The budget belongs to the whole window. Evict old edits first, or
    // the most distant redo when the file is already fully undone.
    fn trim(&mut self) {
        let (mut steps, mut budget) = (100, 4 << 20);
        self.files.retain_mut(|f| {
            let mut bytes: usize = f
                .changes
                .iter()
                .map(|c| c.removed.len() + c.added.len())
                .sum();
            while f.changes.len() > steps || bytes > budget {
                let dropped = if f.next == 0 {
                    f.changes.pop_back()
                } else {
                    f.next -= 1;
                    f.changes.pop_front()
                }
                .unwrap();
                bytes -= dropped.removed.len() + dropped.added.len();
            }
            steps -= f.changes.len();
            budget -= bytes;
            !f.changes.is_empty()
        });
    }

    fn current(&self, r: &Review) -> Option<usize> {
        let path = r.location.root()?.join(r.current.as_ref()?.relative());
        self.files.iter().position(|f| f.path == path)
    }

    pub fn available(&self, r: &Review, redo: bool) -> bool {
        matches!(&r.doc, Some(Document::Text(t)) if t.editable)
            && !r.snapshot()
            && r.view.mode != Mode::Previous
            && self
                .current(r)
                .is_some_and(|i| self.files[i].available(redo))
    }

    fn empty(&self, r: &Review, redo: bool) -> String {
        let verb = if redo { "redo" } else { "undo" };
        if let Some(i) = self.current(r) {
            if self.files[i].available(redo) {
                return format!("File changed on disk · Cannot {verb} an earlier edit");
            }
        } else if let Some(last) = self.files.iter().find(|f| f.available(redo)) {
            let path = r
                .location
                .root()
                .and_then(|root| last.path.strip_prefix(root).ok())
                .unwrap_or(&last.path);
            return format!("Nothing to {verb} here · Last edit in {}", path.display());
        }
        format!("Nothing to {verb}")
    }

    fn apply(
        &mut self,
        ctx: &Context,
        r: &Review,
        t: &Text,
        mut range: Range<usize>,
        actions: Vec<Action>,
    ) -> Result<Option<Edit>> {
        let hit = r.current.as_ref().unwrap();
        let relative = hit.relative();
        let root = r.location.root().context("Remote snapshot is read-only")?;
        let old = t.contents(1);
        let bom = t.file_info.bytes[1] == Some(old.len() as u64 + 3);
        let index = self.current(r);
        let previous = index
            .map(|i| &self.files[i])
            .filter(|f| Some(f.version) == t.version);
        let mut value = old.clone();
        let mut cut = None;
        let mut next = previous.map_or(0, |f| f.next);
        let mut group = match actions[0] {
            Action::Insert(_) => Some(Group::Typing),
            Action::Delete { back, word: false } if range.is_empty() => Some(if back {
                Group::Backspace
            } else {
                Group::Delete
            }),
            _ => None,
        };
        let undone = matches!(actions[0], Action::Undo(false));
        let (caret, record) = if let Action::Undo(redo) = actions[0] {
            let Some(file) = previous.filter(|f| f.available(redo)) else {
                return Ok(None);
            };
            let index = if redo { next } else { next - 1 };
            let change = &file.changes[index];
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
                    Action::Insert(s) | Action::Paste(s) => {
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
                    Action::Newline => {
                        let line = value[..range.start].rsplit('\n').next().unwrap();
                        let indent =
                            &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
                        format!("{newline}{indent}")
                    }
                    Action::Delete { back, word } => {
                        if range.is_empty() {
                            let to = crate::selection::step(&value, range.start, back, word);
                            range = to.min(range.start)..to.max(range.end);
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
                // Pasting the same text still replaces the selection. Move
                // the caret without rewriting the file or changing undo.
                self.group = None;
                return Ok(Some(Edit::at(&value, range.start, bom)));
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
            if change.added.contains('\n')
                || (group != Some(Group::Typing)
                    && (change.removed.contains('\n') || !change.added.is_empty()))
            {
                group = None;
            }
            (range.start, Some(change))
        };
        replace(root, &relative, &old, &value, bom)?;
        if let Some(cut) = cut {
            ctx.copy_text(cut);
        }
        let same = previous.is_some();
        let mut file = index
            .and_then(|i| self.files.remove(i))
            .filter(|_| same)
            .unwrap_or_else(|| FileEdits {
                path: root.join(relative),
                ..Default::default()
            });
        let record_step = record.is_some();
        if let Some(change) = record {
            let extend = index == Some(0)
                && self.group == group
                && self
                    .saved
                    .is_some_and(|i| i.elapsed() < Duration::from_millis(750));
            file.record(change, group, extend);
        } else {
            file.next = next;
        }
        let version = crate::files::version(value.as_bytes(), bom);
        file.version = version;
        self.files.push_front(file);
        if record_step {
            self.trim();
        }
        self.group = group;
        self.undone = undone;
        self.saved = Some(Instant::now());

        let mut edit = Edit::at(&value, caret, bom);
        edit.data = Some((value, version));
        Ok(Some(edit))
    }
}

impl App {
    pub(super) fn edit_input(&mut self, ctx: &Context) {
        if self.dialog.is_some()
            || self.transfer.modal()
            || ctx.egui_wants_keyboard_input()
            || Popup::is_any_open(ctx)
            || ctx.current_pass_index() != 0
        {
            return;
        }
        let r = &mut self.review;
        if let Some(Document::Table(table)) = &r.doc
            && ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, Input::Text(_) | Input::Cut | Input::Paste(_)))
            })
        {
            let text = if table.info.format == Format::Archive {
                "Workbook preview is read-only"
            } else {
                "Table is read-only · Enter opens this field in Source"
            };
            self.message(text.into());
            return;
        }
        if matches!(r.doc, Some(Document::Text(_))) {
            let actions = ctx.input(|i| i.events.iter().filter_map(input).collect::<Vec<_>>());
            if !actions.is_empty() {
                self.apply_edits(ctx, actions);
            }
        }
    }

    pub(super) fn undo(&mut self, ctx: &Context, redo: bool) {
        self.apply_edits(ctx, vec![Action::Undo(redo)]);
    }

    fn apply_edits(&mut self, ctx: &Context, actions: Vec<Action>) {
        let r = &mut self.review;
        let Some(Document::Text(t)) = &r.doc else {
            return;
        };
        if r.pending.is_some()
            || r.view
                .selection
                .is_some_and(|s| s.kind == SelectionKind::Dragging)
        {
            return;
        }
        let undo = matches!(actions[0], Action::Undo(_));
        let redo = matches!(actions[0], Action::Undo(true));
        let active = r.view.selection.filter(|s| s.kind == SelectionKind::Active);
        let range = match active {
            // Esc clears the caret, but undo still belongs to this file.
            None if undo => Some(0..0),
            None if t.editable && !r.active_base() && self.lookup.is_none() => {
                self.message(format!(
                    "Click in the file to type, or press {} then Enter",
                    ctx.format_shortcut(&keys::LINE)
                ));
                return;
            }
            None => return,
            Some(sel) => sel.editable_range(t),
        };
        let Some(range) =
            range.filter(|_| t.editable && !r.snapshot() && r.view.mode != Mode::Previous)
        else {
            let reason = if r.snapshot() {
                "This revision is read-only · Edit files in a working tree"
            } else if t.book.is_some() {
                "Paged files are read-only"
            } else if r.view.options.format == Format::JsonFormatted {
                "Formatted preview is read-only · Switch to JSON source to edit"
            } else if r.view.mode == Mode::Previous || t.editable {
                "Select only text in the working tree to edit"
            } else if t.encoding != "UTF-8" {
                "Only UTF-8 files can be edited"
            } else {
                "This file is read-only"
            };
            self.message(reason.into());
            return;
        };
        match self.edits.apply(ctx, r, t, range, actions) {
            Ok(Some(edit)) => {
                let Some((data, version)) = edit.data else {
                    r.view.place(t, edit.line, false, edit.col);
                    r.view.reveal_caret = true;
                    return;
                };
                self.jobs.invalidate_file();
                self.loading = None;
                let Some(Document::Text(text)) = r.doc.take() else {
                    unreachable!()
                };
                let view = &mut r.view;
                let before = text.lines[1].len();
                let after = Arc::new(text.edited(&data, view.mode, edit.bom, version));
                if !view.updates.is_empty() && before != after.lines[1].len() {
                    let delta = after.lines[1].len() as isize - before as isize;
                    view.updates = view
                        .updates
                        .iter()
                        .map(|(&line, &column)| {
                            let shifted = line.saturating_add_signed(delta);
                            (
                                if shifted >= edit.line {
                                    shifted
                                } else {
                                    line.min(edit.line)
                                },
                                column,
                            )
                        })
                        .collect();
                }
                view.hover = None;
                view.find.refresh();
                view.occurrences = Default::default();
                view.place(&after, edit.line, false, edit.col);
                // A watcher refresh can arrive before the first paint. Its
                // starting point must exist even when the edit removed rows.
                if let Some(s) = view.selection {
                    (view.reading.row, view.reading.column) = s.head;
                    view.reading.side = 1;
                }
                if active.is_none() {
                    view.release_cursor();
                }
                view.anchor.row = view
                    .anchor
                    .row
                    .min(view.rows(&after).len().saturating_sub(1));
                view.reveal_caret = true;
                r.search.changed();
                self.jobs.highlight(
                    &after,
                    view.options.language.unwrap_or(after.file_info.language),
                );
                r.doc = Some(Document::Text(after));
                self.lookup = None;
                self.notice = None;
                if let Some(h) = &r.current
                    && r.marks.edited(&h.path, version)
                    && r.filter.hides_reviewed()
                {
                    self.filter();
                }
            }
            Ok(None) => {
                let text = self.edits.empty(r, redo);
                self.message(text);
            }
            Err(e) => {
                // Never save the tail of a failed typing gesture. Reload even
                // without a watcher and let the next deliberate edit retry.
                self.edits.leave_file();
                r.leave_text();
                self.warn(format!(
                    "Edit not saved · {e:#} · Click in the file to resume editing"
                ));
                self.load(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_text_never_reaches_a_later_edit_batch() {
        let key = |modifiers| Input::Key {
            key: Key::C,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut events = vec![
            key(Modifiers::ALT),
            Input::Text("c".into()),
            key(Modifiers::NONE),
            Input::Text("¢".into()),
        ];
        let mut pending = vec![];
        order(&mut events, &mut pending);
        assert!(events.iter().all(|e| input(e).is_none()));
        assert!(matches!(pending.as_slice(), [Input::Text(s)] if s == "¢"));
    }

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
