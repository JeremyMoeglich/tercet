//! How much a project may do here. Code in it is someone's, and some language
//! support has to run it. Each folder can have a level of its own, which also
//! holds for everything in it that has none.
use crate::{config, sandbox};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

// From the strictest on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// None of its code runs.
    Safe,
    /// It runs where it can neither reach the network nor anything of the user.
    Sandboxed,
    /// It runs as it would in a terminal.
    Host,
}

impl Level {
    pub const ALL: [Self; 3] = [Self::Safe, Self::Sandboxed, Self::Host];

    pub fn name(self) -> &'static str {
        match self {
            Self::Safe => "Safe",
            Self::Sandboxed => "Sandboxed",
            Self::Host => "Host",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Self::Safe => {
                "Runs nothing from the project. What its macros and build scripts generate is missing."
            }
            Self::Sandboxed => {
                "Macros and build scripts run without network, your files or your logins."
            }
            Self::Host => "Runs the project’s code with everything you can do, as in a terminal.",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Levels {
    /// For every folder without one, if it isn't the usual.
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<Level>,
    folders: BTreeMap<PathBuf, Level>,
}

/// What applies to a project and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// What the project runs with.
    pub level: Level,
    /// What was chosen for it, unless something below keeps it from that.
    pub chosen: Level,
    /// A folder in the project that allows less.
    pub stricter: Option<PathBuf>,
    /// For every folder without a level of its own.
    pub default: Level,
    /// The folders around the project that can have one, and the project last.
    pub folders: Vec<(PathBuf, Option<Level>)>,
    pub home: Option<PathBuf>,
    /// Why there is no sandbox.
    pub unavailable: Option<String>,
    /// How much all sandboxes have on disk, and where, if someone asks.
    pub files: Option<(PathBuf, u64)>,
}

const FILE: &str = "levels.json";

impl Levels {
    fn default_level(&self) -> Level {
        let usual = match sandbox::available() {
            Ok(()) => Level::Sandboxed,
            Err(_) => Level::Safe,
        };
        self.default.unwrap_or(usual)
    }

    /// The closest folder around this one that has a level.
    fn closest(&self, folder: &Path) -> Option<(&Path, Level)> {
        folder.ancestors().find_map(|folder| {
            let (folder, level) = self.folders.get_key_value(folder)?;
            Some((&**folder, *level))
        })
    }

    fn of(&self, folder: &Path) -> Level {
        let closest = self.closest(folder);
        closest.map_or_else(|| self.default_level(), |(_, level)| level)
    }

    /// The strictest folder inside that allows less. A server reads all of the
    /// project at once, so it can't treat that one differently.
    fn stricter(&self, project: &Path) -> Option<(&Path, Level)> {
        let inside = self.folders.iter().filter(|(folder, level)| {
            **level < self.of(project) && folder.starts_with(project) && folder.is_dir()
        });
        let strictest = inside.min_by_key(|(_, level)| **level);
        strictest.map(|(folder, level)| (&**folder, *level))
    }

