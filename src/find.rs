//! What to find, the bar that asks for it and the rules every viewer follows.
//! Each viewer owns its running search and the matches.
mod finder;
mod hex;
mod text;
pub use finder::{Finder, Found, scan};
pub use hex::seed;
pub use text::Place;

use crate::{
    icons::{Icon, Icons},
    keys,
    theme::{DIM, MINUS, PANEL, label, measure},
};
use eframe::egui::*;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Pattern {
    pub query: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
}

impl Pattern {
    fn expression(&self) -> String {
        let pattern = if self.regex {
            self.query.clone()
        } else {
            regex::escape(&self.query)
        };
        if self.word {
            crate::search::whole_word(&pattern)
        } else {
            pattern
        }
    }

    pub fn compile(&self) -> Result<regex::Regex, String> {
        RegexBuilder::new(&self.expression())
            .case_insensitive(!self.case)
            .build()
            .map_err(|e| {
                // On its own, it has nothing around it to blame.
                let own = self.regex.then(|| regex::Regex::new(&self.query).err());
                fault(&own.flatten().unwrap_or(e))
            })
    }
}

/// What is wrong with an expression, and from where on. The report marks that
/// on a line below the pattern.
pub fn fault(error: &regex::Error) -> String {
    let report = error.to_string();
    let reason = report.rsplit("error: ").next().unwrap_or(&report);
    let (first, rest) = reason.split_at(reason.chars().next().map_or(0, char::len_utf8));
    let reason = first.to_uppercase() + rest;
    let lines: Vec<_> = report.lines().collect();
    let marked = lines.windows(2).find_map(|pair| {
        let marks = pair[1].trim_end();
        let only = marks.ends_with('^') && marks.trim_start_matches([' ', '^']).is_empty();
        let at = marks.find('^').filter(|_| only)?;
        Some(pair[0].chars().skip(at).collect::<String>())
    });
    match marked {
        Some(text) if !text.is_empty() => format!("{reason} · {text}"),
        _ => reason,
    }
}

#[derive(Default, PartialEq)]
enum History {
    #[default]
    Initial,
    InFile,
    FromResults,
}

/// What the reader asked for while the matches were not known yet.
#[derive(Default, Clone, Copy, PartialEq)]
struct Asked {
    /// Go to the first match from where the reader is.
    jump: bool,
    /// Then this many matches on, or back.
    steps: isize,
}

/// The match the reader is on.
#[derive(Default)]
struct Cursor {
    index: Option<usize>,
    /// The reader isn't there yet, so the next step leads there and not past it.
    ahead: bool,
}

impl Cursor {
    /// Which of the matches to go to.
    fn go<H>(&mut self, asked: Asked, found: &Found<H>, count: usize) -> Option<usize> {
        let at = self.index.unwrap_or_else(|| {
            self.ahead = found.ahead && !asked.jump;
            found.first
        });
        let mut steps = asked.steps;
        if steps != 0 && std::mem::take(&mut self.ahead) && steps > 0 {
            steps -= 1;
        }
        let index = (at as isize + steps).rem_euclid(count.max(1) as isize) as usize;
        self.index = Some(index);
        (count > 0 && asked != Asked::default()).then_some(index)
    }
}

#[derive(Default)]
pub struct Find {
    history: History,
    pattern: Pattern,
    pub open: bool,
    focus: bool,
    /// A viewer with its own finder has yet to search again.
    dirty: bool,
    asked: Asked,
    /// The viewer went to a match since the last frame.
    moved: bool,
    text: text::Finder,
}

impl Find {
    /// `from` is where the reader is, if that isn't up to the viewer.
    pub fn show(&mut self, seed: Option<String>, from: Option<Place>) {
        self.focus = true;
        if self.open && seed.is_none() && from.is_none() {
            return;
        }
        if let Some(seed) = seed {
            self.pattern.query = seed;
            self.pattern.regex = false;
        }
        self.open = true;
        self.history = History::Initial;
        self.search(from);
    }

    pub fn follow_result(&mut self, query: &str, options: &crate::search::Options, from: Place) {
        self.show(Some(query.to_owned()), Some(from));
        self.history = History::FromResults;
        self.pattern.case = options.case;
        self.pattern.word = options.word;
        self.pattern.regex = options.kind == crate::search::Kind::Regex;
    }

