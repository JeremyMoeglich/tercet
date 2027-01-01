//! An archive or a database is one file in the sidebar. Remember only the
//! path and reading position at each level, never what was read there, in
//! Back/Forward.
use super::*;
use crate::{
    pages::archive::{Directory, Listing, MAX_DEPTH, Row},
    table::Entry,
    text_menu::{self, Item},
    work::Work,
};

/// What the reader wants with an entry of the list.
#[derive(Clone, Copy)]
pub(super) enum Choice {
    Open,
    CopyPath,
    Save(usize),
}

#[derive(Default, Clone, PartialEq)]
pub(super) struct Place {
    pub path: Vec<Arc<str>>,
    lists: Vec<Position>,
    /// The value that is open, if the innermost file is a table.
    pub entry: Option<Arc<Entry>>,
}

#[derive(Default, Clone, PartialEq)]
struct Position {
    query: String,
    selected: Option<Arc<str>>,
    offset: f32,
    reveal: bool,
    all: bool,
}
impl Position {
    fn controls(&mut self, ui: &mut Ui, icons: &Icons, listing: &mut Listing, id: Id) -> bool {
        let dir = &listing.index;
        let n = dir.rows.len();
        let partial = dir.changed().is_some_and(|count| count != 0 && count < n);
        let mut reset = false;
        ui.add_space(8.);
        let reserve = if partial { 310. } else { 204. };
        let width = (ui.available_width() - reserve).clamp(78., 340.);
        let edit = query_field(&mut self.query)
            .id(id)
            .desired_width(width)
            .hint_text("Filter archive paths");
        reset |= search_field(ui, edit, std::mem::take(&mut listing.focus_search)).changed();
        if !self.query.is_empty()
            && icons
                .button(ui, Icon::X, "", false)
                .on_hover_text("Clear filter")
                .clicked()
        {
            self.query.clear();
            reset = true;
        }
        let results = listing.filter.get().or_else(|| listing.visible.get());
        let count = match dir.changed() {
            _ if !self.query.is_empty() => match results.map(Vec::len) {
                Some(1) => "1 match".to_owned(),
                Some(n) => format!("{n} matches"),
                None => "Filtering…".to_owned(),
            },
            Some(0) if dir.changed_root().is_some() => "Contents unchanged".to_owned(),
            Some(0) if n > 0 => "No file changes".to_owned(),
            Some(c) if c > 0 && dir.unknown > 0 => format!("{c} to check"),
            Some(c) if c > 0 => format!("{c} changed"),
            _ if n == 1 => "1 file".into(),
            _ => format!("{n} files"),
        };
        let text = if ui.available_width() < 250. && partial {
            count
        } else {
            format!("{}   ·   {count}", dir.kind.label())
        };
        let summary = ui.label(label(text, DIM));
        if dir.changed().is_some() {
            summary.on_hover_text("Compares sizes, CRC32, links and executable flags.\nIgnores dates and compression.");
        }
        if partial {
            let title = if self.all {
                "Changes only".to_owned()
            } else if self.query.is_empty() || ui.available_width() < 150. {
                format!("Show all {n}")
            } else {
                "Include unchanged".to_owned()
            };
            if button(ui, title, false).clicked() {
                self.all = !self.all;
                reset = true;
            }
        }
        reset
    }

    fn accepts(&self, changed: Option<usize>) -> impl Fn(&Row) -> bool + use<> {
        let filter = tree::PathFilter::new(&self.query);
        let all = self.all || changed.unwrap_or_default() == 0;
        move |row| (all || row.change() != '=') && filter.matches(&row.name, None)
    }

    fn filter(&self, ctx: &Context, dir: &Arc<Directory>) -> Work<Vec<usize>> {
        if self.query.trim().is_empty() {
            return Work::Ready(match &dir.changes {
                Some(ids) if !ids.is_empty() && !self.all => ids.clone(),
                _ => (0..dir.rows.len()).collect(),
            });
        }
        let accepts = self.accepts(dir.changed());
        let dir = dir.clone();
        let mut i = 0;
        Work::scan(ctx, move |out: &mut Vec<usize>, slice| {
            while let Some(row) = dir.rows.get(i) {
                if slice.checkpoint(i, || row.name.len() > 512) {
                    return false;
                }
                if accepts(row) {
                    out.push(i);
                }
                i += 1;
            }
            true
        })
    }
}

