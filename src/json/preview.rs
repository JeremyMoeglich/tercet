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
    work::Work,
};
use eframe::egui::{text::LayoutJob, *};
use std::{ops::Range, sync::Arc};

// Text up to this size is laid out whole, and formatted in the same frame.
const SMALL: usize = 16 * 1024;

struct Code {
    text: Arc<String>,
    json: bool,
}

// The text of a string. A blank one is easier to recognise in quotes.
fn decode(raw: &str) -> Option<String> {
    let text = raw
        .starts_with('"')
        .then(|| serde_json::from_str::<String>(raw).ok())??;
    (!text.trim().is_empty()).then_some(text)
}

// Start of every row, and the end of the text. Count columns rather than
// measuring, so this can run on a worker. Fallback fonts are wider.
fn wrap(text: &str, columns: usize, cancel: impl Fn() -> bool) -> Vec<usize> {
    let advance = |c| match c {
        '\t' => 4,
        ..'\u{2e80}' => 1,
        _ => 2,
    };
    let mut rows = vec![0];
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if cancel() {
            break;
        }
        let end = at + line.len();
        let (mut width, mut space) = (0, at);
        for (i, c) in line.char_indices() {
            let i = i + end - line.len();
            width += advance(c);
            if width > columns && !c.is_whitespace() {
                // Keep an escape together. The colors depend on it.
                let word = text[at..i].trim_end_matches('\\').len() + at;
                let cut = [space, word, i].into_iter().find(|&n| n > at);
                at = cut.unwrap_or(i + c.len_utf8());
                rows.push(at);
                width = text[at..(i + c.len_utf8()).max(at)]
                    .chars()
                    .map(advance)
                    .sum();
                space = at;
            }
            if c == ' ' {
                space = i + 1;
            }
        }
        at = end;
        rows.push(end);
    }
    rows
}

impl Code {
    fn json(raw: &str, lines: bool, cancel: impl Fn() -> bool) -> anyhow::Result<Self> {
        let mut text = pretty(raw, lines, cancel)?;
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(Self {
            text: Arc::new(text),
            json: true,
        })
    }

