//! Turns what someone named into a place and a position in it. The command
//! line, the picker, a dialog and a drop all come through here.
use crate::{
    claim::Position,
    files, git, host, links,
    location::Location,
    pair::{self, Pair},
};
use anyhow::{Result, anyhow, bail, ensure};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

pub type Opened = (Location, Option<Position>);

pub fn expand(path: &Path, from: &Path) -> PathBuf {
    if host::away(path) {
        return path.to_owned();
    }
    match (path.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => from.join(path),
    }
}

/// The name of a file or folder as it was given.
#[derive(Clone)]
pub struct Name {
    text: OsString,
    /// Where a relative path starts.
    from: PathBuf,
}

// The inner error is the path. A field that already shows it needs only
// the reason.
fn problem(path: &Path, reason: impl Into<String>) -> anyhow::Error {
    anyhow!("{}", path.display()).context(reason.into())
}

fn unreadable(path: &Path, error: &io::Error) -> anyhow::Error {
    let reason = match error.kind() {
        io::ErrorKind::NotFound => match path.read_link() {
            Ok(target) => format!("Broken link to {}", target.display()),
            Err(_) => "No such file or folder".into(),
        },
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => error.to_string(),
    };
    problem(path, reason)
}

pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    if host::away(path) {
        return Ok(path.to_owned());
    }
    #[cfg(windows)]
    return dunce::canonicalize(path);
    #[cfg(not(windows))]
    path.canonicalize()
}

/// Tells a path from a search. A bare name could be either.
pub fn is_path(text: &str) -> bool {
    files::unquote(text).is_some_and(|path| {
        path.is_absolute()
            || host::away(&path)
            || ["~", ".", ".."].iter().any(|start| path.starts_with(start))
    })
}

impl From<PathBuf> for Name {
    fn from(path: PathBuf) -> Self {
        Self::new(path, Path::new(""))
    }
}

impl Name {
    pub fn new(text: impl Into<OsString>, from: &Path) -> Self {
        Self {
            text: text.into(),
            from: from.to_owned(),
        }
    }

    // A compiler, an agent or Copy path can add a line or quotes. The
    // literal name comes first. A missing file loses its line, so that an
    // error and a comparison can name it.
    fn locate(&self) -> (PathBuf, Option<usize>, usize) {
        let literal = self.from.join(&self.text);
        let Some(text) = self.text.to_str().filter(|_| !literal.exists()) else {
            return (literal, None, 0);
        };
        let full = |name: &str| Some(expand(&files::unquote(name)?, &self.from));
        links::readings(text)
            .into_iter()
            .filter(|(name, ..)| !name.is_empty())
            .filter_map(|(name, line, column)| Some((full(&name)?, line, column)))
            .find(|(path, line, _)| path.is_file() || line.is_none() && path.exists())
            .unwrap_or_else(|| {
                let (name, line, column) = links::place(text);
                (full(&name).unwrap_or(literal), line, column)
            })
    }

    /// A folder is enough to browse files, and Git is only needed for a
    /// comparison. A file opens on its own, whichever folder it is in.
    pub fn open(&self) -> Result<Opened> {
        if let Some((host, there)) = self.away() {
            let named = crate::ssh::open(host, vec![there], false, &|| false)?;
            return Ok((named.location, named.file));
        }
        let (path, line, column) = self.locate();
        let kind = path.metadata().map_err(|e| unreadable(&path, &e))?;
        if kind.is_dir() {
            return Ok((project(&path)?, None));
        }
        if !kind.is_file() {
            return Err(problem(&path, "Not a regular file or folder"));
        }
        let position = line.map(|_| Position {
            path: String::new(),
            line,
            column,
        });
        Ok((Location::file(canonical(&path)?), position))
    }

    // The computer that has this and the path there.
    fn away(&self) -> Option<(&str, String)> {
        host::split(Path::new(&self.text))
    }

    /// Exactly this folder, even inside a worktree.
    pub fn folder(&self) -> Result<Opened> {
        if let Some((host, there)) = self.away() {
            let args = vec!["--folder".into(), there];
            let named = crate::ssh::open(host, args, false, &|| false)?;
            return Ok((named.location, named.file));
        }
        let (path, ..) = self.locate();
        let kind = path.metadata().map_err(|e| unreadable(&path, &e))?;
        if !kind.is_dir() {
            return Err(problem(&path, "Not a folder"));
        }
        Ok((directory(&path)?, None))
    }

    /// The repository to compare revisions in, and the file to show there.
    /// The file may exist in one of the revisions only.
    pub fn repository(&self) -> Result<(PathBuf, Option<Position>)> {
        let (path, line, column) = self.locate();
        let near = path.ancestors().find(|p| p.is_dir()).unwrap_or(&self.from);
        let folder = canonical(near)?;
        let root = match git::repository(&folder) {
            Ok(root) => root,
            Err(_) if let Err(e) = path.metadata() => return Err(unreadable(&path, &e)),
            Err(e) => bail!("Git revisions unavailable · {e}"),
        };
        let inside = path.strip_prefix(near).ok();
        let position = inside
            .filter(|rest| !rest.as_os_str().is_empty())
            .and_then(|rest| within(&root, &folder.join(rest), line, column));
        Ok((root, position))
    }
}

