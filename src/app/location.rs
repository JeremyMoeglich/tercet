use super::*;
use crate::symbols::{Symbol, Symbols};
use commands::Action;

fn target(input: &str, current: usize, bytes: Option<u64>) -> Option<(usize, usize)> {
    let input = input.trim();
    if let Some(size) = bytes {
        let offset: usize = if let Some(hex) = input
            .strip_prefix("0x")
            .or_else(|| input.strip_prefix("0X"))
        {
            usize::from_str_radix(hex, 16).ok()?
        } else {
            input.parse().ok()?
        };
        if offset as u64 >= size {
            return None;
        }
        let [column, _] = crate::pages::hex_columns(offset as u64);
        return Some((offset / 16, column));
    }
    let input = input.trim_start_matches(':');
    let (line, column) = match input.split_once(':') {
        Some((line, col)) => (line, col.parse::<usize>().ok()?.checked_sub(1)?),
        None => (input, 0),
    };
    let line = if line.starts_with(['+', '-']) {
        current.checked_add_signed(line.parse().ok()?)?
    } else {
        line.parse::<usize>().ok()?.checked_sub(1)?
    };
    Some((line, column))
}

impl Session {
    /// The function or type the reader is in, and the version it belongs to.
    pub(super) fn within(&self) -> Option<(usize, &Symbol)> {
        let Some(Document::Text(t)) = self.doc.as_ref() else {
            return None;
        };
        let language = self.view.options.language_of(t.file_info);
        let (side, line, _) = self.view.reading_position(t)?;
        let symbol = self.view.symbols.around(language, side, line)?;
        Some((side, symbol))
    }

    /// Whether the caret is on the name that this symbol declares.
    pub(super) fn declares(&self, side: usize, symbol: &Symbol) -> bool {
        let at = (side == 0, symbol.line, symbol.column);
        (self.symbol()).is_some_and(|p| (p.base, p.line, p.column) == at)
    }

    pub(super) fn read_symbols(
        &mut self,
        ctx: &Context,
        side: usize,
    ) -> Option<Result<Arc<[Symbol]>, String>> {
        let Some(Document::Text(t)) = &self.doc else {
            return None;
        };
        let language = self.view.options.language_of(t.file_info);
        if !Symbols::available(t, language) {
            return None;
        }
        self.view.symbols.read(ctx, t, language, side).cloned()
    }

    // What Go to line starts with, and where a relative line counts from.
    pub(super) fn line_query(&self, base: bool) -> String {
        match &self.doc {
            Some(Document::Text(t)) if !t.is_hex() => {
                let (line, column) = self.view.line_on(t, usize::from(!base)).unwrap_or_default();
                format!("{}:{}", line + 1, column + 1)
            }
            _ => String::new(),
        }
    }
}

impl App {
    pub(super) fn copy_patch(&mut self, ctx: &Context, path: String, hunk: Option<(usize, usize)>) {
        if let Some(s) = &self.session.s {
            self.transfer.patch(ctx, s.clone(), path, hunk);
        }
    }

    pub(super) fn copy_path(&mut self, ctx: &Context, value: String) {
        self.message(format!(
            "Copied {}",
            value.lines().next().unwrap_or_default()
        ));
        ctx.copy_text(value);
    }

    pub(super) fn copy_location(&mut self, ctx: &Context) {
        let r = &self.session;
        if let Some(Document::Text(t)) = &r.doc
            && let Some(hit) = &r.current
            && let Some((side, line)) = r.view.location(t)
        {
            let row = r.view.selection.map_or(0, |s| s.anchor.min(s.head).0);
            let place = r.view.reference(t, hit, r.s.as_deref(), (row, side, line));
            self.copy_path(ctx, place);
        }
    }

