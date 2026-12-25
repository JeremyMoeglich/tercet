//! The list of files beside the page.
use super::*;
use sidebar::ROW;
use std::collections::VecDeque;
use tree::Order;

#[derive(Default)]
pub(super) struct TreeNav {
    pub row: Option<usize>,
    // Select this folder as soon as it is listed.
    pub folder: Option<String>,
    // Expanding a directory can require another disk listing. Preserve the
    // order of Left/Right and vertical movement across that boundary.
    pending: VecDeque<Key>,
}

impl TreeNav {
    pub fn cancel_open(&mut self) {
        if self.pending.back() == Some(&Key::Enter) {
            self.pending.pop_back();
        }
    }

    pub fn reanchor(&mut self, ctx: &Context, old: &[tree::Row], rows: &[tree::Row]) {
        if let Some(folder) = self.folder.take() {
            self.row = (rows.iter()).position(|row| row.folder && *row.path == *folder);
        } else if let Some(old) = self.row.and_then(|i| old.get(i)) {
            self.row = rows
                .iter()
                .position(|row| row.path == old.path && row.folder == old.folder);
            if self.row.is_none() {
                self.pending.clear();
                ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            }
        }
    }

    pub(super) fn capture(&mut self, ui: &Ui) {
        use Key::*;
        ui.input_mut(|i| {
            i.events.retain(|e| {
                let Some((key, Modifiers::NONE, _)) = keys::press(e) else {
                    return true;
                };
                let take = match key {
                    ArrowUp | ArrowDown | PageUp | PageDown | Enter => true,
                    // Until a row is selected, Left and Right edit the filter.
                    ArrowLeft | ArrowRight => self.row.is_some() || !self.pending.is_empty(),
                    _ => false,
                };
                if take {
                    self.pending.push_back(key);
                }
                !take
            });
        });
    }
}

pub(super) struct FileList {
    pub filter: tree::Filter,
    pub tree: Tree,
    pub rows: Vec<tree::Row>,
    // Preserve the review order while the sidebar shows disk or a snapshot.
    pub change_order: crate::work::Work<Box<Tree>>,
    pub expansions: [tree::Expansion; 3],
    pub filtering: bool,
    pub reveal: bool,
    pub scroll_to: Option<usize>,
    pub reset_scroll: bool,
    // The first row in view, and how far a new listing moved it.
    pub top_row: usize,
    pub top_moved: isize,
}

impl FileList {
    pub fn new(all: bool) -> Self {
        Self {
            filter: tree::Filter {
                all,
                ..Default::default()
            },
            tree: Default::default(),
            rows: vec![],
            change_order: Default::default(),
            expansions: Default::default(),
            filtering: false,
            reveal: false,
            scroll_to: None,
            reset_scroll: true,
            top_row: 0,
            top_moved: 0,
        }
    }

    fn folds(&self) -> usize {
        if self.filter.active() {
            1
        } else if self.filter.all {
            2
        } else {
            0
        }
    }

    // Files can join or leave the list at any time. What is in view stays
    // where it is, as far as it is still listed.
    pub(super) fn replace_rows(&mut self, rows: Vec<tree::Row>) {
        let place = |old: &tree::Row| {
            let same = |row: &tree::Row| row.path == old.path && row.folder == old.folder;
            rows.iter().position(same)
        };
        if !self.reset_scroll {
            let view = self.rows.iter().enumerate().skip(self.top_row).take(50);
            let mut moves = view.filter_map(|(i, old)| Some(place(old)? as isize - i as isize));
            let moved = if self.tree.order == Order::Size {
                // A file that grows leaves the ones around it.
                let mut moves: Vec<_> = moves.collect();
                moves.sort_unstable();
                moves.get(moves.len() / 2).copied()
            } else {
                moves.next()
            };
            let moved = moved.unwrap_or(0);
            // Another listing can arrive before this one is drawn.
            self.top_row = self.top_row.saturating_add_signed(moved);
            self.top_moved += moved;
        }
        self.rows = rows;
    }
}

