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
                    Tab::Branches => r.kind == Kind::Branch,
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

    fn hint(&self, source: bool, hover: Option<usize>, query: &str) -> (String, Color32) {
        if !self.error.is_empty() {
            return (self.error.clone(), MINUS);
        }
        let choice = hover.or_else(|| self.selected.map(|i| self.matches[i]));
        if let Some(i) = choice {
            let row = &self.history.rows[i];
            if let Some(reason) = row.disabled {
                return (reason.into(), DIM);
            }
            if let Some(start) = row.split {
                let at = &self.history.rows[start];
                return (
                    format!("Split point   {}   ·   {}", &at.oid[..8], at.title()),
                    BLUE,
                );
            }
            if source && row.kind != Kind::Branch {
                return ("Start at this exact revision".into(), DIM);
            }
        }
        let hint = if self.matches.is_empty() && self.loaded {
            if query.trim().is_empty() {
                "No matching references"
            } else {
                "Press Enter to resolve this revision with Git"
            }
        } else if source {
            match self.tab {
                Tab::Tags => "Start at the tagged commit",
                Tab::Branches => "Start where the target split from the selected branch",
                Tab::Graph => {
                    "Choose a branch label for its split point or a commit for an exact start"
                }
            }
        } else {
            "Compare up to the working tree, a branch tip or an exact revision"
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
    if row.kind == Kind::Worktree || *merge {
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
    source: bool,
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
        let source = self.snapshot.is_some_and(|s| s.left == row.oid) && row.kind == Kind::Commit;
        let target = if self.cmp.live() {
            row.kind == Kind::Worktree
        } else {
            row.kind == Kind::Commit
                && self
                    .snapshot
                    .is_some_and(|s| s.right.as_ref() == Some(&row.oid))
        };
        let current = if self.source {
            &self.cmp.base
        } else {
            &self.cmp.target
        };
        let active = if self.graph {
            if self.source { source } else { target }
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
        if row.kind != Kind::Worktree {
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
            }
        }
        if source || target {
            let (title, color) = if target {
                ("Target", BLUE)
            } else {
                ("Start", GOLD)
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
                if hit.kind != Kind::Worktree {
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
    pub(super) fn revision_picker(&mut self, ctx: &Context, source: bool) {
        let anchor = self.revision_button;
        let width = (ctx.content_rect().width() - 60.).clamp(310., 860.);
        let height = (ctx.content_rect().bottom() - anchor.bottom() - 146.).max(60.);
        let mut pick = None;
        let menu = Area::new(Id::unique("range-picker").with(source))
            .order(Order::Foreground)
            .movable(false)
            .fade_in(false)
            .fixed_pos(anchor.left_bottom() + vec2(0., 3.))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(POPUP)
                    .inner_margin(12)
                    .corner_radius(10)
                    .stroke(Stroke::new(1., BORDER))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        pick = self.revision_list(ui, source, height);
                    });
            })
            .response;
        let outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.hover_pos().is_some_and(|p| {
                    !anchor.expand(4.).contains(p) && !menu.rect.expand(4.).contains(p)
                })
        });
        if ctx.input(|i| i.key_pressed(Key::Escape)) || outside {
            self.close();
        } else if let (Some(name), Some(mut cmp)) = (pick, self.review.cmp.clone()) {
            if source {
                cmp.base = name;
            } else {
                cmp.target = name;
            }
            self.revisions.checking = true;
            self.revisions.error.clear();
            self.jobs.check_range(self.review.root.clone(), cmp);
        }
    }

    fn revision_list(&mut self, ui: &mut Ui, source: bool, height: f32) -> Option<String> {
        let pinned = self.scopes.pinned(&self.review);
        let mut toggle = false;
        let picker = &mut self.revisions;
        ui.horizontal(|ui| {
            let title = if source {
                "Choose source"
            } else {
                "Choose target"
            };
            ui.label(RichText::new(title).size(16.).strong());
            ui.add_space(8.);
            for (tab, name) in [
                (Tab::Graph, "Graph"),
                (Tab::Branches, "Branches"),
                (Tab::Tags, "Tags"),
            ] {
                if button(ui, name, picker.tab == tab).clicked() {
                    picker.tab = tab;
                    picker.reset = true;
                    self.focus = true;
                }
            }
            if !picker.loaded || picker.checking {
                ui.add(Spinner::new().size(14.));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                toggle = self.icons.button(ui, Icon::Pin, if pinned { "Review pinned" } else { "Keep this review" }, pinned)
                    .on_hover_text("Pin this comparison to keep it as a separate scope when you choose a new revision.")
                    .clicked();
            });
        });
        if toggle {
            self.toggle_pin();
            self.focus = true;
        }
        let picker = &mut self.revisions;
        let field = ui.add(
            TextEdit::singleline(&mut self.query)
                .desired_width(ui.available_width())
                .margin(7)
                .hint_text("Search branches, tags, commits and authors or enter a revision"),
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
        let (down, up, enter) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::Enter),
            )
        });
        if down || up {
            picker.step(down);
        }
        if enter && !picker.checking {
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
            cmp: self.review.cmp.as_ref()?,
            source,
            graph: picker.tab == Tab::Graph && self.query.trim().is_empty(),
            navigating: picker.selected.is_some(),
        };
        let mut hover = None;
        let mut inspect = None;
        let count = picker.matches.len();
        ui.spacing_mut().item_spacing.y = 0.;
        let mut area = picker_list(height).id_salt("range-list");
        if reset || up || down {
            let center = picker.selected.map_or(0., |i| (i as f32 + 0.5) * HEIGHT);
            area = area.vertical_scroll_offset((center - height / 2.).max(0.));
        }
        area.show_rows(ui, HEIGHT, count, |ui, range| {
            for j in range {
                let (hit, clicked, details) =
                    list.show_row(ui, picker.matches[j], picker.selected == Some(j));
                if let Some(i) = hit {
                    hover = Some(i);
                    let row = &picker.history.rows[i];
                    if details && row.kind != Kind::Worktree && !row.oid.is_empty() {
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
        let (message, color) = picker.hint(source, hover, &self.query);
        ui.add(Label::new(label(&message, color)).truncate())
            .on_hover_text(message);
        if let Some(id) = inspect {
            self.open_log(crate::history::Request::Commit(id));
            return None;
        }
        pick
    }
}
