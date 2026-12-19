//! Text commands shared between source files and previews.
use crate::lsp::Target;
use crate::theme::{BORDER, DIM, FG, POPUP, SELECTION, label};
use eframe::egui::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    CopyLine,
    CopyHunk,
    CopyLocation,
    Permalink,
    Origin,
    Explore,
    CopyFragment,
    SelectAll,
    Find,
    Navigate(Target),
}

impl Action {
    fn item(self, ui: &mut Ui) -> bool {
        let (title, key) = match self {
            Self::Copy => ("Copy", Some(Key::C)),
            Self::Cut => ("Cut", Some(Key::X)),
            Self::Paste => ("Paste", Some(Key::V)),
            Self::CopyHunk => ("Copy hunk as patch", None),
            Self::CopyLine => ("Copy line", None),
            Self::Explore => ("Inspect JSON field", Some(Key::F12)),
            Self::Origin => ("Show line origin", None),
            Self::Permalink => ("Copy permanent link", None),
            Self::CopyLocation => ("Copy path and line", None),
            Self::CopyFragment => ("Copy fragment", None),
            Self::SelectAll => ("Select all", Some(Key::A)),
            Self::Find => ("Find selection", Some(Key::F)),
            Self::Navigate(Target::References) => ("Find references", Some(Key::F12)),
            Self::Navigate(Target::Definition) => ("Go to definition", Some(Key::F12)),
        };
        let mut button = Button::new(label(title, FG)).min_size(vec2(0., 26.));
        if let Some(key) = key {
            let mods = if self == Self::Navigate(Target::References) {
                Modifiers::SHIFT
            } else if key == Key::F12 {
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

pub fn navigation(input: &InputState) -> Option<Target> {
    input.events.iter().find_map(|e| match e {
        Event::Key {
            key: Key::F12,
            pressed: true,
            modifiers,
            ..
        } => Some(if modifiers.shift {
            Target::References
        } else {
            Target::Definition
        }),
        _ => None,
    })
}

pub fn select_all(input: &InputState) -> bool {
    input.events.iter().any(|e| {
        matches!(e, Event::Key { key: Key::A, pressed: true, modifiers, .. } if modifiers.command)
    })
}

pub fn show(response: &Response, copy: Action, extras: &[Option<Action>]) -> Option<Action> {
    let frame = Frame::popup(&response.ctx.global_style())
        .fill(POPUP)
        .stroke(Stroke::new(1., BORDER))
        .inner_margin(4)
        .corner_radius(8);
    let mut action = None;
    Popup::context_menu(response).frame(frame).show(|ui| {
        ui.set_width(if extras.is_empty() { 158. } else { 190. });
        ui.spacing_mut().item_spacing.y = 1.;
        ui.spacing_mut().button_padding = vec2(9., 3.);
        ui.visuals_mut().widgets.hovered.weak_bg_fill = SELECTION;
        let mut separate = true;
        for item in [copy, Action::SelectAll]
            .into_iter()
            .chain(extras.iter().flatten().copied())
        {
            if separate && matches!(item, Action::Find | Action::Navigate(_)) {
                ui.add(Separator::default().spacing(7.));
                separate = false;
            }
            if item.item(ui) {
                action = Some(item);
            }
        }
        if ui.input(select_all) {
            action = Some(Action::SelectAll);
        } else if copy == Action::Copy && ui.input(|i| i.events.contains(&Event::Copy)) {
            action = Some(Action::Copy);
        } else if let Some(target) = ui.input(navigation)
            && extras.contains(&Some(Action::Navigate(target)))
        {
            action = Some(Action::Navigate(target));
        }
        if action.is_some() {
            ui.close();
        }
    });
    action
}
