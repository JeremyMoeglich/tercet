//! What the pointer is on and what it does there.
use super::{paint::Piece, *};
use crate::{language::Language, lsp::Target, pages::Cells};

/// What one place in the text leads to. Resting on it, Ctrl+click and the menu
/// all take it from here, so none of them promises what another doesn't do.
#[derive(Default)]
struct Under {
    name: Option<Position>,
    /// What a tooltip can explain.
    explained: Option<HoverTarget>,
    /// Where Ctrl+click leads unless there is a link, and from where. Back
    /// returns there even if the caret was somewhere else.
    leads: Option<(Selection, TextAction)>,
    links: Option<Candidates>,
}

enum Gesture {
    Rest,
    /// The key to follow something is down.
    Aim,
    Follow,
    Menu,
}

impl View {
    fn under(&self, frame: &Frame, piece: &Piece, x: f32) -> Under {
        let &Piece { t, side, n, .. } = piece;
        if t.is_hex() || x < piece.left() || !piece.strip.contains(x) {
            return Under::default();
        }
        let raw = &piece.line.raw;
        let column = piece.cut.start + piece.strip.hit(x).1;
        let mut from = piece.reading(frame, column);
        let name = (frame.names)
            .then(|| self.symbol_at(t, frame.hit, frame.snapshot, side, n, column))
            .flatten();
        let (explained, leads) = if frame.language == Language::JSON {
            let colored = piece.spans.is_some_and(|spans| {
                let at = crate::selection::byte_at(raw, column);
                let i = spans.partition_point(|(end, _)| *end <= at);
                (spans.get(i)).is_some_and(|&(_, ink)| ink != DIM && ink != CODE)
            });
            let field = t.book.is_none() && colored;
            (
                field.then_some(HoverTarget::Field(side, n, column)),
                Some(TextAction::Explore),
            )
        } else {
            from.word(frame.language, raw);
            std::mem::swap(&mut from.head, &mut from.anchor);
            let hint = |p: &&Position| !p.base && crate::lsp::supported(frame.language);
            (
                name.as_ref().filter(hint).cloned().map(HoverTarget::Symbol),
                (name.clone()).map(|p| TextAction::Navigate(p, Target::Definition)),
            )
        };
        Under {
            name,
            explained,
            leads: leads.map(|action| (from, action)),
            links: self.candidates(t, side, n, column),
        }
    }

    pub(super) fn pointer(
        &mut self,
        ui: &Ui,
        frame: &Frame,
        piece: &Piece,
        response: &Response,
        over_link: bool,
        drawn: &mut Drawn,
    ) {
        let mouse = &frame.mouse;
        if let Some(link) = piece.link.filter(|_| over_link) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let line = link.destination(piece.t.number(piece.side, piece.n));
            if response.clicked() {
                self.stand(piece.reading(frame, piece.cut.start), frame.extent.page);
                drawn.action = Some(TextAction::Follow(link.clone(), line));
            } else if mouse.hover {
                let text = format!("{}\nGo to line {}", link.label(), line + 1);
                response.clone().on_hover_text_at_pointer(text);
            }
        } else {
            self.press(ui, frame, piece, response);
        }
        self.drag(frame, piece);
        let right = frame.active && response.secondary_clicked();
        let menu = right || (frame.active && frame.popup_open && response.context_menu_opened());
        let (gesture, at) = if right {
            (Gesture::Menu, response.interact_pointer_pos())
        } else if menu {
            // The pointer moves over the menu. What it opened on stays the
            // target until it closes.
            let popup = Popup::default_response_id(response);
            (Gesture::Menu, Popup::position_of_id(ui.ctx(), popup))
        } else if mouse.follow && response.clicked() {
            (Gesture::Follow, response.hover_pos())
        } else if mouse.follow {
            (Gesture::Aim, response.hover_pos())
        } else if mouse.hover {
            (Gesture::Rest, response.hover_pos())
        } else {
            return;
        };
        if at.is_none() && !menu {
            return;
        }
        if right && let Some(p) = at {
            let (caret, glyph) = piece.columns(p.x);
            let within = self.selection.is_some_and(|s| {
                let (t, i, side) = (piece.t, piece.i, piece.side);
                if t.is_hex() {
                    let bytes = s.bytes_in(t, i, side);
                    return bytes.is_some_and(|bytes| bytes.contains(&piece.byte(p.x, None).1));
                }
                s.range(t, i, side)
                    .is_some_and(|range| range.contains(&glyph))
            });
            if !within {
                self.stand(piece.reading(frame, caret), frame.extent.page);
            }
        }
        let Under {
            name,
            explained,
            leads,
            links,
        } = at.map_or(Under::default(), |p| self.under(frame, piece, p.x));
        let place = (piece.t.page, piece.side, piece.n);
        let links = links.map(|links| HoverTarget::Links(place, links));
        let link = (self.known(&links)).and_then(|h| Some(h.link.as_ref()?.target.clone()));
        if matches!(gesture, Gesture::Aim | Gesture::Follow) && (leads.is_some() || link.is_some())
        {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        match gesture {
            Gesture::Rest => {
                if let Some(p) = at.filter(|p| piece.t.is_hex() && piece.strip.contains(p.x)) {
                    let (_, byte) = piece.byte(p.x, None);
                    self.values(response, piece.t, piece.side, piece.i, byte);
                }
                if let Some(hover) = self.known(&explained) {
                    hover.explain(response);
                }
                drawn.pointed = explained;
            }
            Gesture::Aim => drawn.pointed = links,
            Gesture::Follow => match (links, leads) {
                // A name only counts once it's known that there is no link.
                (Some(HoverTarget::Links(_, links)), leads) => {
                    let otherwise = leads.map(|(from, action)| (Some(from), Box::new(action)));
                    drawn.action = Some(TextAction::Open(links, otherwise));
                }
                (_, Some((from, action))) => {
                    self.stand(from, frame.extent.page);
                    drawn.action = Some(action);
                }
                _ => {}
            },
            Gesture::Menu => {
                drawn.action = self.line_menu(
                    response,
                    piece.t,
                    frame.hit,
                    frame.snapshot,
                    (piece.i, piece.side),
                    (name, link),
                );
                drawn.pointed = links;
            }
        }
    }