/// Two files or two folders, the older one first. A position is in the newer.
pub fn pair(before: &Name, after: &Name) -> Result<Opened> {
    let absent = |name: &Name| name.text == pair::ABSENT;
    let side = |name: &Name| -> Result<_> {
        if absent(name) {
            return Ok((PathBuf::from(pair::ABSENT), false, None));
        }
        let (location, position) = if name.locate().0.is_dir() {
            name.folder()?
        } else {
            name.open()?
        };
        let file = location.single_file().map(Path::to_owned);
        let path = file.clone().or(location.root().map(Path::to_owned));
        Ok((path.unwrap_or_default(), file.is_none(), position))
    };
    ensure!(!absent(before) || !absent(after), "Name a file or folder");
    let (before, folders, _) = side(before)?;
    let (after, other, position) = side(after)?;
    if folders != other {
        let [folder, file] = if folders {
            [before, after]
        } else {
            [after, before]
        };
        bail!(
            "Can’t compare a folder with a file\n{}\n{}",
            folder.display(),
            file.display()
        );
    }
    let pair = Pair {
        before,
        after,
        folders,
    };
    Ok((Location::Pair(pair), position))
}

/// Two things dropped together are compared. A drop has no reliable order, so
/// the one written last is the newer. Of anything else the first opens.
pub fn dropped(mut paths: Vec<PathBuf>) -> Result<Opened> {
    if let [a, b] = paths.as_mut_slice()
        && a.is_dir() == b.is_dir()
    {
        let written = |path: &Path| path.metadata().and_then(|m| m.modified()).ok();
        if written(a) > written(b) {
            std::mem::swap(a, b);
        }
        return pair(&Name::from(a.clone()), &Name::from(b.clone()));
    }
    let first = paths.into_iter().next().unwrap_or_default();
    Name::from(first).open()
}

fn project(path: &Path) -> Result<Location> {
    let path = canonical(path).map_err(|e| unreadable(path, &e))?;
    match git::enclosing(&path) {
        Some(root) => Ok(crate::app::remembered(root)),
        None => directory(&path),
    }
}

fn directory(path: &Path) -> Result<Location> {
    path.read_dir().map_err(|e| unreadable(path, &e))?;
    Ok(Location::local(canonical(path)?, None))
}

/// The project a single file belongs to, at the same line.
pub fn around(file: &Path, line: Option<usize>, column: usize) -> Result<Opened> {
    if host::away(file) {
        return crate::ssh::around(file, line, column);
    }
    let folder = file.parent().unwrap_or(file);
    folder.metadata().map_err(|e| unreadable(folder, &e))?;
    let location = project(folder)?;
    let position = location
        .root()
        .and_then(|root| within(root, file, line, column));
    Ok((location, position))
}

pub fn within(root: &Path, file: &Path, line: Option<usize>, column: usize) -> Option<Position> {
    Some(Position {
        path: files::display(file.strip_prefix(root).ok()?)?.into_owned(),
        line,
        column,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tercet_repo::fixtures::*;

    #[cfg(unix)]
    #[test]
    fn a_name_can_carry_a_position_or_quotes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = canonical(dir.path())?;
        for name in ["a.rs", "a.rs:7", "b c.ts"] {
            fs::write(root.join(name), "")?;
        }
        let open = |text: String| {
            let (location, position) = Name::new(text, &root).open().unwrap();
            let file = location.single_file().unwrap().file_name().unwrap();
            let line = position.map(|p| (p.line.unwrap() + 1, p.column + 1));
            (file.to_str().unwrap().to_owned(), line)
        };
        for (text, file, line) in [
            ("a.rs", "a.rs", None),
            ("./a.rs:3", "a.rs", Some((3, 1))),
            ("a.rs:3:5", "a.rs", Some((3, 5))),
            // The literal name comes first.
            ("a.rs:7", "a.rs:7", None),
            ("a.rs:7:2", "a.rs:7", Some((2, 1))),
            ("b c.ts(4,2)", "b c.ts", Some((4, 2))),
            (r#""b c.ts":4"#, "b c.ts", Some((4, 1))),
            (r#""b c.ts""#, "b c.ts", None),
        ] {
            assert_eq!(open(text.into()), (file.to_owned(), line), "{text}");
        }
        let full = root.join("a.rs:3:5");
        assert_eq!(open(full.to_str().unwrap().into()).1, Some((3, 5)));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn errors_name_the_reason_and_the_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = canonical(dir.path())?;
        std::os::unix::fs::symlink("gone", root.join("link"))?;
        fs::write(root.join("file"), "")?;
        let path = |name| root.join(name).display().to_string();
        for (result, reason, name) in [
            (
                Name::new("typo.rs:3", &root).open(),
                "No such file or folder",
                "typo.rs",
            ),
            (
                Name::new("link", &root).open(),
                "Broken link to gone",
                "link",
            ),
            (Name::new("file", &root).folder(), "Not a folder", "file"),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.to_string(), reason);
            assert_eq!(format!("{error:#}"), format!("{reason}: {}", path(name)));
        }
        // Old archives leave names that aren't text.
        use std::os::unix::ffi::OsStrExt;
        let odd = std::ffi::OsStr::from_bytes(b"b\xe4d.txt");
        if fs::write(root.join(odd), "").is_ok() {
            let (location, _) = Name::new(odd, &root).open()?;
            assert_eq!(location.single_file(), Some(root.join(odd).as_path()));
        }
        Ok(())
    }

    #[test]
    fn revisions_accept_a_file_that_is_gone() -> Result<()> {
        let dir = sample();
        let root = canonical(dir.path())?;
        fs::remove_file(root.join("src/same.rs"))?;
        let find = |text: &str| Name::new(text, &root.join("src")).repository();
        let (found, position) = find("same.rs:4")?;
        assert_eq!(canonical(&found)?, root);
        let position = position.unwrap();
        assert_eq!(
            (position.path.as_str(), position.line),
            ("src/same.rs", Some(3))
        );
        assert_eq!(find(".")?.1, None);
        let error = Name::new("typo/x.rs", &root.join("..")).repository();
        assert_eq!(error.unwrap_err().to_string(), "No such file or folder");
        Ok(())
    }
}
