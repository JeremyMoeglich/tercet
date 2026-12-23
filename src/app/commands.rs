use super::*;
use crate::lsp::Target;
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Open(Dialog),
    Working(Local),
    BranchChanges,
    Refresh,
    Commits,
    CommitDetails,
    FileHistory,
    LineOrigin,
    Symbol(Target),
    EndInspection,
    PinScope,
    PreviousScope,
    FolderScope,
    ReopenScope,
    Navigate(bool),
    Filter,
    Sidebar,
    Locate,
    Fold(bool),
    Sort(tree::Order),
    List(bool),
    Unreviewed,
    ShowMatches,
    ResumeReview,
    ShowUpdate,
    Mark(bool),
    StepFile(bool),
    StepChange(bool),
    JsonChange(bool),
    ExploreJson,
    JsonPointer,
    JsonValue,
    StepResult(bool),
    StepMatch(bool),
    Find,
    Undo(bool),
    Wrap,
    Whitespace,
    IgnoreSpace,
    Minimap,
    Split,
    Collapse,
    SetMode(Mode),
    CopyPath(bool),
    CopyFilePatch,
    CopyHunk,
    CopyLocation,
    FileOnDisk(Desktop),
}

use Action::*;
use Dialog::*;

pub(super) type Command<T = &'static str> = (T, Option<KeyboardShortcut>, Action);

