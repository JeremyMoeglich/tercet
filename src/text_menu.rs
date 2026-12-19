//! Commands shared by the read-only text views.
use crate::theme::{BORDER, DIM, FG, POPUP, SELECTION, label};
use eframe::egui::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Copy,
    CopyLine,
    CopyLocation,
    Origin,
    CopyFragment,
    SelectAll,
    Find,
    Definition,
}

impl Action {
    fn item(self, ui: &mut Ui) -> bool {
        let (title, key) = match self {
            Self::Copy => ("Copy", Some(Key::C)),
            Self::CopyLine => ("Copy line", None),
            Self::Origin => ("Show line origin", None),
            Self::CopyLocation => ("Copy path and line", None),
            Self::CopyFragment => ("Copy fragment", None),
            Self::SelectAll => ("Select all", Some(Key::A)),
            Self::Find => ("Find selection", Some(Key::F)),
            Self::Definition => ("Go to definition", Some(Key::F12)),
        };
        let mut button = Button::new(label(title, FG)).min_size(vec2(0., 26.));
        if let Some(key) = key {
            let mods = if key == Key::F12 {
                Modifiers::NONE
            } else {
                Modifiers::COMMAND
            };
            let hint = ui.ctx().format_shortcut(&KeyboardShortcut::new(mods, key));
            button = button.right_text(label(hint, DIM));
        }
        ui.add(button).clicked()
    }
}

pub fn select_all(input: &InputState) -> bool {
    input.events.iter().any(|e| {
        matches!(e, Event::Key { key: Key::A, pressed: true, modifiers, .. } if modifiers.command)
    })
}

pub fn show(
    response: &Response,
    copy: Action,
    find: bool,
    definition: bool,
    location: bool,
    origin: bool,
) -> Option<Action> {
    let frame = Frame::popup(&response.ctx.global_style())
        .fill(POPUP)
        .stroke(Stroke::new(1., BORDER))
        .inner_margin(4)
        .corner_radius(8);
    let mut action = None;
    Popup::context_menu(response).frame(frame).show(|ui| {
        ui.set_width(if find || definition { 190. } else { 158. });
        ui.spacing_mut().item_spacing.y = 1.;
        ui.spacing_mut().button_padding = vec2(9., 3.);
        ui.visuals_mut().widgets.hovered.weak_bg_fill = SELECTION;
        for item in [copy, Action::SelectAll] {
            if item.item(ui) {
                action = Some(item);
            }
        }
        if location && Action::CopyLocation.item(ui) {
            action = Some(Action::CopyLocation);
        }
        if origin && Action::Origin.item(ui) {
            action = Some(Action::Origin);
        }
        if find || definition {
            ui.add(Separator::default().spacing(7.));
            if find && Action::Find.item(ui) {
                action = Some(Action::Find);
            }
            if definition && Action::Definition.item(ui) {
                action = Some(Action::Definition);
            }
        }
        if ui.input(select_all) {
            action = Some(Action::SelectAll);
        } else if copy == Action::Copy && ui.input(|i| i.events.contains(&Event::Copy)) {
            action = Some(Action::Copy);
        } else if definition && ui.input(|i| i.key_pressed(Key::F12)) {
            action = Some(Action::Definition);
        }
        if action.is_some() {
            ui.close();
        }
    });
    action
}
