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
    // Where the open file belongs, by the folder and the file.
    found: Option<(PathBuf, PathBuf, PathBuf)>,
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
        let Some(root) = self.session.location.root() else {
            return;
        };
        let file = self.session.current.as_ref();
        let file = file
            .map(|hit| hit.relative().into_owned())
            .unwrap_or_default();
        // The disk says it, and this runs in every frame.
        let same = |(of, at, _): &(PathBuf, PathBuf, PathBuf)| of == root && *at == file;
        if !self.levels.found.as_ref().is_some_and(same) {
            let project = self.project().unwrap_or_default();
            self.levels.found = Some((root.to_owned(), file, project));
        }
        let project = self
            .levels
            .found
            .as_ref()
            .map(|(.., project)| project.clone());
        let project = project.unwrap_or_default();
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
        // Several folders can be changed at once.
        let popup = Popup::menu(&button).close_behavior(PopupCloseBehavior::CloseOnClickOutside);
        let change = menu_in(popup, &button, 454., |ui| self.levels.menu(ui)).flatten();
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
            // A folder with a level of its own is a project to itself.
            self.levels.found = None;
            self.jobs.levels(about, Some(change));
        }
    }
}

const PART: f32 = 88.;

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
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.), Sense::hover());
        let font = FontId::proportional(13.);
        let title = area.left_center() + vec2(8., 0.);
        let text = "What code in a folder may do";
        ui.painter()
            .text(title, Align2::LEFT_CENTER, text, font, DIM);
        let missing = state.unavailable.is_some();
        // What a folder without a level gets from around it.
        let mut around = state.default;
        let all = Row {
            name: "Everything else".into(),
            hint: "Folders without a level of their own, and what is in them".into(),
            depth: 0,
            own: Some(around),
            applies: around,
            strong: false,
            folder: false,
        };
        if let Some(level) = all.show(ui, missing) {
            change = Some(Change::Default(level));
        }
        for (depth, (folder, own)) in state.folders.iter().enumerate() {
            around = own.unwrap_or(around);
            let path = short(folder, state.home.as_deref());
            let last = folder.file_name().unwrap_or_default().to_string_lossy();
            let row = Row {
                name: if depth == 0 {
                    path.clone()
                } else {
                    last.into_owned()
                },
                hint: path,
                depth,
                own: *own,
                applies: around,
                strong: depth + 1 == state.folders.len(),
                folder: true,
            };
            if let Some(level) = row.show(ui, missing) {
                // Choosing it again leaves it to the folders around.
                let level = (*own != Some(level)).then_some(level);
                change = Some(Change::Folder(folder.clone(), level));
            }
        }
        ui.add(Separator::default().spacing(11.));
        ui.spacing_mut().item_spacing.y = 5.;
        let mut note = |text: String, color| {
            let inner = Frame::new().inner_margin(Margin::symmetric(8, 0));
            inner.show(ui, |ui| {
                // A menu stretches its lines otherwise.
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add(Label::new(label(text, color)).wrap());
                });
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

struct Row {
    name: String,
    hint: String,
    depth: usize,
    own: Option<Level>,
    applies: Level,
    // The one that this is about.
    strong: bool,
    folder: bool,
}

impl Row {
    fn show(&self, ui: &mut Ui, missing: bool) -> Option<Level> {
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::hover());
        let id = ui.scope_id().with(&self.hint);
        let track = Rect::from_min_max(
            pos2(area.right() - 8. - 3. * PART, area.top() + 2.),
            pos2(area.right() - 8., area.bottom() - 2.),
        );
        let left = area.left() + 8. + 14. * self.depth.min(8) as f32;
        let text = fit(ui, &self.name, track.left() - left - 8.);
        let color = if self.strong { ACCENT } else { FG };
        let at = pos2(left, area.center().y);
        let font = FontId::proportional(13.);
        ui.painter()
            .text(at, Align2::LEFT_CENTER, text, font.clone(), color);
        let named = area.with_max_x(track.left());
        ui.interact(named, id, Sense::hover())
            .on_hover_text(&self.hint);

        // A switch with its words in it, so that each part reads as a button.
        ui.painter().rect_filled(track, 6., FIELD);
        let edge = Stroke::new(1., BORDER);
        let mut clicked = None;
        for (i, level) in Level::ALL.into_iter().enumerate() {
            let part = Rect::from_min_size(
                track.min + vec2(i as f32 * PART, 0.),
                vec2(PART, track.height()),
            );
            let enabled = level != Level::Sandboxed || !missing;
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            let response = ui.interact(part, id.with(level.name()), sense);
            let applies = self.applies == level;
            response.widget_info(|| {
                WidgetInfo::selected(Role::RadioButton, enabled, applies, level.name())
            });
            let active = response.hovered() && enabled;
            let own = applies && self.own.is_some();
            let painter = ui.painter();
            let inside = part.shrink(2.);
            if own {
                painter.rect_filled(inside, 4., SELECTION);
            } else if active {
                painter.rect_filled(inside, 4., HOVER);
            }
            // One that only comes from around it is not filled.
            if applies && !own {
                painter.rect_stroke(inside, 4., Stroke::new(1.5, SELECTION), StrokeKind::Inside);
            }
            let color = match (enabled, own) {
                (false, _) => BORDER,
                (_, true) => ACCENT,
                _ if applies || active => FG,
                _ => DIM,
            };
            painter.text(
                part.center(),
                Align2::CENTER_CENTER,
                level.name(),
                font.clone(),
                color,
            );
            let again = self.own == Some(level) && self.folder;
            let hint = match again {
                true => "Click again to use the level of the folder around it",
                false => level.about(),
            };
            if response.on_hover_text(hint).clicked() {
                clicked = Some(level);
            }
        }
        ui.painter()
            .rect_stroke(track, 6., edge, StrokeKind::Inside);
        clicked
    }
}
