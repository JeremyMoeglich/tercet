use super::*;
use crate::history::{Commit, LIMIT, Request};

#[derive(Default)]
pub(super) struct Log {
    title: String,
    list: bool,
    rows: Vec<Commit>,
    matches: Vec<usize>,
}

impl Log {
    pub fn loaded(&mut self, commits: Vec<Commit>, query: &str) {
        self.rows = commits;
        self.filter(query);
    }

    fn filter(&mut self, query: &str) {
        let q = query.to_lowercase();
        self.matches = (0..self.rows.len())
            .filter(|&i| self.rows[i].matches(&q))
            .collect();
    }
}

pub(super) struct Inspection {
    original: Compare,
    subject: String,
    pub focus: Option<Hit>,
}

impl App {
    pub(super) fn file_history(&mut self, path: String, base: bool) {
        self.open_log(Request::File(path, base));
    }

    pub(super) fn line_origin(&mut self, side: usize, line: usize) {
        if let Some(hit) = &self.review.current {
            self.open_log(Request::Line {
                path: hit.path.clone(),
                base: side == 0,
                line,
            });
        }
    }

    pub(super) fn open_log(&mut self, request: Request) {
        self.dialog(Dialog::Log);
        let Some(s) = &self.review.s else {
            self.close();
            return;
        };
        self.log.list = matches!(request, Request::Range | Request::File(..));
        self.log.title = match &request {
            Request::Range => "Commits in comparison".into(),
            Request::File(path, base) => {
                let name = if *base { self.display_path(path) } else { path };
                format!("File history   ·   {}", short(name, 70))
            }
            Request::Line { path, base, line } => {
                let name = if *base {
                    s.changes
                        .get(path)
                        .and_then(|c| c.old.as_ref())
                        .unwrap_or(path)
                } else {
                    path
                };
                format!("Line origin   ·   {}:{}", short(name, 50), line + 1)
            }
            Request::Commit(_) => "Commit details".into(),
        };
        self.searching = true;
        self.jobs.log(s.clone(), request);
    }

    fn inspect(&mut self, ctx: &Context, entry: Commit) {
        let cmp = entry.comparison();
        let focus = entry.path.map(|p| Hit {
            line: entry.line,
            ..Hit::file(p)
        });
        self.close();
        if self.review.cmp.as_ref() == Some(&cmp) {
            if let Some(hit) = focus {
                self.open(hit, Mode::Compare);
            }
            return;
        }
        let Some(original) = self
            .inspection
            .as_ref()
            .map(|i| i.original.clone())
            .or_else(|| self.review.cmp.clone())
        else {
            return;
        };
        self.switch(ctx, self.review.root.clone(), Some(cmp), false);
        // Drilling into history never grows the list of open scopes.
        self.scope_pending = None;
        self.inspection = Some(Inspection {
            original,
            subject: entry.subject,
            focus,
        });
        ctx.request_discard("Inspecting commit");
    }

    pub(super) fn end_inspection(&mut self, ctx: &Context) {
        if let Some(i) = &self.inspection {
            self.switch(
                ctx,
                self.review.root.clone(),
                Some(i.original.clone()),
                false,
            );
        }
    }

