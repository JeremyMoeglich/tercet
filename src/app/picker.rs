use super::*;
use crate::revisions::{History, Kind, Node, Row};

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
    tab: Tab,
    loaded: bool,
    checking: bool,
    submit_when_loaded: bool,
    error: String,
    matches: Vec<usize>,
    selected: Option<usize>,
    reset: bool,
}

impl Picker {
    pub fn loaded(&mut self, result: Result<History, String>) {
        self.loaded = true;
        self.reset = true;
        match result {
            Ok(history) => self.history = history,
            Err(error) => self.error = error,
        }
    }

    pub fn reject(&mut self, error: String) {
        self.error = error;
        self.checking = false;
    }

    fn filter(&mut self, text: &str) {
        let q = text.trim().to_lowercase();
        self.matches.clear();
        self.selected = None;
        let rows = &self.history.rows;
        let len = self.history.graph_len;
        if self.tab != Tab::Graph || !q.is_empty() {
            self.matches.extend((len..rows.len()).filter(|&i| {
                let r = &rows[i];
                let kind = match self.tab {
                    Tab::Graph => true,
                    Tab::Branches => r.name.starts_with("refs/heads/"),
                    Tab::Fetched => r.name.starts_with("refs/remotes/"),
                    Tab::Tags => r.kind == Kind::Tag,
                };
                kind && (q.is_empty() || r.title().to_lowercase().contains(&q))
            }));
        }
        if self.tab == Tab::Graph {
            self.matches.extend((0..len).filter(|&i| {
                let r = &rows[i];
                q.is_empty()
                    || r.oid.starts_with(&q) && r.kind == Kind::Commit
                    || r.title().to_lowercase().contains(&q)
                    || r.author.to_lowercase().contains(&q)
            }));
        }
    }

    fn step(&mut self, down: bool) {
        let valid = |&i: &usize| self.history.rows[self.matches[i]].disabled.is_none();
        let next = if down {
            (self.selected.map_or(0, |i| i + 1)..self.matches.len()).find(valid)
        } else {
            (0..self.selected.unwrap_or(self.matches.len()))
                .rev()
                .find(valid)
        };
        if let Some(i) = next {
            self.selected = Some(i);
        }
    }

