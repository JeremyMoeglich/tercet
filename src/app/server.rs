//! Only an explicit open or page change talks to a host. Typing filters
//! the rows already in memory, even on a metered or private connection.
use super::*;
use crate::remote::{Link, Listing, Page, Project, Provider, Remote, Row, Source, State, Target};

// The most recent first page. It outlives the picker for a quick return.
pub(super) struct CachedPage {
    at: Instant,
    project: Project,
    page: Page,
    listing: Listing,
}

#[derive(Default)]
pub(super) struct Server {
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
        let words = Words::new(query);
        for (i, row) in self.rows.iter().enumerate() {
            if self.direct.as_ref().is_some_and(|r| r.target == row.target)
                || matches!(&row.target, Target::Branch(name) if name==query)
            {
                self.direct = None;
                self.matches.insert(0, i);
                continue;
            }
            // Both providers' ways to write it.
            let number = match row.target {
                Target::Review(n) => format!("#{n} !{n}"),
                _ => String::new(),
            };
            if words.matches([&*number, &row.title, &row.detail]) {
                self.matches.push(i);
            }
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

impl Session {
    pub fn pull_request(&self) -> Option<&crate::remote::PullRequest> {
        self.tracking.tip.as_ref()?.review.as_ref()
    }
}

impl App {
    pub(super) fn listing_received(&mut self, listing: Listing) {
        let s = &mut self.picker.server;
        // Never keep a large ref namespace.
        if s.loaded == 0
            && listing.rows.len() <= 1024
            && let Some(project) = &s.project
        {
            self.server_page = Some(CachedPage {
                at: Instant::now(),
                project: project.clone(),
                page: s.page,
                listing: listing.clone(),
            });
        }
        s.extend(listing, &self.picker.list.query);
    }

    pub(super) fn begin_server(&mut self) {
        if let Some(remote) = self.session.location.remote() {
            self.picker.server.project = Some(remote.project.clone());
            self.picker.server.page = if self.session.snapshot_only() {
                Page::Branches
            } else {
                Page::Reviews
            };
            self.fetch_listing(true);
        } else if let Some(root) = self.session.location.root() {
            self.picker.searching = true;
            self.jobs.remotes(root.into());
        }
    }

    // Discussions and checks stay on the page the server already has.
    pub(super) fn open_on_server(&self) {
        if let Some(remote) = self.session.location.remote() {
            self.open_web(&remote.url());
        }
    }

    pub(super) fn open_web(&self, address: &str) {
        let address = address.to_owned();
        self.jobs.hand_off(address.clone(), move || {
            crate::desktop::browse(&url::Url::parse(&address)?)
        });
    }

    // A previous choice applies to exactly this project URL. One domain
    // can serve multiple providers or installations under different paths.
    fn link_project(&self, link: &Link) -> anyhow::Result<Option<Project>> {
        let saved = self
            .server_page
            .iter()
            .map(|page| &page.project)
            .chain(self.places.projects());
        for project in saved {
            if link.provider.is_none_or(|kind| project.provider == kind)
                && project.url() == link.url
            {
                return Ok(Some(project.clone()));
            }
        }
        let Some(provider) = link.provider else {
            return Ok(None);
        };
        let project = link.project(provider, "")?;
        Ok((!project.ambiguous_root()).then_some(project))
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
                    self.picker.error = e.to_string();
                    return;
                }
                Ok(None) => {}
            }
        }
        self.show(Dialog::Server);
        self.set_remotes(vec![("Project".into(), link)]);
    }

    fn open_hosted(&mut self, ctx: &Context, remote: Remote, source: Option<Source>) {
        if let Err(e) = remote.validate() {
            self.picker.error = e.to_string();
        } else if let Some(source) = source {
            self.open_source(ctx, remote, source);
        } else {
            self.switch(ctx, Location::Remote { remote }, Switch::Open);
        }
    }

    fn open_source(&mut self, ctx: &Context, remote: Remote, source: Source) {
        self.close();
        // Reuse either side of the open review, including a renamed base file.
        // Following a source citation never changes a worktree.
        if let Target::Commit(id) = &remote.target
            && let Some(s) = &self.session.s
            && s.remote
                .as_ref()
                .is_some_and(|r| r.project == remote.project)
            && (s.right.as_ref() == Some(id)
                || s.revision(true) == Some(id) && s.path_key(&source.path, true).is_some())
        {
            self.read_source(source, s.right.as_ref() != Some(id));
            return;
        }
        if self.switch(ctx, Location::Remote { remote }, Switch::Open) {
            self.read_source(source, false);
        } else if let Some((_, Lookup::Handover(handover))) = &mut self.lookup {
            handover.request.source = Some(source);
        }
    }

    pub(super) fn read_source(&mut self, source: Source, base: bool) {
        let Some(s) = &self.session.s else {
            self.focus_after_scan = Some(Focus::Source(source));
            return;
        };
        if !base && source.folder(&s.files) {
            self.sidebar_hidden = false;
            self.refilter(|f| {
                f.all = true;
                f.query = match source.path.as_str() {
                    "" => String::new(),
                    path => format!("./{path}/"),
                };
            });
            return;
        }
        let path = source.path;
        if s.path_key(&path, base).is_none() {
            let message = format!("Path missing at this commit · {path}");
            self.warn(message);
            return;
        }
        if !base && !s.changes.contains_key(&path) && !self.session.list.all() {
            self.refilter(|f| {
                f.all = true;
                f.query.clear();
            });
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
        self.picker.server.remotes = list;
        if self.picker.server.remotes.is_empty() {
            self.dialog(Dialog::Places);
            self.picker.error =
                "No supported remote in this checkout. Paste a project or review URL.".into();
        } else {
            self.choose_remote(0);
        }
    }

    fn choose_remote(&mut self, index: usize) {
        self.jobs.cancel();
        self.picker.searching = false;
        self.picker.error.clear();
        self.picker.list.query.clear();
        let link = &self.picker.server.remotes[index].1;
        self.picker.server.index = index;
        self.picker.server.prefix.clear();
        self.picker.focus = true;
        self.picker.server.provider = link.provider;
        self.picker.server.project = None;
        // Otherwise ask for what is missing, along with any problem.
        if let Ok(Some(project)) = self.link_project(link) {
            self.picker.server.project = Some(project);
            self.fetch_listing(true);
        }
    }

    fn fetch_listing(&mut self, reset: bool) {
        let s = &mut self.picker.server;
        let Some(project) = s.project.clone() else {
            return;
        };
        if reset {
            self.picker.list.chosen = 0;
            self.picker.keys = ListKeys::default();
            self.picker.focus = true;
            s.rows.clear();
            s.filter(&self.picker.list.query);
            s.more = false;
            s.loaded = 0;
        }
        self.picker.error.clear();
        if reset
            && let Some(page) = &self.server_page
            && page.page == s.page
            && page.project == project
            && page.at.elapsed() < Duration::from_secs(30)
        {
            self.jobs.cancel();
            self.picker.searching = false;
            s.extend(page.listing.clone(), &self.picker.list.query);
            return;
        }
        self.picker.searching = true;
        self.jobs.listing(project, s.page, s.loaded + 1);
    }

    // A previous preview reads immutable commits, so a dropped document
    // can open from the object store before the next network check.
    pub(super) fn preview_ready(&mut self) {
        self.activate_place();
        if self.session.doc.is_none() && self.loading.is_none() {
            self.load(None);
        }
    }

    pub(super) fn server_toolbar(&mut self, ui: &mut Ui) {
        let Some(remote) = self.session.location.remote() else {
            return;
        };
        let pr = self.session.pull_request();
        let current = !self.session.tracking.outdated(&self.session.location);
        let commit = self.session.s.as_ref().and_then(|s| s.commit.as_ref());
        let target = commit.map_or_else(
            || remote.label().into(),
            |c| Name::commit(&c.subject, &c.id),
        );
        let room = ui.available_width() - 70.;
        let name = if let Some(pr) = pr {
            let title = format!("{}  {}", target.text, pr.title);
            // Whether it landed matters more than all of a long title.
            let state = match pr.state {
                State::Open => String::new(),
                state => format!("   ·   {}", state.name()),
            };
            let with_branch = format!("{title}{state}   →   {}", pr.branch);
            if current && measure(ui, &with_branch) <= room {
                with_branch
            } else {
                fit(ui, &title, room - measure(ui, &state)) + &state
            }
        } else {
            fit(ui, &target.text, room)
        };
        let title = (&*name, target.note(ui, room));
        let icon = if matches!(remote.target, Target::Review(_)) {
            Icon::GitPullRequest
        } else {
            Icon::Cloud
        };
        let browse = self
            .icons
            .dropdown(ui, icon, title, self.dialog == Some(Dialog::Server))
            .on_hover_ui(|ui| {
                if let Some(pr) = pr {
                    ui.strong(&pr.title);
                    if current {
                        ui.label(format!("Into {}", pr.branch));
                    }
                }
                if commit.is_some() {
                    self.session.about_commit(ui);
                } else {
                    self.session.endpoints(ui, Mode::Compare);
                }
                ui.label(remote.url());
                ui.label(hint(ui, "Browse on server", keys::SERVER));
            });
        self.comparison_popup(ui, &browse);
    }

    pub(super) fn server_picker(&mut self, ctx: &Context) {
        let mut close = false;
        let modal = list_modal(ctx, Id::unique("server")).show(ctx, |ui| {
            ui.set_width(picker_width(ctx, 690.));
            ui.horizontal(|ui| {
                let title = self.picker.server.project.as_ref().map_or_else(
                    || "Choose a server".into(),
                    |project| project.url().trim_start_matches("https://").to_owned(),
                );
                ui.label(RichText::new(fit(ui, &title, ui.available_width() - 120.)).strong())
                    .on_hover_text(title);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = self
                        .icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close   Esc")
                        .clicked();
                    if self.picker.server.project.is_some()
                        && (self
                            .icons
                            .button(ui, Icon::RefreshCw, "", false)
                            .on_hover_text(hint(ui, "Refresh list", keys::REFRESH))
                            .clicked()
                            || ui.input_mut(|i| keys::consume(i, keys::REFRESH)))
                    {
                        self.server_page = None;
                        self.fetch_listing(true);
                    }
                    if self.picker.searching {
                        spinner(ui, 18.);
                    }
                });
            });
            if self.picker.server.remotes.len() > 1 {
                let mut index = self.picker.server.index;
                ui.horizontal_wrapped(|ui| {
                    for (i, (name, link)) in self.picker.server.remotes.iter().enumerate() {
                        if button(ui, name, i == index)
                            .on_hover_text(&link.url)
                            .clicked()
                        {
                            index = i;
                        }
                    }
                });
                if index != self.picker.server.index {
                    self.choose_remote(index);
                }
            }
            let picked = if let Some(project) = self.picker.server.project.clone() {
                self.server_list(ui, project)
            } else {
                self.configure_host(ui)
            };
            if !self.picker.error.is_empty() {
                ui.add(Label::new(label(&self.picker.error, MINUS)).wrap());
            }
            picked
        });
        if close || modal.should_close() {
            self.close();
        } else if let Some(remote) = modal.inner {
            let source = self
                .picker
                .server
                .remotes
                .get_mut(self.picker.server.index)
                .and_then(|(_, link)| link.source.take());
            self.open_hosted(ctx, remote, source);
        }
    }

    fn configure_host(&mut self, ui: &mut Ui) -> Option<Remote> {
        let s = &mut self.picker.server;
        let (_, link) = s.remotes.get(s.index)?;
        ui.add(Label::new(label(&link.url, FG)).wrap());
        if link.provider.is_none() {
            ui.horizontal(|ui| {
                ui.label(label("Host runs", DIM));
                for provider in [Provider::GitHub, Provider::GitLab, Provider::Forgejo] {
                    if button(ui, provider.name(), s.provider == Some(provider)).clicked() {
                        s.provider = Some(provider);
                        self.picker.focus = true;
                    }
                }
            });
        }
        let provider = s.provider?;
        let mut project = link.project(provider, "");
        let choose_path = project.as_ref().is_ok_and(Project::ambiguous_root);
        if choose_path {
            ui.horizontal(|ui| {
                ui.label(label("GitLab installation path", DIM));
                let edit = query_field(&mut s.prefix)
                    .hint_text("Leave blank for the server root")
                    .desired_width(245.);
                search_field(ui, edit, std::mem::take(&mut self.picker.focus));
            });
            project = link.project(provider, &s.prefix);
        }
        let project = match project {
            Ok(p) => p,
            Err(e) => {
                ui.label(label(e.to_string(), MINUS));
                return None;
            }
        };
        if choose_path {
            ui.label(label(format!("Project   {}", project.path), DIM));
        }
        let open = if link.target.is_some() {
            "Continue"
        } else {
            "Browse project"
        };
        if button(ui, open, true).clicked() || ui.input(keys::enter) {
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
        let mut page = self.picker.server.page;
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
                .picker
                .server
                .remotes
                .get(self.picker.server.index)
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
            self.picker.searching = false;
            self.picker.error.clear();
            self.picker.server.project = None;
            self.picker.server.provider = Some(provider);
            self.picker.focus = true;
            self.picker.server.prefix = url::Url::parse(&project.instance)
                .map(|url| url.path().trim_end_matches('/').to_owned())
                .unwrap_or_default();
            self.picker.list.query.clear();
            return None;
        }
        if page != self.picker.server.page {
            self.picker.server.page = page;
            self.picker.list.query.clear();
            self.fetch_listing(true);
        }
        let s = &mut self.picker.server;
        let reviews = page == Page::Reviews;
        let hint = if reviews {
            "Filter loaded reviews, enter a number or paste a commit ID"
        } else {
            "Filter live branches or paste a commit ID"
        };
        let reset = std::mem::take(&mut self.picker.focus);
        let field = search_field(
            ui,
            query_field(&mut self.picker.list.query).hint_text(hint),
            reset,
        );
        if field.changed() {
            s.filter(&self.picker.list.query);
            self.picker.list.chosen = 0;
            self.picker.keys = ListKeys::default();
        }
        let count = s.matches.len() + usize::from(s.direct.is_some());
        if count == 0 && !self.picker.searching && self.picker.error.is_empty() {
            let message = if !self.picker.list.query.is_empty() {
                "No matches in loaded results"
            } else if reviews {
                "No open reviews"
            } else {
                "No branches"
            };
            ui.label(label(message, DIM));
        }
        ui.add_space(6.);
        const ROW: f32 = 48.;
        let room = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 78.).clamp(ROW, 480.);
        let keys = self.picker.keys.read(
            self.picker.searching && count == 0,
            picker_step(ui, field.id, (room / ROW) as usize),
            picker_enter(ui, field.id),
        );
        let mut target = None;
        let list = picker_list(
            ui,
            room,
            ROW,
            count,
            &mut self.picker.list.chosen,
            reset || field.changed() || keys.enter,
            keys.step,
        )
        .auto_shrink([false, false]);
        list.show_rows(ui, ROW, count, |ui, range| {
            for i in range {
                let row = s.row(i);
                let (rect, hit) = picker_row(ui, ROW);
                if hit.clicked() || (keys.enter && i == self.picker.list.chosen) {
                    target = Some(row.target.clone());
                }
                let ink = self.foil.row(
                    ui.painter(),
                    Surface::Picker,
                    rect,
                    (self.picker.list.chosen == i).then_some(hit.id),
                    self.hover_rows && hit.hovered(),
                );
                let rect = rect.shrink2(vec2(9., 0.));
                let title = if let Target::Review(n) = row.target {
                    format!("{}{n}     {}", provider.prefix(), row.title)
                } else {
                    row.title.clone()
                };
                let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
                picker_details(
                    ui,
                    self.hover_rows.then_some(hit),
                    rect,
                    &ink,
                    &title,
                    &row.detail,
                );
            }
        });
        let mut more = false;
        if count > 0 || s.more {
            ui.add_space(7.);
            ui.horizontal(|ui| {
                if s.more && !self.picker.searching {
                    more = button(ui, "Load more", false).clicked();
                }
                if s.more {
                    ui.label(label(format!("{} loaded", s.rows.len()), DIM));
                } else if count > 0 {
                    ui.label(label(
                        format!("{} of {count}", self.picker.list.chosen + 1),
                        DIM,
                    ));
                }
                if count > 0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(label("Enter   Preview", DIM));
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
