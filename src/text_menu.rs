//! Text commands shared between source files and previews.
use crate::theme::{BORDER, DIM, FG, POPUP, SELECTION, label};
use crate::{keys, links, lsp::Target};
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
    OpenLink,
    CopyLink,
    OpenFile,
    ShowFolder,
}

impl Action {
    fn item(self, ui: &mut Ui) -> bool {
        let (title, key) = match self {
            Self::Copy => ("Copy", Some(keys::COPY)),
            Self::Cut => ("Cut", Some(keys::CUT)),
            Self::Paste => ("Paste", Some(keys::PASTE)),
            Self::CopyHunk => ("Copy hunk as patch", None),
            Self::CopyLine => ("Copy line", Some(keys::COPY)),
            Self::Explore => ("Inspect JSON field", Some(keys::DEFINITION)),
            Self::Origin => ("Show line origin", Some(keys::ORIGIN)),
            Self::Permalink => ("Copy permanent link", None),
            Self::CopyLocation => ("Copy path and line", Some(keys::COPY_LOCATION)),
            Self::CopyFragment => ("Copy fragment", None),
            Self::SelectAll => ("Select all", Some(keys::SELECT_ALL)),
            Self::Find => ("Find selection", Some(keys::FIND)),
            Self::Navigate(Target::References) => ("Find uses", Some(keys::REFERENCES)),
            Self::OpenLink => ("Open link", None),
            Self::CopyLink => ("Copy link", None),
            Self::OpenFile => ("Open file", None),
            Self::ShowFolder => ("Show folder", None),
            Self::Navigate(Target::Definition) => ("Go to definition", Some(keys::DEFINITION)),
        };
        let mut button = Button::new(label(title, FG)).min_size(vec2(0., 26.));
        let mut pressed = false;
        if let Some(shortcut) = key {
            pressed = ui.input(|input| keys::pressed(input, shortcut));
            let hint = ui.ctx().format_shortcut(&shortcut);
            button = button.right_text(label(hint, DIM));
        }
        ui.add(button).clicked()
            || pressed
            || ui.input(|input| match self {
                Self::Copy | Self::CopyLine => input.events.contains(&Event::Copy),
                Self::Cut => input.events.contains(&Event::Cut),
                Self::Paste => input.events.iter().any(|e| matches!(e, Event::Paste(_))),
                _ => false,
            })
    }
}

/// What can be done with a link in any text.
pub fn link(target: Option<&links::Target>) -> [Option<Action>; 2] {
    let copy = matches!(target, Some(links::Target::Url(_))).then_some(Action::CopyLink);
    let open = target.map(|target| match target {
        links::Target::Url(_) => Action::OpenLink,
        links::Target::File(_) => Action::OpenFile,
        links::Target::Folder(_) => Action::ShowFolder,
    });
    [open, copy]
}

pub fn select_all(input: &InputState) -> bool {
    keys::pressed(input, keys::SELECT_ALL)
}

pub fn show(response: &Response, groups: &[&[Option<Action>]]) -> Option<Action> {
    let frame = Frame::popup(&response.ctx.global_style())
        .fill(POPUP)
        .stroke(Stroke::new(1., BORDER))
        .inner_margin(4)
        .corner_radius(8);
    let mut action = None;
    Popup::context_menu(response).frame(frame).show(|ui| {
        ui.set_width(if groups.len() == 1 { 158. } else { 228. });
        ui.spacing_mut().item_spacing.y = 1.;
        ui.spacing_mut().button_padding = vec2(9., 3.);
        ui.visuals_mut().widgets.hovered.weak_bg_fill = SELECTION;
        let mut separate = false;
        for group in groups {
            if group.iter().all(Option::is_none) {
                continue;
            }
            if separate {
                ui.add(Separator::default().spacing(7.));
            }
            for &item in group.iter().flatten() {
                if item.item(ui) {
                    action = Some(item);
                }
            }
            separate = true;
        }
        if action.is_some() {
            ui.close();
        }
    });
    action
}