const COMMANDS: &[Command] = &[
    ("Go to file", Some(keys::FILES), Open(Paths)),
    ("Search in files", Some(keys::SEARCH), Open(Content)),
    ("Find in file", Some(keys::FIND), Find),
    (
        "Inspect JSON field in explorer",
        Some(keys::DEFINITION),
        ExploreJson,
    ),
    (
        "Go to definition",
        Some(keys::DEFINITION),
        Symbol(Target::Definition),
    ),
    ("Next change", Some(keys::NEXT_CHANGE), StepChange(false)),
    (
        "Previous change",
        Some(keys::PREVIOUS_CHANGE),
        StepChange(true),
    ),
    ("Resume review", Some(keys::ADVANCE), ResumeReview),
    ("Show next edit on disk", Some(keys::ADVANCE), ShowUpdate),
    (
        "Mark reviewed and open next unreviewed file",
        Some(keys::ADVANCE),
        Mark(true),
    ),
    ("Mark file reviewed", Some(keys::REVIEWED), Mark(false)),
    ("Next file in list", Some(keys::NEXT_FILE), StepFile(false)),
    (
        "Previous file in list",
        Some(keys::PREVIOUS_FILE),
        StepFile(true),
    ),
    ("Undo edit", Some(keys::UNDO), Undo(false)),
    ("Redo edit", Some(keys::REDO), Undo(true)),
    ("Use split diff", None, Split),
    ("Collapse unchanged lines", Some(keys::CONTEXT), Collapse),
    ("Wrap long lines", Some(keys::WRAP), Wrap),
    ("Show whitespace", None, Whitespace),
    ("Go to symbol in file", Some(keys::SYMBOLS), Open(Symbols)),
    (
        "Go to line, column or byte offset",
        Some(keys::LINE),
        Open(Line),
    ),
    (
        "Next changed JSON field",
        Some(keys::JSON_NEXT),
        JsonChange(false),
    ),
    (
        "Previous changed JSON field",
        Some(keys::JSON_PREV),
        JsonChange(true),
    ),
    (
        "Find references",
        Some(keys::REFERENCES),
        Symbol(Target::References),
    ),
    ("Copy JSON pointer", Some(keys::COPY_LOCATION), JsonPointer),
    ("Copy JSON value or unquoted text", None, JsonValue),
    (
        "Switch worktree or local branch",
        Some(keys::WORKTREES),
        Open(Trees),
    ),
    ("Open project", Some(keys::SCOPES), Open(Scopes)),
    (
        "Browse pull requests, merge requests and branches",
        Some(keys::SERVER),
        Open(Server),
    ),
    ("Commits in comparison", Some(keys::COMMITS), Commits),
    ("Show commit details", None, CommitDetails),
    ("Show one commit", None, Open(Revisions(Pick::Commit))),
    (
        "Browse snapshot at branch, tag or commit",
        None,
        Open(Revisions(Pick::Snapshot)),
    ),
    ("Compare revisions", None, Open(Revisions(Pick::Range))),
    (
        "Choose start of comparison",
        Some(keys::BASE),
        Open(Revisions(Pick::After)),
    ),
    (
        "Choose end of comparison",
        Some(keys::TARGET),
        Open(Revisions(Pick::Through)),
    ),
    ("Staged changes", None, Working(Local::Staged)),
    ("Unstaged changes", None, Working(Local::Unstaged)),
    ("Uncommitted changes", None, Working(Local::All)),
    ("Branch changes", None, BranchChanges),
    (
        "Next match in file",
        Some(keys::NEXT_MATCH),
        StepMatch(false),
    ),
    (
        "Previous match in file",
        Some(keys::PREVIOUS_MATCH),
        StepMatch(true),
    ),
    (
        "Next search result",
        Some(keys::NEXT_RESULT),
        StepResult(false),
    ),
    (
        "Previous search result",
        Some(keys::PREVIOUS_RESULT),
        StepResult(true),
    ),
    ("Hide reviewed files", None, Unreviewed),
    ("File history", Some(keys::FILE_HISTORY), FileHistory),
    (
        "Line origin · Show commit that changed this line",
        Some(keys::ORIGIN),
        LineOrigin,
    ),
    ("Return to original comparison", None, EndInspection),
    ("Go back", Some(keys::BACK), Navigate(false)),
    ("Go forward", Some(keys::FORWARD), Navigate(true)),
    ("Filter file tree", Some(keys::TREE_FILTER), Filter),
    ("Reveal current file in tree", Some(keys::LOCATE), Locate),
    ("Hide sidebar", Some(keys::SIDEBAR), Sidebar),
    ("Show changed files", None, List(false)),
    ("Show all files", None, List(true)),
    (
        "Show changes in a folder tree",
        None,
        Sort(tree::Order::Folders),
    ),
    (
        "Show changes as a flat list by path",
        None,
        Sort(tree::Order::Paths),
    ),
    ("Sort largest changes first", None, Sort(tree::Order::Size)),
    ("Collapse all folders", None, Fold(false)),
    ("Expand all folders", None, Fold(true)),
    ("Open as…", Some(keys::VIEWER), Open(Viewer)),
    ("Show file diff", None, SetMode(Mode::Compare)),
    ("Show previous version", None, SetMode(Mode::Previous)),
    ("Show current version", None, SetMode(Mode::Current)),
    ("Ignore whitespace in diff", None, IgnoreSpace),
    ("Show minimap", None, Minimap),
    (
        "Copy path and line",
        Some(keys::COPY_LOCATION),
        CopyLocation,
    ),
    ("Copy hunk as patch", None, CopyHunk),
    ("Copy file patch", None, CopyFilePatch),
    ("Copy relative path", None, CopyPath(false)),
    ("Copy absolute path", None, CopyPath(true)),
    (
        Desktop::DefaultApp.label(),
        None,
        FileOnDisk(Desktop::DefaultApp),
    ),
    (Desktop::Reveal.label(), None, FileOnDisk(Desktop::Reveal)),
    (
        "Return to last project or comparison",
        Some(keys::PREVIOUS_SCOPE),
        PreviousScope,
    ),
    ("Pin this comparison", None, PinScope),
    ("Open folder without Git", None, FolderScope),
    (
        "Reopen last removed project or comparison",
        Some(keys::REOPEN_SCOPE),
        ReopenScope,
    ),
    ("Refresh files and changes", Some(keys::REFRESH), Refresh),
];

pub(super) fn bindings(
    key: Key,
    modifiers: Modifiers,
) -> impl Iterator<Item = (KeyboardShortcut, Action)> {
    COMMANDS.iter().filter_map(move |&(_, shortcut, action)| {
        // Edits, including undo, are handled before accepting file reloads.
        if matches!(action, Undo(_)) {
            return None;
        }
        let shortcut = shortcut?;
        (key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers))
            .then_some((shortcut, action))
    })
}