    fn submit(&self, query: &str) -> Option<String> {
        if let Some(i) = self.selected {
            return Some(self.history.rows[self.matches[i]].name.clone());
        }
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        if query.contains(['^', '~', ':']) || query.contains("@{") || query.starts_with("refs/") {
            return Some(query.into());
        }
        let rows = &self.history.rows;
        let exact = self
            .matches
            .iter()
            .map(|&i| &rows[i])
            .find(|r| r.kind != Kind::Commit && r.title() == query);
        Some(
            exact
                .or_else(|| self.matches.first().map(|&i| &rows[i]))
                .map_or_else(|| query.to_owned(), |r| r.name.clone()),
        )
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
        if self.matches.is_empty() && self.loaded {
            return (
                if query.trim().is_empty() {
                    "No matching revisions"
                } else {
                    "Press Enter to resolve this revision with Git"
                }
                .into(),
                DIM,
            );
        }
        let hint = match pick {
            Pick::Switch => "Select a local branch, then choose which worktree to change.",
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
            Pick::After if row.is_some_and(|r| r.kind == Kind::Index) => {
                "Only unstaged changes · compare the staged snapshot with the working tree"
            }
            Pick::After if let Some(start) = row.and_then(|r| r.split) => {
                let at = &self.history.rows[start];
                return (
                    format!("After the split at {}   ·   {}", &at.oid[..8], at.title()),
                    BLUE,
                );
            }
            Pick::After => {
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

fn graph(p: &Painter, rect: Rect, lanes: usize, row: &Row, selected: bool) {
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
    let step = ((rect.width() - 34.) / lanes.saturating_sub(1).max(1) as f32).min(17.);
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
    cmp: &'a Compare,
    snapshot: Option<&'a Snapshot>,
    pick: Pick,
    graph: bool,
    navigating: bool,
}

impl List<'_> {
    // A branch label is its own hit target, even on a disabled commit.
    fn show_row(&self, ui: &mut Ui, index: usize, selected: bool) -> (Option<usize>, bool, bool) {
        let row = &self.history.rows[index];
        let (r, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click());
        let p = ui.painter().with_clip_rect(r);
        let source = if self.cmp.base == crate::git::INDEX {
            row.kind == Kind::Index
        } else {
            row.kind == Kind::Commit && self.snapshot.is_some_and(|s| s.left == row.oid)
        };
        let target = match self.cmp.target.as_str() {
            "" => row.kind == Kind::Worktree,
            crate::git::INDEX => row.kind == Kind::Index,
            _ => {
                row.kind == Kind::Commit
                    && self
                        .snapshot
                        .is_some_and(|s| s.right.as_ref() == Some(&row.oid))
            }
        };
        let current = if self.pick == Pick::After {
            &self.cmp.base
        } else {
            &self.cmp.target
        };
        let active = if self.graph {
            if self.pick == Pick::After {
                source
            } else {
                target
            }
        } else {
            row.name == *current
        };
        let ink = self.foil.row(
            &p,
            Surface::Picker,
            r,
            selected || (active && !self.navigating),
            response.hovered(),
        );
        let mut left = r.left_center();
        let y = left.y;
        let mut right = r.right() - 12.;
        let muted = Color32::from_rgb(117, 121, 147);
        let enabled = row.disabled.is_none();
        let fg = if enabled { ink.fg } else { muted };
        let dim = if enabled { ink.dim } else { muted };
        let mut hovered = response.hovered().then_some(index);
        if self.graph {
            let w = (18. + self.history.lanes as f32 * 17.).min(r.width() * 0.22);
            let bounds = Rect::from_min_max(r.min, pos2(left.x + w, r.bottom()));
            graph(
                &p.with_clip_rect(bounds),
                bounds,
                self.history.lanes,
                row,
                active,
            );
            left.x += w;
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
                    &row.date,
                    FontId::proportional(12.),
                    dim,
                );
                right -= 95.;
            }
            p.text(
                pos2(right, y),
                Align2::RIGHT_CENTER,
                &row.oid[..8],
                FontId::monospace(12.),
                dim,
            );
            right -= 79.;
            if r.width() >= 725. && row.kind == Kind::Commit {
                right -= 120.;
                let author = Rect::from_min_size(pos2(right, r.top()), vec2(103., HEIGHT));
                p.with_clip_rect(author).text(
                    author.left_center(),
                    Align2::LEFT_CENTER,
                    &row.author,
                    FontId::proportional(12.),
                    dim,
                );
                right -= 12.;
            }
        }
        if (source || target) && self.pick.range() {
            let (title, color) = if target {
                ("Through", BLUE)
            } else {
                ("After", GOLD)
            };
            left.x = badge(&p, left, title, color, false).right() + 6.;
        }
        if self.graph {
            for &i in &row.labels {
                let item = &self.history.rows[i];
                let color = match item.kind {
                    _ if item.disabled.is_some() => muted,
                    Kind::Branch => BLUE,
                    Kind::Tag => GOLD,
                    _ => ACCENT,
                };
                let title = short(item.title(), 22);
                if left.x + title.chars().count() as f32 * 7. + 98. > right {
                    break;
                }
                let over = response.hover_pos();
                let rect = badge(&p, left, &title, color, item.name == *current);
                if over.is_some_and(|pos| rect.contains(pos)) {
                    hovered = Some(i);
                    p.rect_stroke(rect, 4, Stroke::new(1., color), StrokeKind::Inside);
                }
                left.x = rect.right() + 6.;
            }
        }
        let text_rect =
            Rect::from_min_max(pos2(left.x, r.top()), pos2(right.max(left.x), r.bottom()));
        let text = p.with_clip_rect(text_rect);
        let name = text.text(
            left,
            Align2::LEFT_CENTER,
            row.title(),
            FontId::proportional(13.),
            fg,
        );
        if row.kind != Kind::Commit && !row.subject.is_empty() {
            text.text(
                name.right_center() + vec2(16., 0.),
                Align2::LEFT_CENTER,
                &row.subject,
                FontId::proportional(12.5),
                dim,
            );
        }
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
        let mut cmp = self.review.location.comparison()?.clone();
        if cmp.base == crate::git::PARENT || cmp.snapshot_only() {
            cmp.base = self
                .review
                .s
                .as_ref()
                .map_or_else(|| "HEAD".into(), |s| s.left.clone());
        }
        Some(cmp)
    }

    pub(super) fn load_revisions(&mut self, pick: Pick) {
        if pick == Pick::Switch {
            self.revisions.tab = Tab::Branches;
        }
        if let Some(cmp) = self.range_input()
            && let Some(root) = self.review.worktree()
        {
            self.jobs.revisions(root.into(), cmp, pick);
        }
    }

    pub(super) fn revision_picker(&mut self, ctx: &Context, pick: Pick) {
        let anchor = self.revision_button;
        let width = (ctx.content_rect().width() - 60.).clamp(310., 860.);
        let height = (ctx.content_rect().bottom() - anchor.bottom() - 242.).max(60.);
        let menu = anchored(
            ctx,
            Id::unique("range-picker"),
            anchor,
            false,
            width,
            |ui| self.revision_list(ui, pick, height),
        );
        let outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.hover_pos().is_some_and(|p| {
                    !anchor.expand(4.).contains(p) && !menu.response.rect.expand(4.).contains(p)
                })
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) || outside {
            self.close();
        } else if let Some(cmp) = menu.inner
            && let Some(root) = self.review.worktree()
        {
            if pick == Pick::Switch && cmp.snapshot_only() {
                let name = cmp
                    .target
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&cmp.target);
                self.start_checkout(crate::checkout::Goal::Branch(name.to_owned()));
                return;
            }
            self.revisions.checking = true;
            self.revisions.error.clear();
            self.jobs.check_range(root.into(), cmp);
        }
    }

    fn revision_list(&mut self, ui: &mut Ui, kind: Pick, height: f32) -> Option<Compare> {
        let pinned = self.scopes.pinned(&self.review);
        let mut cmp = self.range_input()?;
        let mut toggle = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(if kind==Pick::Switch{"Switch local branch"}else{"Choose revision"}).size(16.).strong());
            if !self.revisions.loaded || self.revisions.checking {
                ui.add(Spinner::new().size(14.));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.icons.button(ui,Icon::Cloud,"On server",false).on_hover_text("Browse live branches and choose where to check out or preview").clicked(){
                    self.server_branches();
                }
                toggle = self.icons.button(ui, Icon::Pin, if pinned { "Scope pinned" } else { "Pin current scope" }, pinned)
                    .on_hover_text("Keep the current comparison in Pinned when you choose another. Live revisions still update.")
                    .clicked();
            });
        });
        if toggle {
            self.toggle_pin();
            self.focus = true;
        }
        let mut choice = None;
        ui.columns(3, |columns| {
            for (ui, which) in columns
                .iter_mut()
                .zip([Local::All, Local::Staged, Local::Unstaged])
            {
                let local = which.comparison();
                let selected = local == cmp;
                let title = local.label();
                let detail = format!(
                    "{}  →  {}",
                    crate::git::ref_label(&local.base),
                    crate::git::ref_label(&local.target)
                );
                let (r, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 49.), Sense::click());
                let ink = self.foil.row(
                    ui.painter(),
                    Surface::Picker,
                    r,
                    selected,
                    response.hovered(),
                );
                let p = ui.painter().with_clip_rect(r);
                for (y, text, font, color) in
                    [(15., title, 13.5, ink.fg), (34., detail, 12., ink.dim)]
                {
                    p.text(
                        pos2(r.center().x, r.top() + y),
                        Align2::CENTER_CENTER,
                        text,
                        FontId::proportional(font),
                        color,
                    );
                }
                let response = response.on_hover_cursor(CursorIcon::PointingHand);
                let clicked = response.clicked();
                if let Some(root) = self.review.worktree() {
                    response.on_hover_ui(|ui| {
                        ui.label(root.display().to_string());
                    });
                }
                if clicked {
                    choice = Some(local);
                }
            }
        });
        ui.separator();
        let mut next = kind;
        let mut picker_tab = self.revisions.tab;
        ui.horizontal(|ui| {
            let limit = if ui.available_width() < 820. { 10 } else { 14 };
            let endpoint = |title: &str, rev: &str| {
                if kind.range() {
                    format!("{title}  {}", short(crate::git::ref_label(rev), limit))
                } else {
                    title.to_owned()
                }
            };
            let from = if kind.range() && crate::git::branch_ref(&cmp.base) {
                "Split with"
            } else {
                "After"
            };
            for (action, name) in [
                (Pick::Switch,"Switch…".to_owned()),
                (Pick::Commit, "One commit".to_owned()),
                (Pick::Snapshot, "Snapshot".to_owned()),
                (Pick::After, endpoint(from, &cmp.base)),
                (Pick::Through, endpoint("Through", &cmp.target)),
            ] {
                if action==Pick::Switch && kind.range(){continue;}
                let help = match action {
                    Pick::Switch=>"Switch a worktree to a local branch",
                    Pick::Commit => "See only what one commit changed",
                    Pick::Snapshot => "Browse all files at a branch, tag or commit",
                    Pick::After => "Choose where the comparison starts. Exclude this commit.",
                    Pick::Through => "Choose where the comparison ends. Include this commit.",
                };
                if button(ui, name, kind == action).on_hover_text(help).clicked() {
                    next = action;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (tab, name) in [
                    (Tab::Tags, "Tags"),
                    (Tab::Fetched, "Last fetched"),
                    (Tab::Branches, "Local"),
                    (Tab::Graph, "Graph"),
                ] {
                    if kind==Pick::Switch && tab!=Tab::Branches {continue;}
                    let response=button(ui, name, picker_tab == tab);
                    if response.clicked() {
                        picker_tab = tab;
                    }
                    if tab==Tab::Fetched {response.on_hover_text("Remote-tracking branches stored in this repository. No network request.");}
                }
            });
        });
        if kind != next {
            self.dialog(Dialog::Revisions(next));
            self.revisions.tab = if next == Pick::Switch {
                Tab::Branches
            } else {
                picker_tab
            };
            return None;
        }
        let picker = &mut self.revisions;
        if picker.tab != picker_tab {
            picker.tab = picker_tab;
            picker.reset = true;
            self.focus = true;
        }
        let field = ui.add(
            TextEdit::singleline(&mut self.query)
                .desired_width(ui.available_width())
                .margin(7)
                .hint_text(if kind == Pick::Switch {
                    "Filter local branches"
                } else {
                    "Search branches, tags, commits and authors or enter a revision"
                }),
        );
        if std::mem::take(&mut self.focus) {
            field.request_focus();
        }
        if field.changed() {
            picker.error.clear();
            picker.reset = true;
            picker.submit_when_loaded = false;
            if picker.checking {
                self.jobs.cancel();
                picker.checking = false;
            }
        }
        let reset = std::mem::take(&mut picker.reset);
        if reset {
            picker.filter(&self.query);
        }
        let step = list_step(ui, (height / HEIGHT) as usize);
        for _ in 0..step.unsigned_abs() {
            picker.step(step > 0);
        }
        if ui.input(|i| i.key_pressed(Key::Enter)) && !picker.checking {
            picker.submit_when_loaded = true;
        }
        let mut pick = None;
        if picker.loaded && std::mem::take(&mut picker.submit_when_loaded) {
            pick = picker.submit(&self.query);
        }

        let list = List {
            history: &picker.history,
            foil: &self.foil,
            icons: &self.icons,
            snapshot: self.review.s.as_deref(),
            cmp: self.review.location.comparison()?,
            pick: kind,
            graph: picker.tab == Tab::Graph && self.query.trim().is_empty(),
            navigating: picker.selected.is_some(),
        };
        let mut hover = None;
        let mut inspect = None;
        let count = picker.matches.len();
        let center = (reset || step != 0).then_some(picker.selected.unwrap_or_default());
        let area = picker_scroll(ui, height, HEIGHT, center).id_salt("range-list");
        area.show_rows(ui, HEIGHT, count, |ui, range| {
            for j in range {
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
        });
        ui.add_space(6.);
        ui.separator();
        ui.add_space(5.);
        let (message, color) = picker.hint(kind, hover, &self.query);
        ui.add(Label::new(label(&message, color)).truncate())
            .on_hover_text(message);
        if let Some(id) = inspect {
            self.open_log(crate::history::Request::Commit(id));
            return None;
        }
        choice.or_else(|| {
            let name = pick?;
            match kind {
                Pick::Commit => return Some(Compare::commit(name)),
                Pick::Switch | Pick::Snapshot => return Some(Compare::snapshot(name)),
                Pick::After => cmp.base = name,
                Pick::Through => cmp.target = name,
            }
            Some(cmp)
        })
    }
}
