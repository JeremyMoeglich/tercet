//! The frame of the window. Tercet draws it, so that its toolbar is the title
//! bar as well. macOS keeps its own, as the buttons there belong to the system.
use super::*;

/// Whether the system leaves it to Tercet.
pub const OWN: bool = !cfg!(target_os = "macos");
pub(super) const BAR_HEIGHT: f32 = 48.;
const BUTTON: f32 = 44.;
// How far inside the window it can be resized.
const EDGE: f32 = 5.;
const CORNER: f32 = 14.;

/// The room that the buttons take in the bar.
pub(super) fn room(ctx: &Context) -> f32 {
    match OWN && !fills(ctx) {
        true => 3. * BUTTON,
        false => 0.,
    }
}

fn fills(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().fullscreen == Some(true))
}

fn maximized(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().maximized == Some(true))
}

/// What of the window is moved by pulling here, if anything.
fn edge(area: Rect, at: Pos2) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    if !area.contains(at) || area.shrink(EDGE).contains(at) {
        return None;
    }
    let near = |a: f32, b: f32| (a - b).abs() <= CORNER;
    let (left, right) = (near(at.x, area.left()), near(at.x, area.right()));
    let (top, bottom) = (near(at.y, area.top()), near(at.y, area.bottom()));
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => NorthWest,
        (true, _, _, true) => SouthWest,
        (_, true, true, _) => NorthEast,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        _ => South,
    })
}

fn cursor(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
    }
}

/// Pulling at an edge is for the window, whatever is there.
pub(super) fn resize(ctx: &Context, raw: &mut RawInput) {
    if !OWN || fills(ctx) || maximized(ctx) {
        return;
    }
    let area = ctx.content_rect();
    raw.events.retain(|event| {
        let &eframe::egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            ..
        } = event
        else {
            return true;
        };
        let Some(direction) = edge(area, pos) else {
            return true;
        };
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
        false
    });
}

fn grip_id() -> Id {
    Id::unique("window grip")
}

/// Empty room in the bar moves the window. Call it before what else is there.
pub(super) fn grip(ui: &Ui, area: Rect) {
    if !OWN {
        return;
    }
    let grip = ui.interact(area, grip_id(), Sense::click_and_drag());
    if grip.double_clicked() {
        let maximized = maximized(ui.ctx());
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if grip.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// The system moves the window from here on and keeps the release of the
/// button to itself. Without one the next pull would belong to this one.
pub(super) fn let_go(ctx: &Context, raw: &mut RawInput) {
    use eframe::egui::Event::*;
    if !ctx.is_being_dragged(grip_id()) {
        return;
    }
    let at = ctx.input(|i| i.pointer.latest_pos());
    let release = PointerButton {
        pos: at.unwrap_or_default(),
        button: eframe::egui::PointerButton::Primary,
        pressed: false,
        modifiers: ctx.input(|i| i.modifiers),
    };
    let gone = at.is_none().then_some(PointerGone);
    raw.events.splice(0..0, [release].into_iter().chain(gone));
}

/// The buttons and the line around the window, above everything else.
pub(super) fn show(ctx: &Context) {
    if !OWN || fills(ctx) {
        return;
    }
    let window = ctx.content_rect();
    let maximized = maximized(ctx);
    let corner = window.right_top() - vec2(3. * BUTTON, 0.);
    Area::new(Id::unique("window buttons"))
        .order(Order::Tooltip)
        .fixed_pos(corner)
        .constrain(false)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.horizontal(|ui| {
                let middle = if maximized { "Restore" } else { "Maximize" };
                for (i, name) in ["Minimize", middle, "Close"].into_iter().enumerate() {
                    let size = vec2(BUTTON, BAR_HEIGHT);
                    let (area, button) = ui.allocate_exact_size(size, Sense::click());
                    button.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
                    draw(ui.painter(), area, i, maximized, button.hovered());
                    if button.clicked() {
                        ctx.send_viewport_cmd(match i {
                            0 => ViewportCommand::Minimized(true),
                            1 => ViewportCommand::Maximized(!maximized),
                            _ => ViewportCommand::Close,
                        });
                    }
                }
            });
        });
    if maximized {
        return;
    }
    // Windows draws one and a shadow.
    if !cfg!(windows) {
        let layer = LayerId::new(Order::Tooltip, Id::unique("window edge"));
        let line = Stroke::new(1., BORDER);
        ctx.layer_painter(layer)
            .rect_stroke(window, 0, line, StrokeKind::Inside);
    }
    let at = ctx.input(|i| i.pointer.latest_pos().filter(|_| !i.pointer.any_down()));
    if let Some(direction) = at.and_then(|at| edge(window, at)) {
        ctx.set_cursor_icon(cursor(direction));
    }
}

