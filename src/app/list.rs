//! What the pickers share: a frame, a field, the rows under it and their keys.
use super::*;

pub(super) fn picker_frame(margin: i8) -> Frame {
    Frame::new()
        .fill(POPUP)
        .inner_margin(margin)
        .corner_radius(10)
        .stroke(Stroke::new(1., BORDER))
}

pub(super) fn picker_modal(id: Id) -> Modal {
    Modal::new(id)
        .area(Modal::default_area(id).fade_in(false))
        .backdrop_color(Color32::from_black_alpha(100))
        .frame(picker_frame(16))
}

// A list grows down from the search field as results arrive.
pub(super) fn list_top(ctx: &Context) -> f32 {
    (ctx.content_rect().height() * 0.14).clamp(32., 130.)
}

pub(super) fn list_modal(ctx: &Context, id: Id) -> Modal {
    picker_modal(id).area(
        Modal::default_area(id)
            .anchor(Align2::CENTER_TOP, vec2(0., list_top(ctx)))
            .fade_in(false),
    )
}

pub(super) fn anchored<T>(
    ctx: &Context,
    id: Id,
    anchor: Rect,
    right: bool,
    width: f32,
    draw: impl FnOnce(&mut Ui) -> T,
) -> InnerResponse<T> {
    // Register the picker as a popup so tooltips from the toolbar can't
    // cover its contents. Keep the anchors directly clickable.
    let align = if right {
        RectAlign::BOTTOM_END
    } else {
        RectAlign::BOTTOM_START
    };
    Popup::new(id, ctx.clone(), anchor, LayerId::background())
        .align(align)
        .align_alternatives(&[])
        .gap(3.)
        .frame(picker_frame(12))
        .show(|ui| {
            if ui.is_sizing_pass() {
                ui.ctx().request_discard("Place picker");
            }
            ui.set_width(picker_width(ctx, width));
            draw(ui)
        })
        .expect("always open with a fixed anchor")
}

// An outside button (including a recovery action) can open a picker.
// Its press and release may both arrive in the opening frame.
pub(super) fn dismiss_picker(ctx: &Context, opening: bool, anchor: Rect, menu: &Response) -> bool {
    ctx.input(|i| {
        i.key_pressed(Key::Escape)
            || !opening
                && i.pointer.any_pressed()
                && i.pointer.hover_pos().is_some_and(|p| {
                    !anchor.expand(4.).contains(p) && !menu.rect.expand(4.).contains(p)
                })
    })
}

// Pickers handle Enter themselves. A failed or disabled choice should
// leave the query editable without a mouse click.
pub(super) fn query_field(query: &mut String) -> TextEdit<'_> {
    TextEdit::singleline(query)
        .return_key(None)
        .desired_width(f32::INFINITY)
        .margin(7)
}

// Consume all repeats delivered in this frame, including a final arrow
// immediately before Enter. Keep the action inside the open picker.
pub(super) fn list_step(ui: &Ui, page: usize) -> isize {
    ui.input_mut(|input| {
        let mut step = 0;
        input.events.retain(|e| {
            let Some((key, Modifiers::NONE, _)) = keys::press(e) else {
                return true;
            };
            step += match key {
                Key::ArrowUp => -1,
                Key::ArrowDown => 1,
                Key::PageUp => -(page.max(1) as isize),
                Key::PageDown => page.max(1) as isize,
                _ => return true,
            };
            false
        });
        step
    })
}

// The query has the focus unless the reader moved on to a control beside it.
// The arrows lead back from there. An open menu takes them itself.
pub(super) fn picker_step(ui: &Ui, query: Id, page: usize) -> isize {
    if Popup::is_any_open(ui.ctx()) {
        return 0;
    }
    let step = list_step(ui, page);
    // Tab passes through no focus at all on its way around.
    let tab = ui.input(|i| i.key_pressed(Key::Tab));
    let layer = ui.layer_id();
    let behind = (ui.memory(|m| m.focused()))
        .and_then(|id| ui.ctx().read_response(id))
        .is_some_and(|r| r.layer_id != layer);
    let back = ui.memory_mut(|m| {
        if tab {
            // It must not go on to the window behind a picker.
            m.set_modal_layer(layer);
        }
        let focused = m.focused();
        let back = focused.is_none() && !tab || behind || step != 0 && focused != Some(query);
        if back {
            m.request_focus(query);
            // Or egui moves on from there in the same frame.
            m.move_focus(FocusDirection::None);
        }
        back
    });
    if tab || back {
        // What gains or loses the focus is already painted.
        ui.ctx().request_repaint();
    }
    step
}

