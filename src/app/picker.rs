use super::*;
use crate::revisions::{Choice, History, Kind, Node, Row};

const HEIGHT: f32 = 30.;
const BLUE: Color32 = Color32::from_rgb(141, 211, 251);
const GOLD: Color32 = Color32::from_rgb(247, 201, 145);

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab {
    #[default]
    Graph,
    Branches,
    Fetched,
    Tags,
}

#[derive(Default)]
pub(super) struct Picker {
    history: History,
    start: Option<(String, String)>,
    tab: Tab,
    loaded: bool,
    checking: bool,
    error: String,
    matches: Vec<usize>,
    selected: Option<usize>,
    reset: bool,
}

// An expression that only Git can read, such as HEAD~2 or :/fix typo.
// A message often has a colon too, as in "fix: typo".
fn spells_revision(text: &str) -> bool {
    text.contains(['^', '~'])
        || text.contains("@{")
        || text.contains(':') && (text.starts_with(':') || !text.contains(": "))
        || text.starts_with("refs/")
}

// A name has no spaces, so words that aren't found lead nowhere.
fn resolvable(text: &str) -> bool {
    !text.is_empty() && (spells_revision(text) || !text.contains(char::is_whitespace))
}

impl Picker {
    fn header(&self, ui: &mut Ui, kind: Pick, cmp: &Compare) -> (Pick, Tab) {
        let both = kind == Pick::Range || self.start.is_some();
        let start = if both { Pick::Range } else { Pick::After };
        let mut next = ui.input_mut(|i| {
            if keys::consume(i, keys::TARGET) && kind != Pick::Range {
                Pick::Through
            } else if keys::consume(i, keys::BASE) {
                start
            } else {
                kind
            }
        });
        let mut picker_tab = self.tab;
        let mut tabs = |ui: &mut Ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (tab, name) in [
                    (Tab::Tags, "Tags"),
                    (Tab::Fetched, "Last fetched"),
                    (Tab::Branches, "Local branches"),
                    (Tab::Graph, "Graph"),
                ] {
                    let response = button(ui, name, picker_tab == tab);
                    if response.clicked() {
                        picker_tab = tab;
                    }
                    if tab == Tab::Fetched {
                        response.on_hover_text(
                            "Remote-tracking branches stored in this repository. No server request.",
                        );
                    }
                }
            });
        };
        let wide = ui.available_width() > 780.;
        ui.horizontal(|ui| {
            if kind == Pick::Range {
                ui.label(RichText::new("Choose start").size(16.).strong());
                ui.label(label("→   Choose end", DIM));
            } else if kind.range() {
                let first = if crate::git::branch_ref(&cmp.base) {
                    "Branch point with"
                } else {
                    "Start after"
                };
                for (pick, title, rev, shortcut) in [
                    (start, first, &cmp.base, keys::BASE),
                    (Pick::Through, "Through", &cmp.target, keys::TARGET),
                ] {
                    if both && pick == Pick::Through {
                        ui.label(RichText::new("→   Choose end").size(16.).strong());
                        break;
                    }
                    let rev = crate::git::ref_label(rev);
                    let room = ui.available_width() - measure(ui, title) - 40.;
                    let name = fit(ui, rev, room.min(109.));
                    if button(ui, format!("{title}  {name}"), pick == kind)
                        .on_hover_text(hint(ui, &format!("{title} {rev}"), shortcut))
                        .clicked()
                    {
                        next = pick;
                    }
                }
            } else {
                let title = if kind == Pick::Commit {
                    "One commit"
                } else {
                    "Browse a snapshot"
                };
                ui.label(RichText::new(title).size(16.).strong());
            }
            if !self.loaded || self.checking {
                spinner(ui, 14.);
            }
            if wide {
                tabs(ui);
            }
        });
        if !wide {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.;
                ui.spacing_mut().button_padding.x = 5.;
                tabs(ui);
            });
        }
        (next, picker_tab)
    }

    fn filter(&mut self, text: &str) {
        let text = text.trim();
        let id = text.to_lowercase();
        let words = Words::new(text);
        self.matches.clear();
        self.selected = None;
        let rows = &self.history.rows;
        let len = self.history.graph_len();
        if self.tab != Tab::Graph || !words.is_empty() {
            self.matches.extend((len..rows.len()).filter(|&i| {
                let r = &rows[i];
                // Next to its branches, the graph lists the commit itself.
                let subject = match self.tab {
                    Tab::Graph => "",
                    _ => &r.subject,
                };
                let kind = match self.tab {
                    Tab::Graph => true,
                    Tab::Branches => r.name.starts_with("refs/heads/"),
                    Tab::Fetched => r.name.starts_with("refs/remotes/"),
                    Tab::Tags => r.kind == Kind::Tag,
                };
                kind && words.matches([r.title(), subject])
            }));
        }
        if self.tab == Tab::Graph {
            self.matches.extend((0..len).filter(|&i| {
                let r = &rows[i];
                r.kind == Kind::Commit && r.oid.starts_with(&id)
                    || words.matches([r.title(), &r.author])
            }));
        }
        if text.is_empty() || spells_revision(text) {
            return;
        }
        // Show exactly what Enter will use. A disabled exact match must not
        // silently resolve to a different branch with a similar name.
        let hex = id.len() >= 4 && id.bytes().all(|b| b.is_ascii_hexdigit());
        self.selected = (0..self.matches.len()).min_by_key(|&i| {
            let row = &rows[self.matches[i]];
            if row.kind != Kind::Commit && row.title() == text {
                0
            } else if hex && row.kind == Kind::Commit && row.oid.starts_with(&id) {
                1
            } else if row.disabled.is_none() {
                2
            } else {
                3
            }
        });
    }

    fn step(&self, down: bool, anchor: Option<usize>) -> Option<usize> {
        let valid = |&i: &usize| self.history.rows[self.matches[i]].disabled.is_none();
        let at = self.selected.or(anchor);
        let next = if down {
            (at.map_or(0, |i| i + 1)..self.matches.len()).find(valid)
        } else {
            (0..at.unwrap_or(self.matches.len())).rev().find(valid)
        };
        next.or(self.selected)
    }

    fn submit(&self, query: &str) -> Option<String> {
        if let Some(i) = self.selected {
            let row = &self.history.rows[self.matches[i]];
            return row.disabled.is_none().then(|| row.name.clone());
        }
        let query = query.trim();
        resolvable(query).then(|| query.to_owned())
    }

    fn hint(&self, pick: Pick, hover: Option<usize>, query: &str) -> (String, Color32) {
        if !self.error.is_empty() {
            return (self.error.clone(), MINUS);
        }
        let choice = hover.or_else(|| self.selected.map(|i| self.matches[i]));
        let row = choice.map(|i| &self.history.rows[i]);
        if let Some(reason) = row.and_then(|r| r.disabled) {
            return (reason.into(), DIM);
        }
        if (self.matches.is_empty() || row.is_none() && !query.trim().is_empty()) && self.loaded {
            return (
                if resolvable(query.trim()) {
                    "Press Enter to resolve this revision with Git"
                } else {
                    "No matching revisions"
                }
                .into(),
                DIM,
            );
        }
        let hint = match pick {
            Pick::Snapshot if row.is_some_and(|r| r.name.starts_with("refs/remotes/")) => {
                "Browse the version from the last local fetch. No server request."
            }
            Pick::Snapshot if row.is_some_and(|r| r.kind == Kind::Commit) => {
                "Browse all files at this fixed commit."
            }
            Pick::Snapshot => {
                "Browse the full tree. A branch label follows the local ref, a commit row stays fixed."
            }
            Pick::Commit if row.is_some_and(|r| r.node.merge) => {
                "Only this merge · compare with its first parent"
            }
            Pick::Commit => {
                "Only the selected commit · compare it with its first parent, or an empty tree for the first commit"
            }
            Pick::Range | Pick::After if row.is_some_and(|r| r.kind == Kind::Index) => {
                "Only unstaged changes · compare what is staged with what is on disk"
            }
            Pick::After | Pick::Through if let Some(start) = row.and_then(|r| r.split) => {
                let at = &self.history.rows[start];
                return (
                    format!(
                        "Start after the split at {}   ·   {}",
                        crate::git::ref_label(&at.oid),
                        at.title()
                    ),
                    BLUE,
                );
            }
            Pick::Range if row.is_none() => {
                "Choose the last commit to leave out. Then choose the final version to include."
            }
            Pick::Range | Pick::After => {
                "Exclude the selected commit. A branch label starts after the last shared commit."
            }
            Pick::Through if row.is_some_and(|r| r.kind == Kind::Index) => {
                "Include staged changes. Leave unstaged edits and untracked files out."
            }
            Pick::Through if row.is_some_and(|r| r.kind == Kind::Worktree) => {
                "Include staged changes, unstaged edits and untracked files."
            }
            Pick::Through => {
                "Include the selected commit. A branch label follows its latest commit."
            }
        };
        (hint.into(), DIM)
    }
}

