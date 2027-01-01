//! How much code of a project may do, for each folder around it. Nothing here
//! opens by itself or asks. A button shows the level, and its menu changes it.
use super::*;
use crate::levels::{Change, Level, State};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Levels {
    // What was asked about last, and the answer.
    project: PathBuf,
    state: Option<Result<State, String>>,
    // For the next frame.
    opening: Option<PathBuf>,
    // A folder from the file list, for as long as the menu is open.
    chosen: Option<PathBuf>,
}

impl Levels {
    /// Show the menu for this folder.
    pub fn open(&mut self, folder: PathBuf) {
        self.opening = Some(folder);
    }

    pub fn received(&mut self, project: &Path, state: Result<State, String>) {
        if self.project == project {
            self.state = Some(state);
        }
    }
}

fn icon(level: Level) -> Icon {
    match level {
        Level::Safe => Icon::ShieldCheck,
        Level::Sandboxed => Icon::Shield,
        Level::Host => Icon::ShieldOff,
    }
}

fn short(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

impl App {
    /// The folder of the project that the open file is in, if it is on disk.
    pub(super) fn project(&self) -> Option<PathBuf> {
        let root = self.session.location.root()?;
        let file = self.session.current.as_ref();
        let file = file
            .map(|hit| hit.relative().into_owned())
            .unwrap_or_default();
        if crate::host::away(root) {
            return Some(root.to_owned());
        }
        Some(crate::levels::project(root, &file))
    }

    pub(super) fn levels_button(&mut self, ui: &mut Ui) {
        let Some(project) = self.project() else {
            return;
        };
        if let Some(folder) = self.levels.opening.take() {
            self.levels.chosen = Some(folder);
        }
        let about = self.levels.chosen.clone().unwrap_or(project);
        let levels = &mut self.levels;
        if levels.project != about {
            levels.state = None;
            levels.project.clone_from(&about);
            self.jobs.levels(about.clone(), None);
        }
        let level = match &levels.state {
            Some(Ok(state)) => state.level,
            _ => Level::Safe,
        };
        let button = self
            .icons
            .button(ui, icon(level), "", false)
            .on_hover_ui(|ui| {
                ui.label(format!(
                    "{}  ·  What the project’s code may do",
                    level.name()
                ));
                ui.weak(level.about());
            });
        let id = Popup::default_response_id(&button);
        let chosen = self.levels.chosen.is_some();
        if chosen && !self.levels_shown {
            Popup::open_id(ui.ctx(), id);
        }
        let change = menu_at(&button, 430., |ui| self.levels.menu(ui)).flatten();
        let shown = Popup::is_id_open(ui.ctx(), id);
        if shown && !self.levels_shown {
            // Another window can have changed it.
            self.jobs.levels(about.clone(), None);
        }
        self.levels_shown = shown;
        if !self.levels_shown {
            self.levels.chosen = None;
        }
        if let Some(change) = change {
            self.jobs.levels(about, Some(change));
        }
    }
}

const COLUMN: f32 = 78.;

impl Levels {
    fn menu(&self, ui: &mut Ui) -> Option<Change> {
        let state = match &self.state {
            Some(Ok(state)) => state,
            Some(Err(error)) => {
                ui.label(label(error, MINUS));
                return None;
            }
            None => {
                spinner(ui, 18.);
                return None;
            }
        };
        let mut change = None;
        ui.spacing_mut().item_spacing = vec2(0., 2.);
        ui.add_space(4.);
        ui.horizontal(|ui| {
            let width = ui.available_width() - 3. * COLUMN;
            ui.allocate_ui_with_layout(
                vec2(width, 22.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(width);
                    ui.add_space(8.);
                    ui.label(label("What code in a folder may do", DIM));
                },
            );
            for level in Level::ALL {
                let size = vec2(COLUMN, 22.);
                ui.add_sized(size, Label::new(label(level.name(), DIM)))
                    .on_hover_text(level.about());
            }
        });
        let missing = state.unavailable.is_some();
        // What a folder without a level gets from around it.
        let mut around = state.default;
        if let Some(level) = row(ui, "Everywhere else", Some(around), around, missing) {
            change = Some(Change::Default(level));
        }
        for (folder, own) in &state.folders {
            let name = short(folder, state.home.as_deref());
            around = own.unwrap_or(around);
            if let Some(level) = row(ui, &name, *own, around, missing) {
                // Choosing it again leaves it to the folders around.
                let level = (*own != Some(level)).then_some(level);
                change = Some(Change::Folder(folder.clone(), level));
            }
        }
        ui.add(Separator::default().spacing(11.));
        ui.spacing_mut().item_spacing.y = 5.;
        let mut note = |text: String, color| {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.);
                ui.label(label(text, color));
            });
        };
        note(
            format!("{}. {}", state.level.name(), state.level.about()),
            FG,
        );
        if let Some(folder) = &state.stricter {
            let name = short(folder, state.home.as_deref());
            let text =
                format!("{name} in it allows no more, and a language server reads both at once.");
            note(text, DIM);
        }
        if let Some(reason) = &state.unavailable {
            note(format!("There is no sandbox here. {reason}"), DIM);
        }
        if let Some((folder, size)) = &state.files {
            let (size, name) = (size_label(*size), short(folder, state.home.as_deref()));
            note(
                format!("Sandboxes have {size} in {name} until they end."),
                DIM,
            );
        }
        ui.add_space(4.);
        change
    }
}

fn row(
    ui: &mut Ui,
    name: &str,
    own: Option<Level>,
    applies: Level,
    missing: bool,
) -> Option<Level> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        let width = ui.available_width() - 3. * COLUMN;
        ui.allocate_ui_with_layout(
            vec2(width, 28.),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(width);
                ui.add_space(8.);
                ui.add(Label::new(fit(ui, name, width - 12.)))
                    .on_hover_text(name);
            },
        );
        for level in Level::ALL {
            let enabled = level != Level::Sandboxed || !missing;
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (area, response) = ui.allocate_exact_size(vec2(COLUMN, 28.), sense);
            let active = response.hovered() && enabled;
            if active {
                ui.painter()
                    .rect_filled(area.shrink2(vec2(2., 1.)), 5., SELECTION);
            }
            let center = area.center();
            let ring = if enabled { DIM } else { BORDER };
            if applies == level {
                // One that only comes from around it is not filled.
                let color = if own.is_some() { ACCENT } else { DIM };
                ui.painter()
                    .circle_stroke(center, 6., Stroke::new(1.5, color));
                if own.is_some() {
                    ui.painter().circle_filled(center, 3., color);
                }
            } else {
                ui.painter()
                    .circle_filled(center, if active { 3. } else { 1.5 }, ring);
            }
            let hint = match own == Some(level) {
                true if name != "Everywhere else" => {
                    "Click again to use what is around this folder"
                }
                _ => level.about(),
            };
            if response.on_hover_text(hint).clicked() {
                clicked = Some(level);
            }
        }
    });
    clicked
}
