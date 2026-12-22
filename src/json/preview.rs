use super::{
    format::{Lexer, pretty},
    index::Index,
};
use crate::icons::Icon;
use crate::{
    icons::Icons,
    text_menu::{self, Action},
    theme::*,
    transfer::Transfer,
};
use eframe::egui::{text::LayoutJob, *};
use std::{
    ops::Range,
    sync::{Arc, OnceLock, Weak, mpsc},
};

struct Code {
    text: Arc<String>,
    offsets: Vec<usize>,
}
impl Code {
    fn new(raw: &str, lines: bool, cancel: impl Fn() -> bool) -> anyhow::Result<Self> {
        let mut text = pretty(raw, lines, cancel)?;
        if text.ends_with('\n') {
            text.pop();
        }
        let mut offsets = vec![0];
        offsets.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        offsets.push(text.len());
        Ok(Self {
            text: Arc::new(text),
            offsets,
        })
    }

    fn highlight(&self, first: usize, end: usize, selected: &str) -> LayoutJob {
        let text = self.text[self.offsets[first]..self.offsets[end]].trim_end_matches('\n');
        let mut lexer = Lexer::default();
        let mut job = LayoutJob::default();
        let mut hits = text
            .match_indices(selected)
            .take_while(|_| !selected.is_empty())
            .map(|(i, s)| i..i + s.len())
            .peekable();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let offset = start;
            for (end, color) in lexer.spans(line) {
                let end = offset + end;
                while start < end {
                    let mut style = TextFormat::simple(FontId::monospace(13.), color);
                    let to = match hits.peek() {
                        Some(r) if r.end <= start => {
                            hits.next();
                            continue;
                        }
                        Some(r) if r.start > start => end.min(r.start),
                        Some(r) => {
                            style.background = OCCURRENCE;
                            end.min(r.end)
                        }
                        None => end,
                    };
                    job.append(&text[start..to], 0., style);
                    start = to;
                }
            }
        }
        job
    }

    fn show(
        &self,
        ui: &mut Ui,
        limit: f32,
        selection: &mut FragmentSelection,
        transfer: &mut Transfer,
    ) {
        let n = self.offsets.len() - 1;
        if self.text.len() <= 16 * 1024 {
            ScrollArea::vertical()
                .max_height(limit)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let label = Label::new(self.highlight(0, n, &selection.query)).wrap();
                    selection.show(ui, label, self, 0, transfer);
                });
        } else {
            // Virtualize long arrays and objects, retaining every line.
            ui.spacing_mut().item_spacing.y = 0.;
            let h = ui.fonts_mut(|f| f.row_height(&FontId::monospace(13.)));
            ScrollArea::both()
                .max_height(limit)
                .auto_shrink([false, true])
                .show_rows(ui, h, n, |ui, range| {
                    let label =
                        Label::new(self.highlight(range.start, range.end, &selection.query))
                            .extend();
                    selection.show(ui, label, self, self.offsets[range.start], transfer);
                });
        }
    }
}

// egui's shared label selection resets on a secondary press. Keep the
// fragment's cursor here so it survives clicking the menu and can select
// the whole document even when only visible rows have been laid out.
#[derive(Default)]
struct FragmentSelection {
    widget: Option<Id>,
    start: usize,
    cursor: text_selection::TextCursorState,
    all: bool,
    query: String,
}

