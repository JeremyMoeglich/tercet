//! A picture or video on the whole screen. Its controls lie over it, so it stays
//! where it is when they go away.
use super::*;
use crate::view::images::CONTROLS;
use commands::Action;

/// How long the controls stay after the last sign of the reader.
const PATIENCE: f64 = 2.;

pub(super) struct Fullscreen {
    // The window was like this before and stays so afterwards.
    already: bool,
    // The desktop has followed. From then on, it can also end it.
    entered: bool,
    // When a key was last pressed.
    used: f64,
}

impl App {
    pub(super) fn toggle_fullscreen(&mut self, ctx: &Context) {
        if self.fullscreen.is_some() {
            self.leave_fullscreen(ctx);
            return;
        }
        let already = ctx.input(|i| i.viewport().fullscreen == Some(true));
        if !already {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        self.fullscreen = Some(Fullscreen {
            already,
            entered: already,
            used: ctx.input(|i| i.time),
        });
    }

    pub(super) fn leave_fullscreen(&mut self, ctx: &Context) {
        if let Some(full) = self.fullscreen.take()
            && !full.already
        {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
        }
    }

    /// Another picture can take the place of this one, but nothing else can.
    pub(super) fn follow_fullscreen(&mut self, ctx: &Context) {
        let Some(full) = &mut self.fullscreen else {
            return;
        };
        let (there, time, key) = ctx.input(|i| {
            let there = i.viewport().fullscreen == Some(true);
            (there, i.time, keys::presses(i).next().is_some())
        });
        if key {
            full.used = time;
        }
        let ended = full.entered && !there;
        full.entered |= there;
        let r = &self.session;
        let loading = r.doc.is_none() && r.current.is_some();
        if ended || !loading && !r.fills_screen() {
            self.leave_fullscreen(ctx);
        }
    }

    pub(super) fn draw_fullscreen(&mut self, ui: &mut Ui) {
        let Some((full, hit)) = self.fullscreen.as_ref().zip(self.session.current.clone()) else {
            return;
        };
        let ctx = ui.ctx().clone();
        if !matches!(self.session.doc, Some(Document::Images(_))) {
            if self.loading_slowly(&ctx) {
                let middle = Rect::from_center_size(ui.max_rect().center(), Vec2::splat(18.));
                paint_spinner(ui, middle);
            }
            return;
        }
        let area = ui.max_rect();
        let (bar, _) = area.split_top_bottom_at_y(area.top() + CONTROLS);
        let (idle, held) = ctx.input(|i| {
            let still = f64::from(i.pointer.time_since_last_movement());
            let there = i.pointer.hover_pos().is_some_and(|at| bar.contains(at));
            (
                (i.time - full.used).min(still),
                i.pointer.any_down() || there,
            )
        });
        let recent = idle < PATIENCE;
        if recent {
            ctx.request_repaint_after(Duration::from_secs_f64(PATIENCE - idle));
        }
        let shown = recent || held || self.dialog.is_some() || Popup::is_any_open(&ctx);
        let opacity = ctx.animate_bool_with_time(Id::unique("picture-controls"), shown, 0.15);
        self.draw_picture(ui, &hit, Some(opacity));
        if !shown {
            ctx.set_cursor_icon(CursorIcon::None);
        }
    }

    /// Whether an action shows something around the file. Full screen has no
    /// room for that.
    pub(super) fn needs_window(action: Action) -> bool {
        use Action::*;
        matches!(
            action,
            Filter
                | Sidebar
                | Locate
                | List(_)
                | Sort(_)
                | Fold(_)
                | Unreviewed
                | Open(Dialog::Places | Dialog::Viewer | Dialog::Revisions(_))
        )
    }
}

impl Session {
    /// Sound has nothing to show there.
    pub(super) fn fills_screen(&self) -> bool {
        matches!(&self.doc, Some(Document::Images(pics)) if pics.format() != Format::Audio)
    }
}
