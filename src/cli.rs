//! Reads the command line. A summary is printed here. Anything else says
//! which place to open and what to show in it.
use crate::{
    claim::Request,
    git, host,
    location::Location,
    open::{self, Name},
    overlap, remote, tree,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io::IsTerminal,
    path::{Path, PathBuf},
    time::Instant,
};

const HELP: &str = "\
tercet [DIRECTORY] [VIEW] [--inspect]
tercet FILE[:LINE[:COLUMN]] [VIEW]
tercet BEFORE AFTER [--inspect]
tercet URL [--instance-path /gitlab] [--inspect]
tercet ssh://[USER@]COMPUTER[:PORT]/PATH [VIEW]

Open a project, a single file or a hosted review. A directory remembers its
last comparison. Choose a view to override it, or to see a file in it. A window
that already has the same thing open comes to the front, or gives it up if it
is on another display. Two files or two folders are compared with each other,
inside or outside Git. Files on another computer stay there. Tercet has to be
installed on it as well.

  --folder          Browse this directory, even inside a Git worktree
  --snapshot REF    Browse the files at a branch, tag or commit
  --commit REF      Compare one commit with its first parent
  --working         Compare HEAD with the files on disk, including untracked ones
  --staged          Compare HEAD (or --base REF) with what is staged
  --unstaged        Compare what is staged with the files on disk

  --base REF        Start at this revision or the fork with this branch
  --target REF      End at this revision instead of the files on disk
  --direct          Start at the branch tip instead of its fork

Omit --base to use the default branch. For example, --target feature shows
that branch's committed changes without switching the checkout.

  --inspect         Print a summary without opening a window
  --version         Print the installed version";

#[derive(Default)]
struct Options {
    // A file, folder or review, as it was typed.
    name: Option<OsString>,
    // What to compare it with.
    other: Option<OsString>,
    folder: bool,
    direct: bool,
    inspect: bool,
    instance: String,
    base: Option<String>,
    target: String,
    local: Option<git::Local>,
    commit: Option<String>,
    snapshot: Option<String>,
}

fn value(args: &mut impl Iterator<Item = OsString>, what: &str) -> Result<String> {
    let value = args.next().and_then(|arg| arg.into_string().ok());
    value.with_context(|| format!("Expected {what}"))
}

pub struct Opening {
    pub location: Location,
    pub request: Request,
    /// A project whose reviews and branches to choose from.
    pub project: Option<remote::Link>,
}

/// Whether these ask for something on the standard output and no window.
pub fn prints(args: &[OsString]) -> bool {
    const FLAGS: [&str; 6] = ["--inspect", "--stdio", "--help", "-h", "--version", "-V"];
    args.iter().any(|arg| FLAGS.iter().any(|flag| arg == flag))
}

/// Nothing is left to open after printing help or a summary.
pub fn parse(args: Vec<OsString>) -> Result<Option<Opening>> {
    if let Some(opening) = elsewhere(&args)? {
        return Ok(Some(opening));
    }
    let mut o = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--version" | "-V") => {
                println!("tercet {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(None);
            }
            Some("--stdio") => {
                crate::stdio::run()?;
                return Ok(None);
            }
            Some("--base") => o.base = Some(value(&mut args, "a base revision")?),
            Some("--target") => o.target = value(&mut args, "a target revision")?,
            Some("--commit") => o.commit = Some(value(&mut args, "a revision")?),
            Some("--snapshot") => o.snapshot = Some(value(&mut args, "a revision")?),
            Some(flag @ ("--staged" | "--unstaged" | "--working")) => {
                ensure!(o.local.is_none(), "Choose one working comparison");
                o.local = Some(match flag {
                    "--staged" => git::Local::Staged,
                    "--unstaged" => git::Local::Unstaged,
                    _ => git::Local::All,
                });
            }
            Some("--instance-path") => o.instance = value(&mut args, "an installation path")?,
            Some("--folder") => o.folder = true,
            Some("--direct") => o.direct = true,
            Some("--inspect") => o.inspect = true,
            Some(flag) if flag.starts_with('-') => bail!("Unknown option {flag}"),
            _ if o.name.is_none() => o.name = Some(arg),
            _ if o.other.is_none() => o.other = Some(arg),
            _ => bail!("Expected at most two files or folders"),
        }
    }
    let name = o.name.as_ref().filter(|name| !Path::new(name).exists());
    if let Some(link) = name.and_then(|name| remote::Link::read(name.to_str()?)) {
        ensure!(
            !o.folder && !o.revisions() && o.other.is_none(),
            "Use a review, branch or commit URL on its own"
        );
        return o.hosted(link?);
    }
    ensure!(
        o.instance.is_empty(),
        "--instance-path requires a remote URL"
    );
    o.on_disk()
}

