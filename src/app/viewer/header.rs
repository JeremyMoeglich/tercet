//! Keep the current file, version and change navigation visible. Display
//! preferences and overrides share one menu, even at narrow widths.
use super::{commands::Action, *};

impl Session {
    // Identify the revisions actually displayed, even for moving branches
    // and saved checkouts whose server review has since advanced.
    pub(in crate::app) fn endpoints(&self, ui: &mut Ui, mode: Mode) {
        let Some(s) = &self.s else { return };
        let [before, after] = self.side_labels();
        let mut show = |name: &str, id: Option<&str>| {
            let text = match id {
                Some(id) if id != crate::git::INDEX => format!("{name}    {id}"),
                // The view already goes by this name.
                _ if mode != Mode::Compare => return,
                _ => name.into(),
            };
            ui.label(label(text, DIM));
        };
        let value = |base| match self.location.pair() {
            Some(pair) if base => pair.before.to_str(),
            Some(pair) => pair.after.to_str(),
            None => s.revision(base),
        };
        if mode != Mode::Current && !self.snapshot_only() {
            show(before, value(true));
        }
        if mode != Mode::Previous {
            show(after, value(false));
        }
    }
}

// What the button of a review does now.
struct ReviewButton {
    action: Action,
    icon: Icon,
    color: Color32,
    name: &'static str,
    key: KeyboardShortcut,
}

