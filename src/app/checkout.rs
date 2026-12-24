use super::*;
use crate::{
    checkout::{Destination, Goal, Plan},
    remote::{Resolved, Target},
};

#[derive(Default)]
pub(super) struct Picker {
    goal: Option<Goal>,
    plan: Option<Arc<Plan>>,
    selected: Option<usize>,
    path: String,
    pub applying: bool,
}

#[derive(Default)]
pub(super) struct Tracking {
    pub matches: Option<bool>,
    pub next: Option<Instant>,
    pub tip: Option<Resolved>,
    // A recent worktree of the project, for a preview.
    pub clone: Option<PathBuf>,
    pub error: Option<String>,
}
impl Tracking {
    // The server has moved on from what was checked out.
    pub fn outdated(&self, location: &Location) -> bool {
        let checked_out = location.comparison().zip(self.tip.as_ref());
        checked_out.is_some_and(|(cmp, tip)| *cmp != tip.comparison)
    }

    // Returning from local edits rechecks HEAD immediately. Reuse the
    // current review's server result until the next check is due. A check that
    // was cancelled on leaving the review has no deadline and must restart.
    pub fn resume(&mut self) {
        self.next.get_or_insert_with(Instant::now);
    }

    pub fn refresh(&mut self) {
        self.next = Some(Instant::now());
    }

    pub fn checked(&mut self, tip: Result<Resolved, String>) {
        // Preserve the last confirmed title and merge base through a
        // failed refresh. Only a successful server check clears its error.
        self.error = match tip {
            Ok(tip) => {
                self.tip = Some(tip);
                None
            }
            Err(error) => Some(error),
        };
        self.defer();
    }

    // Without a login GitHub allows 60 requests an hour for everything. A
    // review that is over rarely changes, and can still be refreshed.
    pub fn defer(&mut self) {
        let review = self.tip.as_ref().and_then(|tip| tip.review.as_ref());
        let minutes = match review.is_some_and(|r| r.settled()) {
            true => 24 * 60,
            false => 5,
        };
        self.next = Some(Instant::now() + Duration::from_mins(minutes));
    }
}

impl App {
    pub(super) fn start_checkout(&mut self, goal: Goal, update: Option<Resolved>) {
        let r = &self.session;
        let repo = r.location.root().or(r.tracking.clone.as_deref());
        let Some(repo) = repo.map(Path::to_owned) else {
            return;
        };
        self.dialog(Dialog::Checkout);
        self.picker.destination.goal = Some(goal.clone());
        self.picker.searching = true;
        self.jobs
            .prepare_checkout(repo, goal, self.places.checkouts(), update);
    }