    fn state(&self, project: PathBuf) -> State {
        let chosen = self.of(&project);
        let stricter = self.stricter(&project);
        let mut level = stricter.map_or(chosen, |(_, level)| level);
        let unavailable = sandbox::available().err();
        if level == Level::Sandboxed && unavailable.is_some() {
            level = Level::Safe;
        }
        let home = dirs::home_dir();
        let inside = home.as_ref().is_some_and(|home| project.starts_with(home));
        let mut folders: Vec<_> = project
            .ancestors()
            // A root is the same as everything.
            .filter(|folder| folder.parent().is_some())
            .filter(|folder| !inside || home.as_ref().is_some_and(|home| folder.starts_with(home)))
            .map(|folder| (folder.to_owned(), self.folders.get(folder).copied()))
            .collect();
        folders.reverse();
        State {
            level,
            chosen,
            stricter: stricter.map(|(folder, _)| folder.to_owned()),
            default: self.default_level(),
            folders,
            home,
            unavailable,
            files: None,
        }
    }
}

fn read(dir: &Path) -> Result<Levels> {
    match fs::read(dir.join(FILE)) {
        Ok(data) => serde_json::from_slice(&data)
            .with_context(|| format!("Cannot read {}", dir.join(FILE).display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Levels::default()),
        Err(error) => Err(error).with_context(|| dir.join(FILE).display().to_string()),
    }
}

// Asked about with every Git command, and another window can change it.
fn current() -> Arc<Levels> {
    if cfg!(test) {
        // What the user of this computer has chosen is no business of a test.
        return Arc::new(Levels {
            default: Some(Level::Safe),
            folders: BTreeMap::new(),
        });
    }
    type Stamp = Option<(u64, Option<SystemTime>)>;
    type Last = Mutex<Option<(Stamp, Arc<Levels>)>>;
    static LAST: LazyLock<Last> = LazyLock::new(Default::default);
    let dir = config::dir();
    let meta = fs::metadata(dir.join(FILE)).ok();
    let stamp = meta.map(|meta| (meta.len(), meta.modified().ok()));
    let mut last = LAST.lock().unwrap();
    if let Some((then, levels)) = &*last
        && *then == stamp
    {
        return levels.clone();
    }
    let levels = Arc::new(read(&dir).unwrap_or_else(|_| Levels {
        // Without knowing what the user wanted, allow nothing.
        default: Some(Level::Safe),
        folders: BTreeMap::new(),
    }));
    *last = Some((stamp, levels.clone()));
    levels
}

// A link must not lead around the level of what it leads to.
fn real(folder: &Path) -> PathBuf {
    dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_owned())
}

pub fn state(project: &Path) -> State {
    current().state(real(project))
}

/// Whether programs that its own Git configuration names may run.
pub fn host(folder: &Path) -> bool {
    let levels = current();
    // The usual level is never this one, so there is no need to work it out.
    let closest = levels.closest(&real(folder)).map(|(_, level)| level);
    closest.or(levels.default) == Some(Level::Host)
}

// What the folder of a project has in it.
const MARKS: [&str; 9] = [
    "Cargo.toml",
    "package.json",
    "tsconfig.json",
    "pyproject.toml",
    "setup.py",
    "go.mod",
    "compile_commands.json",
    "CMakeLists.txt",
    "flake.nix",
];

/// The folder that a language server should know for a file, and the level it
/// runs with. What is open can hold many projects, such as a home folder.
pub fn project(open: &Path, file: &Path) -> PathBuf {
    let path = open.join(file);
    let folder = path.parent().unwrap_or(open);
    let inside = |folder: &&Path| folder.starts_with(open);
    let outermost = |is: &dyn Fn(&Path) -> bool| {
        let folders = folder.ancestors().take_while(inside);
        folders.filter(|folder| is(folder)).last()
    };
    let found = outermost(&|folder| folder.join(".git").exists())
        .or_else(|| outermost(&|folder| MARKS.iter().any(|name| folder.join(name).is_file())))
        .unwrap_or(open);
    // A folder in it with a level of its own is a project to itself.
    let levels = current();
    let own = folder.ancestors().take_while(|folder| *folder != found);
    let own = own
        .take_while(inside)
        .find(|folder| levels.folders.contains_key(&real(folder)));
    own.unwrap_or(found).to_owned()
}

/// Which folder to change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Change {
    Folder(PathBuf, Option<Level>),
    Default(Level),
}

pub fn change(change: Change) -> Result<()> {
    change_in(&config::dir(), change)
}

/// For the menu, after changing something if it was asked to.
pub fn ask(project: &Path, new: Option<Change>) -> Result<State> {
    if let Some(new) = new {
        change(new)?;
    }
    // Say it before allowing nothing because of it.
    read(&config::dir())?;
    let mut state = state(project);
    let folder = sandbox::folder();
    let size = sandbox::size(&folder);
    state.files = (size > 0).then_some((folder, size));
    Ok(state)
}

fn change_in(dir: &Path, change: Change) -> Result<()> {
    let _lock = config::lock(dir)?;
    let mut levels = read(dir)?;
    match change {
        Change::Default(level) => levels.default = Some(level),
        Change::Folder(folder, Some(level)) => {
            levels.folders.insert(real(&folder), level);
        }
        Change::Folder(folder, None) => {
            levels.folders.remove(&real(&folder));
        }
    }
    config::write(&dir.join(FILE), &levels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_the_closest_level_and_a_project_the_strictest_in_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = real(dir.path());
        let at = |path: &str| root.join(path);
        for folder in ["home/dev/mine/vendor", "home/dev/other", "config"] {
            fs::create_dir_all(at(folder))?;
        }
        let config = at("config");
        for (folder, level) in [
            ("home", Level::Safe),
            ("home/dev", Level::Sandboxed),
            ("home/dev/mine", Level::Host),
        ] {
            change_in(&config, Change::Folder(at(folder), Some(level)))?;
        }
        let levels = read(&config)?;
        for (folder, level) in [
            ("home/downloads", Level::Safe),
            ("home/dev/other/src", Level::Sandboxed),
            ("home/dev/mine/src", Level::Host),
        ] {
            assert_eq!(levels.of(&at(folder)), level, "{folder}");
        }
        assert!(levels.stricter(&at("home/dev/mine")).is_none());
        // Looser ones inside don't change what is around them.
        assert!(levels.stricter(&at("home")).is_none());

        let vendor = at("home/dev/mine/vendor");
        change_in(&config, Change::Folder(vendor.clone(), Some(Level::Safe)))?;
        let state = read(&config)?.state(at("home/dev/mine"));
        assert_eq!((state.level, state.chosen), (Level::Safe, Level::Host));
        assert_eq!(state.stricter, Some(vendor.clone()));
        // One that is gone can't hold anything back.
        fs::remove_dir(&vendor)?;
        let state = read(&config)?.state(at("home/dev/mine"));
        assert_eq!((state.level, state.stricter), (Level::Host, None));

        change_in(&config, Change::Folder(at("home/dev/mine"), None))?;
        let levels = read(&config)?;
        assert_eq!(levels.of(&at("home/dev/mine")), Level::Sandboxed);
        fs::write(config.join(FILE), "{\"default\":\"everything\"}")?;
        assert!(read(&config).is_err());
        Ok(())
    }
}