impl FragmentSelection {
    fn active(&mut self, ui: &Ui, response: &Response, menu: bool) -> bool {
        // show_rows changes the label's auto ID as it scrolls. The enclosing
        // fragment scope stays the same for this node and side.
        let id = ui.scope_id();
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        if self.widget != Some(id) {
            if !response.secondary_clicked() && !(pressed && response.hovered()) {
                return false;
            }
            *self = Self {
                widget: Some(id),
                ..Default::default()
            };
        }
        if !menu && ((pressed && !response.hovered()) || ui.input(|i| i.key_pressed(Key::Escape))) {
            *self = Self::default();
            return false;
        }
        true
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        label: Label,
        code: &Code,
        start: usize,
        transfer: &mut Transfer,
    ) {
        let (origin, mut galley, response) = label.selectable(true).layout_in_ui(ui);
        let response = response.on_hover_cursor(CursorIcon::Text);
        let menu = response.secondary_clicked() || response.context_menu_opened();
        if self.active(ui, &response, menu) {
            if self.start != start {
                self.start = start;
                self.cursor = Default::default();
            }
            let drag = response.dragged_by(PointerButton::Primary);
            if let Some(ptr) = response.interact_pointer_pos() {
                let at = galley.cursor_from_pos(ptr - origin);
                if response.secondary_clicked() {
                    if let Some(range) = self.cursor.range(&galley) {
                        let [a, b] = range.sorted_cursors();
                        if !(a.index..=b.index).contains(&at.index) {
                            self.cursor = Default::default();
                        }
                    }
                } else if (ui.input(|i| i.pointer.primary_pressed()) || drag || response.clicked())
                    && self
                        .cursor
                        .pointer_interaction(ui, &response, at, &galley, drag)
                {
                    self.all = false;
                }
            }
            let mut selected = self.cursor.range(&galley).filter(|r| !r.is_empty());
            let action = if menu {
                let copy = if self.all || selected.is_some() {
                    Action::Copy
                } else {
                    Action::CopyFragment
                };
                text_menu::show(&response, &[&[Some(copy), Some(Action::SelectAll)]])
            } else {
                None
            };
            let keys =
                !menu && !Popup::is_any_open(ui.ctx()) && !ui.ctx().egui_wants_keyboard_input();
            if action == Some(Action::SelectAll) || (keys && ui.input(text_menu::select_all)) {
                self.all = true;
            }
            if self.all {
                selected = Some(text::CCursorRange::select_all(&galley));
            }
            let query = selected
                .as_ref()
                .filter(|_| !self.all)
                .map(|r| r.slice_str(galley.text()))
                .filter(|s| s.len() <= crate::selection::SMALL_TEXT_LIMIT)
                .unwrap_or_default();
            if query != self.query {
                query.clone_into(&mut self.query);
                ui.ctx().request_repaint();
            }
            if action == Some(Action::CopyFragment) {
                transfer.raw(ui.ctx(), code.text.clone(), 0..code.text.len());
            }
            if let Some(range) = selected {
                if action == Some(Action::Copy)
                    || (keys && ui.input(|i| i.events.contains(&Event::Copy)))
                {
                    let bytes = if self.all {
                        0..code.text.len()
                    } else {
                        let local =
                            super::input::range(galley.text(), range.slice_str(galley.text()));
                        start + local.start..start + local.end
                    };
                    transfer.raw(ui.ctx(), code.text.clone(), bytes);
                }
                text_selection::visuals::paint_text_selection(
                    &mut galley,
                    ui.visuals(),
                    &range,
                    None,
                );
            }
        }
        ui.painter().galley(origin, galley, CODE);
    }
}

type Output = [OnceLock<Result<Code, String>>; 2];
struct Request {
    ctx: Context,
    source: [Arc<String>; 2],
    ranges: [Option<Range<usize>>; 2],
    records: bool,
    output: Weak<Output>,
}

// Start a worker only when a large fragment is selected. Rapid navigation
// supersedes queued fragments and dropping the explorer closes the channel.
fn worker() -> mpsc::Sender<Request> {
    let (send, rx) = mpsc::channel::<Request>();
    std::thread::spawn(move || {
        while let Ok(request) = rx.recv() {
            let request = rx.try_iter().last().unwrap_or(request);
            for side in [1, 0] {
                if request.output.strong_count() == 0 {
                    break;
                }
                let Some(range) = &request.ranges[side] else {
                    continue;
                };
                let result = Code::new(
                    &request.source[side][range.clone()],
                    request.records,
                    || request.output.strong_count() == 0,
                )
                .map_err(|e| e.to_string());
                if let Some(output) = request.output.upgrade() {
                    let _ = output[side].set(result);
                    request.ctx.request_repaint();
                }
            }
        }
    });
    send
}

#[derive(Default)]
pub(super) struct Preview {
    send: Option<mpsc::Sender<Request>>,
    id: Option<usize>,
    output: Arc<Output>,
    selection: FragmentSelection,
}

impl Preview {
    pub fn has_selection(&self) -> bool {
        self.selection.all
            || self
                .selection
                .cursor
                .char_range()
                .is_some_and(|r| !r.is_empty())
    }