// Whatever names something on another computer is for the Tercet there to read.
fn elsewhere(args: &[OsString]) -> Result<Option<Opening>> {
    if !args.iter().any(|arg| host::away(Path::new(arg))) {
        return Ok(None);
    }
    let mut host = None;
    let mut there = vec![];
    for arg in args {
        let text = arg.to_str();
        let Some((name, path)) = host::split(Path::new(arg)) else {
            there.push(text.context("Expected Unicode text")?.to_owned());
            continue;
        };
        ensure!(
            *host.get_or_insert(name) == name,
            "Both have to be on the same computer"
        );
        // Without a path, start where a login does.
        there.push(if path == "/" { "~".into() } else { path });
    }
    let host = host.context("Expected a computer, as in ssh://host/path")?;
    ensure!(!prints(args), "This only works on files here");
    let terminal = std::io::stdin().is_terminal();
    if terminal {
        eprintln!("Connecting to {}…", host::name(host));
    }
    let named = crate::ssh::open(host, there, terminal, &|| false)?;
    let mut opening = Opening::new(named.location.clone());
    opening.request.view = named.chosen.then_some(named.location);
    opening.request.file = named.file;
    opening.request.source = named.source;
    opening.project = named.project;
    Ok(Some(opening))
}

impl Opening {
    fn new(location: Location) -> Self {
        let request = Request {
            place: location.place(),
            view: None,
            file: None,
            source: None,
            token: None,
            displays: vec![],
        };
        Self {
            location,
            request,
            project: None,
        }
    }

    fn welcome() -> Self {
        Self::new(Location::local(PathBuf::new(), None))
    }
}

impl Options {
    fn range(&self) -> bool {
        self.local.is_some() || self.base.is_some() || !self.target.is_empty() || self.direct
    }

    fn revisions(&self) -> bool {
        self.range() || self.commit.is_some() || self.snapshot.is_some()
    }

    fn hosted(&self, link: remote::Link) -> Result<Option<Opening>> {
        let complete = link.provider.is_some() && link.target.is_some();
        if !complete && !self.inspect && self.instance.is_empty() {
            return Ok(Some(Opening {
                project: Some(link),
                ..Opening::welcome()
            }));
        }
        let remote = link.remote(&self.instance)?;
        if !self.inspect {
            let mut opening = Opening::new(Location::Remote { remote });
            opening.request.source = link.source;
            return Ok(Some(opening));
        }
        let session = remote::Session::default();
        let tip = remote.resolve(None, || false)?;
        let s = session.load(&remote, None, &tip, None, || false)?.unwrap();
        if let Some(source) = &link.source
            && !source.path.is_empty()
        {
            ensure!(
                s.files.binary_search(&source.path).is_ok() || source.folder(&s.files),
                "Path missing at this commit · {}",
                source.path
            );
            println!("{}", source.path);
        }
        let counts = overlap::count(&s, || false)?;
        println!(
            "{} · {} Git paths, {} changes, {} counts",
            remote.url(),
            s.files.len(),
            s.changes.len(),
            counts.len()
        );
        println!(
            "{} → {}",
            s.revision(true).unwrap_or_default(),
            s.right.as_deref().unwrap_or_default()
        );
        for (p, c) in &s.changes {
            println!("{}  {p}", c.kind);
        }
        Ok(None)
    }

    fn on_disk(self) -> Result<Option<Opening>> {
        let here = std::env::current_dir();
        let (name, here) = match &self.name {
            Some(name) => (name.clone(), here.unwrap_or_default()),
            None => (
                OsString::new(),
                here.context("The current folder is not available")?,
            ),
        };
        let name = Name::new(name, &here);
        let (location, file) = if let Some(other) = &self.other {
            ensure!(
                !self.folder && !self.revisions(),
                "Two paths are compared as they are on disk, without other options"
            );
            open::pair(&name, &Name::new(other, &here))?
        } else if self.revisions() {
            // Supplying a revision must be reproducible, independent of the
            // comparison or hosted checkout last opened in this directory.
            ensure!(
                !self.folder,
                "--folder cannot be combined with Git revisions"
            );
            let (root, file) = name.repository()?;
            let cmp = self.comparison(&root)?;
            (Location::local(root, Some(cmp)), file)
        } else if self.folder {
            name.folder()?
        } else {
            name.open()?
        };
        if self.inspect {
            ensure!(
                file.is_none() && location.single_file().is_none(),
                "--inspect summarizes a folder or a hosted review"
            );
            inspect(&location)?;
            return Ok(None);
        }
        if self.name.is_none() && !self.folder && location.folder() {
            return Ok(Some(Opening::welcome()));
        }
        // Naming a comparison replaces what an open window is showing.
        let view = self.revisions().then(|| location.clone());
        let mut opening = Opening::new(location);
        opening.request.view = view;
        opening.request.file = file;
        Ok(Some(opening))
    }

