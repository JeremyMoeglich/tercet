use super::*;
use crate::jobs::Issue;
use commands::Action;
use std::borrow::Cow;

pub(super) struct Warning<'a> {
    pub title: Cow<'a, str>,
    pub detail: &'a str,
    pub action: Action,
    button: &'static str,
}

impl Warning<'_> {
    pub fn control(&self, ui: &mut Ui, busy: bool) -> Option<Action> {
        if busy && matches!(self.action, Action::Refresh) {
            ui.spinner();
            return None;
        }
        let mut response = ui.button(self.button);
        if matches!(self.action, Action::Refresh) {
            response = response.on_hover_text(hint(ui, "Refresh", keys::REFRESH));
        }
        response.clicked().then_some(self.action)
    }
}

impl App {
    pub(super) fn message(&mut self, text: String) {
        self.notice = Some((Instant::now(), text, DIM));
    }

    pub(super) fn warn(&mut self, text: String) {
        self.notice = Some((Instant::now(), text, MINUS));
    }

    pub(super) fn unavailable(&self) -> bool {
        let r = &self.review;
        !r.disk_list() && r.s.is_none() && r.current.is_none() && r.issue.is_some()
    }

    pub(super) fn warning(&self) -> Option<Warning<'_>> {
        let r = &self.review;
        let (issue, detail) = match &r.issue {
            Some((cause, detail)) => (cause, detail),
            None if let Some(detail) = &r.tree.warning => (&Issue::Folder, detail),
            None => (&Issue::Watch, r.disk_warning.as_ref()?),
        };
        let title = if r.s.is_some() {
            "Comparison out of date"
        } else {
            "Comparison unavailable"
        };
        let (title, button, action) = match issue {
            Issue::Revision(name) => (
                if r.s.is_some() {
                    format!("{title} · Cannot resolve {name}")
                } else {
                    format!("Cannot resolve {name}")
                }
                .into(),
                "Compare revisions…",
                Action::Open(Dialog::Revisions(Pick::Range)),
            ),
            Issue::Removed => (
                "Worktree no longer available".into(),
                "Open project…",
                Action::Open(Dialog::Scopes),
            ),
            Issue::Folder => (
                "Some files could not be listed".into(),
                "Refresh",
                Action::Refresh,
            ),
            Issue::Watch => ("Live updates limited".into(), "Refresh", Action::Refresh),
            Issue::Scan
                if r.location.preview()
                    && let Some(head) = r.s.as_ref().and_then(|s| s.right.as_deref()) =>
            {
                (
                    format!(
                        "Could not refresh preview · Showing {}",
                        crate::git::ref_label(head)
                    )
                    .into(),
                    "Retry",
                    Action::Refresh,
                )
            }
            Issue::Scan => (title.into(), "Retry", Action::Refresh),
        };
        Some(Warning {
            title,
            detail,
            action,
            button,
        })
    }

    pub(super) fn status(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        if let Some((since, _, color)) = &self.notice {
            let time = if *color == MINUS { 6 } else { 3 };
            let left = Duration::from_secs(time).saturating_sub(since.elapsed());
            if left.is_zero() {
                self.notice = None;
            } else {
                ctx.request_repaint_after(left);
            }
        }
        let ready = |since: &Instant| {
            let delay = Duration::from_millis(125).saturating_sub(since.elapsed());
            if !delay.is_zero() {
                ctx.request_repaint_after(delay);
            }
            delay.is_zero()
        };
        let lookup = self
            .lookup
            .as_ref()
            .filter(|(since, _)| ready(since))
            .map(|(_, note)| note);
        let indexing = match &self.review.doc {
            Some(Document::Text(t)) => t.book.as_ref().map(|b| b.count()),
            _ => None,
        }
        .filter(|state| !matches!(state, Ok((_, true))));
        let progress = self.progress.iter().find(|(_, (since, _))| ready(since));
        let warning = self.warning().filter(|_| !self.unavailable());
        let activity = self.edits.error.is_some()
            || self.transfer.busy()
            || lookup.is_some()
            || self.notice.is_some()
            || indexing.is_some()
            || progress.is_some();
        if !activity && warning.is_none() {
            return;
        }
        let mut action = None;
        Panel::bottom("status")
            .exact_size(30.)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(warning) = warning {
                        let width = ui.available_width() * if activity { 0.53 } else { 1. };
                        ui.allocate_ui(vec2(width, ui.available_height()), |ui| {
                            action = warning.control(ui, self.busy);
                            ui.add(
                                Label::new(label(warning.title, MINUS))
                                    .truncate()
                                    .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(warning.detail);
                        });
                        if activity {
                            ui.separator();
                        }
                    }
                    if let Some(error) = &self.edits.error {
                        if ui.button("Reload").clicked() {
                            action = Some(Action::Refresh);
                        }
                        ui.add(Label::new(label(error, MINUS)).truncate());
                    } else if self.transfer.busy() {
                        ui.add(Spinner::new().size(12.));
                        ui.label(label("Preparing selection   ·   Esc to cancel", DIM));
                    } else if let Some(note) = lookup {
                        ui.add(Spinner::new().size(12.));
                        let task = match note {
                            Lookup::Definition(word) => format!("Finding {}", short(word, 24)),
                            Lookup::Step(_) => "Updating search".into(),
                        };
                        ui.label(label(format!("{task}   ·   Esc to cancel"), ACCENT));
                    } else if let Some((_, text, color)) = &self.notice {
                        ui.add(Label::new(label(text, *color)).truncate());
                    } else if let Some((name, (_, stage))) = progress {
                        ui.add(Spinner::new().size(12.));
                        ui.label(label(name, ACCENT));
                        ui.add(Label::new(label(stage, DIM)).truncate());
                    } else if let Some(result) = indexing {
                        match result {
                            Ok(_) => {
                                ui.add(Spinner::new().size(12.));
                                ui.label(label("Indexing file", DIM));
                            }
                            Err(e) => {
                                ui.add(Label::new(label(e.to_string(), MINUS)).truncate());
                            }
                        }
                    }
                })
            });
        if let Some(action) = action {
            self.run(ui.ctx(), action);
        }
    }
}