    // What was found out about this while the pointer stayed on it.
    fn known(&self, target: &Option<HoverTarget>) -> Option<&Hover> {
        (self.hover.as_ref()).filter(|h| target.as_ref() == Some(&h.target))
    }

    fn press(&mut self, ui: &Ui, frame: &Frame, piece: &Piece, response: &Response) {
        let mouse = &frame.mouse;
        if mouse.pressed
            && (response.is_pointer_button_down_on() || response.clicked())
            && !crate::keys::held(ui.ctx()).command
            && let Some(p) = ui.input(|s| s.pointer.press_origin()).or(mouse.at)
        {
            let at = (piece.i, piece.columns(p.x).0);
            let start = Selection::start(piece.t.page, piece.pane(frame), at);
            let number = piece.on_number(p.x);
            let selection = self
                .clicks
                .press(response, piece.t, p, number, self.selection, start);
            self.stand(selection, frame.extent.page);
        }
    }

    fn drag(&mut self, frame: &Frame, piece: &Piece) {
        let &Piece {
            t,
            flow,
            i,
            side,
            n,
            ..
        } = piece;
        if let Some(s) = &mut self.selection
            && s.kind == SelectionKind::Dragging
            && s.pane.is_none_or(|s| s == side)
            && let Some(p) = frame.mouse.at
            // A tiny window has no room for any text.
            && piece.code.clip_rect().is_positive()
        {
            let (r, viewport) = (piece.rect, frame.grid.viewport);
            let x = piece.code.clip_rect().x_range().clamp(p.x);
            let y = p.y.clamp(viewport.top(), viewport.bottom() - 0.1);
            // Dragging through the spacer below a shorter side
            // extends to EOL. The spacer itself is not a text row.
            let extra = flow
                .pieces(i, 1 - side)
                .saturating_sub(flow.pieces(i, side));
            let last = t.page + 1 == frame.extent.count && n + 1 == t.lines[side].len();
            let past_end =
                y >= r.bottom() && piece.last() && (y < r.bottom() + extra as f32 * HEIGHT || last);
            if past_end || (r.top() <= y && y < r.bottom()) {
                let (caret, glyph) = piece.columns(x);
                let raw = &piece.line.raw;
                let (caret, glyph) = match s.cells().filter(|_| t.is_hex()) {
                    Some(cells) if past_end => {
                        let end = cells.column(piece.offset(), 15);
                        (end, end)
                    }
                    Some(cells) => {
                        let (_, byte) = piece.byte(x, Some(cells));
                        let column = cells.column(piece.offset(), byte);
                        (column, column)
                    }
                    None => (caret, glyph),
                };
                let column = if past_end {
                    crate::selection::columns(raw)
                } else {
                    caret
                };
                s.whole = None;
                s.head_page = t.page;
                s.head = (i, column);
                self.clicks.drag(s, t, frame.language, raw, glyph);
            }
        }
    }

    // Either let go or follow the pointer past the edge.
    pub(super) fn end_drag(&mut self, ui: &Ui, frame: &Frame) {
        let (grid, mouse) = (&frame.grid, &frame.mouse);
        let dragging = |s: &&mut Selection| s.kind == SelectionKind::Dragging;
        let Some(s) = self.selection.as_mut().filter(dragging) else {
            return;
        };
        if !mouse.down {
            s.kind = SelectionKind::Active;
        } else if let Some(p) = mouse.at {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
            let viewport = grid.viewport;
            let bounds = s.pane.map_or(viewport, |side| grid.pane(viewport, side));
            let mut delta = p - bounds.clamp(p);
            if grid.wrap || !ui.input(|s| s.pointer.is_decidedly_dragging()) {
                delta.x = 0.;
            }
            if delta != Vec2::ZERO {
                let limit = Vec2::splat(HEIGHT * 3.);
                self.offset = Some(self.scroll + delta.clamp(-limit, limit));
            }
        } else {
            return;
        }
        ui.ctx().request_repaint();
    }
}

