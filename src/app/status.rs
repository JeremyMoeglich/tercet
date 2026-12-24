use super::*;
use crate::jobs::Issue;
use commands::Action;
use std::borrow::Cow;

pub(super) enum Notice {
    Info(String),
    Error(String),
}

pub(super) struct Warning<'a> {
    pub title: Cow<'a, str>,
    pub detail: &'a str,
    pub action: Action,
    button: Cow<'static, str>,
}

impl Warning<'_> {
    pub fn control(&self, ui: &mut Ui, busy: bool) -> Option<Action> {
        if busy && matches!(self.action, Action::Refresh) {
            ui.spinner();
            return None;
        }
        let mut response = ui.button(self.button.as_ref());
        if matches!(self.action, Action::Refresh) {
            response = response.on_hover_text(hint(ui, "Refresh", keys::REFRESH));
        }
        response.clicked().then_some(self.action)
    }
}

impl App {
    pub(super) fn message(&mut self, text: String) {
        // Further typing after a rejected edit must not cover the reason.
        if !matches!(self.notice, Some((_, Notice::Error(_)))) {
            self.notice = Some((Instant::now() + Duration::from_secs(3), Notice::Info(text)));
        }
    }

    pub(super) fn warn(&mut self, text: String) {
        self.notice = Some((Instant::now() + Duration::from_secs(6), Notice::Error(text)));
    }

    pub(super) fn unavailable(&self) -> bool {
        let r = &self.session;
        !r.disk_list() && r.s.is_none() && r.current.is_none() && r.issue.is_some()
    }

    pub(super) fn warning(&self) -> Option<Warning<'_>> {
        let r = &self.session;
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
            Issue::Git => (
                if r.s.is_some() {
                    format!("{title} · Could not start Git")
                } else {
                    crate::git::Unavailable.to_string()
                }
                .into(),
                "Retry",
                Action::Refresh,
            ),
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
                match r.location.pair().and_then(|pair| pair.missing()) {
                    Some(gone) => format!(
                        "{} no longer exists",
                        gone.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                    None => "Worktree no longer available".into(),
                },
                "Open…",
                Action::Open(Dialog::Places),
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
            button: button.into(),
        })
    }

    fn checkout_notice(&self) -> Option<Warning<'_>> {
        let Location::Checkout { comparison, .. } = &self.session.location else {
            return None;
        };
        let tracking = &self.session.tracking;
        let (title, button) = if tracking.matches == Some(false) {
            (
                "Checkout changed · viewing saved revision",
                "Check out again…".into(),
            )
        } else if let Some(detail) = &tracking.error {
            return Some(Warning {
                title: "Server unavailable · viewing saved revision".into(),
                button: "Retry".into(),
                detail,
                action: Action::Refresh,
            });
        } else {
            let next = &tracking.tip.as_ref()?.comparison;
            if next.target != comparison.target {
                let id = crate::git::ref_label(&next.target);
                ("Server revision changed", format!("Update to {id}…").into())
            } else if next.base != comparison.base {
                ("Base changed on server", "Update comparison…".into())
            } else {
                return None;
            }
        };
        Some(Warning {
            title: title.into(),
            button,
            detail: &comparison.target,
            action: Action::Open(Dialog::Checkout),
        })
    }

    pub(super) fn status(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        if let Some((until, _)) = &self.notice {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.notice = None;
            } else {
                ctx.request_repaint_after(left);
            }
        }
        let ready = |since: &Instant, ms| {
            let delay = Duration::from_millis(ms).saturating_sub(since.elapsed());
            if !delay.is_zero() {
                ctx.request_repaint_after(delay);
            }
            delay.is_zero()
        };
        let lookup = self
            .lookup
            .as_ref()
            .filter(|(since, _)| ready(since, 125))
            .map(|(_, note)| note);
        let indexing = match &self.session.doc {
            Some(Document::Text(t)) => t.book.as_ref().map(|b| b.status()),
            _ => None,
        }
        .filter(|state| !matches!(state, Ok((_, true))));
        let progress = self
            .progress
            .iter()
            .find(|(_, (since, _))| ready(since, 750));
        let warnings = [
            self.warning().filter(|_| !self.unavailable()),
            self.checkout_notice(),
        ];
        let activity = self.transfer.busy()
            || lookup.is_some()
            || self.notice.is_some()
            || indexing.is_some()
            || progress.is_some();
        let parts = warnings.iter().flatten().count() + usize::from(activity);
        if parts == 0 {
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
                    let width = (ui.available_width() + 12.) / parts as f32 - 12.;
                    let tracking = &self.session.tracking;
                    let busy = self.busy || (tracking.error.is_some() && tracking.next.is_none());
                    for (i, warning) in warnings.into_iter().flatten().enumerate() {
                        ui.allocate_ui(vec2(width, ui.available_height()), |ui| {
                            let color = if matches!(warning.action, Action::Open(Dialog::Checkout))
                                && tracking.matches != Some(false)
                            {
                                ACCENT
                            } else {
                                MINUS
                            };
                            action = action.or(warning.control(ui, busy));
                            ui.add(
                                Label::new(label(warning.title, color))
                                    .truncate()
                                    .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(warning.detail);
                        });
                        if i + 1 < parts {
                            ui.separator();
                        }
                    }
                    if self.transfer.busy() {
                        ui.add(Spinner::new().size(12.));
                        ui.label(label("Preparing selection   ·   Esc to cancel", DIM));
                    } else if let Some(note) = lookup {
                        ui.add(Spinner::new().size(12.));
                        let task = match note {
                            Lookup::Definition(word) | Lookup::Link(word, _) => {
                                format!("Finding {}", short(word, 24))
                            }
                            Lookup::Place => "Opening".into(),
                            Lookup::Step(_) => "Updating search".into(),
                        };
                        ui.label(label(format!("{task}   ·   Esc to cancel"), ACCENT));
                    } else if let Some((_, notice)) = &self.notice {
                        let message = match notice {
                            Notice::Info(text) => label(text, DIM),
                            Notice::Error(text) => label(text, MINUS),
                        };
                        ui.add(Label::new(message).truncate());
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
                                ui.add(
                                    Label::new(label(format!("Incomplete file · {e}"), MINUS))
                                        .truncate(),
                                );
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