impl Review {
    pub(super) fn can_open_external(&self, key: &str, ch: Option<&crate::git::Change>) -> bool {
        !self.snapshot()
            && ch.is_none_or(|c| {
                c.kind != 'D' && !matches!(c.modes[1], crate::git::SYMLINK | crate::git::GITLINK)
            })
            && crate::desktop::document(&crate::files::relative(key))
    }
    fn has_matches(&self) -> bool {
        match &self.doc {
            Some(Document::Table(t)) => t.has_matches(),
            Some(Document::Json(e)) => e.has_matches(),
            _ => self.view.find.has_matches(),
        }
    }

    pub(super) fn symbol(&self) -> Option<crate::lsp::Position> {
        let Document::Text(t) = self.doc.as_ref()? else {
            return None;
        };
        self.view
            .symbol(t, self.current.as_ref()?, self.s.as_deref())
    }
}

impl App {
    pub(super) fn available(&self, action: Action) -> bool {
        let r = &self.review;

        match action {
            Undo(redo) => self.edits.available(r, redo),
            Open(Server) => !r.location.folder(),
            Open(Scopes | Commands) | Sidebar => true,
            PreviousScope => self.has_previous(),
            FolderScope => {
                r.location.comparison().is_some() && (r.snapshot() || self.unavailable())
            }
            ReopenScope => self.forgotten.is_some(),
            FileOnDisk(Desktop::DefaultApp) => r.current.as_ref().is_some_and(|hit| {
                !hit.external
                    && r.archive.path.is_empty()
                    && r.view.mode != Mode::Previous
                    && !matches!(r.doc, Some(Document::Missing))
                    && r.can_open_external(&hit.path, r.change())
            }),
            FileOnDisk(Desktop::Reveal) | CopyPath(true) => r.current.is_some() && !r.snapshot(),
            CopyPath(false) | Locate if r.current.as_ref().is_some_and(|h| h.external) => false,
            CopyPath(false) => r.current.is_some(),
            Open(Viewer) | Locate => {
                r.current.is_some() && !matches!(r.doc, Some(Document::Missing))
            }
            FileHistory => r.in_comparison(),
            List(all) => r.location.has_comparison() && all != r.filter.all,
            Sort(order) => !r.filter.all && r.filter.order != order && r.tree.total > 0,
            Fold(_) => r.tree.has_folders(),
            Filter | StepResult(_) | Open(Paths | Content) => r.disk_list() || r.s.is_some(),
            Open(Symbols) => self.loading.is_none() && self.available(Whitespace),
            Open(Line) => matches!(&r.doc, Some(Document::Text(_))) && self.loading.is_none(),
            EndInspection => self.review.inspection.is_some(),
            CopyFilePatch => r.change().is_some_and(|c| c.has_patch(false)),
            CopyHunk => {
                r.change().is_some_and(|c| c.has_patch(true)) && self.available(CopyLocation)
            }
            LineOrigin if !r.in_comparison() => false,
            CopyLocation | LineOrigin if r.view.options.format == Format::JsonFormatted => false,
            LineOrigin | CopyLocation => {
                matches!(&r.doc, Some(Document::Text(t)) if t.file_info.source_lines() && !t.book.as_ref().is_some_and(|b| b.hex) && r.view.location(t).is_some())
            }
            Navigate(forward) => {
                if forward {
                    !r.forward.is_empty()
                } else {
                    !r.history.is_empty() || self.review.inspection.is_some()
                }
            }
            ResumeReview => {
                self.loading.is_none() && (r.interrupted().is_some() || !r.archive.path.is_empty())
            }
            ShowUpdate => {
                self.loading.is_none()
                    && !r.view.updates.is_empty()
                    && r.change().is_some()
                    && r.interrupted().is_none()
                    && matches!(r.doc, Some(Document::Text(_)))
            }
            Mark(true)
                if r.filtering_changes()
                    || r.interrupted().is_some()
                    || !r.view.updates.is_empty() =>
            {
                false
            }
            Mark(true) if matches!(r.route, Route::Gap(_)) => {
                self.loading.is_none()
                    && r.archive.path.is_empty()
                    && r.neighbor(false, true).is_some()
            }
            Mark(_) => {
                r.archive.path.is_empty()
                    && r.change().is_some_and(|c| c.conflict.is_none())
                    && self.loading.is_none()
            }
            StepFile(_) => !r.filtering && r.tree.total > 0,
            ShowMatches => r.tree.hidden.count > 0,
            Unreviewed => r.filter.unreviewed || !r.marks.active.is_empty(),
            SetMode(mode) => {
                r.current.is_some()
                    && !matches!(r.doc, Some(Document::Missing))
                    && r.entry_only().is_none()
                    && r.view.mode != mode
                    && r.only().is_none()
                    && (mode != Mode::Compare || r.change().is_some())
            }
            Symbol(target) => {
                self.loading.is_none()
                    && (target == Target::References || !self.available(ExploreJson))
                    && r.symbol().is_some()
            }
            ExploreJson => {
                self.loading.is_none()
                    && match &r.doc {
                        Some(Document::Json(_)) => true,
                        Some(Document::Error(_)) => matches!(
                            r.view.options.format,
                            Format::JsonExplorer | Format::JsonFormatted
                        ),
                        Some(Document::Text(t)) => r.view.json_text(t),
                        _ => false,
                    }
            }
            JsonChange(_) => matches!(&r.doc,Some(Document::Json(e)) if e.changes()>0),
            JsonPointer | JsonValue => matches!(&r.doc, Some(Document::Json(_))),
            Find if matches!(r.doc, Some(Document::Archive(_))) => true,
            StepMatch(_) | Find => {
                matches!(
                    &r.doc,
                    Some(Document::Text(_) | Document::Json(_) | Document::Table(_))
                )
            }
            IgnoreSpace => r.can_ignore_space() && self.available(Whitespace),
            Wrap | Whitespace => {
                matches!(&r.doc, Some(Document::Text(t)) if !t.book.as_ref().is_some_and(|b| b.hex))
            }
            Minimap => matches!(&r.doc, Some(Document::Text(_))),
            StepChange(_) => self.can_step_change(),
            Collapse => {
                r.view.mode == Mode::Compare
                    && r.can_ignore_space()
                    && matches!(&r.doc, Some(Document::Text(t)) if t.book.is_none())
            }
            Split => r.view.mode == Mode::Compare && matches!(&r.doc, Some(Document::Text(_))),
            BranchChanges => r.default_branch.as_deref().is_some_and(|base| {
                r.location
                    .comparison()
                    .is_some_and(|c| !c.live() || c.base != base)
            }),
            Working(layer) => r
                .location
                .comparison()
                .is_some_and(|c| *c != layer.comparison()),
            Open(Revisions(_) | Trees) => r.location.comparison().is_some(),
            PinScope if self.review.inspection.is_some() => r.s.is_some(),
            Refresh | PinScope => !r.location.empty(),
            Commits => r.s.is_some(),
            CommitDetails => r.toolbar_commit().is_some(),
            Open(Log | Definition | Checkout) => false,
        }
    }

