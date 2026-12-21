//! Only an explicit open or page change talks to a host. Typing filters
//! the rows already in memory, even on a metered or private connection.
use super::*;
use crate::remote::{Link, Listing, Page, Project, Provider, Remote, Row, Target};

struct CachedPage {
    at: Instant,
    project: Project,
    page: Page,
    listing: Listing,
}

#[derive(Default)]
pub(super) struct Server {
    cache: Option<CachedPage>,
    remotes: Vec<(String, Link)>,
    index: usize,
    provider: Option<Provider>,
    prefix: String,
    project: Option<Project>,
    page: Page,
    rows: Vec<Row>,
    matches: Vec<usize>,
    more: bool,
    loaded: usize,
}

impl Server {
    pub fn clear(&mut self) {
        *self = Self {
            cache: self.cache.take(),
            ..Default::default()
        };
    }

    pub fn received(&mut self, listing: Listing, query: &str) {
        // Only the most recent first page, never a large ref namespace.
        if self.loaded == 0
            && listing.rows.len() <= 1024
            && let Some(project) = &self.project
        {
            self.cache = Some(CachedPage {
                at: Instant::now(),
                project: project.clone(),
                page: self.page,
                listing: listing.clone(),
            });
        }
        self.extend(listing, query);
    }

    fn extend(&mut self, listing: Listing, query: &str) {
        self.rows.extend(listing.rows);
        self.more = listing.more;
        self.loaded += 1;
        self.filter(query);
    }

    fn filter(&mut self, query: &str) {
        self.matches.clear();
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        for (i, row) in self.rows.iter().enumerate() {
            if !words.is_empty() {
                let n = if let Target::Review(n) = row.target {
                    n.to_string()
                } else {
                    String::new()
                };
                let text = format!("{n} {} {}", row.title, row.detail).to_lowercase();
                if !words
                    .iter()
                    .all(|q| text.contains(q.trim_start_matches(['!', '#'])))
                {
                    continue;
                }
            }
            self.matches.push(i);
        }
    }
}

impl App {
    pub(super) fn begin_server(&mut self) {
        if let Some(remote) = self.review.location.remote() {
            self.server.project = Some(remote.project.clone());
            self.server.page = if self.review.location.snapshot_only() {
                Page::Branches
            } else {
                Page::Reviews
            };
            self.fetch_listing(true);
        } else if let Some(root) = self.review.location.root() {
            self.searching = true;
            self.jobs.remotes(root.into());
        }
    }

    pub(super) fn server_branches(&mut self) {
        self.dialog(Dialog::Server);
        self.server.page = Page::Branches;
    }

    pub(super) fn open_link(&mut self, ctx: &Context, link: Link) {
        if link.target.is_some()
            && let Some(provider) = link.provider
            && (provider != Provider::GitLab || link.url.starts_with("https://gitlab.com/"))
        {
            match link.remote("") {
                Ok(remote) => self.open_hosted(ctx, remote),
                Err(e) => self.search_error = e.to_string(),
            }
        } else {
            self.close();
            self.dialog = Some(Dialog::Server);
            self.set_remotes(vec![("Project".into(), link)]);
        }
    }

    pub(super) fn set_remotes(&mut self, list: Vec<(String, Link)>) {
        self.server.remotes = list;
        if self.server.remotes.is_empty() {
            self.search_error =
                "No hosted Git remote here. Paste a project or review URL in Open scope (Ctrl+O)."
                    .into();
        } else {
            self.choose_remote(0);
        }
    }

    fn choose_remote(&mut self, index: usize) {
        self.jobs.cancel();
        self.searching = false;
        self.search_error.clear();
        let server = &mut self.server;
        server.index = index;
        server.prefix.clear();
        server.project = None;
        let link = &server.remotes[index].1;
        server.provider = link.provider;
        if let Some(provider) = link.provider
            && link.target.is_none()
        {
            match link.project(provider, "") {
                Ok(project) => {
                    server.project = Some(project);
                    self.fetch_listing(true);
                }
                Err(e) => self.search_error = e.to_string(),
            }
        }
    }

    fn fetch_listing(&mut self, reset: bool) {
        let s = &mut self.server;
        let Some(project) = s.project.clone() else {
            return;
        };
        if reset {
            self.chosen = 0;
            self.query.clear();
            self.focus = true;
            s.rows.clear();
            s.matches.clear();
            s.more = false;
            s.loaded = 0;
        }
        self.search_error.clear();
        if reset
            && let Some(page) = &s.cache
            && page.page == s.page
            && page.project == project
            && page.at.elapsed() < Duration::from_secs(30)
        {
            self.jobs.cancel();
            self.searching = false;
            s.extend(page.listing.clone(), &self.query);
            return;
        }
        self.searching = true;
        self.jobs.listing(project, s.page, s.loaded + 1);
    }