    fn comparison(&self, root: &Path) -> Result<git::Compare> {
        let single = self.commit.is_some() || self.snapshot.is_some();
        ensure!(
            !(single && self.range() || self.commit.is_some() && self.snapshot.is_some()),
            "Use --commit REF or --snapshot REF on its own"
        );
        if let Some(rev) = &self.commit {
            return Ok(git::Compare::commit(git::resolve(root, rev)?));
        }
        if let Some(rev) = &self.snapshot {
            return git::Compare::snapshot(rev.clone()).qualified(root);
        }
        let (base, target) = (self.base.clone(), self.target.clone());
        let cmp = if let Some(local) = self.local {
            ensure!(
                target.is_empty() && (base.is_none() || local == git::Local::Staged),
                "Use --staged with an optional --base, or --unstaged or --working on its own"
            );
            let mut cmp = local.comparison();
            if let Some(base) = base {
                cmp.base = base;
            }
            cmp
        } else if let Some(base) = base {
            git::Compare { base, target }
        } else if self.direct {
            git::Compare {
                base: git::Mainline::read(root, &|| false).default_ref(),
                target,
            }
        } else {
            git::Compare::through(target)
        };
        let mut cmp = cmp.qualified(root)?;
        if self.direct && git::branch_ref(&cmp.base) {
            cmp.base = git::resolve(root, &cmp.base)?;
        }
        Ok(cmp)
    }
}

fn inspect(location: &Location) -> Result<()> {
    if let Some(pair) = location.pair() {
        let start = Instant::now();
        let mut scanner = crate::pair::Scanner::new(pair.clone());
        let s = scanner.scan(&mut crate::watch::Changes::All, &|| false)?;
        let s = s.context("Nothing to compare")?;
        println!(
            "{} files, {} changes in {:.2?}",
            s.files.len(),
            s.changes.len(),
            start.elapsed()
        );
        let stats = overlap::count(&s, || false)?;
        println!("{} counts in {:.2?} total", stats.len(), start.elapsed());
        return Ok(());
    }
    let repo = location.root().unwrap();
    let start = Instant::now();
    let all = tree::Filter::default().folder(repo, &Default::default(), || false, |_| {}, |_| {});
    let rows = all.rows(&Default::default(), true).len();
    let Some(cmp) = location.comparison() else {
        println!("{rows} disk rows in {:.2?}", start.elapsed());
        return Ok(());
    };
    let s = git::index(repo, cmp)?;
    let t = tree::Filter::default().build(
        &s,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        Default::default(),
    );
    println!(
        "{} Git paths, {} changes, {} changed rows / {} disk rows in {:.2?}",
        s.files.len(),
        s.changes.len(),
        t.rows(&Default::default(), false).len(),
        rows,
        start.elapsed()
    );
    let stats = overlap::count(&s, || false)?;
    println!("{} counts in {:.2?} total", stats.len(), start.elapsed());
    Ok(())
}

// A window compares these names to tell whether it already shows this.
#[test]
fn a_comparison_goes_by_its_full_names() -> Result<()> {
    let dir = tercet_repo::fixtures::sample();
    let root = dir.path();
    let branch = tercet_repo::fixtures::current_branch(root);
    let full = format!("refs/heads/{branch}");
    let base = |name: &str| Options {
        base: Some(name.into()),
        ..Default::default()
    };
    assert_eq!(base(&branch).comparison(root)?, git::Compare::since(&full));
    let snapshot = Options {
        snapshot: Some(branch),
        ..Default::default()
    };
    assert_eq!(snapshot.comparison(root)?, git::Compare::snapshot(full));
    assert!(base("missing").comparison(root).is_err());
    Ok(())
}
