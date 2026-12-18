mod viewer;
use crate::icons::Icons;
use crate::{
    document::{Document, Mode, extension},
    git::{Compare, Snapshot, Stats, Worktree},
    jobs::{Event, Jobs, Query, Request},
    pages::{Book, ENCODINGS, FileType, Format, Options},
    paint::{Foil, Surface},
    search::Hit,
    theme::*,
    tree::{self, Tree},
    view::*,
};
use eframe::egui::{Frame, *};
use lucide_static_svg::Icon;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

mod keys {
    use super::{Key, KeyboardShortcut, Modifiers};

    pub const VIEWER: KeyboardShortcut =
        KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::L);
    pub const WRAP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::Z);
    pub const TREE_FILTER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
    pub const PROJECTS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
    pub const FILES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::P);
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

pub fn project_name(root: &Path) -> std::borrow::Cow<'_, str> {
    root.file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy()
}

fn config() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("tercet/reviews.json")
}
fn settings() -> BTreeMap<PathBuf, Compare> {
    fs::read(config())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
pub fn remembered(root: &Path) -> Compare {
    settings()
        .remove(root)
        .unwrap_or_else(|| Compare::default_for(root))
}
fn remember(root: &Path, cmp: &Compare) -> anyhow::Result<()> {
    let mut map = settings();
    map.insert(root.into(), cmp.clone());
    save_config(&config(), &map)
}
fn save_config(path: &Path, data: &impl serde::Serialize) -> anyhow::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let f = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(f.as_file(), data)?;
    f.persist(path)?;
    Ok(())
}

