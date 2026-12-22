mod checkout;
mod chooser;
mod commands;
mod edit;
mod header;
mod loading;
mod location;
mod log;
mod navigation;
mod picker;
mod results;
mod review;
mod scopes;
mod server;
mod sidebar;
pub use scopes::remembered;
mod viewer;
mod visit;
use crate::icons::Icon;
use crate::icons::Icons;
use crate::{
    document::{Document, Jump, Mode, Page, extension},
    git::{Compare, Local, Snapshot, Stats, Worktree},
    jobs::{Event, Folder, Jobs, Query},
    pages::{ENCODINGS, FileInfo, Format, Options},
    paint::{Foil, Surface},
    revisions::Pick,
    scope::Location,
    search::{Hit, Origin},
    theme::*,
    tree::{self, Tree},
    view::*,
};
use eframe::egui::{Frame, *};
use review::{Recent, Review};
use scopes::Switch;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

mod keys {
    use super::{Key, KeyboardShortcut, Modifiers};

    pub const SERVER: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::R);
    pub const FILE_HISTORY: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::H);
    pub const COMMITS: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::G);
    pub const DEFINITION: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F12);
    pub const REFERENCES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F12);
    pub const ORIGIN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::H);
    pub const SYMBOLS: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::O);
    pub const LINE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
    pub const COPY_LOCATION: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C);
    pub const COMMANDS: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::P);
    pub const LOCATE: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::E);
    pub const SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
    pub const ADVANCE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
    pub const REVIEWED: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::M);
    pub const NEXT_FILE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::PageDown);
    pub const PREVIOUS_FILE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::PageUp);
    pub const VIEWER: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::L);
    pub const CONTEXT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::C);
    pub const WRAP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::Z);
    pub const TREE_FILTER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
    pub const PREVIOUS_SCOPE: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND, Key::Tab);
    pub const REOPEN_SCOPE: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::T);
    pub const SCOPES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
    pub const FILES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::P);
    pub const NEXT_MATCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F3);
    pub const PREVIOUS_MATCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F3);
    pub const NEXT_RESULT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F4);
    pub const PREVIOUS_RESULT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F4);
    pub const SEARCH: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::F);
    pub const FIND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
    pub const WORKTREES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
    pub const REFRESH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::R);
    pub const TARGET: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::D);
    pub const BASE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
    pub const BACK: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowLeft);
    pub const FORWARD: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowRight);
    pub const JSON_NEXT: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND, Key::ArrowDown);
    pub const JSON_PREV: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::ArrowUp);
    pub const NEXT_CHANGE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowDown);
    pub const PREVIOUS_CHANGE: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::ALT, Key::ArrowUp);
    pub const ESCAPE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Escape);
    pub const BROWSER_BACK: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::NONE, Key::BrowserBack);
    pub const BROWSER_FORWARD: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::NONE, Key::BrowserForward);
}