    fn prepare(&mut self, ctx: &Context, data: &Index, id: usize) -> Range<usize> {
        let node = &data.nodes[id];
        let sides = match (node.span[0].is_empty(), node.span[1].is_empty()) {
            (true, true) => 0..0,
            (_, true) => 0..1,
            (false, false) if node.changed() => 0..2,
            _ => 1..2,
        };
        if self.id == Some(id) {
            return sides;
        }
        self.id = Some(id);
        self.selection = Default::default();
        self.output = Arc::default();

        // Ordinary selections must be ready for the very first paint. A
        // JSONL root needs a separate Oxc invocation for each record.
        let records = data.is_records(id);
        let mut ranges = [None, None];
        for side in sides.clone() {
            let range = data.fragment(id, side);
            let raw = &data.source[side][range.clone()];
            if raw.len() > 16 * 1024 || (records && raw.lines().nth(512).is_some()) {
                ranges[side] = Some(range);
            } else {
                let result = Code::new(raw, records, || false).map_err(|e| e.to_string());
                let _ = self.output[side].set(result);
            }
        }
        if ranges.iter().any(Option::is_some) {
            let _ = self.send.get_or_insert_with(worker).send(Request {
                ctx: ctx.clone(),
                source: data.source.clone(),
                ranges,
                records,
                output: Arc::downgrade(&self.output),
            });
        }
        sides
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        transfer: &mut Transfer,
        data: &Index,
        id: usize,
        limit: f32,
    ) {
        let sides = self.prepare(ui.ctx(), data, id);
        let node = &data.nodes[id];
        let per_side = if sides.len() == 2 { limit * 0.5 } else { limit };
        for side in sides {
            let value = data.raw(id, side);
            let preview = self.output[side].get();
            ui.push_id(("json-fragment", id, side), |ui| {
                ui.horizontal(|ui| {
                    let (title, color) = match (node.changed(), side) {
                        (false, _) => ("Value", DIM),
                        (true, 0) => ("Previous", MINUS),
                        _ => ("Current", PLUS),
                    };
                    ui.label(label(title, color));
                    if icons
                        .button(ui, Icon::Copy, "", false)
                        .on_hover_text("Copy original JSON")
                        .clicked()
                    {
                        transfer.raw(ui.ctx(), data.source[side].clone(), data.fragment(id, side));
                    }
                    if value.starts_with('"')
                        && !data.is_records(id)
                        && icons
                            .button(ui, Icon::Quote, "", false)
                            .on_hover_text("Copy text without JSON quotes or escapes")
                            .clicked()
                    {
                        transfer.json_string(
                            ui.ctx(),
                            data.source[side].clone(),
                            node.span[side].clone(),
                        );
                    }
                    if let Some(Ok(code)) = preview
                        && code.offsets.len() > 2
                        && icons
                            .button(ui, Icon::ListTree, "", false)
                            .on_hover_text("Copy formatted JSON")
                            .clicked()
                    {
                        transfer.raw(ui.ctx(), code.text.clone(), 0..code.text.len());
                    }
                });
                let mut available = per_side - 58.;
                if value.len() <= 4096
                    && value.starts_with('"')
                    && let Ok(text) = serde_json::from_str::<String>(value)
                {
                    if text.starts_with('#')
                        && let Ok(color) = Color32::from_hex(&text)
                    {
                        let (r, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 42.), Sense::hover());
                        ui.painter().rect_filled(r, 5, color);
                        available -= 47.;
                    } else if (text.starts_with("https://") || text.starts_with("http://"))
                        && let Ok(url) = url::Url::parse(&text)
                        && let Some(host) = url.host_str()
                    {
                        ui.label(label(host, ACCENT));
                        available -= 22.;
                    }
                }
                Frame::new()
                    .fill(FIELD)
                    .inner_margin(9)
                    .corner_radius(5)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        match preview {
                            Some(Ok(code)) => {
                                code.show(ui, available.max(34.), &mut self.selection, transfer)
                            }
                            Some(Err(e)) => {
                                ui.label(label(e, MINUS));
                            }
                            None => {
                                ui.spinner();
                            }
                        }
                    });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn record_navigation_never_waits_for_a_worker() -> anyhow::Result<()> {
        let records = (0..1121).map(|i| format!("{{\"id\":{i}}}\n")).collect();
        let data = Index::parse(
            [None, Some(records)],
            Default::default(),
            "UTF-8",
            true,
            &|| false,
        )?;
        let mut preview = Preview::default();
        let ctx = Context::default();
        for (i, id) in data.nodes[0].children.clone().enumerate() {
            assert_eq!(preview.prepare(&ctx, &data, id), 1..2);
            let code = preview.output[1].get().unwrap().as_ref().unwrap();
            assert_eq!(*code.text, format!("{{\n  \"id\": {i}\n}}"));
        }
        assert!(preview.send.is_none());
        Ok(())
    }

    #[test]
    fn only_large_sides_queue_and_navigation_discards_pending_output() -> anyhow::Result<()> {
        let old = r#"{"x":true,"y":1}"#.to_owned();
        let new = format!("{{\"x\":\"{}\",\"y\":2}}", "z".repeat(32 * 1024));
        let data = Index::parse(
            [Some(old), Some(new)],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        let (send, rx) = mpsc::channel();
        let mut preview = Preview {
            send: Some(send),
            ..Default::default()
        };
        let ctx = Context::default();
        assert_eq!(preview.prepare(&ctx, &data, 1), 0..2);
        let pending = rx.try_recv().unwrap();
        assert_eq!(pending.ranges, [None, Some(data.fragment(1, 1))]);
        assert_eq!(
            *preview.output[0].get().unwrap().as_ref().unwrap().text,
            "true"
        );
        assert!(preview.output[1].get().is_none());
        assert_eq!(preview.prepare(&ctx, &data, 2), 0..2);
        assert!(pending.output.upgrade().is_none());
        for (side, expected) in preview.output.iter().zip(["1", "2"]) {
            assert_eq!(*side.get().unwrap().as_ref().unwrap().text, expected);
        }
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn preview_keeps_quotes_and_complete_long_arrays() -> anyhow::Result<()> {
        let raw = r#""🌳\nblue""#;
        let scalar = Code::new(raw, false, || false)?;
        assert_eq!(scalar.highlight(0, 1, "blue").text, raw);
        let source = format!(
            "[{}]",
            (0..6000)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let array = Code::new(&source, false, || false)?;
        let end = array.offsets.len() - 1;
        assert_eq!(array.highlight(end - 2, end, "").text, "  5999\n]");
        assert!(array.highlight(0, 4, "").sections.len() >= 7);
        Ok(())
    }
}
