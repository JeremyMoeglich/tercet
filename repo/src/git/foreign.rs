//! Programs that a repository names in its own configuration. It can come from
//! anyone, for example in an archive, so reading it must not run them. Those
//! that the user has configured for all repositories stay.
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex, OnceLock},
    time::SystemTime,
};

/// A setting with its scope, as Git lists them in the order they apply.
struct Setting<'a> {
    own: bool,
    key: &'a str,
    value: &'a str,
}

impl Setting<'_> {
    // The section, the part in the middle that can be anything, and the name.
    fn parts(&self) -> (&str, &str, &str) {
        let (section, rest) = self.key.split_once('.').unwrap_or((self.key, ""));
        let (middle, name) = rest.rsplit_once('.').unwrap_or(("", rest));
        (section, middle, name)
    }

    /// What to use instead if the user has configured nothing else.
    fn replacement(&self) -> Option<&'static str> {
        Some(match self.parts() {
            ("credential", _, "helper") => "",
            ("core", "", "askpass" | "gitproxy" | "alternaterefscommand") => "",
            ("core", "", "sshcommand") => "ssh",
            ("lfs", _, "path" | "clean" | "smudge" | "standalonetransferagent") => "",
            _ => return None,
        })
    }
}

const FILTER: [&str; 3] = ["clean", "smudge", "process"];

// These only do what they always do, whoever names them. `git lfs install` can
// set up a single repository, and git-crypt always does.
fn harmless(command: &str) -> bool {
    let crypt = ["clean", "smudge"].iter().any(|what| {
        let rest = command.strip_prefix("\"git-crypt\" ");
        let rest = rest.and_then(|rest| rest.strip_prefix(what));
        rest.is_some_and(|rest| {
            let key = rest.strip_prefix(" --key-name=");
            let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
            rest.is_empty() || key.is_some_and(|key| key.chars().all(word))
        })
    });
    crypt
        || matches!(
            command,
            "git-lfs clean -- %f"
                | "git-lfs smudge -- %f"
                | "git-lfs smudge --skip -- %f"
                | "git-lfs filter-process"
                | "git-lfs filter-process --skip"
        )
}

fn settings(listing: &str) -> Vec<Setting<'_>> {
    let mut parts = listing.split_terminator('\0');
    let mut settings = vec![];
    while let (Some(scope), Some(entry)) = (parts.next(), parts.next()) {
        // One without a value is a switch that is on.
        let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        settings.push(Setting {
            own: matches!(scope, "local" | "worktree"),
            key,
            value,
        });
    }
    settings
}

/// What overrides them, in the order it has to be given.
fn overrides(listing: &str) -> Overrides {
    let settings = settings(listing);
    let outside = |key: &str| {
        let others = settings.iter().filter(|s| !s.own && s.key == key);
        others.map(|s| s.value.to_owned()).collect::<Vec<_>>()
    };
    let mut new = vec![];
    let own: BTreeSet<_> = (settings.iter().filter(|s| s.own))
        .filter_map(|s| Some((s.key, s.replacement()?)))
        .collect();
    for (key, replacement) in own {
        let values = outside(key);
        // An empty helper drops those before it, which are then added again.
        if values.is_empty() || key.ends_with(".helper") {
            new.push((key.to_owned(), replacement.to_owned()));
        }
        new.extend(values.into_iter().map(|value| (key.to_owned(), value)));
    }
    let drivers: BTreeSet<_> = (settings.iter().filter(|s| s.own && !harmless(s.value)))
        .filter_map(|s| match s.parts() {
            ("filter", driver, name) if FILTER.contains(&name) => Some(driver),
            _ => None,
        })
        .collect();
    for driver in drivers {
        for name in FILTER {
            let key = format!("filter.{driver}.{name}");
            // Git prefers a process to the others even if it is empty.
            if settings.iter().any(|s| s.key == key) {
                let value = outside(&key).pop().unwrap_or_default();
                new.push((key, value));
            }
        }
        let key = format!("filter.{driver}.required");
        let value = outside(&key).pop().unwrap_or("false".into());
        new.push((key, value));
    }
    // No hook runs here, whoever set it up.
    let hooks: BTreeSet<_> = (settings.iter().map(Setting::parts))
        .filter(|(section, name, _)| *section == "hook" && !name.is_empty())
        .map(|(_, name, _)| name)
        .collect();
    new.extend(
        hooks
            .into_iter()
            .map(|name| (format!("hook.{name}.enabled"), "false".into())),
    );
    new
}

type Stamp = Option<(u64, SystemTime)>;
type Overrides = Vec<(String, String)>;