    // Lay out these rows, and return where a line was broken between them.
    fn highlight(&self, rows: &[usize], selected: &str) -> (LayoutJob, Vec<usize>) {
        let first = rows[0];
        let text = self.text[first..rows[rows.len() - 1]].trim_end_matches('\n');
        let partial = !self.text[..first].is_empty() && !self.text[..first].ends_with('\n');
        let mut lexer = Lexer::starting(partial);
        let mut job = LayoutJob::default();
        let mut added = Vec::new();
        let mut breaks = rows
            .iter()
            .map(|&at| at - first)
            .filter(|&at| at > 0 && at < text.len() && text.as_bytes()[at - 1] != b'\n')
            .peekable();
        let mut hits = text
            .match_indices(selected)
            .take_while(|_| !selected.is_empty())
            .map(|(i, s)| i..i + s.len())
            .peekable();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let offset = start;
            let spans = if self.json {
                lexer.spans(line)
            } else {
                vec![(line.len(), CODE)]
            };
            for (end, color) in spans {
                let end = offset + end;
                while start < end {
                    let mut style = TextFormat::simple(FontId::monospace(13.), color);
                    if breaks.next_if_eq(&start).is_some() {
                        added.push(job.text.len());
                        job.append("\n", 0., style.clone());
                    }
                    let end = end.min(*breaks.peek().unwrap_or(&end));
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
        (job, added)
    }

    fn show(
        &self,
        ui: &mut Ui,
        limit: f32,
        rows: &mut Rows,
        selection: &mut FragmentSelection,
        transfer: &mut Transfer,
    ) {
        let area = ScrollArea::vertical()
            .max_height(limit)
            .auto_shrink([false, true]);
        if self.text.len() <= SMALL {
            area.show(ui, |ui| {
                selection.show(ui, self, &[0, self.text.len()], transfer);
            });
            return;
        }
        // Virtualize long text, arrays and objects, retaining every line.
        ui.spacing_mut().item_spacing.y = 0.;
        let font = FontId::monospace(13.);
        let h = ui.fonts_mut(|f| f.row_height(&font));
        let sample = ui.painter().layout_no_wrap("0".repeat(64), font, CODE);
        let columns = (ui.available_width() * 64. / sample.size().x) as usize;
        if rows.columns != columns {
            let text = self.text.clone();
            rows.columns = columns;
            rows.starts = if text.len() <= 1024 * 1024 {
                Work::Ready(wrap(&text, columns, || false))
            } else {
                Work::background(ui.ctx(), move |cancel| wrap(&text, columns, cancel))
            };
        }
        let Some(starts) = rows.starts.get() else {
            spinner(ui, 18.);
            return;
        };
        area.show_rows(ui, h, starts.len() - 1, |ui, range| {
            // Trailing spaces and wide glyphs must not stretch the panel.
            let area = UiBuilder::new().id_salt("rows").max_rect(ui.max_rect());
            let rows = &starts[range.start..=range.end];
            selection.show(&mut ui.new_child(area), self, rows, transfer);
        });
    }
}

#[derive(Default)]
struct Rows {
    columns: usize,
    starts: Work<Vec<usize>>,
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

    fn show(&mut self, ui: &mut Ui, code: &Code, rows: &[usize], transfer: &mut Transfer) {
        let start = rows[0];
        let whole = code.text.len() <= SMALL;
        let (job, added) = code.highlight(rows, &self.query);
        let label = Label::new(job).selectable(true);
        let label = if whole { label.wrap() } else { label.extend() };
        let (origin, mut galley, response) = label.layout_in_ui(ui);
        let source = |range: &text::CCursorRange| {
            let local = super::input::range(galley.text(), range.slice_str(galley.text()));
            let at = |i| start + i - added.partition_point(|&n| n < i);
            at(local.start)..at(local.end)
        };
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
                .map(|r| &code.text[source(r)])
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
                        source(&range)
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

#[derive(Default)]
pub(super) struct Preview {
    id: Option<usize>,
    output: [Work<Result<Code, String>>; 2],
    rows: [Rows; 2],
    selection: FragmentSelection,
}

impl Preview {
    /// Selected text that Find can look for.
    pub fn selected_line(&self) -> Option<&str> {
        let text = self.selection.query.as_str();
        (!text.is_empty() && !text.contains('\n')).then_some(text)
    }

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
        self.output = Default::default();
        self.rows = Default::default();

        // Ordinary selections must be ready for the very first paint. A
        // JSONL root can have many small records.
        let records = data.is_records(id);
        for side in sides.clone() {
            let range = data.fragment(id, side);
            let source = &data.source[side];
            let raw = &source[range.clone()];
            let other = if sides.len() == 2 && raw.starts_with('"') {
                node.span[1 - side].clone()
            } else {
                0..0
            };
            let format = move |text: &str, other: &str, cancel: &dyn Fn() -> bool| {
                // Two spellings of the same text differ only in their escapes.
                if !records
                    && let Some(text) = decode(text)
                    && decode(other).as_ref() != Some(&text)
                {
                    return Ok(Code {
                        text: Arc::new(text),
                        json: false,
                    });
                }
                Code::json(text, records, cancel).map_err(|e| format!("{e:#}"))
            };
            self.output[side] = if raw.len() > SMALL
                || other.len() > SMALL
                || (records && raw.lines().nth(512).is_some())
            {
                let source = source.clone();
                let other = (data.source[1 - side].clone(), other);
                Work::background(ctx, move |cancel| {
                    format(&source[range], &other.0[other.1], cancel)
                })
            } else {
                Work::Ready(format(raw, &data.source[1 - side][other], &|| false))
            };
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
            let output = &self.output[side];
            let preview = output.get();
            ui.push_id(("json-fragment", id, side), |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(27.);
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
                    if let Some(Ok(code)) = preview
                        && code.json
                        && code.text.contains('\n')
                        && icons
                            .button(ui, Icon::ListTree, "", false)
                            .on_hover_text("Copy formatted JSON")
                            .clicked()
                    {
                        transfer.raw(ui.ctx(), code.text.clone(), 0..code.text.len());
                    }
                });
                let mut available = per_side - 58.;
                if let Some(Ok(Code { text, json: false })) = preview
                    && text.len() <= 4096
                {
                    if text.starts_with('#')
                        && let Ok(color) = Color32::from_hex(text)
                    {
                        let (r, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 42.), Sense::hover());
                        ui.painter().rect_filled(r, 5, color);
                        available -= 47.;
                    } else if (text.starts_with("https://") || text.starts_with("http://"))
                        && let Ok(url) = url::Url::parse(text)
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
                            Some(Ok(code)) => code.show(
                                ui,
                                available.max(34.),
                                &mut self.rows[side],
                                &mut self.selection,
                                transfer,
                            ),
                            Some(Err(e)) => {
                                ui.label(label(e, MINUS));
                            }
                            None if let Some(e) = output.error() => {
                                ui.label(label(e, MINUS));
                            }
                            None => {
                                spinner(ui, 18.);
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
        assert!(matches!(preview.output[1], Work::Ready(_)));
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
        let mut preview = Preview::default();
        let ctx = Context::default();
        assert_eq!(preview.prepare(&ctx, &data, 1), 0..2);
        assert!(matches!(preview.output[1], Work::Pending(_)));
        assert_eq!(
            *preview.output[0].get().unwrap().as_ref().unwrap().text,
            "true"
        );
        assert_eq!(preview.prepare(&ctx, &data, 2), 0..2);
        for (side, expected) in preview.output.iter().zip(["1", "2"]) {
            assert_eq!(*side.get().unwrap().as_ref().unwrap().text, expected);
        }
        Ok(())
    }

    #[test]
    fn strings_read_as_text_unless_only_their_spelling_changed() -> anyhow::Result<()> {
        let data = Index::parse(
            [
                Some(r#"{"a":"one\ntwo","b":"\u00e9","c":" "}"#.into()),
                Some(r#"{"a":"one\n\"2\"","b":"é","c":" "}"#.into()),
            ],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        let mut preview = Preview::default();
        let ctx = Context::default();
        for (id, expected) in [
            (1, ["one\ntwo", "one\n\"2\""]),
            (2, [r#""\u00e9""#, "\"é\""]),
        ] {
            assert_eq!(preview.prepare(&ctx, &data, id), 0..2);
            for (side, text) in preview.output.iter().zip(expected) {
                assert_eq!(*side.get().unwrap().as_ref().unwrap().text, text);
            }
        }
        preview.prepare(&ctx, &data, 3);
        let blank = preview.output[1].get().unwrap().as_ref().unwrap();
        assert_eq!(*blank.text, "\" \"");
        Ok(())
    }

    #[test]
    fn long_lines_wrap_without_changing_the_text_or_its_colors() -> anyhow::Result<()> {
        let raw = format!(
            r#"{{"key":"{}{}日本語日本語\"","n":[1]}}"#,
            "words and ".repeat(9),
            "x\\\"".repeat(9)
        );
        let code = Code::json(&raw, false, || false)?;
        let rows = wrap(&code.text, 20, || false);
        for row in rows.windows(2) {
            let row = &code.text[row[0]..row[1]];
            assert!(row.trim_end().chars().count() <= 20, "{row:?}");
        }
        assert!(code.text[rows[2]..].starts_with("words and"));
        let (whole, _) = code.highlight(&[0, code.text.len()], "");
        for first in 0..rows.len() - 1 {
            let (job, added) = code.highlight(&rows[first..], "");
            let mut text = job.text.clone();
            for &i in added.iter().rev() {
                assert_eq!(text.remove(i), '\n');
            }
            assert_eq!(text, code.text[rows[first]..]);
            let color = |job: &LayoutJob, at: usize| {
                let part = job.sections.iter().find(|s| s.byte_range.end.0 > at);
                part.unwrap().format.color
            };
            assert_eq!(color(&job, 0), color(&whole, rows[first]), "row {first}");
        }
        assert_eq!(wrap("a\tb\n\nlonger\n", 4, || false), [0, 2, 4, 5, 9, 12]);
        Ok(())
    }
}
