use super::*;
use crate::symbols::{Symbol, Symbols};
use commands::Action;

fn target(input: &str, current: usize, bytes: Option<u64>) -> Option<(usize, usize)> {
    let input = input.trim();
    if let Some(size) = bytes {
        let (back, distance) = (input.strip_prefix('-'), input.strip_prefix('+'));
        let input = back.or(distance).unwrap_or(input);
        let hex = input
            .strip_prefix("0x")
            .or_else(|| input.strip_prefix("0X"));
        // The offsets beside the rows are hexadecimal without saying so.
        let shown = input.starts_with('0') || input.contains(|c: char| c.is_ascii_alphabetic());
        let offset = match hex.or(shown.then_some(input)) {
            Some(hex) => usize::from_str_radix(hex, 16).ok()?,
            None => input.parse().ok()?,
        };
        let offset = match (back, distance) {
            (Some(_), _) => current.checked_sub(offset)?,
            (_, Some(_)) => current.checked_add(offset)?,
            _ => offset,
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
        let (side, line) = self.view.here(t)?;
        Some((side, self.symbol_around(side, line)?))
    }

    pub(super) fn symbol_around(&self, side: usize, line: usize) -> Option<&Symbol> {
        let Some(Document::Text(t)) = self.doc.as_ref() else {
            return None;
        };
        let language = self.view.options.language_of(t.file_info);
        self.view.symbols.around(language, side, line)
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
    fn take_symbols(&mut self, ctx: &Context) {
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

    pub(super) fn symbol_picker(&mut self, ctx: &Context) {
        self.take_symbols(ctx);
        let modal = list_modal(ctx, Id::unique("symbols"));
        if let Some(i) = self.list_dialog(ctx, modal, 700., Self::symbol_list) {
            self.go_to_symbol(i);
        }
    }

    fn symbol_list(&mut self, ui: &mut Ui) -> Option<usize> {
        let d = Dialog::Symbols;
        let source = match self.picker.outline.local {
            true => "From syntax",
            false => "",
        };
        let searching = self.picker.searching;
        list_title(ui, "Go to symbol", "", searching, source, |ui| {
            // A preview has the headings of both versions on one page.
            if self.session.view.mode == Mode::Compare
                && matches!(self.session.doc, Some(Document::Text(_)))
            {
                let was = self.picker.base;
                let [before, after] = self.session.side_labels();
                ui.selectable_value(&mut self.picker.base, false, after);
                ui.selectable_value(&mut self.picker.base, true, before);
                if was != self.picker.base {
                    self.picker.list.chosen = 0;
                    self.picker.list.new_query = true;
                    self.picker.focus = true;
                    self.load_outline();
                }
            }
        })
        .on_hover_text("Inferred from the text of this version");
        ui.add_space(6.);
        let hint = "Symbol name, kind or container";
        let (field, reset) = self.list_query(ui, d, hint, f32::INFINITY);
        if field.changed() {
            self.picker.outline.filter(&self.picker.list.query);
            self.choose_symbol_here();
        }
        let mut chosen = self.picker.list.chosen;
        let mut rows = Rows::new(&self.foil, self.hover_rows, 48., list_room(ui));
        if std::mem::take(&mut self.picker.center) {
            let above = rows.fit().saturating_sub(1) / 2;
            rows.top = Some(chosen.saturating_sub(above));
        }
        let keys = self.picker.read_keys(ui, query_id(d), rows.fit(), true);
        let outline = &self.picker.outline;
        let count = outline.len();
        let picked = rows.show(ui, count, &mut chosen, &keys, reset, |ui, row| {
            let symbol = outline.get(row.index);
            let r = row.rect;
            let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
            p.text(
                r.left_top() + vec2(10., 14.),
                Align2::LEFT_CENTER,
                &symbol.name,
                FontId::monospace(13.),
                row.ink.fg,
            );
            let place = format!("Line {}    ·    {}", symbol.line + 1, symbol.detail);
            row.place(ui, place, r.width() - 20.);
        });
        let none = if self.picker.list.query.is_empty() {
            "No symbols found in this version"
        } else {
            "No matches"
        };
        if !self.picker.note(ui, count, none) {
            let more = if outline.limited() { "+" } else { "" };
            let counter = format!("{} of {count}{more}", chosen + 1);
            list_footer(ui, &counter, "Enter   Open", |_| {});
        }
        self.picker.list.chosen = chosen;
        picked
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
    fn choose_symbol_here(&mut self) {
        if !self.picker.list.query.is_empty() {
            return;
        }
        let r = &self.session;
        let here = match &r.doc {
            Some(Document::Markdown(page)) => Some(page.heading_here()),
            Some(Document::Text(t)) => (r.view.here_on(t, usize::from(!self.picker.base)))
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
                } else if r.view.options.format == Format::Formatted {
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
                "Offset (0x200 or 512) or relative distance (+0x10, -5)"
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
            let from = bytes.map_or(here, |_| r.view.byte_here(t, side) as usize);
            let dest = target(&self.picker.list.query, from, bytes);
            let info = if let Some(n) = bytes {
                format!("Byte 0x{from:X} of 0x{n:X}   ·   {n} bytes")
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

    fn go_to_symbol(&mut self, chosen: usize) {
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

#[test]
fn offsets_count_from_the_start_or_from_here() {
    let to = |input| {
        let (row, column) = target(input, 0x20, Some(0x100))?;
        Some(16 * row + crate::pages::byte_at(0, column))
    };
    for (input, expected) in [
        ("0x1F", Some(0x1f)),
        ("000000F0", Some(0xf0)),
        ("31", Some(31)),
        ("+0x10", Some(0x30)),
        ("+10", Some(42)),
        ("-20", Some(12)),
        ("-0x20", Some(0)),
        ("-0x21", None),
        ("+0xE0", None),
        ("0x100", None),
    ] {
        assert_eq!(to(input), expected, "{input}");
    }
}
