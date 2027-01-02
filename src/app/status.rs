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
    pub detail: Cow<'a, str>,
    pub action: Action,
    button: Cow<'static, str>,
}

impl Warning<'_> {
    pub fn control(&self, ui: &mut Ui, busy: bool) -> Option<Action> {
        if busy && matches!(self.action, Action::Refresh) {
            spinner(ui, 18.);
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
        let nothing = match r.disk_list() {
            true => r.offline().is_some() && r.list.rows().is_empty(),
            false => r.s.is_none() && r.issue.is_some(),
        };
        nothing && r.current.is_none()
    }

    pub(super) fn warning(&self) -> Option<Warning<'_>> {
        let r = &self.session;
        if let Some(host) = r.location.host() {
            let shown = r.issue.is_some() || r.current.is_some() || !r.list.rows().is_empty();
            let connecting = shown && crate::ssh::connecting(host);
            if let Some(reason) = r.offline().or(connecting.then(|| "Connecting".into())) {
                return Some(Warning {
                    title: format!("Not connected to {}", crate::host::name(host)).into(),
                    detail: reason.into(),
                    action: Action::Refresh,
                    button: "Connect".into(),
                });
            }
        }
        let (issue, detail) = match (&r.issue, &r.list.tree().warning) {
            (Some((cause, detail)), _) => (cause, detail),
            (None, Some(detail)) => (&Issue::Folder, detail),
            (None, None) => (&Issue::Watch, r.disk_warning.as_ref()?),
        };
        let title = if r.s.is_some() {
            "Comparison out of date"
        } else {
            "Comparison unavailable"
        };
        let (title, button, action) = match issue {
            Issue::Program => (
                if r.s.is_some() {
                    format!("{title} · {detail}").into()
                } else {
                    detail.into()
                },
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
            Issue::Removed(main) => (
                match r.location.pair().and_then(|pair| pair.missing()) {
                    Some(gone) => format!(
                        "{} no longer exists",
                        gone.file_name().unwrap_or_default().to_string_lossy()
                    )
                    .into(),
                    None => "Worktree no longer available".into(),
                },
                main.as_ref().map_or("Open…", |_| "Open main worktree"),
                main.as_ref()
                    .map_or(Action::Open(Dialog::Places), |_| Action::MainWorktree),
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
            // It is connected again and the comparison is on its way.
            Issue::Scan | Issue::Connection => (title.into(), "Retry", Action::Refresh),
        };
        Some(Warning {
            title,
            detail: detail.into(),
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
                detail: detail.into(),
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
            detail: comparison.target.as_str().into(),
            action: Action::Open(Dialog::Checkout),
        })
    }

    /// Lasting trouble with something to do about it has a row of its own.
    pub(super) fn warnings(&mut self, ui: &mut Ui) {
        let warnings = [
            self.warning().filter(|_| !self.unavailable()),
            self.checkout_notice(),
        ];
        let count = warnings.iter().flatten().count();
        if count == 0 {
            return;
        }
        let mut action = None;
        Panel::bottom("warnings")
            .exact_size(30.)
            .frame(
                Frame::new()
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(10, 0)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let width = (ui.available_width() + 12.) / count as f32 - 12.;
                    let tracking = &self.session.tracking;
                    let host = self.session.location.host();
                    let busy = self.busy
                        || host.is_some_and(crate::ssh::connecting)
                        || (tracking.error.is_some() && tracking.next.is_none());
                    for (i, warning) in warnings.into_iter().flatten().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        ui.allocate_ui(vec2(width, ui.available_height()), |ui| {
                            let color = if matches!(warning.action, Action::Open(Dialog::Checkout))
                                && tracking.matches != Some(false)
                            {
                                ACCENT
                            } else {
                                MINUS
                            };
                            action = action.or(warning.control(ui, busy));
                            let mut text = text::LayoutJob::default();
                            let font = || FontId::proportional(13.);
                            text.append(
                                &warning.title,
                                0.,
                                text::TextFormat::simple(font(), color),
                            );
                            // A screenshot should be enough to tell what is wrong.
                            if color == MINUS && warning.title != warning.detail {
                                let detail = warning.detail.replace('\n', "   ·   ");
                                let format = text::TextFormat::simple(font(), DIM);
                                text.append(&format!("   ·   {detail}"), 0., format);
                            }
                            ui.add(Label::new(text).truncate().show_tooltip_when_elided(false))
                                .on_hover_text(warning.detail.as_ref());
                        });
                    }
                })
            });
        if let Some(action) = action {
            self.run(ui.ctx(), action);
        }
    }

    /// What is going on, if it has been for long enough to say so.
    fn passing(&mut self, ctx: &Context) -> Option<Passing> {
        if let Some((until, _)) = &self.notice {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.notice = None;
            } else {
                ctx.request_repaint_after(left);
            }
        }
        let working = |text: String, color| Passing {
            working: true,
            lasting: false,
            text: vec![(text, color)],
        };
        // Most copies are done before this could be read.
        if let Some((verb, since)) = self.transfer.progress()
            && overdue(ctx, since, 400)
        {
            let mut task = verb.to_owned();
            if let Some(save) = self.transfer.saving() {
                task = format!("{task} {}   ·   {}", save.name, size_label(save.done()));
                if let Some(size) = save.size {
                    task = format!("{task} of {}", size_label(size));
                }
            }
            return Some(working(format!("{task}   ·   Esc to cancel"), DIM));
        }
        let mut servers = self.progress.iter();
        let server = servers.find(|(_, (since, _))| overdue(ctx, *since, 750));
        if let Some((since, note)) = &self.lookup
            && overdue(ctx, *since, 125)
        {
            let task = match note {
                Lookup::Definition(word) | Lookup::Link(word, _) => {
                    format!("Finding {}", short(word, 24))
                }
                Lookup::Place | Lookup::Handover(_) => "Opening".into(),
                Lookup::Step(_) => "Updating search".into(),
            };
            let mut passing = working(format!("{task}   ·   Esc to cancel"), ACCENT);
            if matches!(note, Lookup::Definition(_))
                && let Some((name, (_, stage))) = server
            {
                passing.text.push((format!("   ·   {name}  {stage}"), DIM));
            }
            return Some(passing);
        }
        if let Some((_, notice)) = &self.notice {
            let (text, color) = match notice {
                Notice::Info(text) => (text, DIM),
                Notice::Error(text) => (text, MINUS),
            };
            return Some(Passing {
                working: false,
                lasting: false,
                text: vec![(text.clone(), color)],
            });
        }
        if let Some((name, (_, stage))) = server {
            return Some(Passing {
                working: true,
                lasting: true,
                text: vec![(format!("{name}  "), ACCENT), (stage.clone(), DIM)],
            });
        }
        match &self.session.doc {
            Some(Document::Text(t)) => {
                let (_, done) = t.book.as_ref()?.count().ok()?;
                (!done).then(|| working("Indexing file".into(), DIM))
            }
            _ => None,
        }
    }

    /// Lies over the bottom of `corner`, so nothing makes room for it or moves
    /// back afterwards. It stays there under the pointer, and a click on it is
    /// not for what it hides. Lists scroll far enough to show their end above
    /// it. Only the line with the caret keeps it off.
    pub(super) fn activity(&mut self, ui: &Ui, corner: Rect) {
        let caret = self.session.view.caret.take();
        let full = self.fullscreen.is_some();
        let passing = self.passing(ui.ctx());
        let Some(passing) = passing.filter(|passing| !full || !passing.lasting) else {
            return;
        };
        let taken = [caret, self.session.view.find.field_rect(ui.ctx())];
        let left = if passing.working { 32. } else { 10. };
        // A server can be busy for minutes, so its progress must not reach
        // over the page beside the sidebar.
        let (width, rows) = if passing.lasting {
            (corner.width(), 1)
        } else {
            // All of an error has to fit.
            (ui.max_rect().width(), 24)
        };
        let mut job = text::LayoutJob::default();
        for (text, color) in passing.text {
            let format = text::TextFormat::simple(FontId::proportional(13.), color);
            job.append(&text, 0., format);
        }
        job.wrap.max_width = (width - left - 14.).min(640.);
        job.wrap.max_rows = rows;
        let text = ui.painter().layout_job(job);
        let size = vec2(left + text.size().x + 12., (text.size().y + 12.).max(NOTE));
        let area = place(corner.left_bottom(), size, &taken);
        ui.interact(area, note(), Sense::click_and_drag());
        ui.painter()
            .rect(area, 0, POPUP, Stroke::new(1., BORDER), StrokeKind::Inside);
        if passing.working {
            let center = area.left_center() + vec2(17., 0.);
            paint_spinner(ui, Rect::from_center_size(center, Vec2::splat(14.)));
        }
        let at = area.left_center() + vec2(left, -text.size().y / 2.);
        ui.painter().galley(at, text, FG);
    }
}