    fn command_name(&self, action: Action, name: &'static str) -> Cow<'static, str> {
        let r = &self.review;
        let name = match action {
            Commits => self.commit_list().0,
            EndInspection => self
                .review
                .inspection
                .as_ref()
                .map_or(name, log::Inspection::return_to),
            FolderScope if r.snapshot() && !self.unavailable() => "Open working copy on disk",
            PinScope if r.inspection.is_some() => "Pin this commit",
            PinScope if self.scopes.pinned(r) => "Unpin from project list",
            PinScope if r.location.folder() => "Pin this folder",
            CopyPath(false) if !r.archive.path.is_empty() => "Copy entry path",
            CopyPath(true) if !r.archive.path.is_empty() => "Copy archive path on disk",
            CopyFilePatch if !r.archive.path.is_empty() => "Copy archive patch",
            FileHistory if !r.archive.path.is_empty() => "Archive history",
            Sidebar if self.sidebar_hidden => "Show sidebar",
            Wrap if r.view.wrap => "Stop wrapping long lines",
            Whitespace if r.view.whitespace => "Hide whitespace",
            IgnoreSpace if r.view.ignore_space => "Include whitespace in diff",
            Minimap if r.view.minimap => "Hide minimap",
            Split if r.view.split => "Use unified diff",
            Collapse if r.view.collapse => "Show unchanged lines",
            ResumeReview if !r.archive.path.is_empty() => "Return to archive",
            Mark(true) if matches!(r.route, Route::Gap(_)) => "Next unreviewed file",
            Mark(true) if matches!(r.doc, Some(Document::Archive(_))) => {
                "Mark whole archive reviewed and continue"
            }
            Mark(false)
                if r.current
                    .as_ref()
                    .is_some_and(|h| r.marks.active.contains(&h.path)) =>
            {
                "Mark file unreviewed"
            }
            Unreviewed if r.filter.unreviewed => "Show reviewed files",
            ExploreJson if r.formatted_return() => "Show field in formatted JSON",
            ExploreJson if matches!(&r.doc, Some(Document::Json(_))) => "Show field in JSON source",
            ExploreJson if matches!(&r.doc, Some(Document::Error(_))) => "Show JSON source",
            List(true) if r.snapshot() => "Show all files in snapshot",
            SetMode(Mode::Previous) => {
                return format!("{name} · {} only", r.location.side_labels()[0]).into();
            }
            SetMode(Mode::Current) => {
                return format!("{name} · {} only", r.location.side_labels()[1]).into();
            }
            _ => name,
        };
        Cow::Borrowed(name)
    }

    pub(super) fn command_item(&self, ui: &mut Ui, action: Action, checked: Option<bool>) -> bool {
        if !self.available(action) {
            return false;
        }
        let Some(&(name, shortcut, _)) = COMMANDS.iter().find(|(_, _, a)| *a == action) else {
            return false;
        };
        let hint = shortcut.map(|key| label(ui.ctx().format_shortcut(&key), DIM));
        if let Some(mut on) = checked {
            return if let Some(hint) = hint {
                ui.checkbox(&mut on, (name, Atom::grow(), hint))
            } else {
                ui.checkbox(&mut on, name)
            }
            .changed();
        }
        let mut button = Button::new(self.command_name(action, name).as_ref());
        if let Some(hint) = hint {
            button = button.right_text(hint);
        }
        ui.add(button).clicked()
    }

    pub(super) fn commands(&self, ctx: &Context, query: &str) -> Vec<Command<Cow<'static, str>>> {
        let query = query.trim();
        let r = &self.review;
        let mut matches = Vec::new();
        for &(name, key, action) in COMMANDS {
            if !self.available(action) {
                continue;
            }
            let shortcut = key
                .filter(|_| !query.is_empty())
                .map(|k| ctx.format_shortcut(&k).to_lowercase())
                .unwrap_or_default();
            if !shortcut.is_empty() && (shortcut == query || shortcut.replace('+', " ") == query) {
                return vec![(self.command_name(action, name), key, action)];
            }
            // F3 and F4 can start a search. Until it has matches, only
            // list the corresponding Find and Search commands.
            if (matches!(action, StepResult(_)) && r.search.hits.is_empty())
                || (matches!(action, StepMatch(_)) && !r.has_matches())
            {
                continue;
            }
            let name = self.command_name(action, name);
            let rank = if query.is_empty() {
                0
            } else {
                let title = name.to_lowercase();
                let terms = match action {
                    Open(Paths) => "open file",
                    Open(Server) => "pr mr remote github gitlab forgejo",
                    SetMode(Mode::Previous) => "before",
                    SetMode(Mode::Current) => "after",
                    Open(Revisions(Pick::Commit)) => "single commit",
                    Open(Revisions(Pick::Range)) => "range",
                    Open(Revisions(Pick::After)) => "base",
                    Open(Scopes) => "switch scope folder recent projects",
                    Open(Viewer) => "choose viewer language syntax highlighting",
                    PinScope => "pin current scope keep pinned",
                    PreviousScope => "previous scope switch back",
                    ReopenScope => "forgotten scope",
                    FolderScope => "worktree folder on disk",
                    EndInspection | ResumeReview => "back return resume",
                    Working(Local::All) => "working tree",
                    Commits => "git history commits",
                    LineOrigin => "git blame",
                    FileOnDisk(Desktop::DefaultApp) => "external program application system launch",
                    FileOnDisk(Desktop::Reveal) => "reveal explorer finder",
                    Wrap => "wrap wrapping word enable disable",
                    IgnoreSpace => "ignore include comparison",
                    Minimap | Unreviewed => "show hide",
                    Whitespace => "show hide line endings",
                    Collapse => "show collapse",
                    SetMode(Mode::Compare) => "unified split compare",
                    Split => "split unified",
                    _ => "",
                };
                if title == query || title.split_whitespace().any(|term| term == query) {
                    0
                } else if terms.split_whitespace().any(|term| term == query) {
                    1
                } else if title.starts_with(query) {
                    2
                } else if query.split_whitespace().all(|q| {
                    title.contains(q)
                        || shortcut.contains(q)
                        || terms.split_whitespace().any(|term| term.starts_with(q))
                }) {
                    3
                } else {
                    continue;
                }
            };
            matches.push((rank, (name, key, action)));
        }
        matches.sort_by_key(|item| item.0);
        matches.into_iter().map(|(_, cmd)| cmd).collect()
    }

