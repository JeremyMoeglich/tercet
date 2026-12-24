//! Paint the active document and dispatch its actions. Each viewer owns
//! its local interactions. Crossing files and scheduling I/O belong here.
use super::*;
use crate::document::Text;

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
        let active = self.dialog.is_none() && !self.transfer.modal();
        if !matches!(
            self.session.doc,
            Some(Document::Images(_) | Document::Markdown(_))
        ) {
            self.frames.keep(|_| false);
        }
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
                if let Some(name) =
                    self.session
                        .archive
                        .show(ui, dir, &self.icons, &self.foil, active)
                {
                    self.visit_member(Some(name), self.session.archive.path.len(), Jump::Start);
                }
            }
            Some(Document::Table(table)) => {
                let action = table.show(ui, &self.icons, &mut self.transfer, active);
                if let Some(location) = table.take_location() {
                    self.session.bookmark = Some(Arc::new(Bookmark::Table(location)));
                }
                use crate::table::Action;
                match action {
                    Some(Action::Source) => self.interpret(Options {
                        format: Format::Text,
                        language: None,
                        ..self.session.view.options
                    }),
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
                let hover = &mut self.session.view.hover;
                let was_hovering = Hover::requested(hover);
                let action = page.show(ui, &self.icons, &mut self.frames, hover, active);
                if let Some(location) = page.take_location() {
                    self.session.bookmark = Some(Arc::new(Bookmark::Markdown(location)));
                }
                match action {
                    Some(crate::markdown::Action::Source) => self.switch_view(),
                    Some(crate::markdown::Action::Look(link)) => self.look_for_link(link, None),
                    Some(crate::markdown::Action::Open(target)) => self.open_target(target),
                    None => self.look_up_hover(ui.ctx(), &hit, was_hovering),
                }
            }
            Some(Document::Json(explorer)) => {
                explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                let field = explorer.schema_request();
                if let Some(location) = explorer.take_location() {
                    self.session.bookmark = Some(Arc::new(Bookmark::Json(location)));
                }
                if let Some(request) = field {
                    self.request_schema(&hit, request);
                }
            }
            Some(Document::Images(pics)) => {
                let page = ImageView {
                    images: pics,
                    names: session::file_labels(
                        &self.session.location,
                        Some(&hit),
                        self.session.s.as_deref(),
                    ),
                    active,
                    target: self.session.block,
                }
                .show(
                    ui,
                    &mut self.session.view,
                    &mut self.preferences,
                    &mut self.jobs.svg,
                    &mut self.frames,
                    &self.icons,
                );
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        self.session.doc = Some(Document::Error {
                            info: Some(pics.file_info),
                            error,
                        });
                        ui.ctx().request_repaint();
                        return;
                    }
                };
                if let crate::document::media::Media::Video(player) = &pics.media {
                    self.session.block = player.position();
                } else if let (Some(page), Some(pdf)) = (page, pics.pdf()) {
                    self.session.block = page;
                    // If the file changed during navigation, read it afresh
                    // at the requested page instead of reviving stale bytes.
                    let source = (!matches!(self.loading, Some((_, Loading::File))))
                        .then(|| Page::Pdf(pdf.source.clone()));
                    self.load(source);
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
        if view.find.open {
            let split = view.split && view.mode == Mode::Compare;
            view.find
                .bar(ui, &self.icons, &self.jobs, t, split, view.top());
        }
        if let Some(page) = self.session.view.find.destination() {
            if let Some(book) = &t.book
                && match self.loading {
                    None => true,
                    Some((_, Loading::Match(p))) => p != page,
                    Some((_, Loading::File | Loading::Page)) => false,
                }
            {
                self.load(Some(Page::Text(book.clone(), page)));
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
        let action = self.session.view.show(
            ui,
            t,
            hit,
            self.session.s.as_deref(),
            Leads {
                moves: super::links(
                    self.session
                        .moves
                        .as_ref()
                        .filter(|_| t.file_info.source_lines()),
                    hit,
                    detected,
                ),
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
        if let Some(action) = action {
            self.text_action(ui.ctx(), t, hit, action);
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
                self.load(Some(Page::Text(book.clone(), target.page)));
            }
        }
    }

    fn text_action(&mut self, ctx: &Context, t: &Arc<Text>, hit: &Hit, action: TextAction) {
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
            TextAction::CopyHunk(side, line) => {
                self.copy_patch(ctx, hit.path.clone(), Some((side, line)))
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