// Enter on a button or in a menu is meant for that alone, even if its click
// has already returned the focus to the query.
pub(super) fn picker_enter(ui: &Ui, query: Id) -> bool {
    let free = ui.memory(|m| match m.focused() {
        Some(id) => id == query && m.had_focus_last_frame(query),
        None => true,
    });
    free && !Popup::is_any_open(ui.ctx()) && ui.input(keys::enter)
}

// The rows of a picker. The arrows move the choice, Enter or a click picks a
// row, and Tab goes on to the controls beside the query.
#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    foil: &'a Foil,
    // The last thing to move was the pointer and not the choice.
    pointer: bool,
    height: f32,
    room: f32,
    // Start the list at this row.
    pub top: Option<usize>,
}

pub(super) struct Row {
    pub index: usize,
    pub rect: Rect,
    pub ink: RowInk,
    pub chosen: bool,
    pub hover: bool,
    pub response: Response,
}

impl<'a> Rows<'a> {
    pub fn new(foil: &'a Foil, pointer: bool, height: f32, room: f32) -> Self {
        Self {
            foil,
            pointer,
            height,
            room,
            top: None,
        }
    }

    // How many fit.
    pub fn fit(&self) -> usize {
        (self.room / self.height) as usize
    }

    pub fn show(
        &self,
        ui: &mut Ui,
        count: usize,
        chosen: &mut usize,
        keys: &ListKeys,
        reset: bool,
        mut draw: impl FnMut(&mut Ui, Row),
    ) -> Option<usize> {
        *chosen = chosen
            .saturating_add_signed(keys.step)
            .min(count.saturating_sub(1));
        let mut picked = (keys.enter && count > 0).then_some(*chosen);
        let reveal = reset || keys.reveal || keys.enter || keys.step != 0;
        let area = self.area(ui, count, reveal.then_some(*chosen));
        area.show_rows(ui, self.height, count, |ui, range| {
            for i in range {
                let size = vec2(ui.available_width(), self.height);
                let (rect, response) = ui.allocate_exact_size(size, Sense::CLICK);
                if response.clicked() {
                    *chosen = i;
                    picked = Some(i);
                }
                let row = self.row(ui, i, rect, response, *chosen == i);
                draw(ui, row);
            }
        });
        picked
    }

    // Use the full available height in the first frame. Otherwise egui starts
    // from the previous popup size and grows the list a few rows per frame.
    pub fn area(&self, ui: &mut Ui, count: usize, reveal: Option<usize>) -> ScrollArea {
        ui.spacing_mut().item_spacing.y = 0.;
        let height = self.fit().min(count) as f32 * self.height;
        let list = row_list(ui, "results", self.height, height, reveal)
            .auto_shrink(false)
            .min_scrolled_height(height)
            .max_height(height)
            .animated(false);
        match self.top {
            Some(row) => list.vertical_scroll_offset(row as f32 * self.height),
            None => list,
        }
    }

    // Paint what is behind a row. Its own buttons don't end the hover, but
    // dragging the scroll bar or selecting text in the query does.
    pub fn row(&self, ui: &Ui, index: usize, rect: Rect, response: Response, chosen: bool) -> Row {
        let dragging = ui.ctx().dragged_id().is_some();
        let hover = self.pointer && !dragging && ui.rect_contains_pointer(rect);
        let selected = chosen.then_some(response.id);
        let ink = (self.foil).row(ui.painter(), Surface::Picker, rect, selected, hover);
        Row {
            index,
            rect,
            ink,
            chosen,
            hover,
            response: response.on_hover_cursor(CursorIcon::PointingHand),
        }
    }
}

