use super::*;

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
        let digits = (offset.checked_ilog(16).unwrap_or(0) as usize + 1).max(8);
        let byte = offset % 16;
        return Some((offset / 16, digits + 2 + byte * 3 + usize::from(byte >= 8)));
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

impl App {
    pub(super) fn copy_patch(&mut self, ctx: &Context, path: String, hunk: Option<(usize, usize)>) {
        if let Some(s) = &self.review.s {
            self.transfer.patch(ctx, s.clone(), path, hunk);
        }
    }

    pub(super) fn copy_path(&mut self, ctx: &Context, value: String) {
        self.message(format!("Copied {value}"));
        ctx.copy_text(value);
    }

    pub(super) fn copy_location(&mut self, ctx: &Context) {
        let r = &self.review;
        if let Some(Document::Text(t)) = &r.doc
            && let Some(hit) = &r.current
            && let Some((side, line)) = r.view.location(t)
        {
            let path = hit.path_on_side(r.s.as_deref(), side == 0);
            let path = crate::files::clipboard(path, None);
            self.copy_path(ctx, format!("{path}:{}", line + 1));
        }
    }

    pub(super) fn load_outline(&mut self) {
        let r = &self.review;
        let (Some(Document::Text(t)), Some(hit)) = (&r.doc, &r.current) else {
            self.close();
            return;
        };
        let language = r.view.options.language.unwrap_or(t.file_info.language);
        let live = (!self.go_base
            && t.file_info.source_lines()
            && (hit.disk || r.s.as_ref().is_some_and(|s| s.right.is_none()))
            && crate::lsp::supported(language))
        .then(|| {
            r.location
                .root()
                .map(|root| (root.into(), hit.relative().into_owned()))
        })
        .flatten();
        self.jobs.outline(live, language, t.clone(), self.go_base);
        self.outline = Default::default();
        self.chosen = 0;
        self.searching = true;
        self.search_error.clear();
    }

