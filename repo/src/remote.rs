//! A hosted target identifies the same revision for preview and checkout.
//! Only a checkout binds it to a particular directory.
mod api;
mod fetch;
pub use api::{Listing, Page, Review as PullRequest, Row, State};
pub use fetch::{Fetched, Resolved, Session, Store};

use crate::git::oid;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;
use url::{Position, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    GitHub,
    GitLab,
    Forgejo,
}
use Provider::*;

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            GitHub => "GitHub",
            GitLab => "GitLab",
            Forgejo => "Forgejo",
        }
    }
    pub fn site(self) -> &'static str {
        match self {
            GitHub => "https://github.com",
            GitLab => "https://gitlab.com",
            Forgejo => "https://codeberg.org",
        }
    }
    pub fn for_host(origin: &str) -> Option<Self> {
        [GitHub, GitLab, Forgejo]
            .into_iter()
            .find(|f| f.site() == origin)
    }
    pub fn prefix(self) -> &'static str {
        if self == GitLab { "!" } else { "#" }
    }
    pub fn review_name(self) -> &'static str {
        if self == GitLab {
            "Merge requests"
        } else {
            "Pull requests"
        }
    }
    fn file_marker(self) -> &'static str {
        match self {
            GitHub => "/blob/",
            GitLab => "/-/blob/",
            Forgejo => "/src/commit/",
        }
    }

    fn marker(self) -> &'static str {
        match self {
            GitHub => "/pull/",
            GitLab => "/-/merge_requests/",
            Forgejo => "/pulls/",
        }
    }
}

// Keep the installation URL separate from the namespace. GitLab projects
// may have any number of subgroups below a non-root installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub provider: Provider,
    pub instance: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Review(u64),
    Branch(String),
    Commit(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub project: Project,
    pub target: Target,
}

impl Remote {
    pub fn label(&self) -> String {
        match &self.target {
            Target::Review(n) => format!("{}{}", self.project.provider.prefix(), n),
            Target::Branch(branch) => branch.clone(),
            Target::Commit(sha) => format!("Commit {}", crate::git::ref_label(sha)),
        }
    }

    pub fn url(&self) -> String {
        let project = self.project.url();
        let kind = self.project.provider;
        match &self.target {
            Target::Review(n) => format!("{project}{}{n}", kind.marker()),
            Target::Branch(name) => {
                let part = match kind {
                    GitHub => "tree",
                    GitLab => "-/tree",
                    Forgejo => "src/branch",
                };
                const ESCAPE: &percent_encoding::AsciiSet =
                    &percent_encoding::CONTROLS.add(b'#').add(b'%').add(b'?');
                let name = percent_encoding::utf8_percent_encode(name, ESCAPE);
                format!("{project}/{part}/{name}")
            }
            Target::Commit(sha) => {
                let part = if kind == GitLab { "-/commit" } else { "commit" };
                format!("{project}/{part}/{sha}")
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.project.validate()?;
        match &self.target {
            Target::Review(n) => ensure!(*n != 0, "Expected a positive review number"),
            Target::Branch(name) => ensure!(valid_branch(name), "Invalid branch name"),
            Target::Commit(sha) => ensure!(oid(sha), "Expected a full commit ID"),
        }
        Ok(())
    }
}

fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && name
            .split('/')
            .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with(".lock"))
}

impl Project {
    pub fn url(&self) -> String {
        format!("{}/{}", self.instance, self.path)
    }
    // With just a group and project, no URL segment can be the
    // installation path. Nested GitLab groups make the split ambiguous.
    pub fn ambiguous_root(&self) -> bool {
        self.provider == GitLab
            && self.instance != GitLab.site()
            && self.path.split('/').nth(2).is_some()
    }

