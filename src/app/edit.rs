//! Small edits operate on the displayed working copy. A successful input
//! batch is already on disk when it becomes visible. No drafts or journal.
use super::*;
use crate::document::Text;
use anyhow::{Context as _, Result, ensure};
use eframe::egui::Event as Input;
use imara_diff::Hunk;
use std::{collections::VecDeque, ops::Range};
mod indent;
pub mod save;
use save::replace;

// The app routes edits, shortcuts and selection movement in different
// parts of a frame. Finish the preceding gesture before routing text, even
// if e.g. Ctrl+P and the first letters of a filename arrived together.
// Enter and Tab open and focus things, except while typing in a file.
// Returns whether this frame carries a user action.
pub(super) fn order(events: &mut Vec<Input>, pending: &mut Vec<Input>, typing: bool) -> bool {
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
                && (!cfg!(target_os = "macos")
                    || commands::bindings(key, m).next().is_some()
                    || keys::FIND_OPTIONS.contains(&KeyboardShortcut::new(m, key)))
        });
        !skip
    });

    if !pending.is_empty() {
        pending.append(events);
        std::mem::swap(events, pending);
        // A shortcut that is held down stops when it is released, however
        // long each step took. A press without a release before it is a
        // repeat. egui only marks those later.
        events.dedup_by(|next, last| {
            keys::press(next).is_some_and(|(key, m, _)| {
                commands::bindings(key, m).next().is_some()
                    && keys::press(last).is_some_and(|last| (last.0, last.1) == (key, m))
            })
        });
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
                Key::Enter | Key::Tab if typing && input(event).is_some() => Text,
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
    // Put these lines back in place of a range.
    Revert(Range<usize>, String),
    Delete { back: bool, word: bool },
    Newline,
    Indent { back: bool },
    Cut,
    Undo(bool),
}

pub(super) fn types(e: &Input) -> bool {
    input(e).is_some()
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
            Key::Tab if !m.command && !m.ctrl => Some(Action::Indent { back: m.shift }),
            _ => None,
        },
        _ => None,
    }
}

// Where Enter puts a caret to type.
fn mark(view: &View, t: &Text) -> Option<crate::selection::Selection> {
    let mark = view.reading_caret(t)?;
    mark.edit_points(t).is_some().then_some(mark)
}

pub(super) fn hint(view: &View, t: &Text) -> &'static str {
    if mark(view, t).is_some() {
        "Click or press Enter to type"
    } else {
        "Click in the file to type"
    }
}

struct Edit {
    concurrent: Option<String>,
    data: Option<(String, u64)>,
    bom: bool,
    // Line and UTF-16 column of both ends of the selection afterwards.
    selected: [(usize, usize); 2],
    // A line that stays where it is on screen, as numbered before and
    // after. None when whole lines come or go.
    steady: Option<(usize, usize)>,
}

fn line_at(text: &str, at: usize) -> usize {
    text[..at].bytes().filter(|&b| b == b'\n').count()
}

impl Edit {
    fn at(value: &str, selected: Range<usize>, bom: bool) -> Self {
        Self {
            data: None,
            concurrent: None,
            bom,
            selected: [selected.start, selected.end].map(|at| {
                let line = value[..at].rsplit('\n').next().unwrap();
                (line_at(value, at), line.encode_utf16().count())
            }),
            steady: None,
        }
    }
}