    pub(super) fn inspection_bar(&mut self, ui: &mut Ui) {
        let mut back = false;
        let mut keep = false;
        let mut details = false;
        let Some(i) = &self.inspection else { return };
        Panel::top("inspection")
            .exact_size(36.)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    back = self
                        .icons
                        .button(ui, Icon::ArrowLeft, "Return to comparison", true)
                        .on_hover_text("Leave this commit and return to your original review")
                        .clicked();
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.review.s.is_some() {
                            keep = self
                                .icons
                                .button(ui, Icon::Pin, "Keep as scope", false)
                                .clicked();
                        }
                        details = self
                            .icons
                            .button(ui, Icon::GitCommitHorizontal, "Details", false)
                            .clicked();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.add(Label::new(label(&i.subject, FG)).truncate())
                                .on_hover_text(&i.subject);
                        });
                    });
                })
            });
        if back {
            self.end_inspection(ui.ctx());
        } else if keep {
            self.toggle_pin();
        } else if details && let Some(cmp) = &self.review.cmp {
            self.open_log(Request::Commit(cmp.target.clone()));
        }
    }

    pub(super) fn log_picker(&mut self, ctx: &Context) {
        let mut open = None;
        let mut dismiss = false;
        let modal = Modal::new(Id::unique("log"))
            .backdrop_color(Color32::from_black_alpha(100))
            .frame(
                Frame::new()
                    .fill(POPUP)
                    .inner_margin(16)
                    .corner_radius(10)
                    .stroke(Stroke::new(1., BORDER)),
            )
            .show(ctx, |ui| {
                let log = &mut self.log;
                let width =
                    (ctx.content_rect().width() - 92.).min(if log.list { 880. } else { 575. });
                let height = (ctx.content_rect().height() - 220.).clamp(
                    200.,
                    if log.list && log.rows.len() <= 5 {
                        260.
                    } else {
                        410.
                    },
                );
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&log.title).size(17.).strong());
                    if self.searching {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        dismiss = self
                            .icons
                            .button(ui, Icon::X, "", false)
                            .on_hover_text("Close   Esc")
                            .clicked();
                    });
                });
                ui.add_space(6.);
                let mut reset = std::mem::take(&mut self.focus);
                if log.list {
                    let field = ui.add(
                        TextEdit::singleline(&mut self.query)
                            .hint_text("Filter commits by message, author, date, path or ID")
                            .desired_width(width)
                            .margin(8),
                    );
                    if reset {
                        field.request_focus();
                    }
                    if field.changed() {
                        log.filter(&self.query);
                        self.chosen = 0;
                        reset = true;
                    }
                    ui.add_space(7.);
                }
                if !self.search_error.is_empty() {
                    ui.add(Label::new(label(&self.search_error, DIM)).wrap());
                    return;
                }
                let count = log.matches.len();
                if count == 0 {
                    if log.list {
                        ui.set_min_height(height + 135.);
                    }
                    if !self.searching {
                        let message = if log.rows.is_empty() {
                            "No commits found"
                        } else {
                            "No matching commits"
                        };
                        ui.label(label(message, DIM));
                    }
                    return;
                }
                let key = |k| ctx.input(|i| i.key_pressed(k));
                let mut inspect = key(Key::Enter);
                if log.list {
                    if key(Key::ArrowDown) {
                        self.chosen += 1;
                        reset = true;
                    }
                    if key(Key::ArrowUp) {
                        self.chosen = self.chosen.saturating_sub(1);
                        reset = true;
                    }
                    self.chosen = self.chosen.min(count - 1);
                    ui.allocate_ui_with_layout(
                        vec2(width, height),
                        Layout::left_to_right(Align::Min),
                        |ui| {
                            ui.set_height(height);
                            const HEIGHT: f32 = 52.;
                            let list_width = width * 0.48;
                            ui.allocate_ui_with_layout(
                                vec2(list_width, height),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.;
                                    let mut list = picker_list(height)
                                        .id_salt("commits")
                                        .auto_shrink([false, false]);
                                    if reset {
                                        list = list.vertical_scroll_offset(
                                            (self.chosen as f32 * HEIGHT - height / 2.).max(0.),
                                        );
                                    }
                                    list.show_rows(ui, HEIGHT, count, |ui, range| {
                                        for i in range {
                                            let row = &log.rows[log.matches[i]];
                                            let (rect, hit) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), HEIGHT),
                                                Sense::click(),
                                            );
                                            if hit.clicked() {
                                                self.chosen = i;
                                                inspect |= hit.double_clicked();
                                            }
                                            let ink = self.foil.row(
                                                ui.painter(),
                                                Surface::Picker,
                                                rect,
                                                self.chosen == i,
                                                hit.hovered(),
                                            );
                                            let p = ui
                                                .painter()
                                                .with_clip_rect(rect.shrink2(vec2(9., 0.)));
                                            p.text(
                                                rect.left_top() + vec2(10., 16.),
                                                Align2::LEFT_CENTER,
                                                &row.subject,
                                                FontId::proportional(14.),
                                                ink.fg,
                                            );
                                            p.text(
                                                rect.left_top() + vec2(10., 37.),
                                                Align2::LEFT_CENTER,
                                                format!(
                                                    "{}     {}     {}",
                                                    crate::git::ref_label(&row.id),
                                                    row.date,
                                                    row.author
                                                ),
                                                FontId::proportional(12.),
                                                ink.dim,
                                            );
                                            hit.on_hover_cursor(CursorIcon::PointingHand)
                                                .on_hover_text(&row.subject);
                                        }
                                    });
                                },
                            );
                            ui.separator();
                            ui.allocate_ui_with_layout(
                                vec2(ui.available_width(), height),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    details(ui, &log.rows[log.matches[self.chosen]], height);
                                },
                            );
                        },
                    );
                } else {
                    details(ui, &log.rows[log.matches[0]], height);
                }
                let entry = &log.rows[log.matches[self.chosen]];
                ui.add_space(8.);
                ui.separator();
                ui.horizontal(|ui| {
                    if log.list {
                        let limit = if log.rows.len() == LIMIT {
                            "  ·  latest 500"
                        } else {
                            ""
                        };
                        ui.label(label(format!("{} of {count}{limit}", self.chosen + 1), DIM));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        inspect |= button(ui, "Inspect commit   Enter", true).clicked();
                        if self
                            .icons
                            .button(ui, Icon::Copy, "Copy ID", false)
                            .on_hover_text(&entry.id)
                            .clicked()
                        {
                            ui.ctx().copy_text(entry.id.clone());
                        }
                        if button(ui, "Copy message", false).clicked() {
                            let text = format!("{}\n\n{}", entry.subject, entry.body);
                            ui.ctx().copy_text(text.trim_end().into());
                        }
                    });
                });
                if inspect {
                    open = Some(entry.clone());
                }
            });
        if let Some(entry) = open {
            self.inspect(ctx, entry);
        } else if modal.should_close() || dismiss {
            self.close();
        }
    }
}

fn details(ui: &mut Ui, entry: &Commit, height: f32) {
    ScrollArea::vertical()
        .id_salt(("detail", &entry.id))
        .max_height(height)
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = true;
            ui.label(RichText::new(&entry.subject).strong().size(16.));
            ui.label(label(
                format!("{}    ·    {}", entry.author, entry.date),
                DIM,
            ));
            ui.label(RichText::new(&entry.id).monospace().size(12.).color(ACCENT));
            if let Some(path) = &entry.path {
                let at = entry
                    .line
                    .map_or_else(String::new, |l| format!(":{}", l + 1));
                ui.label(label(format!("{path}{at}"), FG));
            }
            if entry.parent_count == 0 {
                ui.label(label("Initial commit", DIM));
            } else if entry.parent_count > 1 {
                ui.label(label("Merge commit   ·   Compare to first parent", DIM));
            }
            if !entry.body.is_empty() {
                ui.add_space(5.);
                ui.label(&entry.body);
            }
        });
}
