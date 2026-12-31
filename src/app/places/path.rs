//! Type a path into the place picker. It lists what could come next, which
//! is the only way to look around on a server without a file dialog.
use super::{menu::Choice, *};
use crate::{
    files,
    links::readings,
    open::{self, Name},
    work::Work,
};
use std::{borrow::Cow, io, path::is_separator};

const ROW: f32 = 30.;

// The folder as typed, with its separator, and the start of a name in it.
pub(super) struct Typed {
    text: String,
    dir: PathBuf,
    name: String,
    from: PathBuf,
}

impl Typed {
    pub fn new(input: &str, from: &Path) -> Option<Self> {
        let input = input.trim();
        if !open::is_path(input) {
            return None;
        }
        let input = files::unquote(input)?;
        let input = input.to_str()?;
        let cut = input.rfind(is_separator).map_or(0, |i| i + 1);
        let (mut text, mut name) = input.split_at(cut);
        if name == ".." || matches!(input, "~" | ".") {
            (text, name) = (input, "");
        }
        Some(Self {
            text: text.into(),
            dir: open::expand(Path::new(text), from),
            name: name.into(),
            from: from.into(),
        })
    }

    // What was typed can go on with a line, unlike a name from the list.
    fn open(&self, found: Option<&Found>) -> Name {
        match found.filter(|f| f.starts_with(&self.name)) {
            Some(found) => self.dir.join(&found.name).into(),
            None => Name::new(format!("{}{}", self.text, self.name), &self.from),
        }
    }

