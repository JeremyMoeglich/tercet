mod archive;
mod checkout;
mod chooser;
mod commands;
mod edit;
mod events;
mod file_list;
mod loading;
mod location;
mod log;
mod navigation;
mod picker;
mod places;
mod results;
mod review;
mod server;
mod session;
mod sidebar;
mod status;
mod uses;
pub use places::remembered;
mod viewer;
mod visit;
mod windows;
use crate::icons::Icon;
use crate::icons::Icons;
use crate::{
    desktop::Desktop,
    document::{Bookmark, Document, Jump, Mode, Page},
    format::{ENCODINGS, Format, Options},
    git::{Compare, Local, Snapshot, Stats, Worktree},
    jobs::{Event, Folder, Jobs, Query},
    keys::{self, ListKeys},
    location::Location,
    paint::{Foil, Surface},
    preferences::{Preferences, SIDEBAR},
    revisions::Pick,
    search::{Hit, Origin},
    selection::SelectionKind,
    theme::*,
    tree::{self, Tree},
    view::*,
    words::Words,
};
use eframe::egui::{Frame, *};
use places::{Name, Switch};
use review::Next;
use session::{Recent, Session};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
pub use windows::{Held, Start};

// Whether something has taken long enough to say so. Otherwise look again
// once it has.
fn overdue(ctx: &Context, since: Instant, ms: u64) -> bool {
    let left = Duration::from_millis(ms).saturating_sub(since.elapsed());
    if !left.is_zero() {
        ctx.request_repaint_after(left);
    }
    left.is_zero()
}

fn hint(ui: &Ui, action: &str, shortcut: KeyboardShortcut) -> String {
    format!("{action}   {}", ui.ctx().format_shortcut(&shortcut))
}

