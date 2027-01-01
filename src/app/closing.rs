//! Closing the window waits for what is being written.
use super::*;
use list::picker_modal;

impl App {
    /// Whether a question or note lies over everything else.
    pub(super) fn covered(&self) -> bool {
        self.closing.is_some() || self.transfer.modal()
    }

    fn unfinished(&self, ctx: &Context) -> Option<String> {
        if self.transfer.unsaved() {
            let save = self.transfer.saving();
            let name = save.as_ref().map_or("a file", |save| &save.name);
            return Some(format!("Saving {name}"));
        }
        // While the window is hidden, nobody hears how it went. Leaving waits
        // for Git in any case.
        let visible = ctx.input(|i| i.viewport().visible()) != Some(false);
        if self.picker.destination.applying && visible {
            return Some("Checking out files".into());
        }
        (self.jobs.keeping_marks()).then(|| "Saving review marks".into())
    }

    /// Runs while the window is hidden as well.
    pub(super) fn wait_to_close(&mut self, ctx: &Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.unfinished(ctx).is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.closing.get_or_insert_with(Instant::now);
            }
        } else if self.closing.is_some() {
            self.transfer.receive(ctx);
            let checkout = self.dialog == Some(Dialog::Checkout);
            let failed = self.transfer.failed() || checkout && !self.picker.error.is_empty();
            if self.unfinished(ctx).is_none() {
                if failed {
                    // The reader should see why.
                    self.closing = None;
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if self.closing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    pub(super) fn closing_note(&mut self, ctx: &Context) {
        let slow = self.closing.is_some_and(|since| overdue(ctx, since, 250));
        let Some(task) = self.unfinished(ctx).filter(|_| slow) else {
            return;
        };
        let (mut stay, mut stop) = (false, false);
        let modal = picker_modal(Id::unique("closing")).show(ctx, |ui| {
            ui.set_width(picker_width(ctx, 410.));
            ui.add(Label::new(RichText::new(task).size(17.).strong()).truncate());
            ui.add_space(6.);
            let save = self.transfer.saving();
            if let Some((save, size)) = save.as_ref().and_then(|s| Some((s, s.size?))) {
                let share = save.done() as f32 / size.max(1) as f32;
                let text = format!("{} of {}", size_label(save.done()), size_label(size));
                ui.add(ProgressBar::new(share).text(text));
            } else {
                ui.horizontal(|ui| {
                    spinner(ui, 18.);
                    if let Some(save) = &save {
                        ui.label(size_label(save.done()));
                    }
                });
            }
            ui.add_space(4.);
            ui.label(label("Tercet closes when this is done", DIM));
            ui.add_space(8.);
            ui.horizontal(|ui| {
                stay = button(ui, "Keep open", false).clicked();
                stop =
                    self.transfer.saves() && button(ui, "Stop saving and close", false).clicked();
            });
        });
        if stop {
            self.transfer.stop_saving();
        } else if stay || modal.should_close() {
            self.closing = None;
        }
    }
}