    /// Only the first move away earns a Back entry. A failed search, a
    /// selection finding itself, or a refresh hasn't moved the reader.
    pub fn first_move(&mut self, moved: bool) -> bool {
        let first = std::mem::take(&mut self.moved) && moved && self.history == History::Initial;
        if first {
            self.history = History::InFile;
        }
        first
    }

    pub fn close(&mut self) {
        self.history = History::Initial;
        self.open = false;
        self.invalidate();
    }

    /// Keep the matches for F3.
    pub fn hide(&mut self) {
        self.open = false;
        self.asked = Asked::default();
        self.moved = false;
        self.text.stay();
    }

    pub fn open_pattern(&self) -> Option<&Pattern> {
        (self.open && self.has_query()).then_some(&self.pattern)
    }

    pub fn has_query(&self) -> bool {
        !self.pattern.query.is_empty()
    }

    pub fn step(&mut self, back: bool) {
        self.open = true;
        if self.has_query() {
            self.asked.steps += if back { -1 } else { 1 };
        }
    }

    /// Search something else, and go to the first match there.
    pub fn invalidate(&mut self) {
        self.search(None);
    }

    fn search(&mut self, from: Option<Place>) {
        self.refresh();
        self.text.from = from;
        self.asked = Asked {
            jump: self.open,
            steps: 0,
        };
    }

    /// Search the new contents without moving the reader.
    pub fn refresh(&mut self) {
        self.dirty = true;
        self.moved = false;
        self.text = Default::default();
    }

    /// Where the query is on screen.
    pub fn field_rect(&self, ctx: &Context) -> Option<Rect> {
        let field = self.open.then(|| ctx.read_response(field()))?;
        field.map(|field| field.rect)
    }

    /// The options apply to every viewer, and so does the query.
    fn field(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        hint: &'static str,
        position: Option<(usize, usize)>,
    ) -> Option<Input> {
        if !self.open {
            return None;
        }
        let mut close = false;
        // Below the text, which then stays where it is.
        let bar = Panel::bottom("find")
            .exact_size(37.)
            .frame(Frame::new().fill(PANEL));
        let input = bar.show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(10.);
                // Reserve enough room for both numbers even when stepping backwards.
                let count = position.map_or(0, |(_, count)| count);
                let counter = measure(ui, &format!("{count} of {count}")) + 4.;
                // Without room for the switches, only those that are on show.
                // Their keys always work.
                let roomy = ui.available_width() > 380.;
                let button = if ui.available_width() < 660. {
                    ui.spacing_mut().button_padding.x = 5.;
                    28.
                } else {
                    34.
                };
                ui.spacing_mut().item_spacing.x = 3.;
                let p = &self.pattern;
                let shown = [p.case, p.word, p.regex].map(|on| on || roomy);
                let buttons = 3 + shown.iter().filter(|shown| **shown).count();
                let controls = buttons as f32 * (button + ui.spacing().item_spacing.x)
                    + 2. * ui.spacing().item_spacing.x;
                let room = ui.available_width() - controls;
                let counter = if room < counter + 60. {
                    0.
                } else {
                    counter.max((room - 60.).min(100.))
                };
                let width = (room - counter).min(360.);
                let edit = TextEdit::singleline(&mut self.pattern.query)
                    .id(field())
                    .desired_width(width)
                    .hint_text(hint)
                    .return_key(None)
                    .margin(Margin::symmetric(8, 5));
                let focus = std::mem::take(&mut self.focus);
                let res = crate::theme::search_field(ui, edit, focus);
                let mut changed = res.changed();
                let toggles = [
                    (&mut self.pattern.case, Toggle::CASE),
                    (&mut self.pattern.word, Toggle::WORD),
                    (&mut self.pattern.regex, Toggle::REGEX),
                ];
                for ((on, toggle), shown) in toggles.into_iter().zip(shown) {
                    let mut switched = res.has_focus() && toggle.typed(ui, on);
                    switched |= shown && toggle.show(ui, icons, on);
                    if switched {
                        changed = true;
                        res.request_focus();
                    }
                }
                let (_, counter) = ui.allocate_space(vec2(counter, 27.));
                let mut step = ui.input(keys::find_step).filter(|_| res.has_focus());
                for (icon, back, tip) in [
                    (
                        Icon::ChevronUp,
                        true,
                        "Previous match   Shift+Enter or Shift+F3",
                    ),
                    (Icon::ChevronDown, false, "Next match   Enter or F3"),
                ] {
                    if icons
                        .button(ui, icon, "", false)
                        .on_hover_text(tip)
                        .clicked()
                    {
                        step = Some(back);
                    }
                }
                if step.is_some() {
                    res.request_focus();
                    ui.ctx().request_repaint();
                }
                close = icons
                    .button(ui, Icon::X, "", false)
                    .on_hover_text("Close   Esc")
                    .clicked();
                Input {
                    counter,
                    changed,
                    step,
                }
            })
        });
        let input = input.inner.inner;
        if close {
            self.hide();
            return None;
        }
        if input.changed {
            if self.history == History::FromResults {
                self.history = History::Initial;
            }
            // Every keystroke starts again from the same place.
            self.search(self.text.from);
        }
        Some(input)
    }
}

