mod archive;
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
mod status;
pub use scopes::remembered;
mod viewer;
mod visit;
use crate::icons::Icon;
use crate::icons::Icons;
use crate::{
    desktop::Desktop,
    document::{Bookmark, Document, Jump, Mode, Page, extension},
    git::{Compare, Local, Snapshot, Stats, Worktree},
    jobs::{Event, Folder, Jobs, Query},
    keys::{self, ListKeys},
    pages::{ENCODINGS, FileInfo, Format, Options},
    paint::{Foil, Surface},
    revisions::Pick,
    scope::Location,
    search::{Hit, Origin},
    selection::SelectionKind,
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

fn hint(ui: &Ui, action: &str, shortcut: KeyboardShortcut) -> String {
    format!("{action}   {}", ui.ctx().format_shortcut(&shortcut))
}

// Even a menu that fits in points can be taller than a zoomed window.
// Each opening starts at the top. Leave the last shortcut clear of the scrollbar.
fn menu_at<T>(anchor: &Response, width: f32, contents: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    Popup::menu(anchor)
        .show(|ui| {
            let height = (ui.ctx().content_rect().bottom() - anchor.rect.bottom() - 18.).max(60.);
            ui.set_width(width + 5.);
            let mut scroll = ScrollArea::vertical().max_height(height);
            if anchor.clicked() {
                scroll = scroll.vertical_scroll_offset(0.);
            }
            scroll
                .show(ui, |ui| {
                    ui.set_width(width);
                    contents(ui)
                })
                .inner
        })
        .map(|r| r.inner)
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
    // Register the picker as a popup so tooltips from the toolbar can't
    // cover its contents. Keep the anchors directly clickable.
    let align = if right {
        RectAlign::BOTTOM_END
    } else {
        RectAlign::BOTTOM_START
    };
    Popup::new(id, ctx.clone(), anchor, LayerId::background())
        .align(align)
        .align_alternatives(&[])
        .gap(3.)
        .frame(picker_frame(12))
        .show(|ui| {
            if ui.is_sizing_pass() {
                ui.ctx().request_discard("Place picker");
            }
            ui.set_width(width);
            draw(ui)
        })
        .expect("always open with a fixed anchor")
}

// An outside button (including a recovery action) can open a picker.
// Its press and release may both arrive in the opening frame.
fn dismiss_picker(ctx: &Context, opening: bool, anchor: Rect, menu: &Response) -> bool {
    ctx.input(|i| {
        i.key_pressed(Key::Escape)
            || !opening
                && i.pointer.any_pressed()
                && i.pointer.hover_pos().is_some_and(|p| {
                    !anchor.expand(4.).contains(p) && !menu.rect.expand(4.).contains(p)
                })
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

// Consume all repeats delivered in this frame, including a final arrow
// immediately before Enter. Keep the action inside the open picker.
fn list_step(ui: &Ui, page: usize) -> isize {
    ui.input_mut(|input| {
        let mut step = 0;
        input.events.retain(|e| {
            let Some((key, Modifiers::NONE, _)) = keys::press(e) else {
                return true;
            };
            step += match key {
                Key::ArrowUp => -1,
                Key::ArrowDown => 1,
                Key::PageUp => -(page.max(1) as isize),
                Key::PageDown => page.max(1) as isize,
                _ => return true,
            };
            false
        });
        step
    })
}

// Use the full available height in the first frame. Otherwise egui starts
// from the previous popup size and grows the list a few rows per frame.
fn picker_scroll(ui: &mut Ui, height: f32, row: f32, reveal: Option<usize>) -> ScrollArea {
    ui.spacing_mut().item_spacing.y = 0.;
    let height = (height / row).floor() * row;
    row_list(ui, "results", row, height, reveal)
        .min_scrolled_height(height)
        .max_height(height)
        .animated(false)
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
    let height = height.min(count as f32 * row);
    picker_scroll(ui, height, row, (reset || step != 0).then_some(*chosen))
}

enum Focus {
    File(Hit, Option<Jump>),
    Source(crate::remote::Source),
}

#[derive(Clone, Copy, PartialEq)]
enum Route {
    File,
    Lookup,
    // Number of rows left before a file that dropped out of Changes.
    Gap(usize),
}

#[derive(Clone, PartialEq)]
struct Visit {
    hit: Hit,
    route: Route,
    bookmark: Option<Arc<Bookmark>>,
    archive: archive::Place,
    // Preserve fractional offsets and removed lines, which have no target line number.
    viewport: Option<(crate::wrap::Anchor, Option<usize>)>,
    caret: crate::track::Caret,
    context: Option<crate::track::LineContext>,
    mode: Mode,
    split: bool,
    options: Options,
    block: usize,
}

enum Lookup {
    Definition(String),
    Step(isize),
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
    notice: Option<(Instant, status::Notice)>,
    transfer: crate::transfer::Transfer,
    viewer_button: Rect,
    lookup: Option<(Instant, Lookup)>,
    progress: BTreeMap<String, (Instant, String)>,
    wheel: Vec2,
    loading: Option<Loading>,
    dialog: Option<Dialog>,
    focus: bool,
    query: String,
    hits: Vec<Hit>,
    disk_names: crate::search::paths::DiskNames,
    checkouts: crate::git::Checkouts,
    project_branches: Option<crate::git::ProjectBranches>,
    outline: crate::lsp::Outline,
    chosen: usize,
    picker_keys: ListKeys,
    hover_rows: bool,
    parked: Option<Pos2>,
    searching: bool,
    search_error: String,
    scopes: scopes::Scopes,
    server: server::Server,
    destination: checkout::Picker,
    forgotten: Option<scopes::Scope>,
    scope_button: Rect,
    scope_pending: Option<Location>,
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
            scope_pending: Some(location.clone()),
            review: Review::new(location),
            recent: Default::default(),
            edits: Default::default(),
            pending_input: vec![],
            queued_changes: 0,
            log: Default::default(),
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
            notice: None,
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
            project_branches: None,
            outline: Default::default(),
            chosen: 0,
            picker_keys: ListKeys::default(),
            hover_rows: false,
            parked: None,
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
            if self.review.disk()
                && let Some(Document::Json(explorer)) = &mut self.review.doc
            {
                explorer.refresh_schema(|p| changes.touches(&root.join(crate::files::relative(p))));
            }
            self.jobs.changed(root.into(), changes);
        }
    }
    fn refresh(&mut self) {
        self.notice = None;
        if self.review.disk() {
            self.sources_changed(crate::watch::Changes::All);
        }
        if matches!(self.review.location, Location::Checkout { .. }) {
            self.review.tracking.refresh();
        }
        self.scan(None);
    }
    fn scan(&mut self, preview: Option<crate::remote::Preview>) {
        // Refresh the disk immediately. Even with All files open, an
        // explicit refresh should retry a failed comparison as well.
        if self.review.disk_list() {
            self.filter();
        }
        if self.review.disk() {
            self.load(None);
        }
        if self.review.search.disk {
            self.review.search.changed();
        }
        self.busy = !self.review.location.folder();
        if !self.busy {
            self.jobs.stop_scan();
            return;
        }
        let r = &mut self.review;
        let mut previous = r.s.clone();
        if r.location.preview() {
            if !r.preview_complete() {
                previous = None;
            }
        } else {
            r.tracking.resume();
        }
        self.jobs.scan(r.location.clone(), previous, preview);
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
        self.project_branches = None;
        self.server.clear();
        self.destination = Default::default();
        self.outline = Default::default();
        self.dialog = None;
        self.tree_nav = Default::default();
        self.lookup = None;
        self.notice = None;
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
            Dialog::Scopes => self.load_projects(),
            Dialog::Server => self.begin_server(),
            Dialog::Trees => {
                self.searching = true;
                if let Some(root) = self.review.location.root() {
                    self.jobs.worktrees(root.into());
                }
            }
            Dialog::Line | Dialog::Symbols => {
                self.go_base = self.review.active_base();
                if d == Dialog::Symbols {
                    self.load_outline();
                } else if let Some(Document::Text(t)) = &self.review.doc
                    && !t.book.as_ref().is_some_and(|b| b.hex)
                    && let Some((_, line, column)) = self.review.view.source_position(t)
                {
                    self.query = format!("{}:{}", line + 1, column + 1);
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
                        Ok(Some(location)) => self.switch(ctx, location, Switch::Recent),
                        Ok(None) => self.focus = true,
                        Err(e) if self.dialog.is_some() => {
                            self.search_error = e;
                            self.focus = true;
                        }
                        Err(e) => self.warn(e),
                    }
                }
                Event::Log(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(commits) => {
                            self.log.loaded(commits, &self.query, &mut self.chosen);
                            self.focus |= self.chosen != 0;
                        }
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
                    self.review.location = location;
                    if let Some(Dialog::Revisions(pick)) = self.dialog {
                        self.load_revisions(pick);
                    }
                }
                Event::DiskWatch(id, error)
                    if id == self.jobs.filter_id.load(Ordering::Relaxed) =>
                {
                    self.review.disk_warning = error;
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
                    if self.review.location.preview() {
                        self.review.tracking.next = None;
                    }
                    self.apply_snapshot(ctx, s, changes, tree_changed);
                }
                Event::Moves(snapshot, links)
                    if self
                        .review
                        .s
                        .as_ref()
                        .is_some_and(|s| snapshot.ptr_eq(&Arc::downgrade(s))) =>
                {
                    self.review.moves = Some(links);
                }
                Event::Marks(id, check) if id == self.jobs.generation() => {
                    if self.review.marks.checked(check) && self.review.filter.hides_reviewed() {
                        self.filter();
                    }
                }
                Event::Stats(id, stats) if id == self.jobs.generation() => {
                    let reorder = self.review.filter.order == tree::Order::Size
                        && *self.review.stats != stats;
                    self.review.stats = Arc::new(stats);
                    if reorder {
                        if self.review.filter.all {
                            self.review.change_order = Default::default();
                        } else {
                            self.filter();
                        }
                    }
                }
                Event::Error(id, msg) if id == self.jobs.generation() => self.warn(msg),
                Event::Current(id) if id == self.jobs.generation() => self.preview_ready(),
                Event::Done(id, issue) if id == self.jobs.generation() => {
                    if matches!(issue, Some((crate::jobs::Issue::Git, _)))
                        && self.review.s.is_none()
                        && !self.review.filter.all
                        && self.review.comparison().is_some_and(Compare::live)
                    {
                        self.show_all(true);
                    }
                    self.review.issue = issue;
                    self.busy = false;
                    if self.review.location.preview() {
                        self.review.tracking.defer();
                    }
                }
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
                Event::File(id, mut doc, remap, jump, archives, bookmark)
                    if id == self.jobs.file =>
                {
                    // A live refresh may have started before the last move.
                    if bookmark != self.review.bookmark {
                        doc.restore(jump, self.review.bookmark.as_deref());
                    }
                    self.review.archive.follow(&archives);
                    self.review.archives = archives;
                    self.loaded(ctx, doc, remap.map(|m| *m), jump);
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
                Event::ProjectBranches(id, names)
                    if id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    self.project_branches = Some(names);
                    self.picker_keys.reveal = !self.query.is_empty();
                }
                Event::Worktrees(id, result) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.searching = false;
                    match result {
                        Ok(list) => {
                            self.checkouts = list;
                            self.picker_keys.reveal = true;
                        }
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
        if let Some(action) = viewer::file_notes(ui, &self.review, detected) {
            if let commands::Action::Working(layer) = action {
                self.review_layer(ui.ctx(), layer, &hit.path);
                return;
            }
            self.run(ui.ctx(), action);
        }
        if self.review.view.find.open
            && let Some(Document::Text(t)) = &self.review.doc
        {
            let split = self.review.view.split && self.review.view.mode == Mode::Compare;
            let view = &mut self.review.view;
            view.find
                .bar(ui, &self.icons, &self.jobs, t, split, view.top());
        }
        if let Some(page) = self.review.view.find.destination() {
            if let Some(Document::Text(t)) = &self.review.doc
                && let Some(book) = &t.book
                && match self.loading {
                    None => true,
                    Some(Loading::Match(p)) => p != page,
                    Some(Loading::File | Loading::Page) => false,
                }
            {
                self.load(Some(Page::Text(book.clone(), page)));
                self.loading = Some(Loading::Match(page));
            }
        } else {
            self.review.remember_find();
        }
        let names = self
            .review
            .location
            .file_labels(Some(&hit), self.review.s.as_deref());
        let mut field = None;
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
                    viewer::links(
                        self.review
                            .moves
                            .as_ref()
                            .filter(|_| t.file_info.source_lines()),
                        &hit,
                        detected,
                    ),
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
                        TextAction::CopyPath(path) => self.copy_path(ui.ctx(), path),
                        TextAction::Edit(event) => {
                            // Apply the menu command after it closes but
                            // before any further keys from the same frame.
                            self.pending_input.insert(0, event);
                            ui.ctx().request_repaint();
                        }
                        TextAction::Origin(side, line) => self.line_origin(side, line),
                        TextAction::CopyHunk(side, line) => {
                            self.copy_patch(ui.ctx(), hit.path.clone(), Some((side, line)))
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
                        && (matches!(hover.target, HoverTarget::Field(..))
                            || hit.disk
                            || self.review.s.as_ref().is_some_and(|s| s.right.is_none()))
                    {
                        let wait = Duration::from_millis(250).saturating_sub(hover.since.elapsed());
                        if wait.is_zero() {
                            hover.requested = true;
                            match &hover.target {
                                HoverTarget::Symbol(pos) => {
                                    if let Some(root) = self.review.location.root() {
                                        self.jobs.hover(root.into(), pos.clone());
                                    }
                                }
                                HoverTarget::Field(side, line, column) => {
                                    field =
                                        Some(hover.schema.hover(t.clone(), *side, *line, *column));
                                }
                            }
                        } else {
                            ui.ctx().request_repaint_after(wait);
                        }
                    }
                }
            }
            Some(Document::Archive(dir)) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                if let Some(name) =
                    self.review
                        .archive
                        .show(ui, dir, &self.icons, &self.foil, active)
                {
                    self.visit_member(Some(name), self.review.archive.path.len(), Jump::Start);
                    return;
                }
            }
            Some(Document::Table(table)) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                let open = table.show(ui, &self.icons, &mut self.transfer, active);
                if let Some(location) = table.take_location() {
                    self.review.bookmark = Some(Arc::new(Bookmark::Table(location)));
                }
                if let Some(format) = open {
                    self.interpret(Options {
                        format,
                        language: None,
                        ..self.review.view.options
                    });
                }
            }
            Some(Document::Json(explorer)) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                field = explorer.schema_request();
                if let Some(location) = explorer.take_location() {
                    self.review.bookmark = Some(Arc::new(Bookmark::Json(location)));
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
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        self.review.doc = Some(Document::Error(error));
                        ui.ctx().request_repaint();
                        return;
                    }
                };
                if let crate::document::Media::Video(player) = &pics.media {
                    self.review.block = player.position();
                } else if let (Some(page), Some(pdf)) = (page, pics.pdf()) {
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
            Some(Document::Error(_)) => {
                ui.vertical_centered(|ui| self.file_error(ui));
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.spinner();
                });
            }
        }
        if let Some(mut request) = field
            && let Some(files) = self.review.files(hit.disk)
        {
            request.archive = self.review.archives.last().map(Arc::downgrade);
            self.jobs
                .schema(files, &hit, self.review.archive.name(), request);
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
    let mut known = 0;
    for c in s.changes.keys().filter_map(|path| stats.get(path)) {
        counts.plus += c.plus;
        counts.minus += c.minus;
        known += 1;
    }
    let mut text = line_summary(s.changes.len(), known, counts);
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
        use eframe::egui::Event::*;
        // A delayed Enter belongs to the last interaction. Continuing to
        // use the picker (even selecting its query) cancels that open.
        let action = edit::order(&mut raw.events, &mut self.pending_input);
        if action {
            self.picker_keys.enter = false;
            self.tree_nav.cancel_open();
            if raw.events.iter().any(|e| keys::matches(e, keys::ESCAPE)) {
                self.queued_changes = 0;
            }
            // Keep a parked pointer from obscuring keyboard results.
            self.hover_rows = false;
        }
        // Feed wheel movement directly to the reader. A repeated X11
        // modifier report would make egui schedule two more frames per notch.
        let mut held = ctx.input(|i| i.modifiers);
        raw.events.retain(|e| {
            match e {
                ModifiersChanged(m) => return std::mem::replace(&mut held, *m) != *m,
                WindowFocused(false) => held = Modifiers::default(),
                PointerMoved(_) | PointerButton { .. } | PointerGone => {
                    self.parked = None;
                    self.hover_rows = !matches!(e, PointerGone);
                }
                MouseWheel { .. } => self.hover_rows = true,
                _ => {}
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
        // A popup can close under a stationary mouse. Suppress egui's
        // tooltips too, until a real pointer event. Wheel input has no
        // position of its own, so restore the pointer before scrolling.
        if self.hover_rows {
            if let Some(pos) = self.parked.take() {
                raw.events.push(PointerMoved(pos));
            }
        } else if action
            && let Some(pos) =
                ctx.input(|i| i.pointer.hover_pos().filter(|_| !i.pointer.any_down()))
        {
            self.parked = Some(pos);
            raw.events.push(PointerGone);
        }
    }
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.pending_input.is_empty() {
            ctx.request_repaint();
        }
        let wheel = std::mem::take(&mut self.wheel);
        if wheel != Vec2::ZERO {
            ctx.input_mut(|input| input.smooth_scroll_delta = wheel);
        }
        // Interpret keystrokes against what the user saw, before accepting
        // a queued reload that may have moved the selection.
        self.edit_input(&ctx);
        self.receive(&ctx);
        if self.review.filter.all && self.follows_changes() {
            self.review.prepare_changes(&ctx);
        }
        if self.queued_changes != 0 && self.loading.is_none() && !self.review.filtering_changes() {
            let count = std::mem::take(&mut self.queued_changes);
            self.step_changes(count);
        }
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
            self.open_folder(Folder::Open(path));
        }
        self.transfer.receive(&ctx);
        self.shortcuts(&ctx);
        self.check_server(&ctx);
        // The modal supplies its own backdrop. Keep a tooltip that was
        // open before a keyboard shortcut from floating over the dialog.
        if self.transfer.modal()
            || !matches!(
                self.dialog,
                None | Some(Dialog::Viewer | Dialog::Scopes | Dialog::Revisions(_))
            )
        {
            ui.disable();
            ui.set_opacity(1.);
        }
        self.status(ui);
        let welcome = self.review.location.empty();
        if welcome {
            if self.dialog.is_none() {
                self.dialog(Dialog::Scopes);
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
            if !self.sidebar_hidden {
                Panel::left("sidebar")
                    .default_size(314.)
                    .size_range(220.0..=(ui.available_width() * 0.5).clamp(220., 560.))
                    .frame(Frame::new().fill(PANEL))
                    .show(ui, |ui| self.sidebar(ui));
            }
        }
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

        // Text and images apply the wheel before drawing. An egui scroll
        // area consumes it after layout. Show its new offset now and
        // let egui hit-test the newly positioned widgets on the next pass.
        if wheel != Vec2::ZERO && ctx.input(|i| i.smooth_scroll_delta != wheel) {
            ctx.request_discard("Scrolled");
            ctx.request_repaint();
        }
    }
}
