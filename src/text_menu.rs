//! How right-click menus look and answer to keys, and the commands that source
//! files and previews share.
use crate::theme::{BORDER, DIM, FG, POPUP, SELECTION, label, measure};
use crate::{desktop::Desktop, keys, links, lsp::Target};
use eframe::egui::*;
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    CopyLine,
    Revert,
    /// What bytes in a hex view lead to, and whether the first counts most.
    Byte(u64, bool),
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

impl From<Action> for Item<Action> {
    fn from(action: Action) -> Self {
        let (title, key) = match action {
            Action::Byte(at, big) => {
                let order = if big { "big endian" } else { "little endian" };
                return Self::new(format!("Go to 0x{at:X} ({order})"), None, action);
            }
            Action::Copy => ("Copy", Some(keys::COPY)),
            Action::Cut => ("Cut", Some(keys::CUT)),
            Action::Paste => ("Paste", Some(keys::PASTE)),
            Action::Revert => ("Revert this change", None),
            Action::CopyLine => ("Copy line", Some(keys::COPY)),
            Action::Explore => ("Inspect JSON field", Some(keys::DEFINITION)),
            Action::Origin => ("Show line origin", Some(keys::ORIGIN)),
            Action::Permalink => ("Copy permanent link", None),
            Action::CopyLocation => ("Copy path and line", Some(keys::COPY_LOCATION)),
            Action::CopyFragment => ("Copy fragment", None),
            Action::SelectAll => ("Select all", Some(keys::SELECT_ALL)),
            Action::Find => ("Find selection", Some(keys::FIND)),
            Action::Navigate(Target::References) => ("Find uses", Some(keys::REFERENCES)),
            Action::OpenLink => ("Open link", None),
            Action::CopyLink => ("Copy link", None),
            Action::OpenFile => ("Open file", None),
            Action::ShowFolder => ("Show folder", None),
            Action::Navigate(Target::Definition) => ("Go to definition", Some(keys::DEFINITION)),
        };
        Item::new(title, key, action)
    }
}

/// What can be done with one version of what is on screen outside of Tercet.
#[derive(Clone, Copy)]
pub enum FileAction {
    Save,
    OnDisk(Desktop),
}

/// An entry of a menu. Its key works while the menu is open.
#[derive(Clone)]
pub struct Item<A> {
    title: Cow<'static, str>,
    key: Option<KeyboardShortcut>,
    action: A,
}

impl<A> Item<A> {
    pub fn new(
        title: impl Into<Cow<'static, str>>,
        key: Option<KeyboardShortcut>,
        action: A,
    ) -> Self {
        Self {
            title: title.into(),
            key,
            action,
        }
    }

    pub fn map<B>(self, action: impl FnOnce(A) -> B) -> Item<B> {
        Item::new(self.title, self.key, action(self.action))
    }

    /// For the tooltip of a button that does the same.
    pub fn help(&self, ui: &Ui) -> String {
        let text = format!("{}   {}", self.title, self.hint(ui));
        text.trim_end().into()
    }

    fn hint(&self, ui: &Ui) -> String {
        let key = self.key.map(|key| ui.ctx().format_shortcut(&key));
        key.unwrap_or_default()
    }

    fn width(&self, ui: &Ui) -> f32 {
        let hint = self.hint(ui);
        let gap = if hint.is_empty() { 18. } else { 42. };
        measure(ui, &self.title) + measure(ui, &hint) + gap
    }

    fn show(&self, ui: &mut Ui) -> bool {
        let title = label(&*self.title, FG);
        let mut button = Button::new(title).min_size(vec2(0., 26.)).truncate();
        if self.key.is_some() {
            button = button.right_text(label(self.hint(ui), DIM));
        }
        ui.add(button).clicked() || self.key.is_some_and(|key| pressed(ui, key))
    }
}

fn pressed(ui: &Ui, key: KeyboardShortcut) -> bool {
    // These press the item that the arrow keys went to.
    let presses = !key.modifiers.any() && matches!(key.logical_key, Key::Enter | Key::Space);
    if presses && ui.memory(|m| m.focused().is_some()) {
        return false;
    }
    // What is behind the menu must not act on it as well.
    ui.input_mut(|input| {
        keys::consume(input, key)
            || input.events.iter().any(|event| match event {
                Event::Copy => key == keys::COPY,
                Event::Cut => key == keys::CUT,
                Event::Paste(_) => key == keys::PASTE,
                _ => false,
            })
    })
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

/// Where the menu of this was opened, as long as it is open. The pointer moves
/// on over the menu.
pub fn opened(response: &Response) -> Option<Pos2> {
    if response.secondary_clicked() {
        response.interact_pointer_pos()
    } else if response.context_menu_opened() {
        Popup::position_of_id(&response.ctx, Popup::default_response_id(response))
    } else {
        None
    }
}

pub fn show<A: Copy, I: Clone + Into<Item<A>>>(
    response: &Response,
    groups: &[&[Option<I>]],
) -> Option<A> {
    if groups.iter().copied().flatten().all(Option::is_none) {
        return None;
    }
    let frame = Frame::popup(&response.ctx.global_style())
        .fill(POPUP)
        .stroke(Stroke::new(1., BORDER))
        .inner_margin(4)
        .corner_radius(8);
    let mut action = None;
    Popup::context_menu(response).frame(frame).show(|ui| {
        let items = |group: &&[Option<I>]| -> Vec<Item<A>> {
            group.iter().flatten().cloned().map(Into::into).collect()
        };
        let groups: Vec<_> = groups.iter().map(items).filter(|g| !g.is_empty()).collect();
        let least = if groups.len() > 1 { 228. } else { 158. };
        let widths = groups.iter().flatten().map(|item| item.width(ui));
        ui.set_width(widths.fold(least, f32::max).min(360.).ceil());
        ui.spacing_mut().item_spacing.y = 1.;
        ui.spacing_mut().button_padding = vec2(9., 3.);
        ui.visuals_mut().widgets.hovered.weak_bg_fill = SELECTION;
        for (i, group) in groups.iter().enumerate() {
            if i > 0 {
                ui.add(Separator::default().spacing(7.));
            }
            for item in group {
                if item.show(ui) {
                    action = Some(item.action);
                }
            }
        }
        if action.is_some() {
            ui.close();
        }
    });
    action
}