/// A switch beside what to find, with a key that works while typing.
pub struct Toggle {
    icon: Icon,
    name: &'static str,
    key: KeyboardShortcut,
}

impl Toggle {
    pub const CASE: Self = Self::new(Icon::CaseSensitive, "Match case", keys::MATCH_CASE);
    pub const WORD: Self = Self::new(Icon::WholeWord, "Match whole words", keys::WHOLE_WORD);
    pub const REGEX: Self = Self::new(Icon::Regex, "Regular expression", keys::REGEX);

    const fn new(icon: Icon, name: &'static str, key: KeyboardShortcut) -> Self {
        Self { icon, name, key }
    }

    /// Returns whether it was switched.
    pub fn show(&self, ui: &mut Ui, icons: &Icons, on: &mut bool) -> bool {
        let key = ui.ctx().format_shortcut(&self.key);
        let clicked = icons
            .button(ui, self.icon, "", *on)
            .on_hover_text(format!("{}   {key}", self.name))
            .clicked();
        *on ^= clicked;
        clicked
    }

    /// The same with its key.
    pub fn typed(&self, ui: &Ui, on: &mut bool) -> bool {
        let typed = ui.input_mut(|i| keys::consume(i, self.key));
        *on ^= typed;
        typed
    }
}

fn field() -> Id {
    Id::unique("find")
}

pub fn typing(ctx: &Context) -> bool {
    ctx.memory(|m| m.has_focus(field()))
}

struct Input {
    changed: bool,
    step: Option<bool>,
    counter: Rect,
}

impl Input {
    // The match under the cursor and the count must refer to the same keystroke.
    fn status(
        &self,
        ui: &mut Ui,
        position: Option<(usize, usize)>,
        rest: Option<usize>,
        partly: Option<&str>,
        error: Option<&str>,
    ) {
        if self.counter.width() == 0. {
            return;
        }
        let status = match position {
            _ if error.is_some() => "Search failed".into(),
            None => "Searching…".into(),
            Some((_, 0)) if partly.is_some() => "Partly searched".into(),
            Some((_, 0)) => "No results".into(),
            Some((i, count)) => {
                let more = if partly.is_some() { "+" } else { "" };
                format!("{} of {}{more}", i + 1, count + rest.unwrap_or_default())
            }
        };
        let info = ui.place(
            self.counter,
            Label::new(label(status, if error.is_some() { MINUS } else { DIM })).truncate(),
        );
        let limit = rest.and_then(|rest| {
            let (_, count) = position?;
            Some(format!(
                "Steps through the first {count} matches. {rest} more are marked but not listed. A longer query finds fewer."
            ))
        });
        let more: Vec<_> = (error.or(partly).into_iter())
            .chain(limit.as_deref())
            .collect();
        if !more.is_empty() {
            info.on_hover_text(more.join("\n"));
        }
    }
}

#[test]
fn a_wrong_expression_is_named_without_the_report() {
    let pattern = Pattern {
        query: "a|(b".into(),
        word: true,
        regex: true,
        ..Default::default()
    };
    assert_eq!(pattern.compile().unwrap_err(), "Unclosed group · (b");
}