impl Session {
    pub(super) fn reveal_file(&mut self) {
        if self.list.filtering || !std::mem::take(&mut self.list.reveal) {
            return;
        }
        let Some(hit) = &self.current else { return };
        let idx = self.list.folds();
        if self.list.tree.reveal(
            &hit.path,
            &mut self.list.expansions[idx],
            self.list.filter.all,
        ) {
            self.list.rows = self
                .list
                .tree
                .rows(&self.list.expansions[idx], self.list.filter.all);
        }
        // A group of repeated edits stands for its files while it is folded.
        let file = self.list.tree.position(&hit.path);
        self.list.scroll_to = file.and_then(|i| {
            self.list.rows.iter().position(|row| {
                row.files.contains(&i) && !row.open && (!row.folder || row.group.is_some())
            })
        });
    }

    pub(super) fn expand_disk_path(&mut self) -> bool {
        self.disk_list()
            && !self.list.filter.active()
            && self
                .current
                .as_ref()
                .is_some_and(|hit| self.list.expansions[2].expand_to(&hit.path))
    }

    pub(super) fn tree_hit(&self, path: &str) -> Hit {
        Hit {
            disk: self.disk_list(),
            ..Hit::file(path)
        }
    }
}

impl App {
    pub(super) fn list_mode(&self) -> Mode {
        if self.session.list.filter.all {
            Mode::Current
        } else {
            Mode::Compare
        }
    }

    pub(super) fn filter(&mut self) {
        let r = &mut self.session;
        if let Some(files) = r.files(r.disk_list()) {
            if r.list.reveal {
                r.expand_disk_path();
            }
            r.list.filtering = true;
            self.jobs.filter(crate::jobs::Listing {
                files,
                filter: r.list.filter.clone(),
                order: self.preferences.order,
                expansion: r.list.expansions[r.list.folds()].clone(),
                stats: r.stats.clone(),
                repeats: r.repeats.clone(),
                reviewed: if r.list.filter.hides_reviewed() {
                    r.marks.active.clone()
                } else {
                    Default::default()
                },
            });
        } else {
            r.list.filtering = false;
            self.jobs.clear_filter();
        }
    }

    // The same files, in another order.
    pub(super) fn relist(&mut self) {
        if self.session.list.filter.all {
            self.session.list.change_order = Default::default();
        } else {
            self.filter();
        }
    }

    pub(super) fn refilter(&mut self) {
        self.session.list.change_order = Default::default();
        self.tree_nav = Default::default();
        self.session.list.expansions[1] = Default::default();
        self.session.list.reset_scroll = true;
        self.session.list.reveal = !self.session.list.filter.active();
        self.filter();
    }

    pub(super) fn sort(&mut self, order: Order) {
        self.preferences.order = order;
        self.refilter();
        // The largest changes are at the top, wherever the open file is.
        self.session.list.reveal &= order != Order::Size;
    }

    pub(super) fn filter_folder(&mut self, path: &str) {
        self.session.list.filter.query = format!("./{path}/");
        self.refilter();
    }

    pub(super) fn show_all(&mut self, all: bool) {
        let r = &mut self.session;
        r.leave_text();
        // A pasted folder link or Reveal may have changed the query before
        // switching tabs. Only reuse a complete, unfiltered Changes order.
        let reuse = all
            && !r.list.filter.all
            && !r.list.filtering
            && !r.list.filter.active()
            && r.s
                .as_ref()
                .is_some_and(|s| s.changes.len() == r.list.tree.files.len());
        let old = std::mem::take(&mut r.list.tree);
        r.list.filter.all = all;
        r.list.rows.clear();
        // F4 follows the previous search, even if Reveal switches lists.
        // Disk results may need rechecking once we stop watching the tree.
        if r.search.disk && !r.disk_list() {
            r.search.changed();
        }
        self.refilter();
        if reuse {
            self.session.list.change_order = crate::work::Work::Ready(Box::new(old));
        }
    }