impl Place {
    pub fn follow(&mut self, stack: &crate::pages::archive::Stack) {
        for ((key, pos), dir) in self.path.iter_mut().zip(&mut self.lists).zip(stack) {
            if let Some(row) = dir.row(key)
                && *key != row.name
            {
                *key = row.name.clone();
                pos.selected = Some(key.clone());
                if !tree::PathFilter::new(&pos.query).matches(key, None) {
                    pos.query.clear();
                }
                pos.reveal = true;
            }
        }
    }

    pub fn name(&self) -> Option<&str> {
        let entry = self.entry.as_ref().map(|entry| entry.name.as_str());
        entry.or_else(|| self.path.last().map(AsRef::as_ref))
    }

    /// Whether this is only a part of the file.
    pub fn inside(&self) -> bool {
        self.entry.is_some() || !self.path.is_empty()
    }

    /// How deep to return to. A value belongs to its table.
    pub fn outer(&self) -> usize {
        self.entry.as_ref().map_or(0, |_| self.path.len())
    }

    /// Whether both are at the same file or value.
    pub fn same(&self, other: &Self) -> bool {
        self.path == other.path && self.entry == other.entry
    }

    pub fn describe(&self, mut outer: String) -> String {
        let entry = self.entry.iter().map(|entry| entry.name.as_str());
        for name in self.path.iter().map(AsRef::as_ref).chain(entry) {
            outer.push_str("  ›  ");
            outer.push_str(&one_line(name));
        }
        outer
    }
    pub fn location(&self, visit: &Visit, snapshot: Option<&Snapshot>) -> String {
        if !self.inside() {
            return visit.hit.location(snapshot);
        }
        let hit = &visit.hit;
        let mut path = self.describe(hit.path_on_side(snapshot, hit.base).into());
        if let Some(line) = hit.line {
            path.push_str(&format!(":{}", line + 1));
        }
        path
    }

