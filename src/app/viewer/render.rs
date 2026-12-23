//! Paint the active document and dispatch its actions. Each viewer owns
//! its local interactions. Crossing files and scheduling I/O belong here.
use super::*;
use crate::document::Text;

impl App {
    pub(in crate::app) fn viewer(&mut self, ui: &mut Ui) {
        let Some(hit) = self.review.current.clone() else {
            ui.vertical_centered(|ui| self.empty_viewer(ui));
            return;
        };
        let Some(detected) = self.file_header(ui, &hit) else {
            return;
        };
        if let Some(action) = super::file_notes(ui, &self.review, detected) {
            if let commands::Action::Working(layer) = action {
                self.review_layer(ui.ctx(), layer, &hit.path);
                return;
            }
            self.run(ui.ctx(), action);
        }
        let active = self.dialog.is_none() && !self.transfer.modal();
        match &mut self.review.doc {
            Some(Document::Text(t)) => {
                let t = t.clone();
                self.draw_text(ui, &t, &hit, detected, active);
            }
            Some(Document::Archive(dir)) => {
                if let Some(name) =
                    self.review
                        .archive
                        .show(ui, dir, &self.icons, &self.foil, active)
                {
                    self.visit_member(Some(name), self.review.archive.path.len(), Jump::Start);
                }
            }
            Some(Document::Table(table)) => {
                let open = table.show(ui, &self.icons, &mut self.transfer, active);
                if let Some(location) = table.take_location() {
                    self.review.bookmark = Some(Arc::new(Bookmark::Table(location)));
                }
                if let Some(format) = open {
                    self.interpret(Options {
                        format,
                        language: None,
                        ..self.review.view.options
                    });
                }
            }
            Some(Document::Json(explorer)) => {
                explorer.show(ui, &self.icons, &self.foil, &mut self.transfer, active);
                let field = explorer.schema_request();
                if let Some(location) = explorer.take_location() {
                    self.review.bookmark = Some(Arc::new(Bookmark::Json(location)));
                }
                if let Some(request) = field {
                    self.request_schema(&hit, request);
                }
            }
            Some(Document::Images(pics)) => {
                let page = ImageView {
                    images: pics,
                    names: review::file_labels(
                        &self.review.location,
                        Some(&hit),
                        self.review.s.as_deref(),
                    ),
                    active,
                    target: self.review.block,
                }
                .show(
                    ui,
                    &mut self.review.view,
                    &mut self.jobs.svg,
                    &mut self.vectors,
                    &self.icons,
                );
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        self.review.doc = Some(Document::Error(error));
                        ui.ctx().request_repaint();
                        return;
                    }
                };
                if let crate::document::media::Media::Video(player) = &pics.media {
                    self.review.block = player.position();
                } else if let (Some(page), Some(pdf)) = (page, pics.pdf()) {
                    self.review.block = page;
                    // If the file changed during navigation, read it afresh
                    // at the requested page instead of reviving stale bytes.
                    let source = (!matches!(self.loading, Some(Loading::File)))
                        .then(|| Page::Pdf(pdf.source.clone()));
                    self.load(source);
                }
            }
            Some(Document::Missing) => {
                ui.vertical_centered(|ui| self.missing_file(ui));
            }
            Some(Document::Error(_)) => {
                ui.vertical_centered(|ui| self.file_error(ui));
            }
            None => {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.35);
                    ui.spinner();
                });
            }
        }
    }

    fn request_schema(&mut self, hit: &Hit, mut request: crate::json::schema::Request) {
        if let Some(files) = self.review.files(hit.disk) {
            request.archive = self.review.archives.last().map(Arc::downgrade);
            self.jobs
                .schema(files, hit, self.review.archive.name(), request);
        }
    }

    fn draw_text(&mut self, ui: &mut Ui, t: &Arc<Text>, hit: &Hit, detected: Format, active: bool) {
        if self.review.view.find.open {
            let split = self.review.view.split && self.review.view.mode == Mode::Compare;
            let view = &mut self.review.view;
            view.find
                .bar(ui, &self.icons, &self.jobs, t, split, view.top());
        }
        if let Some(page) = self.review.view.find.destination() {
            if let Some(book) = &t.book
                && match self.loading {
                    None => true,
                    Some(Loading::Match(p)) => p != page,
                    Some(Loading::File | Loading::Page) => false,
                }
            {
                self.load(Some(Page::Text(book.clone(), page)));
                self.loading = Some(Loading::Match(page));
            }
        } else {
            self.review.remember_find();
        }
        let was_hovering = self.review.view.hover.as_ref().is_some_and(|h| h.requested);
        // Clicking in the document places a caret or finishes a
        // selection. Let the reader see it until the pointer moves.
        if ui.rect_contains_pointer(ui.available_rect_before_wrap())
            && ui.input(|i| i.pointer.primary_released())
        {
            self.hover_rows = false;
        }
        let action = self.review.view.show(
            ui,
            t,
            hit,
            self.review.s.as_deref(),
            super::links(
                self.review
                    .moves
                    .as_ref()
                    .filter(|_| t.file_info.source_lines()),
                hit,
                detected,
            ),
            if !active {
                TextInput::Blocked
            } else if self.hover_rows {
                TextInput::Hover
            } else {
                TextInput::Active
            },
        );
        if let Some(action) = action {
            self.text_action(ui.ctx(), t, hit, action);
        } else {
            self.text_hover(ui.ctx(), t, hit, was_hovering);
        }
        if self.loading.is_none()
            && let Some(target) = self.review.view.paging.target
            && let Some(Document::Text(t)) = &self.review.doc
            && let Some(book) = &t.book
        {
            if target.page == t.page {
                self.review.view.paging.arrive(t.page);
                ui.ctx().request_repaint();
            } else {
                self.load(Some(Page::Text(book.clone(), target.page)));
            }
        }
    }

    fn text_action(&mut self, ctx: &Context, t: &Arc<Text>, hit: &Hit, action: TextAction) {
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
        }
    }

    fn text_hover(&mut self, ctx: &Context, t: &Arc<Text>, hit: &Hit, was_hovering: bool) {
        if was_hovering && !self.review.view.hover.as_ref().is_some_and(|h| h.requested) {
            self.jobs.cancel_hover();
        }
        let Some(hover) = &mut self.review.view.hover else {
            return;
        };
        let live = hit.disk || self.review.s.as_ref().is_some_and(|s| s.right.is_none());
        if hover.requested
            || self.loading.is_some()
            || self.lookup.is_some()
            || (!live && matches!(hover.target, HoverTarget::Symbol(_)))
        {
            return;
        }
        let wait = Duration::from_millis(250).saturating_sub(hover.since.elapsed());
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
            return;
        }
        hover.requested = true;
        match &hover.target {
            HoverTarget::Symbol(pos) => {
                if let Some(root) = self.review.location.root() {
                    self.jobs.hover(root.into(), pos.clone());
                }
            }
            HoverTarget::Field(side, line, column) => {
                let request = hover.schema.hover(t.clone(), *side, *line, *column);
                self.request_schema(hit, request);
            }
        }
    }
}
