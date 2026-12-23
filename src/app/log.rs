use super::*;
use crate::history::{Page, Request};

#[derive(Default)]
pub(super) struct Log {
    title: String,
    request: Request,
    snapshot: Option<Arc<Snapshot>>,
    select: Option<String>,
    page: Page,
    matches: Vec<usize>,
}

impl Log {
    pub fn loaded(&mut self, page: Page, query: &str, chosen: &mut usize) {
        let old = std::mem::replace(&mut self.page, page);
        let selected = self.select.take();
        let id = self
            .matches
            .get(*chosen)
            .map(|&i| &old.rows[i].id)
            .or(selected.as_ref());
        self.filter(query);
        *chosen = id
            .and_then(|id| {
                self.matches
                    .iter()
                    .position(|&i| &self.page.rows[i].id == id)
            })
            .unwrap_or_default();
    }

    fn filter(&mut self, query: &str) {
        let q = query.to_lowercase();
        self.matches = (0..self.page.rows.len())
            .filter(|&i| self.page.rows[i].matches(&q))
            .collect();
    }
}

#[derive(Clone)]
pub(super) struct Inspection {
    pub original: Location,
    subject: String,
    series: Option<Series>,
}

// Keep just the query for stepping through a comparison. Neither a large
// Git log nor the repository index should stay alive for a Back entry.
#[derive(Clone)]
struct Series {
    query: String,
    limit: usize,
}

impl Inspection {
    pub fn return_to(&self) -> &'static str {
        if self.original.snapshot_only() {
            "Return to snapshot"
        } else if self.original.remote().is_some() {
            "Return to review"
        } else {
            "Return to comparison"
        }
    }
}

impl Session {
    pub(super) fn single_commit(&self) -> Option<&str> {
        use crate::remote::Target;
        let id = self.s.as_ref()?.right.as_deref()?;
        let single = match self.location.remote() {
            Some(remote) => matches!(remote.target, Target::Commit(_)),
            None => self.location.comparison()?.base == crate::git::PARENT,
        };
        single.then_some(id)
    }

    pub(super) fn toolbar_commit(&self) -> Option<&str> {
        if self.location.remote().is_some() {
            self.s.as_ref()?.right.as_deref()
        } else {
            self.single_commit()
        }
    }