    pub(super) fn run(&mut self, ctx: &Context, action: Action) {
        Popup::close_all(ctx);
        match action {
            Undo(redo) => self.undo(ctx, redo),
            Open(Checkout) => self.update_checkout(),
            Open(d) if self.dialog == Some(d) => self.focus = true,
            Open(d) => self.dialog(d),
            Working(which) => self.change_comparison(ctx, which.comparison()),
            BranchChanges => {
                if let Some(base) = self.review.default_branch.as_deref() {
                    self.change_comparison(ctx, Compare::since(base));
                }
            }
            Refresh => self.refresh(),
            Commits => self.open_log(self.commit_list().1),
            CommitDetails => {
                if let Some(id) = self.review.toolbar_commit() {
                    self.open_log(crate::history::Request::Commit(id.into()));
                }
            }
            EndInspection => self.end_inspection(ctx),
            FileHistory => {
                if let Some(hit) = &self.review.current {
                    self.file_history(hit.path.clone(), self.review.active_base());
                }
            }
            CopyFilePatch => {
                if let Some(hit) = &self.review.current {
                    self.copy_patch(ctx, hit.path.clone(), None);
                }
            }
            LineOrigin | CopyHunk => {
                if let Some(Document::Text(t)) = &self.review.doc
                    && let Some((side, line)) = self.review.view.location(t)
                {
                    if matches!(action, LineOrigin) {
                        self.line_origin(side, line);
                    } else if let Some(hit) = &self.review.current {
                        self.copy_patch(ctx, hit.path.clone(), Some((side, line)));
                    }
                }
            }
            PinScope => self.toggle_pin(),
            PreviousScope => self.previous_scope(ctx),
            FolderScope => self.on_disk(ctx),
            ReopenScope => self.undo_forget(ctx),
            Navigate(forward) => self.navigate(ctx, forward, 1),
            Filter => {
                self.sidebar_hidden = false;
                self.focus_filter = true;
            }
            Sidebar => self.sidebar_hidden ^= true,
            Locate => {
                self.review.leave_text();
                self.reveal_current();
            }
            Fold(open) => self.fold(None, open),
            Sort(order) => {
                self.sidebar_hidden = false;
                self.review.filter.order = order;
                self.refilter();
            }
            List(all) => {
                self.sidebar_hidden = false;
                self.show_all(all);
            }
            ShowMatches => {
                let hidden = &self.review.tree.hidden;
                let f = &mut self.review.filter;
                f.unreviewed &= !hidden.reviewed;
                f.hide_deferred &= !hidden.generated;
                if hidden.kind {
                    f.kind = None;
                }
                self.refilter();
            }
            Unreviewed => {
                self.review.filter.unreviewed ^= true;
                if self.review.filter.all {
                    self.show_all(false);
                } else {
                    self.refilter();
                }
            }
            ResumeReview => {
                if !self.review.archive.path.is_empty() {
                    self.visit_member(None, 0, Jump::Start);
                } else {
                    self.resume_review(0);
                }
            }
            ShowUpdate => {
                let r = &mut self.review;
                if let Some(Document::Text(t)) = &r.doc
                    && let Some((line, col)) = r.view.updates.pop_first()
                {
                    let (line, column) = t.source_position(1, line, col);
                    r.view.jump(t, Some(line), false, column);
                    r.view.reveal_caret = true;
                    r.view.release_cursor();
                    self.message(format!("Changed on disk at line {}", line + 1));
                }
            }
            Mark(advance) => self.mark_current(advance),
            StepFile(back) => {
                if let Some((depth, name)) = self.review.adjacent_member(back, false) {
                    self.visit_member(Some(name), depth, Jump::Start);
                } else {
                    self.step_file(back, false);
                }
            }
            StepChange(back) => self.step_changes(if back { -1 } else { 1 }),
            StepResult(back) => self.step_result(back),
            Symbol(target) => {
                if let Some(position) = self.review.symbol() {
                    self.navigate_symbol(position, target);
                }
            }
            ExploreJson => self.explore_json(),
            StepMatch(back) => self.review.step_match(back),
            JsonChange(back) => {
                if let Some(Document::Json(e)) = &mut self.review.doc {
                    e.step_change(back);
                }
            }
            JsonPointer => {
                if let Some(Document::Json(e)) = &self.review.doc {
                    ctx.copy_text(e.pointer());
                }
            }
            JsonValue => {
                if let Some(Document::Json(e)) = &self.review.doc {
                    e.copy_value(ctx, &mut self.transfer);
                }
            }
            Find => match &mut self.review.doc {
                Some(Document::Table(t)) => t.find(),
                Some(Document::Archive(dir)) => dir.focus_search = true,
                Some(Document::Json(explorer)) => explorer.focus_search = true,
                Some(Document::Text(t)) => self.review.view.open_find(t),
                _ => {}
            },
            Whitespace => self.review.view.whitespace ^= true,
            IgnoreSpace => self.toggle_ignore_space(),
            Minimap => self.review.view.minimap ^= true,
            Wrap | Split | Collapse => {
                if let Some(Document::Text(t)) = &self.review.doc {
                    let view = &mut self.review.view;
                    if matches!(action, Wrap) {
                        view.wrap ^= true;
                        view.restore_reading(t);
                    } else if matches!(action, Collapse) {
                        view.toggle_context(t);
                    } else {
                        view.change_split(t, !view.split);
                    }
                }
            }
            SetMode(mode) => self.choose_mode(mode),
            FileOnDisk(action) => {
                if let Some(hit) = &self.review.current
                    && let Some(root) = self.review.location.root()
                {
                    if let Some((parent, name)) = hit.external_file() {
                        self.jobs.desktop(
                            action,
                            parent,
                            crate::files::relative(name).into_owned(),
                        );
                    } else {
                        self.jobs
                            .desktop(action, root.into(), hit.relative().into_owned());
                    }
                }
            }
            CopyLocation => self.copy_location(ctx),
            CopyPath(absolute) => {
                let r = &self.review;
                let Some(hit) = &r.current else {
                    return;
                };
                if !absolute && let Some(name) = r.archive.name() {
                    self.copy_path(ctx, name.to_owned());
                } else {
                    let path = hit.path_on_side(r.s.as_deref(), r.active_base());
                    let root = r.location.root().filter(|_| absolute);
                    self.copy_path(ctx, crate::files::clipboard(path, root));
                }
            }
        }
        ctx.request_repaint();
    }