impl App {
    pub(super) fn file_header(&mut self, ui: &mut Ui, hit: &Hit) -> Option<Format> {
        for side in [1, 0] {
            self.session.read_symbols(ui.ctx(), side);
        }
        let path = hit.path_on_side(
            self.session.s.as_deref(),
            self.session.view.mode == Mode::Previous,
        );
        let mut options = self.session.view.options;
        let info = self.session.display_info(path);
        let missing = matches!(self.session.doc, Some(Document::Missing));
        let DisplayInfo {
            file,
            format,
            encoding,
        } = info;
        let overlap = super::overlap(
            &self.session.overlaps,
            hit,
            format,
            file,
            self.session.s.as_deref(),
        );
        let mut follow = None;
        let mut up = None;
        let mut linked = false;
        let mut climb = false;
        let mut action = None;
        let mut layout = None;
        let mut anchor = Rect::NOTHING;
        let size = vec2(ui.available_width(), 43.);
        let header = Rect::from_min_size(ui.cursor().min, size);
        ui.painter().rect_filled(header, 0, HEADER);
        ui.painter()
            .hline(header.x_range(), header.bottom(), Stroke::new(1., BORDER));
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.);
            ui.spacing_mut().item_spacing.x = 2.;
            let button = self.review_button(hit);
            if let Some(button) = &button {
                action = self.review_controls(ui, hit, button);
            }
            // Switching back and forth leaves the button under the pointer. The
            // menu can grow toward the path without moving its own text. A file
            // that failed to open offers the other view in place of its contents.
            let failed = matches!(self.session.doc, Some(Document::Error { .. }));
            if !(missing || failed)
                && ui.available_width() > 220.
                && let Some((title, new_format, language)) =
                    super::alternative(&self.session, info, options)
            {
                let icon = new_format.about().icon;
                let names = [new_format, format].map(|f| f.about().short);
                let names = if ui.available_width() < 330. {
                    [""; 2]
                } else {
                    names
                };
                if self
                    .icons
                    .switch(ui, icon, names)
                    .on_hover_text(hint(ui, title, keys::SWITCH_VIEW))
                    .clicked()
                {
                    options.format = new_format;
                    options.language = language;
                }
            }
            if !missing {
                (anchor, layout) = self.display_controls(ui, info, &mut options, &mut action);
            }
            if !matches!(encoding, "" | "UTF-8") && ui.available_width() > 220. {
                ui.label(label(encoding, ACCENT));
            }
            if let Some(button) = &button {
                action = self.review_note(ui, hit, button).or(action.take());
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(9.);
                ui.spacing_mut().item_spacing.x = 6.;
                let old = self
                    .session
                    .change()
                    .and_then(|c| c.old.as_deref())
                    .filter(|_| self.session.view.mode == Mode::Compare);
                up = self.session.archive.trail(ui, path);
                let member = self.session.archive.name();
                let name = &*one_line(member.unwrap_or(path));
                let link = self.session.link.as_ref().filter(|_| member.is_none());
                let link = link.and_then(|link| link_target(ui, name, &link.target));
                let taken = link.as_ref().map_or(0., |(_, width)| *width);
                let width = ui.available_width() - taken;
                let response = path_label(ui, name, old.filter(|_| member.is_none()), width)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_ui(|ui| {
                        let mut title =
                            old.map_or_else(|| path.to_owned(), |old| format!("{old}  →  {path}"));
                        if let Some(link) = &self.session.link {
                            title = format!("{title}  →  {}", link.target);
                        }
                        ui.label(one_line(&self.session.archive.describe(title)));
                        if !self
                            .session
                            .change()
                            .is_some_and(crate::git::Change::repository)
                            && let Some(sizes) = file.description()
                        {
                            ui.weak(sizes);
                        }
                        super::file_details(ui, &self.session, format);
                        ui.weak(if member.is_some() {
                            "Click to copy entry path · Right-click for file actions"
                        } else {
                            "Click to copy path · Right-click for file actions"
                        });
                        if matches!(&self.session.doc,Some(Document::Text(t)) if t.editable) {
                            ui.label(format!(
                                "Edits save automatically · {} to undo",
                                ui.ctx().format_shortcut(&keys::UNDO)
                            ));
                        }
                    });
                if response.clicked() {
                    // Ctrl+C is for the text of the file again.
                    let labels = ui.ctx().plugin::<text_selection::LabelSelectionState>();
                    labels.lock().clear_selection();
                    action = Some(Action::CopyPath(hit.external && member.is_none()));
                }
                if let Some((text, _)) = link
                    && let Some(link) = &self.session.link
                {
                    linked = crate::theme::link(ui, text)
                        .on_hover_text(format!("Go to {}", link.target))
                        .clicked();
                }
                climb = self.within_label(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.saved_note(ui)
                });
                response.context_menu(|ui| {
                    let links: Vec<_> = overlap
                        .into_iter()
                        .flat_map(|overlap| crate::moves::listed(&overlap.links))
                        .collect();
                    if !links.is_empty() {
                        ui.menu_button(format!("Moved or copied ({})", links.len()), |ui| {
                            follow = move_list(ui, &links);
                        });
                    }
                    for a in [
                        Action::FileHistory,
                        Action::Locate,
                        Action::FileOnDisk(Desktop::DefaultApp),
                        Action::FileOnDisk(Desktop::Reveal),
                        Action::SaveCopy,
                        Action::CopyPath(false),
                        Action::CopyPath(true),
                        Action::CopyLocation,
                        Action::CopyFilePatch,
                    ] {
                        // Next to the file on disk, F1 is enough for the other.
                        let beside =
                            a == Action::SaveCopy && self.session.stored().contains(&Some(false));
                        if !beside && self.command_item(ui, a, None) {
                            action = Some(a);
                        }
                    }
                });
            });
        });
        self.viewer_button = anchor;
        if let Some(depth) = up {
            self.visit_member(None, depth, Jump::Start);
            return None;
        }
        if linked {
            self.follow_link();
            return None;
        }
        if climb {
            self.climb(ui.ctx());
            return None;
        }
        if let Some(link) = follow {
            let line = link.there.start;
            self.follow(link, line);
            return None;
        }
        if let Some((mode, paired)) = layout {
            if mode == Mode::Compare {
                match format {
                    Format::Image | Format::Pdf | Format::Video => self.preferences.wipe = paired,
                    _ if format.is_text() || format == Format::Hex => {
                        self.preferences.split = paired
                    }
                    _ => {}
                }
            }
            if mode != self.session.view.mode {
                action = Some(Action::SetMode(mode));
            }
        }
        if let Some(a) = action {
            self.run(ui.ctx(), a);
        } else if options != self.session.view.options {
            self.interpret(options);
        }
        Some(format)
    }

    // The function or type around the reading position. It only takes room
    // that the path leaves empty.
    fn within_label(&self, ui: &mut Ui) -> bool {
        let chosen = match &self.session.doc {
            Some(Document::Text(t)) => self.session.view.bytes_label(t),
            _ => None,
        };
        if let Some(chosen) = chosen {
            if ui.available_width() > measure(ui, &chosen) + 11. {
                ui.add_space(8.);
                ui.label(label(chosen, DIM));
            }
            return false;
        }
        let Some((side, symbol)) = self.session.within() else {
            return false;
        };
        let gap = 8.;
        let room = ui.available_width() - gap - 3.;
        let Some(name) = fit_within(ui, &symbol.within, room, PATH) else {
            return false;
        };
        ui.add_space(gap);
        let text = RichText::new(name).size(PATH).color(DIM);
        link(ui, text)
            .on_hover_ui(|ui| {
                if self.session.declares(side, symbol) {
                    ui.label(hint(ui, "Find its uses", keys::REFERENCES));
                } else {
                    ui.label(format!("Go to its declaration in line {}", symbol.line + 1));
                    if !crate::usage::title(&symbol.name) {
                        ui.weak("Click again there to find its uses");
                    }
                }
            })
            .clicked()
    }

    // It comes with every pause in typing, so nothing may move for it.
    fn saved_note(&self, ui: &mut Ui) {
        let Some(saved) = self.edits.saved else {
            return;
        };
        let wait = Duration::from_millis(1450).saturating_sub(saved.elapsed());
        if wait.is_zero() {
            return;
        }
        let (status, key, verb) = if self.edits.undone {
            ("Undone", keys::REDO, "redo")
        } else {
            ("Saved", keys::UNDO, "undo")
        };
        let help = format!("{} to {verb}", ui.ctx().format_shortcut(&key));
        let own = measure(ui, status) + 6.;
        if ui.available_width() > own + measure(ui, &help) + 20. {
            ui.label(label(help, DIM));
            ui.add_space(6.);
        }
        if ui.available_width() > own {
            ui.label(label(status, PLUS));
        }
        ui.ctx().request_repaint_after(wait);
    }

    // None for a file outside a review.
    fn review_button(&self, hit: &Hit) -> Option<ReviewButton> {
        use Action::*;
        let r = &self.session;
        let interrupted = r.interrupted();
        if interrupted.is_none() && !self.follows_changes() && !r.skip_mark() {
            return None;
        }
        let (action, icon, color, name) = if r.archive.inside() {
            let name = if r.archive.entry.is_some() {
                "Return to table"
            } else {
                "Return to archive"
            };
            (ResumeReview, Icon::Undo2, FG, name)
        } else if interrupted.is_some() {
            (ResumeReview, Icon::ArrowLeft, FG, "Resume review")
        } else if self.available(ShowUpdate) {
            (
                ShowUpdate,
                Icon::RotateCcwClock,
                ACCENT,
                "Show next edit on disk",
            )
        } else if r.skip_mark() || r.change().is_none() {
            (Mark(true), Icon::ArrowRight, FG, "Next unreviewed file")
        } else if r.marks.active.contains(&hit.path) {
            (Mark(false), Icon::CircleCheck, PLUS, "Mark unreviewed")
        } else if matches!(r.doc, Some(Document::Archive(_))) {
            (Mark(true), Icon::Check, FG, "Mark whole archive reviewed")
        } else {
            (Mark(true), Icon::Check, FG, "Mark reviewed")
        };
        let key = if action == Mark(false) {
            keys::REVIEWED
        } else {
            keys::ADVANCE
        };
        Some(ReviewButton {
            action,
            icon,
            color,
            name,
            key,
        })
    }

    // Keep review actions against a fixed edge. The file type and its
    // available versions can change under the pointer on every step.
    fn review_controls(&self, ui: &mut Ui, hit: &Hit, button: &ReviewButton) -> Option<Action> {
        use Action::*;
        let r = &self.session;
        let interrupted = r.interrupted();
        let entry = r.archive.inside();
        let step = self.can_step_change();
        let &ReviewButton {
            action: advance,
            icon,
            color,
            name,
            key,
        } = button;
        let enabled = self.available(advance);
        // Same icon slot even while a refresh removes the current hunk,
        // reports an outside edit, or steps into an archive member.
        let control = |ui: &mut Ui, enabled, icon, color| {
            let button = Button::image(self.icons.image(icon, color))
                .min_size(vec2(28., 27.))
                .frame_when_inactive(false);
            ui.add_enabled(enabled, button)
        };
        let mut action = None;
        // A file on its own has no others to continue with.
        if entry || r.location.single_file().is_none() {
            let response = control(ui, enabled, icon, color).on_hover_ui(|ui| {
                ui.label(hint(ui, name, key));
                if let Some(v) = interrupted.filter(|_| !entry) {
                    ui.label(v.hit.location(r.s.as_deref()));
                    ui.weak("Returns without marking any file");
                } else if advance == ShowUpdate {
                    ui.weak("This file changed outside the visible lines");
                } else if advance == Mark(true) {
                    if r.skip_mark() {
                        ui.weak("Continues without marking this file");
                    } else if r.marks.changed(&hit.path) {
                        ui.label(label("Changed since reviewed", ACCENT));
                    }
                    if r.list.all() {
                        ui.weak("Continues through unreviewed files in Changes");
                    } else if let Some(next) = r.neighbor(false, Next::Unreviewed) {
                        ui.label(label(format!("Then open {next}"), DIM));
                    } else if r.next_committed().is_some() {
                        ui.weak("Continues in the commit");
                    }
                    if self.available(MarkRepeats) {
                        let all = format!("All {} with this edit", r.unreviewed_repeats());
                        ui.label(hint(ui, &all, keys::ADVANCE_GROUP));
                    }
                }
            });
            if response.clicked() && !response.double_clicked() && !response.triple_clicked() {
                action = Some(advance);
            }
        }
        for (back, icon, name, key) in [
            (false, Icon::ArrowDown, "Next change", keys::NEXT_CHANGE),
            (
                true,
                Icon::ArrowUp,
                "Previous change",
                keys::PREVIOUS_CHANGE,
            ),
        ] {
            if control(ui, step, icon, FG)
                .on_hover_ui(|ui| {
                    ui.label(hint(ui, name, key));
                    if let Some(v) = interrupted {
                        ui.weak(format!("Continues from {}", v.hit.location(r.s.as_deref())));
                    } else if self.follows_changes()
                        && r.s.as_ref().is_some_and(|s| s.changes.len() > 1)
                    {
                        ui.weak("Continues through unreviewed files in Changes");
                    }
                })
                .clicked()
            {
                action = Some(StepChange(back));
            }
        }
        ui.separator();
        action
    }

    // Says more about the review button. It comes and goes beside the path,
    // where it moves no control.
    fn review_note(&self, ui: &mut Ui, hit: &Hit, button: &ReviewButton) -> Option<Action> {
        use Action::*;
        let r = &self.session;
        let interrupted = r.interrupted();
        let room = (ui.available_width() * 0.25).clamp(58., 164.);
        if let Some(commit) = r.committed() {
            let subject = cut(ui, &commit.subject, 1.6 * room, 13., ACCENT);
            if ui.available_width() < subject.size().x + 116. {
                return None;
            }
            return ui
                .add(Button::new(subject).frame_when_inactive(false))
                .on_hover_ui(|ui| {
                    ui.label("Show this change in its commit");
                    ui.weak(Name::commit(&commit.subject, &commit.id).to_string());
                })
                .clicked()
                .then_some(Committed);
        }
        let caption = if button.action == ShowUpdate {
            Some(match r.view.updates.len() {
                1 => "1 unseen edit".to_owned(),
                n => format!("{n} unseen edits"),
            })
        } else {
            interrupted.filter(|_| !r.archive.inside()).map(|v| {
                if hit.path == v.hit.path
                    && let Some(n) = v.hit.line
                {
                    return format!("Line {}", n + 1);
                }
                let path = v.hit.path_on_side(r.s.as_deref(), v.hit.base);
                fit(ui, hit.other_name(path), room)
            })
        }?;
        if ui.available_width() < measure(ui, &caption) + 116. {
            return None;
        }
        let &ReviewButton {
            action, name, key, ..
        } = button;
        let button = Button::new(label(caption, ACCENT)).frame_when_inactive(false);
        ui.add_enabled(self.available(action), button)
            .on_hover_text(hint(ui, name, key))
            .clicked()
            .then_some(action)
    }

    fn display_controls(
        &self,
        ui: &mut Ui,
        info: DisplayInfo,
        options: &mut Options,
        action: &mut Option<Action>,
    ) -> (Rect, Option<(Mode, bool)>) {
        let r = &self.session;
        let mode = r.view.mode;
        let [before, after] = r.file_labels();
        let (first, second, paired) = match info.format {
            Format::Text | Format::Formatted | Format::Terminal | Format::Hex => {
                ("Unified", "Split", self.preferences.split)
            }
            Format::Image | Format::Pdf | Format::Video => {
                ("Side by side", "Wipe", self.preferences.wipe)
            }
            _ => ("Compare", "", false),
        };
        // The last hunk can disappear while reading or editing. Keep its
        // layout and caret but make the change in status explicit.
        let unchanged = r.file_mode == Mode::Compare
            && r.change().is_none()
            && (r.location.pair().is_some()
                || matches!(&r.doc,Some(Document::Text(t)) if t.comparison == crate::document::Comparison::Same));
        let entry = r.entry_only();
        let selectable = r.only().is_none() && entry.is_none();
        let entry = entry.filter(|_| r.archive.entry.is_none());
        let repository = r.change().filter(|c| c.repository());
        let repository = repository.map(|c| match c.kind {
            _ if c.nested => "Nested repository",
            'A' => "New submodule",
            'D' => "Deleted submodule",
            _ => "Submodule",
        });
        let version = match r.change().map(|c| c.kind) {
            _ if entry == Some(Mode::Current) => "New entry",
            _ if entry == Some(Mode::Previous) => "Deleted entry",
            _ if r.committed().is_some() => "Committed",
            _ if matches!(r.route, Route::Gap(_)) => "No longer changed",
            _ if unchanged => "No changes",
            Some('A') if !r.snapshot_only() => repository.unwrap_or("New file"),
            Some('D') => repository.unwrap_or("Deleted file"),
            _ if mode == Mode::Previous => before,
            _ if mode == Mode::Current => after,
            _ if let Some(name) = repository => name,
            _ if paired => second,
            _ => first,
        };
        // Pictures and plain source speak for themselves, if there are any.
        let format = match info.format {
            Format::Text => None,
            format @ (Format::Image | Format::Pdf | Format::Video) => {
                let failed = matches!(r.doc, Some(Document::Error { .. }));
                failed.then_some(format.about().title)
            }
            format => Some(format.about().short),
        };
        let (prefix, version) = match format {
            Some(name)
                if mode == Mode::Compare && (second.is_empty() || ui.available_width() < 275.) =>
            {
                (String::new(), name)
            }
            Some(name) => (format!("{name} ·"), version),
            None => (String::new(), version),
        };
        let title = format!("{prefix} {version}");
        let title = title.trim_start();
        // The path gets some room too, but not in place of the version.
        let room = ui.available_width() - 36. - measure(ui, &prefix);
        let version = label(fit(ui, version, (room - 58.).max(room.min(60.))), FG);
        // On its own, the version keeps its exact place without the prefix.
        let button = if prefix.is_empty() {
            Button::new(version)
        } else {
            Button::new((label(prefix, FG), version))
        };
        let menu = ui
            .add(
                button
                    .right_text(self.icons.image(Icon::ChevronDown, DIM))
                    .frame_when_inactive(false),
            )
            .on_hover_ui(|ui| {
                ui.label(format!("{title} · View options"));
                if info.format == Format::Formatted {
                    ui.weak("Choose JSON source for original line numbers");
                }
                if r.current.as_ref().is_some_and(|hit| hit.external) {
                    ui.weak("Outside this project");
                } else if r.in_comparison() {
                    r.endpoints(ui, mode);
                }
            });
        let mut picked = None;
        menu_at(&menu, 300., |ui| {
            if selectable {
                let mut choose = |name: &str, choice: Mode, flag: bool| {
                    let selected = mode == choice && (choice != Mode::Compare || paired == flag);
                    let mut button = Button::selectable(selected, name);
                    if !selected && choice == Mode::Compare && self.available(Action::Split) {
                        button = button.shortcut_text(ui.ctx().format_shortcut(&keys::SPLIT));
                    }
                    if ui.add(button).clicked() {
                        picked = Some((choice, flag));
                        ui.close();
                    }
                };
                if mode == Mode::Compare || r.change().is_some() {
                    choose(first, Mode::Compare, false);
                    if !second.is_empty() {
                        choose(second, Mode::Compare, true);
                    }
                }
                choose(&format!("{before} only"), Mode::Previous, false);
                choose(&format!("{after} only"), Mode::Current, false);
                ui.separator();
            }
            self.display_menu(ui, info, options, action);
        });
        (menu.rect, picked)
    }

    fn display_menu(
        &self,
        ui: &mut Ui,
        info: DisplayInfo,
        options: &mut Options,
        action: &mut Option<Action>,
    ) {
        let DisplayInfo {
            file,
            format,
            encoding,
        } = info;
        let language = options.language_of(file);
        let title = format.title(language);
        // Shorten the name rather than wrap the row.
        let shortcut = ui.ctx().format_shortcut(&keys::VIEWER);
        let font = TextStyle::Button.resolve(ui.style());
        let around = measure_font(ui, &format!("Open as    …{shortcut}"), font.clone())
            + 2. * (ui.spacing().button_padding.x + ui.spacing().icon_spacing);
        let title = fit_font(ui, title, ui.available_width() - around, font);
        if ui
            .add(Button::new(format!("Open as    {title}…")).shortcut_text(shortcut))
            .clicked()
        {
            *action = Some(Action::Open(Dialog::Viewer));
        }
        if format.has_encoding() || format == Format::Table && !encoding.is_empty() {
            let selected = if encoding.is_empty() {
                ENCODINGS[options.encoding]
            } else {
                encoding
            };
            ui.menu_button(format!("Encoding    {selected}"), |ui| {
                ui.set_width(120.);
                ScrollArea::vertical()
                    .max_height(ui.ctx().content_rect().height() - 24.)
                    .show(ui, |ui| {
                        for (i, &enc) in ENCODINGS.iter().enumerate() {
                            menu_value(ui, &mut options.encoding, i, enc);
                        }
                    });
            });
        }
        let json = language == Language::JSON || format == Format::JsonExplorer;
        let kinds: &[Format] = match format {
            Format::Text | Format::Formatted | Format::JsonExplorer if json => {
                &[Format::Text, Format::Formatted, Format::JsonExplorer]
            }
            Format::Text | Format::Formatted if formatted::offered(language) => {
                &[Format::Text, Format::Formatted]
            }
            _ => &[],
        };
        if !kinds.is_empty() {
            let language = if json { Language::JSON } else { language };
            ui.separator();
            for &kind in kinds {
                let name = match kind {
                    Format::Text => format!("{} source", language.0),
                    _ => kind.title(language).to_owned(),
                };
                if ui.selectable_label(format == kind, name).clicked() {
                    options.format = kind;
                    options.language = Some(language);
                    ui.close();
                }
            }
        }
        if let Some((title, kind, language)) = super::alternative(&self.session, info, *options)
            && !kinds.contains(&kind)
            && ui
                .add(Button::new(title).shortcut_text(ui.ctx().format_shortcut(&keys::SWITCH_VIEW)))
                .clicked()
        {
            options.format = kind;
            options.language = language;
            ui.close();
        }
        let p = &self.preferences;
        if format.is_text() || format == Format::Hex {
            ui.separator();
            for (a, on) in [
                (Action::Wrap, p.wrap),
                (Action::Minimap, p.minimap),
                (Action::Whitespace, p.whitespace),
                (Action::Collapse, p.collapse),
                (Action::IgnoreSpace, p.ignore_space),
            ] {
                if self.command_item(ui, a, Some(on)) {
                    *action = Some(a);
                }
            }
        }
        if self.session.location.single_file().is_some() {
            ui.separator();
            for a in [Desktop::DefaultApp, Desktop::MakeDefault].map(Action::FileOnDisk) {
                if self.command_item(ui, a, None) {
                    *action = Some(a);
                }
            }
        }
    }
}