fn stamp(path: &Path) -> Stamp {
    let meta = path.metadata().ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

// What was found in a folder, for as long as these files stay the same.
type Kept<T> = Mutex<HashMap<PathBuf, ([Stamp; 2], T)>>;

fn keep<T: Clone>(
    kept: &Kept<T>,
    root: &Path,
    files: [PathBuf; 2],
    find: impl FnOnce() -> (T, bool),
) -> T {
    let now = files.each_ref().map(|file| stamp(file));
    if let Some((then, found)) = kept.lock().unwrap().get(root)
        && *then == now
    {
        return found.clone();
    }
    let (found, lasting) = find();
    if lasting && now[0].is_some() {
        let new = (now, found.clone());
        kept.lock().unwrap().insert(root.to_owned(), new);
    }
    found
}

// Its own folder in .git, which a linked worktree and a submodule name.
fn git_dir(root: &Path) -> PathBuf {
    let dir = root.join(".git");
    let named = std::fs::read(&dir).ok().and_then(|text| {
        let text = String::from_utf8(text).ok()?;
        let path = text
            .strip_prefix("gitdir: ")?
            .trim_end_matches(['\r', '\n']);
        Some(root.join(crate::files::native(path)))
    });
    named.unwrap_or(dir)
}

/// The repositories checked out at the places that the index has for them.
/// Git looks into them as well, with what each of them has configured.
fn nested(root: &Path, all: &mut BTreeSet<PathBuf>) {
    static LINKS: LazyLock<Kept<Vec<PathBuf>>> = LazyLock::new(Default::default);
    let dir = git_dir(root);
    let files = [dir.join("index"), root.join(".git")];
    let links = keep(&LINKS, root, files, || {
        let mut list = super::bare(root);
        list.args(["-c", "core.fsmonitor=false", "ls-files", "--stage", "-z"]);
        let listing = super::run(&mut list, || false);
        let lasting = listing.is_ok();
        let listing = listing.unwrap_or_default();
        let links = listing.split(|b| *b == 0).filter_map(|row| {
            let row = row.strip_prefix(b"160000 ")?;
            let path = &row[row.iter().position(|b| *b == b'\t')? + 1..];
            Some(root.join(crate::files::native(
                crate::files::git_paths(path).ok()?.as_ref(),
            )))
        });
        (links.collect(), lasting)
    });
    for link in links {
        if link.join(".git").exists()
            && let Ok(link) = dunce::canonicalize(&link)
            && all.insert(link.clone())
        {
            nested(&link, all);
        }
    }
}

// Nothing if there is a name that can't be overridden everywhere.
fn listing(root: &Path) -> Option<String> {
    let mut list = super::bare(root);
    list.args(["config", "--list", "--includes", "--show-scope", "-z"]);
    // Without a configuration that Git can read, the command fails as well.
    let output = list.output().map(|output| output.stdout);
    String::from_utf8(output.unwrap_or_default()).ok()
}

static TRUST: OnceLock<fn(&Path) -> bool> = OnceLock::new();

/// Says which repositories may run them.
pub fn trust(check: fn(&Path) -> bool) {
    let _ = TRUST.set(check);
}

fn trusted(root: &Path) -> bool {
    TRUST.get().is_some_and(|check| check(root))
}

/// Make a Git command for this folder ignore them.
pub(super) fn ignore(command: &mut Command, root: &Path) {
    static OWN: LazyLock<Kept<Option<Overrides>>> = LazyLock::new(Default::default);
    let mut all = vec![];
    if !trusted(root) {
        all.push(listing(root).map(|listing| overrides(&listing)));
    }
    let mut inner = BTreeSet::new();
    nested(root, &mut inner);
    for root in inner {
        if trusted(&root) {
            continue;
        }
        let dir = git_dir(&root);
        let files = [dir.join("config"), dir.join("config.worktree")];
        let own = keep(&OWN, &root, files, || {
            let listing = listing(&root);
            let included = |listing: &String| {
                let settings = settings(listing);
                let mut own = settings.iter().filter(|s| s.own);
                own.any(|s| s.key.starts_with("include"))
            };
            let lasting = !listing.as_ref().is_some_and(included);
            (listing.map(|listing| overrides(&listing)), lasting)
        });
        if !all.contains(&own) {
            all.push(own);
        }
    }
    const COUNT: &str = "GIT_CONFIG_COUNT";
    let Some(new) = all.into_iter().collect::<Option<Vec<_>>>() else {
        // This stops Git.
        command.env(COUNT, "unknown, as the configuration is not valid UTF-8");
        return;
    };
    let new = new.concat();
    if new.is_empty() {
        return;
    }
    let before = std::env::var(COUNT).ok().and_then(|n| n.parse().ok());
    let before: usize = before.unwrap_or(0);
    command.env(COUNT, (before + new.len()).to_string());
    for (i, (key, value)) in new.into_iter().enumerate() {
        command.env(format!("GIT_CONFIG_KEY_{}", before + i), key);
        command.env(format!("GIT_CONFIG_VALUE_{}", before + i), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(settings: &[(&str, &str, &str)]) -> String {
        let entry = |(scope, key, value): &(&str, &str, &str)| format!("{scope}\0{key}\n{value}\0");
        settings.iter().map(entry).collect()
    }

    #[test]
    fn settings_of_the_user_come_back() {
        let found = overrides(&listing(&[
            ("global", "credential.helper", "store"),
            ("global", "filter.a.b.clean", "mine"),
            ("global", "filter.a.b.required", "true"),
            ("global", "filter.lfs.clean", "git-lfs clean -- %f"),
            ("local", "credential.helper", "!theirs"),
            ("local", "credential.https://a.test.helper", "!theirs"),
            ("local", "filter.a.b.clean", "theirs"),
            ("local", "filter.lfs.clean", "git-lfs clean -- %f"),
            (
                "local",
                "filter.git-crypt.clean",
                "\"git-crypt\" clean --key-name=a",
            ),
            ("worktree", "filter.x.process", "theirs"),
            ("worktree", "core.sshcommand", "theirs"),
        ]));
        let found: Vec<_> = found.iter().map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(
            found,
            [
                "core.sshcommand=ssh",
                "credential.helper=",
                "credential.helper=store",
                "credential.https://a.test.helper=",
                "filter.a.b.clean=mine",
                "filter.a.b.required=true",
                "filter.x.process=",
                "filter.x.required=false",
            ]
        );
    }

    #[test]
    fn a_command_that_only_looks_harmless_is_not() {
        for command in [
            "git-lfs clean -- %f; evil",
            "./git-lfs clean -- %f",
            "\"git-crypt\" clean --key-name=a;evil",
            "\"git-crypt\" clean evil",
        ] {
            assert!(!harmless(command), "{command}");
        }
    }

    // Each of these leaves a file behind if it runs.
    #[cfg(unix)]
    #[test]
    fn reading_a_repository_runs_none_of_its_programs() {
        use crate::fixtures::{commit, init, run};
        use std::fs;
        let (marks, outer) = (tempfile::tempdir().unwrap(), init());
        let hostile = |root: &Path, name: &str| {
            let mark =
                |what: &str| format!("touch '{}/{name}-{what}'; cat", marks.path().display());
            fs::write(root.join("a.txt"), "one\n").unwrap();
            let attributes = format!("*.txt filter={name} diff={name}\n");
            fs::write(root.join(".gitattributes"), attributes).unwrap();
            commit(root);
            for (key, what) in [
                (format!("filter.{name}.clean"), "clean"),
                (format!("filter.{name}.smudge"), "smudge"),
                (format!("diff.{name}.textconv"), "textconv"),
                (format!("diff.{name}.command"), "diff"),
                ("core.fsmonitor".into(), "fsmonitor"),
                (format!("hook.{name}.command"), "hook"),
            ] {
                run(root, &["config", &key, &mark(what)]);
            }
            run(
                root,
                &["config", &format!("filter.{name}.required"), "true"],
            );
            for event in [
                "post-checkout",
                "post-index-change",
                "reference-transaction",
            ] {
                run(
                    root,
                    &["config", "--add", &format!("hook.{name}.event"), event],
                );
            }
            fs::write(root.join("a.txt"), "two\n").unwrap();
        };
        let inner = outer.path().join("inner");
        fs::create_dir(&inner).unwrap();
        run(&inner, &["init", "-q", "-b", "main"]);
        hostile(&inner, "inner");
        hostile(outer.path(), "outer");
        let tree = marks.path().join("tree");
        for args in [
            &["status", "--porcelain"][..],
            &["diff", "--no-ext-diff", "--no-textconv"],
            &["blame", "--no-textconv", "a.txt"],
            &["worktree", "add", "-q", tree.to_str().unwrap()],
        ] {
            run(outer.path(), args);
            let found = fs::read_dir(marks.path()).unwrap();
            let found: Vec<_> = found.map(|f| f.unwrap().file_name()).collect();
            let left = found
                .iter()
                .filter(|name| *name != "tree")
                .collect::<Vec<_>>();
            assert!(left.is_empty(), "{args:?} ran {left:?}");
        }
        assert_eq!(fs::read_to_string(tree.join("a.txt")).unwrap(), "one\n");
    }
}