    pub(super) fn reveal_current(&mut self) {
        self.sidebar_hidden = false;
        let r = &mut self.session;
        r.list.reveal = true;
        if !r.list.filtering {
            r.reveal_file();
            if r.list.scroll_to.is_some() {
                return;
            }
        }
        // Unchanged paths live only in the full list and deletions only
        // in Changes. Clear filters in the list that needs to reveal it.
        let all = r
            .change()
            .is_none_or(|c| r.list.filter.all && c.kind != 'D');
        if r.list.filter.all != all {
            r.list.filter.all = all;
            r.list.filter.clear();
            self.show_all(all);
        } else if r.list.filter.active() || r.expand_disk_path() {
            r.list.filter.clear();
            self.refilter();
        }
    }

    /// Select a folder of this project in the list of all files.
    pub(super) fn show_folder(&mut self, path: &str) {
        self.sidebar_hidden = false;
        let r = &mut self.session;
        r.leave_text();
        r.list.filter.query.clear();
        r.list.expansions[2].expand_to(&format!("{path}/"));
        self.show_all(true);
        self.session.list.reveal = false;
        self.tree_nav.folder = Some(path.to_owned());
        self.focus_filter = true;
    }

    pub(super) fn fold(&mut self, path: Option<String>, open: bool) {
        let r = &mut self.session;
        let disk = r.disk_list();
        let idx = r.list.folds();
        let folds = &mut r.list.expansions[idx];
        if let Some(path) = path {
            folds.toggle(path);
        } else {
            folds.set_all(open);
        }
        if r.list.filtering || disk {
            self.filter();
        } else {
            r.list.rows = r.list.tree.rows(folds, r.list.filter.all);
        }
    }

    pub(super) fn tree_input(&mut self, field: &Response) {
        if !field.has_focus() || field.clicked() {
            self.tree_nav = Default::default();
            return;
        }
        while !self.session.list.filtering
            && let Some(key) = self.tree_nav.pending.pop_front()
        {
            let rows = &self.session.list.rows;
            let Some(last) = rows.len().checked_sub(1) else {
                continue;
            };
            let current = self.tree_nav.row.filter(|i| *i <= last);
            let i = match current {
                Some(i) => i,
                None if key == Key::Enter => rows.iter().position(|r| !r.folder).unwrap_or(0),
                None => 0,
            };
            let row = &rows[i];
            let step = if matches!(key, Key::PageDown | Key::PageUp) {
                let height = field.ctx.content_rect().bottom() - field.rect.bottom();
                ((height / ROW) as usize).max(1)
            } else {
                1
            };
            let next = match key {
                Key::ArrowDown | Key::PageDown => current.map_or(step - 1, |i| i + step).min(last),
                Key::ArrowUp | Key::PageUp => current.unwrap_or(rows.len()).saturating_sub(step),
                Key::ArrowLeft if !row.open => rows[..i]
                    .iter()
                    .rposition(|r| r.indent < row.indent)
                    .unwrap_or(i),
                Key::ArrowRight if row.open || !row.folder => {
                    i + usize::from(rows.get(i + 1).is_some_and(|r| r.indent > row.indent))
                }
                Key::Enter if !row.folder => {
                    field.surrender_focus();
                    self.open(self.session.tree_hit(&row.path), self.list_mode());
                    self.tree_nav = Default::default();
                    return;
                }
                _ if row.link.is_some() => {
                    let path = row.path.clone();
                    self.follow_row(&path);
                    return;
                }
                _ => {
                    self.fold(Some(row.path.to_string()), false);
                    i
                }
            };
            self.tree_nav.row = Some(next);
            self.session.list.scroll_to = Some(next);
        }
    }
}