// Even a menu that fits in points can be taller than a zoomed window.
// Each opening starts at the top. Leave the last shortcut clear of the scrollbar.
// Without a minimum, egui keeps a menu that got longer at its previous size.
fn menu_at<T>(anchor: &Response, width: f32, contents: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    Popup::menu(anchor)
        .show(|ui| {
            let height = (ui.ctx().content_rect().bottom() - anchor.rect.bottom() - 18.).max(60.);
            let width = picker_width(ui.ctx(), width);
            ui.set_width(width + 5.);
            let mut scroll = ScrollArea::vertical()
                .min_scrolled_height(height)
                .max_height(height);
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
    // Of a name, from a language server or the text.
    Uses,
    Definition(Origin),
    Revisions(Pick),
    Trees,
    Checkout,
    Places,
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
            ui.set_width(picker_width(ctx, width));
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

// The query has the focus unless the reader moved on to a control beside it.
// The arrows lead back from there. An open menu takes them itself.
fn picker_step(ui: &Ui, query: Id, page: usize) -> isize {
    if Popup::is_any_open(ui.ctx()) {
        return 0;
    }
    let step = list_step(ui, page);
    // Tab passes through no focus at all on its way around.
    let tab = ui.input(|i| i.key_pressed(Key::Tab));
    let layer = ui.layer_id();
    let behind = (ui.memory(|m| m.focused()))
        .and_then(|id| ui.ctx().read_response(id))
        .is_some_and(|r| r.layer_id != layer);
    let back = ui.memory_mut(|m| {
        if tab {
            // It must not go on to the window behind a picker.
            m.set_modal_layer(layer);
        }
        let focused = m.focused();
        let back = focused.is_none() && !tab || behind || step != 0 && focused != Some(query);
        if back {
            m.request_focus(query);
            // Or egui moves on from there in the same frame.
            m.move_focus(FocusDirection::None);
        }
        back
    });
    if tab || back {
        // What gains or loses the focus is already painted.
        ui.ctx().request_repaint();
    }
    step
}

// Enter on a button or in a menu is meant for that alone, even if its click
// has already returned the focus to the query.
fn picker_enter(ui: &Ui, query: Id) -> bool {
    let free = ui.memory(|m| match m.focused() {
        Some(id) => id == query && m.had_focus_last_frame(query),
        None => true,
    });
    free && !Popup::is_any_open(ui.ctx()) && ui.input(keys::enter)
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

// Keep the beginning. A sentence says less from the middle on.
fn cut(ui: &Ui, text: &str, width: f32, size: f32, color: Color32) -> Arc<Galley> {
    let font = FontId::proportional(size);
    let mut job = text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = text::TextWrapping::truncate_at_width(width.max(0.));
    ui.painter().layout_job(job)
}

// The rows of a picker follow the query. Tab goes on to its controls.
fn picker_row(ui: &mut Ui, height: f32) -> (Rect, Response) {
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::CLICK)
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

// What the open picker holds. Closing it drops everything at once, together
// with whatever it was still waiting for.
#[derive(Default)]
struct Picker {
    list: results::List,
    keys: ListKeys,
    focus: bool,
    // Open the list around the chosen row.
    center: bool,
    searching: bool,
    // The results listed are the best ones so far.
    growing: bool,
    // The last query had no results. Keep saying so while the next one runs.
    unmatched: bool,
    error: String,
    // What happened to this window while the reader was away.
    news: String,
    // Which side of a comparison a line or symbol is on.
    base: bool,
    listing: Arc<crate::search::paths::Listing>,
    outline: crate::lsp::Outline,
    checkouts: crate::git::Checkouts,
    branches: Option<crate::git::ProjectBranches>,
    entered: places::Entered,
    log: log::Log,
    revisions: picker::Picker,
    server: server::Server,
    destination: checkout::Picker,
}

enum Focus {
    File(Box<Hit>, Option<Jump>),
    Position(crate::claim::Position),
    Source(crate::remote::Source),
    // The same place in another version, which replaces this text as if the
    // file had changed.
    Reading(Box<Visit>, Option<Arc<crate::document::Text>>),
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
    // The function or type around it, for the list of visits.
    within: String,
    // Preserve fractional offsets and removed lines, which have no target line number.
    viewport: Option<(crate::wrap::Anchor, Option<usize>)>,
    caret: crate::track::Caret,
    context: Option<crate::track::LineContext>,
    mode: Mode,
    split: bool,
    options: Options,
    block: usize,
}

// Something the reader is waiting for without a picker.
enum Lookup {
    Place,
    // A place that another window has.
    Handover(Box<windows::Handover>),
    Definition(String),
    // A possible path and what to do if nothing is there.
    Link(
        String,
        Option<(Option<crate::selection::Selection>, Box<TextAction>)>,
    ),
    Step(isize),
}

enum Loading {
    File,
    Page,
    Match(usize),
}

pub struct App {
    session: Session,
    recent: Recent,
    edits: edit::History,
    pending_input: Vec<eframe::egui::Event>,
    queued_changes: isize,
    focus_after_scan: Option<Focus>,
    revision_button: Rect,
    icons: Icons,
    frames: crate::document::media::Frames,
    foil: Foil,
    jobs: Jobs,
    focus_filter: bool,
    sidebar_hidden: bool,
    busy: bool,
    notice: Option<(Instant, status::Notice)>,
    transfer: crate::transfer::Transfer,
    viewer_button: Rect,
    lookup: Option<(Instant, Lookup)>,
    progress: BTreeMap<String, (Instant, String)>,
    wheel: Vec2,
    loading: Option<(Instant, Loading)>,
    dialog: Option<Dialog>,
    picker: Picker,
    subjects: places::Subjects,
    hover_rows: bool,
    parked: Option<Pos2>,
    places: places::Places,
    server_page: Option<server::CachedPage>,
    forgotten: Option<places::Entry>,
    place_button: Rect,
    place_pending: bool,
    owner: windows::Owner,
    drops: crate::drops::Drops,
    preferences: Preferences,
    // As this window last saved or read them.
    saved: Preferences,
}
impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Start) -> anyhow::Result<Self> {
        let Start {
            location,
            held,
            file,
            source,
            project,
            icons,
        } = start;
        install(&cc.egui_ctx);
        let gpu = cc.wgpu_render_state.clone().unwrap();
        let info = gpu.adapter.get_info();
        eprintln!("{:?} · {}", info.backend, info.name);
        let foil = Foil::new(&gpu);
        let sheet = icons.join().expect("the icons can be drawn")?;
        let icons = Icons::new(sheet, &gpu, &cc.egui_ctx);
        let loader = crate::document::media::Decoder::new(cc.egui_ctx.clone(), gpu);
        let frames = loader.frames();
        let jobs = Jobs::new(cc.egui_ctx.clone(), loader);
        let places = places::Places::load();
        let preferences = Preferences::load();
        cc.egui_ctx.set_zoom_factor(preferences.zoom.clamp(0.2, 5.));
        crate::document::media::audio::set_volume(preferences.volume.clamp(1, 100));
        let mut a = Self {
            place_pending: location.listed(),
            session: Session::new(location),
            recent: Default::default(),
            edits: Default::default(),
            pending_input: vec![],
            queued_changes: 0,
            focus_after_scan: source.map(Focus::Source),
            revision_button: Rect::NOTHING,
            jobs,
            icons,
            frames,
            foil,
            focus_filter: false,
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
            picker: Default::default(),
            subjects: Default::default(),
            hover_rows: false,
            parked: None,
            places,
            owner: windows::Owner::new(cc, held),
            drops: crate::drops::Drops::new(cc),
            saved: preferences.clone(),
            preferences,
            server_page: None,
            forgotten: None,
            place_button: Rect::NOTHING,
        };
        a.name_commits();
        if a.session.location.empty() {
            a.clear_session(&cc.egui_ctx);
            if let Some(link) = project {
                a.open_link(&cc.egui_ctx, link);
            }
        } else {
            a.scan(None);
            match file {
                Some(file) => a.open_position(file),
                None => a.open_single_file(None),
            }
        }
        Ok(a)
    }
    // Once the pointer lets go. A drag passes many values on its way.
    fn save_preferences(&mut self, ctx: &Context) {
        self.preferences.zoom = ctx.zoom_factor();
        if self.preferences != self.saved && !ctx.input(|i| i.pointer.any_down()) {
            // Forgetting one is no reason to interrupt.
            if let Err(e) = self.preferences.save(&self.saved) {
                eprintln!("Could not save preferences · {e}");
            }
            self.saved = self.preferences.clone();
        }
    }
    fn sources_changed(&mut self, changes: crate::watch::Changes) {
        // A type can come from an imported file. Requery even when the
        // pointer hasn't moved and the visible source itself is unchanged.
        self.session.view.hover = None;
        if let Some(root) = self.session.location.root() {
            if self.session.disk()
                && let Some(Document::Json(explorer)) = &mut self.session.doc
            {
                explorer.refresh_schema(|p| changes.touches(&root.join(crate::files::relative(p))));
            }
            self.jobs.changed(root.into(), changes);
        }
    }
    fn refresh(&mut self) {
        self.notice = None;
        if self.session.disk() {
            self.sources_changed(crate::watch::Changes::All);
        }
        if matches!(self.session.location, Location::Checkout { .. }) {
            self.session.tracking.refresh();
        }
        self.scan(None);
    }
    // Resuming only finishes the analysis of commits that were fetched.
    fn scan(&mut self, resume: Option<Arc<Snapshot>>) {
        // Refresh the disk immediately. Even with All files open, an
        // explicit refresh should retry a failed comparison as well.
        if self.session.disk_list() {
            self.list_files();
        }
        if self.session.disk() {
            self.load(None);
        }
        if self.session.search.disk {
            self.session.search.changed();
        }
        self.busy = self.session.location.scanned();
        if !self.busy {
            self.jobs.stop_scan();
            return;
        }
        let r = &mut self.session;
        let mut previous = r.s.clone();
        let mut preview = crate::jobs::Preview::default();
        if r.location.preview() {
            preview.resume = resume;
            preview.review = r.pull_request().cloned();
            preview.worktrees = self.places.worktrees();
            if !r.preview_complete() {
                previous = None;
            }
        } else {
            r.tracking.resume();
        }
        self.jobs.scan(r.location.clone(), previous, preview);
    }
    // Every request belongs to the open picker or to a lookup. Only one of
    // them exists at a time, so neither can receive the other's result. The
    // welcome screen stays during a handover, which has no result to receive.
    fn close(&mut self) {
        if self.dialog.take().is_some() {
            self.picker = Default::default();
            self.jobs.cancel();
        }
    }
    // The reader goes elsewhere or asks for something else.
    fn interrupt(&mut self) {
        self.queued_changes = 0;
        self.session.view.hover = None;
        self.jobs.cancel_hover();
        if self.lookup.take().is_some() {
            self.jobs.cancel();
        }
    }
    fn look_up(&mut self, lookup: Lookup) {
        self.interrupt();
        self.lookup = Some((Instant::now(), lookup));
    }
    // An empty picker, for results that are already here or on their way.
    fn show(&mut self, d: Dialog) {
        self.close();
        self.interrupt();
        self.dialog = Some(d);
        self.hover_rows = false;
        self.picker = Picker {
            focus: true,
            ..Default::default()
        };
    }
    fn dialog(&mut self, d: Dialog) {
        self.show(d);
        match d {
            Dialog::Revisions(pick) => self.load_revisions(pick),
            Dialog::Places => self.load_places(),
            Dialog::Server => self.begin_server(),
            Dialog::Trees => {
                self.picker.searching = true;
                if let Some(root) = self.session.location.root() {
                    self.jobs.worktrees(root.into());
                }
            }
            Dialog::Line | Dialog::Symbols => {
                self.picker.base = self.session.active_base();
                if d == Dialog::Symbols {
                    self.load_outline();
                } else {
                    self.picker.list.query = self.session.line_query(self.picker.base);
                }
            }
            Dialog::Paths => self.search(),
            Dialog::Content => self.restore_search(),
            Dialog::Uses => self.restore_uses(),
            _ => {}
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
    format!("+{}   −{}   in {text}", counts.plus, counts.minus)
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
    if s.exact {
        text.push_str("\nOnly identical files are shown as renamed.");
        if s.in_git() {
            text.push_str(" This clone lacks some contents.");
        }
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
        self.save_marks();
        self.owner.shutdown();
        self.drops = Default::default();
        self.jobs.shutdown();
    }
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        use eframe::egui::Event::*;
        // A delayed Enter belongs to the last interaction. Continuing to
        // use the picker (even selecting its query) cancels that open.
        let typing = self.typing(ctx);
        let action = edit::order(&mut raw.events, &mut self.pending_input, typing);
        if action {
            self.picker.keys.enter = false;
            self.session.list.cursor.cancel_open();
            if raw.events.iter().any(|e| keys::matches(e, keys::ESCAPE)) {
                self.queued_changes = 0;
            }
            // What is still being looked up belongs to the place the reader
            // now leaves. Esc is told what it cancels and F4 counts its steps.
            let kept = [keys::ESCAPE, keys::NEXT_RESULT, keys::PREVIOUS_RESULT];
            let keeps = |e: &_| kept.iter().any(|key| keys::matches(e, *key));
            if let Some((_, Lookup::Definition(_) | Lookup::Link(..) | Lookup::Step(_))) =
                self.lookup
                && !raw.events.iter().any(keeps)
            {
                self.interrupt();
            }
            // Text waiting for a jump to land belongs together. Turning to
            // something else drops all of it and places no caret.
            if let Some(arrival) = &self.session.pending
                && !arrival.typed.is_empty()
                && !raw.events.iter().any(edit::types)
            {
                self.session.leave_text();
                self.message("Click in the file to type".into());
            }
            // Keep a parked pointer from obscuring keyboard results.
            self.hover_rows = false;
        }
        // Feed wheel movement directly to the reader. A repeated X11
        // modifier report would make egui schedule two more frames per notch.
        let notch = ctx.options(|o| o.input_options.line_scroll_speed);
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
                    MouseWheelUnit::Line => notch,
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
        self.exchange_places(&ctx);
        let queued = self.queued_changes != 0;
        if self.session.list.all() && (queued || self.follows_changes()) {
            self.session.prepare_changes(&ctx, self.preferences.order);
        }
        if queued && self.can_step_now() {
            let count = std::mem::take(&mut self.queued_changes);
            self.step_changes(count);
        }
        let dropped = self.drops.take(&ctx);
        if !self.transfer.modal() && !self.picker.destination.applying && !dropped.is_empty() {
            // The welcome screen shows progress in its own picker.
            if !self.session.location.empty() {
                self.close();
            }
            self.open_folder(Folder::Dropped(dropped));
        }
        self.transfer.receive(&ctx);
        self.shortcuts(&ctx);
        self.check_server(&ctx);
        self.settle(&ctx);
        // The modal supplies its own backdrop. Keep a tooltip that was
        // open before a keyboard shortcut from floating over the dialog.
        if self.transfer.modal()
            || !matches!(
                self.dialog,
                None | Some(Dialog::Viewer | Dialog::Places | Dialog::Revisions(_))
            )
        {
            ui.disable();
            ui.set_opacity(1.);
        }
        self.warnings(ui);
        let mut corner = ui.available_rect_before_wrap();
        let mut edge = None;
        let welcome = self.session.location.empty();
        if welcome {
            if self.dialog.is_none() {
                self.dialog(Dialog::Places);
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
            if !self.sidebar_hidden && self.session.location.single_file().is_none() {
                // A narrow window limits the sidebar without forgetting
                // the width that was chosen.
                let limit = (ui.available_width() * 0.5).max(180.);
                let panel = Panel::left("sidebar")
                    .resizable(false)
                    .exact_size(self.preferences.sidebar.clamp(220., 560.).min(limit))
                    .frame(Frame::new().fill(PANEL))
                    .show(ui, |ui| self.sidebar(ui));
                let end = panel.inner;
                let panel = panel.response.rect;
                corner = panel.with_max_y(end);
                edge = Some(panel);
            }
        }
        CentralPanel::no_frame()
            .frame(Frame::new().fill(BG))
            .show(ui, |ui| {
                if !welcome {
                    self.viewer(ui)
                }
            });
        // On top of the text, which would take the pointer on its side.
        if let Some(panel) = edge
            && let Some(x) = divider(
                ui,
                "sidebar-edge",
                panel.right() - 0.5,
                panel.y_range(),
                panel.left() + SIDEBAR,
            )
        {
            self.preferences.sidebar = (x - panel.left()).clamp(220., 560.);
        }
        self.activity(ui, corner);
        if self.transfer.modal() {
            self.transfer.show(&ctx);
        } else if let Some(d) = self.dialog {
            self.modal(&ctx, d);
            // Its text field would take the keys of one more frame. They
            // belong to the file or to the field that opens next.
            if self.dialog != Some(d) {
                ctx.memory_mut(|m| m.stop_text_input());
                ctx.request_discard("Closed a picker");
            }
        }
        self.save_marks();
        self.save_preferences(&ctx);
        if self.queued_changes != 0 && self.loading.is_none() {
            ctx.request_repaint();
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

#[test]
fn a_control_beside_the_query_keeps_enter_and_the_arrows_lead_back() {
    let ctx = Context::default();
    let (mut query, mut on) = (String::new(), false);
    let mut frame = |key: Option<Key>| {
        let press = |pressed| {
            key.map(|key| eframe::egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            })
        };
        let input = RawInput {
            events: [press(true), press(false)].into_iter().flatten().collect(),
            ..Default::default()
        };
        let mut result = (0, false, false);
        let mut output = ctx.run_ui(input, |ui| {
            let field = search_field(ui, query_field(&mut query), false);
            if ui.button("Match case").clicked() {
                on ^= true;
                field.request_focus();
            }
            result = (picker_step(ui, field.id, 9), picker_enter(ui, field.id), on);
        });
        output.textures_delta.clear();
        result
    };
    // Nothing else has the focus, so the query takes it.
    frame(None);
    assert_eq!(frame(Some(Key::Enter)), (0, true, false));
    frame(Some(Key::Tab));
    assert_eq!(frame(Some(Key::Enter)), (0, false, true));
    assert_eq!(frame(Some(Key::Enter)), (0, true, true));
    frame(Some(Key::Tab));
    assert_eq!(frame(Some(Key::ArrowDown)), (1, false, true));
    assert_eq!(frame(Some(Key::Enter)), (0, true, true));
}
