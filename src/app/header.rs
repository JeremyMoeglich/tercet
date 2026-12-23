//! Keep the current file, version and change navigation visible. Display
//! preferences and overrides share one menu, even at narrow widths.
use super::{commands::Action, *};
use crate::language::Language;

impl Review {
    // Identify the revisions actually displayed, even for moving branches
    // and saved checkouts whose server review has since advanced.
    pub(super) fn endpoints(&self, ui: &mut Ui, mode: Mode) {
        let Some(s) = &self.s else { return };
        let [before, after] = self.side_labels();
        let mut show = |name, id: Option<&str>| {
            let value = match id {
                Some(crate::git::INDEX) => "Git index",
                None => "Files on disk",
                Some(hash) => hash,
            };
            ui.label(label(format!("{name}    {value}"), DIM));
        };
        if mode != Mode::Current && !self.location.snapshot_only() {
            show(before, Some(&s.left));
        }
        if mode != Mode::Previous {
            show(after, s.right.as_deref());
        }
    }
}

impl App {
    pub(super) fn file_header(&mut self, ui: &mut Ui, hit: &Hit) -> Option<Format> {
        let path = hit.path_on_side(
            self.review.s.as_deref(),
            self.review.view.mode == Mode::Previous,
        );
        let mut options = self.review.view.options;
        let info = self.review.file_info(path);
        let missing = matches!(self.review.doc, Some(Document::Missing));
        let (file, format, encoding) = info;
        let links = viewer::links(
            self.review.moves.as_ref().filter(|_| file.source_lines()),
            hit,
            format,
        );
        let mut follow = None;
        let mut up = None;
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
            action = self.review_controls(ui, hit);
            if !missing {
                (anchor, layout) = self.display_controls(ui, info, &mut options, &mut action);
            }
            if !missing
                && ui.available_width() > 125.
                && let Some((icon, title, new_format, language)) =
                    viewer::alternative(&self.review, file, format, options)
                && self
                    .icons
                    .button(
                        ui,
                        icon,
                        if ui.available_width() < 204. {
                            ""
                        } else {
                            match new_format {
                                Format::JsonExplorer => "Explore",
                                Format::JsonFormatted => "Formatted",
                                Format::Image => "Preview",
                                Format::Text => "Source",
                                Format::Archive => "Archive",
                                Format::Table => "Table",
                                _ => "PDF",
                            }
                        },
                        false,
                    )
                    .on_hover_text(title)
                    .clicked()
            {
                options.format = new_format;
                options.language = language;
            }
            if !matches!(encoding, "" | "UTF-8") && ui.available_width() > 220. {
                ui.label(label(encoding, ACCENT));
            }
            if let Some(saved) = self.edits.saved {
                let wait = Duration::from_millis(1450).saturating_sub(saved.elapsed());
                if !wait.is_zero() && ui.available_width() > 142. {
                    let (status, key, verb) = if self.edits.undone {
                        ("Undone", keys::REDO, "redo")
                    } else {
                        ("Saved", keys::UNDO, "undo")
                    };
                    let help = format!("{} to {verb}", ui.ctx().format_shortcut(&key));
                    let status = label(status, PLUS);
                    if ui.available_width() > 395. {
                        ui.label(label(help, DIM));
                        ui.add_space(6.);
                        ui.label(status);
                    } else {
                        ui.label(status).on_hover_text(help);
                    }
                    ui.ctx().request_repaint_after(wait);
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(9.);
                ui.spacing_mut().item_spacing.x = 6.;
                if self.review.in_comparison()
                    && ui.available_width() > 172.
                    && self
                        .icons
                        .button(ui, Icon::RotateCcwClock, "", false)
                        .on_hover_text(hint(ui, "File history", keys::FILE_HISTORY))
                        .clicked()
                {
                    action = Some(Action::FileHistory);
                }
                let old = self
                    .review
                    .change()
                    .and_then(|c| c.old.as_deref())
                    .filter(|_| self.review.view.mode == Mode::Compare);
                let title = old.map(|old| format!("{old}  →  {path}"));
                up = self.review.archive.trail(ui, path);
                let member = self.review.archive.name();
                let inner = member.map(archive::display);
                let response =
                    path_label(ui, inner.as_deref().or(title.as_deref()).unwrap_or(path))
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_ui(|ui| {
                            ui.label(
                                self.review
                                    .archive
                                    .describe(title.as_deref().unwrap_or(path).to_owned()),
                            );
                            if !self
                                .review
                                .change()
                                .is_some_and(|c| c.modes.contains(&crate::git::GITLINK))
                                && let Some(sizes) = file.description()
                            {
                                ui.weak(sizes);
                            }
                            viewer::file_details(ui, &self.review, format);
                            ui.weak(if member.is_some() {
                                "Click to copy entry path · Right-click for archive actions"
                            } else {
                                "Click to copy path · Right-click for file actions"
                            });
                            if matches!(&self.review.doc,Some(Document::Text(t)) if t.editable) {
                                ui.label(format!(
                                    "Edits save automatically · {} to undo",
                                    ui.ctx().format_shortcut(&keys::UNDO)
                                ));
                            }
                        });
                if response.clicked() {
                    action = Some(Action::CopyPath(hit.external && member.is_none()));
                }
                response.context_menu(|ui| {
                    if !links.is_empty() {
                        ui.menu_button(format!("Moved code ({})", links.len()), |ui| {
                            follow = move_list(ui, links);
                        });
                    }
                    for a in [
                        Action::FileHistory,
                        Action::Locate,
                        Action::FileOnDisk(Desktop::DefaultApp),
                        Action::FileOnDisk(Desktop::Reveal),
                        Action::CopyPath(false),
                        Action::CopyPath(true),
                        Action::CopyLocation,
                        Action::CopyFilePatch,
                    ] {
                        if self.command_item(ui, a, None) {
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
        if let Some(link) = follow {
            let line = link.there.start;
            self.follow(link, line);
            return None;
        }
        if let Some((mode, paired)) = layout {
            let view = &mut self.review.view;
            if mode == Mode::Compare {
                match &self.review.doc {
                    Some(Document::Text(t))
                        if view.mode == Mode::Compare && paired != view.split =>
                    {
                        view.change_split(t, paired)
                    }
                    _ if matches!(format, Format::Image | Format::Pdf | Format::Video) => {
                        view.wipe = paired
                    }
                    _ if format.is_text() || format == Format::Hex => view.split = paired,
                    _ => {}
                }
            }
            if mode != view.mode {
                action = Some(Action::SetMode(mode));
            }
        }
        if let Some(a) = action {
            self.run(ui.ctx(), a);
        } else if options != self.review.view.options {
            self.interpret(options);
        }
        Some(format)
    }

    // Keep review actions against a fixed edge. The file type and its
    // available versions can change under the pointer on every step.
    fn review_controls(&self, ui: &mut Ui, hit: &Hit) -> Option<Action> {
        use Action::*;
        let r = &self.review;
        let interrupted = r.interrupted();
        let entry = !r.archive.path.is_empty();
        let step = self.can_step_change();
        if !step && interrupted.is_none() && r.change().is_none() && !r.skip_mark() {
            return None;
        }
        let (advance, icon, color, name) = if entry {
            (ResumeReview, Icon::Undo2, FG, "Return to archive")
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
        // Same icon slot even while a refresh removes the current hunk,
        // reports an outside edit, or steps into an archive member.
        let key = if advance == Mark(false) {
            keys::REVIEWED
        } else {
            keys::ADVANCE
        };
        let enabled = self.available(advance);
        let control = |ui: &mut Ui, enabled, icon, color| {
            let button = Button::image(self.icons.image(icon, color))
                .min_size(vec2(28., 27.))
                .frame_when_inactive(false);
            ui.add_enabled(enabled, button)
        };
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
                if r.filter.all {
                    ui.weak("Continues through unreviewed files in Changes");
                } else if let Some(next) = r.neighbor(false, true) {
                    ui.label(label(format!("Then open {next}"), DIM));
                }
            }
        });
        let mut action =
            (response.clicked() && !response.double_clicked() && !response.triple_clicked())
                .then_some(advance);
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
        let caption = if advance == ShowUpdate {
            Some(match r.view.updates.len() {
                1 => "1 unseen edit".to_owned(),
                n => format!("{n} unseen edits"),
            })
        } else {
            interrupted.filter(|_| !entry).map(|v| {
                let path = v.hit.path_on_side(r.s.as_deref(), v.hit.base);
                fit(
                    ui,
                    hit.other_name(path),
                    (ui.available_width() * 0.19).clamp(58., 164.),
                )
            })
        };
        if let Some(caption) = caption
            && ui.available_width() > 226.
        {
            let button = Button::new(label(caption, ACCENT)).frame_when_inactive(false);
            if ui
                .add_enabled(enabled, button)
                .on_hover_text(hint(ui, name, key))
                .clicked()
            {
                action = Some(advance);
            }
            ui.separator();
        }
        action
    }

    fn display_controls(
        &self,
        ui: &mut Ui,
        info: (FileInfo, Format, &str),
        options: &mut Options,
        action: &mut Option<Action>,
    ) -> (Rect, Option<(Mode, bool)>) {
        let r = &self.review;
        let mode = r.view.mode;
        let [before, after] = r.file_labels();
        let (first, second, paired) = match info.1 {
            Format::Text | Format::JsonFormatted | Format::Hex => {
                ("Unified", "Split", r.view.split)
            }
            Format::Image | Format::Pdf | Format::Video => ("Side by side", "Wipe", r.view.wipe),
            _ => ("Compare", "", false),
        };
        // The last hunk can disappear while reading or editing. Keep its
        // layout and caret but make the change in status explicit.
        let unchanged = r.file_mode == Mode::Compare
            && r.change().is_none()
            && matches!(&r.doc,Some(Document::Text(t)) if t.comparison == crate::document::Comparison::Same);
        let version = match mode {
            Mode::Previous => before,
            Mode::Current => after,
            Mode::Compare if paired => second,
            Mode::Compare => first,
        };
        let entry = r.entry_only();
        let selectable = r.only().is_none() && entry.is_none();
        let can_compare = selectable && (mode == Mode::Compare || r.change().is_some());
        let compact = ui.available_width() < 480.;
        let tabs =
            can_compare && !compact && !unchanged && mode == Mode::Compare && !second.is_empty();
        let title = match info.1 {
            Format::JsonFormatted => "Formatted",
            Format::JsonExplorer => "Explorer",
            Format::Hex => "Hex",
            Format::Archive => "Archive",
            Format::Table => "Table",
            _ if compact && can_compare && !unchanged => version,
            _ => "View",
        };
        let menu = ui
            .add(
                Button::new(label(title, FG))
                    .right_text(self.icons.image(Icon::ChevronDown, DIM))
                    .frame_when_inactive(false),
            )
            .on_hover_ui(|ui| {
                if info.1 == Format::JsonFormatted {
                    ui.label("Formatted preview · Choose JSON source to see original line numbers");
                } else {
                    ui.label("Versions and display options");
                }
                if r.in_comparison() {
                    r.endpoints(ui, mode);
                }
            });
        let mut picked = None;
        Popup::menu(&menu).show(|ui| {
            if selectable {
                let mut choose = |name: &str, choice: Mode, flag: bool| {
                    let selected = mode == choice && (choice != Mode::Compare || paired == flag);
                    if ui
                        .selectable_label(selected, name)
                        .on_hover_ui(|ui| r.endpoints(ui, choice))
                        .clicked()
                    {
                        picked = Some((choice, flag));
                        ui.close();
                    }
                };
                if !tabs && can_compare {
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
        if title != version
            && !(mode == Mode::Compare && matches!(info.1, Format::Archive | Format::Table))
        {
            ui.separator();
            if tabs {
                for (title, flag) in [(second, true), (first, false)] {
                    let tab =
                        self.foil
                            .tab(ui, Surface::ModeTab, title, paired == flag, Sense::click());
                    if tab.on_hover_ui(|ui| r.endpoints(ui, mode)).clicked() {
                        picked = Some((mode, flag));
                    }
                }
            } else if mode != Mode::Compare && can_compare && !compact {
                self.foil
                    .tab(ui, Surface::ModeTab, version, true, Sense::hover())
                    .on_hover_ui(|ui| r.endpoints(ui, mode));
                if self
                    .foil
                    .tab(ui, Surface::ModeTab, "Diff", false, Sense::click())
                    .clicked()
                {
                    picked = Some((Mode::Compare, paired));
                }
            } else {
                let pad = ui.spacing().button_padding.x;
                ui.add_space(pad);
                let state = match r.change().map(|c| c.kind) {
                    _ if entry == Some(Mode::Current) => "New entry",
                    _ if entry == Some(Mode::Previous) => "Deleted entry",
                    _ if matches!(r.route, Route::Gap(_)) => "No longer changed",
                    _ if unchanged => "No changes",
                    Some('A') if !r.location.snapshot_only() => "New file",
                    Some('D') => "Deleted file",
                    _ => version,
                };
                let status = ui.label(label(state, DIM));
                if r.current.as_ref().is_some_and(|hit| hit.external) {
                    status.on_hover_text("Definition outside this project");
                } else if matches!(r.route, Route::Gap(_)) {
                    status.on_hover_ui(|ui| {
                        ui.label("The file is no longer in this comparison");
                        if let Some(next) = r.neighbor(false, true) {
                            ui.label(hint(ui, &format!("Continue with {next}"), keys::ADVANCE));
                        }
                    });
                } else if r.in_comparison() {
                    status.on_hover_ui(|ui| r.endpoints(ui, mode));
                }
                ui.add_space(pad);
            }
        }
        (menu.rect, picked)
    }

    fn display_menu(
        &self,
        ui: &mut Ui,
        (file, format, encoding): (FileInfo, Format, &str),
        options: &mut Options,
        action: &mut Option<Action>,
    ) {
        ui.set_min_width(238.);
        let language = options.language.unwrap_or(file.language);
        let title = viewer::name(
            format,
            language,
            file.format == Format::Image && file.language == Language::XML,
        );
        if ui
            .add(
                Button::new(format!("Open as    {title}…"))
                    .shortcut_text(ui.ctx().format_shortcut(&keys::VIEWER)),
            )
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
                for (i, &enc) in ENCODINGS.iter().enumerate() {
                    if ui.selectable_value(&mut options.encoding, i, enc).clicked() {
                        ui.close();
                    }
                }
            });
        }
        if (format.is_text() && language == Language::JSON) || format == Format::JsonExplorer {
            ui.separator();
            for (name, kind) in [
                ("JSON source", Format::Text),
                ("Formatted JSON", Format::JsonFormatted),
                ("JSON explorer", Format::JsonExplorer),
            ] {
                if ui.selectable_label(format == kind, name).clicked() {
                    options.format = kind;
                    options.language = Some(Language::JSON);
                    ui.close();
                }
            }
        } else if let Some((_, title, kind, language)) =
            viewer::alternative(&self.review, file, format, *options)
            && ui.button(title).clicked()
        {
            options.format = kind;
            options.language = language;
            ui.close();
        }
        let v = &self.review.view;
        if format.is_text() || format == Format::Hex {
            ui.separator();
            for (a, on) in [
                (Action::Wrap, v.wrap),
                (Action::Minimap, v.minimap),
                (Action::Whitespace, v.whitespace),
                (Action::Collapse, v.collapse),
                (Action::IgnoreSpace, v.ignore_space),
            ] {
                if self.command_item(ui, a, Some(on)) {
                    *action = Some(a);
                }
            }
        }
    }
}

fn move_list(ui: &mut Ui, links: &[crate::moves::Link]) -> Option<crate::moves::Link> {
    let mut follow = None;
    let width = links.iter().map(|l| l.path.len()).max().unwrap_or(0) as f32 * 7. + 220.;
    ui.set_width(
        width
            .clamp(290., 620.)
            .min(ui.ctx().content_rect().width() - 24.),
    );
    ScrollArea::vertical()
        .max_height(420.)
        .show_rows(ui, 25., links.len(), |ui, range| {
            for link in &links[range] {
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

// The basename gets first claim on the available width.
fn path_label(ui: &mut Ui, path: &str) -> Response {
    let (parent, name) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
    let size = 13.5;
    let width = ui.available_width() - 3.;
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
        TextFormat::simple(font, FG),
    );
    ui.add(Label::new(job).truncate().sense(Sense::click()))
}