    // A snapshot, one commit or a local layer has no commit range to
    // traverse. Start the list at the selected commit or worktree HEAD.
    pub(super) fn commit_list(&self) -> (&'static str, Request) {
        use crate::git::{INDEX, PARENT};
        if self.snapshot_only() {
            return ("Snapshot history", Request::History);
        }
        let range = if let Some(remote) = self.location.remote() {
            matches!(remote.target, crate::remote::Target::Review(_))
        } else if let Some(cmp) = self.comparison() {
            if cmp.live() || cmp.target == INDEX {
                cmp.base != INDEX
                    && self
                        .s
                        .as_ref()
                        .is_some_and(|s| s.head.as_ref().is_some_and(|head| head != &s.left))
            } else {
                cmp.base != PARENT
            }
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
    // Look up the comparison again after Back/Forward. Its Git snapshot
    // may have refreshed while the commit was out of view.
    fn series(&self) -> Option<(&Session, &Series)> {
        let i = self.session.inspection.as_ref()?;
        let series = i.series.as_ref()?;
        let original = self
            .recent
            .iter()
            .find(|r| r.location == i.original && r.inspection.is_none() && r.s.is_some())?;
        Some((original, series))
    }

    pub(super) fn commit_list(&self) -> (&'static str, Request) {
        self.series()
            .map_or(&self.session, |(r, _)| r)
            .commit_list()
    }

    pub(super) fn file_history(&mut self, path: String, base: bool) {
        self.open_log(Request::File(path, base));
    }

    pub(super) fn line_origin(&mut self, side: usize, line: usize) {
        if let Some(hit) = &self.session.current {
            self.open_log(Request::Line {
                path: hit.path.clone(),
                base: side == 0,
                line,
            });
        }
    }

    pub(super) fn open_log(&mut self, request: Request) {
        self.dialog(Dialog::Log);
        let mut source = self.session.s.clone();
        let mut limit = crate::history::INITIAL;
        if matches!(request, Request::Range | Request::History)
            && let Some((original, series)) = self.series()
        {
            source = original.s.clone();
            limit = series.limit;
            self.query = series.query.clone();
            self.log.select = self.session.single_commit().map(str::to_owned);
        }
        let Some(s) = source else {
            self.close();
            return;
        };
        self.log.title = match &request {
            Request::Range => "Commits in comparison".into(),
            Request::History => match s.history_tip(false) {
                Some(id) if s.head.as_deref() != Some(id) || s.branch == "detached" => {
                    format!("History through {}", crate::git::ref_label(id))
                }
                _ => format!("Commit history · {}", s.branch),
            },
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
        self.jobs.log(s.clone(), &request, limit, false);
        self.log.request = request;
        // A server refresh can advance the active review while this log is open.
        self.log.snapshot = Some(s);
    }

    pub(super) fn inspect(
        &mut self,
        ctx: &Context,
        id: String,
        subject: String,
        focus: Option<Hit>,
    ) {
        let series = (self.dialog == Some(Dialog::Log)
            && matches!(self.log.request, Request::Range | Request::History)
            && (self.session.inspection.is_none() || self.series().is_some()))
        .then(|| Series {
            query: std::mem::take(&mut self.query),
            limit: self.log.page.rows.len(),
        });
        self.close();
        if self.session.single_commit() == Some(&id) {
            if let Some(hit) = focus {
                self.open(hit, Mode::Compare);
            }
            return;
        }
        let location = if let Some(root) = self.session.location.root() {
            Location::local(root.to_owned(), Some(Compare::commit(id)))
        } else if let Some(remote) = self.session.location.remote() {
            Location::Remote {
                remote: crate::remote::Remote {
                    project: remote.project.clone(),
                    target: crate::remote::Target::Commit(id),
                },
            }
        } else {
            return;
        };
        let original = self.session.origin().clone();
        self.compare_to(ctx, location, Switch::Inspect);
        self.session.inspection = Some(Inspection {
            original,
            subject,
            series,
        });
        self.focus_after_scan = focus.map(|hit| Focus::File(hit, None));
        ctx.request_discard("Inspecting commit");
    }

    pub(super) fn inspection_controls(&mut self, ui: &mut Ui, compact: bool) {
        let Some(i) = &self.session.inspection else {
            return;
        };
        let destination = if let Some(remote) = i.original.remote() {
            remote.label()
        } else if compact
            && i.original
                .comparison()
                .is_some_and(|c| c.live() && crate::git::branch_ref(&c.base))
        {
            "Branch changes".into()
        } else {
            i.original.label()
        };
        let title = fit(
            ui,
            &destination,
            (ui.available_width() - 255.).clamp(74., 210.),
        );
        let back = self
            .icons
            .button(ui, Icon::ArrowLeft, &title, false)
            .on_hover_ui(|ui| {
                ui.label(i.return_to());
                ui.label(i.original.label());
                ui.weak(i.original.address().as_ref());
            })
            .clicked();
        let location = &self.session.location;
        let name = location
            .comparison()
            .map_or_else(|| location.label(), Compare::label);
        let button = self
            .icons
            .dropdown(
                ui,
                Icon::GitCommitHorizontal,
                &name,
                matches!(self.dialog, Some(Dialog::Revisions(_))),
            )
            .on_hover_ui(|ui| {
                self.session.endpoints(ui, Mode::Compare);
                ui.label("Commit details and comparison options");
            });
        let details = ui
            .add(
                Label::new(label(&i.subject, DIM))
                    .truncate()
                    .show_tooltip_when_elided(false)
                    .sense(Sense::click()),
            )
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_ui(|ui| {
                ui.label(&i.subject);
                ui.weak("Show commit details");
            })
            .clicked();
        if back {
            self.end_inspection(ui.ctx());
        } else if details {
            self.run(ui.ctx(), commands::Action::CommitDetails);
        } else {
            self.comparison_popup(ui, &button);
        }
    }

    pub(super) fn log_picker(&mut self, ctx: &Context) {
        let mut open = None;
        let mut dismiss = false;
        let mut more = false;
        let modal = list_modal(ctx, Id::unique("log")).show(ctx, |ui| {
            let log = &mut self.log;
            let history = matches!(
                log.request,
                Request::Range | Request::History | Request::File(..)
            );
            let shallow = log.page.shallow && !matches!(log.request, Request::Commit(_));
            let filter = history
                && (self.searching || log.page.rows.len() > 1 || !self.query.is_empty() || shallow);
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
                    } else if log.page.more || (shallow && self.session.location.preview()) {
                        let (title, tip) = if log.page.more {
                            (
                                "Show older commits",
                                "Show more commits from this repository",
                            )
                        } else {
                            (
                                "Load older history",
                                "Fetch more history into this temporary preview",
                            )
                        };
                        if button(ui, title, true).on_hover_text(tip).clicked()
                            && let Some(s) = &log.snapshot
                        {
                            self.search_error.clear();
                            self.searching = true;
                            more = true;
                            self.jobs.log(
                                s.clone(),
                                &log.request,
                                2 * log.page.rows.len(),
                                log.page.shallow && !log.page.more,
                            );
                        }
                    } else if shallow {
                        ui.label(label("Shallow history", DIM)).on_hover_text(
                            "Fetch older history in the local repository to see more commits",
                        );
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
                if more {
                    field.request_focus();
                }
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
                    .min(8. * ROW_HEIGHT);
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
                    let message = if log.page.more {
                        &format!("No matches in the latest {} commits", log.page.rows.len())
                    } else if shallow && !history {
                        "This line may be older than the available history"
                    } else if shallow && log.page.rows.is_empty() {
                        "No changes in the available history"
                    } else if shallow {
                        "No matches in the available history"
                    } else if !log.page.rows.is_empty() {
                        "No matching commits"
                    } else {
                        match log.request {
                            Request::History => "No commits yet",
                            Request::Range => "No commits in this comparison",
                            _ => "No commits found",
                        }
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
            let entry = &log.page.rows[log.matches[self.chosen]];
            ui.add_space(8.);
            ui.separator();
            ui.horizontal(|ui| {
                if filter {
                    let limit = if log.page.more && !self.query.is_empty() {
                        format!("  ·  latest {}", log.page.rows.len())
                    } else if shallow {
                        "  ·  partial history".into()
                    } else {
                        String::new()
                    };
                    let status = if count == 1 {
                        "1 match".to_string()
                    } else {
                        format!("{} of {count}", self.chosen + 1)
                    };
                    ui.label(label(format!("{status}{limit}"), DIM));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.session.single_commit() != Some(entry.id.as_str()) {
                        inspect |= button(ui, "Inspect commit   Enter", true).clicked();
                    } else if entry.path.is_some() {
                        inspect |= button(ui, "Open file   Enter", true).clicked();
                    }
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
            let focus = entry.path.map(|p| Hit {
                line: entry.line,
                ..Hit::file(p)
            });
            self.inspect(ctx, entry.id, entry.subject, focus);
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
    let list = area.auto_shrink([false, false]);
    list.show_rows(ui, ROW_HEIGHT, count, |ui, range| {
        for i in range {
            let row = &log.page.rows[log.matches[i]];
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
                (*chosen == i).then_some(hit.id),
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
    let entry = &log.page.rows[log.matches[index]];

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
            let requested = log.snapshot.as_ref().and_then(|s| match &log.request {
                Request::File(path, base) => Some((s.path_on_side(path, *base), None)),
                Request::Line { path, base, line } => {
                    Some((s.path_on_side(path, *base), Some(*line)))
                }
                _ => None,
            });
            if let Some(path) = &entry.path
                && Some((path.as_str(), entry.line)) != requested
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