impl Hover {
    fn explain(&self, response: &Response) {
        self.schema.tooltip(response);
        if let Some(text) = &self.text {
            Tooltip::for_widget(response)
                .at_pointer()
                .gap(10.)
                .width(520.)
                .show(|ui| {
                    ui.set_max_width(520.);
                    ui.add(Label::new(text.clone()).wrap());
                });
        }
    }
}

impl Piece<'_> {
    // The version a selection keeps to if there are two next to each other.
    fn pane(&self, frame: &Frame) -> Option<usize> {
        frame.grid.middle.map(|_| self.side)
    }

    fn reading(&self, frame: &Frame, column: usize) -> Selection {
        Selection::reading(self.t.page, self.pane(frame), (self.i, column))
    }

    pub fn on_number(&self, x: f32) -> bool {
        if self.t.is_hex() {
            let [digits, _] = crate::pages::hex_columns(self.offset());
            return self.strip.hit(x).1 + 2 <= digits;
        }
        x < self.left() - 15.
    }

    fn offset(&self) -> u64 {
        (self.t.page * crate::pages::HEX_BYTES) as u64
    }

    // The byte of a hex view that is nearest.
    fn byte(&self, x: f32, cells: Option<Cells>) -> (Cells, usize) {
        let (caret, glyph) = self.strip.hit(x);
        let half = 2 * glyph + usize::from(caret > glyph);
        Cells::nearest(cells, self.offset(), half)
    }

    // Where a caret goes and which letter is there.
    fn columns(&self, x: f32) -> (usize, usize) {
        let (caret, glyph) = self.strip.hit(x);
        if self.t.is_hex() && !self.on_number(x) {
            let (cells, byte) = self.byte(x, None);
            let column = cells.column(self.offset(), byte);
            return (column, column);
        }
        (self.cut.start + caret, self.cut.start + glyph)
    }
}

#[test]
fn the_pointer_the_click_and_the_menu_agree() {
    let code = "// see https://example.com\nlet name = other;\n";
    let json = "{ \"name\": 1 }";
    for (text, extension, line, column, leads) in [
        (code, "rs", 0, 10, "a link or a name"),
        (code, "rs", 1, 5, "a name"),
        (code, "rs", 1, 9, "nothing"),
        (code, "rs", 1, 30, "nothing"),
        (json, "json", 0, 4, "a field"),
        (json, "json", 0, 20, "nothing"),
    ] {
        let t = Arc::new(Text::single(text, extension, 1));
        let ctx = Context::default();
        let mut view = View {
            mode: Mode::Current,
            ..Default::default()
        };
        // The text begins after three digits, and a letter is 8.4 wide.
        let pos = pos2(59. + column as f32 * 8.4, (line as f32 + 0.5) * HEIGHT);
        let mut frame = |events: Vec<Event>| {
            crate::keys::note_press(&ctx, &events);
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(900., 400.))),
                events,
                ..Default::default()
            };
            let mut action = None;
            let output = ctx.run_ui(input, |ui| {
                let leads = Leads {
                    overlap: None,
                    names: true,
                };
                let hit = Hit::file(format!("a.{extension}"));
                let input = TextInput::Hover;
                action = view.show(ui, &t, &hit, None, leads, input, &mut Default::default());
            });
            let hand = output.platform_output.cursor_icon == CursorIcon::PointingHand;
            let shapes = output.shapes.iter();
            let menu = shapes.filter_map(|s| match &s.shape {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            });
            let menu: Vec<_> = menu.collect();
            output.drop_without_applying_deltas();
            (action, hand, menu)
        };
        let button = |button, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::COMMAND,
        };
        frame(vec![]);
        frame(vec![Event::PointerMoved(pos)]);
        let (action, hand, _) = frame(vec![]);
        assert!(action.is_none() && !hand, "{leads} at rest");
        frame(vec![Event::ModifiersChanged(Modifiers::COMMAND)]);
        let (_, hand, _) = frame(vec![]);
        assert_eq!(hand, leads != "nothing", "{leads}");
        frame(vec![button(PointerButton::Primary, true)]);
        // The key can be let go first.
        frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        let (action, ..) = frame(vec![button(PointerButton::Primary, false)]);
        let name = |a: &TextAction| matches!(a, TextAction::Navigate(_, Target::Definition));
        let clicked = match action {
            Some(TextAction::Open(_, Some((_, a)))) if name(&a) => "a link or a name",
            Some(TextAction::Explore) => "a field",
            Some(a) if name(&a) => "a name",
            None => "nothing",
            _ => "something else",
        };
        assert_eq!(clicked, leads);
        frame(vec![button(PointerButton::Secondary, true)]);
        frame(vec![button(PointerButton::Secondary, false)]);
        let (.., menu) = frame(vec![]);
        let offers = |label: &str| menu.iter().any(|text| text == label);
        assert!(offers("Select all"), "{menu:?}");
        assert_eq!(
            offers("Go to definition"),
            leads.contains("name"),
            "{leads}"
        );
        // The menu of JSON is about the field that the line is in.
        assert_eq!(offers("Inspect JSON field"), extension == "json");
    }
}
