mod checkout;
mod chooser;
mod commands;
mod edit;
mod location;
mod log;
mod picker;
mod review;
mod scopes;
mod server;
mod sidebar;
pub use scopes::remembered;
mod viewer;
use crate::icons::Icon;
use crate::icons::Icons;
use crate::{
    document::{Document, Jump, Mode, Request, extension},
    git::{Compare, Local, Snapshot, Stats, Worktree},
    jobs::{Event, Folder, Jobs, Query},
    pages::{Book, ENCODINGS, FileInfo, Format, Options},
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
    pub const EXPLORE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F12);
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

fn picker_list(
    ui: &mut Ui,
    height: f32,
    row: f32,
    count: usize,
    chosen: &mut usize,
    reset: bool,
) -> ScrollArea {
    let step = list_step(ui, (height / row) as usize);
    *chosen = chosen
        .saturating_add_signed(step)
        .min(count.saturating_sub(1));
    picker_scroll(ui, height, row, (reset || step != 0).then_some(*chosen))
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

struct Lookup {
    word: String,
    since: Instant,
    message: Option<String>,
}

pub struct App {
    review: Review,
    recent: Recent,
    edits: edit::History,
    pending_input: Vec<eframe::egui::Event>,
    log: log::Log,
    inspection: Option<log::Inspection>,
    focus_after_scan: Option<Hit>,
    revisions: picker::Picker,
    revision_button: Rect,
    icons: Icons,
    vectors: crate::document::svg::Vectors,
    foil: Foil,
    jobs: Jobs,
    go_base: bool,
    focus_filter: bool,
    tree_cursor: Option<usize>,
    open_filtered: bool,
    sidebar_hidden: bool,
    busy: bool,
    problem: String,
    transfer: crate::transfer::Transfer,
    // Toolbar choices persist. Tree shortcuts and history affect this file
    // only, and added/deleted files can further restrict the visible mode.
    preferred_mode: Mode,
    from_bottom: bool,
    viewer_button: Rect,
    lookup: Option<Lookup>,
    progress: BTreeMap<String, (Instant, String)>,
    wheel: Vec2,
    loading: bool,
    dialog: Option<Dialog>,
    focus: bool,
    query: String,
    hits: Vec<Hit>,
    worktrees: Vec<Worktree>,
    outline: crate::lsp::Outline,
    chosen: usize,
    open_on_result: bool,
    searching: bool,
    search_error: String,
    scopes: scopes::Scopes,
    server: server::Server,
    destination: checkout::Picker,
    tracking: checkout::Tracking,
    forgotten: Option<scopes::Scope>,
    scope_button: Rect,
    hover_scopes: bool,
    scope_pending: Option<scopes::Scope>,
}
impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, location: Location) -> anyhow::Result<Self> {
        install(&cc.egui_ctx);
        let gpu = cc.wgpu_render_state.clone().unwrap();
        let info = gpu.adapter.get_info();
        eprintln!("{:?} · {}", info.backend, info.name);
        let foil = Foil::new(&gpu);
        let loader = crate::document::Loader::new(gpu);
        let mut vectors = loader.vectors()?;
        let icons = Icons::new(&mut vectors, &cc.egui_ctx)?;
        let jobs = Jobs::new(cc.egui_ctx.clone(), loader);
        let mut a = Self {
            scope_pending: Some(scopes::Scope::new(location.clone())),
            review: Review::new(location),
            recent: Default::default(),
            edits: Default::default(),
            pending_input: vec![],
            log: Default::default(),
            inspection: None,
            focus_after_scan: None,
            revisions: Default::default(),
            revision_button: Rect::NOTHING,
            jobs,
            icons,
            vectors,
            foil,
            go_base: false,
            focus_filter: false,
            tree_cursor: None,
            open_filtered: false,
            sidebar_hidden: false,
            busy: false,
            problem: String::new(),
            preferred_mode: Mode::Compare,
            from_bottom: false,
            transfer: Default::default(),
            viewer_button: Rect::NOTHING,
            lookup: None,
            progress: BTreeMap::new(),
            wheel: Vec2::ZERO,
            loading: false,
            dialog: None,
            focus: false,
            query: String::new(),
            hits: vec![],
            worktrees: vec![],
            outline: Default::default(),
            chosen: 0,
            open_on_result: false,
            searching: false,
            search_error: String::new(),
            scopes: scopes::Scopes::load(),
            server: Default::default(),
            destination: Default::default(),
            tracking: Default::default(),
            forgotten: None,
            scope_button: Rect::NOTHING,
            hover_scopes: false,
        };
        if a.review.location.empty() {
            a.clear_review(&cc.egui_ctx);
        } else {
            a.scan()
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
            self.scan();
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
            self.review.search.invalidate();
        }
    }
    fn scan(&mut self) {
        self.problem.clear();
        self.tracking = Default::default();
        self.reload_folder();
        self.busy = !self.review.location.folder();
        if self.busy {
            self.jobs
                .scan(self.review.location.clone(), self.review.s.clone());
        } else {
            self.jobs.stop_scan();
        }
    }
    fn load(&mut self, page: Option<(Arc<Book>, usize)>) {
        self.load_at(page, None);
    }
    fn load_at(&mut self, page: Option<(Arc<Book>, usize)>, jump: Option<Jump>) {
        if let Some(hit) = &self.review.current
            && let Some(files) = self.review.files(hit.disk)
        {
            let only = self.review.only();
            let mode = only.unwrap_or(self.review.file_mode);
            if self.review.view.mode != mode {
                self.review.doc = None;
                self.review.view.mode = mode;
                self.review.view.preferred_column = None;
            }
            if page.is_none() {
                if self.review.doc.is_none() {
                    self.review.view.gutter = None;
                    self.review.view.paging = Default::default();
                }
                self.from_bottom = false;
                self.review.view.landing = None;
                self.jobs.cancel_find();
            }
            self.review.view.hover = None;
            self.jobs.cancel_hover();
            self.loading = true;
            self.jobs.load(Request {
                ignore_space: self.review.view.ignore_space,
                files,
                path: hit.path.clone(),
                jump: jump.or_else(|| {
                    self.review.pending.then(|| {
                        hit.line.map_or(Jump::Start, |line| Jump::Line {
                            side: usize::from(mode != Mode::Previous && !hit.base),
                            line,
                            column: hit.column,
                        })
                    })
                }),
                block: if self.review.pending {
                    0
                } else {
                    self.review.block
                },
                mode: self.review.view.mode,
                reading: match &self.review.doc {
                    Some(Ok(Document::Text(t))) if !self.review.pending && page.is_none() => {
                        self.review.view.capture_reading(t)
                    }
                    _ => None,
                },
                page,
                options: self.review.view.options,
            });
        }
    }
    fn change_mode(&mut self, mode: Mode) {
        self.close();
        // Anchor the new view to a nearby source line instead of jumping
        // back to the first change every time the mode changes.
        if let Some(Ok(Document::Text(t))) = &self.review.doc
            && let Some(file) = &mut self.review.current
        {
            let rows = self.review.view.rows(t);
            let top = self.review.view.top();
            file.base = false;
            file.column = 0;
            file.line = rows
                .get((top + 6).min(rows.len().saturating_sub(1)))
                .and_then(|row| {
                    if mode == Mode::Previous {
                        row.a
                            .map(|n| t.number(0, n))
                            .or_else(|| row.b.map(|n| t.number(1, n)))
                    } else {
                        row.b
                            .map(|n| t.number(1, n))
                            .or_else(|| row.a.map(|n| t.number(0, n)))
                    }
                });
        }
        self.review.file_mode = mode;
        self.review.view.preferred_column = None;
        // PDF block numbers are already shared by the two revisions.
        self.review.pending =
            !matches!(&self.review.doc,Some(Ok(Document::Images(pics))) if pics.pdf.is_some());
        self.review.doc = None;
        self.load(None);
    }
    fn visit(&self) -> Option<Visit> {
        let mut hit = self.review.current.clone()?;
        if let Some(Ok(Document::Text(t))) = &self.review.doc
            && let Some((side, line, column)) = self.review.view.source_position(t)
        {
            hit.line = Some(line);
            hit.column = column;
            hit.base = side == 0;
        }
        Some(Visit {
            hit,
            json: self.review.json.clone(),
            viewport: (!self.review.pending)
                .then_some((self.review.view.anchor, self.review.view.focus)),
            mode: self.review.file_mode,
            split: self.review.view.split,
            options: self.review.view.options,
            block: self.review.block,
        })
    }
    fn open(&mut self, mut hit: Hit, mode: Mode) {
        let mode = if hit.disk {
            Mode::Current
        } else if hit.base {
            // Search hits from the left revision use the pre-rename path.
            if let Some(s) = &self.review.s
                && let Some((path, _)) = s
                    .changes
                    .iter()
                    .find(|(_, ch)| ch.old.as_ref() == Some(&hit.path))
            {
                hit.path.clone_from(path);
            }
            if mode == Mode::Compare && hit.line.is_some() {
                Mode::Compare
            } else {
                Mode::Previous
            }
        } else {
            mode
        };
        hit.preview = String::new();
        hit.mark = 0..0;
        if let Some(previous) = self.visit() {
            let same = hit.line.is_none()
                && previous.hit.path == hit.path
                && previous.hit.disk == hit.disk;
            if same && (self.review.view.mode == mode || self.review.only().is_some()) {
                self.close();
                return;
            }
            self.review.remember(previous);
            if same {
                self.change_mode(mode);
                return;
            }
        }
        // A path in the worktree and the same name in a comparison can
        // refer to entirely different files. Reuse only visits to this side.
        let prior = self
            .review
            .history
            .iter()
            .rev()
            .find(|v| v.hit.disk == hit.disk && v.hit.path == hit.path);
        let mut options = prior.map(|v| v.options).unwrap_or_default();
        let json = prior.and_then(|v| v.json.clone());
        if hit.line.is_some() {
            if options.format == Format::JsonExplorer {
                options.language = Some(crate::language::Language::JSON);
            }
            options.format = Format::Text;
        }
        self.restore(Visit {
            hit,
            json,
            viewport: None,
            mode,
            split: self.review.view.split,
            options,
            block: 0,
        });
    }
    fn follow(&mut self, link: crate::moves::Link, line: usize) {
        let mode = if link.side == 0 {
            Mode::Current
        } else {
            Mode::Previous
        };
        self.open(
            Hit {
                line: Some(line),
                ..Hit::file(link.key)
            },
            mode,
        );
    }
    fn restore(&mut self, visit: Visit) {
        self.edits.error = None;
        self.edits.saved = None;
        self.close();
        self.review.current = Some(visit.hit);
        self.review.json = visit.json;
        self.review.reveal = true;
        if self.review.expand_disk_path() {
            self.filter();
        } else {
            self.review.reveal_file();
        }
        self.review.view.zoom = Default::default();
        self.review.doc = None;
        self.review.pending = visit.viewport.is_none();
        self.review.file_mode = visit.mode;
        self.review.view.split = visit.split;
        self.review.view.options = visit.options;
        self.review.block = visit.block;
        self.review.view.preferred_column = None;
        self.review.view.offset = None;
        self.review.view.anchor = visit.viewport.map(|(anchor, _)| anchor).unwrap_or_default();
        self.review.view.focus = visit.viewport.and_then(|(_, focus)| focus);
        self.review.view.find.close();
        self.load(None);
    }
    fn navigate(&mut self, ctx: &Context, forward: bool) {
        if !forward && self.review.history.is_empty() && self.inspection.is_some() {
            self.end_inspection(ctx);
            return;
        }
        let Some(current) = self.visit() else { return };
        let (from, to) = if forward {
            (&mut self.review.forward, &mut self.review.history)
        } else {
            (&mut self.review.history, &mut self.review.forward)
        };
        if let Some(visit) = from.pop_back() {
            to.push_back(current);
            self.restore(visit);
        }
    }
    fn close(&mut self) {
        if self.dialog == Some(Dialog::Log) {
            self.log = Default::default();
        }
        if self.dialog == Some(Dialog::Content) {
            let search = &mut self.review.search;
            search.query = std::mem::take(&mut self.query);
            search.hits = std::mem::take(&mut self.hits);
            search.chosen = self.chosen;
        }
        self.open_on_result = false;
        if matches!(self.dialog, Some(Dialog::Revisions(_))) {
            self.revisions = Default::default();
        }
        self.query.clear();
        self.hits.clear();
        self.search_error.clear();
        self.worktrees.clear();
        self.server.clear();
        self.destination = Default::default();
        self.outline = Default::default();
        self.dialog = None;
        self.open_filtered = false;
        self.hover_scopes = false;
        self.lookup = None;
        self.review.view.hover = None;
        self.jobs.cancel();
        self.searching = false;
    }
    fn dialog(&mut self, d: Dialog) {
        self.close();
        self.dialog = Some(d);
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
                if let Some(root) = self.review.location.root() {
                    self.jobs.worktrees(root.into());
                }
            }
            Dialog::Line | Dialog::Symbols => {
                let r = &self.review;
                self.go_base = r.view.mode == Mode::Previous
                    || (r.view.mode == Mode::Compare
                        && r.view.split
                        && matches!(&r.doc, Some(Ok(Document::Text(t))) if r.view.location(t).is_some_and(|(side, _)| side == 0)));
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
                    self.review
                        .view
                        .find
                        .receive(result, self.review.view.top());
                }
                Event::Folder(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(Some(location)) => self.switch(ctx, location, false),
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
                    self.revisions.loaded(rows);
                }
                Event::Range(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    match result {
                        Ok(cmp) if self.review.location.comparison() == Some(&cmp) => self.close(),
                        Ok(cmp) => {
                            self.change_comparison(ctx, cmp);
                        }
                        Err(error) => {
                            self.revisions.reject(error);
                            self.focus = true;
                        }
                    }
                }
                Event::Qualified(id, location) if id == self.jobs.generation => {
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
                    let r = &mut self.review;
                    let update = r.current.as_ref().is_some_and(|h| {
                        h.disk
                            && r.location
                                .root()
                                .is_some_and(|root| changes.touches(&root.join(h.relative())))
                    });
                    if r.search.disk {
                        r.search.invalidate();
                    }
                    if r.disk_list() {
                        if changes.structural() && !r.filtering {
                            self.filter();
                        }
                        if self.dialog == Some(Dialog::Content)
                            || (changes.structural() && self.dialog == Some(Dialog::Paths))
                        {
                            self.search();
                        }
                    }
                    if self.review.disk() {
                        self.sources_changed(changes);
                    }
                    if update {
                        self.load(None);
                    }
                }
                Event::Filtered(id, tree, rows)
                    if id == self.jobs.filter_id.load(Ordering::Relaxed) =>
                {
                    if self.review.location.folder() && (tree.warning.is_none() || !rows.is_empty())
                    {
                        self.activate_scope();
                    }
                    self.review.tree = tree;
                    self.review.rows = rows;
                    self.review.filtering = false;
                    self.review.reveal_file();
                    if std::mem::take(&mut self.open_filtered) {
                        self.choose_row();
                    }
                }
                Event::Snapshot {
                    id,
                    snapshot: s,
                    changes,
                    tree_changed,
                } if id == self.jobs.generation => {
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
                    if let Some(old) = &self.review.s {
                        self.review.search.refresh(old, &s, tree_changed);
                    }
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
                    if !self.review.disk_list()
                        && matches!(self.dialog, Some(Dialog::Paths | Dialog::Content))
                    {
                        self.search();
                    }
                    // A fresh review worktree has no changes yet. Carry the
                    // selected file across so the first edit can start there.
                    if let Some(hit) = self.focus_after_scan.take()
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
                Event::Stats(id, stats) if id == self.jobs.generation => {
                    let reorder = !self.review.filter.all
                        && self.review.filter.order == tree::Order::Size
                        && *self.review.stats != stats;
                    self.review.stats = Arc::new(stats);
                    if reorder {
                        self.filter();
                    }
                }
                Event::Error(id, msg) if id == self.jobs.generation => self.problem = msg,
                Event::Current(id) if id == self.jobs.generation => {
                    self.problem.clear();
                    self.activate_scope();
                    if self.review.current.is_some() && self.review.doc.is_none() && !self.loading {
                        self.load(None);
                    }
                }
                Event::Done(id) if id == self.jobs.generation => self.busy = false,
                Event::Neighbor(id, text) if id == self.jobs.file => {
                    if let Some(Ok(Document::Text(t))) = &self.review.doc
                        && t.page.abs_diff(text.page) == 1
                    {
                        self.jobs.highlight(
                            &text,
                            self.review
                                .view
                                .options
                                .language
                                .unwrap_or(text.file_info.language),
                        );
                        self.review.view.paging.neighbors[usize::from(text.page > t.page)]
                            .get_or_insert(text);
                    }
                }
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
                Event::File(id, mut doc, remap, jump) if id == self.jobs.file => {
                    if let (Some(jump), Some(Ok(Document::Text(old))), Ok(Document::Text(t))) =
                        (jump, &self.review.doc, &doc)
                        && Arc::ptr_eq(old, t)
                    {
                        self.loading = false;
                        self.review.pending = false;
                        self.review.view.land(t, jump);
                        continue;
                    }
                    if let Ok(Document::Json(explorer)) = &mut doc
                        && let Some(path) = &self.review.json
                    {
                        explorer.restore(path);
                    }
                    self.review.block = match &doc {
                        Ok(Document::Text(t)) => {
                            self.text_services(t);
                            t.page
                        }
                        Ok(Document::Images(pics)) => pics.pdf.as_ref().map_or(0, |p| p.page),
                        _ => 0,
                    };
                    self.loading = false;
                    if let Some(Ok(Document::Text(old))) = &self.review.doc
                        && let Ok(Document::Text(new)) = &doc
                        && let (Some(a), Some(b)) = (&old.book, &new.book)
                        && Arc::ptr_eq(a, b)
                    {
                        let paging = &mut self.review.view.paging;
                        paging.neighbors = [None, None];
                        if old.page.abs_diff(new.page) == 1 {
                            paging.neighbors[usize::from(old.page > new.page)] = Some(old.clone());
                        }
                        paging.landing = if self.from_bottom {
                            Some(crate::scroll::Position::Bottom)
                        } else {
                            paging
                                .target
                                .take_if(|target| target.page == new.page)
                                .map(|target| target.position)
                        };
                        self.review.view.offset = Some(vec2(self.review.view.scroll.x, 0.));
                        self.review.view.focus = None;
                        self.review.view.preferred_column = None;
                        self.review.view.anchor = Default::default();
                        if self.from_bottom {
                            self.review.view.focus =
                                self.review.view.rows(new).len().checked_sub(1);
                        }
                        if self.review.view.landing.is_some() {
                            // Wait for the new pane widths to position the caret
                            // on the first or last visual row of this page.
                            self.review
                                .view
                                .paging
                                .landing
                                .get_or_insert(crate::scroll::Position::Pixels(0.));
                        } else if self
                            .review
                            .view
                            .selection
                            .as_ref()
                            .is_some_and(|s| s.empty() && !s.dragging && s.head_page != new.page)
                        {
                            self.review.view.selection = None;
                        }
                        self.review.view.find.turn_page(new.page);
                    } else {
                        // Keep the gutter with its document until the replacement
                        // arrives. Page turns above reuse the same whole-file map.
                        self.review.view.gutter = if self.review.view.mode == Mode::Current
                            && !self.review.disk()
                            && let (Some(s), Some(hit), Ok(Document::Text(t))) =
                                (&self.review.s, &self.review.current, &doc)
                        {
                            crate::gutter::Gutter::start(
                                ctx,
                                s,
                                &hit.path,
                                t,
                                self.review.view.options,
                            )
                        } else {
                            None
                        };
                        self.review.view.paging = Default::default();
                        if let (Some(map), Ok(Document::Text(new))) = (remap, &doc) {
                            self.review.view.track(new, &map);
                            self.review.view.find.refresh();
                        } else if !matches!((&self.review.doc, &doc),
                            (Some(Ok(Document::Text(old))), Ok(Document::Text(new))) if Arc::ptr_eq(old, new))
                        {
                            self.review.view.find.invalidate();
                            self.review.view.selection = None;
                        } else {
                            self.review.view.find.refresh();
                        }
                    }
                    self.review.pending = false;
                    if let Ok(Document::Text(t)) = &doc {
                        if let Some(jump) = jump {
                            self.review.view.land(t, jump);
                        } else if self.review.doc.is_none()
                            && let Some(hit) = &self.review.current
                            && let Some(line) = hit.line
                        {
                            // History restores the viewport independently of the caret.
                            self.review.view.place(t, line, hit.base, hit.column);
                        }
                    }
                    self.from_bottom = false;
                    self.review.doc = Some(doc);
                    if self.dialog == Some(Dialog::Symbols) {
                        self.load_outline();
                    }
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
                    self.searching = false;
                    let definition = origin == Origin::Definition;
                    if self.dialog == Some(Dialog::Content) {
                        self.review.search.origin = origin;
                    }
                    match hits {
                        Ok(mut h) if definition && h.len() == 1 => {
                            self.open(h.pop().unwrap(), self.review.file_mode)
                        }
                        Ok(h) if definition && !h.is_empty() => {
                            let word = self.lookup.take().map(|n| n.word).unwrap_or_default();
                            self.dialog(Dialog::Definition);
                            self.query = word;
                            self.hits = h;
                        }
                        result if definition => {
                            if let Some(note) = self.lookup.as_mut() {
                                note.since = Instant::now();
                                note.message = Some(result.err().unwrap_or_else(|| {
                                    format!("No definition found for {}", note.word)
                                }));
                            }
                        }
                        Ok(h) => self.hits = h,
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Prepared(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.checkout_ready(ctx, result)
                }
                Event::CheckedOut(result) => self.checkout_finished(ctx, result),
                Event::CheckoutMatches(id, matches) if id == self.jobs.generation => {
                    self.tracking.matches = Some(matches)
                }
                Event::ServerTip(id, tip) if id == self.jobs.generation => {
                    self.tracking.checked(tip)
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
                        Ok(list) => self.worktrees = list,
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Summary(id, root, status)
                    if id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    if let Some(w) = self.worktrees.iter_mut().find(|w| w.root == root) {
                        w.summary = status
                    }
                }
                _ => {}
            }
        }
    }
    fn comparison_toolbar(&mut self, ui: &mut Ui, compact: bool) {
        if self.review.location.remote().is_some() {
            self.revision_button = ui.min_rect();
            self.server_toolbar(ui, compact);
            return;
        }
        let Some(root) = self.review.location.root() else {
            return;
        };
        let Some(cmp) = self.review.location.comparison() else {
            if let Some(parent) = root.parent() {
                ui.label(label(
                    short(&parent.to_string_lossy(), if compact { 32 } else { 60 }),
                    DIM,
                ))
                .on_hover_text(root.display().to_string());
            }
            return;
        };
        let branch = if cmp.shared() {
            "Repository"
        } else {
            self.review
                .s
                .as_ref()
                .map_or("Worktrees", |s| s.branch.as_str())
        };
        let worktrees = self
            .icons
            .button(
                ui,
                Icon::GitBranch,
                &short(branch, if compact { 14 } else { 28 }),
                true,
            )
            .on_hover_ui(|ui| {
                if cmp.shared() {
                    ui.label(label(format!("Local history in {}", root.display()), DIM));
                }
                ui.label(hint(ui, "Switch worktree", keys::WORKTREES));
            })
            .clicked();
        ui.separator();
        let name = cmp.label();
        let popup = matches!(self.dialog, Some(Dialog::Revisions(_)));
        let chooser = self
            .icons
            .button(
                ui,
                if cmp.snapshot_only() {
                    Icon::ListTree
                } else {
                    Icon::GitCompare
                },
                &short(&name, if compact { 29 } else { 54 }),
                popup,
            )
            .on_hover_ui(|ui| {
                ui.label(&name);
                if let Some(s) = &self.review.s {
                    let before = crate::git::ref_label(&s.left);
                    let after = crate::git::ref_label(s.right.as_deref().unwrap_or_default());
                    if cmp.snapshot_only() {
                        ui.label(label(after, DIM));
                    } else {
                        ui.label(label(format!("{before}  →  {after}"), DIM));
                    }
                }
                ui.label(hint(ui, "Change start", keys::BASE));
                ui.label(hint(ui, "Change end", keys::TARGET));
            });
        self.revision_button = chooser.rect;
        if cmp.snapshot_only()
            && !crate::git::oid(&cmp.target)
            && ui.available_width() > if compact { 360. } else { 560. }
            && let Some(id) = self.review.s.as_ref().and_then(|s| s.right.as_ref())
            && self
                .icons
                .button(
                    ui,
                    Icon::GitCommitHorizontal,
                    crate::git::ref_label(id),
                    false,
                )
                .on_hover_text(format!("{id}\nCommit details"))
                .clicked()
        {
            self.open_log(crate::history::Request::Commit(id.clone()));
        }
        if self.review.s.is_some()
            && ui.available_width() > if compact { 248. } else { 450. }
            && self
                .icons
                .button(ui, Icon::ListClock, "", false)
                .on_hover_text(hint(ui, self.review.history_title(), keys::COMMITS))
                .clicked()
        {
            self.open_log(crate::history::Request::Range);
        }
        if self
            .icons
            .button(
                ui,
                Icon::Cloud,
                if compact { "" } else { "On server" },
                self.dialog == Some(Dialog::Server),
            )
            .on_hover_text(hint(
                ui,
                "Browse pull requests and live branches",
                keys::SERVER,
            ))
            .clicked()
        {
            self.dialog(Dialog::Server);
        } else if worktrees {
            self.dialog(Dialog::Trees);
        } else if chooser.clicked() {
            if popup {
                self.close();
            } else {
                let pick = if self.review.location.snapshot_only() {
                    Pick::Snapshot
                } else {
                    Pick::Commit
                };
                self.dialog(Dialog::Revisions(pick));
            }
        }
    }
    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let compact = ui.available_width() < 1150.;
            if self
                .icons
                .button(ui, Icon::PanelLeft, "", self.sidebar_hidden)
                .on_hover_text(hint(ui, "Toggle sidebar", keys::SIDEBAR))
                .clicked()
            {
                self.sidebar_hidden ^= true;
            }
            let repo = short(&self.review.location.name(), if compact { 12 } else { 20 });
            let project = self.icons.button(
                ui,
                if self.scopes.pinned(&self.review) {
                    Icon::Pin
                } else {
                    Icon::FolderOpen
                },
                if repo.is_empty() { "Scopes" } else { &repo },
                self.dialog == Some(Dialog::Scopes),
            );
            self.scope_button = project.rect;
            if project.clicked() {
                if self.dialog == Some(Dialog::Scopes) && !self.hover_scopes {
                    self.close();
                } else {
                    self.dialog(Dialog::Scopes);
                }
            } else if project.hovered()
                && self.dialog.is_none()
                && !self.transfer.modal()
                && !ui.input(|i| i.pointer.any_down())
            {
                self.dialog(Dialog::Scopes);
                self.focus = false;
                self.hover_scopes = true;
            }
            if self.review.location.empty() {
                return;
            }
            self.comparison_toolbar(ui, compact);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self
                    .icons
                    .button(
                        ui,
                        Icon::Keyboard,
                        "",
                        self.dialog == Some(Dialog::Commands),
                    )
                    .on_hover_text(hint(ui, "Commands and shortcuts", keys::COMMANDS))
                    .clicked()
                {
                    self.dialog(Dialog::Commands);
                }
                if self
                    .icons
                    .button(ui, Icon::Search, if compact { "" } else { "Search" }, false)
                    .on_hover_text(hint(ui, "Search in files", keys::SEARCH))
                    .clicked()
                {
                    self.dialog(Dialog::Content)
                }
                let files = if compact {
                    String::new()
                } else {
                    hint(ui, "Files", keys::FILES)
                };
                if self
                    .icons
                    .button(ui, Icon::FileSearch, &files, false)
                    .on_hover_text(hint(ui, "Go to file", keys::FILES))
                    .clicked()
                {
                    self.dialog(Dialog::Paths)
                }
                for (forward, icon, hint, enabled) in [
                    (
                        true,
                        Icon::ArrowRight,
                        hint(ui, "Forward", keys::FORWARD),
                        !self.review.forward.is_empty(),
                    ),
                    (
                        false,
                        Icon::ArrowLeft,
                        hint(ui, "Back", keys::BACK),
                        !self.review.history.is_empty() || self.inspection.is_some(),
                    ),
                ] {
                    if ui
                        .add_enabled_ui(enabled, |ui| self.icons.button(ui, icon, "", false))
                        .inner
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.navigate(ui.ctx(), forward);
                    }
                }
            });
        });
    }
    fn viewer(&mut self, ui: &mut Ui) {
        let Some(hit) = self.review.current.clone() else {
            ui.vertical_centered(|ui| self.empty_viewer(ui));
            return;
        };
        let change = self.review.change();
        let only = self.review.only();
        let old = change
            .and_then(|c| c.old.clone())
            .unwrap_or_else(|| hit.path.clone());
        let mut options = self.review.view.options;
        let mut mode = self.review.view.mode;
        let [before, after] = self.review.side_labels();
        let path = if mode == Mode::Previous {
            &old
        } else {
            &hit.path
        };
        let p = if mode == Mode::Compare && old != hit.path {
            format!("{old}  →  {}", hit.path)
        } else {
            path.clone()
        };
        let info = match &self.review.doc {
            Some(Ok(doc)) => doc.info(options),
            Some(Err(_)) => {
                let file = FileInfo::for_path(path);
                (file, options.resolve(file), "")
            }
            None => (FileInfo::default(), options.format, ""),
        };
        let submodule = change.is_some_and(|c| c.modes.contains(&crate::git::GITLINK));
        let detected = info.1;
        let mut toggle = None;
        let links = if hit.disk {
            &[][..]
        } else {
            viewer::links(&self.review.moves, &hit.path, detected)
        };
        let mut follow = None;
        let mut history = false;
        let mut step = None;
        let can_step = self.can_step_change();
        let comparing = self.review.can_ignore_space();
        let mut toggle_ignore = false;
        let compact = ui.available_width() < 885.;
        let tight = ui.available_width() < 720.;
        let tiny = ui.available_width() < 600.;
        let header = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 43.));
        ui.painter().rect_filled(header, 0, HEADER);
        ui.painter()
            .hline(header.x_range(), header.bottom(), Stroke::new(1., BORDER));
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), header.height()),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.add_space(8.);
                ui.spacing_mut().item_spacing.x = 2.;
                if tiny && only.is_none() {
                    let title = |choice| match choice {
                        Mode::Previous => before,
                        Mode::Compare => "Compare",
                        Mode::Current => after,
                    };
                    ComboBox::from_id_salt("mode")
                        .selected_text(title(mode))
                        .width(100.)
                        .show_ui(ui, |ui| {
                            for choice in [Mode::Previous, Mode::Compare, Mode::Current] {
                                ui.selectable_value(&mut mode, choice, title(choice));
                            }
                        });
                } else {
                    for (choice, title) in [
                        (Mode::Current, if hit.disk { "On disk" } else { after }),
                        (Mode::Compare, "Compare"),
                        (Mode::Previous, before),
                    ] {
                        if only.is_some_and(|visible| visible != choice) {
                            continue;
                        }
                        let sense = if only.is_some() {
                            Sense::hover()
                        } else {
                            Sense::click()
                        };
                        if self
                            .foil
                            .tab(ui, Surface::ModeTab, title, mode == choice, sense)
                            .clicked()
                        {
                            mode = choice;
                        }
                    }
                }
                ui.add_space(6.);
                if self.review.view.mode == Mode::Compare
                    || (!compact && self.review.view.gutter.is_some())
                {
                    let (r, _) = ui.allocate_exact_size(vec2(1., 18.), Sense::hover());
                    ui.painter()
                        .vline(r.center().x, r.y_range(), Stroke::new(1., BORDER));
                    ui.add_space(6.);
                }
                if !compact && can_step {
                    for (back, icon, name, key) in [
                        (false, Icon::ArrowDown, "Next change", keys::NEXT_CHANGE),
                        (
                            true,
                            Icon::ArrowUp,
                            "Previous change",
                            keys::PREVIOUS_CHANGE,
                        ),
                    ] {
                        if self
                            .icons
                            .button(ui, icon, "", false)
                            .on_hover_text(hint(ui, name, key))
                            .clicked()
                        {
                            step = Some(back);
                        }
                    }
                }
                if self.review.view.mode == Mode::Compare
                    && let Some(Ok(Document::Text(t))) = &self.review.doc
                {
                    if !tight
                        && t.book.is_none()
                        && comparing
                        && self
                            .icons
                            .button(ui, Icon::ChevronsDownUp, "", self.review.view.collapse)
                            .on_hover_text(hint(ui, "Collapse unchanged lines", keys::CONTEXT))
                            .clicked()
                    {
                        self.review.view.toggle_context(t);
                    }
                    for (split, title) in [(true, "Split"), (false, "Unified")] {
                        if self
                            .icons
                            .button(
                                ui,
                                if split { Icon::Columns2 } else { Icon::Rows2 },
                                if compact { "" } else { title },
                                self.review.view.split == split,
                            )
                            .on_hover_text(title)
                            .clicked()
                            && self.review.view.split != split
                        {
                            self.review.view.change_split(t, split);
                        }
                    }
                }
                if !tight
                    && let Some((icon, title, format, language)) =
                        viewer::alternative(info.0, detected, options)
                    && self
                        .icons
                        .button(ui, icon, "", false)
                        .on_hover_text(title)
                        .clicked()
                {
                    options.format = format;
                    options.language = language;
                }
                if !tight
                    && detected.is_text()
                    && options.language.unwrap_or(info.0.language)
                        == crate::language::Language::JSON
                {
                    let formatted = detected == Format::JsonFormatted;
                    if self
                        .icons
                        .button(ui, Icon::ListTree, "", formatted)
                        .on_hover_text(if formatted {
                            "Show original JSON"
                        } else {
                            "Format JSON with Oxc"
                        })
                        .clicked()
                    {
                        options.format = if formatted {
                            Format::Text
                        } else {
                            Format::JsonFormatted
                        };
                        options.language = Some(crate::language::Language::JSON);
                    }
                }
                if detected.is_text() || detected == Format::Hex {
                    if self.review.view.mode == Mode::Compare {
                        ui.add_space(6.);
                    }
                    if detected.is_text() && !tight {
                        toggle_ignore =
                            viewer::whitespace(ui, &self.icons, &mut self.review.view, comparing);
                    }
                    if detected.is_text()
                        && self
                            .icons
                            .button(ui, Icon::TextWrap, "", self.review.view.wrap)
                            .on_hover_text(hint(ui, "Wrap lines", keys::WRAP))
                            .clicked()
                    {
                        self.review.view.wrap = !self.review.view.wrap;
                    }
                    if self
                        .icons
                        .button(ui, Icon::Map, "", self.review.view.minimap)
                        .on_hover_text("Toggle minimap")
                        .clicked()
                    {
                        self.review.view.minimap = !self.review.view.minimap;
                    }
                }
                if let Some(Ok(Document::Images(pics))) = &self.review.doc
                    && pics.pics.iter().all(Option::is_some)
                {
                    if button(ui, "Wipe", self.review.view.wipe).clicked() {
                        self.review.view.wipe = true;
                    }
                    if button(ui, "Side by side", !self.review.view.wipe).clicked() {
                        self.review.view.wipe = false;
                    }
                }
                if !links.is_empty() {
                    ui.add_space(6.);
                    ui.menu_button(label(format!("Moves {}", links.len()), ACCENT), |ui| {
                        let width = links.iter().map(|l| l.path.len()).max().unwrap_or(0) as f32
                            * 7.
                            + 220.;
                        ui.set_width(
                            width
                                .clamp(290., 620.)
                                .min(ui.ctx().content_rect().width() - 24.),
                        );
                        ScrollArea::vertical().max_height(420.).show_rows(
                            ui,
                            25.,
                            links.len(),
                            |ui, range| {
                                for link in &links[range] {
                                    let title = link.label();
                                    if ui
                                        .add(
                                            Button::new(&title)
                                                .min_size(vec2(ui.available_width(), 25.))
                                                .truncate(),
                                        )
                                        .on_hover_text(title)
                                        .clicked()
                                    {
                                        follow = Some(link.clone());
                                        ui.close();
                                    }
                                }
                            },
                        );
                    });
                    ui.add_space(6.);
                }
                let tight = tight && ui.available_width() < 360.;
                let space = if detected.has_encoding() {
                    if tight { 198. } else { 282. }
                } else if tight {
                    90.
                } else {
                    136.
                };
                let menus = ui.available_width() > space + 70.;
                let reserve = if menus {
                    space
                } else if detected.has_encoding() {
                    118.
                } else {
                    66.
                };
                if ui.available_width() > 25. {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add_space(7.);
                        if !hit.disk && ui.available_width() > reserve + 122. {
                            history = self
                                .icons
                                .button(ui, Icon::RotateCcwClock, "", false)
                                .on_hover_text(hint(ui, "File history", keys::FILE_HISTORY))
                                .clicked();
                        }
                        let width = (ui.available_width() - reserve - 12.).max(0.);
                        if width > 28. {
                            let copied = ui
                                .allocate_ui_with_layout(
                                    vec2(width, 27.),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_width(width);
                                        ui.add(
                                            Label::new(
                                                RichText::new(short(&p, (width / 7.8) as usize))
                                                    .size(13.5),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        )
                                    },
                                )
                                .inner
                                .on_hover_ui(|ui| {
                                    ui.label(&p);
                                    if !submodule && let Some(sizes) = info.0.description() {
                                        ui.label(sizes);
                                    }
                                    ui.weak("Click to copy path");
                                    if matches!(&self.review.doc,Some(Ok(Document::Text(t))) if t.editable){
                                        ui.label("Type at the working caret to edit · Auto-save · Ctrl+Z to undo");
                                    }
                                });
                            if let Some(saved)=self.edits.saved {
                                let wait=Duration::from_millis(1450).saturating_sub(saved.elapsed());
                                if !wait.is_zero() && copied.rect.width()+54. < width {
                                    ui.painter().text(copied.rect.right_center()+vec2(12.,0.),
                                        Align2::LEFT_CENTER,"Saved",FontId::proportional(12.),PLUS);
                                    ui.ctx().request_repaint_after(wait);
                                }
                            }
                            if copied.clicked() {
                                ui.ctx().copy_text(path.clone());
                            }
                        }
                        ui.add_space(10.);
                        ui.spacing_mut().item_spacing.x = 6.;
                        toggle = Some(viewer::menus(
                            ui,
                            &self.icons,
                            &mut options,
                            info,
                            tight,
                            !menus,
                        ));
                    });
                }
            },
        );
        self.viewer_button = toggle.as_ref().map_or(Rect::NOTHING, |r| r.rect);
        if toggle.is_some_and(|r| r.clicked()) {
            if self.dialog == Some(Dialog::Viewer) {
                self.close();
            } else {
                self.dialog(Dialog::Viewer);
            }
        }
        if let Some(back) = step {
            self.step_change(back);
        }
        if history {
            self.file_history(hit.path.clone(), self.review.view.mode == Mode::Previous);
        }
        if let Some(link) = follow {
            let line = link.there.start;
            self.follow(link, line);
            return;
        }
        if mode != self.review.view.mode {
            self.preferred_mode = mode;
            self.change_mode(mode);
        }
        if options != self.review.view.options {
            self.interpret(options);
        }
        if viewer::file_info(ui, &self.review, detected) || toggle_ignore {
            self.toggle_ignore_space();
        }
        if self.review.view.find.open
            && let Some(Ok(Document::Text(t))) = &self.review.doc
        {
            let split = self.review.view.split && self.review.view.mode == Mode::Compare;
            self.review
                .view
                .find
                .bar(ui, &self.icons, &mut self.jobs, t, split);
        }
        if let Some(Ok(Document::Text(t))) = &self.review.doc
            && let Some(book) = &t.book
            && let Some(page) = self.review.view.find.destination()
            && !self.loading
        {
            self.load(Some((book.clone(), page)));
        }
        match &mut self.review.doc {
            Some(Ok(Document::Text(t))) => {
                let was_hovering = self.review.view.hover.as_ref().is_some_and(|h| h.requested);
                if let Some((pos, target)) = self.review.view.show(
                    ui,
                    t,
                    &hit,
                    self.review.s.as_deref(),
                    if hit.disk {
                        &[]
                    } else {
                        viewer::links(&self.review.moves, &hit.path, detected)
                    },
                    self.dialog.is_none() && !self.transfer.modal(),
                ) {
                    self.navigate_symbol(ui.ctx(), pos, target);
                } else {
                    if was_hovering && !self.review.view.hover.as_ref().is_some_and(|h| h.requested)
                    {
                        self.jobs.cancel_hover();
                    }
                    if let Some(hover) = &mut self.review.view.hover
                        && !hover.requested
                        && !self.loading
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
            Some(Ok(Document::Json(explorer))) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                let source = explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                if let Some(location) = explorer.take_location(source.is_some()) {
                    self.review.json = Some(Arc::new(location));
                }
                if let Some((line, column, base)) = source {
                    self.open(
                        Hit {
                            line: Some(line),
                            column,
                            disk: hit.disk,
                            ..Hit::file(hit.path)
                        },
                        if base {
                            Mode::Previous
                        } else {
                            self.review.view.mode
                        },
                    );
                    return;
                }
            }
            Some(Ok(Document::Images(pics))) => {
                let page = pics.pdf.as_ref().and_then(|pdf| {
                    viewer::pdf_controls(ui, &self.icons, pdf, self.dialog.is_none(), self.loading)
                });
                images(
                    ui,
                    pics,
                    &mut self.review.view,
                    &mut self.jobs.svg,
                    &mut self.vectors,
                    &self.icons,
                );
                if let Some(page) = page {
                    self.review.block = page;
                    self.load(None);
                }
            }
            other => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    match other {
                        None => {
                            ui.spinner();
                        }
                        Some(Err(e)) => {
                            ui.label(label(e.as_str(), MINUS));
                        }
                        _ => {}
                    }
                });
            }
        }
        if let Some((action, side, line)) = self.review.view.line_action.take() {
            match action {
                crate::text_menu::Action::Origin => self.line_origin(side, line),
                crate::text_menu::Action::Explore => self.explore_json(),
                _ => self.copy_patch(ui.ctx(), hit.path.clone(), Some((side, line))),
            }
        }
        if let Some((link, line)) = self.review.view.follow.take() {
            self.follow(link, line);
            return;
        }
        if let Some(s) = self.review.view.copying.take()
            && let Some(Ok(Document::Text(t))) = &self.review.doc
        {
            self.transfer.start(
                ui.ctx(),
                t.clone(),
                s,
                self.review.view.split && self.review.view.mode == Mode::Compare,
            );
        }
        let turn = std::mem::take(&mut self.review.view.turn);
        if !self.loading
            && let Some(target) = self.review.view.paging.target
            && let Some(Ok(Document::Text(t))) = &self.review.doc
            && let Some(book) = &t.book
        {
            if target.page == t.page {
                self.review.view.paging.landing = Some(target.position);
                self.review.view.paging.target = None;
                ui.ctx().request_repaint();
            } else {
                self.load(Some((book.clone(), target.page)));
            }
        } else if turn != 0
            && !self.loading
            && let Some(Ok(Document::Text(t))) = &self.review.doc
            && let Some(book) = &t.book
            && let Ok((count, _)) = book.count()
        {
            let page = match turn {
                -2 => 0,
                2 => usize::MAX,
                _ => t.page.saturating_add_signed(turn as isize),
            };
            if page != t.page && (page < count || turn == 2) {
                self.from_bottom = matches!(turn, -1 | 2);
                self.load(Some((book.clone(), page)));
            } else {
                self.review.view.landing = None;
            }
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let lookup = self
            .lookup
            .as_ref()
            .filter(|n| n.message.is_some() || n.since.elapsed() >= Duration::from_millis(140));
        let indexing = match &self.review.doc {
            Some(Ok(Document::Text(t))) => t.book.as_ref().map(|b| b.count()),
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
        let message = self.edits.error.as_deref().unwrap_or(&self.problem);
        let error = !message.is_empty() && !self.failed_comparison();
        if !error
            && !self.transfer.busy()
            && lookup.is_none()
            && indexing.is_none()
            && progress.is_none()
        {
            return;
        }

        Panel::bottom("status")
            .exact_size(28.)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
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
                        if let Some(message) = &note.message {
                            ui.add(Label::new(label(message, DIM)).truncate())
                                .on_hover_text(message);
                        } else {
                            ui.add(Spinner::new().size(12.));
                            ui.label(label(
                                format!("Finding {}   ·   Esc to cancel", short(&note.word, 24)),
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
        edit::order(&mut raw.events, &mut self.pending_input);
        // Feed wheel notches directly to scroll areas, bypassing egui's
        // exponential smoothing. Leave zoom and pixel-precise input intact.
        raw.events.retain(|e| {
            let eframe::egui::Event::MouseWheel {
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
        if let Some(note) = &self.lookup
            && note.message.is_some()
        {
            let remaining = Duration::from_secs(3).saturating_sub(note.since.elapsed());
            if remaining.is_zero() {
                self.lookup = None;
            } else {
                ctx.request_repaint_after(remaining);
            }
        }
        self.shortcuts(&ctx);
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
        if !self.sidebar_hidden && !self.review.location.empty() {
            Panel::left("sidebar")
                .default_size(314.)
                .size_range(220.0..=560.)
                .frame(Frame::new().fill(PANEL))
                .show(ui, |ui| self.sidebar(ui));
        }
        self.status(ui);
        CentralPanel::no_frame()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| self.viewer(ui));
        if self.transfer.modal() {
            self.transfer.show(&ctx);
        } else if let Some(d) = self.dialog {
            self.modal(&ctx, d);
        }
    }
}