    pub fn permalink(&self, commit: &str, path: &str, (first, last): (usize, usize)) -> String {
        let marker = self.provider.file_marker();
        const ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
            .remove(b'/')
            .remove(b'.')
            .remove(b'-')
            .remove(b'_')
            .remove(b'~');
        let native = crate::files::native(path);
        let path = percent_encoding::percent_encode(native.as_encoded_bytes(), ESCAPE);
        let mut link = format!("{}{marker}{commit}/{path}#L{}", self.url(), first + 1);
        if last > first {
            link.push_str(if self.provider == GitLab { "-" } else { "-L" });
            link.push_str(&(last + 1).to_string());
        }
        link
    }

    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    // Both clients reject --hostname values containing a port or path.
    // These installations use the exact API URL and an HTTPS Git helper.
    fn cli(&self) -> Option<&'static str> {
        let host = self.instance.strip_prefix("https://")?;
        if host.contains(['/', ':']) {
            return None;
        }
        match self.provider {
            GitHub => Some("gh"),
            GitLab => Some("glab"),
            Forgejo => None,
        }
    }

    fn isolate(&self, cmd: &mut std::process::Command) {
        if self.instance != self.provider.site() {
            for name in [
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "GH_ENTERPRISE_TOKEN",
                "GITHUB_ENTERPRISE_TOKEN",
                "GITLAB_TOKEN",
                "GLAB_TOKEN",
                "CI_JOB_TOKEN",
            ] {
                cmd.env_remove(name);
            }
        }
    }

    fn validate(&self) -> Result<()> {
        let site = web_url(&self.instance)?;
        ensure!(
            site[..Position::AfterPath].trim_end_matches('/') == self.instance,
            "Invalid instance URL"
        );
        let depth = self.path.split('/').count();
        ensure!(
            depth >= 2 && (depth == 2 || self.provider == GitLab),
            "Expected an owner and repository"
        );
        ensure!(valid_path(&self.path), "Invalid repository path");
        if let Some(known) = Provider::for_host(&site[..Position::BeforePath]) {
            ensure!(
                known == self.provider && self.instance == known.site(),
                "The URL doesn't match this provider"
            );
        }
        Ok(())
    }
}

fn valid_path(path: &str) -> bool {
    path.split('/').all(|p| {
        !matches!(p, "" | "." | "..")
            && p.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+'))
    })
}

fn web_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("Expected an HTTPS project URL")?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "Use an HTTPS project URL without embedded credentials"
    );
    let prefix = url.path().trim_matches('/');
    ensure!(
        prefix.is_empty() || valid_path(prefix),
        "Invalid project or installation path"
    );
    Ok(url)
}

// Navigation only. A source link belongs to a commit, never to its own
// list entry. Line numbers are zero-based and inclusive after parsing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub path: String,
    pub lines: Option<(usize, usize)>,
}

impl Source {
    // Forgejo uses the same route for a file and a directory. Resolve
    // against the sorted snapshot without another request to the server.
    pub fn folder(&self, files: &[String]) -> bool {
        if self.path.is_empty() {
            return true;
        }
        if self.lines.is_some() {
            return false;
        }
        let prefix = format!("{}/", self.path);
        let i = files.partition_point(|p| p < &prefix);
        files.get(i).is_some_and(|p| p.starts_with(&prefix))
    }

    fn parse(path: &str, anchor: Option<&str>) -> Result<Self> {
        let raw: Vec<_> = percent_encoding::percent_decode_str(path).collect();
        let path = crate::files::git_paths(&raw)?.into_owned();
        if path.is_empty() {
            return Ok(Self { path, lines: None });
        }
        ensure!(
            !path.contains('\0') && path.split('/').all(|c| !matches!(c, "" | "." | "..")),
            "Expected a repository path"
        );
        let lines = if let Some(range) = anchor.and_then(|s| s.strip_prefix('L')) {
            let number = |s: &str| {
                s.parse::<u32>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .map(|n| n as usize)
                    .context("Expected a positive line number")
            };
            let (start, end) = range.split_once('-').unwrap_or((range, range));
            let first = number(start)?;
            let last = number(end.strip_prefix('L').unwrap_or(end))?;
            ensure!(first <= last, "End line precedes start line");
            Some((first, last))
        } else {
            None
        };
        Ok(Self { path, lines })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub url: String,
    pub provider: Option<Provider>,
    pub target: Option<Target>,
    pub source: Option<Source>,
}

impl Link {
    /// Reads a web address. Browsers show one without its scheme, which only
    /// a familiar host tells from other text.
    pub fn read(text: &str) -> Option<Result<Self>> {
        let text = text.trim();
        if text.starts_with("https://") {
            return Some(Self::parse(text));
        }
        let (host, _) = text.split_once('/')?;
        Provider::for_host(&format!("https://{host}"))?;
        Self::parse(&format!("https://{text}")).ok().map(Ok)
    }