impl Row {
    // For what the row had to cut off.
    pub fn tooltip(self, text: impl Into<WidgetText>) {
        if self.hover {
            self.response.on_hover_text(text);
        }
    }

    // Two lines of the same size, such as a branch and its last commit. A long
    // title makes room for the note behind it.
    pub fn details(self, ui: &Ui, rect: Rect, title: &str, note: &str, detail: &str) {
        let painter = ui.painter().with_clip_rect(rect);
        let mut clipped = false;
        for (line, note, dy, color) in [
            (title, note, -10., self.ink.fg),
            (detail, "", 10., self.ink.dim),
        ] {
            let room = (rect.width() - measure(ui, note)).max(rect.width() / 3.);
            let mut display = fit(ui, line, room);
            clipped |= display != line;
            display += note;
            painter.text(
                rect.left_center() + vec2(0., dy),
                Align2::LEFT_CENTER,
                display,
                FontId::proportional(13.),
                color,
            );
        }
        if clipped {
            self.tooltip(format!("{title}{note}\n{detail}"));
        }
    }

    // Where the code on the first line is.
    pub fn place(self, ui: &Ui, text: String, width: f32) {
        let shown = fit_at(ui, &text, width, 12.);
        let clipped = shown != text;
        ui.painter().text(
            self.rect.left_top() + vec2(10., 34.),
            Align2::LEFT_CENTER,
            shown,
            FontId::proportional(12.),
            self.ink.dim,
        );
        if clipped {
            self.tooltip(text);
        }
    }
}

impl Picker {
    // Keys wait for the rows they are meant for.
    pub fn read_keys(&mut self, ui: &Ui, query: Id, page: usize, waiting: bool) -> ListKeys {
        let enter = picker_enter(ui, query);
        // Pressed before there was anything to see, it means the best of all.
        let early = self.growing && self.keys.enter && !enter;
        let step = picker_step(ui, query, page);
        self.keys
            .read(self.searching && (waiting || early), step, enter)
    }

    // Say what is wrong or that nothing matches. Returns whether that takes
    // the place of the footer.
    pub fn note(&self, ui: &mut Ui, count: usize, none: &str) -> bool {
        let finished = self.unmatched || !self.searching;
        let note = if !self.error.is_empty() {
            label(&self.error, MINUS)
        } else if count == 0 && finished && !none.is_empty() {
            label(none, DIM)
        } else {
            return count == 0;
        };
        ui.add_space(7.);
        ui.add(Label::new(note).wrap());
        true
    }
}

pub(super) fn query_id(d: Dialog) -> Id {
    Id::unique("query").with(d)
}

// The space for a list whose title, field and footer always fit.
pub(super) fn list_room(ui: &Ui) -> f32 {
    let ctx = ui.ctx();
    (ctx.content_rect().height() - list_top(ctx) - 186.).clamp(0., 480.)
}

// Returns where it says what the list comes from.
pub(super) fn list_title(
    ui: &mut Ui,
    title: &str,
    name: &str,
    searching: bool,
    source: &str,
    controls: impl FnOnce(&mut Ui),
) -> Response {
    ui.horizontal(|ui| {
        ui.set_min_height(27.);
        // The title takes the room that the controls leave.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            controls(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let font = FontId::proportional(17.);
                if measure_font(ui, title, font.clone()) <= ui.available_width() {
                    ui.label(RichText::new(title).size(17.).strong());
                }
                if !name.is_empty() {
                    let name = fit_font(ui, name, ui.available_width() - 30., font);
                    ui.label(RichText::new(name).size(17.).color(ACCENT));
                }
                // Keep widget IDs stable if a reply arrives while a menu is open.
                let (_, pending) = ui.allocate_space(Vec2::splat(14.));
                if searching {
                    paint_spinner(ui, pending);
                }
                let fits = measure(ui, source) <= ui.available_width();
                ui.label(label(if fits { source } else { "" }, DIM))
            })
            .inner
        })
        .inner
    })
    .inner
}