    pub(super) fn server_toolbar(&mut self, ui: &mut Ui, compact: bool) {
        let Some(remote) = self.review.location.remote() else {
            return;
        };
        let snapshot = self.review.s.as_ref();
        let head = snapshot.and_then(|s| s.right.as_deref());
        let pr = snapshot
            .and_then(|s| s.remote.as_ref()?.review.as_ref())
            .or_else(|| {
                let tip = self.tracking.tip.as_ref()?.as_ref().ok()?;
                (self.review.location.comparison() == Some(&tip.comparison))
                    .then_some(tip.review.as_ref()?)
            });
        let project = if self.review.location.root().is_some() {
            remote
                .project
                .url()
                .trim_start_matches("https://")
                .to_owned()
        } else {
            format!(
                "Preview · {}",
                remote.project.instance.trim_start_matches("https://")
            )
        };
        let host = short(&project, if compact { 16 } else { 34 });
        let mut name = if matches!(remote.target, Target::Commit(_)) {
            host.to_string()
        } else {
            format!(
                "{host}   ·   {}",
                short(&remote.label(), if compact { 14 } else { 32 })
            )
        };
        if let Some(pr) = pr
            && !compact
        {
            name.push_str(&format!(" → {}", short(&pr.branch, 22)));
        }
        let icon = if matches!(remote.target, Target::Review(_)) {
            Icon::GitPullRequest
        } else {
            Icon::Cloud
        };
        let browse = self
            .icons
            .button(ui, icon, &name, true)
            .on_hover_ui(|ui| {
                if let Some(pr) = pr {
                    ui.strong(&pr.title);
                }
                ui.label(remote.url());
                if let Some(s) = snapshot
                    && let Some(head) = head
                {
                    if !self.review.location.snapshot_only() {
                        ui.label(label(format!("Base   {}", s.left), DIM));
                    }
                    ui.label(label(format!("Head   {head}"), DIM));
                }
                ui.label(hint(ui, "Browse on server", keys::SERVER));
            })
            .clicked();
        let mut details = false;
        if let Some(head) = head {
            details = self
                .icons
                .button(
                    ui,
                    Icon::GitCommitHorizontal,
                    crate::git::ref_label(head),
                    false,
                )
                .on_hover_text(format!("{head}\nCommit details"))
                .clicked();
        }
        if self
            .icons
            .button(ui, Icon::Copy, "", false)
            .on_hover_text("Copy server link")
            .clicked()
        {
            ui.ctx().copy_text(remote.url());
        }
        if browse {
            self.dialog(Dialog::Server);
        } else if details && let Some(id) = head {
            self.open_log(crate::history::Request::Commit(id.into()));
        } else if snapshot.is_some()
            && self
                .icons
                .button(ui, Icon::ListClock, "", false)
                .on_hover_text(hint(ui, self.review.history_title(), keys::COMMITS))
                .clicked()
        {
            self.open_log(crate::history::Request::Range);
        }
    }

