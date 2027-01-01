//! Resolve hosted revisions once. Checkouts fetch into the user's repository,
//! while standalone previews use a shallow, temporary object store.
use super::*;
use crate::git::{self, Compare, Snapshot};
use crate::process;
use crate::scratch::Scratch;
use std::{
    fs,
    io::Write,
    process::Command,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Fetched {
    // The last open snapshot releases its copy of the object store.
    repo: Option<Arc<Repository>>,
    pub project: Project,
}

#[derive(Debug)]
struct Repository {
    project: Project,
    dir: tempfile::TempDir,
    fetches: Mutex<usize>,
}

// Share objects only between live snapshots from exactly the same project.
// Dropping the outer directory also cleans up interrupted jobs on window exit.
#[derive(Default)]
pub struct Session(Mutex<Option<Pool>>);
struct Pool {
    root: Scratch,
    repos: Vec<Weak<Repository>>,
}

const DEPTH: &str = "--depth=16";

// A fetch by SHA alone leaves no tips to advertise on the next fetch.
// Anchor only inside the disposable preview, never in the user's clone.
fn preview_ref(id: &str) -> String {
    format!("{id}:refs/tercet/{id}")
}

pub enum Store<'a> {
    Preview(Option<&'a Path>),
    Checkout(&'a [&'a str]),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Resolved {
    pub comparison: Compare,
    pub review: Option<api::Review>,
}

impl Session {
    pub fn clear(&self) {
        self.0.lock().unwrap().take();
    }

    fn repository(
        &self,
        project: &Project,
        head: &str,
        cancel: &impl Fn() -> bool,
    ) -> Result<Arc<Repository>> {
        let mut guard = self.0.lock().unwrap();
        ensure!(!cancel(), "Cancelled");
        if guard.is_none() {
            *guard = Some(Pool {
                root: Scratch::new()?,
                repos: Vec::new(),
            });
        }
        let pool = guard.as_mut().unwrap();
        pool.repos.retain(|r| r.strong_count() > 0);
        // Rotate on long-running branches to bound obsolete packs. A
        // cancelled worker can finish its own write without blocking a new one.
        if let Some(repo) = pool
            .repos
            .iter()
            .filter_map(Weak::upgrade)
            .find(|r| r.project == *project && r.fetches.try_lock().is_ok_and(|n| *n < 16))
        {
            return Ok(repo);
        }
        let dir = tempfile::tempdir_in(pool.root.path())?;
        let format = if head.len() == 64 { "sha256" } else { "sha1" };
        git::run(
            project.git(dir.path()).args([
                "init",
                "-q",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
            ]),
            || false,
        )?;
        let repo = Arc::new(Repository {
            project: project.clone(),
            dir,
            fetches: Mutex::new(0),
        });
        pool.repos.push(Arc::downgrade(&repo));
        Ok(repo)
    }
}

impl Project {
    pub(super) fn git(&self, dir: &Path) -> Command {
        let mut cmd = git::git(dir);
        cmd.env("GCM_INTERACTIVE", "never")
            .env("GIT_ALLOW_PROTOCOL", "https")
            // Errors are read below.
            .env("LC_ALL", "C")
            .args(["-c", "http.followRedirects=false"]);
        self.isolate(&mut cmd);
        // Keep configured helpers first. Reuse a CLI login for Git access
        // without changing the user's Git configuration.
        if let Some(cli) = self.cli() {
            cmd.args([
                "-c",
                &format!("credential.helper=!{cli} auth git-credential"),
            ]);
        }
        cmd
    }

    fn refs(
        &self,
        branch: Option<&str>,
        cancel: impl Fn() -> bool,
    ) -> Result<Vec<(String, String)>> {
        let mut cmd = self.git(&std::env::temp_dir());
        cmd.args(["ls-remote", "--symref", &format!("{}.git", self.url())]);
        if let Some(name) = branch {
            cmd.arg(format!("refs/heads/{name}"));
        } else {
            cmd.args(["HEAD", "refs/heads/*"]);
        }
        let start = Instant::now();
        let cancel = || cancel() || start.elapsed() > Duration::from_secs(30);
        let data = git::stream(&mut cmd, None, cancel, process::all(32 << 20))
            .and_then(|bytes| Ok(String::from_utf8(bytes)?))
            .map_err(|e| self.failure("Could not read branches", &e))?;
        let mut default = "";
        let mut refs = vec![];
        for line in data.lines() {
            let Some((hash, name)) = line.split_once('\t') else {
                continue;
            };
            if name == "HEAD"
                && let Some(s) = hash.strip_prefix("ref: refs/heads/")
            {
                default = s;
            }
            if let Some(name) = name.strip_prefix("refs/heads/")
                && oid(hash)
                && valid_branch(name)
            {
                refs.push((name.to_owned(), hash.to_owned()));
            }
        }
        if let Some(i) = refs.iter().position(|(name, _)| name == default) {
            refs[..=i].rotate_right(1);
        }
        Ok(refs)
    }

    // The first complaint names the cause and later ones follow from it. The
    // rest of what Git says comes below.
    fn failure(&self, what: &str, error: &anyhow::Error) -> anyhow::Error {
        let text = format!("{error:#}");
        let reason = text
            .lines()
            .find_map(|line| {
                line.strip_prefix("fatal: ")
                    .or(line.strip_prefix("error: "))
            })
            .unwrap_or(match text.trim() {
                "Cancelled" => "No answer from the server",
                text => text,
            });
        let reason = reason.strip_prefix("remote error: ").unwrap_or(reason);
        let login = ["could not read", "Authentication failed", "error: 403"];
        let mut message = format!("{what} · {reason}");
        if login.iter().any(|part| reason.contains(part)) {
            message = format!("{message} · Check HTTPS Git access to {}", self.url());
        }
        for line in text.lines().filter(|line| !line.ends_with(reason)) {
            if !["", "remote:"].contains(&line.trim()) {
                message = format!("{message}\n{line}");
            }
        }
        anyhow::anyhow!("{message}")
    }

    pub(super) fn branches(&self, cancel: impl Fn() -> bool) -> Result<Listing> {
        let rows = self
            .refs(None, cancel)?
            .into_iter()
            .map(|(name, hash)| Row {
                target: Target::Branch(name.clone()),
                title: name,
                detail: hash,
            })
            .collect();
        Ok(Listing { rows, more: false })
    }

    pub fn fetch(
        &self,
        root: &Path,
        cmp: &Compare,
        store: Store<'_>,
        cancel: impl Fn() -> bool,
    ) -> Result<bool> {
        let head = cmp.target.as_str();
        let mut ids = vec![head];
        if git::oid(&cmp.base) && cmp.base != head {
            ids.push(&cmp.base);
        }
        ids.retain(|hash| git::resolve(root, hash).is_err());
        if ids.is_empty()
            && cmp.base == git::PARENT
            && git::parents(root, head)?
                .split_ascii_whitespace()
                .next()
                .is_some_and(|p| git::resolve(root, p).is_err())
        {
            ids.push(head);
        }
        if ids.is_empty() {
            return Ok(false);
        }
        ensure!(
            ids.iter().all(|id| git::oid(id)),
            "Expected full commit IDs"
        );
        let mut cmd = self.fetch_command(root);
        let mut missing = ids.clone();
        // Never impose a shallow boundary on an existing clone.
        match store {
            Store::Preview(source) => {
                cmd.arg(DEPTH);
                if let Some(source) = source {
                    self.seed(root, source, &mut missing, &cancel);
                }
            }
            Store::Checkout(tips) if !tips.is_empty() => {
                // Git skips detached worktree HEADs when negotiating. Retain the
                // normal branch/tag tips and include previously checked out reviews.
                cmd.arg("--negotiation-tip=refs/*");
                for id in tips {
                    cmd.arg(format!("--negotiation-tip={id}"));
                }
            }
            _ => {}
        }
        ensure!(!cancel(), "Cancelled");
        if !missing.is_empty() {
            let specs = missing.into_iter().map(|id| match store {
                Store::Preview(_) => preview_ref(id),
                Store::Checkout(_) => id.to_owned(),
            });
            self.download(cmd, specs, cancel)?;
        }
        for hash in ids {
            ensure!(git::resolve(root, hash)? == hash, "Expected commit {hash}");
        }
        Ok(true)
    }

    // Import only server-confirmed commits. An alternate object directory
    // would keep the preview tied to this clone and advertise its private
    // refs to the server. If the clone is incomplete, use HTTPS as usual.
    fn seed(&self, root: &Path, source: &Path, missing: &mut Vec<&str>, cancel: impl Fn() -> bool) {
        let local: Vec<_> = missing
            .iter()
            .copied()
            .filter(|id| git::resolve(source, id).is_ok_and(|hash| hash == *id))
            .collect();
        if local.is_empty() || cancel() {
            return;
        }
        let mut cmd = self.fetch_command(root);
        cmd.env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .arg(DEPTH)
            .arg(source)
            .args(local.iter().map(|id| preview_ref(id)));
        if git::run(&mut cmd, cancel).is_ok() {
            missing.retain(|id| !local.contains(id));
        }
    }

    fn fetch_command(&self, root: &Path) -> Command {
        let mut cmd = self.git(root);
        // A server can take a minute to prepare a large repository. Only
        // give up once nothing arrives for longer than that.
        cmd.args([
            "-c",
            "http.lowSpeedLimit=1",
            "-c",
            "http.lowSpeedTime=120",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--no-prune",
        ]);
        cmd
    }

    fn download(
        &self,
        mut cmd: Command,
        specs: impl IntoIterator<Item = String>,
        cancel: impl Fn() -> bool,
    ) -> Result<()> {
        cmd.arg(format!("{}.git", self.url())).args(specs);
        git::run(&mut cmd, cancel)
            .map_err(|e| self.failure("Could not fetch the selected commits", &e))?;
        Ok(())
    }
}

impl Repository {
    // Every --depth fetch can mark a previously loaded commit as shallow
    // again. Join overlapping history in this private, disposable store
    // only where *all* parents are already available, including merges.
    fn join_history(&self) -> Result<()> {
        let root = self.dir.path();
        let boundary = root.join("shallow");
        let Ok(before) = fs::read_to_string(&boundary) else {
            return Ok(());
        };
        let mut objects = git::Objects::new(root)?;
        let mut keep = String::new();
        for commit in before.lines() {
            if !objects.has_parents(commit)? {
                keep.push_str(commit);
                keep.push('\n');
            }
        }
        if keep.is_empty() {
            fs::remove_file(boundary)?;
        } else if before != keep {
            let mut file = tempfile::NamedTempFile::new_in(root)?;
            file.write_all(keep.as_bytes())?;
            file.persist(boundary)?;
        }
        Ok(())
    }
}

impl Fetched {
    // Deeper history is an explicit operation on the disposable preview.
    // Never pass a checkout directory to a shallow fetch.
    pub fn deepen(&self, tip: &str, cancel: impl Fn() -> bool) -> Result<()> {
        let repo = self
            .repo
            .as_ref()
            .context("Fetch older history in your local repository")?;
        ensure!(git::oid(tip), "Expected a preview commit");
        let mut count = repo
            .fetches
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Another fetch is in progress"))?;
        let root = repo.dir.path();
        let boundary = root.join("shallow");
        let before = match fs::read(&boundary) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let mut cmd = repo.project.fetch_command(root);
        cmd.arg("--deepen=64");
        repo.project.download(cmd, [tip.to_owned()], cancel)?;
        *count += 1;
        repo.join_history()?;
        ensure!(
            Some(before) != fs::read(&boundary).ok(),
            "The server supplied no older history"
        );
        Ok(())
    }
}

impl Remote {
    pub fn resolve(
        &self,
        previous: Option<&api::Review>,
        cancel: impl Fn() -> bool,
    ) -> Result<Resolved> {
        self.validate()?;
        ensure!(!cancel(), "Cancelled");
        let (comparison, review) = match &self.target {
            Target::Review(n) => {
                let review = self.project.review(*n, previous, &cancel)?;
                (
                    Compare {
                        base: review.base.clone(),
                        target: review.head.clone(),
                    },
                    Some(review),
                )
            }
            Target::Branch(branch) => {
                let head = self
                    .project
                    .refs(Some(branch), cancel)?
                    .into_iter()
                    .find(|(name, _)| name == branch)
                    .with_context(|| {
                        format!("Branch {branch} is no longer available on the server")
                    })?
                    .1;
                (Compare::snapshot(head), None)
            }
            Target::Commit(sha) => (Compare::commit(sha.clone()), None),
        };
        Ok(Resolved { comparison, review })
    }

    pub fn index(
        &self,
        root: &Path,
        cmp: &Compare,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Arc<Snapshot>> {
        self.hosted_index(root, cmp, None, cancel)
    }

    fn hosted_index(
        &self,
        root: &Path,
        cmp: &Compare,
        repo: Option<Arc<Repository>>,
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Arc<Snapshot>> {
        let mut index = git::scan(root, cmp, &mut Default::default(), cancel)?;
        let snapshot = Arc::get_mut(&mut index).unwrap();
        snapshot.branch = self.label();
        snapshot.remote = Some(Box::new(Fetched {
            project: self.project.clone(),
            repo,
        }));
        Ok(index)
    }
}

impl Session {
    /// Nothing is read again while the server still has the same commits.
    /// Those the source already has are copied from there.
    pub fn load(
        &self,
        remote: &Remote,
        previous: Option<&Snapshot>,
        tip: &Resolved,
        source: Option<&Path>,
        cancel: impl Fn() -> bool + Sync,
    ) -> Result<Option<Arc<Snapshot>>> {
        let cmp = &tip.comparison;
        if previous.is_some_and(|s| {
            s.right.as_ref() == Some(&cmp.target)
                && (tip.review.is_none() || s.revision(true) == Some(&cmp.base))
        }) {
            return Ok(None);
        }
        let repo = self.repository(&remote.project, &cmp.target, &cancel)?;
        let mut fetches = repo.fetches.lock().unwrap();
        // The server hasn't confirmed a commit that was named by its ID.
        let source =
            source.filter(|_| *fetches == 0 && !matches!(remote.target, Target::Commit(_)));
        if remote
            .project
            .fetch(repo.dir.path(), cmp, Store::Preview(source), &cancel)?
        {
            *fetches += 1;
            repo.join_history()?;
        }
        drop(fetches);
        ensure!(!cancel(), "Cancelled");
        let index = remote.hosted_index(repo.dir.path(), cmp, Some(repo.clone()), &cancel)?;
        Ok(Some(index))
    }
}

#[test]
fn a_failed_fetch_gives_the_reason_of_the_server() -> Result<()> {
    let link = Link::parse("https://gitlab.com/group/project")?;
    let project = link.project(GitLab, "")?;
    for (stderr, reason) in [
        (
            "remote: \nfatal: remote error: GitLab is currently unable to handle this request due to load.",
            "GitLab is currently unable to handle this request due to load.",
        ),
        (
            "error: RPC failed; curl 28 Operation too slow\nfatal: expected flush after ref listing",
            "RPC failed; curl 28 Operation too slow\nfatal: expected flush after ref listing",
        ),
        (
            "fatal: could not read Username for 'https://gitlab.com': terminal prompts disabled",
            "could not read Username for 'https://gitlab.com': terminal prompts disabled · Check HTTPS Git access to https://gitlab.com/group/project",
        ),
    ] {
        let error = project.failure("Could not fetch", &anyhow::anyhow!(stderr));
        assert_eq!(error.to_string(), format!("Could not fetch · {reason}"));
    }
    Ok(())
}