fn recent_projects() -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = fs::read(config().with_file_name("recent.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for path in settings().into_keys() {
        if !list.contains(&path) {
            list.push(path);
        }
    }
    list.truncate(30);
    list
}
fn remember_project(root: &Path) -> anyhow::Result<()> {
    let mut list = recent_projects();
    list.retain(|p| p != root);
    list.insert(0, root.to_owned());
    list.truncate(30);
    save_config(&config().with_file_name("recent.json"), &list)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Viewer,
    Paths,
    Content,
    Definition,
    Base,
    Target,
    Trees,
    Projects,
}
struct Visit {
    hit: Hit,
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
    root: PathBuf,
    cmp: Compare,
    draft: Compare,
    revisions: Vec<(String, String)>,
    revision_button: Rect,
    icons: Icons,
    vectors: crate::document::svg::Vectors,
    foil: Foil,
    jobs: Jobs,
    s: Option<Arc<Snapshot>>,
    tree: Tree,
    filter: String,
    filtering: bool,
    focus_filter: bool,
    reset_scroll: bool,
    collapsed: HashSet<String>,
    rows: Vec<tree::Row>,
    all: bool,
    toggled: HashSet<String>,
    stats: Stats,
    moves: crate::moves::Links,
    trees_list: Vec<Worktree>,
    busy: bool,
    problem: String,
    current: Option<Hit>,
    doc: Option<Result<Document, String>>,
    view: View,
    transfer: crate::transfer::Transfer,
    // Toolbar choices persist. Tree shortcuts and history affect this file
    // only, and added/deleted files can further restrict the visible mode.
    preferred_mode: Mode,
    file_mode: Mode,
    block: usize,
    from_bottom: bool,
    history: Vec<Visit>,
    viewer_button: Rect,
    interpretations: BTreeMap<String, Options>,
    json_paths: BTreeMap<String, Vec<String>>,
    forward: Vec<Visit>,
    lookup: Option<Lookup>,
    progress: BTreeMap<String, (Instant, String)>,
    wheel: Vec2,
    pending: bool,
    loading: bool,
    dialog: Option<Dialog>,
    focus: bool,
    query: String,
    hits: Vec<Hit>,
    chosen: usize,
    fuzzy: bool,
    searching: bool,
    search_error: String,
    save: bool,
    projects: Vec<PathBuf>,
    project_button: Rect,
    hover_projects: bool,
    recent_pending: bool,
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        root: PathBuf,
        cmp: Compare,
    ) -> anyhow::Result<Self> {
        install(&cc.egui_ctx);
        let gpu = cc.wgpu_render_state.clone().unwrap();
        let info = gpu.adapter.get_info();
        eprintln!("{:?} · {}", info.backend, info.name);
        let foil = Foil::new(&gpu);
        let loader = crate::document::Loader::new(gpu);
        let mut vectors = loader.vectors()?;
        let icons = Icons::new(&mut vectors)?;
        let jobs = Jobs::new(cc.egui_ctx.clone(), loader);
        let mut a = Self {
            root,
            cmp: cmp.clone(),
            draft: cmp,
            revisions: vec![],
            revision_button: Rect::NOTHING,
            jobs,
            icons,
            vectors,
            foil,
            s: None,
            tree: Default::default(),
            filter: String::new(),
            filtering: false,
            focus_filter: false,
            reset_scroll: false,
            collapsed: HashSet::new(),
            rows: vec![],
            all: false,
            toggled: HashSet::new(),
            stats: Default::default(),
            moves: Default::default(),
            trees_list: vec![],
            busy: false,
            problem: String::new(),
            current: None,
            doc: None,
            preferred_mode: Mode::Compare,
            file_mode: Mode::Compare,
            block: 0,
            from_bottom: false,
            transfer: Default::default(),
            view: View {
                fraction: 0.5,
                split_fraction: 0.5,
                wrap: true,
                minimap: true,
                ..Default::default()
            },
            history: vec![],
            viewer_button: Rect::NOTHING,
            interpretations: BTreeMap::new(),
            json_paths: BTreeMap::new(),
            forward: vec![],
            lookup: None,
            progress: BTreeMap::new(),
            wheel: Vec2::ZERO,
            pending: false,
            loading: false,
            dialog: None,
            focus: false,
            query: String::new(),
            hits: vec![],
            chosen: 0,
            fuzzy: false,
            searching: false,
            search_error: String::new(),
            save: false,
            projects: vec![],
            project_button: Rect::NOTHING,
            hover_projects: false,
            recent_pending: true,
        };
        if crate::root(&a.root).is_err() {
            a.dialog(Dialog::Projects)
        } else {
            a.refresh()
        }
        Ok(a)
    }
    fn refresh(&mut self) {
        self.busy = true;
        self.problem.clear();
        self.jobs.scan(self.root.clone(), self.cmp.clone());
    }
    fn switch(&mut self, ctx: &Context, root: PathBuf, cmp: Compare) {
        self.close();
        self.jobs.file += 1;
        self.jobs.reset_language();
        self.progress.clear();
        self.recent_pending = self.root != root || self.s.is_none();
        if self.root != root {
            self.interpretations.clear();
            self.json_paths.clear();
            ctx.send_viewport_cmd(ViewportCommand::Title(project_name(&root).into_owned()));
        }
        self.root = root;
        self.cmp = cmp;
        self.s = None;
        self.history.clear();
        self.forward.clear();
        self.toggled.clear();
        self.tree = Default::default();
        self.jobs.filter_id += 1;
        self.filter.clear();
        self.collapsed.clear();
        self.filtering = false;
        self.reset_scroll = true;
        self.rows.clear();
        self.doc = None;
        self.view.paging = Default::default();
        self.view.gutter = None;
        self.current = None;
        self.stats.clear();
        self.moves.clear();
        self.view.find.close();
        self.jobs.cancel_find();
        self.loading = false;
        self.refresh();
    }
    fn filter(&mut self) {
        if let Some(s) = &self.s {
            let toggled = if self.filter.trim().is_empty() {
                &self.toggled
            } else {
                &self.collapsed
            };
            self.filtering = true;
            self.jobs
                .filter(s.clone(), self.all, self.filter.clone(), toggled.clone());
        }
    }
    fn load(&mut self, page: Option<(Arc<Book>, usize)>) {
        if let (Some(s), Some(hit)) = (&self.s, &self.current) {
            let only = s.changes.get(&hit.path).and_then(|c| Mode::only(c.kind));
            let mode = only.unwrap_or(self.file_mode);
            if self.view.mode != mode {
                self.doc = None;
                self.view.mode = mode;
                self.view.preferred_column = None;
            }
            if page.is_none() {
                self.view.gutter = None;
                self.view.paging = Default::default();
                self.from_bottom = false;
                self.view.landing = None;
                self.jobs.cancel_find();
            }
            self.view.hover = None;
            self.jobs.cancel_hover();
            self.loading = true;
            self.jobs.load(Request {
                snapshot: s.clone(),
                path: hit.path.clone(),
                line: self.pending.then_some(hit.line).flatten(),
                block: if self.pending { 0 } else { self.block },
                mode: self.view.mode,
                page,
                options: self.view.options,
            });
        }
    }
    fn change_mode(&mut self, mode: Mode) {
        self.close();
        // Anchor the new view to a nearby source line instead of jumping
        // back to the first change every time the mode changes.
        if let Some(Ok(Document::Text(t))) = &self.doc
            && let Some(file) = &mut self.current
        {
            let rows = self.view.rows(t);
            let top = self.view.top();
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
        self.file_mode = mode;
        self.view.preferred_column = None;
        // PDF block numbers are already shared by the two revisions.
        self.pending = !matches!(&self.doc,Some(Ok(Document::Images(pics))) if pics.pdf.is_some());
        self.doc = None;
        self.load(None);
    }
    fn visit(&self) -> Option<Visit> {
        Some(Visit {
            hit: self.current.clone()?,
            viewport: (!self.pending).then_some((self.view.anchor, self.view.focus)),
            mode: self.file_mode,
            split: self.view.split,
            options: self.view.options,
            block: self.block,
        })
    }
    fn open(&mut self, mut hit: Hit, mode: Mode) {
        let mode = if hit.base {
            // Search hits from the left revision use the pre-rename path.
            if let Some(s) = &self.s
                && let Some((path, _)) = s
                    .changes
                    .iter()
                    .find(|(_, ch)| ch.old.as_ref() == Some(&hit.path))
            {
                hit.path.clone_from(path);
            }
            hit.base = false;
            Mode::Previous
        } else {
            mode
        };
        if let Some(previous) = self.visit() {
            let same = hit.line.is_none() && previous.hit.path == hit.path;
            if same
                && (self.view.mode == mode
                    || self
                        .s
                        .as_ref()
                        .and_then(|s| s.changes.get(&hit.path))
                        .and_then(|c| Mode::only(c.kind))
                        .is_some())
            {
                self.close();
                return;
            }
            self.history.push(previous);
            self.forward.clear();
            if same {
                self.change_mode(mode);
                return;
            }
        }
        let mut options = self
            .interpretations
            .get(&hit.path)
            .copied()
            .unwrap_or_default();
        if hit.line.is_some() {
            if options.format == Format::JsonExplorer {
                options.language = Some(crate::language::Language::JSON);
            }
            options.format = Format::Text;
        }
        self.restore(Visit {
            hit,
            viewport: None,
            mode,
            split: self.view.split,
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
        self.close();
        self.current = Some(visit.hit);
        self.view.zoom = Default::default();
        self.doc = None;
        self.pending = visit.viewport.is_none();
        self.file_mode = visit.mode;
        self.view.split = visit.split;
        self.view.options = visit.options;
        self.block = visit.block;
        self.view.preferred_column = None;
        self.view.offset = None;
        self.view.anchor = visit.viewport.map(|(anchor, _)| anchor).unwrap_or_default();
        self.view.focus = visit.viewport.and_then(|(_, focus)| focus);
        self.view.find.close();
        self.load(None);
    }
    fn navigate(&mut self, forward: bool) {
        let Some(current) = self.visit() else { return };
        let (from, to) = if forward {
            (&mut self.forward, &mut self.history)
        } else {
            (&mut self.history, &mut self.forward)
        };
        if let Some(visit) = from.pop() {
            to.push(current);
            self.restore(visit);
        }
    }
    fn close(&mut self) {
        self.dialog = None;
        self.hover_projects = false;
        self.lookup = None;
        self.view.hover = None;
        self.jobs.cancel();
        self.searching = false;
    }
    fn dialog(&mut self, d: Dialog) {
        self.close();
        self.dialog = Some(d);
        self.focus = true;
        self.chosen = 0;
        self.query.clear();
        self.hits.clear();
        self.search_error.clear();
        match d {
            Dialog::Base | Dialog::Target => {
                self.draft = self.cmp.clone();
                self.revisions.clear();
                self.revisions.push(("HEAD".into(), "Latest commit".into()));
                self.revisions
                    .push(("HEAD~1".into(), "Previous commit".into()));
                self.jobs.revisions(self.root.clone());
            }
            Dialog::Projects => {
                self.projects = recent_projects();
                self.projects.retain(|p| p != &self.root);
            }
            Dialog::Trees => {
                self.trees_list.clear();
                self.jobs.worktrees(self.root.clone());
            }
            Dialog::Paths => self.search(),
            _ => {}
        }
    }
    fn search(&mut self) {
        if let Some(s) = &self.s {
            self.chosen = 0;
            self.searching = true;
            self.hits.clear();
            self.search_error.clear();
            let base = self.view.mode == Mode::Previous;
            let q = if self.dialog == Some(Dialog::Paths) {
                Query::Paths(self.query.clone(), base)
            } else {
                Query::Content(self.query.clone(), self.fuzzy, base)
            };
            self.jobs.search(s.clone(), q);
        }
    }
    fn receive(&mut self, ctx: &Context) {
        while let Ok(event) = self.jobs.events.try_recv() {
            match event {
                Event::Found(id, result) if id == self.jobs.find_id.load(Ordering::Relaxed) => {
                    self.view.find.receive(result, self.view.top());
                }
                Event::Folder(id, result)
                    if self.dialog == Some(Dialog::Projects)
                        && id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    self.searching = false;
                    match result {
                        Ok(Some(path)) => self.switch(ctx, path.clone(), remembered(&path)),
                        Ok(None) => self.focus = true,
                        Err(e) => self.search_error = e,
                    }
                }
                Event::Revisions(id, rows) if id == self.jobs.query.load(Ordering::Relaxed) => {
                    self.revisions.extend(rows)
                }
                Event::Busy => self.busy = true,
                Event::Filtered(id, tree, rows) if id == self.jobs.filter_id => {
                    self.tree = tree;
                    self.rows = rows;
                    self.filtering = false;
                }
                Event::Snapshot(id, s) if id == self.jobs.generation => {
                    self.problem.clear();

                    self.stats.clear();
                    self.moves.clear();
                    self.s = Some(s.clone());
                    self.filter();
                    if matches!(self.dialog, Some(Dialog::Paths | Dialog::Content)) {
                        self.search();
                    }
                    if self.recent_pending {
                        self.recent_pending = false;
                        if let Err(e) = remember_project(&self.root) {
                            self.problem = e.to_string();
                        }
                    }
                    if self.save {
                        if let Err(e) = remember(&self.root, &self.cmp) {
                            self.problem = e.to_string();
                        }
                        self.save = false;
                    }
                    if self.current.is_none() {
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
                    } else {
                        self.load(None);
                    }
                }
                Event::Moves(snapshot, links)
                    if self
                        .s
                        .as_ref()
                        .is_some_and(|s| snapshot.ptr_eq(&Arc::downgrade(s))) =>
                {
                    self.moves = links;
                }
                Event::Stats(id, stats) if id == self.jobs.generation => {
                    self.stats = stats;
                }
                Event::Error(id, msg) if id == self.jobs.generation => self.problem = msg,
                Event::Done(id) if id == self.jobs.generation => self.busy = false,
                Event::Neighbor(id, text) if id == self.jobs.file => {
                    if let Some(Ok(Document::Text(t))) = &self.doc
                        && t.page.abs_diff(text.page) == 1
                    {
                        self.jobs.highlight(
                            &text,
                            self.view
                                .options
                                .language
                                .unwrap_or(text.file_type.language),
                        );
                        self.view.paging.neighbors[usize::from(text.page > t.page)]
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
                    if let Some(hover) = &mut self.view.hover
                        && hover.requested
                    {
                        hover.text = Some(text);
                    }
                }
                Event::File(id, mut doc) if id == self.jobs.file => {
                    if let (Ok(Document::Json(explorer)), Some(hit)) = (&mut doc, &self.current)
                        && let Some(path) = self.json_paths.get(&hit.path)
                    {
                        explorer.restore(path);
                    }
                    if self.view.mode == Mode::Current
                        && self.view.gutter.is_none()
                        && let (Some(s), Some(hit), Ok(Document::Text(t))) =
                            (&self.s, &self.current, &doc)
                    {
                        self.view.gutter =
                            crate::gutter::Gutter::start(ctx, s, &hit.path, t, self.view.options);
                    }
                    self.block = match &doc {
                        Ok(Document::Text(t)) => {
                            self.text_services(t);
                            if let Some(hit) = &self.current
                                && self.pending
                            {
                                self.view.jump(t, hit.line);
                            }
                            t.page
                        }
                        Ok(Document::Images(pics)) => pics.pdf.as_ref().map_or(0, |p| p.page),
                        _ => 0,
                    };
                    self.pending = false;
                    self.loading = false;
                    if let Some(Ok(Document::Text(old))) = &self.doc
                        && let Ok(Document::Text(new)) = &doc
                        && let (Some(a), Some(b)) = (&old.book, &new.book)
                        && Arc::ptr_eq(a, b)
                    {
                        let paging = &mut self.view.paging;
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
                        self.view.offset = Some(vec2(self.view.scroll.x, 0.));
                        self.view.focus = None;
                        self.view.preferred_column = None;
                        self.view.anchor = Default::default();
                        if self.from_bottom {
                            self.view.focus = self.view.rows(new).len().checked_sub(1);
                        }
                        if self.view.landing.is_some() {
                            // Wait for the new pane widths to position the caret
                            // on the first or last visual row of this page.
                            self.view
                                .paging
                                .landing
                                .get_or_insert(crate::scroll::Position::Pixels(0.));
                        } else if self
                            .view
                            .selection
                            .as_ref()
                            .is_some_and(|s| s.empty() && !s.dragging && s.head_page != new.page)
                        {
                            self.view.selection = None;
                        }
                        self.view.find.turn_page(new.page);
                    } else {
                        self.view.paging = Default::default();
                        self.view.find.invalidate();
                        self.view.selection = None;
                    }
                    self.from_bottom = false;
                    self.doc = Some(doc);
                }
                Event::Results(id, hits, definition)
                    if id == self.jobs.query.load(Ordering::Relaxed) =>
                {
                    self.searching = false;
                    match hits {
                        Ok(mut h) if definition && h.len() == 1 => {
                            self.open(h.pop().unwrap(), self.file_mode)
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
                Event::Worktrees(root, list) if root == self.root => self.trees_list = list,
                Event::Summary(root, status) => {
                    if let Some(w) = self.trees_list.iter_mut().find(|w| w.root == root) {
                        w.summary = status
                    }
                }
                _ => {}
            }
        }
    }
    fn shortcuts(&mut self, ctx: &Context) {
        let pressed = |shortcut| ctx.input_mut(|i| i.consume_shortcut(&shortcut));
        if self.transfer.modal() {
            return;
        }
        if self.transfer.busy() && pressed(keys::ESCAPE) {
            self.transfer.cancel();
            return;
        }
        if self.dialog.is_some() && !self.hover_projects {
            return;
        }
        if self.lookup.is_some() && pressed(keys::ESCAPE) {
            self.close();
        } else if pressed(keys::WRAP)
            && matches!(&self.doc, Some(Ok(Document::Text(t))) if !t.book.as_ref().is_some_and(|b| b.hex))
        {
            self.view.wrap = !self.view.wrap;
        } else if pressed(keys::VIEWER) && self.current.is_some() {
            self.dialog(Dialog::Viewer);
        } else if pressed(keys::TREE_FILTER) {
            self.focus_filter = true;
        } else if pressed(keys::PROJECTS) {
            self.dialog(Dialog::Projects);
        } else if pressed(keys::FILES) {
            self.dialog(Dialog::Paths);
        } else if pressed(keys::SEARCH) {
            self.dialog(Dialog::Content);
        } else if pressed(keys::FIND) {
            if let Some(Ok(Document::Json(explorer))) = &mut self.doc {
                explorer.focus_search = true;
                return;
            }
            let seed = if let Some(Ok(Document::Text(t))) = &self.doc
                && let Some(s) = &self.view.selection
                && s.whole.is_none()
                && s.head_page == s.anchor_page
                && s.head_page == t.page
                && s.head.0 == s.anchor.0
                && s.head != s.anchor
            {
                Some(s.text(t, self.view.rows(t)))
            } else {
                None
            };
            self.view.selection = None;
            self.view.find.show(seed);
        } else if pressed(keys::WORKTREES) {
            self.dialog(Dialog::Trees);
        } else if pressed(keys::REFRESH) {
            self.refresh();
        } else if pressed(keys::TARGET) {
            self.dialog(Dialog::Target);
        } else if pressed(keys::BASE) {
            self.dialog(Dialog::Base);
        } else if pressed(keys::BACK)
            || pressed(keys::BROWSER_BACK)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra1))
        {
            self.navigate(false);
        } else if pressed(keys::FORWARD)
            || pressed(keys::BROWSER_FORWARD)
            || ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra2))
        {
            self.navigate(true);
        } else if matches!(&self.doc,Some(Ok(Document::Json(e))) if e.searching())
            && ctx.input(|i| i.key_pressed(Key::Escape))
        {
            // Let the JSON search field handle Escape before the file filter.
        } else if !self.view.find.open && !self.filter.is_empty() && pressed(keys::ESCAPE) {
            self.filter.clear();
            self.collapsed.clear();
            self.reset_scroll = true;
            self.filter();
        } else if pressed(keys::ESCAPE) {
            self.view.find.close();
            self.jobs.cancel_find();
        } else if let Some(Ok(Document::Text(t))) = &self.doc {
            if pressed(keys::NEXT_CHANGE) {
                self.view.step(t, false);
            }
            if pressed(keys::PREVIOUS_CHANGE) {
                self.view.step(t, true);
            }
        }
    }
    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            let compact = ui.available_width() < 1100.;
            let repo = short(&project_name(&self.root), if compact { 12 } else { 20 });
            let project = self.icons.button(
                ui,
                Icon::FolderOpen,
                &repo,
                self.dialog == Some(Dialog::Projects),
            );
            self.project_button = project.rect;
            if project.clicked() {
                if self.dialog == Some(Dialog::Projects) && !self.hover_projects {
                    self.close();
                } else {
                    self.dialog(Dialog::Projects);
                }
            } else if project.hovered()
                && self.dialog.is_none()
                && !self.transfer.modal()
                && !ui.input(|i| i.pointer.any_down())
            {
                self.dialog(Dialog::Projects);
                self.focus = false;
                self.hover_projects = true;
            }
            let branch = self.s.as_ref().map_or("Worktrees", |s| &s.branch);
            if self
                .icons
                .button(
                    ui,
                    Icon::GitBranch,
                    &short(branch, if compact { 14 } else { 28 }),
                    true,
                )
                .on_hover_text(hint(ui, "Switch worktree", keys::WORKTREES))
                .clicked()
            {
                self.dialog(Dialog::Trees)
            }
            ui.separator();
            let target = if self.cmp.live() {
                "Working tree"
            } else {
                &self.cmp.target
            };
            let from = if self.cmp.merge {
                format!("{} (base)", self.cmp.base)
            } else {
                self.cmp.base.clone()
            };
            let limit = if compact { 12 } else { 22 };
            let base = self
                .icons
                .button(
                    ui,
                    Icon::GitCompare,
                    &short(&from, limit),
                    self.dialog == Some(Dialog::Base),
                )
                .on_hover_ui(|ui| {
                    ui.label(hint(ui, "Change base", keys::BASE));
                    ui.label(&self.cmp.base);
                    if let Some(s) = &self.s {
                        let name = if self.cmp.merge { "Merge base" } else { "Base" };
                        ui.label(label(format!("{name}   {:.8}", s.left), DIM));
                    }
                });
            ui.label(label("to", DIM));
            let target = self
                .icons
                .button(
                    ui,
                    Icon::GitCommitHorizontal,
                    &short(target, limit),
                    self.dialog == Some(Dialog::Target),
                )
                .on_hover_ui(|ui| {
                    ui.label(hint(ui, "Change target", keys::TARGET));
                    ui.label(target);
                    if let Some(rev) = self.s.as_ref().and_then(|s| s.right.as_ref()) {
                        ui.label(label(format!("{rev:.8}"), DIM));
                    }
                });
            if base.clicked() {
                self.dialog(Dialog::Base);
            }
            if target.clicked() {
                self.dialog(Dialog::Target);
            }
            if self.dialog == Some(Dialog::Base) {
                self.revision_button = base.rect;
            }
            if self.dialog == Some(Dialog::Target) {
                self.revision_button = target.rect;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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
                        !self.forward.is_empty(),
                    ),
                    (
                        false,
                        Icon::ArrowLeft,
                        hint(ui, "Back", keys::BACK),
                        !self.history.is_empty(),
                    ),
                ] {
                    if ui
                        .add_enabled_ui(enabled, |ui| self.icons.button(ui, icon, "", false))
                        .inner
                        .on_hover_text(hint)
                        .clicked()
                    {
                        self.navigate(forward);
                    }
                }
            });
        });
    }
    fn sidebar(&mut self, ui: &mut Ui) {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 43.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(6.);
                for (all, name) in [(false, "Changes"), (true, "All files")] {
                    let tab =
                        self.foil
                            .tab(ui, Surface::TreeTab, name, self.all == all, Sense::click());
                    if !all
                        && !self.busy
                        && let Some(s) = &self.s
                    {
                        tab.clone().on_hover_ui(|ui| {
                            ui.label(change_summary(s, &self.stats));
                        });
                    }
                    if tab.clicked() {
                        self.all = all;
                        self.toggled.clear();
                        self.collapsed.clear();
                        self.reset_scroll = true;
                        self.filter();
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(6.);
                    if self.busy || self.filtering {
                        ui.add_sized(vec2(34., 27.), Spinner::new().size(15.).color(ACCENT))
                            .on_hover_text(if self.filtering {
                                "Filtering files"
                            } else {
                                "Reading changes"
                            });
                    } else {
                        if self
                            .icons
                            .button(ui, Icon::RefreshCw, "", false)
                            .on_hover_text(hint(ui, "Refresh", keys::REFRESH))
                            .clicked()
                        {
                            self.refresh();
                        }
                        if self.s.is_some() {
                            let count = self.tree.total.to_string();
                            if ui.available_width() >= 8. * count.len() as f32 + 4. {
                                ui.label(label(count, DIM)).on_hover_text(
                                    if self.filter.trim().is_empty() {
                                        "Files in the tree"
                                    } else {
                                        "Files matching the filter"
                                    },
                                );
                            }
                        }
                    }
                });
            },
        );
        ui.horizontal(|ui| {
            ui.add_space(7.);
            Frame::new()
                .fill(FIELD)
                .stroke(Stroke::new(1., BORDER))
                .corner_radius(5)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 12.);
                    ui.horizontal(|ui| {
                        ui.add(self.icons.image(Icon::ListFilter, DIM))
                            .on_hover_text(hint(ui, "Filter tree", keys::TREE_FILTER));
                        let response = ui.add(
                            TextEdit::singleline(&mut self.filter)
                                .frame(Frame::NONE)
                                .id(Id::unique("filter"))
                                .hint_text("Filter files and folders")
                                .desired_width((ui.available_width() - 32.).max(40.)),
                        );
                        if self.focus_filter {
                            response.request_focus();
                            self.focus_filter = false;
                        }
                        let clear = !self.filter.is_empty()
                            && ui
                                .add(Button::image(self.icons.image(Icon::X, DIM)).frame(false))
                                .on_hover_text("Clear filter")
                                .clicked();
                        if clear {
                            self.filter.clear();
                        }
                        if clear || response.changed() {
                            self.collapsed.clear();
                            self.reset_scroll = true;
                            self.filter();
                        }
                    });
                });
        });
        ui.add_space(5.);
        enum Action {
            Toggle,
            Open(Mode),
            Reveal,
        }
        let mut selected = None;
        ui.spacing_mut().item_spacing.y = 0.;
        if self.rows.is_empty() && (self.busy || self.filtering) {
            ui.add_space(12.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(
                    if self.filtering {
                        "Filtering files…"
                    } else {
                        "Loading files…"
                    },
                    DIM,
                ));
            });
            return;
        }
        let Some(s) = &self.s else { return };
        if self.rows.is_empty() {
            ui.add_space(16.);
            ui.horizontal(|ui| {
                ui.add_space(12.);
                ui.label(label(
                    if self.filter.trim().is_empty() {
                        "No changes in this comparison"
                    } else {
                        "No matching files"
                    },
                    DIM,
                ));
            });
        }
        let mut area =
            ScrollArea::vertical().id_salt(("tree", self.all, !self.filter.trim().is_empty()));
        if self.reset_scroll && !self.filtering {
            area = area.vertical_scroll_offset(0.);
            self.reset_scroll = false;
        }
        area.auto_shrink([false, false])
            .show_rows(ui, 27., self.rows.len(), |ui, range| {
                for i in range {
                    let row = &self.rows[i];
                    let (r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 27.), Sense::hover());
                    let hover = ui.rect_contains_pointer(r);
                    // Register distinct hit regions even before hover so the
                    // first press goes to the right action on a fast pointer.
                    let id = ui.scope_id().with(("tree-row", &row.path, row.folder));
                    let (body, reveal) = r.split_left_right_at_x(r.right() - 30.);
                    let (body, open) = body
                        .split_left_right_at_x(body.right() - if row.folder { 0. } else { 26. });
                    let res = ui.interact(body, id, Sense::click());
                    let reveal = ui.interact(reveal, id.with("reveal"), Sense::click());
                    let open = (!row.folder)
                        .then(|| ui.interact(open, id.with("current"), Sense::click()));
                    let active =
                        !row.folder && self.current.as_ref().is_some_and(|h| h.path == row.path);
                    let paint = ui.painter();
                    let ink = self.foil.row(paint, Surface::File, r, active, hover);
                    let at = |x| pos2(r.left() + x, r.center().y);
                    let x = 14. + 14. * row.indent.min(10) as f32;
                    let ch = s.changes.get(&row.path);
                    if active && self.loading {
                        Spinner::new()
                            .color(ink.accent)
                            .paint_at(ui, Rect::from_center_size(at(x + 4.), Vec2::splat(15.)));
                    } else if !row.folder {
                        self.icons.file(paint, &row.path, at(x + 4.), ink.dim);
                    }
                    let mut end = r.right() - 12.;
                    if row.folder {
                        self.icons.paint(
                            paint,
                            if row.open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            at(x + 4.),
                            15.,
                            ink.dim,
                        );
                    }
                    if hover {
                        if self.icons.row_action(
                            ui,
                            reveal,
                            Icon::FolderOpen,
                            "Reveal in file explorer",
                        ) {
                            selected = Some((row.path.clone(), Action::Reveal));
                        }
                        if let Some(open) = open {
                            let (icon, title, mode) = if ch.is_some_and(|c| c.kind == 'D') {
                                (Icon::FileClock, "Open in Previous", Mode::Previous)
                            } else {
                                (Icon::FileText, "Open in Current", Mode::Current)
                            };
                            if self.icons.row_action(ui, open, icon, title) {
                                selected = Some((row.path.clone(), Action::Open(mode)));
                            }
                        }
                        end = body.right() - 4.;
                    } else if row.folder {
                        let count = if self.all && row.changed > 0 {
                            format!("{}/{}", row.changed, row.count)
                        } else {
                            row.count.to_string()
                        };
                        end = paint
                            .text(
                                pos2(end, r.center().y),
                                Align2::RIGHT_CENTER,
                                count,
                                FontId::monospace(11.5),
                                if row.changed > 0 { ink.accent } else { ink.dim },
                            )
                            .left()
                            - 8.;
                    } else if let Some(ch) = ch {
                        let color = match ch.kind {
                            'D' => ink.minus,
                            'A' => ink.plus,
                            _ => ink.accent,
                        };
                        let icon = match ch.kind {
                            'D' => Icon::Minus,
                            'A' => Icon::Plus,
                            'R' => Icon::ArrowRightLeft,
                            _ => Icon::Pencil,
                        };
                        self.icons
                            .paint(paint, icon, pos2(end - 6., r.center().y), 16., color);
                        end -= 22.;
                        if let Some(c) = self.stats.get(&row.path) {
                            for (n, sign, col) in
                                [(c.minus, "−", ink.minus), (c.plus, "+", ink.plus)]
                            {
                                if n > 0 {
                                    end = paint
                                        .text(
                                            pos2(end, r.center().y),
                                            Align2::RIGHT_CENTER,
                                            format!("{sign}{n}"),
                                            FontId::monospace(11.5),
                                            col,
                                        )
                                        .left()
                                        - 6.;
                                }
                            }
                        } else if ch.deferred {
                            self.icons.paint(
                                paint,
                                Icon::Ellipsis,
                                pos2(end - 8., r.center().y),
                                14.,
                                ink.dim,
                            );
                            end -= 22.;
                        }
                    }
                    if !hover && !row.folder && self.moves.contains_key(&row.path) {
                        self.icons.paint(
                            paint,
                            Icon::Waypoints,
                            pos2(end - 7., r.center().y),
                            15.,
                            ink.accent,
                        );
                        end -= 20.;
                    }
                    let color = if active || ch.is_some() || row.changed > 0 {
                        ink.fg
                    } else {
                        ink.dim
                    };
                    let mut clip = r;
                    clip.max.x = end;
                    paint.with_clip_rect(clip).text(
                        at(x + 18.),
                        Align2::LEFT_CENTER,
                        &row.name,
                        FontId::proportional(13.5),
                        color,
                    );
                    if res.clicked() {
                        selected = Some((
                            row.path.clone(),
                            if row.folder {
                                Action::Toggle
                            } else {
                                Action::Open(self.preferred_mode)
                            },
                        ));
                    }
                    if !res.hovered() {
                        continue;
                    }
                    res.on_hover_text(if let Some(c) = ch {
                        let state = match c.kind {
                            'A' => "Added",
                            'D' => "Deleted",
                            'R' => "Renamed",
                            'M' => "Modified",
                            'U' => "Unmerged",
                            _ => "Changed",
                        };
                        let mut tip = format!("{state}   {}", row.path);
                        if let Some(links) = self.moves.get(&row.path) {
                            for link in links.iter().take(6) {
                                tip.push('\n');
                                tip.push_str(&link.label());
                            }
                            if links.len() > 6 {
                                tip.push_str(&format!("\n+ {} more", links.len() - 6));
                            }
                        }
                        tip
                    } else {
                        row.path.clone()
                    });
                }
            });
        if let Some((p, action)) = selected {
            match action {
                Action::Open(mode) => self.open(Hit::file(p), mode),
                Action::Reveal => self.jobs.reveal(s.root.clone(), p),
                Action::Toggle => {
                    let toggled = if self.filter.trim().is_empty() {
                        &mut self.toggled
                    } else {
                        &mut self.collapsed
                    };
                    if !toggled.insert(p.clone()) {
                        toggled.remove(&p);
                    }
                    if self.filtering {
                        self.filter();
                    } else {
                        self.rows = self.tree.rows(toggled, self.all);
                    }
                }
            }
        }
    }
    fn viewer(&mut self, ui: &mut Ui) {
        let Some(hit) = self.current.clone() else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.38);
                if self.busy {
                    ui.spinner();
                    ui.label(label("Reading changes…", DIM));
                } else if !self.problem.is_empty() {
                    ui.label(label(&self.problem, MINUS));
                    if button(ui, "Edit comparison", true).clicked() {
                        self.dialog(Dialog::Base)
                    }
                } else {
                    ui.label(
                        RichText::new(if self.s.as_ref().is_some_and(|s| s.changes.is_empty()) {
                            "No changes"
                        } else {
                            "Select a file"
                        })
                        .size(20.),
                    );
                    ui.add_space(8.);
                    if button(ui, hint(ui, "Open file", keys::FILES), true).clicked() {
                        self.dialog(Dialog::Paths)
                    }
                }
            });
            return;
        };
        let change = self.s.as_ref().and_then(|s| s.changes.get(&hit.path));
        let only = change.and_then(|c| Mode::only(c.kind));
        let old = change
            .and_then(|c| c.old.clone())
            .unwrap_or_else(|| hit.path.clone());
        let mut options = self.view.options;
        let mut mode = self.view.mode;
        let path = if mode == Mode::Previous {
            &old
        } else {
            &hit.path
        };
        let p = if mode == Mode::Compare && old != hit.path {
            format!("{}   (from {old})", hit.path)
        } else {
            path.clone()
        };
        let info = match &self.doc {
            Some(Ok(doc)) => doc.info(options),
            Some(Err(_)) => {
                let file = FileType::for_path(path);
                (file, options.resolve(file), "")
            }
            None => (FileType::default(), options.format, ""),
        };
        let detected = info.1;
        let mut toggle = None;
        let links = viewer::links(&self.moves, &hit.path, detected);
        let mut follow = None;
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
                    ComboBox::from_id_salt("mode")
                        .selected_text(format!("{mode:?}"))
                        .width(100.)
                        .show_ui(ui, |ui| {
                            for choice in [Mode::Previous, Mode::Compare, Mode::Current] {
                                ui.selectable_value(&mut mode, choice, format!("{choice:?}"));
                            }
                        });
                } else {
                    for (choice, title) in [
                        (Mode::Current, "Current"),
                        (Mode::Compare, "Compare"),
                        (Mode::Previous, "Previous"),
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
                if self.view.mode == Mode::Compare {
                    let (r, _) = ui.allocate_exact_size(vec2(1., 18.), Sense::hover());
                    ui.painter()
                        .vline(r.center().x, r.y_range(), Stroke::new(1., BORDER));
                    ui.add_space(6.);
                }
                if self.view.mode == Mode::Compare
                    && let Some(Ok(Document::Text(t))) = &self.doc
                {
                    if !compact {
                        if self
                            .icons
                            .button(ui, Icon::ArrowDown, "", false)
                            .on_hover_text(hint(ui, "Next change", keys::NEXT_CHANGE))
                            .clicked()
                        {
                            self.view.step(t, false);
                        }
                        if self
                            .icons
                            .button(ui, Icon::ArrowUp, "", false)
                            .on_hover_text(hint(ui, "Previous change", keys::PREVIOUS_CHANGE))
                            .clicked()
                        {
                            self.view.step(t, true);
                        }
                    }
                    for (split, title) in [(true, "Split"), (false, "Unified")] {
                        if self
                            .icons
                            .button(
                                ui,
                                if split { Icon::Columns2 } else { Icon::Rows2 },
                                if compact { "" } else { title },
                                self.view.split == split,
                            )
                            .on_hover_text(title)
                            .clicked()
                            && self.view.split != split
                        {
                            self.view.change_split(t, split);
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
                    if self.view.mode == Mode::Compare {
                        ui.add_space(6.);
                    }
                    if detected.is_text()
                        && self
                            .icons
                            .button(ui, Icon::TextWrap, "", self.view.wrap)
                            .on_hover_text(hint(ui, "Wrap lines", keys::WRAP))
                            .clicked()
                    {
                        self.view.wrap = !self.view.wrap;
                    }
                    if self
                        .icons
                        .button(ui, Icon::Map, "", self.view.minimap)
                        .on_hover_text("Toggle minimap")
                        .clicked()
                    {
                        self.view.minimap = !self.view.minimap;
                    }
                }
                if let Some(Ok(Document::Images(pics))) = &self.doc
                    && pics.pics.iter().all(Option::is_some)
                {
                    if button(ui, "Wipe", self.view.wipe).clicked() {
                        self.view.wipe = true;
                    }
                    if button(ui, "Side by side", !self.view.wipe).clicked() {
                        self.view.wipe = false;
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
                        ui.add_space(14.);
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
                                .on_hover_text(format!("{p}\nClick to copy path"));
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
        if let Some(link) = follow {
            let line = link.there.start;
            self.follow(link, line);
            return;
        }
        if mode != self.view.mode {
            self.preferred_mode = mode;
            self.change_mode(mode);
        }
        if options != self.view.options {
            self.interpret(options);
        }
        if self.view.find.open
            && let Some(Ok(Document::Text(t))) = &self.doc
        {
            let split = self.view.split && self.view.mode == Mode::Compare;
            self.view
                .find
                .bar(ui, &self.icons, &mut self.jobs, t, split);
        }
        if let Some(Ok(Document::Text(t))) = &self.doc
            && let Some(book) = &t.book
            && let Some(page) = self.view.find.destination()
            && !self.loading
        {
            self.load(Some((book.clone(), page)));
        }
        match &mut self.doc {
            Some(Ok(Document::Text(t))) => {
                let was_hovering = self.view.hover.as_ref().is_some_and(|h| h.requested);
                if let Some(pos) = self.view.show(
                    ui,
                    t,
                    &hit,
                    &old,
                    viewer::links(&self.moves, &hit.path, detected),
                    self.dialog.is_none() && !self.transfer.modal(),
                ) && let Some(s) = self.s.clone()
                {
                    self.close();
                    self.lookup = Some(Lookup {
                        word: pos.word.clone(),
                        since: Instant::now(),
                        message: None,
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(150));
                    self.jobs.definition(s, pos);
                } else {
                    if was_hovering && !self.view.hover.as_ref().is_some_and(|h| h.requested) {
                        self.jobs.cancel_hover();
                    }
                    if let Some(hover) = &mut self.view.hover
                        && !hover.requested
                        && !self.loading
                        && self.lookup.is_none()
                        && let Some(s) = &self.s
                        && s.right.is_none()
                    {
                        let wait = Duration::from_millis(250).saturating_sub(hover.since.elapsed());
                        if wait.is_zero() {
                            hover.requested = true;
                            self.jobs.hover(s.clone(), hover.target.clone());
                        } else {
                            ui.ctx().request_repaint_after(wait);
                        }
                    }
                }
            }
            Some(Ok(Document::Json(explorer))) => {
                let active = self.dialog.is_none() && !self.transfer.modal();
                let selected = explorer.selected();
                let source = explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                if explorer.selected() != selected || source.is_some() {
                    self.json_paths
                        .insert(hit.path.clone(), explorer.remember());
                }
                if let Some((line, base)) = source {
                    self.open(
                        Hit {
                            line: Some(line),
                            ..Hit::file(hit.path)
                        },
                        if base { Mode::Previous } else { self.view.mode },
                    );
                }
            }
            Some(Ok(Document::Images(pics))) => {
                let page = pics.pdf.as_ref().and_then(|pdf| {
                    viewer::pdf_controls(ui, &self.icons, pdf, self.dialog.is_none(), self.loading)
                });
                images(
                    ui,
                    &pics.pics,
                    &mut self.view,
                    &mut self.jobs.svg,
                    &mut self.vectors,
                    &self.icons,
                );
                if let Some(page) = page {
                    self.block = page;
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
        if let Some((link, line)) = self.view.follow.take() {
            self.follow(link, line);
            return;
        }
        if std::mem::take(&mut self.view.copying)
            && let Some(s) = self.view.selection
            && let Some(Ok(Document::Text(t))) = &self.doc
        {
            self.transfer.start(
                ui.ctx(),
                t.clone(),
                s,
                self.view.split && self.view.mode == Mode::Compare,
            );
        }
        let turn = std::mem::take(&mut self.view.turn);
        if !self.loading
            && let Some(target) = self.view.paging.target
            && let Some(Ok(Document::Text(t))) = &self.doc
            && let Some(book) = &t.book
        {
            if target.page == t.page {
                self.view.paging.landing = Some(target.position);
                self.view.paging.target = None;
                ui.ctx().request_repaint();
            } else {
                self.load(Some((book.clone(), target.page)));
            }
        } else if turn != 0
            && !self.loading
            && let Some(Ok(Document::Text(t))) = &self.doc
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
                self.view.landing = None;
            }
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let lookup = self
            .lookup
            .as_ref()
            .filter(|n| n.message.is_some() || n.since.elapsed() >= Duration::from_millis(140));
        let indexing = match &self.doc {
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
        // The empty viewer already shows comparison errors.
        let error = self.current.is_some() && !self.problem.is_empty();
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
                        ui.add(Label::new(label(&self.problem, MINUS)).truncate())
                            .on_hover_text(&self.problem);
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

    fn modal(&mut self, ctx: &Context, d: Dialog) {
        if d == Dialog::Viewer {
            self.viewer_picker(ctx);
            return;
        }
        let mut pick = None;
        let mut switch = None;
        let mut apply = false;
        let key = |k| ctx.input(|i| i.key_pressed(k));
        let id = Id::unique("chooser");
        let definitions = d == Dialog::Definition;
        let frame = Frame::new()
            .fill(POPUP)
            .inner_margin(if d == Dialog::Projects { 10 } else { 18 })
            .corner_radius(10)
            .stroke(Stroke::new(1., BORDER));
        let projects = d == Dialog::Projects;
        let revision = matches!(d, Dialog::Base | Dialog::Target);
        let anchor = if revision {
            self.revision_button
        } else {
            self.project_button
        };
        let contents = |ui: &mut Ui| {
            let width = (ctx.content_rect().width() - 90.).clamp(
                360.,
                if revision {
                    860.
                } else if projects {
                    400.
                } else if definitions {
                    480.
                } else {
                    700.
                },
            );
            ui.set_width(width);
            let title = match d {
                Dialog::Base => "Comparison base",
                Dialog::Target => "Comparison target",
                Dialog::Trees => "Switch worktree",
                Dialog::Projects => "Recent projects",
                Dialog::Paths => "Go to file",
                Dialog::Content => "Search in files",
                Dialog::Definition => "Go to definition",
                Dialog::Viewer => unreachable!(),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(17.).strong());
                if d == Dialog::Content && ui.checkbox(&mut self.fuzzy, "Fuzzy").changed() {
                    self.search();
                }
                if d == Dialog::Definition {
                    ui.label(label(&self.query, ACCENT));
                }
                if self.searching {
                    ui.spinner();
                }
            });
            ui.add_space(6.);
            if revision {
                let base = d == Dialog::Base;
                let input = if base {
                    &mut self.draft.base
                } else {
                    &mut self.draft.target
                };
                let mut field = TextEdit::singleline(input)
                    .hint_text(if base {
                        "Branch, tag or commit"
                    } else {
                        "Working tree"
                    })
                    .margin(7)
                    .desired_width(width)
                    .show(ui);
                if self.focus {
                    field.response.request_focus();
                    field
                        .state
                        .cursor
                        .set_char_range(Some(text::CCursorRange::select_all(&field.galley)));
                    field.state.store(ui.ctx(), field.response.id);
                    self.focus = false;
                }
                if field.response.changed() {
                    self.query = input.trim().to_lowercase();
                }
                ui.horizontal(|ui| {
                    if base {
                        ui.checkbox(&mut self.draft.merge, "Use merge base");
                    } else if button(ui, "Working tree", input.is_empty()).clicked() {
                        input.clear();
                        apply = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !base || !input.trim().is_empty() {
                            apply |= self
                                .icons
                                .button(ui, Icon::CornerDownLeft, "Apply", true)
                                .clicked()
                                || key(Key::Enter);
                        }
                    });
                });
                let matches: Vec<_> = self
                    .revisions
                    .iter()
                    .filter(|(r, detail)| {
                        self.query.is_empty()
                            || r.to_lowercase().contains(&self.query)
                            || detail.to_lowercase().contains(&self.query)
                    })
                    .collect();
                ui.spacing_mut().item_spacing.y = 0.;
                let height = (ctx.content_rect().bottom() - ui.cursor().top() - 38.).max(80.);
                ScrollArea::vertical()
                    .id_salt(("refs", base, &self.query))
                    .min_scrolled_height((matches.len() as f32 * 26.).min(height))
                    .max_height(height)
                    .show_rows(ui, 26., matches.len(), |ui, range| {
                        let selected = range.clone().find(|&i| *input == matches[i].0);
                        for i in range {
                            let (name, info) = matches[i];
                            let (rect, res) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 26.),
                                Sense::click(),
                            );
                            let p = ui.painter().with_clip_rect(rect);
                            let ink = self.foil.row(
                                &p,
                                Surface::Picker,
                                rect,
                                selected == Some(i),
                                res.hovered(),
                            );
                            let p = p.with_clip_rect(rect.shrink2(vec2(8., 0.)));
                            p.text(
                                rect.left_center() + vec2(8., 0.),
                                Align2::LEFT_CENTER,
                                short(name, 29),
                                FontId::monospace(13.),
                                ink.fg,
                            );
                            let x = rect.left() + if name.len() <= 12 { 124. } else { 264. };
                            p.text(
                                pos2(x, rect.center().y),
                                Align2::LEFT_CENTER,
                                info,
                                FontId::proportional(13.),
                                ink.dim,
                            );
                            if res.on_hover_text(format!("{name}    {info}")).clicked() {
                                input.clone_from(name);
                                apply = true;
                            }
                        }
                    });
                return;
            }
            if d != Dialog::Definition {
                let hint = match d {
                    Dialog::Paths => "File name or path, optionally :line",
                    Dialog::Projects => "Filter projects",
                    Dialog::Trees => "Branch or path",
                    _ => "Search this revision",
                };
                let r = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .desired_width(width)
                        .hint_text(hint)
                        .margin(8),
                );
                if self.focus {
                    r.request_focus();
                    self.focus = false;
                }
                if projects && r.has_focus() {
                    self.hover_projects = false;
                }
                if r.changed() {
                    self.chosen = 0;
                    if matches!(d, Dialog::Content | Dialog::Paths) {
                        self.search();
                    }
                }
            }
            let query = self.query.to_lowercase();
            let projects: Vec<_> = self
                .projects
                .iter()
                .filter(|p| p.to_string_lossy().to_lowercase().contains(&query))
                .collect();
            if d == Dialog::Projects
                && !self.searching
                && (self
                    .icons
                    .button(ui, Icon::FolderOpen, "Open folder…", false)
                    .clicked()
                    || (projects.is_empty() && key(Key::Enter)))
            {
                self.search_error.clear();
                self.searching = true;
                self.hover_projects = false;
                self.jobs
                    .folder(self.root.parent().unwrap_or(&self.root).to_owned());
            }
            let matching: Vec<_> = self
                .trees_list
                .iter()
                .filter(|w| {
                    format!("{} {}", w.branch, w.root.display())
                        .to_lowercase()
                        .contains(&self.query.to_lowercase())
                })
                .collect();
            let count = if d == Dialog::Projects {
                projects.len()
            } else if d == Dialog::Trees {
                matching.len()
            } else {
                self.hits.len()
            };
            let nav = key(Key::ArrowDown) || key(Key::ArrowUp);
            if key(Key::ArrowDown) {
                self.chosen += 1;
            }
            if key(Key::ArrowUp) {
                self.chosen = self.chosen.saturating_sub(1);
            }
            self.chosen = self.chosen.min(count.saturating_sub(1));
            if !self.search_error.is_empty() {
                ui.label(label(&self.search_error, MINUS));
            } else if count == 0 && !self.searching && !self.query.is_empty() {
                ui.label(label("No matches", DIM));
            }
            let height = if d == Dialog::Paths { 30. } else { 48. };
            ui.spacing_mut().item_spacing.y = 0.;
            let mut list = ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 225.).min(if definitions {
                    240.
                } else {
                    480.
                }))
                .id_salt(("hits", d as u8));
            if nav {
                list = list.vertical_scroll_offset(self.chosen.saturating_sub(4) as f32 * height);
            }
            list.show_rows(ui, height, count, |ui, range| {
                for i in range {
                    let (rect, response) =
                        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
                    let painter = ui.painter().with_clip_rect(rect);
                    let ink = self.foil.row(
                        &painter,
                        Surface::Picker,
                        rect,
                        self.chosen == i,
                        response.hovered(),
                    );
                    let painter = painter.with_clip_rect(rect.shrink2(vec2(8., 0.)));
                    let chosen = response.clicked() || (key(Key::Enter) && i == self.chosen);
                    let (top, bottom) = if d == Dialog::Projects {
                        let path = projects[i];
                        if chosen && !self.searching {
                            if path.is_dir() {
                                switch = Some(path.clone());
                            } else {
                                self.search_error = "Project folder is no longer available".into();
                            }
                        }
                        (
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string(),
                            path.display().to_string(),
                        )
                    } else if d == Dialog::Trees {
                        let w = matching[i];
                        if chosen {
                            switch = Some(w.root.clone());
                        }
                        (
                            format!("{}     {}", w.branch, w.summary),
                            w.root.display().to_string(),
                        )
                    } else {
                        let h = &self.hits[i];
                        if chosen {
                            pick = Some(h.clone());
                        }
                        let name = if let Some(n) = h.line {
                            format!("{}:{}", h.path, n + 1)
                        } else {
                            h.path.clone()
                        };
                        if d == Dialog::Paths {
                            (short(&name, (width / 8.) as usize), String::new())
                        } else {
                            (h.preview.clone(), name)
                        }
                    };
                    painter.text(
                        rect.left_top() + vec2(10., 14.),
                        Align2::LEFT_CENTER,
                        top,
                        FontId::monospace(13.),
                        ink.fg,
                    );
                    painter.text(
                        rect.left_top() + vec2(10., 34.),
                        Align2::LEFT_CENTER,
                        short(&bottom, 88),
                        FontId::proportional(12.),
                        ink.dim,
                    );
                }
            });
            if count > 0 && d != Dialog::Projects {
                ui.add_space(7.);
                ui.label(label(
                    format!(
                        "{} of {}      Up / Down   Navigate       Enter   Open       Esc   Close",
                        self.chosen + 1,
                        count
                    ),
                    DIM,
                ));
            }
        };
        let close = if projects || revision {
            let menu = Area::new(Id::unique("anchored-picker").with(d as u8))
                .order(Order::Foreground)
                .movable(false)
                .fade_in(false)
                .fixed_pos(anchor.left_bottom() + vec2(0., 3.))
                .show(ctx, |ui| frame.show(ui, contents))
                .response;
            let (pointer, pressed) =
                ctx.input(|i| (i.pointer.hover_pos(), i.pointer.any_pressed()));
            let inside = pointer
                .is_some_and(|p| anchor.expand(4.).contains(p) || menu.rect.expand(4.).contains(p));
            if menu.contains_pointer() && pressed {
                self.hover_projects = false;
            }
            key(Key::Escape) || (!inside && (self.hover_projects || pressed))
        } else {
            Modal::new(id)
                .area(Modal::default_area(id).fade_in(false))
                .backdrop_color(Color32::from_black_alpha(if definitions {
                    24
                } else {
                    100
                }))
                .frame(frame)
                .show(ctx, contents)
                .should_close()
        };
        if let Some(path) = switch {
            let cmp = remembered(&path);
            self.switch(ctx, path, cmp);
        } else if apply {
            self.save = true;
            if d == Dialog::Base {
                self.draft.base = self.draft.base.trim().into();
            } else {
                self.draft.target = self.draft.target.trim().into();
            }
            self.switch(ctx, self.root.clone(), self.draft.clone());
        } else if let Some(hit) = pick {
            self.open(hit, self.preferred_mode)
        } else if close {
            self.close();
        }
    }
}
pub(crate) fn change_summary(s: &Snapshot, stats: &Stats) -> String {
    let files = s.changes.len();
    let mut text = match files {
        0 => return "No changed files".into(),
        1 => "1 changed file".into(),
        _ => format!("{files} changed files"),
    };
    if stats.is_empty() {
        text.push_str("\nLine counts unavailable");
    } else {
        if stats.len() < files {
            text = format!("{} of {text}", stats.len());
        }
        let (plus, minus) = stats
            .values()
            .fold((0, 0), |(p, m), c| (p + c.plus, m + c.minus));
        text = format!("Line totals for {text}\nAdded   {plus}     Removed   {minus}");
    }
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
        if self.wheel != Vec2::ZERO {
            ctx.input_mut(|input| input.smooth_scroll_delta = std::mem::take(&mut self.wheel));
            ctx.request_repaint();
        }
        self.receive(&ctx);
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
        Panel::left("sidebar")
            .default_size(314.)
            .size_range(220.0..=560.)
            .frame(Frame::new().fill(PANEL))
            .show(ui, |ui| self.sidebar(ui));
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