    pub fn trail(&self, ui: &mut Ui, outer: &str) -> Option<usize> {
        let mut up = None;
        let width = (ui.available_width() * 0.43 - 20.).max(20.);
        let table = self.entry.as_ref().map(|_| self.path.len());
        let count = self.path.len() + usize::from(table.is_some());
        if count == 0 {
            return None;
        }
        let first = if width < 74. * count as f32 {
            count - 1
        } else {
            0
        };
        if first > 0
            && width > 52.
            && link(ui, label("…", ACCENT))
                .on_hover_text(format!("Show files in {outer}"))
                .clicked()
        {
            up = Some(0);
        }
        for depth in first..count {
            let path = if depth == 0 {
                outer
            } else {
                &self.path[depth - 1]
            };
            let name = one_line(path.rsplit('/').next().unwrap_or(path));
            let short = fit(ui, &name, width / (count - first) as f32);
            if link(ui, label(short, ACCENT))
                .on_hover_text(if table == Some(depth) {
                    format!("Return to {path}")
                } else {
                    format!("Show files in {path}")
                })
                .clicked()
            {
                up = Some(depth);
            }
            ui.label(label("›", DIM));
        }
        up
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        listing: &mut Listing,
        icons: &Icons,
        foil: &Foil,
        labels: [&str; 2],
        active: bool,
    ) -> Option<(Choice, Arc<str>)> {
        const ROW: f32 = 28.;
        if self.lists.len() == self.path.len() {
            self.lists.push(Position::default());
        }
        let pos = self.lists.last_mut()?;
        let id = Id::unique("archive-filter");
        let focused = ui.memory(|m| m.has_focus(id) || m.had_focus_last_frame(id));
        let keyboard = active
            && (focused || !ui.ctx().egui_wants_keyboard_input())
            && !Popup::is_any_open(ui.ctx());
        let mut step = 0;
        if keyboard {
            let page = ((ui.available_height() / ROW) as usize).saturating_sub(1);
            step = list_step(ui, page);
            // In the filter, these move the cursor.
            let end = listing.index.rows.len() as isize;
            for (key, to) in [(Key::Home, -end), (Key::End, end)] {
                if !focused && ui.input(|i| i.key_pressed(key)) {
                    step = to;
                }
            }
        }
        let mut reset = false;
        if active && focused && ui.input(|i| i.key_pressed(Key::Escape)) {
            reset = !pos.query.is_empty();
            pos.query.clear();
        }

        ui.add_space(6.);
        reset |= ui
            .horizontal(|ui| pos.controls(ui, icons, listing, id))
            .inner;
        let dir = &listing.index;
        let n = dir.rows.len();
        let partial = dir.changed().is_some_and(|count| count != 0 && count < n);
        let note = |ui: &mut Ui, text: &str| {
            ui.horizontal(|ui| {
                ui.add_space(8.);
                ui.add(Label::new(label(text, DIM)).truncate())
                    .on_hover_text(text);
            });
        };
        if let Some((a, b)) = dir.changed_root() {
            let text = format!("Folder renamed   {}  →  {}", one_line(a), one_line(b));
            note(ui, &text);
        }
        if dir.unknown > 0 {
            let text = match dir.unknown {
                1 => "The encrypted file marked ? can only be compared with its password · Open it to enter one".into(),
                n => format!("The {n} encrypted files marked ? can only be compared with their password · Open one to enter it"),
            };
            note(ui, &text);
        }
        if let Some((files, all)) = dir.covered {
            let (files, all) = (size_label(files), size_label(all));
            let text =
                format!("These files are only {files} of {all} · Hex shows all of the image");
            note(ui, &text);
        }
        if dir.duplicates {
            note(ui, "Duplicate paths · Showing the last entry for each path");
        }
        ui.add_space(6.);
        if reset
            || matches!(
                (&listing.visible, &listing.filter),
                (Work::Empty, Work::Empty)
            )
        {
            listing.filter = pos.filter(ui.ctx(), dir);
            listing.keys = ListKeys {
                reveal: reset,
                ..Default::default()
            };
        }
        // Keep the last list in place while a long query finishes, but
        // apply navigation and Enter only to results of the latest query.
        let refresh = listing.filter.get().is_some();
        if refresh {
            listing.visible = std::mem::take(&mut listing.filter);
            if reset && !pos.query.is_empty() {
                ui.ctx().request_repaint();
            }
        }
        let pending = listing.filter.pending();
        if !keyboard {
            listing.keys.enter = false;
        }
        let ListKeys {
            step,
            enter: mut open,
            reveal: reset,
        } = listing
            .keys
            .read(pending, step, keyboard && ui.input(keys::enter));
        let visible = listing.visible.get()?;
        if visible.is_empty() {
            pos.selected = None;
            pos.offset = 0.;
            ui.vertical_centered(|ui| {
                ui.add_space(28.);
                ui.label(label(
                    if n == 0 {
                        "No files in this archive"
                    } else {
                        if partial && !pos.all {
                            "No matching changed files"
                        } else {
                            "No matching paths"
                        }
                    },
                    DIM,
                ));
            });
            return None;
        }
        let here = if reset {
            0
        } else {
            pos.selected
                .as_ref()
                .and_then(|name| {
                    visible
                        .binary_search_by(|i| dir.rows[*i].name.cmp(name))
                        .ok()
                })
                .unwrap_or_default()
        };
        let mut cursor = here.saturating_add_signed(step).min(visible.len() - 1);
        ui.spacing_mut().item_spacing.y = 0.;
        let mut scroll = row_list(
            ui,
            "archive",
            ROW,
            ui.available_height(),
            (step != 0).then_some(cursor),
        );
        if refresh {
            let saved = if reset {
                0.
            } else if std::mem::take(&mut pos.reveal) {
                let y = cursor as f32 * ROW;
                pos.offset
                    .clamp((y + ROW - ui.available_height()).max(0.).min(y), y)
            } else {
                pos.offset
            };
            scroll = scroll.vertical_scroll_offset(saved);
        }
        let mut chosen = None;
        let result = scroll.show_rows(ui, ROW, visible.len(), |ui, range| {
            for i in range {
                let entry = &dir.rows[visible[i]];
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let p = ui.painter().with_clip_rect(rect);
                let ink = foil.row(
                    &p,
                    Surface::Field,
                    rect,
                    (i == cursor).then_some(response.id),
                    response.hovered(),
                );
                let at = rect.left_center();
                let mut x = 15.;
                if dir.changed().is_some() {
                    let (sign, color) = match entry.change() {
                        'A' => ("+", ink.plus),
                        'D' => ("−", ink.minus),
                        'M' => ("M", ink.accent),
                        '?' => ("?", ink.dim),
                        _ => ("", ink.dim),
                    };
                    p.text(
                        at + vec2(x, 0.),
                        Align2::CENTER_CENTER,
                        sign,
                        FontId::proportional(13.),
                        color,
                    );
                    x += 19.;
                }
                icons.file(&p, &entry.name, at + vec2(x, 0.), ink.dim);
                let sizes = p.text(
                    rect.right_center() - vec2(16., 0.),
                    Align2::RIGHT_CENTER,
                    detail(entry),
                    FontId::proportional(12.),
                    ink.dim,
                );
                let start = at + vec2(x + 16., 0.);
                let name = one_line(&entry.name);
                let room = (sizes.left() - start.x - 10.).max(0.);
                let (folder, file) = name.rsplit_once('/').unwrap_or(("", &name));
                let filename = fit(ui, file, room);
                let mut end = p
                    .text(
                        start,
                        Align2::LEFT_CENTER,
                        &filename,
                        FontId::proportional(13.),
                        ink.fg,
                    )
                    .right();
                let mut truncated = filename != file;
                if !folder.is_empty() {
                    end += 10.;
                    let width = (sizes.left() - end - 10.).max(0.);
                    let short = if width > 28. {
                        fit_at(ui, folder, width, 12.)
                    } else {
                        String::new()
                    };
                    p.text(
                        pos2(end, start.y),
                        Align2::LEFT_CENTER,
                        &short,
                        FontId::proportional(12.),
                        ink.dim,
                    );
                    truncated |= short != folder;
                }
                if truncated {
                    response.clone().on_hover_text(&*name);
                }
                let right = response.secondary_clicked();
                if !pending && (right || response.clicked()) {
                    cursor = i;
                    open = !right;
                }
                // Other entries can take this place while the menu is open.
                if i == cursor && text_menu::opened(&response).is_some() {
                    chosen = menu(&response, dir, entry, labels);
                }
                response.on_hover_cursor(CursorIcon::PointingHand);
            }
        });
        pos.offset = result.state.clamped_offset().y;
        pos.selected = Some(dir.rows[visible[cursor]].name.clone());
        let chosen = chosen.or(open.then_some(Choice::Open))?;
        Some((chosen, pos.selected.clone()?))
    }
}