    pub(super) fn load_outline(&mut self) {
        let r = &self.session;
        let (Some(Document::Text(t)), Some(hit)) = (&r.doc, &r.current) else {
            let headings = match &r.doc {
                Some(Document::Markdown(page)) => page.headings(),
                _ => vec![],
            };
            self.jobs.cancel();
            self.picker.searching = false;
            self.outline_received(crate::lsp::Outline::new(headings.into()));
            return;
        };
        let language = r.view.options.language_of(t.file_info);
        let source = r
            .project()
            .filter(|_| t.file_info.source_lines())
            .map(|files| (files, hit.relative().into_owned()));
        self.picker.searching = true;
        self.picker.error.clear();
        if Symbols::available(t, language) {
            self.jobs.cancel();
        } else {
            self.jobs
                .outline(source, language, t.clone(), self.picker.base);
        }
    }

    // The header names one of them, so they are usually here already.
    pub(super) fn take_symbols(&mut self, ctx: &Context) {
        let side = usize::from(!self.picker.base);
        if self.picker.searching
            && let Some(found) = self.session.read_symbols(ctx, side)
        {
            self.picker.searching = false;
            match found {
                Ok(items) => self.outline_received(crate::lsp::Outline::new(items)),
                Err(e) => self.picker.error = e,
            }
        }
    }

    // Editing the file must not move the cursor to another symbol.
    pub(super) fn outline_received(&mut self, mut next: crate::lsp::Outline) {
        let picker = &mut self.picker;
        next.filter(&picker.list.query);
        if !std::mem::take(&mut picker.list.new_query) && picker.list.chosen < picker.outline.len()
        {
            if let Some(i) = next.locate(picker.outline.get(picker.list.chosen)) {
                picker.keys.reveal |= i != picker.list.chosen;
                picker.list.chosen = i;
            } else {
                picker.keys.enter = false;
            }
            picker.outline = next;
        } else {
            picker.outline = next;
            self.choose_symbol_here();
        }
    }

    // Without a query, the list starts where the reader is.
    pub(super) fn choose_symbol_here(&mut self) {
        if !self.picker.list.query.is_empty() {
            return;
        }
        let r = &self.session;
        let here = match &r.doc {
            Some(Document::Markdown(page)) => Some(page.heading_here()),
            Some(Document::Text(t)) => (r.view.reading_on(t, usize::from(!self.picker.base)))
                .map(|(line, column)| self.picker.outline.at(line, column)),
            _ => None,
        };
        self.picker.list.chosen = here.unwrap_or(0);
        self.picker.center = true;
    }