fn hint(ui: &Ui, action: &str, shortcut: KeyboardShortcut) -> String {
    format!("{action}   {}", ui.ctx().format_shortcut(&shortcut))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Dialog {
    Log,
    Line,
    Symbols,
    Commands,
    Viewer,
    Paths,
    Content,
    Definition,
    Revisions(Pick),
    Trees,
    Checkout,
    Scopes,
    Server,
}

fn picker_frame(margin: i8) -> Frame {
    Frame::new()
        .fill(POPUP)
        .inner_margin(margin)
        .corner_radius(10)
        .stroke(Stroke::new(1., BORDER))
}

fn picker_modal(id: Id) -> Modal {
    Modal::new(id)
        .area(Modal::default_area(id).fade_in(false))
        .backdrop_color(Color32::from_black_alpha(100))
        .frame(picker_frame(16))
}

// A list grows down from the search field as results arrive.
fn list_top(ctx: &Context) -> f32 {
    (ctx.content_rect().height() * 0.14).clamp(32., 130.)
}

fn list_modal(ctx: &Context, id: Id) -> Modal {
    picker_modal(id).area(
        Modal::default_area(id)
            .anchor(Align2::CENTER_TOP, vec2(0., list_top(ctx)))
            .fade_in(false),
    )
}

fn anchored<T>(
    ctx: &Context,
    id: Id,
    anchor: Rect,
    right: bool,
    width: f32,
    draw: impl FnOnce(&mut Ui) -> T,
) -> InnerResponse<T> {
    let (pivot, corner) = if right {
        (Align2::RIGHT_TOP, anchor.right_bottom())
    } else {
        (Align2::LEFT_TOP, anchor.left_bottom())
    };
    Area::new(id)
        .order(Order::Foreground)
        .movable(false)
        .fade_in(false)
        .pivot(pivot)
        .fixed_pos(corner + vec2(0., 3.))
        .show(ctx, |ui| {
            picker_frame(12)
                .show(ui, |ui| {
                    ui.set_width(width);
                    draw(ui)
                })
                .inner
        })
}

// Pickers handle Enter themselves. A failed or disabled choice should
// leave the query editable without a mouse click.
fn query_field(query: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(query)
        .return_key(None)
        .desired_width(f32::INFINITY)
        .margin(7)
}

// Keep arrows and Enter together when a filter or search hasn't returned
// yet. Editing the query or leaving the picker drops the pending input.
#[derive(Default)]
struct ListKeys {
    step: isize,
    enter: bool,
    reveal: bool,
}
impl ListKeys {
    fn cancel_open(&mut self, ctx: &Context) {
        self.enter = false;
        ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    }

    fn read(&mut self, waiting: bool, step: isize, enter: bool) -> Self {
        self.step += step;
        self.enter |= enter;
        if waiting {
            Self::default()
        } else {
            std::mem::take(self)
        }
    }
}

// Consume all repeats delivered in this frame, including a final arrow
// immediately before Enter. Keep the action inside the open picker.
fn list_step(ui: &Ui, page: usize) -> isize {
    ui.input_mut(|input| {
        let mut count = |key| input.count_and_consume_key(Modifiers::NONE, key) as isize;
        count(Key::ArrowDown) - count(Key::ArrowUp)
            + (count(Key::PageDown) - count(Key::PageUp)) * page.max(1) as isize
    })
}

// Use the full available height in the first frame. Otherwise egui starts
// from the previous popup size and grows the list a few rows per frame.
fn picker_scroll(ui: &mut Ui, height: f32, row: f32, center: Option<usize>) -> ScrollArea {
    ui.spacing_mut().item_spacing.y = 0.;
    let list = ScrollArea::vertical()
        .min_scrolled_height(height)
        .max_height(height)
        .animated(false);
    if let Some(i) = center {
        list.vertical_scroll_offset(((i as f32 + 0.5) * row - height / 2.).max(0.))
    } else {
        list
    }
}

// Two-line destinations share the same clipping and full-name tooltip.
fn picker_details(
    ui: &Ui,
    hit: Option<Response>,
    rect: Rect,
    ink: &RowInk,
    title: &str,
    detail: &str,
) {
    let painter = ui.painter().with_clip_rect(rect);
    let mut clipped = false;
    for (line, dy, color) in [(title, -10., ink.fg), (detail, 10., ink.dim)] {
        let display = fit(ui, line, rect.width());
        clipped |= display != line;
        painter.text(
            rect.left_center() + vec2(0., dy),
            Align2::LEFT_CENTER,
            display,
            FontId::proportional(13.),
            color,
        );
    }
    if clipped && let Some(hit) = hit {
        hit.on_hover_text(format!("{title}\n{detail}"));
    }
}

fn picker_list(
    ui: &mut Ui,
    height: f32,
    row: f32,
    count: usize,
    chosen: &mut usize,
    reset: bool,
    step: isize,
) -> ScrollArea {
    *chosen = chosen
        .saturating_add_signed(step)
        .min(count.saturating_sub(1));
    picker_scroll(ui, height, row, (reset || step != 0).then_some(*chosen))
}

enum Focus {
    File(Hit),
    Source(crate::remote::Source),
}

#[derive(Clone)]
struct Visit {
    hit: Hit,
    json: Option<Arc<crate::json::Location>>,
    // Preserve fractional offsets and removed lines, which have no target line number.
    viewport: Option<(crate::wrap::Anchor, Option<usize>)>,
    mode: Mode,
    split: bool,
    options: Options,
    block: usize,
}

enum Lookup {
    Definition(String),
    Step(isize),
    Message(String),
}

enum Loading {
    File,
    Page,
    Match(usize),
}

pub struct App {
    review: Review,
    recent: Recent,
    edits: edit::History,
    pending_input: Vec<eframe::egui::Event>,
    queued_changes: isize,
    log: log::Log,
    inspection: Option<log::Inspection>,
    focus_after_scan: Option<Focus>,
    revisions: picker::Picker,
    revision_button: Rect,
    icons: Icons,
    vectors: crate::document::svg::Vectors,
    foil: Foil,
    jobs: Jobs,
    go_base: bool,
    focus_filter: bool,
    tree_nav: sidebar::TreeNav,
    sidebar_hidden: bool,
    busy: bool,
    problem: String,
    transfer: crate::transfer::Transfer,
    // Toolbar choices persist. Tree shortcuts and history affect this file
    // only, and added/deleted files can further restrict the visible mode.
    preferred_mode: Mode,
    viewer_button: Rect,
    lookup: Option<(Instant, Lookup)>,
    progress: BTreeMap<String, (Instant, String)>,
    wheel: Vec2,
    loading: Option<Loading>,
    dialog: Option<Dialog>,
    focus: bool,
    query: String,
    hits: Vec<Hit>,
    disk_names: crate::search::DiskNames,
    checkouts: crate::git::Checkouts,
    outline: crate::lsp::Outline,
    chosen: usize,
    picker_keys: ListKeys,
    hover_rows: bool,
    searching: bool,
    search_error: String,
    scopes: scopes::Scopes,
    server: server::Server,
    destination: checkout::Picker,
    forgotten: Option<scopes::Scope>,
    scope_button: Rect,
    scope_pending: Option<scopes::Scope>,
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        location: Location,
        source: Option<crate::remote::Source>,
    ) -> anyhow::Result<Self> {
        install(&cc.egui_ctx);
        let gpu = cc.wgpu_render_state.clone().unwrap();
        let info = gpu.adapter.get_info();
        eprintln!("{:?} · {}", info.backend, info.name);
        let foil = Foil::new(&gpu);
        let loader = crate::document::Loader::new(gpu);
        let mut vectors = loader.vectors()?;
        let icons = Icons::new(&mut vectors, &cc.egui_ctx)?;
        let jobs = Jobs::new(cc.egui_ctx.clone(), loader);
        let scopes = scopes::Scopes::load();
        let mut a = Self {
            scope_pending: Some(scopes.pending(&location)),
            review: Review::new(location),
            recent: Default::default(),
            edits: Default::default(),
            pending_input: vec![],
            queued_changes: 0,
            log: Default::default(),
            inspection: None,
            focus_after_scan: source.map(Focus::Source),
            revisions: Default::default(),
            revision_button: Rect::NOTHING,
            jobs,
            icons,
            vectors,
            foil,
            go_base: false,
            focus_filter: false,
            tree_nav: Default::default(),
            sidebar_hidden: false,
            busy: false,
            problem: String::new(),
            preferred_mode: Mode::Compare,
            transfer: Default::default(),
            viewer_button: Rect::NOTHING,
            lookup: None,
            progress: BTreeMap::new(),
            wheel: Vec2::ZERO,
            loading: None,
            dialog: None,
            focus: false,
            query: String::new(),
            hits: vec![],
            disk_names: Default::default(),
            checkouts: Default::default(),
            outline: Default::default(),
            chosen: 0,
            picker_keys: ListKeys::default(),
            hover_rows: false,
            searching: false,
            search_error: String::new(),
            scopes,
            server: Default::default(),
            destination: Default::default(),
            forgotten: None,
            scope_button: Rect::NOTHING,
        };
        if a.review.location.empty() {
            a.clear_review(&cc.egui_ctx);
        } else {
            a.scan(None)
        }
        Ok(a)
    }
    fn sources_changed(&mut self, changes: crate::watch::Changes) {
        // A type can come from an imported file. Requery even when the
        // pointer hasn't moved and the visible source itself is unchanged.
        self.review.view.hover = None;
        if let Some(root) = self.review.location.root() {
            self.jobs.changed(root.into(), changes);
        }
    }
    fn refresh(&mut self) {
        self.edits.error = None;
        let r = &self.review;
        // The sidebar and the open document can have different sources.
        let disk_only = r.disk_list() && r.current.as_ref().is_none_or(|h| h.disk);
        if r.disk() && disk_only {
            self.sources_changed(crate::watch::Changes::All);
        }
        if disk_only {
            self.reload_folder();
        } else {
            self.review.tracking.refresh();
            self.scan(None);
        }
    }
    fn reload_folder(&mut self) {
        if self.review.disk_list() {
            self.filter();
        }
        if self.review.disk() {
            self.load(None);
        }
        if self.review.search.disk {
            self.review.search.changed();
        }
    }
    fn scan(&mut self, preview: Option<crate::remote::Preview>) {
        self.problem.clear();
        self.review.tracking.resume();
        self.reload_folder();
        self.busy = !self.review.location.folder();
        if self.busy {
            self.jobs
                .scan(self.review.location.clone(), self.review.s.clone(), preview);
        } else {
            self.jobs.stop_scan();
        }
    }
    fn close(&mut self) {
        self.queued_changes = 0;
        if self.dialog == Some(Dialog::Paths) {
            self.disk_names = Default::default();
        }
        if self.dialog == Some(Dialog::Log) {
            self.log = Default::default();
        }
        if self.dialog == Some(Dialog::Content) {
            let search = &mut self.review.search;
            search.query = std::mem::take(&mut self.query);
            search.hits = std::mem::take(&mut self.hits);
            search.chosen = self.chosen;
            if self.searching {
                search.changed();
            }
        }
        self.picker_keys = ListKeys::default();
        if matches!(self.dialog, Some(Dialog::Revisions(_))) {
            self.revisions = Default::default();
        }
        self.query.clear();
        self.hits.clear();
        self.search_error.clear();
        self.checkouts = Default::default();
        self.server.clear();
        self.destination = Default::default();
        self.outline = Default::default();
        self.dialog = None;
        self.tree_nav = Default::default();
        self.lookup = None;
        self.review.view.hover = None;
        self.jobs.cancel();
        self.searching = false;
    }
    fn dialog(&mut self, d: Dialog) {
        self.close();
        self.dialog = Some(d);
        self.hover_rows = false;
        self.focus = true;
        self.chosen = 0;
        match d {
            Dialog::Revisions(pick) => self.load_revisions(pick),
            Dialog::Scopes => {
                self.scopes = scopes::Scopes::load();
            }
            Dialog::Server => self.begin_server(),
            Dialog::Trees => {
                self.searching = true;
                if let Some(root) = self.review.worktree() {
                    self.jobs.worktrees(root.into());
                }
            }
            Dialog::Line | Dialog::Symbols => {
                self.go_base = self.review.active_base();
                if d == Dialog::Symbols {
                    self.load_outline();
                }
            }
            Dialog::Paths => self.search(),
            Dialog::Content => self.restore_search(),
            _ => {}
        }
    }
    fn receive(&mut self, ctx: &Context) {
        while let Ok(event) = self.jobs.events.try_recv() {
            match event {
                Event::Found(id, result) if id == self.jobs.find_id.load(Ordering::Relaxed) => {
                    if let Some(Document::Text(t)) = &self.review.doc {
                        let view = &mut self.review.view;
                        view.find.receive(result, t, view.rows(t), view.top());
                    }
                }
                Event::Folder(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(Some(location)) => self.switch(ctx, location, Switch::Open),
                        Ok(None) => self.focus = true,
                        Err(e) if self.dialog.is_some() => {
                            self.search_error = e;
                            self.focus = true;
                        }
                        Err(e) => self.problem = e,
                    }
                }
                Event::Log(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(commits) => self.log.loaded(commits, &self.query),
                        Err(error) => self.search_error = error,
                    }
                }
                Event::Revisions(id, rows) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.revisions_loaded(rows);
                }
                Event::Range(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.range_ready(ctx, result);
                }
                Event::DefaultBranch(id, branch) if id == self.jobs.generation() => {
                    self.review.default_branch = branch;
                }
                Event::Qualified(id, location) if id == self.jobs.generation() => {
                    if self.review.location == location {
                        continue;
                    }
                    if self.review.location.root() != location.root() {
                        self.review.checkout = self.review.location.root().map(Path::to_owned);
                        ctx.send_viewport_cmd(ViewportCommand::Title(location.name().into_owned()));
                    }
                    self.review.location = location;
                    if let Some(Dialog::Revisions(pick)) = self.dialog {
                        self.load_revisions(pick);
                    }
                }
                Event::Disk(changes) => {
                    let r = &self.review;
                    let update = r.current.as_ref().is_some_and(|h| {
                        h.disk
                            && r.location
                                .root()
                                .is_some_and(|root| changes.touches(&root.join(h.relative())))
                    });
                    let paths = r.disk_list() && changes.structural();
                    self.refresh_results(paths, r.search.disk);
                    if paths {
                        self.filter();
                    }
                    if self.review.disk() {
                        self.sources_changed(changes);
                    }
                    if update {
                        self.load(None);
                    }
                }
                Event::Ignored(id, paths) if id == self.jobs.filter_id.load(Ordering::Relaxed) => {
                    for (i, path) in paths {
                        if let Some(row) = self.review.rows.get_mut(i)
                            && row.path == path
                        {
                            row.ignored = true;
                        }
                    }
                }
                Event::Filtered(id, tree, rows)
                    if id == self.jobs.filter_id.load(Ordering::Relaxed) =>
                {
                    if self.review.location.folder() && (tree.warning.is_none() || !rows.is_empty())
                    {
                        self.activate_scope();
                    }
                    self.tree_nav.reanchor(ctx, &self.review.rows, &rows);
                    self.review.tree = tree;
                    self.review.rows = rows;
                    self.review.filtering = false;
                    self.review.reveal_file();
                    if let Some(cursor) = self.tree_nav.row {
                        self.review.scroll_to = Some(cursor);
                    }
                }
                Event::Snapshot {
                    id,
                    snapshot: s,
                    changes,
                    tree_changed,
                } if id == self.jobs.generation() => {
                    self.problem.clear();
                    self.activate_scope();
                    let reload = self.review.current.as_ref().is_some_and(|hit| {
                        !hit.disk
                            && self
                                .review
                                .s
                                .as_ref()
                                .is_none_or(|old| changes.affects(old, &s, &hit.path))
                    });
                    let text_changed = self
                        .review
                        .s
                        .as_ref()
                        .is_none_or(|old| self.review.search.affected(old, &s, tree_changed));
                    let marks_changed = self.review.update_marks(&s, &changes);
                    if s.right.is_none() {
                        self.sources_changed(changes);
                    }
                    if tree_changed {
                        self.review.stats = Default::default();
                        self.review.moves.clear();
                    }
                    self.review.s = Some(s.clone());
                    if tree_changed || (marks_changed && self.review.filter.unreviewed) {
                        self.filter();
                    }
                    self.refresh_results(tree_changed && !self.review.disk_list(), text_changed);
                    // A fresh review worktree has no changes yet. Carry the
                    // selected file across so the first edit can start there.
                    let focus = self.focus_after_scan.take();
                    if let Some(Focus::Source(source)) = focus {
                        self.read_source(source, false);
                    } else if let Some(Focus::File(hit)) = focus
                        && !self
                            .review
                            .current
                            .as_ref()
                            .is_some_and(|h| !h.disk && h.path == hit.path)
                        && (s.changes.contains_key(&hit.path)
                            || (s.right.is_none()
                                || self.inspection.is_some()
                                || self.review.location.snapshot_only())
                                && s.files.binary_search(&hit.path).is_ok())
                    {
                        let mode = if s.changes.contains_key(&hit.path) {
                            Mode::Compare
                        } else {
                            Mode::Current
                        };
                        self.open(hit, mode);
                    } else if self.review.current.is_none() && !self.review.filter.all {
                        let first = s
                            .changes
                            .iter()
                            .find(|(p, c)| {
                                !c.deferred
                                    && c.kind == 'M'
                                    && matches!(
                                        extension(p).as_str(),
                                        "rs" | "ts" | "cpp" | "py" | "js" | "c" | "go" | "tsx"
                                    )
                            })
                            .or_else(|| s.changes.iter().find(|(_, c)| !c.deferred));
                        if let Some((p, _)) = first
                            && self.dialog.is_none()
                        {
                            self.open(Hit::file(p), self.preferred_mode);
                        }
                    } else if reload {
                        self.load(None);
                    }
                }
                Event::Moves(snapshot, links)
                    if self
                        .review
                        .s
                        .as_ref()
                        .is_some_and(|s| snapshot.ptr_eq(&Arc::downgrade(s))) =>
                {
                    self.review.moves = links;
                }
                Event::Stats(id, stats) if id == self.jobs.generation() => {
                    let reorder = !self.review.filter.all
                        && self.review.filter.order == tree::Order::Size
                        && *self.review.stats != stats;
                    self.review.stats = Arc::new(stats);
                    if reorder {
                        self.filter();
                    }
                }
                Event::Error(id, msg) if id == self.jobs.generation() => self.problem = msg,
                Event::Current(id) if id == self.jobs.generation() => {
                    self.problem.clear();
                    self.activate_scope();
                    if self.review.current.is_some()
                        && self.review.doc.is_none()
                        && self.loading.is_none()
                    {
                        self.load(None);
                    }
                }
                Event::Done(id) if id == self.jobs.generation() => self.busy = false,
                Event::Neighbor(id, text) if id == self.jobs.file => self.neighbor(text),
                Event::Progress(name, Some(status)) => {
                    self.progress
                        .entry(name)
                        .or_insert_with(|| (Instant::now(), String::new()))
                        .1 = status;
                }
                Event::Progress(name, None) => {
                    self.progress.remove(&name);
                }
                Event::Hover(id, text) if id == self.jobs.hover_id.load(Ordering::Relaxed) => {
                    if let Some(hover) = &mut self.review.view.hover
                        && hover.requested
                    {
                        hover.text = Some(text);
                    }
                }
                Event::File(id, doc, remap, jump) if id == self.jobs.file => {
                    let steps = std::mem::take(&mut self.queued_changes);
                    self.loaded(ctx, doc, remap, jump);
                    self.step_changes(steps);
                }
                Event::Outline(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(mut outline) => {
                            outline.filter(&self.query);
                            self.outline = outline;
                        }
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Results(id, hits, origin)
                    if id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    self.search_results(ctx, origin, hits);
                }
                Event::Prepared(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.checkout_ready(ctx, result)
                }
                Event::CheckedOut(result) => self.checkout_finished(ctx, result),
                Event::CheckoutMatches(id, matches) if id == self.jobs.generation() => {
                    self.review.tracking.matches = Some(matches)
                }
                Event::ServerTip(id, tip) if id == self.jobs.generation() => {
                    self.review.tracking.checked(tip)
                }
                Event::Remotes(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(list) => self.set_remotes(list),
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Listing(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(list) => self.server.received(list, &self.query),
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Worktrees(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(list) => self.checkouts = list,
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Summary(id, root, status)
                    if id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    if let Some(w) = self.checkouts.trees.iter_mut().find(|w| w.root == root) {
                        w.summary = status
                    }
                }
                _ => {}
            }
        }
    }
    fn viewer(&mut self, ui: &mut Ui) {
        let Some(hit) = self.review.current.clone() else {
            ui.vertical_centered(|ui| self.empty_viewer(ui));
            return;
        };
        let Some(detected) = self.file_header(ui, &hit) else {
            return;
        };
        if viewer::file_notes(ui, &self.review, detected) {
            self.toggle_ignore_space();
        }
        if self.review.view.find.open
            && let Some(Document::Text(t)) = &self.review.doc
        {
            let split = self.review.view.split && self.review.view.mode == Mode::Compare;
            self.review
                .view
                .find
                .bar(ui, &self.icons, &mut self.jobs, t, split);
        }
        if let Some(Document::Text(t)) = &self.review.doc
            && let Some(book) = &t.book
            && let Some(page) = self.review.view.find.destination()
            && match self.loading {
                None => true,
                Some(Loading::Match(p)) => p != page,
                Some(Loading::File | Loading::Page) => false,
            }
        {
            self.load(Some(Page::Text(book.clone(), page)));
            self.loading = Some(Loading::Match(page));
        }
        let names = if hit.disk {
            ["On disk"; 2]
        } else {
            self.review.side_labels()
        };
        match &mut self.review.doc {
            Some(Document::Text(t)) => {
                let was_hovering = self.review.view.hover.as_ref().is_some_and(|h| h.requested);
                // Clicking in the document places a caret or finishes a
                // selection. Let the reader see it until the pointer moves.
                if ui.rect_contains_pointer(ui.available_rect_before_wrap())
                    && ui.input(|i| i.pointer.primary_released())
                {
                    self.hover_rows = false;
                }
                let action = self.review.view.show(
                    ui,
                    t,
                    &hit,
                    self.review.s.as_deref(),
                    if hit.disk {
                        &[]
                    } else {
                        viewer::links(&self.review.moves, &hit.path, detected)
                    },
                    if self.dialog.is_some() || self.transfer.modal() {
                        TextInput::Blocked
                    } else if self.hover_rows {
                        TextInput::Hover
                    } else {
                        TextInput::Active
                    },
                );
                if let Some(action) = action {
                    match action {
                        TextAction::Copy(selection) => {
                            self.transfer.start(ui.ctx(), t.clone(), selection)
                        }
                        TextAction::Edit(event) => {
                            // Apply the menu command after it closes but
                            // before any further keys from the same frame.
                            self.pending_input.insert(0, event);
                            ui.ctx().request_repaint();
                        }
                        TextAction::Origin(side, line) => self.line_origin(side, line),
                        TextAction::CopyHunk(side, line) => {
                            self.copy_patch(ui.ctx(), hit.path, Some((side, line)))
                        }
                        TextAction::Explore => self.explore_json(),
                        TextAction::Navigate(pos, target) => self.navigate_symbol(pos, target),
                        TextAction::Follow(link, line) => self.follow(link, line),
                    }
                } else {
                    if was_hovering && !self.review.view.hover.as_ref().is_some_and(|h| h.requested)
                    {
                        self.jobs.cancel_hover();
                    }
                    if let Some(hover) = &mut self.review.view.hover
                        && !hover.requested
                        && self.loading.is_none()
                        && self.lookup.is_none()
                        && (hit.disk || self.review.s.as_ref().is_some_and(|s| s.right.is_none()))
                        && let Some(root) = self.review.location.root()
                    {
                        let wait = Duration::from_millis(250).saturating_sub(hover.since.elapsed());
                        if wait.is_zero() {
                            hover.requested = true;
                            self.jobs.hover(root.into(), hover.target.clone());
                        } else {
                            ui.ctx().request_repaint_after(wait);
                        }
                    }
                }
            }
            Some(Document::Json(explorer)) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                if let Some(location) = explorer.take_location() {
                    self.review.json = Some(Arc::new(location));
                }
            }
            Some(Document::Images(pics)) => {
                let page = ImageView {
                    images: pics,
                    names,
                    active: self.dialog.is_none() && !self.transfer.modal(),
                    target: self.review.block,
                }
                .show(
                    ui,
                    &mut self.review.view,
                    &mut self.jobs.svg,
                    &mut self.vectors,
                    &self.icons,
                );
                if let (Some(page), Some(pdf)) = (page, &pics.pdf) {
                    self.review.block = page;
                    // If the file changed during navigation, read it afresh
                    // at the requested page instead of reviving stale bytes.
                    let source = (!matches!(self.loading, Some(Loading::File)))
                        .then(|| Page::Pdf(pdf.source.clone()));
                    self.load(source);
                }
            }
            Some(Document::Missing) => {
                ui.vertical_centered(|ui| self.missing_file(ui));
            }
            Some(Document::Error(e)) => {
                let retry = ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.label(label(e.as_str(), MINUS));
                    button(ui, hint(ui, "Retry", keys::REFRESH), false).clicked()
                });
                if retry.inner {
                    self.refresh();
                }
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.spinner();
                });
            }
        }
        if self.loading.is_none()
            && let Some(target) = self.review.view.paging.target
            && let Some(Document::Text(t)) = &self.review.doc
            && let Some(book) = &t.book
        {
            if target.page == t.page {
                self.review.view.paging.arrive(t.page);
                ui.ctx().request_repaint();
            } else {
                self.load(Some(Page::Text(book.clone(), target.page)));
            }
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let lookup = self.lookup.as_ref().and_then(|(since, note)| {
            if !matches!(note, Lookup::Message(_)) {
                let wait = Duration::from_millis(140).saturating_sub(since.elapsed());
                if !wait.is_zero() {
                    ui.ctx().request_repaint_after(wait);
                    return None;
                }
            }
            Some(note)
        });
        let indexing = match &self.review.doc {
            Some(Document::Text(t)) => t.book.as_ref().map(|b| b.count()),
            _ => None,
        }
        .filter(|state| !matches!(state, Ok((_, true))));
        let progress = self.progress.iter().find(|(_, (since, _))| {
            let wait = Duration::from_millis(120).saturating_sub(since.elapsed());
            if !wait.is_zero() {
                ui.ctx().request_repaint_after(wait);
            }
            wait.is_zero()
        });
        let message = &self.problem;
        let error = !message.is_empty() && !self.failed_comparison();
        if self.edits.error.is_none()
            && !error
            && !self.transfer.busy()
            && lookup.is_none()
            && indexing.is_none()
            && progress.is_none()
        {
            return;
        }

        let mut reload = false;
        Panel::bottom("status")
            .exact_size(28.)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(error) = &self.edits.error {
                        reload = ui
                            .button("Reload")
                            .on_hover_text(hint(ui, "Reload from disk", keys::REFRESH))
                            .clicked();
                        ui.add(Label::new(label(error, MINUS)).truncate())
                            .on_hover_text(error);
                        return;
                    }
                    if let Some(result) = indexing {
                        match result {
                            Ok(_) => {
                                ui.add(Spinner::new().size(12.));
                                ui.label(label("Indexing file", DIM));
                            }
                            Err(e) => {
                                ui.label(label(e.to_string(), MINUS));
                            }
                        }
                    }
                    if self.transfer.busy() {
                        ui.add(Spinner::new().size(12.));
                        ui.label(label("Preparing selection   ·   Esc to cancel", DIM));
                    } else if let Some(note) = lookup {
                        if let Lookup::Message(message) = note {
                            ui.add(Label::new(label(message, DIM)).truncate())
                                .on_hover_text(message);
                        } else {
                            ui.add(Spinner::new().size(12.));
                            ui.label(label(
                                match note {
                                    Lookup::Definition(word) => {
                                        format!("Finding {}   ·   Esc to cancel", short(word, 24))
                                    }
                                    _ => "Updating search   ·   Esc to cancel".to_owned(),
                                },
                                ACCENT,
                            ));
                        }
                    } else if error {
                        ui.add(Label::new(label(message, MINUS)).truncate())
                            .on_hover_text(message);
                    }
                    if let Some((name, (_, stage))) = progress {
                        ui.add(Spinner::new().size(12.));
                        ui.label(label(name, ACCENT));
                        ui.add(Label::new(label(stage, DIM)).truncate())
                            .on_hover_text(stage);
                    }
                });
            });
        if reload {
            self.refresh();
        }
    }
}
fn line_summary(files: usize, known: usize, counts: crate::git::Counts) -> String {
    let mut text = match files {
        0 => return "No changed files".into(),
        1 => "1 changed file".into(),
        _ => format!("{files} changed files"),
    };
    if known == 0 {
        return format!("{text}\nLine counts unavailable");
    }
    if known < files {
        text = format!("{known} of {text}");
    }
    format!(
        "Line totals for {text}\nAdded   {}     Removed   {}",
        counts.plus, counts.minus
    )
}