    pub(super) fn checkout_ready(&mut self, result: Result<Arc<Plan>, String>) {
        self.picker.searching = false;
        let picker = &mut self.picker.destination;
        match result {
            Err(e) => self.picker.error = e,
            Ok(plan) => {
                // Keep a proposed new directory after a failed attempt.
                if picker.path.is_empty() {
                    picker.path = plan.suggested_path().to_string_lossy().into_owned();
                    // Suggest a review tree that is still detached, or one that
                    // is already there. A directory name is never evidence that
                    // a checkout is ours.
                    picker.selected = plan
                        .choices
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| {
                            c.blocked.is_none()
                                && match plan.goal {
                                    Goal::Hosted(_) => c.previous_review || plan.in_place(&c.tree),
                                    Goal::Branch(_) => c.tree.root == plan.repo,
                                }
                        })
                        .min_by_key(|(_, c)| (!plan.in_place(&c.tree), c.tree.root != plan.repo))
                        .map(|(i, _)| i);
                }
                picker.plan = Some(plan);
            }
        }
    }

    pub(super) fn checkout_finished(&mut self, ctx: &Context, result: Result<Location, String>) {
        let picker = &mut self.picker.destination;
        picker.applying = false;
        // A failed switch invalidates the status and destination we showed.
        let plan = picker.plan.take();
        match result {
            Err(e) => {
                self.picker.error = e;
                if let Some(i) = picker.selected
                    && let Some(plan) = plan
                {
                    let path = &plan.choices[i].tree.root;
                    self.picker.error = format!("{}\n{}", path.display(), self.picker.error);
                    picker.path.clear();
                }
            }
            Ok(location) => {
                let current = plan.map(|plan| plan.resolved.clone());
                let same = location == self.session.location;
                let here = &self.session.location;
                let related = here.root() == location.root()
                    || here.remote().is_some() && here.remote() == location.remote();
                let file = self.session.visit().filter(|_| related).map(|visit| Hit {
                    line: visit.hit.line,
                    base: visit.hit.base,
                    ..Hit::file(visit.hit.path)
                });
                if !self.switch(ctx, location, Switch::Open) {
                    return;
                }
                self.edits = Default::default();
                self.session.leave_text();
                if same {
                    self.scan(None);
                } else {
                    self.focus_after_scan = file.map(|hit| Focus::File(hit.into(), None));
                }
                if let Some(tip) = current
                    && self.session.location.remote().is_some()
                {
                    self.session.tracking.checked(Ok(tip));
                }
                ctx.request_discard("Checked out revision");
            }
        }
    }

    pub(super) fn checkout_picker(&mut self, ctx: &Context) {
        let picker = &mut self.picker.destination;
        let Some(goal) = picker.goal.clone() else {
            return;
        };
        let hosted = matches!(goal, Goal::Hosted(_));
        let mut close = false;
        let mut open = None;
        let mut retry = false;
        let modal = picker_modal(Id::unique("checkout")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 90.).min(665.));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if hosted {
                        "Check out for review"
                    } else {
                        "Switch local branch"
                    })
                    .size(17.)
                    .strong(),
                );
                if !picker.applying {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = self.icons.button(ui, Icon::X, "", false).clicked();
                    });
                }
            });
            let desc = match &goal {
                Goal::Branch(name) => name.clone(),
                Goal::Hosted(r) => {
                    let project = r.project.url();
                    format!(
                        "{}   ·   {}",
                        r.label(),
                        project.trim_start_matches("https://")
                    )
                }
            };
            ui.add(Label::new(label(desc, ACCENT)).truncate());
            ui.add_space(6.);
            if self.picker.searching || picker.applying {
                ui.horizontal(|ui| {
                    spinner(ui, 18.);
                    ui.label(if self.picker.searching {
                        "Checking revision and worktrees…"
                    } else {
                        "Checking out files…"
                    });
                });
                return;
            }
            let Some(plan) = &picker.plan else {
                ScrollArea::vertical()
                    .id_salt("error")
                    .max_height(90.)
                    .show(ui, |ui| {
                        ui.add(Label::new(label(&self.picker.error, MINUS)).wrap());
                    });
                ui.horizontal(|ui| {
                    retry = button(ui, "Check again", true).clicked();
                    close |= button(ui, "Cancel", false).clicked();
                });
                return;
            };
            let enter = ui.memory(|m| m.focused().is_none()) && ui.input(keys::enter);
            if let Some(path) = plan.existing_branch() {
                ui.label("Already checked out here. Opening it leaves all files untouched.");
                ui.label(path.display().to_string());
                if button(ui, "Open worktree", true).clicked() || enter {
                    open = Some(path.to_owned());
                }
                return;
            }
            if let Some(review) = &plan.resolved.review {
                ui.add(Label::new(&review.title).truncate());
            }
            let sha = crate::git::ref_label(&plan.resolved.comparison.target);
            ui.label(label(
                if picker
                    .selected
                    .is_some_and(|i| plan.in_place(&plan.choices[i].tree))
                {
                    format!("View committed files at {sha}. Local edits stay in place.")
                } else if hosted {
                    format!("Check out {sha} with detached HEAD. Local branches won’t move.")
                } else {
                    format!("At {sha}   ·   Choose a worktree to switch.")
                },
                DIM,
            ));
            ui.add_space(6.);
            let height = (ctx.content_rect().height() - 340.).clamp(86., 310.);
            ScrollArea::vertical().max_height(height).show(ui, |ui| {
                for (i, c) in plan.choices.iter().enumerate() {
                    let tree = &c.tree;
                    let path = tree.root.display().to_string();
                    let name = tree.root.file_name().unwrap_or_default().to_string_lossy();
                    let here = self.session.location.root() == Some(&tree.root);
                    let current = if here { "   ·   Current" } else { "" };
                    let title = format!("{name}   ·   {}{current}", tree.branch);
                    let status = c.blocked.as_deref().unwrap_or(if plan.in_place(tree) {
                        "Already checked out"
                    } else {
                        "Tracked files clean"
                    });
                    let room = ui.available_width() - measure(ui, status) - 66.;
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(c.blocked.is_none(), |ui| {
                            ui.radio_value(&mut picker.selected, Some(i), fit(ui, &title, room))
                                .on_hover_text(&title);
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                Label::new(label(
                                    status,
                                    if c.blocked.is_some() { FG } else { DIM },
                                ))
                                .truncate(),
                            );
                        });
                    });
                    ui.indent(i, |ui| {
                        ui.label(label(fit(ui, &path, ui.available_width() - 15.), DIM))
                            .on_hover_text(path);
                    });
                }
            });
            ui.separator();
            ui.radio_value(&mut picker.selected, None, "Create a new worktree");
            if picker.selected.is_none() {
                ui.add(
                    TextEdit::singleline(&mut picker.path)
                        .desired_width(ui.available_width())
                        .margin(6),
                );
                ui.label(label(
                    "This directory stays on disk until you remove it with Git.",
                    DIM,
                ));
            }
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let title = match picker.selected {
                        None => "Create worktree",
                        Some(i) if plan.in_place(&plan.choices[i].tree) => "Open review",
                        Some(_) if hosted => "Check out here",
                        Some(_) => "Switch branch",
                    };
                    if button(ui, title, true).clicked() || enter {
                        let dest = picker.selected.map_or_else(
                            || Destination::New(picker.path.trim().into()),
                            |i| Destination::Existing(plan.choices[i].tree.clone()),
                        );
                        picker.applying = true;
                        self.picker.error.clear();
                        self.jobs.apply_checkout(plan.clone(), dest);
                    }
                    close |= button(ui, "Cancel", false).clicked();
                });
            });
        });
        if picker.applying {
            return;
        }
        if close || modal.should_close() {
            self.close();
        } else if let Some(path) = open {
            self.open_worktree(ctx, path);
        } else if retry {
            let path = std::mem::take(&mut picker.path);
            self.start_checkout(goal, None);
            self.picker.destination.path = path;
        }
    }

    pub(super) fn check_server(&mut self, ctx: &Context) {
        let Some(remote) = self.session.location.remote() else {
            return;
        };
        let tracking = &mut self.session.tracking;
        let Some(next) = tracking.next else { return };
        if matches!(remote.target, Target::Commit(_)) {
            return;
        }
        let wait = next.saturating_duration_since(Instant::now());
        if !ctx.input(|i| i.focused) {
            // An overdue check follows as soon as the reader is back.
        } else if !wait.is_zero() {
            ctx.request_repaint_after(wait);
        } else if self.session.location.preview() {
            if !self.busy {
                self.scan(None);
            }
        } else {
            self.jobs.check_server(remote.clone(), tracking.tip.clone());
            tracking.next = None;
        }
    }

    pub(super) fn update_checkout(&mut self) {
        let Some(remote) = self.session.location.remote() else {
            return;
        };
        // Confirm the exact revision being previewed or offered as an update.
        // If the worktree moved instead, check the review again first.
        let tracking = &self.session.tracking;
        let update = tracking
            .tip
            .as_ref()
            .filter(|_| tracking.matches != Some(false))
            .cloned();
        self.start_checkout(Goal::Hosted(remote.clone()), update);
    }
}