// The line being changed stays where it is, even when a diff has to show
// its old version above it. Removing whole lines puts them there instead,
// and then everything above stays.
fn steady(old: &str, new: &str, target: &Range<usize>) -> Option<(usize, usize)> {
    let whole = |s: &str| s.is_empty() || s.ends_with('\n');
    let removed = &old[target.clone()];
    let added = &new[target.start..new.len() - (old.len() - target.end)];
    let count = |s: &str| line_at(s, s.len());
    let lines = count(removed) != count(added)
        && [&old[..target.start], removed, added]
            .into_iter()
            .all(whole);
    let line = line_at(old, target.start);
    (!lines).then_some((line, line))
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

// Whole lines in one place of the old text that another program changed.
// Repeated lines can make more than one position valid. Treat the entire
// ambiguous stretch as changed, including its endpoints.
#[derive(Clone)]
struct Touched {
    first: usize,
    last: usize,
    delta: isize,
}

// Everything another program changed in one write, from top to bottom.
#[derive(Clone)]
struct Outside(Vec<Touched>);

impl Outside {
    fn between(old: &str, new: &str) -> Self {
        let lines = [old, new].map(|s| s.split_inclusive('\n').collect::<Vec<_>>());
        let edge = |at: [usize; 2]| {
            let [before, after] = at.map(|n| n as u32..n as u32);
            Hunk { before, after }
        };
        let mut hunks = vec![edge([0; 2])];
        hunks.extend(crate::diff::changes(&lines[0], &lines[1]));
        hunks.push(edge(lines.each_ref().map(Vec::len)));
        let size = |lines: &[&str]| lines.iter().map(|l| l.len()).sum::<usize>();
        let mut start = 0;
        let touched = hunks.windows(3).map(|h| {
            // Include the unchanged lines up to the changes above and below.
            let a = &lines[0][h[0].before.end as usize..h[2].before.start as usize];
            let b = &lines[1][h[0].after.end as usize..h[2].after.start as usize];
            let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
            let ends = a.iter().rev().zip(b.iter().rev());
            let suffix = ends.take_while(|(a, b)| a == b).count();
            let common = a.len().min(b.len());
            let touched = Touched {
                first: start + size(&a[..prefix.min(common - suffix)]),
                last: start + size(&a[..a.len() - suffix.min(common - prefix)]),
                delta: size(b) as isize - size(a) as isize,
            };
            start += size(&a[..(h[1].before.end - h[0].before.end) as usize]);
            touched
        });
        Self(touched.collect())
    }

    // How far a range has moved, unless something changed in it or closer
    // to it than the gap.
    fn offset(&self, range: Range<usize>, gap: usize) -> Option<isize> {
        let above = self.0.partition_point(|t| t.last + gap <= range.start);
        let next = self.0.get(above);
        let clear = next.is_none_or(|t| range.end + gap <= t.first);
        clear.then(|| self.0[..above].iter().map(|t| t.delta).sum())
    }

    // Before the watcher has caught up, only merge if the entire target
    // plus three lines on either side are unchanged. The gap is the third.
    fn merge(
        &self,
        old: &str,
        latest: &str,
        edited: &mut String,
        target: Range<usize>,
    ) -> Result<isize> {
        let left = old[..target.start]
            .rmatch_indices('\n')
            .nth(2)
            .map_or(0, |(i, _)| i + 1);
        let right = old[target.end..]
            .match_indices('\n')
            .nth(2)
            .map_or(old.len(), |(i, _)| target.end + i + 1);
        // Between two changes nothing else tells apart lines that occur twice.
        let lines = &old[left..right];
        let unique = |text: &str| text.find(lines) == text.rfind(lines);
        let between = self.0.first().is_some_and(|t| t.last < left)
            && self.0.last().is_some_and(|t| t.first > right);
        let offset = self
            .offset(left..right, 1)
            .filter(|_| !between || unique(old) && unique(latest))
            .context("File changed on disk")?;
        let start = target
            .start
            .checked_add_signed(offset)
            .context("File changed on disk")?;
        let mut merged = latest.to_owned();
        let added = &edited[target.start..edited.len() - (old.len() - target.end)];
        merged.replace_range(start..start + target.len(), added);
        *edited = merged;
        Ok(offset)
    }

    // Each undo step uses offsets in the text at that point in
    // history. Walk outwards from the current revision, stopping
    // on either side at the first step touching an outside edit.
    fn follow(&mut self, change: &mut Change, redo: bool) -> bool {
        let (before, after) = change.sides(redo);
        // Text that is still there can go whatever happened next to it. Where
        // some was removed, another program may have put it back.
        let gap = before.is_empty() as usize;
        let Some(offset) = self.offset(change.at..change.at + before.len(), gap) else {
            return false;
        };
        let delta = after.len() as isize - before.len() as isize;
        for below in self.0.iter_mut().filter(|t| t.first > change.at) {
            below.first = below.first.saturating_add_signed(delta);
            below.last = below.last.saturating_add_signed(delta);
        }
        change.at = change.at.saturating_add_signed(offset);
        true
    }
}

impl Change {
    fn sides(&self, redo: bool) -> (&str, &str) {
        if redo {
            (&self.removed, &self.added)
        } else {
            (&self.added, &self.removed)
        }
    }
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
    refused: Option<Instant>,
}

impl FileEdits {
    fn available(&self, redo: bool) -> bool {
        if redo {
            self.next < self.changes.len()
        } else {
            self.next != 0
        }
    }

    fn follow(&mut self, outside: Outside) {
        let mut undo = outside.clone();
        let mut redo = outside;
        let first = (0..self.next)
            .rev()
            .find(|&i| !undo.follow(&mut self.changes[i], false))
            .map_or(0, |i| i + 1);
        if let Some(last) =
            (self.next..self.changes.len()).find(|&i| !redo.follow(&mut self.changes[i], true))
        {
            self.changes.truncate(last);
        }
        self.changes.drain(..first);
        self.next -= first;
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

    // Text is being typed that goes nowhere. An Enter within it must not
    // place a caret and let the rest of it into the file.
    pub(super) fn refuse(&mut self) {
        self.leave_file();
        self.refused = Some(Instant::now());
    }

    fn settled(&self) -> bool {
        self.refused
            .is_none_or(|at| at.elapsed() > Duration::from_millis(750))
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

    fn current(&self, r: &Session) -> Option<usize> {
        let path = r.location.root()?.join(r.current.as_ref()?.relative());
        self.files.iter().position(|f| f.path == path)
    }

    pub fn follow(&mut self, r: &Session, old: &Text, new: &Text) -> bool {
        if old.editable
            && new.editable
            && old.version != new.version
            && let Some(i) = self.current(r)
            && Some(self.files[i].version) == old.version
            && let Some(version) = new.version
        {
            let file = &mut self.files[i];
            let had_undo = file.next != 0;
            file.follow(Outside::between(&old.contents(1), &new.contents(1)));
            file.version = version;
            self.group = None;
            self.saved = None;
            return had_undo && file.next == 0;
        }
        false
    }

    pub fn available(&self, r: &Session, redo: bool) -> bool {
        matches!(&r.doc, Some(Document::Text(t)) if t.editable)
            && self
                .current(r)
                .is_some_and(|i| self.files[i].available(redo))
    }

    fn empty(&self, r: &Session, redo: bool) -> String {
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
        r: &Session,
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
        let undone = matches!(actions[0], Action::Undo(false));
        let reverted = matches!(actions[0], Action::Revert(..));
        let (mut selected, mut steps, mut target) = if let Action::Undo(redo) = actions[0] {
            let Some(file) = previous.filter(|f| f.available(redo)) else {
                return Ok(None);
            };
            let change = &file.changes[if redo { file.next } else { file.next - 1 }];
            let (before, after) = change.sides(redo);
            let target = change.at..change.at + before.len();
            ensure!(
                value.get(target.clone()) == Some(before),
                "File changed on disk"
            );
            value.replace_range(target.clone(), after);
            // Lines that come back are read from the first of them.
            let lines = !redo
                && (change.at == 0 || old[..change.at].ends_with('\n'))
                && after.ends_with('\n')
                && !after.trim().is_empty();
            let caret = change.at + if lines { 0 } else { after.len() };
            (caret..caret, vec![], target)
        } else {
            let mut at = range.start;
            let mut tail = value.len() - range.end;
            let newline = if value[range.start..]
                .split_once('\n')
                .is_some_and(|(line, _)| line.ends_with('\r'))
                || t.endings[1].ends_with("CRLF")
            {
                "\r\n"
            } else {
                "\n"
            };
            let mut steps = vec![];
            for action in actions {
                let group = match action {
                    Action::Insert(_) => Some(Group::Typing),
                    Action::Indent { back: false } if range.is_empty() => Some(Group::Typing),
                    Action::Delete { back, word: false } if range.is_empty() => Some(if back {
                        Group::Backspace
                    } else {
                        Group::Delete
                    }),
                    _ => None,
                };
                let mut selected = None;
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
                    Action::Revert(_, old) => {
                        selected = Some(range.start..range.start);
                        old
                    }
                    Action::Cut => {
                        let line = range.is_empty();
                        if line {
                            range = value[..range.start].rfind('\n').map_or(0, |i| i + 1)
                                ..value[range.end..]
                                    .find('\n')
                                    .map_or(value.len(), |i| range.end + i + 1);
                        }
                        if !range.is_empty() {
                            let mut text = value[range.clone()].to_owned();
                            // The last line may have no ending to take along.
                            if line && !text.ends_with('\n') {
                                text.push_str(newline);
                            }
                            cut = Some(text);
                        }
                        String::new()
                    }
                    Action::Newline => {
                        let line = value[..range.start].rsplit('\n').next().unwrap();
                        let text = line.trim_start_matches([' ', '\t']);
                        let added = format!("{newline}{}", &line[..line.len() - text.len()]);
                        // Move the indentation down rather than leave it
                        // behind on a blank line.
                        if text.is_empty() {
                            range.start -= line.len();
                        }
                        added
                    }
                    Action::Indent { back } => {
                        let language = t.file_info.language;
                        if back || !range.is_empty() {
                            let (lines, added, after) =
                                indent::shift(&value, range, back, language);
                            range = lines;
                            selected = Some(after);
                            added
                        } else {
                            indent::tab(&value, range.start, language)
                        }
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
                let removed = value[range.clone()].to_owned();
                value.replace_range(range.clone(), &added);
                let (start, end) = (range.start, range.start + added.len());
                range = selected.unwrap_or(end..end);
                if added == removed {
                    continue;
                }
                let group = group.filter(|group| {
                    !added.contains('\n') && (*group == Group::Typing || !removed.contains('\n'))
                });
                let change = Change {
                    at: start,
                    removed,
                    added,
                };
                steps.push((change, group));
            }
            if value == old {
                // Pasting the same text still replaces the selection. Move
                // the caret without rewriting the file or changing undo.
                self.group = None;
                return Ok(Some(Edit::at(&value, range, bom)));
            }
            (range, steps, at..old.len() - tail)
        };
        let steady = steady(&old, &value, &target).filter(|_| !reverted);
        // Agents write to the same file while the reader types. Follow
        // each write that leaves this place alone, however many there are.
        // A busy machine can use up the time with a single attempt.
        let (mut disk, mut outside) = (old, vec![]);
        let (started, mut attempts) = (Instant::now(), 0);
        while let Some(latest) = replace(root, &relative, &disk, &value, bom)? {
            attempts += 1;
            ensure!(
                attempts < 10 || started.elapsed() < Duration::from_millis(250),
                "Another program keeps changing this file"
            );
            if latest == disk {
                continue;
            }
            let update = Outside::between(&disk, &latest);
            let offset = update.merge(&disk, &latest, &mut value, target.clone())?;
            for at in [&mut target.start, &mut target.end]
                .into_iter()
                .chain([&mut selected.start, &mut selected.end])
                .chain(steps.iter_mut().map(|(change, _)| &mut change.at))
            {
                *at = at.saturating_add_signed(offset);
            }
            outside.push(update);
            disk = latest;
        }
        let steady = steady.map(|(line, _)| (line, line_at(&value, target.start)));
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
        let concurrent = !outside.is_empty();
        for update in outside {
            file.follow(update);
        }
        let recorded = !steps.is_empty();
        if undone {
            file.next -= 1;
        } else if !recorded {
            file.next += 1;
        }
        let mut last = self.group.take().filter(|_| {
            index == Some(0)
                && self
                    .saved
                    .is_some_and(|i| i.elapsed() < Duration::from_millis(750))
        });
        for (change, group) in steps {
            file.record(change, group, last == group);
            last = group;
            self.group = group;
        }
        let version = crate::files::version(value.as_bytes(), bom);
        file.version = version;
        self.files.push_front(file);
        if recorded {
            self.trim();
        }
        self.undone = undone;
        self.saved = Some(Instant::now());

        let mut edit = Edit::at(&value, selected, bom);
        edit.steady = steady;
        edit.data = Some((value, version));
        edit.concurrent = concurrent.then_some(disk);
        Ok(Some(edit))
    }
}

impl App {
    // No field, menu or dialog takes the keys.
    fn reads_keys(&self, ctx: &Context) -> bool {
        self.dialog.is_none()
            && !self.transfer.modal()
            && !ctx.egui_wants_keyboard_input()
            && !Popup::is_any_open(ctx)
    }

    // Whether Enter and Tab are as good as any letter at this caret.
    pub(super) fn typing(&self, ctx: &Context) -> bool {
        let r = &self.session;
        self.reads_keys(ctx)
            && r.pending.is_none()
            && matches!(&r.doc, Some(Document::Text(t)) if t.editable)
            && r.view
                .selection
                .is_some_and(|s| s.kind == SelectionKind::Active && s.empty())
    }

    pub(super) fn edit_input(&mut self, ctx: &Context) {
        if !self.reads_keys(ctx) || ctx.current_pass_index() != 0 {
            return;
        }
        let r = &mut self.session;
        // The text belongs where the reader is about to land.
        if let Some(arrival) = &mut r.pending {
            ctx.input_mut(|i| arrival.typed.extend(i.events.extract_if(.., |e| types(e))));
            if !arrival.typed.is_empty() {
                ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
            }
            return;
        }
        if !self.edits.settled() && !matches!(r.doc, Some(Document::Text(_))) {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        }
        if let Some(Document::Table(table)) = &r.doc
            && ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, Input::Text(_) | Input::Cut | Input::Paste(_)))
            })
        {
            let text = match table.kind {
                crate::table::Input::Workbook => "Workbook preview is read-only".into(),
                crate::table::Input::Database => "Databases are read-only".into(),
                _ => {
                    let key = ctx.format_shortcut(&keys::SWITCH_VIEW);
                    format!("Table is read-only · {key} shows the source")
                }
            };
            self.typed_nowhere(text);
            self.edits.refuse();
            return;
        }
        if matches!(r.doc, Some(Document::Markdown(_)))
            && ctx.input(|i| {
                i.events.iter().any(|e| match e {
                    // Space turns the page.
                    Input::Text(text) => text != " ",
                    Input::Cut | Input::Paste(_) => true,
                    _ => false,
                })
            })
        {
            self.typed_nowhere("Preview is read-only · Enter opens this place in Source".into());
            self.edits.refuse();
            return;
        }
        if matches!(r.doc, Some(Document::Text(_))) {
            let actions = ctx.input(|i| i.events.iter().filter_map(input).collect::<Vec<_>>());
            if !actions.is_empty() {
                self.apply_edits(ctx, actions);
            }
        }
    }

    // What began this, such as a shortcut that isn't available, has said why.
    fn typed_nowhere(&mut self, hint: String) {
        if self.edits.settled() || self.notice.is_none() {
            self.message(hint);
        }
    }

    pub(super) fn undo(&mut self, ctx: &Context, redo: bool) {
        self.apply_edits(ctx, vec![Action::Undo(redo)]);
    }

    // Put back what the change around this row replaced.
    pub(super) fn revert(&mut self, ctx: &Context, row: usize) {
        if let Some(Document::Text(t)) = &self.session.doc
            && let Some((range, old)) = self.session.view.original(t, row)
        {
            self.apply_edits(ctx, vec![Action::Revert(range, old)]);
        }
    }

    fn read_only(ctx: &Context, r: &Session, t: &Text) -> String {
        if r.location.host().is_some() {
            "Files on another computer are read-only for now"
        } else if !r.local() {
            "This version is read-only · Only files on disk can be edited"
        } else if t.file_info.member {
            "Archive entries and table cells are read-only"
        } else if t.book.is_some() {
            "Paged files are read-only"
        } else if r.view.options.terminal(t.file_info) {
            let key = ctx.format_shortcut(&keys::SWITCH_VIEW);
            return format!("Preview is read-only · {key} shows the source");
        } else if r.view.options.format == Format::JsonFormatted {
            "Formatted preview is read-only · Switch to JSON source to edit"
        } else if r.view.mode == Mode::Previous {
            "Only the newer version can be edited"
        } else if t.encoding != "UTF-8" {
            "Only UTF-8 files can be edited"
        } else {
            // The same check as for saving knows what is special about it.
            let refused = r
                .current
                .as_ref()
                .filter(|h| !h.external)
                .and_then(|h| save::open(r.location.root()?, &h.relative()).err());
            if let Some(e) = refused {
                return e.to_string();
            }
            if t.lines[1].iter().any(|l| l.raw.contains('�')) {
                "Files with invalid UTF-8, shown as �, are read-only"
            } else {
                "This file is read-only"
            }
        }
        .into()
    }

    fn apply_edits(&mut self, ctx: &Context, actions: Vec<Action>) {
        let r = &mut self.session;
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
        let reverted = match &actions[0] {
            Action::Revert(range, _) => Some(range.clone()),
            _ => None,
        };
        // A reverted change is marked for reading, like the next one.
        let caret = r
            .view
            .selection
            .filter(|s| s.kind == SelectionKind::Active && reverted.is_none());
        let shift = matches!(actions[0], Action::Indent { .. });
        if shift {
            // Without a caret, Tab moves on to the next control.
            if !t.editable || caret.is_none() {
                return;
            }
        }
        if actions.iter().any(|a| matches!(a, Action::Indent { .. })) {
            ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
        }
        if !t.editable {
            let reason = Self::read_only(ctx, r, t);
            self.typed_nowhere(reason);
            self.edits.refuse();
            return;
        }
        let (undo, redo) = match actions[0] {
            Action::Undo(redo) => (true, redo),
            _ => (false, false),
        };
        let range = match caret {
            // Esc clears the caret, but undo still belongs to this file.
            _ if undo => Some(0..0),
            _ if reverted.is_some() => reverted,
            Some(selection) => selection.editable_range(t, shift),
            None if self.lookup.is_some() => return,
            None => {
                let enter = matches!(actions[0], Action::Newline);
                if enter
                    && self.edits.settled()
                    && let Some(mark) = mark(&r.view, t)
                {
                    r.view.stand(mark, t.page);
                    r.view.reveal_caret = true;
                    return;
                }
                let hint = hint(&r.view, t);
                self.typed_nowhere(hint.into());
                if !enter {
                    self.edits.refuse();
                }
                return;
            }
        };
        let Some(range) = range else {
            self.message("Only the newer version can be edited".into());
            return;
        };
        match self.edits.apply(ctx, r, t, range, actions) {
            Ok(Some(edit)) => {
                let backwards = caret.is_some_and(|s| s.head < s.anchor);
                let [mut anchor, mut head] = edit.selected;
                if backwards {
                    std::mem::swap(&mut anchor, &mut head);
                }
                let select = |view: &mut View, t: &Text| {
                    view.place(t, head.0, false, head.1);
                    // Shifted lines stay in sight, wherever their end is.
                    if anchor == head {
                        view.reveal_caret = true;
                    } else {
                        view.extend(t, anchor.0, anchor.1);
                    }
                };
                let Some((data, version)) = edit.data else {
                    select(&mut r.view, t);
                    return;
                };
                self.jobs.invalidate_file();
                self.loading = None;
                // Typing the last bracket of an SVG must not open a preview.
                r.view.options.format = Format::Text;
                let Some(Document::Text(text)) = r.doc.take() else {
                    unreachable!()
                };
                let read = text.version;
                let (outside, before) = if let Some(latest) = edit.concurrent
                    && r.route == Route::File
                    && r.change().is_some()
                {
                    r.view.track_concurrent(&text, &latest)
                } else {
                    (vec![], text.lines[1].len())
                };
                let view = &mut r.view;
                let pin = edit.steady.and_then(|(line, after)| {
                    // Of many lines, hold the first one in sight.
                    let hidden = if shift {
                        let shown = view.rows(&text).get(view.top()..)?;
                        shown.iter().find_map(|r| r.b)?.saturating_sub(line)
                    } else {
                        0
                    };
                    Some((after + hidden, view.pin(&text, line + hidden)?))
                });
                // Enter at the end of a line leaves that line where it is.
                let lines = data.lines().zip(&text.lines[1]);
                let kept = lines.take_while(|(new, old)| *new == old.raw).count();
                let after = Arc::new(text.edited(&data, view.mode, edit.bom, version));
                let delta = after.lines[1].len() as isize - before as isize;
                let follow = |line: usize| {
                    let shifted = line.saturating_add_signed(delta);
                    if line < kept {
                        line
                    } else if shifted >= head.0 {
                        shifted
                    } else {
                        line.min(head.0)
                    }
                };
                if delta != 0 {
                    view.updates = std::mem::take(&mut view.updates)
                        .into_iter()
                        .map(|(line, column)| (follow(line), column))
                        .collect();
                    view.layouts.follow(|line| Some(follow(line)));
                }
                view.hover = None;
                view.find.refresh();
                view.occurrences = Default::default();
                select(view, &after);
                view.hold(&after, pin);
                if caret.is_none() {
                    view.release_cursor();
                }
                r.search.changed();
                self.jobs
                    .highlight(&after, view.options.language_of(after.file_info));
                r.doc = Some(Document::Text(after));
                if let Some(h) = &r.current
                    && let Some(overlap) = r.overlaps.get_mut(&h.path)
                {
                    let versions = [read, Some(version)];
                    Arc::make_mut(overlap).follow(versions, |line| {
                        let (line, deleted) = crate::track::Remap::mapped(&outside, line, before)?;
                        (!deleted).then(|| follow(line))
                    });
                }
                if let Some(h) = &r.current
                    && r.marks.edited(&h.path, version)
                {
                    self.marks_changed();
                }
                self.interrupt();
                self.notice = None;
            }
            Ok(None) => {
                let text = self.edits.empty(r, redo);
                self.message(text);
            }
            Err(e) => {
                // Never save the tail of a failed typing gesture. Reload even
                // without a watcher and let the next deliberate edit retry.
                self.edits.refuse();
                r.leave_text();
                self.warn(format!("Edit not saved · {e:#}"));
                self.load(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merging_never_guesses_between_identical_lines() {
        let block = "same\n".repeat(12);
        let old = format!("{}\n{block}{}", "top\n".repeat(6), "end\n".repeat(8));
        let at = old.find("same").unwrap() + 25;
        let mut typed = old.clone();
        typed.insert(at, 'x');
        for n in [8, 18] {
            let replaced = old.replace(&block, &"same\n".repeat(n));
            assert!(
                Outside::between(&old, &replaced)
                    .merge(&old, &replaced, &mut typed, at..at)
                    .is_err()
            );
        }
        let latest = format!("🍊\n{old}");
        Outside::between(&old, &latest)
            .merge(&old, &latest, &mut typed, at..at)
            .unwrap();
        let mut expected = latest;
        expected.insert(at + "🍊\n".len(), 'x');
        assert_eq!(typed, expected);
        // Between two changes, an exact copy could just as well be meant.
        let twice = format!("one\n{block}two\n{block}three\n");
        let latest = twice.replace("one", "1").replace("three", "3");
        assert!(
            Outside::between(&twice, &latest)
                .merge(&twice, &latest, &mut twice.clone(), 30..30)
                .is_err()
        );
    }

    #[test]
    fn typing_and_undo_survive_changes_above_and_below() {
        let lines = |r: Range<usize>| r.map(|n| format!("{n}\n")).collect::<String>();
        let old = lines(0..40);
        let [above, near, below] = [1..16, 17..24, 25..40].map(lines);
        let latest = format!("use new;\n{above}x\n{near}y\n{below}");
        let at = old.find("20\n").unwrap();
        let mut typed = old.clone();
        typed.insert(at, 'x');
        Outside::between(&old, &latest)
            .merge(&old, &latest, &mut typed, at..at)
            .unwrap();
        assert_eq!(typed, latest.replace("\n20\n", "\nx20\n"));

        // The last step added a line above the first one. The line next to
        // the first one can change as well.
        let latest = latest.replace("\n19\n", "\nz\n");
        let step = |text: &str, added: &str| Change {
            at: old.find(text).unwrap(),
            removed: String::new(),
            added: added.into(),
        };
        let mut file = FileEdits {
            changes: [step("20\n", "0"), step("18\n", "17.5\n")].into(),
            next: 2,
            ..Default::default()
        };
        let edited = |text: &str| {
            text.replace("\n18\n", "\n17.5\n18\n")
                .replace("\n20\n", "\n020\n")
        };
        file.follow(Outside::between(&edited(&old), &edited(&latest)));
        assert_eq!(file.next, 2);
        let mut text = edited(&latest);
        for change in file.changes.iter().rev() {
            text.replace_range(change.at..change.at + change.added.len(), "");
        }
        assert_eq!(text, latest);
    }

    #[test]
    fn undo_never_repeats_a_line_that_another_program_put_back() {
        for latest in [
            "new\nalpha\nbeta\ngamma\n",
            "alpha 2\nbeta\ngamma\n",
            "alpha\nbeta\ngamma\nnew\n",
        ] {
            let mut file = FileEdits {
                changes: [Change {
                    at: "alpha\n".len(),
                    removed: "beta\n".into(),
                    added: String::new(),
                }]
                .into(),
                next: 1,
                ..Default::default()
            };
            file.follow(Outside::between("alpha\ngamma\n", latest));
            assert!(!file.available(false), "{latest}");
        }
    }

    #[test]
    fn the_page_holds_the_edited_line_except_for_whole_lines() {
        let old = "one\ntwo\nthree\n";
        let edit = |target: Range<usize>, added: &str| {
            let mut new = old.to_owned();
            new.replace_range(target.clone(), added);
            steady(old, &new, &target)
        };
        assert_eq!(edit(5..5, "x"), Some((1, 1)));
        assert_eq!(edit(7..7, "\n"), Some((1, 1)));
        assert_eq!(edit(3..4, ""), Some((0, 0)));
        assert_eq!(edit(4..8, "  two\n"), Some((1, 1)));
        assert_eq!(edit(4..8, ""), None);
        assert_eq!(edit(8..8, "new\n"), None);
    }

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
        order(&mut events, &mut pending, false);
        assert!(events.iter().all(|e| input(e).is_none()));
        assert!(matches!(pending.as_slice(), [Input::Text(s)] if s == "¢"));
    }

    #[test]
    fn enter_and_tab_wait_for_nothing_while_typing() {
        let events: Vec<_> = [Key::Enter, Key::Tab, Key::Enter]
            .map(|key| Input::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            })
            .into();
        for (typing, together) in [(true, 3), (false, 1)] {
            let mut now = events.clone();
            order(&mut now, &mut vec![], typing);
            assert_eq!(now.len(), together);
        }
    }

    #[test]
    fn a_held_shortcut_leaves_no_backlog() {
        let key = |pressed| Input::Key {
            key: Key::ArrowDown,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::ALT,
        };
        let (press, release) = (key(true), key(false));
        let mut events = vec![press.clone(); 3];
        let mut pending = vec![press.clone(), release.clone(), press.clone(), press.clone()];
        order(&mut events, &mut pending, false);
        assert_eq!(events, [press.clone(), release]);
        assert_eq!(pending, [press]);
    }
}