fn move_list(ui: &mut Ui, links: &[&crate::moves::Link]) -> Option<crate::moves::Link> {
    let mut follow = None;
    let width = links.iter().map(|l| l.path.len()).max().unwrap_or(0) as f32 * 7. + 280.;
    ui.set_width(picker_width(ui.ctx(), width.clamp(290., 620.)));
    ScrollArea::vertical()
        .max_height(420.)
        .show_rows(ui, 25., links.len(), |ui, range| {
            for &link in &links[range] {
                let title = link.label();
                if ui
                    .add(
                        Button::new(&title)
                            .min_size(vec2(ui.available_width(), 25.))
                            .truncate(),
                    )
                    .on_hover_text(title)
                    .clicked()
                {
                    follow = Some(link.clone());
                    ui.close();
                }
            }
        });

    follow
}

const PATH: f32 = 13.5;

// Where a link leads and the width this takes. The name of the link comes
// first, and its folder last.
fn link_target(ui: &Ui, path: &str, target: &str) -> Option<(text::LayoutJob, f32)> {
    let name = path.rsplit('/').next().unwrap();
    let arrow = "→  ";
    let around = measure_at(ui, arrow, PATH) + 15.;
    let room = ui.available_width() - measure_at(ui, name, PATH) - around - 4.;
    if room < 24. {
        return None;
    }
    let target = fit_at(ui, target, room, PATH);
    let width = measure_at(ui, &target, PATH) + around;
    let format = |color| TextFormat::simple(FontId::proportional(PATH), color);
    let mut job = text::LayoutJob::default();
    job.append(arrow, 0., format(DIM));
    job.append(&target, 0., format(ACCENT));
    Some((job, width))
}

// The basename gets first claim on the available width.
fn path_label(ui: &mut Ui, path: &str, old: Option<&str>, width: f32) -> Response {
    let (parent, name) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
    let size = PATH;
    let width = width - 3.;
    let font = FontId::proportional(size);
    let mut job = text::LayoutJob::default();
    let room = width - measure_at(ui, name, size);
    if !parent.is_empty() && room >= 28. {
        let dir = fit_at(ui, parent, room, size);
        job.append(&dir, 0., TextFormat::simple(font.clone(), DIM));
    }
    job.append(
        &fit_at(ui, name, width, size),
        0.,
        TextFormat::simple(font.clone(), FG),
    );
    // Never elide the arrow between a pair of paths. The tooltip keeps both.
    if let Some(old) = old {
        let suffix = format!("  ←  {}", one_line(old));
        if measure_at(ui, path, size) + measure_at(ui, &suffix, size) <= width {
            job.append(&suffix, 0., TextFormat::simple(font, DIM));
        }
    }
    ui.add(Label::new(job).truncate().sense(Sense::click()))
}