    // No requests, host guessing or instance detection. A review URL is
    // unambiguous. A custom project's bare clone URL needs a provider.
    pub fn parse(value: &str) -> Result<Self> {
        let url = Url::parse(value.trim()).context("Expected a web URL")?;
        ensure!(
            url.username().is_empty() && url.password().is_none(),
            "Use a link without embedded credentials"
        );
        let origin = &url[..Position::BeforePath];
        let mut provider = Provider::for_host(origin);
        let mut path = url.path().trim_end_matches('/');
        let mut target = None;
        let mut source = None;
        // Only the first route after an owner and repository counts.
        // Branch names and source paths can themselves contain /pull/ etc.
        enum Route {
            Review(Provider),
            File(Provider),
            Branch(Provider),
            Commit(Option<Provider>),
        }
        // On a familiar host, another provider's address is an ordinary page.
        let known = provider;
        let possible = |route: &Route| match route {
            Route::Review(kind) | Route::File(kind) | Route::Branch(kind) => {
                known.is_none_or(|known| known == *kind)
            }
            Route::Commit(_) => true,
        };
        let routes = [
            (GitHub.marker(), Route::Review(GitHub)),
            (GitLab.marker(), Route::Review(GitLab)),
            (Forgejo.marker(), Route::Review(Forgejo)),
            (GitHub.file_marker(), Route::File(GitHub)),
            (GitLab.file_marker(), Route::File(GitLab)),
            (Forgejo.file_marker(), Route::File(Forgejo)),
            ("/-/tree/", Route::Branch(GitLab)),
            ("/src/branch/", Route::Branch(Forgejo)),
            ("/tree/", Route::Branch(GitHub)),
            ("/-/commit/", Route::Commit(Some(GitLab))),
            ("/commit/", Route::Commit(None)),
        ];
        if let Some((start, _)) = path.match_indices('/').nth(2)
            && let Some((at, marker, route)) = routes
                .into_iter()
                .filter(|(_, route)| possible(route))
                .filter_map(|(marker, route)| {
                    Some((start + path[start..].find(marker)?, marker, route))
                })
                .min_by_key(|r| r.0)
        {
            let tail = &path[at + marker.len()..];
            let (first, rest) = tail.split_once('/').unwrap_or((tail, ""));
            path = &path[..at];
            target = Some(match route {
                Route::Review(kind) => {
                    provider = Some(kind);
                    let n = first.parse().context("Expected a review number")?;
                    ensure!(n != 0, "Expected a positive review number");
                    // One commit, picked from the list in the review.
                    let commit = match rest.split_once('/') {
                        Some(("commits" | "changes", id)) => Some(id.into()),
                        _ => url
                            .query_pairs()
                            .find(|(name, _)| name == "commit_id")
                            .map(|(_, id)| id),
                    };
                    match commit.filter(|id| oid(id)) {
                        Some(id) => Target::Commit(id.to_ascii_lowercase()),
                        None => Target::Review(n),
                    }
                }
                Route::Branch(kind) if kind == Forgejo || !oid(first) => {
                    provider = Some(kind);
                    Target::Branch(
                        percent_encoding::percent_decode_str(tail)
                            .decode_utf8()?
                            .into_owned(),
                    )
                }
                Route::File(kind) | Route::Branch(kind) => {
                    ensure!(
                        !matches!(route, Route::File(GitHub | GitLab)) || !rest.is_empty(),
                        "Expected a commit ID and file path"
                    );
                    ensure!(oid(first), "Use a permanent link with a full commit ID");
                    provider = Some(kind);
                    source = Some(Source::parse(rest, url.fragment())?);
                    Target::Commit(first.to_ascii_lowercase())
                }
                Route::Commit(kind) => {
                    provider = kind.or(provider);
                    Target::Commit(tail.to_ascii_lowercase())
                }
            });
        } else if let Some(at) = path.find("/-/") {
            // Issues, pipelines and other pages still name the project.
            provider = Some(GitLab);
            path = &path[..at];
        } else if matches!(provider, Some(GitHub | Forgejo))
            && let Some((at, _)) = path.match_indices('/').nth(2)
        {
            path = &path[..at];
        }
        let mut link = Self::repository(&format!("{origin}{path}"))?;
        link.provider = provider;
        link.target = target;
        link.source = source;
        Ok(link)
    }