fn menu(response: &Response, dir: &Directory, entry: &Row, labels: [&str; 2]) -> Option<Choice> {
    let save = |side: usize| {
        entry.items[side].filter(|item| !item.link && dir.may_open(item))?;
        let title = if entry.change() == 'M' {
            save_title(Some(labels[side]))
        } else if side == 0 && entry.items[1].is_some() {
            return None;
        } else {
            save_title(None)
        };
        Some(Item::new(title, None, Choice::Save(side)))
    };
    text_menu::show(
        response,
        &[
            &[Some(Item::new("Open", Some(keys::OPEN), Choice::Open))],
            &[
                Some(Item::new("Copy entry path", None, Choice::CopyPath)),
                save(0),
                save(1),
            ],
        ],
    )
}

/// What saving a version is called, by its name if there is another one.
pub(super) fn save_title(version: Option<&str>) -> std::borrow::Cow<'static, str> {
    version.map_or("Save a copy…".into(), |name| {
        format!("Save a copy ({name})…").into()
    })
}

fn detail(row: &Row) -> String {
    let locked = row.items.map(|item| Some(item?.locked.is_some()));
    let note = match locked {
        [Some(false), Some(true)] => "Now encrypted   ",
        [Some(true), Some(false)] => "No longer encrypted   ",
        _ if locked.contains(&Some(true)) => "Encrypted   ",
        _ if row.items.iter().flatten().any(|m| m.link) => "Link   ",
        _ => "",
    };
    let text = match row.items {
        [Some(a), Some(b)] if a.size != b.size => {
            let (left, right) = (size_label(a.size), size_label(b.size));
            if left == right {
                format!("{right}  ({:+} B)", b.size as i128 - a.size as i128)
            } else {
                format!("{left} → {right}")
            }
        }
        [Some(a), Some(b)] if a.executable != b.executable => if b.executable {
            "Now executable"
        } else {
            "No longer executable"
        }
        .to_owned(),
        [Some(a), _] | [_, Some(a)] => size_label(a.size),
        _ => String::new(),
    };
    format!("{note}{text}")
}

impl Session {
    pub(super) fn entry_only(&self) -> Option<Mode> {
        if let Some(entry) = &self.archive.entry {
            return entry.only;
        }
        if self.view.mode != Mode::Compare {
            return None;
        }
        let (name, parents) = self.archive.path.split_last()?;
        Mode::only(self.archives.get(parents.len())?.row(name)?.change())
    }

