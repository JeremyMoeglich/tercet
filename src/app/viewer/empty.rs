//! Recovery and entry points when there is no displayable document.
use super::*;

impl App {
    pub(super) fn file_error(&mut self, ui: &mut Ui) {
        let r = &self.session;
        let Some(Document::Error(error)) = &r.doc else {
            return;
        };
        ui.add_space((ui.available_height() - 112.).max(0.) * 0.4);
        if r.change().is_some_and(|c| c.conflict.is_some())
            && r.s.as_ref().is_some_and(|s| s.indexed())
            && let Some(hit) = &r.current
        {
            ui.label("There is no single staged version until the conflict is resolved.");
            ui.add_space(6.);
            if button(ui, "Compare HEAD to disk", true).clicked() {
                let path = hit.path.clone();
                self.review_layer(ui.ctx(), Local::All, &path);
            }
            return;
        }
        let format = r.view.options.format;
        let labels = r.file_labels();
        let failed = error
            .downcast_ref::<crate::document::Side>()
            .map(|side| side.0)
            .filter(|_| {
                r.view.mode == Mode::Compare
                    && r.change().is_some()
                    && r.only().is_none()
                    && r.entry_only().is_none()
            });
        let video = error.is::<crate::document::media::video::Problem>();
        let json = matches!(format, Format::JsonExplorer | Format::JsonFormatted);
        if error.is::<crate::document::Side>() || json {
            let title = match format {
                Format::JsonExplorer => "Cannot open JSON explorer",
                Format::JsonFormatted => "Cannot format JSON",
                _ if video => "Cannot play this file",
                _ => "Cannot open file",
            };
            let title = match failed {
                Some(i) => format!("{} · {title}", labels[i]),
                None => title.to_owned(),
            };
            ui.label(RichText::new(title).size(18.));
            ui.label(label(error.root_cause().to_string(), MINUS));
            ui.add_space(6.);
        } else {
            ui.label(label(format!("{error:#}"), MINUS));
        }
        if json && button(ui, hint(ui, "Show source", keys::DEFINITION), false).clicked() {
            self.explore_json();
            return;
        }
        if let Some(i) = failed
            && button(ui, format!("Open {} only", labels[1 - i]), false).clicked()
        {
            self.change_mode(if i == 0 {
                Mode::Current
            } else {
                Mode::Previous
            });
            return;
        }
        if json {
            return;
        }
        let open = commands::Action::FileOnDisk(Desktop::DefaultApp);
        if video && self.available(open) && button(ui, Desktop::DefaultApp.label(), false).clicked()
        {
            self.run(ui.ctx(), open);
            return;
        }
        let alternative = if error.is::<crate::document::Unreadable>() {
            None
        } else if let Some(crate::table::Problem(kind)) =
            error.downcast_ref::<crate::table::Problem>()
        {
            use crate::table::Input;
            Some(match kind {
                Input::Workbook => ("Browse archive", Format::Archive),
                Input::Database => ("Show Hex", Format::Hex),
                Input::Csv | Input::Tsv => ("Show source", Format::Text),
            })
        } else if format == Format::Markdown {
            Some(("Show source", Format::Text))
        } else if error.is::<crate::pages::Compression>() {
            Some(("Show compressed bytes", Format::Compressed))
        } else if failed.is_some()
            || video
            || format == Format::Archive
            || error.is::<crate::pages::archive::Kind>()
        {
            Some(("Show Hex", Format::Hex))
        } else {
            None
        };
        if let Some((text, other)) = alternative
            && other != format
            && button(ui, text, false).clicked()
        {
            self.interpret(Options {
                format: other,
                ..r.view.options
            });
        } else if button(ui, hint(ui, "Retry", keys::REFRESH), false).clicked() {
            self.refresh();
        }
    }

    pub(super) fn missing_file(&mut self, ui: &mut Ui) {
        let r = &self.session;
        let title = match r.s.as_ref().and_then(|s| s.right.as_deref()) {
            Some(crate::git::INDEX) => "File missing from staging area",
            Some(_) => "File not in this revision",
            None => "File not on disk",
        };
        ui.add_space(ui.available_height().max(0.) * 0.4);
        ui.label(RichText::new(title).size(20.));
        ui.add_space(8.);
        if self.can_step_change() {
            if button(ui, hint(ui, "Next change", keys::NEXT_CHANGE), true).clicked() {
                self.step_changes(1);
            }
        } else if self.available(commands::Action::Open(Dialog::Paths))
            && button(ui, hint(ui, "Go to file", keys::FILES), false).clicked()
        {
            self.dialog(Dialog::Paths);
        }
    }

    pub(super) fn empty_viewer(&mut self, ui: &mut Ui) {
        let r = &self.session;
        ui.add_space((ui.available_height() - 210.).max(0.) * 0.45);
        if self.unavailable()
            && let Some(problem) = self.warning()
        {
            let title = ui.label(RichText::new(problem.title.as_ref()).size(20.));
            if matches!(problem.action, commands::Action::Refresh) {
                ui.add(Label::new(label(problem.detail, DIM)).wrap());
            } else {
                title.on_hover_text(problem.detail);
            }
            ui.add_space(6.);
            let open = matches!(problem.action, commands::Action::Open(Dialog::Places));
            if let Some(action) = problem.control(ui, self.busy) {
                self.run(ui.ctx(), action);
            }
            if !open
                && self.session.location.comparison().is_some()
                && button(ui, "Browse files on disk", false).clicked()
            {
                self.sidebar_hidden = false;
                self.on_disk(ui.ctx());
            }
            if !open && button(ui, hint(ui, "Open another place", keys::PLACES), false).clicked() {
                self.dialog(Dialog::Places);
            }
        } else if (self.busy && !r.disk_list() && r.s.is_none())
            || (r.rows.is_empty() && r.filtering)
        {
            ui.spinner();
            ui.label(label(
                if r.disk_list() {
                    "Reading folder…"
                } else {
                    "Reading changes…"
                },
                DIM,
            ));
        } else {
            let empty = r.rows.is_empty();
            let (title, other) = if empty {
                r.empty_list()
            } else {
                ("Select a file".into(), None)
            };
            ui.label(RichText::new(title).size(20.));
            ui.add_space(8.);
            if let Some((name, action)) = &other
                && button(ui, name, true).clicked()
            {
                self.run(ui.ctx(), *action);
                return;
            }
            if empty && r.filter.active() {
                if button(ui, "Clear filters", other.is_none()).clicked() {
                    self.session.filter.clear();
                    self.refilter();
                }
            } else if empty && r.filter.all {
                if button(ui, hint(ui, "Refresh folder", keys::REFRESH), true).clicked() {
                    self.refresh();
                }
            } else {
                let browse = if r.snapshot() {
                    "Browse snapshot"
                } else {
                    "All files"
                };
                if empty && button(ui, browse, other.is_none()).clicked() {
                    self.sidebar_hidden = false;
                    self.show_all(true);
                }
                if button(ui, hint(ui, "Go to file", keys::FILES), !empty).clicked() {
                    self.dialog(Dialog::Paths)
                }
            }
        }
    }
}
