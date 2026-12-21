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

    pub(super) fn copy_location(&self, ctx: &Context) {
        let r = &self.review;
        if let Some(Ok(Document::Text(t))) = &r.doc
            && let Some(hit) = &r.current
            && let Some((side, line)) = r.view.location(t)
        {
            let path = if side == 0 {
                r.s.as_ref()
                    .and_then(|s| s.changes.get(&hit.path))
                    .and_then(|ch| ch.old.as_deref())
                    .unwrap_or(&hit.path)
            } else {
                &hit.path
            };
            ctx.copy_text(format!("{path}:{}", line + 1));
        }
    }

    pub(super) fn explore_json(&mut self) {
        let Some(mut visit) = self.visit() else {
            return;
        };
        self.review.remember(visit.clone());
        // The explorer also follows a find result when there is no caret.
        if let Some(Ok(Document::Text(t))) = &self.review.doc {
            visit.hit.line = self.review.view.location(t).map(|(_, line)| line);
        }
        visit.options.format = Format::JsonExplorer;
        visit.options.language = None;
        visit.viewport = None;
        visit.json = None;
        self.restore(visit);
    }

    pub(super) fn load_outline(&mut self) {
        let r = &self.review;
        let (Some(Ok(Document::Text(t))), Some(hit)) = (&r.doc, &r.current) else {
            self.close();
            return;
        };
        let language = r.view.options.language.unwrap_or(t.file_info.language);
        let live = (!self.go_base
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
        let Some(Ok(Document::Text(t))) = &r.doc else {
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
                } else {
                    "Go to line"
                };
                ui.label(RichText::new(title).size(17.).strong());
                if r.view.mode == Mode::Compare {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.selectable_value(&mut self.go_base, false, r.side_labels()[1]);
                        ui.selectable_value(&mut self.go_base, true, r.side_labels()[0]);
                    });
                }
            });
            ui.add_space(6.);
            let field = ui.add(query_field(&mut self.query).hint_text(if hex.is_some() {
                "Byte offset, e.g. 512 or 0x200"
            } else {
                "Line, line:column or relative distance (+10, -5)"
            }));
            if std::mem::take(&mut self.focus) || field.changed() {
                field.request_focus();
            }
            let side = usize::from(!self.go_base);
            let here = current.filter(|(s, _)| *s == side).map_or(0, |(_, n)| n);
            let bytes = hex.map(|_| {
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
                        || ui.input(|i| i.key_pressed(Key::Enter))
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

    pub(super) fn can_step_change(&self) -> bool {
        let r = &self.review;
        r.change().is_some()
            && (r.view.mode == Mode::Compare || r.view.gutter.is_some())
            && matches!(&r.doc, Some(Ok(Document::Text(_))))
    }

    pub(super) fn step_change(&mut self, back: bool) {
        if self.loading {
            return;
        }
        let r = &mut self.review;
        let Some(Ok(Document::Text(t))) = &r.doc else {
            return;
        };
        let jump = if let Some(gutter) = &r.view.gutter {
            let Some((_, here)) = r.view.location(t) else {
                return;
            };
            let last = if t.book.as_ref().is_none_or(|b| b.at_end(1, t.page)) {
                t.number(1, t.lines[1].len().saturating_sub(1))
            } else {
                usize::MAX
            };
            let Some(line) = gutter.next(here, back, last) else {
                return;
            };
            Jump::Line {
                side: 1,
                line,
                column: 0,
            }
        } else if r.view.step(t, back, false) {
            return;
        } else {
            Jump::Change { back }
        };
        if let Some(book) = &t.book {
            let target = (book.clone(), t.page);
            self.load_at(Some(target), Some(jump));
        } else {
            r.view.land(t, jump);
        }
    }

    pub(super) fn seek(&mut self, base: bool, line: usize, column: usize) {
        self.close();
        let Some(previous) = self.visit() else { return };
        let r = &mut self.review;
        r.remember(previous);
        let (Some(hit), Some(Ok(Document::Text(t)))) = (&mut r.current, &r.doc) else {
            return;
        };

        hit.line = Some(line);
        hit.column = column;
        hit.base = base;
        if let Some(book) = &t.book {
            r.pending = true;
            let page = (book.clone(), t.page);
            self.load(Some(page));
        } else {
            r.view.jump(t, Some(line), base, column);
        }
    }
}
