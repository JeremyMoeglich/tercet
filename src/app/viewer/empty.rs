//! Recovery and entry points when there is no displayable document.
use super::*;
use crate::pages::secret::{Closed, Locked};

impl App {
    pub(super) fn file_error(&mut self, ui: &mut Ui) {
        let r = &self.session;
        let (Some(Document::Error { error, other, .. }), Some(hit)) = (&r.doc, &r.current) else {
            return;
        };
        ui.add_space((ui.available_height() - 112.).max(0.) * 0.4);
        if r.change().is_some_and(|c| c.conflict.is_some())
            && r.s.as_ref().is_some_and(|s| s.indexed())
        {
            ui.label("There is no single staged version until the conflict is resolved.");
            ui.add_space(6.);
            if button(ui, "Uncommitted changes", true).clicked() {
                let path = hit.path.clone();
                self.review_layer(ui.ctx(), Local::All, &path);
            }
            return;
        }
        if let Some(large) = error.downcast_ref::<crate::ssh::Withheld>() {
            let (host, sizes) = (large.host.clone(), large.sizes);
            self.offer_download(ui, &host, sizes);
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
        // Nothing else may come of it.
        let alone = failed.filter(|_| *other).map(|i| {
            let mode = [Mode::Current, Mode::Previous][i];
            (format!("Open {} only", labels[1 - i]), mode)
        });
        let of_version = |title: String| match failed {
            Some(i) => format!("{} · {title}", labels[i]),
            None => title,
        };
        // Both versions are encrypted more often than not.
        let of_either = |title: String| match alone {
            Some(_) => of_version(title),
            None => title,
        };
        if let Some(closed) = error.downcast_ref::<Closed>() {
            ui.label(RichText::new(of_either(closed.what.clone())).size(18.));
            ui.label(label(closed.why, DIM));
            ui.add_space(6.);
            self.open_alone(ui, alone);
            return;
        }
        if let Some(locked) = error.downcast_ref::<Locked>() {
            // An archive around the open file can be the one that is locked.
            let around = locked.entry.as_deref().filter(|&name| {
                let open = r.archive.path.last().map(AsRef::as_ref);
                open.is_some_and(|open| open.rsplit('/').next() != name.rsplit('/').next())
            });
            let title = match around {
                Some(name) => format!("{} · {locked}", one_line(name)),
                None => locked.to_string(),
            };
            let title = of_either(title);
            let (note, color) = match &locked.problem {
                Some(problem) => (problem.as_str(), MINUS),
                None if locked.other => ("It has another password than those entered before", DIM),
                // The field stays where it is when there is more to say.
                None => (" ", DIM),
            };
            let note = label(note, color);
            self.ask_password(ui, &title, note);
            self.open_alone(ui, alone);
            return;
        }
        let video = error.is::<crate::document::media::video::Problem>();
        let missing = error.downcast_ref::<crate::document::media::raster::Unreadable>();
        let read_as = r.display_info(&hit.path).format;
        let info = r.display_info(&hit.path);
        let language = r.view.options.language_of(info.file);
        let unformatted = format!("Cannot format {}", language.0);
        let title = match format {
            Format::JsonExplorer => "Cannot open JSON explorer",
            Format::Formatted => &unformatted,
            _ if video => "Cannot play this file",
            _ if read_as == Format::Image => "Cannot show this file as an image",
            _ if read_as == Format::Pdf => "Cannot show this file as a PDF",
            _ if read_as == Format::Font => "Cannot show this file as a font",
            _ => "Cannot open file",
        };
        let title = match missing {
            Some(missing) => missing.to_string(),
            None => of_version(title.to_owned()),
        };
        // The title names the version already.
        let known = [0, 1].map(|i| crate::document::Side(i).to_string());
        let mut reasons: Vec<String> = vec![];
        for cause in error.chain().map(ToString::to_string) {
            // Some errors repeat the one below them or above.
            reasons.pop_if(|last| cause.contains(&**last));
            let said = reasons.last().is_some_and(|last| last.contains(&cause));
            if !said && !known.contains(&cause) && !title.contains(&cause) {
                reasons.push(cause);
            }
        }
        ui.label(RichText::new(title).size(18.));
        ui.label(label(reasons.join(": "), MINUS));
        ui.add_space(6.);
        // Whoever keeps the file may answer the next time.
        let again = error.is::<crate::document::Unread>()
            || error.chain().any(|cause| {
                let cause = cause.downcast_ref::<std::io::Error>();
                cause.is_some_and(|cause| cause.raw_os_error().is_some())
            });
        let path = hit.path.clone();
        if self.open_alone(ui, alone) {
            return;
        }
        let r = &self.session;
        let info = r.display_info(&path);
        let preview = matches!(info.file.format, Format::Image | Format::Pdf | Format::Font);
        let media = video || preview;
        let open = commands::Action::FileOnDisk(Desktop::DefaultApp);
        if media && self.available(open) && button(ui, Desktop::DefaultApp.label(), false).clicked()
        {
            self.run(ui.ctx(), open);
            return;
        }
        if let Some((title, ..)) = alternative(r, info, r.view.options) {
            if button(ui, hint(ui, title, keys::SWITCH_VIEW), false).clicked() {
                self.switch_view();
            }
        } else if again && button(ui, hint(ui, "Retry", keys::REFRESH), false).clicked() {
            self.refresh();
        }
    }

    fn open_alone(&mut self, ui: &mut Ui, version: Option<(String, Mode)>) -> bool {
        let Some((title, mode)) = version else {
            return false;
        };
        let open = button(ui, title, false).clicked();
        if open {
            self.change_mode(mode);
        }
        open
    }

    // Nothing large comes from another computer before the reader asks.
    fn offer_download(&mut self, ui: &mut Ui, host: &str, sizes: [Option<u64>; 2]) {
        let r = &self.session;
        let host = crate::host::name(host);
        let total = size_label(sizes.iter().flatten().sum());
        let (root, path) = match (r.location.root(), &r.current) {
            (Some(root), Some(hit)) => (root, &hit.path),
            _ => return,
        };
        if r.download.as_ref() == Some(path) {
            let (done, of) = crate::ssh::downloading(root, path).unwrap_or_default();
            let share = done as f32 / of.max(1) as f32;
            ui.label(RichText::new(format!("Downloading from {host}")).size(18.));
            ui.add(
                ProgressBar::new(share)
                    .desired_width(260.)
                    .text(format!("{} of {total}", size_label(done))),
            );
            ui.add_space(6.);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            if button(ui, "Cancel", false).clicked() {
                self.cancel_download();
            }
            return;
        }
        ui.label(RichText::new(format!("{total} on {host}")).size(18.));
        let mut reason = "Large files aren’t loaded over SSH before you ask for it".to_owned();
        if let [Some(before), Some(after)] = sizes {
            let [before, after] = [before, after].map(size_label);
            let labels = r.file_labels();
            reason = format!(
                "{} {before}   ·   {} {after}\n{reason}",
                labels[0], labels[1]
            );
        }
        ui.label(label(reason, DIM));
        ui.add_space(6.);
        if button(ui, format!("Download {total}"), true).clicked() {
            self.download();
        } else if self.available(commands::Action::SaveCopy)
            && button(ui, "Save a copy…", false).clicked()
        {
            self.run(ui.ctx(), commands::Action::SaveCopy);
        }
    }

    pub(super) fn missing_file(&mut self, ui: &mut Ui) {
        let r = &self.session;
        let title = match r.s.as_ref().and_then(|s| s.right.as_deref()) {
            Some(crate::git::INDEX) => "No staged version of this file",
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
            if problem.title == problem.detail {
                // The title says it all.
            } else if matches!(problem.action, commands::Action::Refresh) {
                ui.add(Label::new(label(problem.detail.as_ref(), DIM)).wrap());
            } else {
                title.on_hover_text(problem.detail.as_ref());
            }
            ui.add_space(6.);
            let gone = matches!(r.issue, Some((crate::jobs::Issue::Removed(_), _)));
            let offline = r.offline().is_some();
            let open = matches!(problem.action, commands::Action::Open(Dialog::Places));
            if let Some(action) = problem.control(ui, self.busy) {
                self.run(ui.ctx(), action);
            }
            if !gone
                && !offline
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
            || (r.list.rows().is_empty() && r.list.filtering())
            || self.beginning()
        {
            spinner(ui, 18.);
            ui.label(label(
                if r.disk_list() {
                    "Reading folder…"
                } else {
                    "Reading changes…"
                },
                DIM,
            ));
        } else {
            let empty = r.list.rows().is_empty();
            let (title, other) = if empty {
                r.empty_list()
            } else {
                ("Select a file".into(), None)
            };
            ui.label(RichText::new(title).size(20.));
            ui.add_space(8.);
            ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
            if let Some((name, action)) = &other
                && button(ui, name, true).clicked()
            {
                self.run(ui.ctx(), *action);
                return;
            }
            if empty && r.list.filter().active() {
                if button(ui, "Clear filters", other.is_none()).clicked() {
                    self.refilter(tree::Filter::clear);
                }
            } else if empty && r.list.all() {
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