    pub(super) fn line_picker(&mut self, ctx: &Context) {
        let r = &self.review;
        let Some(Document::Text(t)) = &r.doc else {
            self.close();
            return;
        };
        let current = r.view.location(t);
        let hex = t.book.as_ref().filter(|b| b.hex);
        let mut jump = None;
        let modal = picker_modal(Id::unique("location")).show(ctx, |ui| {
            ui.set_width(390.);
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
                        ui.selectable_value(&mut self.go_base, false, r.location.side_labels()[1]);
                        ui.selectable_value(&mut self.go_base, true, r.location.side_labels()[0]);
                    });
                }
            });
            ui.add_space(6.);
            let edit = query_field(&mut self.query).hint_text(if hex.is_some() {
                "Byte offset, e.g. 512 or 0x200"
            } else {
                "Line, line:column or relative distance (+10, -5)"
            });
            let field = search_field(ui, edit, std::mem::take(&mut self.focus));
            if field.changed() {
                field.request_focus();
            }
            let side = usize::from(!self.go_base);
            let here = current.filter(|(s, _)| *s == side).map_or(0, |(_, n)| n);
            let bytes = hex.map(|book| {
                if t.file_info.packed[side].is_some() {
                    return book.bytes(side).unwrap_or_default();
                }
                let sizes = t.file_info.bytes;
                sizes[side].or(sizes[1]).unwrap_or_default()
            });
            let dest = target(&self.query, here, bytes);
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
                let bad = !self.query.is_empty() && valid.is_none();
                ui.label(label(info, if bad { MINUS } else { DIM }));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(valid.is_some(), Button::new("Go")).clicked()
                        || ui.input(keys::enter)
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
            self.seek(self.go_base, line, column);
        } else if modal.should_close() {
            self.close();
        }
    }

    pub(super) fn follows_changes(&self) -> bool {
        let r = &self.review;
        r.change().is_some()
            || matches!(r.route, Route::Gap(_))
            || r.current.as_ref().is_some_and(|hit| !hit.disk)
                && (r.file_mode == Mode::Compare || matches!(r.doc, Some(Document::Missing)))
    }

    pub(super) fn can_step_change(&self) -> bool {
        let r = &self.review;
        // The explorer has its own field controls. Alt+Up/Down follows
        // the selected field between records, even in a multi-file diff.
        if matches!(&r.doc,Some(Document::Table(t)) if t.has_changes()) {
            return true;
        }
        if matches!(r.doc, Some(Document::Json(_))) {
            return false;
        }
        if r.interrupted().is_some() {
            return true;
        }
        if r.change().is_some() && r.only().is_none() && matches!(&r.doc, Some(Document::Text(_))) {
            return true;
        }
        if !r.archives.is_empty()
            && [false, true]
                .into_iter()
                .any(|b| r.adjacent_member(b, true).is_some())
        {
            return true;
        }
        if !self.follows_changes() {
            return false;
        }
        if !r.filter.all {
            return r.tree.total > 1 + r.marks.active.len() || r.neighbor(false, true).is_some();
        }
        r.s.as_ref().is_some_and(|s| {
            r.filter.changes(s).any(|(path, _)| {
                r.current.as_ref().is_none_or(|h| h.path != *path) && !r.marks.active.contains(path)
            })
        })
    }

    pub(super) fn cross_file(&mut self, back: bool) -> bool {
        if let Some((depth, name)) = self.review.adjacent_member(back, true) {
            self.visit_member(Some(name), depth, Jump::Change { back });
            return true;
        }
        self.follows_changes() && !self.review.filtering_changes() && self.step_file(back, true)
    }

    // Finish each jump before counting the next one, including when
    // reaching the next hunk requires another file or a later block.
    pub(super) fn step_changes(&mut self, mut count: isize) {
        if count != 0 && self.loading.is_none() && self.resume_review(count) {
            return;
        }
        while count != 0 && self.loading.is_none() {
            self.step_change(count < 0);
            count -= count.signum();
        }
        self.queued_changes += count;
    }

    fn step_change(&mut self, back: bool) {
        let r = &mut self.review;
        if let Some(Document::Table(t)) = &mut r.doc {
            if !t.step(back, false)
                && !self.cross_file(back)
                && let Some(Document::Table(t)) = &mut self.review.doc
            {
                t.step(back, true);
            }
            return;
        }
        let Some(Document::Text(t)) = r
            .doc
            .as_ref()
            .filter(|_| r.change().is_some() && r.only().is_none())
        else {
            self.cross_file(back);
            return;
        };
        let t = t.clone();
        let jump = if r.view.mode == Mode::Previous {
            // Previous has no gutter. Map the reading position into the
            // diff before advancing so the current file isn't skipped.
            self.choose_mode(Mode::Compare);
            self.queued_changes = if back { -1 } else { 1 };
            return;
        } else if let Some(gutter) = &r.view.gutter {
            let Some((_, here)) = r.view.location(&t) else {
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
            Jump::Gutter(line)
        } else if r.view.mode == Mode::Current {
            self.cross_file(back);
            return;
        } else if r.view.step(&t, back, false) {
            return;
        } else {
            Jump::Change { back }
        };
        if let Some(book) = &t.book {
            let target = Page::Text(book.clone(), t.page);
            self.review.pending = Some(jump.into());
            self.load(Some(target));
        } else if !matches!(jump, Jump::Change { .. }) || !self.cross_file(back) {
            self.review.view.land(&t, jump, None);
        }
    }

    pub(super) fn seek(&mut self, base: bool, line: usize, column: usize) {
        self.close();
        let Some(previous) = self.review.visit() else {
            return;
        };
        let r = &mut self.review;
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
            let page = Page::Text(book.clone(), t.page);
            self.load(Some(page));
        } else {
            r.view.jump(t, Some(line), base, column);
        }
    }
}
