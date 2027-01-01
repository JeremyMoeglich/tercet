//! Asks for the password of an encrypted file in the place of its contents.
use super::*;

/// What the reader is typing. Egui would remember it for undo.
#[derive(Default)]
pub(in crate::app) struct Field {
    text: String,
    focused: bool,
}

impl Field {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Returns the password once it is complete.
    fn show(&mut self, ui: &mut Ui, active: bool) -> Option<String> {
        let id = Id::unique("password");
        let mut field = TextEdit::singleline(&mut self.text)
            .id(id)
            .password(true)
            .return_key(None)
            .hint_text("Password")
            .desired_width(240.)
            .margin(7)
            .show(ui);
        field.state.clear_undoer();
        field.state.store(ui.ctx(), id);
        // Whoever is typing somewhere else goes on there.
        if active && !self.focused && ui.memory(|m| m.focused().is_none()) {
            field.response.response.request_focus();
        }
        self.focused = true;
        let enter = active && ui.memory(|m| m.has_focus(id)) && ui.input(keys::enter);
        ui.add_space(6.);
        let open = ui
            .add_enabled_ui(!self.text.is_empty(), |ui| button(ui, "Open", true))
            .inner;
        ((open.clicked() || enter) && !self.text.is_empty()).then(|| std::mem::take(&mut self.text))
    }
}

impl App {
    pub(super) fn ask_password(&mut self, ui: &mut Ui, title: &str, note: RichText) {
        ui.label(RichText::new(title).size(18.));
        ui.label(note);
        ui.add_space(6.);
        let active = self.active();
        if let Some(password) = self.password.show(ui, active) {
            self.session.passwords.enter(password);
            self.load(None);
        }
    }
}