fn graph(p: &Painter, rect: Rect, step: f32, row: &Row, selected: bool) {
    let Node {
        lane,
        color,
        merge,
        tip,
        lines,
    } = &row.node;
    let palette = [
        ACCENT,
        BLUE,
        GOLD,
        Color32::from_rgb(234, 167, 223),
        Color32::from_rgb(120, 215, 201),
    ];
    let x = |n: usize| rect.left() + 17. + n as f32 * step;
    let mid = rect.center().y;
    let ink = palette[color % palette.len()];
    let center = pos2(x(*lane), mid);
    if !tip {
        p.line_segment([pos2(center.x, rect.top()), center], Stroke::new(1.7, ink));
    }
    for &(from, to, c) in lines {
        let start = if from == *lane { mid } else { rect.top() };
        let stroke = Stroke::new(1.7, palette[c % palette.len()]);
        if from == to {
            p.vline(x(from), start..=rect.bottom(), stroke);
        } else {
            let y = (start + rect.bottom()) * 0.5;
            p.add(epaint::CubicBezierShape::from_points_stroke(
                [
                    pos2(x(from), start),
                    pos2(x(from), y),
                    pos2(x(to), y),
                    pos2(x(to), rect.bottom()),
                ],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
    }
    if selected {
        p.circle_stroke(center, 7.6, Stroke::new(1.2, FG));
    }
    if matches!(row.kind, Kind::Worktree | Kind::Index) || *merge {
        p.circle(center, 4.3, POPUP, Stroke::new(1.8, ink));
    } else {
        p.circle(center, 4.5, ink, Stroke::new(1.4, POPUP));
    }
}

fn badge(p: &Painter, left: Pos2, title: &str, color: Color32, selected: bool) -> Rect {
    let galley = p.layout_no_wrap(title.into(), FontId::proportional(11.5), color);
    let r = Rect::from_center_size(
        left + vec2(galley.size().x / 2. + 6., 0.),
        vec2(galley.size().x + 12., 20.),
    );
    p.rect_filled(
        r,
        4,
        color.gamma_multiply(if selected { 0.25 } else { 0.11 }),
    );
    if selected {
        p.rect_stroke(
            r,
            4,
            Stroke::new(1., color.gamma_multiply(0.7)),
            StrokeKind::Inside,
        );
    }
    p.galley(r.center() - galley.size() * 0.5, galley, color);
    r
}

struct List<'a> {
    history: &'a History,
    foil: &'a Foil,
    icons: &'a Icons,
    after: Option<&'a str>,
    through: Option<&'a str>,
    current: Option<&'a str>,
    pick: Pick,
    graph: bool,
    navigating: bool,
    pointer: bool,
}

impl List<'_> {
    // A branch label is its own hit target, even on a disabled commit.
    fn show_row(&self, ui: &mut Ui, index: usize, selected: bool) -> (Option<usize>, bool, bool) {
        let row = &self.history.rows[index];
        let (r, response) = picker_row(ui, HEIGHT);
        let p = ui.painter().with_clip_rect(r);
        let source = self.after == Some(&row.name);
        let target = self.through == Some(&row.name);
        let active = if self.graph {
            if self.pick == Pick::After {
                source
            } else {
                target
            }
        } else {
            self.current == Some(&row.name)
        };
        let ink = self.foil.row(
            &p,
            Surface::Picker,
            r,
            (selected || (active && !self.navigating)).then_some(response.id),
            self.pointer && response.hovered(),
        );
        let mut left = r.left_center();
        let y = left.y;
        let mut right = r.right() - 12.;
        let muted = Color32::from_rgb(117, 121, 147);
        let enabled = row.disabled.is_none();
        let fg = if enabled { ink.fg } else { muted };
        let dim = if enabled { ink.dim } else { muted };
        let mut hovered = (self.pointer && response.hovered()).then_some(index);
        if self.graph {
            // The text follows the last lane of its own row, so one busy
            // stretch of history doesn't indent all of it.
            let lanes = self.history.lanes.saturating_sub(1).max(1) as f32;
            let step = ((r.width() * 0.22 - 34.) / lanes).min(17.);
            graph(&p, r, step, row, active);
            left.x += 35. + row.node.last_lane() as f32 * step;
        } else {
            let icon = match row.kind {
                Kind::Worktree => Icon::FolderOpen,
                Kind::Tag => Icon::Tag,
                Kind::Branch => Icon::GitBranch,
                _ => Icon::GitCommitHorizontal,
            };
            self.icons.paint(&p, icon, left + vec2(17., 0.), 15., dim);
            left.x += 33.;
        }
        if !matches!(row.kind, Kind::Worktree | Kind::Index) {
            if r.width() >= 570. {
                p.text(
                    pos2(right, y),
                    Align2::RIGHT_CENTER,
                    row.date.short(),
                    FontId::proportional(12.),
                    dim,
                );
                right -= 116.;
            }
            p.text(
                pos2(right, y),
                Align2::RIGHT_CENTER,
                crate::git::ref_label(&row.oid),
                FontId::monospace(12.),
                dim,
            );
            right -= 79.;
            if r.width() >= 725.
                && row.kind == Kind::Commit
                && self.history.usual_author.as_ref() != Some(&row.author)
                && (!self.graph || row.labels.is_empty())
            {
                right -= 120.;
                p.text(
                    pos2(right, y),
                    Align2::LEFT_CENTER,
                    fit_at(ui, &row.author, 105., 12.),
                    FontId::proportional(12.),
                    dim,
                );
                right -= 12.;
            }
        }
        if (source || target) && self.pick.range() {
            // The bar previews a candidate range. Keep the existing
            // endpoints labelled even as the preview crosses them.
            let (title, color) = if target {
                ("Current end", BLUE)
            } else if self.through.is_none() {
                ("Excluded", GOLD)
            } else {
                ("Current start", GOLD)
            };
            left.x = badge(&p, left, title, color, false).right() + 6.;
        }
        if self.graph {
            for (j, &i) in row.labels.iter().enumerate() {
                let item = &self.history.rows[i];
                let color = match item.kind {
                    _ if item.disabled.is_some() => muted,
                    Kind::Branch => BLUE,
                    Kind::Tag => GOLD,
                    _ => ACCENT,
                };
                // Keep the subject readable even at a heavily tagged tip.
                let remaining = (row.labels.len() - j).min(3) as f32;
                let room = ((right - left.x - 210.) / remaining - 18.).min(150.);
                if room < 34. {
                    break;
                }
                let title = fit_at(ui, item.title(), room, 11.5);
                let over = response.hover_pos();
                let rect = badge(&p, left, &title, color, self.current == Some(&item.name));
                if self.pointer && over.is_some_and(|pos| rect.contains(pos)) {
                    hovered = Some(i);
                    p.rect_stroke(rect, 4, Stroke::new(1., color), StrokeKind::Inside);
                }
                left.x = rect.right() + 6.;
            }
        }
        let width = right - left.x;
        let title = if row.kind == Kind::Commit {
            row.title().to_string()
        } else {
            fit(ui, row.title(), width)
        };
        let mut job = text::LayoutJob::simple_singleline(title, FontId::proportional(13.), fg);
        if row.kind != Kind::Commit && !row.subject.is_empty() {
            job.append(
                &row.subject,
                16.,
                TextFormat::simple(FontId::proportional(12.5), dim),
            );
        }
        job.wrap = text::TextWrapping::truncate_at_width(width.max(0.));
        let galley = p.layout_job(job);
        p.galley(left - vec2(0., galley.size().y / 2.), galley, fg);
        let click = response.clicked();
        let details = response.secondary_clicked();
        if let Some(i) = hovered {
            let hit = &self.history.rows[i];
            let cursor = if hit.disabled.is_some() {
                CursorIcon::NotAllowed
            } else {
                CursorIcon::PointingHand
            };
            response.on_hover_cursor(cursor).on_hover_ui(|ui| {
                ui.set_max_width(520.);
                ui.label(label(hit.title(), FG));
                if !row.author.is_empty() {
                    ui.label(label(format!("{}  ·  {}", row.author, row.date.full), DIM));
                }
                if hit.kind != Kind::Commit && !hit.subject.is_empty() {
                    ui.label(label(&hit.subject, DIM));
                }
                if !matches!(hit.kind, Kind::Worktree | Kind::Index) {
                    ui.label(RichText::new(&hit.oid).monospace().size(12.).color(DIM));
                    ui.label(label("Right-click for commit details", DIM));
                }
                if let Some(reason) = hit.disabled {
                    ui.label(label(reason, MINUS));
                }
            });
        }
        (hovered, click, details)
    }
}

impl App {
    fn range_input(&self) -> Option<Compare> {
        if let Some((name, _)) = &self.picker.revisions.start {
            return Some(Compare::since(name));
        }
        let mut cmp = self.session.comparison()?.clone();
        // Before the first successful scan the automatic fork is unknown.
        if cmp.automatic() {
            cmp.base = "HEAD".into();
        }
        if cmp.base == crate::git::PARENT || cmp.snapshot_only() {
            cmp.base = self
                .session
                .s
                .as_ref()
                .and_then(|s| s.revision(true))
                .unwrap_or("HEAD")
                .into();
        }
        Some(cmp)
    }

    pub(super) fn revisions_loaded(&mut self, result: Result<History, String>) {
        let Some(Dialog::Revisions(pick)) = self.dialog else {
            return;
        };
        self.picker.revisions.loaded = true;
        self.picker.revisions.reset = true;
        match result {
            Ok(mut history) => {
                if let Some(cmp) = self.range_input() {
                    history.choose(&cmp, pick);
                }
                self.picker.revisions.history = history;
            }
            Err(error) => self.picker.revisions.error = error,
        }
    }

    pub(super) fn range_ready(&mut self, ctx: &Context, result: Result<Choice, String>) {
        self.picker.revisions.checking = false;
        match result {
            Ok(Choice::Commit(id)) => {
                let rows = &self.picker.revisions.history.rows;
                let subject = rows
                    .iter()
                    .find(|row| row.oid == id && !row.subject.is_empty())
                    .map(|row| row.subject.clone());
                self.inspect(ctx, id, subject, None);
            }
            Ok(Choice::Start { name, oid }) => {
                let cmp = Compare::since(&name);
                self.picker.revisions.history.set_start(&oid);
                self.picker.revisions.start = Some((name, oid));
                self.picker.revisions.tab = Tab::Graph;
                self.change_end(&cmp, Pick::Through);
            }
            Ok(Choice::View(cmp)) if self.session.location.comparison() == Some(&cmp) => {
                self.close()
            }
            Ok(Choice::View(cmp)) => self.change_comparison(ctx, cmp),
            Err(error) => {
                self.picker.revisions.error = error;
                self.picker.focus = true;
            }
        }
    }

    fn reset_revisions(&mut self) {
        let picker = &mut self.picker.revisions;
        if std::mem::take(&mut picker.checking) {
            self.jobs.cancel();
        }
        picker.reset = true;
        picker.error.clear();
        self.picker.keys = ListKeys::default();
    }

    fn change_end(&mut self, cmp: &Compare, next: Pick) {
        self.reset_revisions();
        let picker = &mut self.picker.revisions;
        if next == Pick::Range {
            picker.start = None;
        }
        picker.history.choose(cmp, next);
        self.dialog = Some(Dialog::Revisions(next));
        self.hover_rows = false;
        self.picker.list.query.clear();
        self.picker.focus = true;
    }

    pub(super) fn load_revisions(&mut self, pick: Pick) {
        if !self.picker.revisions.checking
            && let Some(cmp) = self.range_input()
            && let Some(root) = self.session.location.root()
        {
            self.picker.revisions.loaded = false;
            self.jobs.revisions(root.into(), cmp, pick);
        }
    }

    pub(super) fn revision_picker(&mut self, ctx: &Context, pick: Pick) {
        let anchor = self.revision_button;
        let width = picker_width(ctx, 860.);
        let opening = self.picker.focus;
        let menu = anchored(
            ctx,
            Id::unique("range-picker"),
            anchor.with_min_x(anchor.left().min(ctx.content_rect().right() - width - 40.)),
            false,
            width,
            |ui| self.revision_list(ui, pick),
        );
        if dismiss_picker(ctx, opening, anchor, &menu.response) {
            self.close();
        } else if let Some(cmp) = menu.inner
            && let Some(root) = self.session.location.root()
        {
            if pick == Pick::Range
                && let Some(start) = self.picker.revisions.history.start(&cmp.base)
            {
                self.range_ready(ctx, Ok(start));
            } else {
                self.picker.revisions.checking = true;
                self.picker.revisions.error.clear();
                self.jobs.check_range(root.into(), cmp, pick);
            }
        }
    }

    fn revision_list(&mut self, ui: &mut Ui, kind: Pick) -> Option<Compare> {
        let mut cmp = self.range_input()?;
        let (next, picker_tab) = self.picker.revisions.header(ui, kind, &cmp);
        if kind != next {
            if kind.range() {
                self.change_end(&cmp, next);
            } else {
                self.dialog(Dialog::Revisions(next));
            }
            self.picker.revisions.tab = picker_tab;
            // Put focus back in the query before the next keystroke.
            ui.ctx().request_discard("Switch comparison endpoint");
            return None;
        }
        let changed = self.picker.revisions.tab != picker_tab;
        if changed {
            self.picker.revisions.tab = picker_tab;
            self.picker.focus = true;
        }
        let edit = query_field(&mut self.picker.list.query).hint_text(match picker_tab {
            Tab::Graph => "Search commits, authors or branches, or enter a revision",
            Tab::Branches => "Filter local branches",
            Tab::Fetched => "Filter last-fetched branches",
            Tab::Tags => "Filter tags",
        });
        let field = search_field(ui, edit, std::mem::take(&mut self.picker.focus));
        if field.changed() || changed {
            self.reset_revisions();
        }
        let height = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 72.).max(60.);
        let picker = &mut self.picker.revisions;
        let reset = std::mem::take(&mut picker.reset);
        if reset {
            picker.filter(&self.picker.list.query);
        }
        let ListKeys { step, enter, .. } = self.picker.keys.read(
            !picker.loaded,
            picker_step(ui, field.id, (height / HEIGHT) as usize),
            picker_enter(ui, field.id),
        );
        let s = self.session.s.as_deref();
        let (after, through, current) = if let Some((name, oid)) = &picker.start {
            let from = if name == crate::git::INDEX {
                Some(crate::git::INDEX)
            } else {
                (!crate::git::branch_ref(name)).then_some(oid.as_str())
            };
            (from, None, None)
        } else if kind == Pick::Range {
            (None, None, None)
        } else {
            let after = if cmp.base == crate::git::INDEX {
                Some(crate::git::INDEX)
            } else {
                s.and_then(|s| s.revision(true))
            };
            let through = match cmp.target.as_str() {
                name @ ("" | crate::git::INDEX) => Some(name),
                _ => s.and_then(|s| s.right.as_deref()),
            };
            let current = if kind == Pick::After {
                &cmp.base
            } else {
                &cmp.target
            };
            (after, through, Some(current.as_str()))
        };
        let graph = picker.tab == Tab::Graph && self.picker.list.query.trim().is_empty();
        // Reveal the endpoint without selecting its commit. Enter alone
        // must never turn a moving branch into a fixed revision.
        let anchor = if (reset || step != 0)
            && self.picker.list.query.is_empty()
            && picker.selected.is_none()
        {
            let name = match (graph, kind) {
                (false, _) => current,
                (_, Pick::After) => after,
                _ => through,
            };
            name.and_then(|id| {
                picker
                    .matches
                    .iter()
                    .position(|&i| picker.history.rows[i].name == id)
            })
        } else {
            None
        };
        for _ in 0..step.unsigned_abs() {
            picker.selected = picker.step(step > 0, anchor);
        }
        let mut pick = if enter && !picker.checking {
            picker.submit(&self.picker.list.query)
        } else {
            None
        };

        let list = List {
            history: &picker.history,
            foil: &self.foil,
            icons: &self.icons,
            after,
            through,
            current,
            pick: kind,
            graph,
            navigating: picker.selected.is_some(),
            pointer: self.hover_rows,
        };
        let mut hover = None;
        let mut inspect = None;
        let count = picker.matches.len();
        let reveal = (reset || step != 0).then_some(picker.selected.unwrap_or_default());
        let mut area = picker_scroll(ui, height, HEIGHT, reveal);
        if reset && let Some(i) = anchor {
            let offset = (i as f32 - (height / (2. * HEIGHT)).floor()) * HEIGHT;
            area = area.vertical_scroll_offset(offset.max(0.));
        }
        area.show_rows(ui, HEIGHT, count, |ui, range| {
            let from = ui.next_widget_position();
            for j in range.clone() {
                let (hit, clicked, details) =
                    list.show_row(ui, picker.matches[j], picker.selected == Some(j));
                if let Some(i) = hit {
                    hover = Some(i);
                    let row = &picker.history.rows[i];
                    if details
                        && !matches!(row.kind, Kind::Worktree | Kind::Index)
                        && !row.oid.is_empty()
                    {
                        inspect = Some(row.oid.clone());
                    }
                    if clicked && row.disabled.is_none() && !picker.checking {
                        pick = Some(row.name.clone());
                    }
                }
            }
            // The hovered branch badge can mean a different start than
            // its row. Resolve it once hit testing is complete.
            if list.graph
                && matches!(kind, Pick::After | Pick::Through)
                && let Some(included) =
                    picker
                        .history
                        .included(kind, &cmp, (after, through), hover.or(picker.selected))
            {
                for (n, i) in range.enumerate() {
                    if included[i] {
                        let top = from + vec2(0., HEIGHT * n as f32);
                        let rect = Rect::from_min_size(top, vec2(ui.available_width(), HEIGHT));
                        ui.painter()
                            .rect_filled(rect, 3., BLUE.gamma_multiply(0.075));
                        ui.painter()
                            .vline(top.x + 1., rect.y_range(), Stroke::new(2., BLUE));
                    }
                }
            }
        });
        ui.add_space(6.);
        ui.separator();
        ui.add_space(5.);
        let (message, color) = picker.hint(kind, hover, &self.picker.list.query);
        ui.add(Label::new(label(message, color)).truncate());
        if let Some(id) = inspect {
            self.open_log(crate::history::Request::Commit(id));
            return None;
        }
        let name = pick?;
        match kind {
            Pick::Commit => return Some(Compare::commit(name)),
            Pick::Snapshot => return Some(Compare::snapshot(name)),
            Pick::Range => return Some(Compare::since(&name)),
            Pick::After => cmp.base = name,
            Pick::Through => cmp.target = name,
        }
        Some(cmp)
    }
}
