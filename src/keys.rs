//! Application shortcuts require the exact modifiers. Extra Alt or Shift
//! can produce text or a different command on the same key.
use eframe::egui::{Context, Event, Id, InputState, Key, KeyboardShortcut, Modifiers};

// Keep arrows and Enter together when a filter or search hasn't returned
// yet. Editing the query or leaving the picker drops the pending input.
#[derive(Default)]
pub struct ListKeys {
    pub step: isize,
    pub enter: bool,
    pub reveal: bool,
}
impl ListKeys {
    pub fn cancel_open(&mut self, ctx: &Context) {
        self.enter = false;
        ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    }

    pub fn read(&mut self, waiting: bool, step: isize, enter: bool) -> Self {
        self.step += step;
        self.enter |= enter;
        if waiting {
            Self::default()
        } else {
            std::mem::take(self)
        }
    }
}

pub fn press(e: &Event) -> Option<(Key, Modifiers, bool)> {
    match *e {
        Event::Key {
            key,
            modifiers,
            pressed: true,
            repeat,
            ..
        } => Some((key, modifiers, repeat)),
        _ => None,
    }
}

pub fn presses(input: &InputState) -> impl Iterator<Item = (Key, Modifiers, bool)> + '_ {
    input.events.iter().filter_map(press)
}

/// Remember what is held when the mouse button goes down.
pub fn note_press(ctx: &Context, events: &[Event]) {
    use eframe::egui::PointerButton::Primary;
    for event in events {
        if let Event::PointerButton {
            button: Primary,
            pressed: true,
            modifiers,
            ..
        } = *event
        {
            ctx.data_mut(|d| d.insert_temp(Id::unique("press"), modifiers));
        }
    }
}

/// What a click counts with. Fingers leave the key and the button together, so
/// from the press until the release this is what was held at the press.
pub fn held(ctx: &Context) -> Modifiers {
    let press = ctx.data(|d| d.get_temp(Id::unique("press")));
    ctx.input(|i| {
        let clicking = i.pointer.primary_down() || i.pointer.primary_released();
        press.filter(|_| clicking).unwrap_or(i.modifiers)
    })
}

pub fn matches(event: &Event, shortcut: KeyboardShortcut) -> bool {
    press(event).is_some_and(|(key, m, _)| {
        key == shortcut.logical_key && m.matches_exact(shortcut.modifiers)
    })
}

pub fn pressed(input: &InputState, shortcut: KeyboardShortcut) -> bool {
    input.events.iter().any(|e| matches(e, shortcut))
}

// Holding Enter to open a result mustn't confirm the next dialog.
pub fn enter(input: &InputState) -> bool {
    presses(input).any(|(key, m, repeat)| key == Key::Enter && !m.any() && !repeat)
}

pub fn find_step(input: &InputState) -> Option<bool> {
    presses(input).find_map(|(key, m, _)| {
        (key == Key::Enter && !m.alt && !m.ctrl && !m.command).then_some(m.shift)
    })
}

pub fn consume(input: &mut InputState, shortcut: KeyboardShortcut) -> bool {
    let count = input.events.len();
    input.events.retain(|e| !matches(e, shortcut));
    count != input.events.len()
}

pub const PALETTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F1);
// These options take precedence over commands while typing what to find.
pub const MATCH_CASE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::C);
pub const WHOLE_WORD: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::W);
pub const REGEX: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::R);
pub const FIND_OPTIONS: [KeyboardShortcut; 3] = [MATCH_CASE, WHOLE_WORD, REGEX];
pub const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
pub const REDO: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
pub const COPY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
pub const CUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::X);
pub const PASTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::V);
pub const SELECT_ALL: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::A);
pub const SERVER: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::R);
pub const FILE_HISTORY: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::H);
pub const COMMITS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::G);
pub const DEFINITION: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F12);
pub const REFERENCES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F12);
pub const ORIGIN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::H);
pub const SYMBOLS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::O);
pub const LINE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
pub const COPY_LOCATION: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C);
pub const COMMANDS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::P);
pub const LOCATE: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::E);
pub const SIDEBAR: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);
pub const ADVANCE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter);
pub const ADVANCE_GROUP: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Enter);
pub const REVIEWED: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::M);
pub const NEXT_FILE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::PageDown);
pub const PREVIOUS_FILE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::PageUp);
pub const VIEWER: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::L);
pub const CONTEXT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::C);
pub const ROWS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::F);
pub const WRAP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::Z);
pub const TREE_FILTER: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::L);
// Command+Tab belongs to the macOS app switcher.
pub const PREVIOUS_PLACE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::CTRL, Key::Tab);
pub const REOPEN_PLACE: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::T);
pub const PLACES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
pub const FILES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::P);
pub const NEXT_MATCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F3);
pub const PREVIOUS_MATCH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F3);
pub const NEXT_RESULT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F4);
pub const PREVIOUS_RESULT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::SHIFT, Key::F4);
pub const SEARCH: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::F);
pub const FIND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
pub const WORKTREES: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
pub const REFRESH: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::R);
pub const TARGET: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::D);
pub const BASE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
pub const BACK: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowLeft);
pub const FORWARD: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowRight);
pub const SWITCH_VIEW: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::P);
pub const SPLIT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::S);
// F11 shows the desktop on macOS.
pub const FULL_SCREEN: KeyboardShortcut = if cfg!(target_os = "macos") {
    KeyboardShortcut::new(Modifiers::CTRL.plus(Modifiers::MAC_CMD), Key::F)
} else {
    KeyboardShortcut::new(Modifiers::NONE, Key::F11)
};
pub const NEXT_CHANGE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowDown);
pub const PREVIOUS_CHANGE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowUp);
/// Goes where the selection leads.
pub const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Enter);
pub const PLAY: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Space);
pub const MUTE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::M);
pub const ESCAPE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::Escape);
pub const BROWSER_BACK: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::BrowserBack);
pub const BROWSER_FORWARD: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::NONE, Key::BrowserForward);
