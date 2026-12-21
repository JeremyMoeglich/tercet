//! A hosted target identifies the same revision for preview and checkout.
//! Only the checkout scope binds it to a particular directory.
mod api;
mod fetch;
pub use api::{Listing, Page, Row};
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
    pub fn permalink(&self, commit: &str, path: &str, (first, last): (usize, usize)) -> String {
        let marker = match self.provider {
            GitHub => "blob",
            GitLab => "-/blob",
            Forgejo => "src/commit",
        };
        const ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
            .remove(b'/')
            .remove(b'.')
            .remove(b'-')
            .remove(b'_')
            .remove(b'~');
        let path = percent_encoding::utf8_percent_encode(path, ESCAPE);
        let mut link = format!("{}/{marker}/{commit}/{path}#L{}", self.url(), first + 1);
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

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub url: String,
    pub provider: Option<Provider>,
    pub target: Option<Target>,
}

impl Link {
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
        for kind in [GitHub, GitLab, Forgejo] {
            if let Some((repo, tail)) = path.rsplit_once(kind.marker())
                && repo.trim_matches('/').contains('/')
            {
                let number = tail
                    .split('/')
                    .next()
                    .unwrap_or_default()
                    .parse()
                    .context("Expected a review number")?;
                ensure!(number != 0, "Expected a positive review number");
                target = Some(Target::Review(number));
                provider = Some(kind);
                path = repo;
                break;
            }
        }
        if target.is_none() {
            for (marker, kind, commit) in [
                ("/-/tree/", Some(GitLab), false),
                ("/src/branch/", Some(Forgejo), false),
                ("/-/commit/", Some(GitLab), true),
                ("/tree/", Some(GitHub), false),
                ("/commit/", None, true),
            ] {
                if let Some((repo, tail)) = path.split_once(marker)
                    && repo.trim_matches('/').contains('/')
                {
                    let name = percent_encoding::percent_decode_str(tail)
                        .decode_utf8()?
                        .into_owned();
                    target = Some(if commit {
                        Target::Commit(name.to_ascii_lowercase())
                    } else {
                        Target::Branch(name)
                    });
                    provider = kind.or(provider);
                    path = repo;
                    break;
                }
            }
        }
        let url = format!("{origin}{}", path.strip_suffix(".git").unwrap_or(path));
        let parsed = web_url(&url)?;
        ensure!(
            parsed.path().trim_matches('/').contains('/'),
            "Expected a project path"
        );
        Ok(Self {
            url,
            provider,
            target,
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
    Link::parse(&url)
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
    }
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