    pub(super) fn line_picker(&mut self, ctx: &Context) {
        let r = &self.session;
        // The file can be gone until the next reload.
        let gone = Default::default();
        let t = match &r.doc {
            Some(Document::Text(t)) => t,
            _ => &gone,
        };
        let was = self.picker.base;
        let hex = t.book.as_ref().filter(|b| b.hex);
        let mut jump = None;
        let modal = picker_modal(Id::unique("location")).show(ctx, |ui| {
            ui.set_width(picker_width(ctx, 390.));
            ui.horizontal(|ui| {
                let title = if hex.is_some() {
                    "Go to byte"
                } else if r.view.options.format == Format::JsonFormatted {
                    "Go to formatted line"
                } else {
                    "Go to line"
                };
                ui.label(RichText::new(title).size(17.).strong());
                if r.view.mode == Mode::Compare {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.selectable_value(&mut self.picker.base, false, r.side_labels()[1]);
                        ui.selectable_value(&mut self.picker.base, true, r.side_labels()[0]);
                    });
                }
            });
            ui.add_space(6.);
            if was != self.picker.base && self.picker.list.query == r.line_query(was) {
                self.picker.list.query = r.line_query(self.picker.base);
                self.picker.focus = true;
            }
            let edit = query_field(&mut self.picker.list.query).hint_text(if hex.is_some() {
                "Byte offset, e.g. 512 or 0x200"
            } else {
                "Line, line:column or relative distance (+10, -5)"
            });
            let field = search_field(ui, edit, std::mem::take(&mut self.picker.focus));
            if field.changed() {
                field.request_focus();
            }
            let side = usize::from(!self.picker.base);
            let here = r.view.line_on(t, side).map_or(0, |(n, _)| n);
            let bytes = hex.map(|book| {
                if t.file_info.packed[side].is_some() {
                    return book.bytes(side).unwrap_or_default();
                }
                let sizes = t.file_info.bytes;
                sizes[side].or(sizes[1]).unwrap_or_default()
            });
            let dest = target(&self.picker.list.query, here, bytes);
            let info = if let Some(n) = bytes {
                format!("{n} bytes   ·   offsets start at 0")
            } else if t.book.is_none() {
                format!(
                    "Line {} of {}",
                    (here + 1).min(t.lines[side].len()),
                    t.lines[side].len()
                )
            } else {
                format!("Line {}", here + 1)
            };
            let valid = dest.filter(|(n, _)| t.book.is_some() || *n < t.lines[side].len());
            ui.horizontal(|ui| {
                let bad = !self.picker.list.query.is_empty() && valid.is_none();
                ui.label(label(info, if bad { MINUS } else { DIM }));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(valid.is_some(), Button::new("Go")).clicked()
                        || picker_enter(ui, field.id)
                    {
                        jump = valid;
                        if jump.is_none() {
                            field.request_focus();
                        }
                    }
                });
            });
        });
        if let Some((line, column)) = jump {
            self.seek(self.picker.base, line, column);
        } else if modal.should_close() {
            self.close();
        }
    }

    pub(super) fn follows_changes(&self) -> bool {
        let r = &self.session;
        r.change().is_some()
            || matches!(r.route, Route::Gap(_))
            || r.current.as_ref().is_some_and(|hit| !hit.disk)
                && (r.file_mode == Mode::Compare || matches!(r.doc, Some(Document::Missing)))
    }

    pub(super) fn can_step_change(&self) -> bool {
        let r = &self.session;
        r.viewer_changes() == Some(true)
            || r.interrupted().is_some()
            || r.change().is_some()
                && (r.archive.entry.is_some() || matches!(&r.doc, Some(Document::Text(_))))
            || !r.archives.is_empty()
                && [false, true]
                    .into_iter()
                    .any(|back| r.adjacent_member(back, true).is_some())
            // Accept a step while a large change order is being rebuilt. It
            // waits for that and the file read.
            || r.filtering_changes()
            || r.neighbor(false, Next::Change).is_some()
    }

    pub(super) fn cross_file(&mut self, back: bool) -> bool {
        if self.session.archive.entry.is_some() {
            // Go on from this cell.
            self.visit_member(None, self.session.archive.outer(), Jump::Start);
            if self.loading.is_none() {
                self.step_change(back);
            } else {
                self.queued_changes += if back { -1 } else { 1 };
            }
            return true;
        }
        if let Some((depth, name)) = self.session.adjacent_member(back, true) {
            self.visit_member(Some(name), depth, Jump::Change { back });
            return true;
        }
        self.step_file(back, Next::Change)
    }

    // A step starts from what is on screen. Wait for the file, a later block
    // or the frame that shows the last one, so that none is passed unseen.
    pub(super) fn can_step_now(&self) -> bool {
        let r = &self.session;
        self.loading.is_none()
            && !r.filtering_changes()
            && !matches!(&r.doc, Some(Document::Text(t)) if !r.view.settled(t))
    }

    pub(super) fn step_changes(&mut self, mut count: isize) {
        if count != 0 && self.loading.is_none() && self.resume_review(count) {
            return;
        }
        while count != 0 && self.can_step_now() {
            self.step_change(count < 0);
            count -= count.signum();
        }
        self.queued_changes += count;
    }

    fn step_change(&mut self, back: bool) {
        let r = &mut self.session;
        if let Some(stepped) = r.step_viewer(back, false) {
            if !stepped && !self.cross_file(back) {
                self.session.step_viewer(back, true);
            }
            return;
        }
        // Added or deleted as a whole.
        let whole = r.only().or(r.entry_only()).is_some();
        let marked = r.view.mode != Mode::Current || r.view.gutter.is_some();
        let Some(Document::Text(t)) = r
            .doc
            .as_ref()
            .filter(|_| r.change().is_some() && (whole || marked))
        else {
            self.cross_file(back);
            return;
        };
        let t = t.clone();
        if r.view.mode == Mode::Previous && !whole {
            // Previous has no gutter. Map the reading position into the
            // diff before advancing so the current file isn't skipped.
            self.choose_mode(Mode::Compare);
            self.queued_changes = if back { -1 } else { 1 };
            return;
        }
        if r.view.step(&t, back) {
            return;
        }
        let jump = if let Some(gutter) = &r.view.gutter {
            let Some(here) = r.view.standing_line(&t, back) else {
                return;
            };
            let last = if t.book.as_ref().is_none_or(|b| b.at_end(1, t.page)) {
                t.number(1, t.lines[1].len().saturating_sub(1))
            } else {
                usize::MAX
            };
            let complete = gutter.complete();
            let next = gutter.next(here, back, last);
            if next.is_none_or(|line| if back { line >= here } else { line <= here })
                && (!complete || self.cross_file(back))
            {
                return;
            }
            let Some(line) = next else {
                return;
            };
            Jump::Gutter { line, back }
        } else {
            Jump::Change { back }
        };
        if whole && self.cross_file(back) {
            return;
        }
        if let Some(book) = &t.book {
            let target = Page(book.clone(), t.page);
            self.session.pending = Some(jump.into());
            self.load(Some(target));
        } else if !matches!(jump, Jump::Change { .. }) || !self.cross_file(back) {
            self.session.view.land(&t, jump, None);
        }
    }

    pub(super) fn go_to_symbol(&mut self, chosen: usize) {
        if let Some(Document::Markdown(_)) = &self.session.doc {
            let heading = self.picker.outline.index(chosen);
            self.close();
            if let Some(previous) = self.session.visit() {
                self.session.remember(previous);
            }
            if let Some(Document::Markdown(page)) = &mut self.session.doc {
                page.go_to_heading(heading);
            }
        } else {
            let symbol = self.picker.outline.get(chosen);
            let (line, column) = (symbol.line, symbol.column);
            let name = symbol.name.clone();
            self.go_to_declaration(self.picker.base, line, column, name);
        }
    }

    // Mark the name, so that a look at its uses can follow. An entry such as
    // `impl Go for S` isn't spelled like its place and only gets the caret.
    fn go_to_declaration(&mut self, base: bool, line: usize, column: usize, name: String) {
        self.seek(base, line, column);
        let r = &mut self.session;
        let Some(Document::Text(t)) = &r.doc else {
            return;
        };
        let language = r.view.options.language_of(t.file_info);
        if name.chars().all(|c| language.name_char(c)) {
            match &mut r.current {
                Some(hit) if r.pending.is_some() => {
                    hit.mark = Some(0..name.len());
                    hit.preview = name;
                }
                _ => (r.view).mark_result(t, usize::from(!base), line, column, &name),
            }
        }
        r.leave_text();
    }

    /// From inside a function to its declaration, and from there to its uses.
    pub(super) fn climb(&mut self, ctx: &Context) {
        let Some((side, symbol)) = self.session.within() else {
            return;
        };
        if self.session.declares(side, symbol) {
            self.run(ctx, Action::Symbol(crate::lsp::Target::References));
            return;
        }
        let (line, column) = (symbol.line, symbol.column);
        let name = symbol.name.clone();
        self.go_to_declaration(side == 0, line, column, name);
    }

    pub(super) fn seek(&mut self, base: bool, line: usize, column: usize) {
        self.close();
        let Some(previous) = self.session.visit() else {
            return;
        };
        let r = &mut self.session;
        // Confirming the current position can give the caret focus
        // without adding a duplicate Back stop.
        if (previous.hit.base, previous.hit.line, previous.hit.column) != (base, Some(line), column)
        {
            r.remember(previous);
        }
        let (Some(hit), Some(Document::Text(t))) = (&mut r.current, &r.doc) else {
            return;
        };

        hit.base = base;
        if let Some(book) = &t.book {
            r.pending = Some(
                Jump::Line {
                    side: usize::from(!base),
                    line,
                    column,
                }
                .into(),
            );
            let page = Page(book.clone(), t.page);
            self.load(Some(page));
        } else {
            r.view.jump(t, Some(line), base, column);
        }
    }
}