    fn complete(&self, found: &Found) -> String {
        let mut text = self.text.clone();
        if !text.ends_with(is_separator) {
            text.push(MAIN_SEPARATOR);
        }
        text.push_str(&found.name);
        if found.folder {
            text.push(MAIN_SEPARATOR);
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Found {
    name: String,
    folder: bool,
}

impl Found {
    fn starts_with(&self, name: &str) -> bool {
        let start = name.to_lowercase();
        self.name.to_lowercase().starts_with(&start)
    }
}

// Those with a recent place, and those that SSH has a name for.
fn computers() -> std::collections::BTreeSet<String> {
    let config = dirs::home_dir().map(|home| home.join(".ssh/config"));
    let config = config.and_then(|file| fs::read_to_string(file).ok());
    let named = config
        .iter()
        .flat_map(|text| hosts(text))
        .map(str::to_owned);
    let places = Places::load();
    let recent = places.0.iter().filter_map(|entry| entry.location.host());
    recent.map(str::to_owned).chain(named).collect()
}

fn hosts(config: &str) -> impl Iterator<Item = &str> {
    config
        .lines()
        .filter_map(|line| {
            let (word, names) = line.trim().split_once([' ', '\t', '='])?;
            word.eq_ignore_ascii_case("host").then_some(names)
        })
        .flat_map(str::split_whitespace)
        .filter(|name| !name.contains(['*', '?', '!', '"', '=']))
}

// Folders first. A name that isn't Unicode can't be typed either.
fn list(dir: &Path, cancel: &dyn Fn() -> bool) -> io::Result<Vec<Found>> {
    if crate::host::away(dir) && crate::host::split(dir).is_none() {
        let known = computers();
        return Ok(known
            .into_iter()
            .map(|name| Found { name, folder: true })
            .collect());
    }
    if crate::host::away(dir) {
        let found = crate::ssh::list(dir, cancel)
            .map_err(|e| match e.is::<crate::ssh::Gone>() {
                true => io::ErrorKind::NotFound.into(),
                false => io::Error::other(format!("{e:#}")),
            })?
            .into_iter();
        let found = found.map(|item| Found {
            name: item.name,
            folder: item.folder,
        });
        return Ok(found.collect());
    }
    let mut found = vec![];
    for entry in fs::read_dir(dir)? {
        if cancel() {
            break;
        }
        let entry = entry?;
        let folder = match entry.file_type() {
            Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
            kind => kind.is_ok_and(|kind| kind.is_dir()),
        };
        if let Ok(name) = entry.file_name().into_string() {
            found.push(Found { name, folder });
        }
    }
    found.sort_by_cached_key(|f| (!f.folder, f.name.to_lowercase(), f.name.clone()));
    Ok(found)
}

// The exact name comes first, so that Enter opens what was typed. A pasted
// name may carry a line.
fn matching(all: &[Found], name: &str) -> Vec<Found> {
    let shown = |f: &&Found| !f.name.starts_with('.') || name.starts_with('.');
    let start = all.iter().filter(shown).filter(|f| f.starts_with(name));
    let mut found: Vec<_> = start.cloned().collect();
    found.sort_by_key(|f| f.name != name);
    if found.is_empty() {
        let read = |(read, ..): (Cow<str>, _, _)| all.iter().find(|f| f.name == read);
        found.extend(readings(name).into_iter().find_map(read).cloned());
    }
    found
}

#[derive(Default)]
pub(in crate::app) struct Entered {
    dir: PathBuf,
    name: String,
    listing: Work<io::Result<Vec<Found>>>,
    // Missing until the folder has been read.
    found: Option<Vec<Found>>,
    stale: bool,
    tab: bool,
}

impl Entered {
    fn follow(&mut self, ctx: &Context, typed: &Typed) {
        // Coming back from a terminal, the folder may have changed. Keep the
        // rows meanwhile, since the click that came back may be on one.
        let returned = ctx.input(|i| i.events.contains(&eframe::egui::Event::WindowFocused(true)));
        let moved = self.dir != typed.dir || matches!(self.listing, Work::Empty);
        if moved || returned {
            if moved {
                *self = Self::default();
                self.dir = typed.dir.clone();
            }
            let dir = typed.dir.clone();
            self.listing = Work::thread(ctx, move |cancel| list(&dir, cancel));
            self.stale = true;
        }
        if self.name != typed.name {
            self.name = typed.name.clone();
            self.found = None;
            self.stale = true;
            self.tab = false;
        }
        if self.stale
            && let Some(listing) = self.listing.get()
        {
            let all = listing.as_deref().unwrap_or_default();
            self.found = Some(matching(all, &typed.name));
            self.stale = false;
        }
    }

    fn empty(&self, typed: &Typed) -> Option<String> {
        match self.listing.get()? {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Some(format!("No folder {}", typed.text))
            }
            Err(e) => Some(format!("Could not list this folder · {e}")),
            Ok(_) if !typed.name.is_empty() && self.found.as_ref()?.is_empty() => {
                Some(format!("Nothing here starts with {}", typed.name))
            }
            Ok(_) => None,
        }
    }
}

impl App {
    // Look around in the field where there is no file dialog.
    pub(in crate::app) fn browse(&mut self, ctx: &Context, start: &Path) {
        let start = std::path::absolute(start).ok().or_else(dirs::home_dir);
        let mut text = start.unwrap_or_default().to_string_lossy().into_owned();
        if !text.ends_with(is_separator) {
            text.push(MAIN_SEPARATOR);
        }
        self.enter_path(ctx, text);
    }

    fn enter_path(&mut self, ctx: &Context, text: String) {
        let id = menu::field();
        let end = text::CCursorRange::one(text::CCursor::new(text.chars().count()));
        let mut state = TextEdit::load_state(ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(end));
        state.store(ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
        self.picker.list.query = text;
        self.picker.error.clear();
        self.picker.list.chosen = 0;
        ctx.request_discard("Entered a path");
    }

    pub(super) fn path_list(
        &mut self,
        ui: &mut Ui,
        typed: &Typed,
        enter: bool,
        exact: bool,
    ) -> Option<Choice> {
        let height = ui.ctx().content_rect().height() - 235.;
        let height = (height.clamp(ROW, ROW * 12.) / ROW).floor() * ROW;
        self.picker.entered.follow(ui.ctx(), typed);
        self.picker.entered.tab |= ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
        let rows = Rows::new(&self.foil, self.hover_rows, ROW, height);
        let keys = self.picker.keys.read(
            self.picker.entered.found.is_none(),
            picker_step(ui, menu::field(), rows.fit()),
            enter,
        );
        let tab =
            self.picker.entered.found.is_some() && std::mem::take(&mut self.picker.entered.tab);
        let found = self.picker.entered.found.as_deref().unwrap_or_default();
        // A folder typed to its end is the first choice itself.
        let first = usize::from(typed.name.is_empty());
        let top = ui.cursor().top();
        let item = |i: usize| i.checked_sub(first).and_then(|i| found.get(i));
        let mut complete = None;
        let chosen = &mut self.picker.list.chosen;
        let count = found.len() + first;
        let picked = rows.show(ui, count, chosen, &keys, false, |ui, row| {
            let r = row.rect;
            let item = item(row.index);
            let icon = r.left_center() + vec2(16., 0.);
            match item {
                Some(f) if !f.folder => self.icons.file(ui.painter(), &f.name, icon, row.ink.dim),
                _ => self
                    .icons
                    .paint(ui.painter(), Icon::FolderOpen, icon, 16., row.ink.dim),
            }
            let name = item.map_or(&typed.text, |f| &f.name);
            ui.painter().text(
                r.left_center() + vec2(32., 0.),
                Align2::LEFT_CENTER,
                fit(ui, name, r.width() - 72.),
                FontId::proportional(13.),
                row.ink.fg,
            );
            if let Some(folder) = item.filter(|f| f.folder && row.hover) {
                let rect = Rect::from_center_size(r.right_center() - vec2(17., 0.), vec2(30., 30.));
                let action =
                    ui.interact(rect, ui.scope_id().with(("into", row.index)), Sense::CLICK);
                let title = "List this folder   Tab";
                if self.icons.row_action(ui, action, Icon::ChevronRight, title) {
                    complete = Some(typed.complete(folder));
                }
            }
        });
        let chosen = item(*chosen);
        if tab && let Some(found) = chosen {
            complete = Some(typed.complete(found));
        }
        // What was typed can also be opened when nothing here starts with it.
        let pick = (picked.is_some() || keys.enter || exact).then(|| typed.open(chosen));
        if !self.picker.error.is_empty() {
            ui.add(Label::new(label(&self.picker.error, MINUS)).wrap());
        } else if let Some(message) = self.picker.entered.empty(typed) {
            ui.add(Label::new(label(message, DIM)).wrap());
        }
        // Typing narrows the list without moving the window's edge.
        ui.add_space((top + height + 6. - ui.cursor().top()).max(0.));
        let help = "Tab   Complete      Shift+Enter   Browse this folder without Git";
        ui.add(Label::new(label(help, DIM)).truncate());
        if let Some(text) = complete {
            self.enter_path(ui.ctx(), text);
            return None;
        }
        pick.map(|name| {
            Choice::Folder(if exact {
                Folder::Exact(name)
            } else {
                Folder::Open(name)
            })
        })
    }
}

#[test]
fn computers_come_from_the_settings_of_ssh() {
    let config = "Host pc  build-1\n  HostName 10.0.0.2\nhost *.dev !old\nHost=nas\n";
    assert!(hosts(config).eq(["pc", "build-1", "nas"]));
    let from = Path::new("/home/me");
    let typed = Typed::new("ssh://pc/~/sho", from).unwrap();
    assert_eq!(typed.dir, Path::new("ssh://pc/~"));
    assert_eq!(typed.name, "sho");
    let typed = Typed::new("ssh://p", from).unwrap();
    assert!(crate::host::split(&typed.dir).is_none() && typed.name == "p");
}

#[test]
fn a_typed_path_finds_the_names_that_finish_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for folder in ["shop", "Shop-old", "shopping.md.d", ".git"] {
        fs::create_dir(root.join(folder))?;
    }
    fs::write(root.join("shopping.md"), "")?;
    let all = list(root, &|| false)?;
    let find = |text: &str| {
        let typed = Typed::new(text, root).unwrap();
        assert_eq!(
            typed.dir.canonicalize().unwrap(),
            root.canonicalize().unwrap()
        );
        let found = matching(&all, &typed.name);
        found.iter().map(|f| typed.complete(f)).collect::<Vec<_>>()
    };
    let sep = MAIN_SEPARATOR;
    let shops = [
        format!("./shop{sep}"),
        format!("./Shop-old{sep}"),
        format!("./shopping.md.d{sep}"),
        "./shopping.md".into(),
    ];
    assert_eq!(find("./"), shops);
    assert_eq!(find("./sHo"), shops);
    assert_eq!(find("./.g"), [format!("./.git{sep}")]);
    assert_eq!(find("./Shop-old"), [format!("./Shop-old{sep}")]);
    assert_eq!(find("./shop/..")[0], format!("./shop/..{sep}shop{sep}"));
    // The exact name wins over a folder that sorts before it.
    assert_eq!(find("./shopping.md")[0], "./shopping.md");
    assert_eq!(find("./shopping.md:12"), ["./shopping.md"]);
    assert!(Typed::new("shop", root).is_none());
    Ok(())
}