fn draw(painter: &Painter, area: Rect, which: usize, maximized: bool, hovered: bool) {
    let close = which == 2;
    if hovered {
        let fill = if close {
            Color32::from_rgb(196, 43, 28)
        } else {
            HOVER
        };
        painter.rect_filled(area, 0, fill);
    }
    let color = if hovered { FG } else { DIM };
    let line = Stroke::new(1.2, color);
    let (center, size) = (area.center(), 4.5);
    let sign = Rect::from_center_size(center, Vec2::splat(2. * size));
    match which {
        0 => {
            painter.hline(sign.x_range(), center.y, line);
        }
        1 if maximized => {
            let front = Rect::from_min_max(sign.min + vec2(0., 2.5), sign.max - vec2(2.5, 0.));
            painter.rect_stroke(front, 1, line, StrokeKind::Middle);
            let back = [
                pos2(front.left() + 2.5, sign.top()),
                sign.right_top(),
                pos2(sign.right(), front.bottom() - 2.5),
            ];
            painter.line(back.into(), line);
        }
        1 => {
            painter.rect_stroke(sign, 1, line, StrokeKind::Middle);
        }
        _ => {
            painter.line_segment([sign.left_top(), sign.right_bottom()], line);
            painter.line_segment([sign.right_top(), sign.left_bottom()], line);
        }
    }
}

#[test]
fn a_window_is_resized_at_its_edges_and_corners() {
    use ResizeDirection::*;
    let area = Rect::from_min_size(pos2(0., 0.), vec2(800., 600.));
    for (at, expected) in [
        (pos2(400., 300.), None),
        (pos2(2., 300.), Some(West)),
        (pos2(798., 300.), Some(East)),
        (pos2(400., 1.), Some(North)),
        (pos2(400., 599.), Some(South)),
        (pos2(10., 2.), Some(NorthWest)),
        (pos2(797., 590.), Some(SouthEast)),
        (pos2(900., 300.), None),
        // The bar itself stays for moving it.
        (pos2(400., 20.), None),
    ] {
        assert_eq!(edge(area, at), expected, "{at:?}");
    }
}

#[test]
#[cfg(not(target_os = "macos"))] // It has a title bar of its own.
fn a_window_moves_every_time_it_is_pulled() {
    use eframe::egui::Event::*;
    let ctx = Context::default();
    let bar = Rect::from_min_size(Pos2::ZERO, vec2(800., BAR_HEIGHT));
    let frame = |events| {
        let mut raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 600.))),
            events,
            ..Default::default()
        };
        let_go(&ctx, &mut raw);
        let output = ctx.run_ui(raw, |ui| grip(ui, bar));
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        let moves = commands.contains(&ViewportCommand::StartDrag);
        output.drop_without_applying_deltas();
        moves
    };
    let press = |pos| PointerButton {
        pos,
        button: eframe::egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    };
    frame(vec![]);
    for _ in 0..4 {
        assert!(!frame(vec![PointerMoved(pos2(300., 20.))]));
        assert!(!frame(vec![press(pos2(300., 20.))]));
        assert!(frame(vec![PointerMoved(pos2(320., 20.))]));
        // Wayland reports that the pointer left, and never the release.
        assert!(!frame(vec![PointerGone]));
        assert!(!ctx.input(|i| i.pointer.any_down() || i.pointer.has_pointer()));
    }
}