pub(crate) fn change_summary(s: &Snapshot, stats: &Stats) -> String {
    let mut counts = crate::git::Counts::default();
    for c in stats.values() {
        counts.plus += c.plus;
        counts.minus += c.minus;
    }
    let mut text = line_summary(s.changes.len(), stats.len(), counts);
    if s.bulk {
        text.push_str("\nUntracked files were excluded from rename detection.");
    }
    text
}

fn short(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        s.into()
    } else {
        format!(
            "…{}",
            s.chars()
                .skip(count - n.saturating_sub(1))
                .collect::<String>()
        )
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.jobs.shutdown();
    }
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        // A delayed Enter belongs to the last interaction. Continuing to
        // use the picker (even selecting its query) cancels that open.
        if edit::order(&mut raw.events, &mut self.pending_input) {
            self.picker_keys.enter = false;
            self.tree_nav.cancel_open();
            if raw.events.iter().any(|e| {
                matches!(
                    e,
                    eframe::egui::Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            }) {
                self.queued_changes = 0;
            }
            // Keep a parked pointer from obscuring keyboard results.
            self.hover_rows = false;
        }
        // Feed wheel notches directly to scroll areas, bypassing egui's
        // exponential smoothing. Leave zoom and pixel-precise input intact.
        raw.events.retain(|e| {
            use eframe::egui::Event::*;
            if matches!(
                e,
                PointerMoved(_) | PointerButton { .. } | MouseWheel { .. }
            ) {
                self.hover_rows = true;
            }
            let MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } = e
            else {
                return true;
            };
            if modifiers.command {
                return true;
            }
            let delta = *delta
                * match unit {
                    MouseWheelUnit::Point => 1.,
                    MouseWheelUnit::Line => 3. * HEIGHT,
                    MouseWheelUnit::Page => ctx.content_rect().height(),
                };
            self.wheel += if modifiers.shift {
                vec2(delta.x + delta.y, 0.)
            } else {
                delta
            };
            false
        });
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.pending_input.is_empty() {
            ctx.request_repaint();
        }
        if self.wheel != Vec2::ZERO {
            ctx.input_mut(|input| input.smooth_scroll_delta = std::mem::take(&mut self.wheel));
            ctx.request_repaint();
        }
        // Interpret keystrokes against what the user saw, before accepting
        // a queued reload that may have moved the selection.
        self.edit_input(&ctx);
        self.receive(&ctx);
        if !self.transfer.modal()
            && !self.destination.applying
            && let Some(path) = ctx.input_mut(|input| {
                std::mem::take(&mut input.raw.dropped_files)
                    .into_iter()
                    .map(|file| file.path().to_owned())
                    .find(|path| path.is_dir())
            })
        {
            self.close();
            self.jobs.folder(Folder::Open(path));
        }
        self.transfer.receive(&ctx);
        if let Some((since, Lookup::Message(_))) = &self.lookup {
            let remaining = Duration::from_secs(3).saturating_sub(since.elapsed());
            if remaining.is_zero() {
                self.lookup = None;
            } else {
                ctx.request_repaint_after(remaining);
            }
        }
        self.shortcuts(&ctx);
        let welcome = self.review.location.empty();
        if welcome {
            if self.dialog.is_none() {
                self.dialog = Some(Dialog::Scopes);
                self.focus = true;
            }
        } else {
            Panel::top("bar")
                .exact_size(48.)
                .frame(
                    Frame::new()
                        .fill(BAR)
                        .inner_margin(Margin::symmetric(13, 0)),
                )
                .show(ui, |ui| self.toolbar(ui));
            if self.inspection.is_some() {
                self.inspection_bar(ui);
            } else if matches!(self.review.location, Location::Checkout { .. }) {
                self.checkout_bar(ui);
            }
            if !self.sidebar_hidden {
                Panel::left("sidebar")
                    .default_size(314.)
                    .size_range(220.0..=(ui.available_width() * 0.5).clamp(220., 560.))
                    .frame(Frame::new().fill(PANEL))
                    .show(ui, |ui| self.sidebar(ui));
            }
        }
        self.status(ui);
        CentralPanel::no_frame()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                if !welcome {
                    self.viewer(ui)
                }
            });
        if self.transfer.modal() {
            self.transfer.show(&ctx);
        } else if let Some(d) = self.dialog {
            self.modal(&ctx, d);
        }
    }
}