/// Returns where it counts.
pub(super) fn list_footer(
    ui: &mut Ui,
    count: &str,
    help: &str,
    beside: impl FnOnce(&mut Ui),
) -> Response {
    ui.add_space(7.);
    let footer = ui.horizontal(|ui| {
        let counter = ui.label(label(count, DIM));
        beside(ui);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(Label::new(label(help, DIM)).truncate());
        });
        counter
    });
    footer.inner
}

impl App {
    // A list in the middle of the window. Returns what was picked.
    pub(super) fn list_dialog<T>(
        &mut self,
        ctx: &Context,
        modal: Modal,
        width: f32,
        draw: impl FnOnce(&mut Self, &mut Ui) -> Option<T>,
    ) -> Option<T> {
        let modal = modal.show(ctx, |ui| {
            ui.set_width(picker_width(ctx, width));
            draw(self, ui)
        });
        if modal.should_close() {
            self.close();
            return None;
        }
        modal.inner
    }

    // The field above such a list, and whether the list starts over.
    pub(super) fn list_query(
        &mut self,
        ui: &mut Ui,
        d: Dialog,
        hint: &str,
        width: f32,
    ) -> (Response, bool) {
        let focus = std::mem::take(&mut self.picker.focus);
        let edit = query_field(&mut self.list_mut().query)
            .id(query_id(d))
            .desired_width(width)
            .hint_text(hint);
        let field = search_field(ui, edit, focus);
        let changed = field.changed();
        if changed {
            self.picker.keys = ListKeys::default();
            self.list_mut().chosen = 0;
        }
        (field, focus || changed)
    }
}

#[cfg(test)]
fn typed(key: Option<Key>) -> RawInput {
    let press = |pressed| {
        key.map(|key| eframe::egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        })
    };
    RawInput {
        events: [press(true), press(false)].into_iter().flatten().collect(),
        ..Default::default()
    }
}

#[test]
fn an_early_enter_waits_for_the_end_and_a_later_one_takes_what_is_listed() {
    let ctx = Context::default();
    let mut picker = Picker {
        searching: true,
        ..Default::default()
    };
    let frame = |picker: &mut Picker, key, waiting| {
        let mut enter = false;
        let mut output = ctx.run_ui(typed(key), |ui| {
            let query = search_field(ui, query_field(&mut String::new()), false).id;
            enter = picker.read_keys(ui, query, 9, waiting).enter;
        });
        output.textures_delta.clear();
        enter
    };
    frame(&mut picker, None, true);
    assert!(!frame(&mut picker, Some(Key::Enter), true));
    // Some results are here, but not the best of all.
    picker.growing = true;
    assert!(!frame(&mut picker, None, false));
    picker.searching = false;
    assert!(frame(&mut picker, None, false));
    picker.searching = true;
    assert!(frame(&mut picker, Some(Key::Enter), false));
}

#[test]
fn a_control_beside_the_query_keeps_enter_and_the_arrows_lead_back() {
    let ctx = Context::default();
    let (mut query, mut on) = (String::new(), false);
    let mut frame = |key| {
        let mut result = (0, false, false);
        let mut output = ctx.run_ui(typed(key), |ui| {
            let field = search_field(ui, query_field(&mut query), false);
            if ui.button("Match case").clicked() {
                on ^= true;
                field.request_focus();
            }
            result = (picker_step(ui, field.id, 9), picker_enter(ui, field.id), on);
        });
        output.textures_delta.clear();
        result
    };
    // Nothing else has the focus, so the query takes it.
    frame(None);
    assert_eq!(frame(Some(Key::Enter)), (0, true, false));
    frame(Some(Key::Tab));
    assert_eq!(frame(Some(Key::Enter)), (0, false, true));
    assert_eq!(frame(Some(Key::Enter)), (0, true, true));
    frame(Some(Key::Tab));
    assert_eq!(frame(Some(Key::ArrowDown)), (1, false, true));
    assert_eq!(frame(Some(Key::Enter)), (0, true, true));
}