    // Clone URLs are already project identifiers. Namespace components
    // such as "tree" or "blob" have no special meaning in them.
    fn repository(raw: &str) -> Result<Self> {
        let raw = raw.trim_end_matches('/');
        let url = web_url(raw.strip_suffix(".git").unwrap_or(raw))?;
        ensure!(
            url.path().trim_matches('/').contains('/'),
            "Expected a project path"
        );
        Ok(Self {
            provider: Provider::for_host(&url[..Position::BeforePath]),
            url: url.into(),
            target: None,
            source: None,
        })
    }

    pub fn project(&self, provider: Provider, prefix: &str) -> Result<Project> {
        let url = web_url(&self.url)?;
        let origin = &url[..Position::BeforePath];
        let path = url.path().trim_matches('/');
        let (prefix, path) = if provider == GitLab {
            let prefix = prefix.trim_matches('/');
            let repo = if prefix.is_empty() {
                path
            } else {
                path.strip_prefix(prefix)
                    .and_then(|s| s.strip_prefix('/'))
                    .context("The installation path must come before the namespace")?
            };
            (prefix, repo)
        } else {
            let mut parts = path.rsplitn(3, '/');
            let prefix = parts.nth(2).unwrap_or_default();
            (prefix, path[prefix.len()..].trim_start_matches('/'))
        };
        let project = Project {
            provider,
            instance: if prefix.is_empty() {
                origin.to_owned()
            } else {
                format!("{origin}/{prefix}")
            },
            path: path.to_owned(),
        };
        project.validate()?;
        Ok(project)
    }