    pub(super) fn shortcuts(&mut self, ctx: &Context) {
        let pressed = |shortcut| ctx.input_mut(|i| keys::consume(i, shortcut));
        if self.transfer.modal()
            || (Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(Key::Escape)))
        {
            return;
        }
        // Clicking empty space ends the selection. Actual controls
        // (including layout switches) keep the current reading position.
        if self.dialog.is_none()
            && self.review.view.selection.is_some()
            && ctx.input(|i| i.pointer.primary_clicked())
            && ctx.interaction_snapshot(|s| s.clicked.is_none())
            && !Popup::is_any_open(ctx)
        {
            self.review.view.clear_selection();
        }
        if self.transfer.busy() && pressed(keys::ESCAPE) {
            self.transfer.cancel();
            return;
        }
        if self.dialog == Some(Scopes) && pressed(keys::REOPEN_SCOPE) {
            self.undo_forget(ctx);
            return;
        }
        if self.dialog == Some(Checkout) || self.review.location.empty() {
            return;
        }
        if pressed(keys::COMMANDS) || pressed(keys::PALETTE) {
            self.run(ctx, Open(Commands));
        } else if (self.dialog == Some(Paths) && self.review.disk_list()
            || self.dialog == Some(Content) && self.review.search.origin == Origin::Search)
            && pressed(keys::REFRESH)
        {
            self.disk_names = Default::default();
            self.refresh_picker(Duration::ZERO);
        } else if self.dialog.is_some() {
            self.dispatch_shortcut(ctx);
        } else if ctx.memory(|m| m.had_focus_last_frame(Id::unique("filter")))
            && pressed(keys::ESCAPE)
        {
            if !self.review.filter.query.is_empty() {
                self.review.filter.query.clear();
                self.refilter();
            }
        } else if (self.lookup.is_some() || self.notice.is_some()) && pressed(keys::ESCAPE) {
            self.close();
        } else if pressed(keys::BROWSER_BACK)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra1))
        {
            self.navigate(ctx, false, 1);
        } else if pressed(keys::BROWSER_FORWARD)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra2))
        {
            self.navigate(ctx, true, 1);
        } else if ctx.input(|i| i.key_pressed(Key::Escape))
            && match &self.review.doc {
                Some(Document::Json(e)) => e.handles_escape(),
                Some(Document::Table(t)) => t.search_open(),
                _ => false,
            }
        {
            // The active viewer clears its selection or search.
        } else if pressed(keys::ESCAPE) {
            if self.review.view.find.open {
                self.review.view.find.hide();
                self.jobs.cancel_find();
            } else if !ctx.egui_wants_keyboard_input() && self.review.view.selection.is_some() {
                self.review.view.clear_selection();
            }
        } else {
            self.dispatch_shortcut(ctx);
        }
    }

    fn dispatch_shortcut(&mut self, ctx: &Context) {
        if let Some((shortcut, action)) = ctx.input(|i| {
            keys::presses(i).find_map(|(key, modifiers, repeat)| {
                bindings(key, modifiers).find(|(_, action)| {
                    if let Some(picker) = self.dialog {
                        match action {
                            // The revision picker switches its own endpoints. In
                            // text fields Ctrl+W deletes the previous word.
                            Open(Revisions(_)) if matches!(picker, Revisions(_)) => return false,
                            Open(Trees) if picker != Scopes || !self.query.is_empty() => {
                                return false;
                            }
                            Open(_) | FileHistory | Commits | PreviousScope => {}
                            _ => return false,
                        }
                    }
                    if repeat
                        && (matches!(action, Mark(_) | ResumeReview | ShowUpdate)
                            || matches!(action, StepChange(_)) && self.loading.is_some())
                    {
                        return false;
                    }
                    self.available(*action)
                })
            })
        }) && (!matches!(action, Symbol(_))
            || (!Popup::is_any_open(ctx)
                && (self.review.view.find.open || !ctx.egui_wants_keyboard_input())))
            && ctx.input_mut(|i| keys::consume(i, shortcut))
        {
            self.run(ctx, action);
        }
    }
}