fn note() -> Id {
    Id::unique("activity")
}

/// Whether the pointer is on a note and not on what that hides.
pub(super) fn pointed_at(ctx: &Context) -> bool {
    let note = ctx.read_response(note());
    note.is_some_and(|note| note.contains_pointer())
}

/// How high a note of one line is.
pub(super) const NOTE: f32 = 30.;

struct Passing {
    working: bool,
    lasting: bool,
    text: Vec<(String, Color32)>,
}

fn place(floor: Pos2, size: Vec2, taken: &[Option<Rect>]) -> Rect {
    let mut area = Rect::from_min_size(floor - vec2(0., size.y), size);
    while let Some(row) = taken.iter().flatten().find(|r| r.intersects(area)) {
        area = area.translate(vec2(0., row.top() - 1. - area.bottom()));
    }
    area
}

#[test]
fn a_message_stays_off_every_row_in_use() {
    let row = |top: f32| Some(Rect::from_min_size(pos2(40., top), vec2(1., 22.)));
    let floor = pos2(0., 600.);
    let area = |taken: &[_]| place(floor, vec2(200., 30.), taken);
    assert_eq!(area(&[row(200.), None]).left_bottom(), floor);
    // Leaving one row must not cover the next.
    let above = area(&[row(545.), row(578.)]);
    assert_eq!(above.bottom(), 544.);
}