    // Alt+Down enters changed archives. Alt+Page Down walks the
    // surrounding list without descending into an archive.
    pub fn adjacent_member(&self, back: bool, changes: bool) -> Option<(usize, Arc<str>)> {
        if changes {
            if self.view.mode != Mode::Compare {
                return None;
            }
            // A second arrow can arrive before the list has ever been
            // drawn. Review order belongs to the archive, not its filter.
            if let Some(Document::Archive(list)) = &self.doc
                && self.archive.path.len() < MAX_DEPTH
                && let Some(entries) = &list.index.changes
                && let Some(i) = crate::diff::next_change(entries, None, back)
            {
                return Some((self.archive.path.len(), list.index.rows[i].name.clone()));
            }
        }
        for (depth, (dir, name)) in self
            .archives
            .iter()
            .zip(&self.archive.path)
            .enumerate()
            .rev()
        {
            let Ok(i) = dir.rows.binary_search_by(|row| row.name.cmp(name)) else {
                continue;
            };
            let next = if changes {
                dir.changes
                    .as_ref()
                    .and_then(|entries| crate::diff::next_change(entries, Some(i), back))
                    .map(|j| &dir.rows[j])
            } else {
                let visible = self.archive.lists[depth].accepts(dir.changed());
                if back {
                    dir.rows[..i].iter().rev().find(|r| visible(r))
                } else {
                    dir.rows[i + 1..].iter().find(|r| visible(r))
                }
            };
            if let Some(row) = next {
                return Some((depth, row.name.clone()));
            }
        }
        None
    }
}

impl Visit {
    /// Start reading something else in the same file.
    fn enter(&mut self) {
        self.options = Options::default();
        self.bookmark = None;
        self.caret = Default::default();
        self.context = None;
        self.viewport = None;
        self.hit.line = None;
        self.hit.base = self.mode == Mode::Previous;
        self.block = 0;
    }
}

impl App {
    pub(super) fn visit_member(&mut self, name: Option<Arc<str>>, depth: usize, jump: Jump) {
        if depth >= MAX_DEPTH {
            self.message(format!(
                "Archives can be opened up to {MAX_DEPTH} levels deep"
            ));
            return;
        }
        let Some(mut visit) = self.session.visit() else {
            return;
        };
        self.session.remember(visit.clone());
        let entry = visit.archive.entry.take();
        let table = entry.filter(|_| name.is_none() && depth == visit.archive.path.len());
        visit.archive.path.truncate(depth);
        visit.archive.lists.truncate(depth + 1);
        if let Some(name) = name {
            if let Some(pos) = visit.archive.lists.get_mut(depth)
                && pos.selected.as_ref() != Some(&name)
            {
                pos.selected = Some(name.clone());
                if matches!(jump, Jump::Change { .. }) {
                    pos.query.clear();
                }
                pos.reveal = true;
            }
            visit.archive.path.push(name);
        }
        visit.enter();
        if let Some(table) = table {
            visit.options = table.options;
            visit.bookmark = Some(Arc::new(Bookmark::Table(table.location.clone())));
        }
        self.restore_at(visit, Some(jump), None);
    }

    /// Go on to the same value or all of the next row of a table.
    pub(super) fn step_entry(&mut self, back: bool) -> bool {
        let r = &mut self.session;
        let Some(mut visit) = r.visit() else {
            return false;
        };
        let (Some(entry), Some(table)) = (&visit.archive.entry, &mut r.table) else {
            return false;
        };
        let options = entry.options;
        if !table.step(back) {
            return false;
        }
        let Some(next) = table.entry(options) else {
            return false;
        };
        r.remember(visit.clone());
        // Another record of the same kind can be read in the same way.
        let (options, bookmark) = (visit.options, visit.bookmark.take());
        visit.enter();
        (visit.options, visit.bookmark) = (options, bookmark);
        visit.archive.entry = Some(Arc::new(next));
        self.restore_at(visit, Some(Jump::Start), None);
        true
    }

    /// Open the selected row or value of a table on its own.
    pub(super) fn visit_entry(&mut self) {
        let r = &mut self.session;
        let Some(mut visit) = r.visit().filter(|visit| visit.archive.entry.is_none()) else {
            return;
        };
        let Some(Document::Table(table)) = &r.doc else {
            return;
        };
        let Some(entry) = table.entry(visit.options) else {
            return;
        };
        r.remember(visit.clone());
        visit.archive.entry = Some(Arc::new(entry));
        visit.enter();
        self.restore_at(visit, Some(Jump::Start), None);
    }
}
