use super::*;
use crate::history::{Commit, LIMIT, Request};

#[derive(Default)]
pub(super) struct Log {
    title: String,
    request: Request,
    preview: Option<Arc<Snapshot>>,
    rows: Vec<Commit>,
    shallow: bool,
    matches: Vec<usize>,
}

impl Log {
    pub fn loaded(&mut self, page: crate::history::Page, query: &str) {
        self.rows = page.rows;
        self.shallow =
            page.shallow && self.rows.len() < LIMIT && !matches!(self.request, Request::Commit(_));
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
    original: Location,
    subject: String,
}

impl Review {
    // A snapshot, one commit or a local layer has no commit range to
    // traverse. Start the list at the selected commit or worktree HEAD.
    pub(super) fn commit_list(&self) -> (&'static str, Request) {
        use crate::git::{INDEX, PARENT};
        if self.location.snapshot_only() {
            return ("Snapshot history", Request::History);
        }
        let range = if let Some(remote) = self.location.remote() {
            matches!(remote.target, crate::remote::Target::Review(_))
        } else if let Some(cmp) = self.location.comparison() {
            let at_head = matches!(cmp.base.as_str(), "HEAD" | INDEX)
                || self
                    .s
                    .as_ref()
                    .is_some_and(|s| cmp.base.strip_prefix("refs/heads/") == Some(&s.branch));
            cmp.base != PARENT && !(at_head && (cmp.live() || cmp.target == INDEX))
        } else {
            false
        };
        if range {
            ("Commits in comparison", Request::Range)
        } else {
            ("Commit history", Request::History)
        }
    }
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
        self.log.title = match &request {
            Request::Range => "Commits in comparison".into(),
            Request::History => {
                format!("History through {}", crate::git::ref_label(s.history_tip()))
            }
            Request::File(path, base) => {
                let name = s.path_on_side(path, *base);
                format!("File history   ·   {name}")
            }
            Request::Line { path, base, line } => {
                let name = s.path_on_side(path, *base);
                format!("Line origin   ·   {name}:{}", line + 1)
            }
            Request::Commit(_) => "Commit details".into(),
        };
        self.searching = true;
        self.jobs.log(s.clone(), &request, false);
        self.log.request = request;
        // A server refresh can advance the active review while this log is open.
        if self.review.location.root().is_none() {
            self.log.preview = Some(s.clone());
        }
    }

    fn inspect(&mut self, ctx: &Context, entry: Commit) {
        let cmp = entry.comparison();
        let focus = entry.path.map(|p| Hit {
            line: entry.line,
            ..Hit::file(p)
        });
        self.close();
        let location = match &self.review.location {
            Location::Local { root, .. } | Location::Checkout { root, .. } => {
                Location::local(root.clone(), Some(cmp))
            }
            Location::Remote { remote } => Location::Remote {
                remote: crate::remote::Remote {
                    project: remote.project.clone(),
                    target: crate::remote::Target::Commit(entry.id),
                },
            },
        };
        if self.review.location == location {
            if let Some(hit) = focus {
                self.open(hit, Mode::Compare);
            }
            return;
        }
        let original = self
            .inspection
            .as_ref()
            .map_or_else(|| self.review.location.clone(), |i| i.original.clone());
        self.switch(ctx, location, Switch::Open);
        // Drilling into history never grows the list of open scopes.
        self.scope_pending = None;
        self.inspection = Some(Inspection {
            original,
            subject: entry.subject,
        });
        self.focus_after_scan = focus.map(Focus::File);
        ctx.request_discard("Inspecting commit");
    }

    pub(super) fn end_inspection(&mut self, ctx: &Context) {
        if let Some(i) = &self.inspection {
            self.switch(ctx, i.original.clone(), Switch::Open);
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
        } else if details && let Some(id) = self.review.s.as_ref().and_then(|s| s.right.clone()) {
            self.open_log(Request::Commit(id));
        }
    }

