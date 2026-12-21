//! Only an explicit open or page change talks to a host. Typing filters
//! the rows already in memory, even on a metered or private connection.
use super::*;
use crate::remote::{Link, Listing, Page, Project, Provider, Remote, Row, Source, Target};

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
    direct: Option<Row>,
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
        let query = query.trim();
        // Direct lookups participate in the same list as loaded results.
        // An exact hit replaces the lookup, so Enter always follows the cursor.
        self.direct = if crate::git::oid(query) {
            Some(Row {
                target: Target::Commit(query.to_ascii_lowercase()),
                title: format!("Commit {query}"),
                detail: "Compare with its parent".into(),
            })
        } else if self.page == Page::Reviews {
            query
                .trim_start_matches(['!', '#'])
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| Row {
                    target: Target::Review(n),
                    title: "Look up by number".into(),
                    detail: "Includes closed reviews".into(),
                })
        } else {
            None
        };
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        for (i, row) in self.rows.iter().enumerate() {
            if self.direct.as_ref().is_some_and(|r| r.target == row.target)
                || matches!(&row.target, Target::Branch(name) if name==query)
            {
                self.direct = None;
                self.matches.insert(0, i);
                continue;
            }
            if !words.is_empty() {
                let text = match row.target {
                    Target::Review(n) => format!("{n} {} {}", row.title, row.detail),
                    _ => format!("{} {}", row.title, row.detail),
                }
                .to_lowercase();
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

    fn row(&self, i: usize) -> &Row {
        match &self.direct {
            Some(direct) if i == 0 => direct,
            Some(_) => &self.rows[self.matches[i - 1]],
            None => &self.rows[self.matches[i]],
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

    // A previous choice applies to exactly this project URL. One domain
    // can serve multiple providers or installations under different paths.
    fn link_project(&self, link: &Link) -> anyhow::Result<Option<Project>> {
        let saved = self
            .server
            .cache
            .iter()
            .map(|page| &page.project)
            .chain(self.scopes.projects());
        for project in saved {
            if link.provider.is_none_or(|kind| project.provider == kind)
                && project.url() == link.url
            {
                return Ok(Some(project.clone()));
            }
        }
        match link.provider {
            None => Ok(None),
            Some(Provider::GitLab) if !link.url.starts_with("https://gitlab.com/") => Ok(None),
            Some(provider) => link.project(provider, "").map(Some),
        }
    }

    pub(super) fn open_link(&mut self, ctx: &Context, link: Link) {
        if let Some(target) = &link.target {
            match self.link_project(&link) {
                Ok(Some(project)) => {
                    return self.open_hosted(
                        ctx,
                        Remote {
                            project,
                            target: target.clone(),
                        },
                        link.source,
                    );
                }
                Err(e) => {
                    self.search_error = e.to_string();
                    return;
                }
                Ok(None) => {}
            }
        }
        self.close();
        self.dialog = Some(Dialog::Server);
        self.set_remotes(vec![("Project".into(), link)]);
    }

    fn open_hosted(&mut self, ctx: &Context, remote: Remote, source: Option<Source>) {
        if let Err(e) = remote.validate() {
            self.search_error = e.to_string();
        } else if let Some(source) = source {
            self.open_source(ctx, remote, source);
        } else if self.review.location.comparison().is_some() {
            self.start_checkout(crate::checkout::Goal::Hosted(remote), None);
        } else {
            self.switch(ctx, Location::Remote { remote }, false);
        }
    }

    fn open_source(&mut self, ctx: &Context, remote: Remote, source: Source) {
        self.close();
        // Reuse either side of the open review, including a renamed base file.
        // Following a source citation never changes a worktree.
        if let Target::Commit(id) = &remote.target
            && let Some(s) = &self.review.s
            && s.remote
                .as_ref()
                .is_some_and(|r| r.project == remote.project)
            && (s.right.as_ref() == Some(id) || &s.left == id)
        {
            self.read_source(source, s.right.as_ref() != Some(id));
            return;
        }
        self.switch(ctx, Location::Remote { remote }, false);
        if self.review.s.is_some() {
            self.read_source(source, false);
        } else {
            self.focus_after_scan = Some(Focus::Source(source));
        }
    }

    pub(super) fn read_source(&mut self, source: Source, base: bool) {
        let Some(s) = &self.review.s else { return };
        let path = source.path;
        let present = s.files.binary_search(&path).is_ok();
        let change = s.changes.get(&path);
        let exists = if base {
            change.map_or(present, |c| c.kind != 'A' && c.old.is_none())
                || s.changes.values().any(|c| c.old.as_ref() == Some(&path))
        } else {
            present
        };
        if !exists {
            let message = format!("File missing at this commit · {path}");
            if self.review.current.is_some() {
                self.lookup = Some(Lookup {
                    word: String::new(),
                    message: Some(message),
                    since: Instant::now(),
                });
            } else {
                self.problem = message;
            }
            return;
        }
        if !base && change.is_none() && !self.review.filter.all {
            self.review.filter.clear();
            self.show_all(true);
        }
        let mode = if base { Mode::Previous } else { Mode::Current };
        let mut hit = Hit::file(path);
        hit.base = base;
        let jump = source.lines.map(|(first, last)| {
            hit.line = Some(first);
            Jump::Lines {
                side: usize::from(!base),
                first,
                last,
            }
        });
        self.open_at(hit, mode, jump);
    }

    pub(super) fn set_remotes(&mut self, list: Vec<(String, Link)>) {
        self.server.remotes = list;
        if self.server.remotes.is_empty() {
            self.dialog(Dialog::Scopes);
            self.search_error =
                "No supported remote in this checkout. Paste a project or review URL.".into();
        } else {
            self.choose_remote(0);
        }
    }

    fn choose_remote(&mut self, index: usize) {
        self.jobs.cancel();
        self.searching = false;
        self.search_error.clear();
        self.query.clear();
        let link = &self.server.remotes[index].1;
        self.server.index = index;
        self.server.prefix.clear();
        self.server.provider = link.provider;
        self.server.project = None;
        match self.link_project(link) {
            Ok(Some(project)) => {
                self.server.project = Some(project);
                self.fetch_listing(true);
            }
            Err(e) => self.search_error = e.to_string(),
            _ => {}
        }
    }

    fn fetch_listing(&mut self, reset: bool) {
        let s = &mut self.server;
        let Some(project) = s.project.clone() else {
            return;
        };
        if reset {
            self.chosen = 0;
            self.open_on_result = false;
            self.focus = true;
            s.rows.clear();
            s.filter(&self.query);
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
                let tip = self.review.tracking.tip.as_ref()?.as_ref().ok()?;
                (self.review.location.comparison() == Some(&tip.comparison))
                    .then_some(tip.review.as_ref()?)
            });
        let instance = remote.project.instance.trim_start_matches("https://");
        let project = if self.review.location.root().is_none() {
            format!("Preview · {instance}")
        } else if compact {
            remote.project.path.clone()
        } else {
            format!("{instance}/{}", remote.project.path)
        };
        let room = ui.available_width() - 170.;
        let name = if matches!(remote.target, Target::Commit(_)) {
            navigation::fit(ui, &project, room)
        } else {
            let target = if !compact && let Some(pr) = pr {
                format!("{} → {}", remote.label(), short(&pr.branch, 22))
            } else {
                remote.label()
            };
            navigation::fit_pair(ui, &project, "   ·   ", &target, room)
        };
        let icon = if matches!(remote.target, Target::Review(_)) {
            Icon::GitPullRequest
        } else {
            Icon::Cloud
        };
        let browse = self
            .icons
            .dropdown(ui, icon, &name, true)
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
            });
        if let Some(head) = head
            && self
                .icons
                .button(
                    ui,
                    Icon::GitCommitHorizontal,
                    crate::git::ref_label(head),
                    false,
                )
                .on_hover_text(format!("{head}\nCommit details"))
                .clicked()
        {
            self.open_log(crate::history::Request::Commit(head.into()));
        }
        self.comparison_popup(ui, &browse);
    }

    pub(super) fn server_picker(&mut self, ctx: &Context) {
        let mut close = false;
        let modal = list_modal(ctx, Id::unique("server")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 90.).min(690.));
            ui.horizontal(|ui| {
                let title = self.server.project.as_ref().map_or_else(
                    || "Choose a server".into(),
                    |project| project.url().trim_start_matches("https://").to_owned(),
                );
                ui.label(
                    RichText::new(navigation::fit(ui, &title, ui.available_width() - 120.))
                        .strong(),
                )
                .on_hover_text(title);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = self
                        .icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close   Esc")
                        .clicked();
                    if self.server.project.is_some()
                        && (self
                            .icons
                            .button(ui, Icon::RefreshCw, "", false)
                            .on_hover_text(hint(ui, "Refresh list", keys::REFRESH))
                            .clicked()
                            || ui.input_mut(|i| i.consume_shortcut(&keys::REFRESH)))
                    {
                        self.server.cache = None;
                        self.fetch_listing(true);
                    }
                    if self.searching {
                        ui.spinner();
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
            let picked = if let Some(project) = self.server.project.clone() {
                self.server_list(ui, project)
            } else {
                self.configure_host(ui)
            };
            if !self.search_error.is_empty() {
                ui.add(Label::new(label(&self.search_error, MINUS)).wrap());
            }
            picked
        });
        if let Some(remote) = modal.inner {
            let source = self
                .server
                .remotes
                .get_mut(self.server.index)
                .and_then(|(_, link)| link.source.take());
            self.open_hosted(ctx, remote, source);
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
            "Continue"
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
        let mut configure = false;
        ui.horizontal(|ui| {
            for (p, icon, name) in [
                (Page::Reviews, Icon::GitPullRequest, provider.review_name()),
                (Page::Branches, Icon::GitBranch, "Branches"),
            ] {
                if self.icons.button(ui, icon, name, page == p).clicked() {
                    page = p;
                }
            }
            if self
                .server
                .remotes
                .get(self.server.index)
                .is_some_and(|(_, l)| l.provider.is_none())
            {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    configure = button(ui, format!("{}…", provider.name()), false)
                        .on_hover_text("Change provider or installation path")
                        .clicked();
                });
            }
        });
        if configure {
            self.jobs.cancel();
            self.searching = false;
            self.search_error.clear();
            self.server.project = None;
            self.server.provider = Some(provider);
            self.server.prefix = url::Url::parse(&project.instance)
                .map(|url| url.path().trim_end_matches('/').to_owned())
                .unwrap_or_default();
            self.query.clear();
            return None;
        }
        if page != self.server.page {
            self.server.page = page;
            self.query.clear();
            self.fetch_listing(true);
        }
        let s = &mut self.server;
        let reviews = page == Page::Reviews;
        let hint = if reviews {
            "Filter loaded reviews, enter a number or paste a commit ID"
        } else {
            "Filter live branches or paste a commit ID"
        };
        let field = ui.add(query_field(&mut self.query).hint_text(hint));
        let reset = std::mem::take(&mut self.focus);
        if reset {
            field.request_focus();
        }
        if field.changed() {
            s.filter(&self.query);
            self.chosen = 0;
            self.open_on_result = false;
        }
        let count = s.matches.len() + usize::from(s.direct.is_some());
        let enter = ui.input(|i| i.key_pressed(Key::Enter))
            || (!self.searching && std::mem::take(&mut self.open_on_result));
        if count == 0 {
            self.open_on_result = enter && self.searching;
            if !self.searching && self.search_error.is_empty() {
                let message = if !self.query.is_empty() {
                    "No matches in loaded results"
                } else if reviews {
                    "No open reviews"
                } else {
                    "No branches"
                };
                ui.label(label(message, DIM));
            }
        }
        ui.add_space(6.);
        const ROW: f32 = 48.;
        let room = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 78.).clamp(ROW, 480.);
        let height = ROW * (room / ROW).floor().min(count as f32);
        let mut target = None;
        let list = picker_list(
            ui,
            height,
            ROW,
            count,
            &mut self.chosen,
            reset || field.changed() || enter,
        )
        .auto_shrink([false, false]);
        list.show_rows(ui, ROW, count, |ui, range| {
            for i in range {
                let row = s.row(i);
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
                let rect = rect.shrink2(vec2(9., 0.));
                let title = if let Target::Review(n) = row.target {
                    format!("{}{n}     {}", provider.prefix(), row.title)
                } else {
                    row.title.clone()
                };
                let p = ui.painter().with_clip_rect(rect);
                let show = |y, text: &str, color| {
                    let display = navigation::fit(ui, text, rect.width());
                    p.text(
                        rect.left_top() + vec2(0., y),
                        Align2::LEFT_CENTER,
                        &display,
                        FontId::proportional(13.),
                        color,
                    );
                    display != text
                };
                let clipped = show(14., &title, ink.fg) | show(33., &row.detail, ink.dim);
                let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
                if clipped {
                    hit.on_hover_text(format!("{title}\n{}", row.detail));
                }
            }
        });
        let mut more = false;
        if count > 0 || s.more {
            ui.add_space(7.);
            ui.horizontal(|ui| {
                if s.more && !self.searching {
                    more = button(ui, "Load more", false).clicked();
                }
                if s.more {
                    ui.label(label(format!("{} loaded", s.rows.len()), DIM));
                } else if count > 0 {
                    ui.label(label(format!("{} of {count}", self.chosen + 1), DIM));
                }
                if count > 0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(label(
                            if self.review.location.comparison().is_some() {
                                "Enter   Choose worktree or preview"
                            } else {
                                "Enter   Preview"
                            },
                            DIM,
                        ));
                    });
                }
            });
        }
        if more {
            self.fetch_listing(false);
        }
        target.map(|target| Remote { project, target })
    }
}
