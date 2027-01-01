//! Provider-specific endpoint names and wire fields end here.
use super::*;
use crate::process::{self, NotStarted};
use serde_json::Value;
use std::{
    process::{Command, Output},
    time::{Duration, Instant},
};

fn answer(
    command: &mut Command,
    input: Option<Vec<u8>>,
    cancel: &impl Fn() -> bool,
) -> Result<Vec<u8>> {
    let out = request(command, input, cancel)?;
    ensure!(out.status.success(), "{}", complaint(&out));
    Ok(out.stdout)
}

fn complaint(out: &Output) -> String {
    match String::from_utf8_lossy(&out.stderr).trim() {
        "" => out.status.to_string(),
        text => text.to_owned(),
    }
}

fn request(
    command: &mut Command,
    input: Option<Vec<u8>>,
    cancel: &impl Fn() -> bool,
) -> Result<Output> {
    let start = Instant::now();
    process::collect(command, input, (16 << 20) + 3, || {
        cancel() || start.elapsed() > Duration::from_secs(25)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Page {
    #[default]
    Reviews,
    Branches,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Row {
    pub target: Target,
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub more: bool,
}

#[derive(Debug, PartialEq, Clone, Copy, Serialize, Deserialize)]
pub enum State {
    Open,
    Draft,
    Merged,
    Closed,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Draft => "Draft",
            Self::Merged => "Merged",
            Self::Closed => "Closed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub title: String,
    pub author: String,
    pub state: State,
    /// The day it was merged, closed or else opened.
    pub date: String,
    pub description: String,
    pub branch: String,
    pub head: String,
    pub base: String,
    pub tip: String,
}

fn field<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    v.pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing {path} in review response"))
}

fn object(v: &Value, path: &str) -> Result<String> {
    let s = field(v, path)?;
    ensure!(oid(s), "The server sent “{s}” instead of a commit ID");
    Ok(s.into())
}

impl Review {
    pub fn settled(&self) -> bool {
        matches!(self.state, State::Merged | State::Closed)
    }

    pub fn status(&self) -> String {
        let date = &self.date;
        match self.state {
            State::Open => format!("Opened {date}"),
            State::Draft => format!("Draft, opened {date}"),
            State::Merged => format!("Merged {date}"),
            State::Closed => format!("Closed {date}"),
        }
    }
}

impl Project {
    pub fn list(&self, page: Page, number: usize, cancel: impl Fn() -> bool) -> Result<Listing> {
        self.validate()?;
        if page == Page::Branches {
            return self.branches(cancel);
        }
        const SIZE: usize = 30;
        let (state, limit) = match self.provider {
            GitHub => ("open", "per_page"),
            GitLab => ("opened", "per_page"),
            Forgejo => ("open", "limit"),
        };
        let url = format!(
            "{}?state={state}&{limit}={SIZE}&page={number}",
            self.reviews()
        );
        let reply = self.get(&url, &cancel)?;
        let items = reply.as_array().context("Expected a list of reviews")?;
        let rows = items.iter().map(|i| self.row(i)).collect::<Result<_>>()?;
        Ok(Listing {
            rows,
            more: items.len() == SIZE,
        })
    }

    fn row(&self, i: &Value) -> Result<Row> {
        let (number, user, from, to) = if self.provider == GitLab {
            (
                "iid",
                "/author/username",
                "/source_branch",
                "/target_branch",
            )
        } else {
            ("number", "/user/login", "/head/ref", "/base/ref")
        };
        let n = i[number].as_u64().context("No review number")?;
        let title = field(i, "/title")?.to_owned();
        let author = field(i, user).unwrap_or("unknown");
        let from = field(i, from).unwrap_or("deleted branch");
        let to = field(i, to).unwrap_or("?");
        let draft = if i["draft"] == true {
            "Draft   ·   "
        } else {
            ""
        };
        Ok(Row {
            target: Target::Review(n),
            title,
            detail: format!("{draft}{author}   ·   {from} → {to}"),
        })
    }

    fn reviews(&self) -> String {
        match self.provider {
            GitLab => format!(
                "projects/{}/merge_requests",
                self.path.replace('/', "%2F").replace('+', "%2B")
            ),
            GitHub | Forgejo => format!("repos/{}/pulls", self.path),
        }
    }

    pub(super) fn review(
        &self,
        number: u64,
        previous: Option<&Review>,
        cancel: &impl Fn() -> bool,
    ) -> Result<Review> {
        let reply = self.get(&format!("{}/{number}", self.reviews()), cancel)?;
        let title = field(&reply, "/title")?.to_owned();
        let gitlab = self.provider == GitLab;
        let [user, text] = if gitlab {
            ["/author/username", "/description"]
        } else {
            ["/user/login", "/body"]
        };
        let author = field(&reply, user).unwrap_or("unknown").to_owned();
        let description = field(&reply, text).unwrap_or_default().to_owned();
        let (state, date) = if reply["merged_at"].is_string() {
            (State::Merged, "/merged_at")
        } else if reply["closed_at"].is_string() {
            (State::Closed, "/closed_at")
        } else if reply["draft"] == true {
            (State::Draft, "/created_at")
        } else {
            (State::Open, "/created_at")
        };
        let date = field(&reply, date).unwrap_or_default();
        let date = date.split('T').next().unwrap_or_default().to_owned();
        if gitlab {
            let head = object(&reply, "/diff_refs/head_sha")
                .context("GitLab is still preparing the comparison")?;
            ensure!(
                head == field(&reply, "/sha")?,
                "GitLab is still updating the comparison"
            );
            return Ok(Review {
                title,
                author,
                state,
                date,
                description,
                branch: field(&reply, "/target_branch")?.into(),
                base: object(&reply, "/diff_refs/base_sha")?,
                tip: object(&reply, "/diff_refs/start_sha")?,
                head,
            });
        }
        let branch = field(&reply, "/base/ref")?.to_owned();
        let head = object(&reply, "/head/sha")?;
        let tip = object(&reply, "/base/sha")?;
        let base = if self.provider == Forgejo {
            object(&reply, "/merge_base")?
        } else if let Some(old) = previous
            && old.head == head
            && old.tip == tip
        {
            old.base.clone()
        } else {
            // GitHub returns the current target tip. Comparing it directly
            // would also show unrelated changes made since the split.
            let diff = self.get(
                &format!("repos/{}/compare/{tip}...{head}?per_page=1", self.path),
                cancel,
            )?;
            object(&diff, "/merge_base_commit/sha")?
        };
        Ok(Review {
            title,
            author,
            state,
            date,
            description,
            branch,
            head,
            base,
            tip,
        })
    }

    fn get(&self, route: &str, cancel: &impl Fn() -> bool) -> Result<Value> {
        let site = web_url(&self.instance)?;
        let host = &site[Position::BeforeHost..Position::AfterPort];
        let main = self.instance == self.provider.site();
        let cli = self.cli();
        let cwd = std::env::temp_dir();
        // These clients own their logins. Specify the host even when the
        // working directory or a default instance would suggest another one.
        if let Some(cli) = cli {
            let mut cmd = crate::command(cli);
            cmd.current_dir(&cwd)
                .args(["api", "--hostname", host, "--method", "GET", route]);
            self.isolate(&mut cmd);
            match request(&mut cmd, None, cancel) {
                Ok(out) if out.status.success() => return decode(&out.stdout),
                Err(e) if !main && e.is::<NotStarted>() => {
                    bail!("Install {cli} and run {cli} auth login --hostname {host}")
                }
                Ok(out) => {
                    let diagnostic = String::from_utf8_lossy(&out.stderr);
                    if let Some((_, status)) = diagnostic.split_once("HTTP ")
                        && let Some(code) = status.get(..3).and_then(|c| c.parse().ok())
                    {
                        return Err(api_error(host, code, &diagnostic, None));
                    }
                    if !main {
                        bail!(
                            "Could not reach {host} with {cli} · {} · Check {cli} auth login --hostname {host}",
                            complaint(&out)
                        );
                    }
                }
                Err(e) if !main => {
                    return Err(e.context(format!("Could not reach {host} with {cli}")));
                }
                _ => {}
            }
        }
        let base = match self.provider {
            GitHub if main => "https://api.github.com".to_owned(),
            GitHub => format!("{}/api/v3", self.instance),
            GitLab => format!("{}/api/v4", self.instance),
            Forgejo => format!("{}/api/v1", self.instance),
        };
        let mut cmd = crate::command("curl");
        cmd.current_dir(cwd).args([
            "-q",
            "--silent",
            "--show-error",
            "--write-out",
            "%{http_code}",
            "--globoff",
            "--connect-timeout",
            "6",
            "--max-time",
            "20",
            "--max-filesize",
            "16777216",
            "--url",
            &format!("{base}/{route}"),
        ]);
        let mut login = !main;
        loop {
            let input = if login {
                cmd.args(["--header", "@-"]);
                Some(self.authorization(host, cancel)?)
            } else {
                None
            };
            let bytes = answer(&mut cmd, input, cancel)
                .with_context(|| format!("Could not reach {host}"))?;
            let (body, status) = bytes.split_at(bytes.len().saturating_sub(3));
            let code = std::str::from_utf8(status)?.parse()?;
            match code {
                200..=299 => return decode(body),
                401 | 403 | 404 if self.provider == Forgejo && !login => login = true,
                _ => return Err(api_error(host, code, &String::from_utf8_lossy(body), cli)),
            }
        }
    }

    fn authorization(&self, host: &str, cancel: &impl Fn() -> bool) -> Result<Vec<u8>> {
        // Use the documented Git helper contract for this HTTPS project.
        // Never put credentials in an argument, URL, log or settings file.
        let mut helper = self.git(&std::env::temp_dir());
        helper.args(["-c", "credential.interactive=false", "credential", "fill"]);
        let input = format!("url={}.git\n\n", self.url());
        let credentials = answer(&mut helper, Some(input.into_bytes()), cancel);
        let password = (credentials.as_deref().ok())
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|s| s.lines().find_map(|s| s.strip_prefix("password=")))
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()));
        let Some(token) = password else {
            let reason = (credentials.err()).map_or_else(String::new, |e| format!(" · {e:#}"));
            bail!(
                "No HTTPS Git login for {host} · Configure a credential helper with a read token. An SSH key alone cannot list reviews{reason}"
            );
        };
        let header = if self.provider == GitLab {
            "PRIVATE-TOKEN:"
        } else {
            "Authorization: Bearer"
        };
        Ok(format!("{header} {token}\n").into_bytes())
    }
}