    pub(super) fn log_picker(&mut self, ctx: &Context) {
        let mut open = None;
        let mut dismiss = false;
        let modal = list_modal(ctx, Id::unique("log")).show(ctx, |ui| {
            let log = &mut self.log;
            let history = matches!(
                log.request,
                Request::Range | Request::History | Request::File(..)
            );
            let filter = history
                && (self.searching || log.rows.len() > 1 || !self.query.is_empty() || log.shallow);
            let width = (ctx.content_rect().width() - 92.).min(if filter { 880. } else { 620. });
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    dismiss = self
                        .icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close   Esc")
                        .clicked();
                    if self.searching {
                        ui.spinner();
                    } else if log.shallow {
                        if let Some(s) = &log.preview {
                            if button(ui, "Load older history", true)
                                .on_hover_text("Fetch more history into this temporary preview")
                                .clicked()
                            {
                                self.search_error.clear();
                                self.searching = true;
                                self.focus = filter;
                                self.jobs.log(s.clone(), &log.request, true);
                            }
                        } else {
                            ui.label(label("Shallow history", DIM)).on_hover_text(
                                "Fetch older history in the local repository to see more commits",
                            );
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = fit_at(ui, &log.title, ui.available_width() - 4., 17.);
                        ui.add(Label::new(RichText::new(title).size(17.).strong()).truncate())
                            .on_hover_text(&log.title);
                    });
                });
            });
            ui.add_space(6.);
            let mut reset = std::mem::take(&mut self.focus);
            if filter {
                let field = search_field(
                    ui,
                    query_field(&mut self.query)
                        .hint_text("Filter by message, author, date or commit ID"),
                    reset,
                );
                if field.changed() {
                    self.picker_keys = ListKeys::default();
                    log.filter(&self.query);
                    self.chosen = 0;
                    reset = true;
                }
                ui.add_space(7.);
            }
            if !self.search_error.is_empty() {
                ui.add(Label::new(label(&self.search_error, MINUS)).wrap());
            }
            let count = log.matches.len();
            let available =
                (ctx.content_rect().height() - list_top(ctx) - if filter { 190. } else { 140. })
                    .min(410.);
            let step = if filter {
                list_step(ui, (available / ROW_HEIGHT) as usize)
            } else {
                0
            };
            let keys =
                self.picker_keys
                    .read(self.searching && count == 0, step, ctx.input(keys::enter));
            if count == 0 {
                if !self.searching && self.search_error.is_empty() {
                    let message = if log.shallow && !history {
                        "This line may be older than the available history"
                    } else if log.shallow && log.rows.is_empty() {
                        "No changes in the available history"
                    } else if log.shallow {
                        "No matches in the available history"
                    } else if log.rows.is_empty() && matches!(log.request, Request::History) {
                        "No commits yet"
                    } else if log.rows.is_empty() && matches!(log.request, Request::Range) {
                        "No commits in this comparison"
                    } else if log.rows.is_empty() {
                        "No commits found"
                    } else {
                        "No matching commits"
                    };
                    ui.label(label(message, DIM));
                }
                return;
            }
            // One result is already selected. Give its message the full width,
            // keeping an active filter in place as results narrow.
            let mut inspect = keys.enter;
            if count > 1 {
                let height = available.min((ROW_HEIGHT * count as f32).max(268.));
                ui.horizontal_top(|ui| {
                    ui.set_height(height);
                    ui.allocate_ui_with_layout(
                        vec2(width * 0.48, height),
                        Layout::top_down(Align::Min),
                        |ui| {
                            let area = picker_list(
                                ui,
                                height,
                                ROW_HEIGHT,
                                count,
                                &mut self.chosen,
                                reset,
                                keys.step,
                            );
                            inspect |= commits(
                                ui,
                                log,
                                &self.foil,
                                area,
                                &mut self.chosen,
                                self.hover_rows,
                            );
                        },
                    );
                    ui.separator();
                    ui.vertical(|ui| details(ui, log, self.chosen, height));
                });
            } else {
                self.chosen = 0;
                details(ui, log, 0, available);
            }
            let entry = &log.rows[log.matches[self.chosen]];
            ui.add_space(8.);
            ui.separator();
            ui.horizontal(|ui| {
                if filter {
                    let limit = if log.rows.len() == LIMIT {
                        "  ·  latest 500"
                    } else if log.shallow && log.preview.is_some() {
                        "  ·  partial history"
                    } else {
                        ""
                    };
                    let status = if count == 1 {
                        "1 match".to_string()
                    } else {
                        format!("{} of {count}", self.chosen + 1)
                    };
                    ui.label(label(format!("{status}{limit}"), DIM));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    inspect |= button(ui, "Inspect commit   Enter", true).clicked();
                    if self
                        .icons
                        .button(ui, Icon::Copy, crate::git::ref_label(&entry.id), false)
                        .on_hover_text(format!("Copy full commit ID\n{}", entry.id))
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
        if modal.should_close() || dismiss {
            self.close();
        } else if let Some(entry) = open {
            self.inspect(ctx, entry);
        }
    }
}

const ROW_HEIGHT: f32 = 52.;

fn commits(
    ui: &mut Ui,
    log: &Log,
    foil: &Foil,
    area: ScrollArea,
    chosen: &mut usize,
    pointer: bool,
) -> bool {
    let mut inspect = false;
    let count = log.matches.len();
    let list = area.id_salt("commits").auto_shrink([false, false]);
    list.show_rows(ui, ROW_HEIGHT, count, |ui, range| {
        for i in range {
            let row = &log.rows[log.matches[i]];
            let (rect, hit) =
                ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
            if hit.clicked() {
                *chosen = i;
                inspect |= hit.double_clicked();
            }
            let ink = foil.row(
                ui.painter(),
                Surface::Picker,
                rect,
                *chosen == i,
                pointer && hit.hovered(),
            );
            let detail = format!(
                "{}     {}     {}",
                crate::git::ref_label(&row.id),
                row.date,
                row.author
            );
            let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
            picker_details(
                ui,
                pointer.then_some(hit),
                rect.shrink2(vec2(10., 0.)),
                &ink,
                &row.subject,
                &detail,
            );
        }
    });
    inspect
}

fn details(ui: &mut Ui, log: &Log, index: usize, height: f32) {
    let entry = &log.rows[log.matches[index]];

    ScrollArea::vertical()
        .id_salt(("detail", &entry.id))
        .max_height(height)
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = true;
            ui.label(RichText::new(&entry.subject).strong().size(16.));
            ui.horizontal_wrapped(|ui| {
                ui.label(label(
                    format!("{}    ·    {}", entry.author, entry.date),
                    DIM,
                ));
                let base = crate::git::ref_label(&entry.base);
                let kind = match entry.parent_count {
                    0 => "Initial commit".to_owned(),
                    1 => format!("Parent {base}"),
                    _ => format!("Merge · First parent {base}"),
                };
                ui.label(label(format!("·    {kind}"), DIM))
                    .on_hover_text(&entry.base);
            });
            let requested = match &log.request {
                Request::File(path, _) => Some((path, None)),
                Request::Line { path, line, .. } => Some((path, Some(*line))),
                _ => None,
            };
            if let Some(path) = &entry.path
                && Some((path, entry.line)) != requested
            {
                let at = entry
                    .line
                    .map_or_else(String::new, |l| format!(":{}", l + 1));
                ui.label(label(format!("Original location   {path}{at}"), FG));
            }
            if !entry.body.is_empty() {
                ui.add_space(5.);
                ui.label(&entry.body);
            }
        });
}
