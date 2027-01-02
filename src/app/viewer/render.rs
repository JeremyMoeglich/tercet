//! Paint the active document and dispatch its actions. Each viewer owns
//! its local interactions. Crossing files and scheduling I/O belong here.
use super::*;
use crate::{document::Text, view::images::ImageAction};

impl App {
    pub(in crate::app) fn viewer(&mut self, ui: &mut Ui) {
        self.settle(ui.ctx());
        let Some(hit) = self.session.current.clone() else {
            ui.vertical_centered(|ui| self.empty_viewer(ui));
            return;
        };
        let Some(detected) = self.file_header(ui, &hit) else {
            return;
        };
        if let Some(action) = super::file_notes(ui, &self.session, detected) {
            if let commands::Action::Working(layer) = action {
                self.review_layer(ui.ctx(), layer, &hit.path);
                return;
            }
            self.run(ui.ctx(), action);
        }
        let active = self.active();
        let pointer = self.pointer(ui);
        let files = self.file_items();
        if !matches!(
            self.session.doc,
            Some(Document::Images(_) | Document::Pdf(_) | Document::Markdown(_))
        ) {
            self.frames.keep(|_| false);
        }
        let labels = session::file_labels(
            &self.session.location,
            Some(&hit),
            self.session.s.as_deref(),
        );
        let text = if self.session.formatted_return() {
            "Show in formatted JSON"
        } else {
            "Show in source"
        };
        match &mut self.session.doc {
            Some(Document::Text(t)) => {
                let t = t.clone();
                self.draw_text(ui, &t, &hit, detected, active);
                if active
                    && t.file_info.repository
                    && ui.memory(|m| m.focused().is_none())
                    && ui.input(keys::enter)
                {
                    self.run(ui.ctx(), commands::Action::OpenAround);
                }
            }
            Some(Document::Archive(dir)) => {
                let place = &mut self.session.archive;
                let chosen = place.show(ui, dir, &self.icons, &self.foil, labels, active);
                use archive::Choice;
                match chosen {
                    Some((Choice::Open, name)) => {
                        let depth = self.session.archive.path.len();
                        self.visit_member(Some(name), depth, Jump::Start);
                    }
                    Some((Choice::CopyPath, name)) => {
                        self.copy_path(ui.ctx(), name.to_string());
                    }
                    Some((Choice::Save(side), name)) => {
                        self.save_copy(ui.ctx(), side, Some(name));
                    }
                    None => (),
                }
            }
            Some(Document::Table(table)) => {
                let find = &mut self.session.view.find;
                let action = table.show(ui, &self.icons, find, &mut self.transfer, active);
                self.session.follow_viewer();
                use crate::table::Action;
                match action {
                    Some(Action::Source) => self.interpret(Options {
                        format: Format::Text,
                        language: None,
                        ..self.session.view.options
                    }),
                    Some(Action::Entry) => self.visit_entry(),
                    Some(Action::Missing(text)) => self.message(text),
                    Some(action) => {
                        // Back returns to the cell that led here.
                        if let Some(visit) = self.session.visit() {
                            self.session.remember(visit);
                        }
                        if let Some(Document::Table(table)) = &mut self.session.doc {
                            table.open(&action);
                        }
                        ui.ctx().request_repaint();
                    }
                    None => (),
                }
            }
            Some(Document::Markdown(page)) => {
                let View { find, hover, .. } = &mut self.session.view;
                let was_hovering = Hover::requested(hover);
                let action = page.show(ui, &self.icons, find, &mut self.frames, hover, active);
                self.session.follow_viewer();
                match action {
                    Some(crate::markdown::Action::Source) => self.switch_view(),
                    Some(crate::markdown::Action::Look(link)) => self.look_for_link(link, None),
                    Some(crate::markdown::Action::Follow) => {
                        let target = crate::lsp::Target::Definition;
                        self.run(ui.ctx(), commands::Action::Symbol(target));
                    }
                    Some(crate::markdown::Action::Open(target)) => self.open_target(target),
                    None => self.look_up_hover(ui.ctx(), &hit, was_hovering),
                }
            }
            Some(Document::Json(explorer)) => {
                let find = &mut self.session.view.find;
                let source = explorer.show(
                    ui,
                    &self.icons,
                    &self.foil,
                    find,
                    &mut self.transfer,
                    text,
                    active,
                );
                let field = explorer.schema_request();
                self.session.follow_viewer();
                if let Some(request) = field {
                    self.request_schema(&hit, request);
                }
                if source {
                    self.run(ui.ctx(), commands::Action::ExploreJson);
                }
            }
            Some(Document::Images(_)) => self.draw_picture(ui, &hit, None),
            Some(Document::Pdf(pages)) => {
                let action = pages.show(
                    ui,
                    &mut self.preferences,
                    &self.jobs.pictures,
                    &mut self.frames,
                    &self.icons,
                    &mut self.session.view.find,
                    labels,
                    active,
                    pointer,
                    &files,
                );
                self.session.follow_viewer();
                self.image_action(ui.ctx(), action);
            }
            Some(Document::Font(font)) => {
                let action = font.show(
                    ui,
                    &self.icons,
                    &mut self.session.view.find,
                    &mut self.preferences,
                    &self.frames.textures().gpu,
                    labels,
                    active,
                    pointer,
                    &files,
                );
                self.session.follow_viewer();
                match action {
                    Some(crate::font::Action::Copy(text)) => self.copy_path(ui.ctx(), text),
                    Some(crate::font::Action::File(action, side)) => {
                        self.file_action(ui.ctx(), action, side);
                    }
                    None => (),
                }
            }
            Some(Document::Missing) => {
                ui.vertical_centered(|ui| self.missing_file(ui));
            }
            Some(Document::Error { .. }) => {
                ui.vertical_centered(|ui| self.file_error(ui));
            }
            None => {
                if self.loading.is_none() || self.loading_slowly(ui.ctx()) {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.35);
                        spinner(ui, 18.);
                    });
                }
            }
        }
    }

    pub(super) fn active(&self) -> bool {
        self.dialog.is_none() && !self.covered()
    }

    fn pointer(&self, ui: &Ui) -> Option<Pos2> {
        self.parked.or(ui.input(|i| i.pointer.hover_pos()))
    }

    /// In full screen, with how much there is to see of its controls.
    pub(in crate::app) fn draw_picture(&mut self, ui: &mut Ui, hit: &Hit, full: Option<f32>) {
        let (active, pointer) = (self.active(), self.pointer(ui));
        let files = self.file_items();
        let Some(Document::Images(pics)) = &mut self.session.doc else {
            return;
        };
        let result = ImageView {
            images: pics,
            names: session::file_labels(
                &self.session.location,
                Some(hit),
                self.session.s.as_deref(),
            ),
            active,
            pointer,
            full,
            files,
        }
        .show(
            ui,
            &mut self.session.view,
            &mut self.preferences,
            &self.jobs.pictures,
            &mut self.frames,
            &self.icons,
        );
        match result {
            Ok(action) => {
                self.session.block = pics.position();
                self.image_action(ui.ctx(), action);
            }
            Err(error) => {
                self.session.doc = Some(Document::Error {
                    info: Some(pics.file_info),
                    error,
                    other: false,
                });
                ui.ctx().request_repaint();
            }
        }
    }

    fn image_action(&mut self, ctx: &Context, action: Option<ImageAction>) {
        match action {
            Some(ImageAction::Copy(picture)) => {
                let textures = self.frames.textures().clone();
                self.transfer.picture(ctx, picture, textures);
            }
            Some(ImageAction::Text(Ok(text))) => self.copy_path(ctx, text),
            Some(ImageAction::Text(Err(error))) => {
                self.warn(format!("Nothing was copied · {error}"))
            }
            Some(ImageAction::FullScreen) => self.run(ctx, commands::Action::FullScreen),
            Some(ImageAction::File(action, side)) => self.file_action(ctx, action, side),
            None => (),
        }
    }

    // Say nothing about the many files that open at once.
    pub(in crate::app) fn loading_slowly(&self, ctx: &Context) -> bool {
        let since = self.loading.as_ref().map(|(since, _)| *since);
        since.is_some_and(|since| overdue(ctx, since, 150))
    }

    fn request_schema(&mut self, hit: &Hit, mut request: crate::json::schema::Request) {
        if let Some(files) = self.session.files(hit.disk) {
            request.archive = self.session.archives.last().map(Arc::downgrade);
            self.jobs
                .schema(files, hit, self.session.archive.name(), request);
        }
    }

    fn draw_text(&mut self, ui: &mut Ui, t: &Arc<Text>, hit: &Hit, detected: Format, active: bool) {
        let view = &mut self.session.view;
        view.follow_split(t, self.preferences.split);
        let split = view.split && view.mode == Mode::Compare;
        let here = view.origin(t);
        view.find.bar(ui, &self.icons, t, split, here);
        if let Some(page) = self.session.view.find.destination() {
            if let Some(book) = &t.book
                && match self.loading {
                    None => true,
                    Some((_, Loading::Match(p))) => p != page,
                    Some((_, Loading::File | Loading::Page)) => false,
                }
            {
                self.load(Some(Page(book.clone(), page)));
                self.loading = Some((Instant::now(), Loading::Match(page)));
            }
        } else {
            self.session.remember_find();
        }
        let was_hovering = Hover::requested(&self.session.view.hover);
        // Clicking in the document places a caret or finishes a
        // selection. Let the reader see it until the pointer moves.
        if ui.rect_contains_pointer(ui.available_rect_before_wrap())
            && ui.input(|i| i.pointer.primary_released())
        {
            self.hover_rows = false;
        }
        let names = self.session.project().is_some();
        let was = self.session.view.here(t);
        let action = self.session.view.show(
            ui,
            t,
            hit,
            self.session.s.as_deref(),
            Leads {
                overlap: super::overlap(
                    &self.session.overlaps,
                    hit,
                    detected,
                    t.file_info,
                    self.session.s.as_deref(),
                )
                .filter(|o| o.describes(t.version)),
                names,
            },
            if !active {
                TextInput::Blocked
            } else if self.hover_rows {
                TextInput::Hover
            } else {
                TextInput::Active
            },
            &mut self.preferences,
        );
        // The header above names the place from before this frame.
        if was != self.session.view.here(t) {
            ui.ctx().request_repaint();
        }
        if let Some(action) = action {
            self.text_action(ui.ctx(), t, action);
        } else {
            self.look_up_hover(ui.ctx(), hit, was_hovering);
        }
        if self.loading.is_none()
            && let Some(target) = self.session.view.paging.target
            && let Some(Document::Text(t)) = &self.session.doc
            && let Some(book) = &t.book
        {
            if target.page == t.page {
                self.session.view.paging.arrive(t.page);
                ui.ctx().request_repaint();
            } else {
                self.load(Some(Page(book.clone(), target.page)));
            }
        }
    }

    fn text_action(&mut self, ctx: &Context, t: &Arc<Text>, action: TextAction) {
        self.notice = None;
        match action {
            TextAction::Copy(selection) => self.transfer.start(ctx, t.clone(), selection),
            TextAction::CopyPath(path) => self.copy_path(ctx, path),
            TextAction::Edit(event) => {
                // Apply the menu command after it closes but
                // before any further keys from the same frame.
                self.pending_input.insert(0, event);
                ctx.request_repaint();
            }
            TextAction::Origin(side, line) => self.line_origin(side, line),
            TextAction::Revert(row) => self.revert(ctx, row),
            TextAction::Byte(side, at) => {
                let [column, _] = crate::pages::hex_columns(at);
                self.seek(side == 0, (at / 16) as usize, column);
            }
            TextAction::Explore => self.explore_json(),
            TextAction::Navigate(pos, target) => self.navigate_symbol(pos, target),
            TextAction::Follow(link, line) => self.follow(link, line),
            TextAction::Open(candidates, otherwise) => self.look_for_link(candidates, otherwise),
            TextAction::OpenTarget(target) => self.open_target(target),
        }
    }

    fn look_up_hover(&mut self, ctx: &Context, hit: &Hit, was_hovering: bool) {
        if was_hovering && !Hover::requested(&self.session.view.hover) {
            self.jobs.cancel_hover();
        }
        let origin = self.link_origin();
        let project = self.session.project();
        let Some(hover) = &mut self.session.view.hover else {
            return;
        };
        if hover.requested || self.loading.is_some() || self.lookup.is_some() {
            return;
        }
        // A link is only looked up once asked for with a key or the menu.
        let link = matches!(hover.target, HoverTarget::Links(..));
        let wait = Duration::from_millis(250).saturating_sub(hover.since.elapsed());
        if !link && !wait.is_zero() {
            ctx.request_repaint_after(wait);
            return;
        }
        hover.requested = true;
        match &hover.target {
            HoverTarget::Symbol(pos) => {
                if let Some(files) = project {
                    self.jobs.hover(files, pos.clone());
                }
            }
            HoverTarget::Links(_, candidates) => {
                if let Some(origin) = origin {
                    self.jobs.find_link(origin, candidates.clone());
                }
            }
            HoverTarget::Field(side, line, column) => {
                let Some(Document::Text(t)) = &self.session.doc else {
                    return;
                };
                let request = hover.schema.hover(t.clone(), *side, *line, *column);
                self.request_schema(hit, request);
            }
        }
    }
}