    pub fn remote(&self, prefix: &str) -> Result<Remote> {
        let provider = self
            .provider
            .context("Choose GitHub, GitLab or Forgejo for this host")?;
        let remote = Remote {
            project: self.project(provider, prefix)?,
            target: self
                .target
                .clone()
                .context("Expected a review, commit or branch link")?,
        };
        remote.validate()?;
        Ok(remote)
    }
}

pub fn remotes(root: &Path) -> Result<Vec<(String, Link)>> {
    let list = crate::git::line(root, &["remote", "-v"])?;
    let mut choices = vec![];
    for line in list.lines() {
        let Some((name, raw)) = line
            .strip_suffix(" (fetch)")
            .and_then(|s| s.split_once('\t'))
        else {
            continue;
        };
        if let Ok(link) = clone_link(raw)
            && !choices.iter().any(|(_, other)| *other == link)
        {
            choices.push((name.to_owned(), link));
        }
    }
    choices.sort_by_key(|(name, _)| name != "origin");
    Ok(choices)
}

fn clone_link(raw: &str) -> Result<Link> {
    // Only the project identity is carried over. Discard credentials, SSH
    // usernames and SSH ports, and never invoke arbitrary Git URL helpers.
    let url = if raw.contains("://") {
        let mut url = Url::parse(raw)?;
        match url.scheme() {
            "https" => {
                let _ = url.set_username("");
                let _ = url.set_password(None);
                url[..Position::AfterPath].to_owned()
            }
            "ssh" => format!(
                "https://{}{}",
                url.host().context("Missing host")?,
                url.path()
            ),
            _ => bail!("Not a hosted remote"),
        }
    } else {
        let (host, path) = raw.split_once(':').context("Local repository")?;
        let host = host.rsplit('@').next().unwrap_or(host);
        ensure!(!host.contains('/') && host.len() > 1, "Local repository");
        format!("https://{host}/{}", path.trim_start_matches('/'))
    };
    Link::repository(&url)
}

#[test]
fn review_links_keep_their_server_and_project() -> Result<()> {
    for (url, prefix, provider, project) in [
        (
            "https://github.com/team/project/pull/42",
            "",
            GitHub,
            "team/project",
        ),
        (
            "https://example.test:7443/gitlab/team/sub/project/-/merge_requests/42",
            "/gitlab",
            GitLab,
            "team/sub/project",
        ),
        (
            "https://example.test/sub/team/project/pulls/42",
            "",
            Forgejo,
            "team/project",
        ),
    ] {
        let link = Link::parse(&format!("{url}/files?view=1#notes"))?.remote(prefix)?;
        assert_eq!(link.project.provider, provider);
        assert_eq!(link.project.path, project);
        assert_eq!(link.url(), url);
        let (route, lines) = match provider {
            GitHub => ("blob", "L2-L4"),
            GitLab => ("-/blob", "L2-4"),
            Forgejo => ("src/commit", "L2-L4"),
        };
        let repo = url
            .strip_suffix(&format!("{}42", provider.marker()))
            .unwrap();
        assert_eq!(
            link.project.permalink("abc", "a b/x#?%.rs", (1, 3)),
            format!("{repo}/{route}/abc/a%20b/x%23%3F%25.rs#{lines}")
        );
        let id = "11".repeat(20);
        let tree = match provider {
            GitHub => "tree",
            GitLab => "-/tree",
            Forgejo => "src/commit",
        };
        let dir = Link::parse(&format!("{repo}/{tree}/{id}/src/pull/42"))?;
        assert_eq!(dir.remote(prefix)?.target, Target::Commit(id.clone()));
        assert!(dir.source.unwrap().folder(&["src/pull/42/file".into()]));
        let path = "src/pull/42/tree/λ %+#.rs";
        let url = link.project.permalink(&id, path, (11, 43));
        let parsed = Link::parse(&url)?;
        let commit = parsed.remote(prefix)?;
        assert_eq!(commit.project, link.project);
        assert_eq!(commit.target, Target::Commit(id));
        let source = parsed.source.unwrap();
        assert_eq!(source.path, path);
        assert_eq!(source.lines, Some((11, 43)));
        assert!(Link::parse(&format!("{}#L0", url.split('#').next().unwrap())).is_err());
    }
    let nested = clone_link("git@host.test:team/group/tree/project.git")?;
    assert_eq!(nested.url, "https://host.test/team/group/tree/project");
    assert!(nested.provider.is_none() && nested.target.is_none());
    let repo = clone_link("git@host.test:group/project.git")?;
    assert_eq!(repo.provider, None);
    assert_eq!(
        repo,
        clone_link("https://user:password@host.test/group/project.git")?
    );
    assert!(Link::parse("https://name:password@host.test/group/project/pulls/1").is_err());
    assert!(
        Link::parse("https://gitlab.com/group/project/pull/1")?
            .remote("")
            .is_err()
    );
    let branch =
        Link::parse("https://codeberg.org/owner/repo/src/branch/fix%2F%C3%BC+a&b=c%23%25")?
            .remote("")?;
    assert_eq!(branch.target, Target::Branch("fix/ü+a&b=c#%".into()));
    assert_eq!(Link::parse(&branch.url())?.remote("")?, branch);
    Ok(())
}

#[test]
fn links_beside_a_review_lead_to_its_commit_or_project() -> Result<()> {
    let id = "ab".repeat(20);
    let commit = Some(Target::Commit(id.clone()));
    for (url, project, target) in [
        (
            "github.com/o/r/pull/7/commits/ID",
            "github.com/o/r",
            &commit,
        ),
        (
            "github.com/o/r/pull/7/changes/ID",
            "github.com/o/r",
            &commit,
        ),
        (
            "codeberg.org/o/r/pulls/7/commits/ID",
            "codeberg.org/o/r",
            &commit,
        ),
        (
            "gitlab.com/g/s/r/-/merge_requests/7/diffs?commit_id=ID",
            "gitlab.com/g/s/r",
            &commit,
        ),
        (
            "github.com/o/r/pull/7/changes",
            "github.com/o/r",
            &Some(Target::Review(7)),
        ),
        ("github.com/o/r/pulls", "github.com/o/r", &None),
        ("github.com/o/r/pulls/user", "github.com/o/r", &None),
        ("github.com/o/r/compare/a...b/c", "github.com/o/r", &None),
        ("codeberg.org/o/r/issues/7", "codeberg.org/o/r", &None),
        ("gitlab.com/g/s/r/-/issues/7", "gitlab.com/g/s/r", &None),
    ] {
        let url = url.replace("ID", &id);
        let link = Link::read(&url).context("Not a link")??;
        assert_eq!(link.url, format!("https://{project}"), "{url}");
        assert_eq!(&link.target, target, "{url}");
        assert!(link.provider.is_some(), "{url}");
        assert_eq!(Link::read(&format!(" https://{url} ")).unwrap()?, link);
    }
    for text in [
        "github.com",
        "github.com/owner",
        "src/main.rs",
        "example.com/o/r",
    ] {
        assert!(Link::read(text).is_none(), "{text}");
    }
    Ok(())
}