// GitHub answers 403 once the hourly allowance is used up, which is small
// without a login.
fn api_error(host: &str, code: u16, reply: &str, sign_in: Option<&str>) -> anyhow::Error {
    let login = sign_in.map(|cli| format!("Sign in with {cli} auth login --hostname {host}"));
    let limited = code == 403 && reply.to_ascii_lowercase().contains("rate limit");
    match code {
        _ if limited || code == 429 => {
            let login = login.map_or_else(String::new, |login| format!("{login} or "));
            anyhow::anyhow!("Request limit reached on {host} · {login}try again later")
        }
        401 | 403 | 404 => {
            let login = login.map_or_else(String::new, |login| format!(" · {login}"));
            anyhow::anyhow!(
                "Project or review unavailable on {host} (HTTP {code}) · Check the URL and your access{login}"
            )
        }
        _ => anyhow::anyhow!("{host} returned HTTP {code}"),
    }
}

fn decode(data: &[u8]) -> Result<Value> {
    serde_json::from_slice(data).context("The review server did not return valid JSON")
}

#[test]
fn a_used_up_allowance_is_not_a_missing_project() {
    let reply = r#"{"message":"API rate limit exceeded for 192.0.2.1."}"#;
    let error = |code, reply| api_error("github.com", code, reply, Some("gh")).to_string();
    assert!(error(403, reply).starts_with("Request limit reached"));
    assert!(error(403, "Resource not accessible").starts_with("Project or review unavailable"));
}
