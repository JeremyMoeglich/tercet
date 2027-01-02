mod archive;
mod checkout;
mod chooser;
mod closing;
mod commands;
mod edit;
mod events;
mod file_list;
pub mod frame;
mod fullscreen;
mod levels;
mod list;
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
pub use edit::save;
pub use places::{Places, remembered};
mod viewer;
mod visit;
mod windows;
mod worktrees;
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
use list::*;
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
    menu_in(Popup::menu(anchor), anchor, width, contents)
}

fn menu_in<T>(
    popup: Popup,
    anchor: &Response,
    width: f32,
    contents: impl FnOnce(&mut Ui) -> T,
) -> Option<T> {
    popup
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
    levels: levels::Levels,
    levels_shown: bool,
    focus_filter: bool,
    password: viewer::unlock::Field,
    sidebar_hidden: bool,
    fullscreen: Option<fullscreen::Fullscreen>,
    busy: bool,
    notice: Option<(Instant, status::Notice)>,
    transfer: crate::transfer::Transfer,
    // Since when the window only waits for the last writes.
    closing: Option<Instant>,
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
            levels: Default::default(),
            levels_shown: false,
            icons,
            frames,
            foil,
            focus_filter: false,
            password: Default::default(),
            sidebar_hidden: false,
            fullscreen: None,
            busy: false,
            notice: None,
            transfer: Default::default(),
            closing: None,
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
            a.connect();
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
                eprintln!("Could not save preferences · {e:#}");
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
        if let Some(host) = self.session.location.host() {
            // The reader may be tired of waiting for this one.
            crate::ssh::give_up(host);
        }
        self.connect();
        if self.session.disk() {
            self.sources_changed(crate::watch::Changes::All);
        }
        if matches!(self.session.location, Location::Checkout { .. }) {
            self.session.tracking.refresh();
        }
        self.scan(None);
    }
    /// Only for the reader who opens a place or asks for it. Nothing logs in
    /// to another computer by itself.
    fn connect(&self) {
        if let Some(host) = self.session.location.host() {
            crate::ssh::connect(host, false);
        }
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
    let mut text = line_summary(s.total(), known, counts);
    if s.bulk {
        text.push_str("\nUntracked files were excluded from rename detection.");
    }
    if !s.exact && s.crowded() {
        text.push_str(
            "\nToo many files were added and removed to find all renames. A renamed file can show as one of each.",
        );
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
        self.leave_marks();
        self.owner.shutdown();
        if let Some(host) = self.session.location.host() {
            crate::ssh::give_up(host);
        }
        self.drops = Default::default();
        self.frames.textures().close();
        self.jobs.shutdown();
    }
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        use eframe::egui::Event::*;
        frame::resize(ctx, raw);
        // A delayed Enter belongs to the last interaction. Continuing to
        // use the picker (even selecting its query) cancels that open.
        let typing = self.typing(ctx);
        let action = edit::order(&mut raw.events, &mut self.pending_input, typing);
        frame::let_go(ctx, raw);
        keys::note_press(ctx, &raw.events);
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
        raw.events.retain_mut(|e| {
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
            // Wayland counts a notch of the wheel as 15 units and the way of
            // two fingers in the same ones. They would crawl as points.
            if cfg!(target_os = "linux") && *unit == MouseWheelUnit::Point {
                *delta *= notch / 15. * ctx.zoom_factor();
            }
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
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.frames.textures().take_turn();
        self.wait_to_close(ctx);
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
        if !self.covered() && !self.picker.destination.applying && !dropped.is_empty() {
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
        self.follow_fullscreen(&ctx);
        let full = self.fullscreen.is_some();
        // The modal supplies its own backdrop. Keep a tooltip that was
        // open before a keyboard shortcut from floating over the dialog.
        if self.covered()
            || !matches!(
                self.dialog,
                None | Some(Dialog::Viewer | Dialog::Places | Dialog::Revisions(_))
            )
        {
            ui.disable();
            ui.set_opacity(1.);
        }
        if !full {
            self.warnings(ui);
        }
        let mut corner = ui.available_rect_before_wrap();
        let mut edge = None;
        let welcome = self.session.location.empty();
        if welcome {
            if self.dialog.is_none() {
                self.dialog(Dialog::Places);
            }
            let bar = ui
                .max_rect()
                .with_max_y(ui.max_rect().top() + frame::BAR_HEIGHT);
            frame::grip(ui, bar);
        } else if !full {
            let margin = Margin::symmetric(13, 0);
            Panel::top("bar")
                .exact_size(frame::BAR_HEIGHT)
                .frame(Frame::new().fill(BAR).inner_margin(margin))
                .show(ui, |ui| {
                    let mut area = ui.max_rect();
                    frame::grip(ui, area + margin);
                    area.max.x -= (frame::room(&ctx) - 7.).max(0.);
                    ui.scope_builder(UiBuilder::new().max_rect(area), |ui| self.toolbar(ui));
                });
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
            .frame(Frame::new().fill(if full { Color32::BLACK } else { BG }))
            .show(ui, |ui| {
                if full {
                    self.draw_fullscreen(ui)
                } else if !welcome {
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
        frame::show(&ctx);
        if self.closing.is_some() {
            self.closing_note(&ctx);
        } else if self.transfer.modal() {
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
