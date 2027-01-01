use super::*;
use crate::{
    lsp::Target,
    text_menu::{FileAction, Item},
};
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Open(Dialog),
    Working(Local),
    BranchChanges,
    Refresh,
    Commits,
    CommitDetails,
    Committed,
    OnServer,
    Levels,
    FileHistory,
    LineOrigin,
    Symbol(Target),
    EndInspection,
    PinPlace,
    SaveComparison,
    Saved(usize),
    OpenAround,
    PreviousPlace,
    MainWorktree,
    OnDisk,
    ReopenPlace,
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
    MarkRepeats,
    MarkListed,
    StepFile(bool),
    StepChange(bool),
    ExploreJson,
    SwitchView,
    Formatted,
    JsonPointer,
    JsonValue,
    StepResult(bool),
    StepMatch(bool),
    Find,
    FilterRows,
    Undo(bool),
    Revert,
    Wrap,
    Whitespace,
    IgnoreSpace,
    Minimap,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    Split,
    FullScreen,
    Collapse,
    SetMode(Mode),
    CopyPath(bool),
    SaveCopy,
    CopyFilePatch,
    CopyHunk,
    CopyLocation,
    FileOnDisk(Desktop),
}

use Action::*;
use Dialog::*;

type Command = (&'static str, Option<KeyboardShortcut>, Action);

struct Match {
    name: Cow<'static, str>,
    shortcut: Option<KeyboardShortcut>,
    action: Action,
    available: bool,
}

const COMMANDS: &[Command] = &[
    ("Go to file", Some(keys::FILES), Open(Paths)),
    ("Search in files", Some(keys::SEARCH), Open(Content)),
    ("Find in file", Some(keys::FIND), Find),
    ("Filter rows", Some(keys::ROWS), FilterRows),
    ("What the project’s code may do", None, Levels),
    (
        "Inspect JSON field in explorer",
        Some(keys::DEFINITION),
        ExploreJson,
    ),
    (
        "Switch between source and preview",
        Some(keys::SWITCH_VIEW),
        SwitchView,
    ),
    ("Show formatted", None, Formatted),
    (
        "Go to definition or open link",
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
    (
        "Mark all files that repeat this edit reviewed",
        Some(keys::ADVANCE_GROUP),
        MarkRepeats,
    ),
    ("Mark file reviewed", Some(keys::REVIEWED), Mark(false)),
    ("Mark listed files reviewed", None, MarkListed),
    ("Next file in list", Some(keys::NEXT_FILE), StepFile(false)),
    (
        "Previous file in list",
        Some(keys::PREVIOUS_FILE),
        StepFile(true),
    ),
    ("Undo edit", Some(keys::UNDO), Undo(false)),
    ("Redo edit", Some(keys::REDO), Undo(true)),
    ("Revert this change", None, Revert),
    ("Use split diff", Some(keys::SPLIT), Split),
    (
        "Show picture or video in full screen",
        Some(keys::FULL_SCREEN),
        FullScreen,
    ),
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
        "Find uses",
        Some(keys::REFERENCES),
        Symbol(Target::References),
    ),
    ("Copy JSON pointer", Some(keys::COPY_LOCATION), JsonPointer),
    ("Copy JSON value or unquoted text", None, JsonValue),
    (
        "Worktrees and local branches",
        Some(keys::WORKTREES),
        Open(Trees),
    ),
    (
        "Open recent, folder or file",
        Some(keys::PLACES),
        Open(Places),
    ),
    ("Open worktree around this file", None, OpenAround),
    (
        "Browse pull requests, merge requests and branches",
        Some(keys::SERVER),
        Open(Server),
    ),
    ("Open on its server", None, OnServer),
    ("Check out for review…", None, Open(Checkout)),
    ("Commits in comparison", Some(keys::COMMITS), Commits),
    ("Commit details…", None, CommitDetails),
    ("Show this change in its commit", None, Committed),
    ("One commit…", None, Open(Revisions(Pick::Commit))),
    ("Browse a snapshot…", None, Open(Revisions(Pick::Snapshot))),
    ("Compare revisions…", None, Open(Revisions(Pick::Range))),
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
    ("Show diff", None, SetMode(Mode::Compare)),
    ("Older version only", None, SetMode(Mode::Previous)),
    ("Newer version only", None, SetMode(Mode::Current)),
    ("Ignore whitespace in diff", None, IgnoreSpace),
    ("Show minimap", None, Minimap),
    ("Zoom in", Some(gui_zoom::kb_shortcuts::ZOOM_IN), ZoomIn),
    ("Zoom out", Some(gui_zoom::kb_shortcuts::ZOOM_OUT), ZoomOut),
    (
        "Reset zoom",
        Some(gui_zoom::kb_shortcuts::ZOOM_RESET),
        ResetZoom,
    ),
    (
        "Copy path and line",
        Some(keys::COPY_LOCATION),
        CopyLocation,
    ),
    ("Copy hunk as patch", None, CopyHunk),
    ("Copy file patch", None, CopyFilePatch),
    ("Copy relative path", None, CopyPath(false)),
    ("Copy absolute path", None, CopyPath(true)),
    ("Save a copy…", None, SaveCopy),
    (
        Desktop::DefaultApp.label(),
        None,
        FileOnDisk(Desktop::DefaultApp),
    ),
    (Desktop::Reveal.label(), None, FileOnDisk(Desktop::Reveal)),
    #[cfg(not(target_os = "macos"))]
    (
        Desktop::MakeDefault.label(),
        None,
        FileOnDisk(Desktop::MakeDefault),
    ),
    (
        "Return to the last place",
        Some(keys::PREVIOUS_PLACE),
        PreviousPlace,
    ),
    ("Keep this comparison in the menu", None, SaveComparison),
    ("Pin to recent places", None, PinPlace),
    ("Browse files on disk", None, OnDisk),
    (
        "Reopen last removed entry",
        Some(keys::REOPEN_PLACE),
        ReopenPlace,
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

pub(super) fn title(action: Action) -> &'static str {
    let command = COMMANDS.iter().find(|(_, _, a)| *a == action);
    command.map_or("", |(name, ..)| name)
}

impl Session {
    // The open entry stands for another repository in this one.
    pub(super) fn repository(&self) -> bool {
        matches!(&self.doc, Some(Document::Text(t)) if t.file_info.repository)
    }
    // Two versions to look at. Sound has only one layout.
    fn pictures(&self) -> bool {
        match &self.doc {
            Some(Document::Images(pics)) => pics.format() != Format::Audio,
            Some(Document::Pdf(_)) => true,
            _ => false,
        }
    }
    pub(super) fn can_open_external(&self, key: &str, ch: Option<&crate::git::Change>) -> bool {
        self.local()
            && ch.is_none_or(|c| {
                c.kind != 'D' && !matches!(c.modes[1], crate::git::SYMLINK | crate::git::GITLINK)
            })
            && crate::desktop::document(&crate::files::relative(key))
    }
    fn links(&self) -> Option<crate::links::Candidates> {
        match self.doc.as_ref()? {
            Document::Text(t) => self.view.links(t),
            Document::Markdown(page) => page.links(),
            _ => None,
        }
    }
    pub(super) fn symbol(&self) -> Option<crate::lsp::Position> {
        let hit = self.current.as_ref()?;
        match self.doc.as_ref()? {
            Document::Text(t) => self.view.symbol(t, hit, self.s.as_deref()),
            Document::Markdown(page) => {
                let (word, side) = page.name()?;
                let base = side.map_or(self.view.mode == Mode::Previous, |side| side == 0);
                let path = hit.path_on_side(self.s.as_deref(), base);
                Some(crate::lsp::Position::prose(path, word, base))
            }
            _ => None,
        }
    }
}

impl App {
    pub(super) fn available(&self, action: Action) -> bool {
        let r = &self.session;
        let single = r.location.single_file().is_some();

        match action {
            StepFile(_) if r.archive.entry.is_some() => true,
            // Two files have no list to search, arrange or work through.
            Filter
            | StepResult(_)
            | Open(Paths | Content)
            | List(_)
            | Sort(_)
            | Fold(_)
            | StepFile(_)
            | Mark(_)
            | MarkListed
            | ShowUpdate
                if single =>
            {
                false
            }
            Undo(redo) => self.edits.available(r, redo),
            Open(Server) => r.location.scanned() && r.location.pair().is_none(),
            Revert => {
                matches!(&r.doc, Some(Document::Text(t)) if r.view.marked(t).is_some())
            }
            Open(Places | Commands) => true,
            Levels => self.project().is_some(),
            Sidebar => !single,
            OpenAround => single || r.repository(),
            PreviousPlace => self.has_previous(),
            OnDisk => r.location.comparison().is_some() && (r.snapshot() || self.unavailable()),
            ReopenPlace => self.forgotten.is_some(),
            FileOnDisk(_) if r.location.host().is_some() => false,
            FileOnDisk(Desktop::DefaultApp) => r.current.as_ref().is_some_and(|hit| {
                !hit.external
                    && !r.archive.inside()
                    && r.view.mode != Mode::Previous
                    && !matches!(r.doc, Some(Document::Missing))
                    && r.can_open_external(&hit.path, r.change())
            }),
            FileOnDisk(Desktop::MakeDefault) => {
                r.local()
                    && !r.archive.inside()
                    && r.current.as_ref().is_some_and(|hit| {
                        !hit.external && Path::new(&hit.path).extension().is_some()
                    })
                    && !matches!(
                        r.doc,
                        None | Some(Document::Missing | Document::Error { .. })
                    )
            }
            FileOnDisk(Desktop::Reveal) | CopyPath(true) => r.current.is_some() && r.local(),
            CopyPath(false) | Locate
                if single || r.current.as_ref().is_some_and(|h| h.external) =>
            {
                false
            }
            CopyPath(false) => r.current.is_some(),
            SaveCopy => r.stored_base().is_some(),
            Open(Viewer) | Locate => {
                r.current.is_some() && !matches!(r.doc, Some(Document::Missing))
            }
            FileHistory => r.in_comparison() && r.in_git(),
            List(all) => r.has_comparison() && all != r.list.all(),
            Sort(order) => {
                !r.list.all() && self.preferences.order != order && !r.list.tree().files.is_empty()
            }
            Fold(_) => r.list.tree().has_folders(),
            Filter => r.disk_list() || r.s.is_some(),
            // They open while the first list of files is still being read.
            StepResult(_) | Open(Paths | Content) => r.files(r.on_disk()).is_some() || self.busy,
            Open(Symbols) => {
                self.available(Whitespace) || matches!(r.doc, Some(Document::Markdown(_)))
            }
            Open(Line) => matches!(&r.doc, Some(Document::Text(_))),
            EndInspection => self.session.inspection.is_some(),
            CopyFilePatch => r.change().is_some_and(|c| c.has_patch(false)),
            CopyHunk => {
                r.change().is_some_and(|c| c.has_patch(true)) && self.available(CopyLocation)
            }
            LineOrigin if !r.in_comparison() || !r.in_git() => false,
            CopyLocation | LineOrigin if r.view.options.format == Format::Formatted => false,
            LineOrigin | CopyLocation => {
                matches!(&r.doc, Some(Document::Text(t)) if t.file_info.source_lines() && !t.is_hex() && r.view.location(t).is_some())
            }
            Navigate(forward) => {
                if forward {
                    !r.forward.is_empty()
                } else {
                    !r.history.is_empty() || self.session.inspection.is_some()
                }
            }
            ResumeReview => {
                self.loading.is_none() && (r.interrupted().is_some() || r.archive.inside())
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
            Mark(true) if r.skip_mark() => self.loading.is_none() && !r.archive.inside(),
            Mark(_) => {
                !r.archive.inside()
                    && r.change().is_some_and(|c| c.conflict.is_none())
                    && self.loading.is_none()
            }
            MarkRepeats => {
                self.available(Mark(true)) && !r.skip_mark() && r.unreviewed_repeats() > 1
            }
            MarkListed => r.listed_reviewed().is_some(),
            StepFile(_) => !r.list.filtering() && !r.list.tree().files.is_empty(),
            ShowMatches => r.list.tree().hidden.count > 0,
            Unreviewed => r.list.filter().unreviewed || !r.marks.active.is_empty(),
            SetMode(mode) => {
                r.current.is_some()
                    && !matches!(r.doc, Some(Document::Missing))
                    && r.entry_only().is_none()
                    && r.view.mode != mode
                    && r.only().is_none()
                    && (mode != Mode::Compare || r.change().is_some())
            }
            Symbol(target) if let Some(Document::Table(table)) = &r.doc => match target {
                Target::Definition => table.has_link(),
                _ => table.has_uses(),
            },
            Symbol(Target::Definition) if self.loading.is_none() && r.links().is_some() => {
                !self.available(ExploreJson)
            }
            Symbol(Target::References) if r.resumes_uses() => true,
            Symbol(target) => {
                self.loading.is_none()
                    && (target == Target::References || !self.available(ExploreJson))
                    && r.project().is_some()
                    && r.symbol().is_some()
            }
            ExploreJson => {
                self.loading.is_none()
                    && match &r.doc {
                        Some(Document::Json(_)) => true,
                        Some(Document::Error { .. }) => match r.view.options.format {
                            Format::JsonExplorer => true,
                            Format::Formatted => {
                                r.view.options.language == Some(crate::language::Language::JSON)
                            }
                            _ => false,
                        },
                        Some(Document::Text(t)) => r.view.json_text(t),
                        _ => false,
                    }
            }
            SwitchView => self.can_switch_view(),
            Formatted => self.can_format(),
            JsonPointer | JsonValue => matches!(&r.doc, Some(Document::Json(_))),
            Find => r.can_find() || matches!(&r.doc, Some(Document::Archive(_))),
            StepMatch(_) => r.can_find(),
            FilterRows => matches!(&r.doc, Some(Document::Table(t)) if t.can_arrange()),
            IgnoreSpace => r.can_ignore_space() && self.available(Whitespace),
            Wrap | Whitespace => {
                matches!(&r.doc, Some(Document::Text(t)) if !t.is_hex())
            }
            Minimap => matches!(&r.doc, Some(Document::Text(_))),
            ZoomIn | ZoomOut | ResetZoom => true,
            StepChange(_) => self.can_step_change(),
            Collapse => {
                r.view.mode == Mode::Compare
                    && r.can_ignore_space()
                    && matches!(&r.doc, Some(Document::Text(t)) if t.book.is_none())
            }
            FullScreen => r.fills_screen(),
            Split => {
                r.view.mode == Mode::Compare
                    && (matches!(&r.doc, Some(Document::Text(_))) || r.pictures())
            }
            BranchChanges => {
                r.default_branch.is_some()
                    && r.location.comparison().is_some_and(|c| !c.auto_worktree())
            }
            Working(layer) => r
                .location
                .comparison()
                .is_some_and(|c| *c != layer.comparison()),
            Open(Revisions(_) | Trees) => r.location.comparison().is_some(),
            Refresh => !r.location.empty(),
            PinPlace => !r.location.empty() && r.location.listed(),
            SaveComparison => r.location.custom() && r.s.is_some(),
            Saved(_) => true,
            Commits => r.in_git(),
            CommitDetails => r.single_commit().is_some(),
            Committed => r.next_committed().is_some(),
            OnServer => r.location.remote().is_some(),
            Open(Checkout) => r.location.preview() && r.tracking.clone.is_some(),
            MainWorktree | Open(Log | Uses | Definition(_)) => false,
        }
    }

    // The reader has turned from the text to something that doesn't come. What
    // they type for it must not end up in the file.
    fn refuse(&mut self, action: Action) {
        self.session.leave_text();
        self.edits.refuse();
        self.notice = None;
        self.message(self.refusal(action));
    }

    fn refusal(&self, action: Action) -> String {
        let r = &self.session;
        let git = match action {
            Open(Trees | Revisions(_) | Server) | Commits | FileHistory | LineOrigin => {
                r.location.comparison().is_none() && !r.location.preview()
            }
            StepChange(_) | Mark(_) | MarkRepeats => !r.location.scanned(),
            _ => false,
        };
        let project = match action {
            Symbol(_) => r.symbol().is_some(),
            Open(Paths | Content) | Filter | Sidebar | Locate => true,
            StepResult(_) | StepFile(_) => true,
            _ => git && r.worktree.is_some(),
        };
        if project && r.location.single_file().is_some() {
            // The way on is in the toolbar.
            return format!("This needs the project · {}", r.around());
        }
        if git {
            return "This needs a Git repository".into();
        }
        match action {
            Navigate(false) => "Nothing to go back to".into(),
            Navigate(true) => "Nothing to go forward to".into(),
            PreviousPlace => "No other place to return to".into(),
            ReopenPlace => "No removed entry to reopen".into(),
            _ if self.loading.is_some() || r.list.filtering() || r.s.is_none() && self.busy => {
                "Still loading · Try again in a moment".into()
            }
            // Two files compared with each other have no review marks.
            StepChange(_) if r.location.single_file().is_some() => "No other changes".into(),
            StepChange(_) => "No unreviewed changes".into(),
            _ => format!("Not available here · {}", title(action)),
        }
    }

    fn command_name(&self, action: Action, name: &'static str) -> Cow<'static, str> {
        let r = &self.session;
        let p = &self.preferences;
        let name = match action {
            Commits => self.commit_list().0,
            OnServer if let Some(remote) = r.location.remote() => {
                return format!("Open on {}", remote.project.provider.name()).into();
            }
            EndInspection => self
                .session
                .inspection
                .as_ref()
                .map_or(name, log::Inspection::return_to),
            PinPlace if self.places.pinned(r) => "Unpin from recent places",
            SaveComparison if self.is_saved() => "Remove this comparison from the menu",
            SaveComparison if r.inspection.is_some() => "Keep this commit in the menu",
            FileOnDisk(Desktop::MakeDefault) => {
                let hit = r.current.as_ref();
                let kind = hit.and_then(|h| Path::new(&h.path).extension());
                return format!(
                    "Make Tercet the default for .{}",
                    kind.unwrap_or_default().to_string_lossy()
                )
                .into();
            }
            OpenAround if r.repository() => "Open this repository",
            OpenAround if r.worktree.is_none() => "Open folder around this file",
            CopyPath(false) if r.archive.inside() => "Copy entry path",
            CopyPath(true) if !r.archive.path.is_empty() => "Copy archive path on disk",
            SaveCopy if let Some(base) = r.stored_base() => {
                return r.save_title(usize::from(!base));
            }
            CopyFilePatch if !r.archive.path.is_empty() => "Copy archive patch",
            FileHistory if !r.archive.path.is_empty() => "Archive history",
            Sidebar if self.sidebar_hidden => "Show sidebar",
            FullScreen if self.fullscreen.is_some() => "Leave full screen",
            Wrap if p.wrap => "Stop wrapping long lines",
            Whitespace if p.whitespace => "Hide whitespace",
            IgnoreSpace if p.ignore_space => "Include whitespace in diff",
            Minimap if p.minimap => "Hide minimap",
            Split if r.pictures() && p.wipe => "Compare side by side",
            Split if r.pictures() => "Compare with wipe",
            Split if p.split => "Use unified diff",
            Collapse if p.collapse => "Show unchanged lines",
            StepFile(true) if r.archive.entry.is_some() => "Previous row of table",
            StepFile(false) if r.archive.entry.is_some() => "Next row of table",
            ResumeReview if r.archive.entry.is_some() => "Return to table",
            ResumeReview if !r.archive.path.is_empty() => "Return to archive",
            Mark(true) if r.skip_mark() => "Next unreviewed file",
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
            MarkListed => {
                let count = r.list.tree().files.len();
                let files = if count == 1 { "file" } else { "files" };
                let done = if r.listed_reviewed() == Some(true) {
                    "unreviewed"
                } else {
                    "reviewed"
                };
                return format!("Mark {count} {files} {done}").into();
            }
            Unreviewed if r.list.filter().unreviewed => "Show reviewed files",
            Symbol(Target::References) if r.resumes_uses() => "Return to the list of uses",
            ExploreJson if r.formatted_return() => "Show field in formatted JSON",
            ExploreJson if matches!(&r.doc, Some(Document::Json(_))) => "Show field in JSON source",
            ExploreJson if matches!(&r.doc, Some(Document::Error { .. })) => "Show JSON source",
            Formatted if r.view.options.format == Format::Formatted => "Show source",
            List(true) if r.snapshot() => "Show all files in snapshot",
            SetMode(Mode::Previous) => {
                return format!("{} only", r.side_labels()[0]).into();
            }
            SetMode(Mode::Current) => {
                return format!("{} only", r.side_labels()[1]).into();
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

    pub(super) fn command_picker(&mut self, ctx: &Context) {
        let modal = list_modal(ctx, Id::unique("commands"));
        if let Some(action) = self.list_dialog(ctx, modal, 700., Self::command_list) {
            self.close();
            self.run(ctx, action);
        }
    }

    fn command_list(&mut self, ui: &mut Ui) -> Option<Action> {
        let d = Dialog::Commands;
        list_title(ui, "Commands and shortcuts", "", false, "", |_| {});
        ui.add_space(6.);
        let hint = "Action or keyboard shortcut";
        let (_, reset) = self.list_query(ui, d, hint, f32::INFINITY);
        let commands = self.commands(ui.ctx(), &self.picker.list.query);
        let count = commands.len();
        let rows = Rows::new(&self.foil, self.hover_rows, 30., list_room(ui));
        let keys = self.picker.read_keys(ui, query_id(d), rows.fit(), true);
        let chosen = &mut self.picker.list.chosen;
        let picked = rows.show(ui, count, chosen, &keys, reset, |ui, row| {
            let command = &commands[row.index];
            let r = row.rect;
            let color = if command.available {
                row.ink.fg
            } else {
                row.response.on_hover_cursor(CursorIcon::Default);
                row.ink.dim
            };
            let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
            let key = command.shortcut.map(|key| ui.ctx().format_shortcut(&key));
            let key = p.text(
                r.right_center() - vec2(12., 0.),
                Align2::RIGHT_CENTER,
                key.unwrap_or_default(),
                FontId::proportional(13.),
                row.ink.dim,
            );
            let start = r.left_center() + vec2(10., 0.);
            p.text(
                start,
                Align2::LEFT_CENTER,
                fit_at(ui, &command.name, key.left() - start.x - 12., 14.),
                FontId::proportional(14.),
                color,
            );
        });
        let chosen = *chosen;
        if !self.picker.note(ui, count, "No matches") {
            let help = if commands[chosen].available {
                "Enter   Run"
            } else {
                "Not available here"
            };
            list_footer(ui, &format!("{} of {count}", chosen + 1), help, |_| {});
        }
        let command = &commands[picked?];
        command.available.then_some(command.action)
    }

    fn commands(&self, ctx: &Context, query: &str) -> Vec<Match> {
        let query = &query.trim().to_lowercase();
        let words = Words::new(query);
        let r = &self.session;
        let mut matches = Vec::new();
        for &(name, key, action) in COMMANDS {
            let shortcut = key
                .filter(|_| !query.is_empty())
                .map(|k| ctx.format_shortcut(&k).to_lowercase())
                .unwrap_or_default();
            let exact = !shortcut.is_empty()
                && (shortcut == *query || shortcut.replace('+', " ") == *query);
            // F3 and F4 can start a search. Until it has matches, that is
            // what the Find and Search commands are for.
            let idle = matches!(action, StepResult(_)) && r.search.list.hits.is_empty()
                || matches!(action, StepMatch(_)) && !r.has_matches();
            let available = self.available(action) && (exact || !idle);
            if !available && query.is_empty() {
                continue;
            }
            // A name that depends on what is open needs it to be open.
            let name = if available {
                self.command_name(action, name)
            } else {
                name.into()
            };
            let rank = if exact || query.is_empty() {
                0
            } else {
                let title = name.to_lowercase();
                let terms = match action {
                    Open(Paths) => "open file",
                    Open(Content) => "grep ripgrep global",
                    Find => "search",
                    Symbol(Target::Definition) => "declaration follow jump",
                    Symbol(Target::References) => "references usages callers",
                    StepChange(_) => "hunk diff",
                    Mark(_) => "viewed done",
                    MarkListed => "viewed done all listed filtered",
                    Open(Trees) => "checkout open view switch branch",
                    Refresh => "reload",
                    Open(Server) => "pr mr remote github gitlab forgejo",
                    SetMode(Mode::Previous) => "before previous version show",
                    SetMode(Mode::Current) => "after current version show",
                    Open(Revisions(Pick::Commit)) => "single show commit",
                    Open(Revisions(Pick::Snapshot)) => "files branch tag commit revision",
                    Open(Revisions(Pick::Range)) => "range",
                    Open(Revisions(Pick::After)) => "base",
                    Open(Places) => "switch folder project file",
                    Open(Viewer) => "choose viewer language syntax highlighting",
                    PinPlace => "folder",
                    SaveComparison => "pin save comparison",
                    OpenAround => "folder worktree submodule nested",
                    PreviousPlace => "previous folder switch back",
                    ReopenPlace => "forgotten folder",
                    OnDisk => "worktree working copy folder without git",
                    EndInspection | ResumeReview => "back return resume",
                    Working(Local::All) => "working tree",
                    Revert => "discard restore undo hunk",
                    Commits => "git log history commits",
                    FileHistory => "git log",
                    Levels => "permission trust sandbox safe host security macros build scripts",
                    OnServer => "browser web page discussion comments checks",
                    Open(Checkout) => "worktree clone edit build",
                    LineOrigin => "git blame",
                    FileOnDisk(Desktop::DefaultApp) => "external program application system launch",
                    FileOnDisk(Desktop::MakeDefault) => "file type association",
                    FileOnDisk(Desktop::Reveal) => "reveal explorer finder",
                    Open(Symbols) => "outline heading section",
                    SaveCopy => "save as export extract download",
                    FilterRows => "where sql query condition database table csv",
                    Wrap => "wrap wrapping word enable disable",
                    IgnoreSpace => "ignore include comparison",
                    Minimap | Unreviewed => "show hide",
                    Whitespace => "show hide line endings",
                    ZoomIn => "larger bigger text font size scale",
                    ZoomOut => "smaller text font size scale",
                    ResetZoom => "normal text font size scale",
                    Collapse => "show collapse",
                    SetMode(Mode::Compare) => "unified split compare file",
                    Split => "split unified side by side wipe",
                    FullScreen => "fullscreen image maximize present",
                    _ => "",
                };
                if title.split_whitespace().any(|term| term == query) {
                    1
                } else if terms.split_whitespace().any(|term| term == query) {
                    2
                } else if title.starts_with(query) {
                    3
                } else if words.matches([&*title, &shortcut, terms]) {
                    4
                } else {
                    continue;
                }
            };
            let found = Match {
                name,
                shortcut: key,
                action,
                available,
            };
            matches.push((rank, found));
        }
        matches.sort_by_key(|(rank, found)| (!found.available, *rank));
        // A whole shortcut means the one command it runs here.
        if let Some((0, first)) = matches.first()
            && first.available
            && !query.is_empty()
        {
            matches.truncate(1);
        }
        matches.into_iter().map(|(_, found)| found).collect()
    }

    pub(super) fn run(&mut self, ctx: &Context, action: Action) {
        Popup::close_all(ctx);
        self.notice = None;
        if Self::needs_window(action) {
            self.leave_fullscreen(ctx);
        }
        match action {
            Undo(redo) => self.undo(ctx, redo),
            Levels => {
                if let Some(project) = self.project() {
                    self.levels.open(project);
                }
            }
            Revert => {
                if let Some(Document::Text(t)) = &self.session.doc
                    && let Some(row) = self.session.view.marked(t)
                {
                    self.revert(ctx, row);
                }
            }
            Open(Checkout) => self.update_checkout(),
            Open(d) if self.dialog == Some(d) => self.picker.focus = true,
            Open(d) => self.dialog(d),
            Working(which) => self.change_comparison(ctx, which.comparison()),
            BranchChanges => self.change_comparison(ctx, Compare::branch()),
            Refresh => self.refresh(),
            Commits => self.open_log(self.commit_list().1),
            CommitDetails => {
                if let Some(id) = self.session.single_commit() {
                    self.open_log(crate::history::Request::Commit(id.into()));
                }
            }
            Committed => self.open_committed(ctx),
            OnServer => self.open_on_server(),
            EndInspection => self.end_inspection(ctx),
            FileHistory => {
                if let Some(hit) = &self.session.current {
                    self.file_history(hit.path.clone(), self.session.active_base());
                }
            }
            CopyFilePatch => {
                if let Some(hit) = &self.session.current {
                    self.copy_patch(ctx, hit.path.clone(), None);
                }
            }
            LineOrigin | CopyHunk => {
                if let Some(Document::Text(t)) = &self.session.doc
                    && let Some((side, line)) = self.session.view.location(t)
                {
                    if matches!(action, LineOrigin) {
                        self.line_origin(side, line);
                    } else if let Some(hit) = &self.session.current {
                        self.copy_patch(ctx, hit.path.clone(), Some((side, line)));
                    }
                }
            }
            PinPlace => self.toggle_pin(),
            SaveComparison => self.toggle_saved(),
            Saved(index) => self.open_saved(ctx, index),
            OpenAround => {
                if self.session.repository()
                    && let Some(hit) = &self.session.current
                {
                    self.open_inside(ctx, &hit.path.clone());
                } else {
                    self.open_around();
                }
            }
            PreviousPlace => self.previous_place(ctx),
            MainWorktree => {
                if let Some((crate::jobs::Issue::Removed(Some(root)), _)) = &self.session.issue {
                    self.open_worktree(ctx, root.clone());
                }
            }
            OnDisk => self.on_disk(ctx),
            ReopenPlace => self.undo_forget(ctx),
            Navigate(forward) => self.navigate(ctx, forward, 1),
            Filter => {
                self.sidebar_hidden = false;
                self.session.list.cursor = Default::default();
                self.focus_filter = true;
            }
            Sidebar => self.sidebar_hidden ^= true,
            Locate => {
                self.session.leave_text();
                self.reveal_current();
            }
            Fold(open) => self.refold(|f| f.set_all(open)),
            Sort(order) => {
                self.sidebar_hidden = false;
                self.sort(order);
            }
            List(all) => {
                self.sidebar_hidden = false;
                self.show_all(all);
            }
            ShowMatches => {
                let hidden = self.session.list.tree().hidden;
                self.refilter(|f| {
                    f.unreviewed &= !hidden.reviewed;
                    f.hide_deferred &= !hidden.generated;
                    if hidden.kind {
                        f.kind = None;
                    }
                });
            }
            Unreviewed => self.refilter(|f| {
                f.unreviewed ^= true;
                f.all = false;
            }),
            ResumeReview => {
                let archive = &self.session.archive;
                if archive.inside() {
                    self.visit_member(None, archive.outer(), Jump::Start);
                } else {
                    self.resume_review(0);
                }
            }
            ShowUpdate => {
                let r = &mut self.session;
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
            Mark(advance) => self.mark_current(ctx, advance),
            MarkRepeats => self.mark_repeats(ctx),
            MarkListed => self.mark_listed(),
            StepFile(back) => {
                if self.step_entry(back) {
                    // The table around the value had another row.
                } else if let Some((depth, name)) = self.session.adjacent_member(back, false) {
                    self.visit_member(Some(name), depth, Jump::Start);
                } else {
                    self.step_file(back, Next::Listed);
                }
            }
            StepChange(back) => self.step_changes(if back { -1 } else { 1 }),
            StepResult(back) => self.step_result(back),
            Symbol(target) if let Some(Document::Table(table)) = &mut self.session.doc => {
                if target == Target::References {
                    table.find_uses(ctx);
                } else if let Some(crate::table::Action::Missing(text)) = table.follow(ctx) {
                    self.message(text);
                }
            }
            Symbol(Target::References) if self.session.resumes_uses() => self.dialog(Uses),
            Symbol(target) => {
                let symbol = self.session.symbol();
                if target == Target::Definition
                    && let Some(links) = self.session.links()
                {
                    let otherwise =
                        symbol.map(|p| (None, Box::new(TextAction::Navigate(p, target))));
                    self.look_for_link(links, otherwise);
                } else if let Some(position) = symbol {
                    self.navigate_symbol(position, target);
                }
            }
            ExploreJson => self.explore_json(),
            SwitchView => self.switch_view(),
            Formatted => self.switch_formatted(),
            StepMatch(back) => self.session.step_match(back),
            JsonPointer => {
                if let Some(Document::Json(e)) = &self.session.doc {
                    ctx.copy_text(e.pointer());
                }
            }
            JsonValue => {
                if let Some(Document::Json(e)) = &self.session.doc {
                    e.copy_value(ctx, &mut self.transfer);
                }
            }
            Find => self.session.find(),
            FilterRows => {
                if let Some(Document::Table(table)) = &mut self.session.doc {
                    table.edit_filter();
                }
            }
            Whitespace => self.preferences.whitespace ^= true,
            IgnoreSpace => {
                self.preferences.ignore_space ^= true;
                self.load(None);
            }
            Minimap => self.preferences.minimap ^= true,
            FullScreen => self.toggle_fullscreen(ctx),
            Split if self.session.pictures() => self.preferences.wipe ^= true,
            Split => self.preferences.split ^= true,
            Wrap => {
                self.preferences.wrap ^= true;
                if let Some(Document::Text(t)) = &self.session.doc {
                    self.session.view.restore_reading(t);
                }
            }
            Collapse => {
                self.preferences.collapse ^= true;
                if let Some(Document::Text(t)) = &self.session.doc {
                    let view = &mut self.session.view;
                    view.show_context(t, !self.preferences.collapse);
                }
            }
            ZoomIn => gui_zoom::zoom_in(ctx),
            ZoomOut => gui_zoom::zoom_out(ctx),
            ResetZoom => ctx.set_zoom_factor(1.),
            SetMode(mode) => self.choose_mode(mode),
            FileOnDisk(action) => {
                let r = &self.session;
                self.on_desktop(action, r.view.mode == Mode::Previous && !r.in_git());
            }
            CopyLocation => self.copy_location(ctx),
            SaveCopy => {
                if let Some(base) = self.session.stored_base() {
                    self.save_copy(ctx, usize::from(!base), None);
                }
            }
            CopyPath(absolute) => {
                let r = &self.session;
                let Some(hit) = &r.current else {
                    return;
                };
                if !absolute && let Some(name) = r.archive.name() {
                    self.copy_path(ctx, name.to_owned());
                } else {
                    let base = r.active_base();
                    let path = hit.path_on_side(r.s.as_deref(), base);
                    let root = r.folder(&hit.path, base).filter(|_| absolute);
                    self.copy_path(ctx, crate::files::clipboard(path, root));
                }
            }
        }
        ctx.request_repaint();
    }

    fn on_desktop(&self, action: Desktop, base: bool) {
        let r = &self.session;
        let Some(hit) = &r.current else { return };
        let Some(root) = r.folder(&hit.path, base) else {
            return;
        };
        if let Some((parent, name)) = hit.external_file() {
            let name = crate::files::relative(name).into_owned();
            self.jobs.desktop(action, parent, name);
        } else {
            let path = hit.path_on_side(r.s.as_deref(), base);
            let path = crate::files::relative(path).into_owned();
            self.jobs.desktop(action, root.into(), path);
        }
    }

    /// Save a version of what is open, or of an entry of the archive on screen.
    pub(super) fn save_copy(&mut self, ctx: &Context, side: usize, entry: Option<Arc<str>>) {
        if let Some(mut request) = self.session.request() {
            request.members.extend(entry);
            self.transfer.file(ctx, request, side);
        }
    }

    /// What the menu of each version on screen offers to do elsewhere.
    pub(super) fn file_items(&self) -> crate::view::images::Files {
        let r = &self.session;
        let stored = r.stored();
        [0, 1].map(|side| match stored[side] {
            None => vec![],
            Some(true) => vec![Item::new(r.save_title(side), None, FileAction::Save)],
            Some(false) => [Desktop::DefaultApp, Desktop::Reveal]
                .into_iter()
                // Only the newer version can be one to edit.
                .filter(|a| side == 1 || *a == Desktop::Reveal)
                .filter(|a| self.available(FileOnDisk(*a)))
                .map(|a| Item::new(a.label(), None, FileAction::OnDisk(a)))
                .collect(),
        })
    }

    pub(super) fn file_action(&mut self, ctx: &Context, action: FileAction, side: usize) {
        self.notice = None;
        match action {
            FileAction::Save => self.save_copy(ctx, side, None),
            FileAction::OnDisk(action) => self.on_desktop(action, side == 0),
        }
    }

    pub(super) fn shortcuts(&mut self, ctx: &Context) {
        let pressed = |shortcut| ctx.input_mut(|i| keys::consume(i, shortcut));
        if self.covered() || (Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(Key::Escape)))
        {
            return;
        }
        // Clicking empty space ends the selection. Actual controls
        // (including layout switches) keep the current reading position.
        if self.dialog.is_none()
            && self.session.view.selection.is_some()
            && ctx.input(|i| i.pointer.primary_clicked())
            && ctx.interaction_snapshot(|s| s.clicked.is_none())
            && !Popup::is_any_open(ctx)
        {
            self.session.view.clear_selection();
        }
        if self.transfer.busy() && pressed(keys::ESCAPE) {
            self.transfer.cancel();
            return;
        }
        if self.dialog == Some(Places) && pressed(keys::REOPEN_PLACE) {
            self.undo_forget(ctx);
            return;
        }
        let welcome = self.session.location.empty();
        if welcome && self.has_previous() && pressed(keys::PREVIOUS_PLACE) {
            self.previous_place(ctx);
            return;
        }
        if self.dialog == Some(Checkout) || welcome {
            return;
        }
        if pressed(keys::COMMANDS) || pressed(keys::PALETTE) {
            self.run(ctx, Open(Commands));
        } else if (self.dialog == Some(Paths) && self.session.on_disk()
            || self.dialog == Some(Content))
            && pressed(keys::REFRESH)
        {
            self.picker.listing = Default::default();
            self.refresh_picker(Duration::ZERO);
        } else if self.dialog.is_some() {
            self.dispatch_shortcut(ctx);
        } else if ctx.memory(|m| m.had_focus_last_frame(Id::unique("filter")))
            && pressed(keys::ESCAPE)
        {
            if !self.session.list.filter().query.is_empty() {
                self.refilter(|f| f.query.clear());
            }
        } else if self.fullscreen.is_some() && self.lookup.is_none() && pressed(keys::ESCAPE) {
            self.leave_fullscreen(ctx);
        } else if (self.lookup.is_some() || self.notice.is_some()) && pressed(keys::ESCAPE) {
            self.interrupt();
            self.notice = None;
        } else if pressed(keys::BROWSER_BACK)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra1))
        {
            self.navigate(ctx, false, 1);
        } else if pressed(keys::BROWSER_FORWARD)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra2))
        {
            self.navigate(ctx, true, 1);
        } else if ctx.input(|i| i.key_pressed(Key::Escape))
            && self
                .session
                .navigation()
                .is_some_and(|viewer| viewer.handles_escape(self.session.view.find.open))
        {
            // The active viewer clears its selection or filter.
        } else if pressed(keys::ESCAPE) {
            if self.session.view.find.open {
                self.session.view.find.hide();
            } else if !ctx.egui_wants_keyboard_input() && self.session.view.selection.is_some() {
                self.session.view.clear_selection();
            }
        } else {
            self.dispatch_shortcut(ctx);
        }
    }

    fn dispatch_shortcut(&mut self, ctx: &Context) {
        let finding = crate::find::typing(ctx);
        let field = ctx.egui_wants_keyboard_input();
        let mut refused = None;
        let found = ctx.input(|i| {
            keys::presses(i).find_map(|(key, modifiers, repeat)| {
                bindings(key, modifiers).find(|(shortcut, action)| {
                    if finding && keys::FIND_OPTIONS.contains(shortcut) {
                        return false;
                    }
                    if let Some(picker) = self.dialog {
                        match action {
                            // The revision picker switches its own endpoints. In
                            // text fields Ctrl+W deletes the previous word.
                            Open(Revisions(_)) if matches!(picker, Revisions(_)) => return false,
                            Open(Trees)
                                if picker != Places || !self.picker.list.query.is_empty() =>
                            {
                                return false;
                            }
                            Open(_) | FileHistory | Commits | PreviousPlace => {}
                            _ => return false,
                        }
                    }
                    if repeat
                        && (matches!(
                            action,
                            Mark(_) | MarkRepeats | ResumeReview | ShowUpdate | FullScreen
                        ) || matches!(action, StepChange(_)) && !self.can_step_now())
                    {
                        return false;
                    }
                    let available = self.available(*action);
                    // A field moves by a word or deletes one with these.
                    let word = field && matches!(action, Navigate(_) | Open(Trees));
                    if !available && self.dialog.is_none() && !word {
                        refused = Some(*action);
                    }
                    available
                })
            })
        });
        if let Some((shortcut, action)) = found {
            if (!matches!(action, Symbol(_))
                || (!Popup::is_any_open(ctx) && (self.session.view.find.open || !field)))
                && ctx.input_mut(|i| keys::consume(i, shortcut))
            {
                self.run(ctx, action);
            }
        } else if let Some(action) = refused {
            self.refuse(action);
        }
    }
}