    pub(super) fn server_picker(&mut self, ctx: &Context) {
        let mut close = false;
        let modal = picker_modal(Id::unique("server")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 90.).min(690.));
            ui.horizontal(|ui| {
                ui.label(RichText::new("On server").size(17.).strong());
                if self.searching {
                    ui.spinner();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = self
                        .icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close   Esc")
                        .clicked();
                    if self.server.project.is_some()
                        && self
                            .icons
                            .button(ui, Icon::RefreshCw, "", false)
                            .on_hover_text("Refresh list")
                            .clicked()
                    {
                        self.server.cache = None;
                        self.fetch_listing(true);
                    }
                });
            });
            if self.server.remotes.len() > 1 {
                let mut index = self.server.index;
                ui.horizontal_wrapped(|ui| {
                    for (i, (name, link)) in self.server.remotes.iter().enumerate() {
                        if button(ui, name, i == index)
                            .on_hover_text(&link.url)
                            .clicked()
                        {
                            index = i;
                        }
                    }
                });
                if index != self.server.index {
                    self.choose_remote(index);
                }
            }
            if !self.search_error.is_empty() {
                ui.add(Label::new(label(&self.search_error, MINUS)).wrap());
            }
            if let Some(project) = self.server.project.clone() {
                ui.add(Label::new(label(project.url(), DIM)).truncate())
                    .on_hover_text(project.url());
                ui.add_space(6.);
                self.server_list(ui, project)
            } else {
                self.configure_host(ui)
            }
        });
        if let Some(remote) = modal.inner {
            self.open_hosted(ctx, remote);
        } else if close || modal.should_close() {
            self.close();
        }
    }

    fn configure_host(&mut self, ui: &mut Ui) -> Option<Remote> {
        let s = &mut self.server;
        let (_, link) = s.remotes.get(s.index)?;
        ui.add(Label::new(label(&link.url, FG)).wrap());
        if link.provider.is_none() {
            ui.horizontal(|ui| {
                ui.label(label("Host runs", DIM));
                for provider in [Provider::GitHub, Provider::GitLab, Provider::Forgejo] {
                    if button(ui, provider.name(), s.provider == Some(provider)).clicked() {
                        s.provider = Some(provider);
                    }
                }
            });
        }
        let provider = s.provider?;
        if provider == Provider::GitLab {
            ui.horizontal(|ui| {
                ui.label(label("Installation path", DIM));
                ui.add(
                    TextEdit::singleline(&mut s.prefix)
                        .hint_text("Optional, e.g. /gitlab")
                        .margin(6),
                );
            });
        }
        let project = match link.project(provider, &s.prefix) {
            Ok(p) => p,
            Err(e) => {
                ui.label(label(e.to_string(), MINUS));
                return None;
            }
        };
        let open = if link.target.is_some() {
            "Open on server"
        } else {
            "Browse project"
        };
        if button(ui, open, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
            if let Some(target) = &link.target {
                return Some(Remote {
                    project,
                    target: target.clone(),
                });
            }
            s.project = Some(project);
            self.fetch_listing(true);
        }
        None
    }

    fn server_list(&mut self, ui: &mut Ui, project: Project) -> Option<Remote> {
        let mut page = self.server.page;
        let provider = project.provider;
        ui.horizontal(|ui| {
            for (p, icon, name) in [
                (Page::Reviews, Icon::GitPullRequest, provider.review_name()),
                (Page::Branches, Icon::GitBranch, "Branches"),
            ] {
                if self.icons.button(ui, icon, name, page == p).clicked() {
                    page = p;
                }
            }
        });
        if page != self.server.page {
            self.server.page = page;
            self.fetch_listing(true);
        }
        let s = &mut self.server;
        let reviews = page == Page::Reviews;
        let hint = if reviews {
            "Filter loaded reviews, enter a number or paste a commit ID"
        } else {
            "Filter live branches or paste a commit ID"
        };
        let field = ui.add(
            TextEdit::singleline(&mut self.query)
                .desired_width(ui.available_width())
                .margin(7)
                .hint_text(hint),
        );
        let reset = std::mem::take(&mut self.focus);
        if reset {
            field.request_focus();
        }
        if field.changed() {
            s.filter(&self.query);
            self.chosen = 0;
        }
        ui.add_space(6.);
        let q = self.query.trim();
        let direct = if crate::git::oid(q) {
            Some(Target::Commit(q.to_ascii_lowercase()))
        } else if reviews {
            q.trim_start_matches(['!', '#'])
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .map(Target::Review)
        } else {
            None
        };
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        if let Some(target) = direct {
            let remote = Remote {
                project: project.clone(),
                target,
            };
            if enter || button(ui, format!("Open {}    Enter", remote.label()), true).clicked() {
                return Some(remote);
            }
        }
        let count = s.matches.len();
        let height = (ui.ctx().content_rect().height() - 300.).clamp(115., 410.);
        let mut target = None;
        const ROW: f32 = 50.;
        if count == 0 {
            ui.set_min_height(height + 148.);
            if !self.searching && self.search_error.is_empty() {
                let name = if !q.is_empty() {
                    "No matches in loaded results"
                } else if reviews {
                    "No open reviews"
                } else {
                    "No branches"
                };
                ui.label(label(name, DIM));
            }
        } else {
            let list = picker_list(
                ui,
                height,
                ROW,
                count,
                &mut self.chosen,
                reset || field.changed(),
            )
            .auto_shrink([false, false]);
            list.show_rows(ui, ROW, count, |ui, range| {
                for i in range {
                    let row = &s.rows[s.matches[i]];
                    let (rect, hit) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                    if hit.clicked() || (enter && i == self.chosen) {
                        target = Some(row.target.clone());
                    }
                    let ink = self.foil.row(
                        ui.painter(),
                        Surface::Picker,
                        rect,
                        self.chosen == i,
                        hit.hovered(),
                    );
                    let p = ui.painter().with_clip_rect(rect.shrink2(vec2(8., 0.)));
                    let title = if let Target::Review(n) = row.target {
                        format!("{}{n}     {}", provider.prefix(), row.title)
                    } else {
                        row.title.clone()
                    };
                    p.text(
                        rect.left_top() + vec2(9., 15.),
                        Align2::LEFT_CENTER,
                        &title,
                        FontId::proportional(14.),
                        ink.fg,
                    );
                    p.text(
                        rect.left_top() + vec2(9., 35.),
                        Align2::LEFT_CENTER,
                        &row.detail,
                        FontId::proportional(12.),
                        ink.dim,
                    );
                    hit.on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(title);
                }
            });
        }
        ui.add_space(6.);
        let mut more = false;
        ui.horizontal(|ui| {
            if s.more && !self.searching {
                more = button(ui, "Load more", false).clicked();
            }
            ui.label(label(
                format!(
                    "{} loaded   ·   {}",
                    s.rows.len(),
                    if self.review.worktree().is_some() {
                        "Choose a worktree or preview after selecting"
                    } else {
                        "Read-only preview"
                    }
                ),
                DIM,
            ));
        });
        if more {
            self.fetch_listing(false);
        }
        target.map(|target| Remote { project, target })
    }
}
