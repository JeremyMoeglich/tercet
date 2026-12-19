//! Read server refs into short-lived, checkout-free object stores. All
//! downstream readers use the same validated pair of Git objects.
use super::*;
use crate::git::{self, Compare, Index, Snapshot};
use std::{
    io::Read,
    process::Command,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct Fetched {
    // The last open snapshot releases its copy of the object store.
    _repo: Arc<Repository>,
    pub review: Option<api::Review>,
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
    root: tempfile::TempDir,
    repos: Vec<Weak<Repository>>,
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
                root: tempfile::Builder::new()
                    .prefix("tercet-remote-")
                    .tempdir()?,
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
            None,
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
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        ] {
            cmd.env_remove(var);
        }
        cmd.env("GCM_INTERACTIVE", "never")
            .env("GIT_ALLOW_PROTOCOL", "https")
            .args([
                "-c",
                "http.followRedirects=false",
                "-c",
                "http.lowSpeedLimit=512",
                "-c",
                "http.lowSpeedTime=20",
            ]);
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
        let data = git::stream(
            &mut cmd,
            || cancel() || start.elapsed() > Duration::from_secs(30),
            |out| {
                let mut s = String::new();
                out.take(32 << 20).read_to_string(&mut s)?;
                ensure!(s.len() < 32 << 20, "Too many branch names");
                Ok((s, false))
            },
        )
        .map_err(|_| {
            anyhow::anyhow!(
                "Could not read branches · Check HTTPS Git access to {}",
                self.url()
            )
        })?;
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

    fn fetch(&self, root: &Path, ids: &[&str], cancel: impl Fn() -> bool) -> Result<()> {
        let mut cmd = self.git(root);
        cmd.args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--depth=16",
            &format!("{}.git", self.url()),
        ])
        .args(ids);
        let start = Instant::now();
        git::stream(
            &mut cmd,
            || cancel() || start.elapsed() > Duration::from_secs(150),
            |out| {
                std::io::copy(&mut out.take(1024), &mut std::io::sink())?;
                Ok(((), false))
            },
        )
        .map_err(|_| {
            anyhow::anyhow!(
                "Could not fetch the selected commits · Check HTTPS Git access to {}",
                self.url()
            )
        })?;
        for hash in ids {
            ensure!(git::resolve(root, hash)? == *hash, "Expected commit {hash}");
        }
        Ok(())
    }
}

impl Session {
    pub fn load(
        &self,
        remote: &Remote,
        previous: Option<&Snapshot>,
        cancel: impl Fn() -> bool,
    ) -> Result<Option<Index>> {
        remote.validate()?;
        let project = &remote.project;
        let old = previous.and_then(|s| s.remote.as_deref());
        let review = if let Target::Review(n) = remote.target {
            Some(project.review(n, old.and_then(|s| s.review.as_ref()))?)
        } else {
            None
        };
        ensure!(!cancel(), "Cancelled");
        let head = match &remote.target {
            Target::Review(_) => review.as_ref().unwrap().head.clone(),
            Target::Branch(branch) => {
                project
                    .refs(Some(branch), &cancel)?
                    .into_iter()
                    .find(|(name, _)| name == branch)
                    .with_context(|| {
                        format!("Branch {branch} is no longer available on the server")
                    })?
                    .1
            }
            Target::Commit(sha) => sha.clone(),
        };
        if previous.is_some_and(|s| s.right.as_ref() == Some(&head))
            && old.is_some_and(|s| s.review == review)
        {
            return Ok(None);
        }

        let repo = self.repository(project, &head, &cancel)?;
        let root = repo.dir.path();
        let mut fetches = repo.fetches.lock().unwrap();
        let mut ids = vec![head.as_str()];
        if let Some(pr) = &review
            && pr.base != head
        {
            ids.push(&pr.base);
        }
        ids.retain(|hash| git::resolve(root, hash).is_err());
        if ids.is_empty()
            && matches!(remote.target, Target::Commit(_))
            && git::parents(root, &head)?
                .split_ascii_whitespace()
                .next()
                .is_some_and(|p| git::resolve(root, p).is_err())
        {
            ids.push(&head);
        }
        if !ids.is_empty() {
            *fetches += 1;
            project.fetch(root, &ids, &cancel)?;
        }
        drop(fetches);
        ensure!(!cancel(), "Cancelled");
        let cmp = match &remote.target {
            Target::Commit(_) => Compare::commit(head),
            Target::Review(_) => Compare {
                base: review.as_ref().unwrap().base.clone(),
                target: head,
            },
            Target::Branch(_) => Compare {
                base: head.clone(),
                target: head,
            },
        };
        let mut index = git::index(root, &cmp)?;
        let snapshot = Arc::get_mut(&mut index.snapshot).unwrap();
        snapshot.branch = remote.label();
        snapshot.remote = Some(Box::new(Fetched {
            _repo: repo,
            review,
        }));
        Ok(Some(index))
    }
}
