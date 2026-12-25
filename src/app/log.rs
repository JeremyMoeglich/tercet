use super::*;
use crate::{
    document::media::Frames,
    git::Counts,
    history::{Commit, Page, Request},
    language::Purpose,
    links, markdown, marks,
    remote::{Provider, PullRequest, State, Target},
    work::Work,
};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

const ROW_HEIGHT: f32 = 52.;
const FILE_HEIGHT: f32 = 24.;
const LIST_HEIGHT: f32 = 268.;
const FOOTER: f32 = 51.;
const WIDTH: f32 = 1000.;
// Authors break their lines at 72 characters.
const MESSAGE: f32 = 575.;
const REVIEW: &str = "Description and commits";

#[derive(Default)]
pub(super) struct Log {
    title: String,
    request: Request,
    snapshot: Option<Arc<Snapshot>>,
    // Whether this list still belongs to the comparison a commit returns to.
    continues: bool,
    // Until the reader moves.
    select: Option<Start>,
    page: Page,
    usual_author: Option<String>,
    reviewed: HashSet<String>,
    // In order, with those that only changed the text at the end.
    matches: Vec<usize>,
    text: Work<Result<Changed, String>>,
    text_listed: bool,
    files: HashMap<String, Work<Option<Files>>>,
    reading: Option<String>,
    height: f32,
    review: Option<Review>,
}

// A hosted review leads the list of its commits, as a row without an ID.
struct Review {
    about: PullRequest,
    url: String,
    server: &'static str,
    label: String,
    description: markdown::Preview,
}

impl Review {
    fn row(&self) -> Commit {
        let about = &self.about;
        let mut row = Commit {
            author: about.author.clone(),
            subject: format!("{}  {}", self.label, about.title),
            body: about.description.clone(),
            ..Default::default()
        };
        row.date.full = about.status();
        row
    }

    // Returns the address of a link that was clicked.
    fn details(&mut self, ui: &mut Ui, icons: &Icons, frames: &mut Frames) -> Option<String> {
        let about = &self.about;
        let title = Label::new(RichText::new(&about.title).strong().size(16.)).selectable(true);
        // Leave room for the description in a small window.
        ui.add(match ui.available_height() < LIST_HEIGHT {
            true => title.truncate(),
            false => title.wrap(),
        });
        let branch = match about.state {
            State::Merged => format!("{} into {}", about.status(), about.branch),
            _ => format!("{}    ·    Into {}", about.status(), about.branch),
        };
        let about = label(format!("{}    ·    {branch}", about.author), DIM);
        ui.add(Label::new(about).wrap());
        let action =
            self.description
                .show(ui, icons, &mut Default::default(), frames, &mut None, false);
        let link = match action? {
            markdown::Action::Look(link) => link.name().to_owned(),
            markdown::Action::Follow => self.description.links()?.name().to_owned(),
            markdown::Action::Open(links::Target::Url(url)) => url.into(),
            _ => return None,
        };
        let page = url::Url::parse(&self.url).ok()?;
        page.join(&link).ok().map(Into::into)
    }
}

// Which commit a list opens on.
#[derive(Clone)]
enum Start {
    At(String),
    // This one has been reviewed.
    After(String),
    Oldest,
}

struct Changed {
    rows: Vec<Commit>,
    reviewed: HashSet<String>,
}

struct Files {
    list: Vec<(String, Option<Counts>)>,
    total: Counts,
}

impl Files {
    fn read(root: &Path, base: &str, id: &str, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Self> {
        // A shallow history lacks the parent of its oldest commit.
        let s = crate::git::touched(root, base, id, cancel).ok()?;
        let mut stats = crate::overlap::count(&s, cancel).ok()?;
        let files = s.changes.into_keys();
        let mut list: Vec<_> = files
            .map(|path| {
                let counts = stats.remove(&path);
                (path, counts)
            })
            .collect();
        list.sort_by_cached_key(|(path, counts)| tree::by_size(path, *counts));
        let mut total = Counts::default();
        for counts in list.iter().filter_map(|(_, counts)| *counts) {
            total.plus += counts.plus;
            total.minus += counts.minus;
        }
        Some(Self { list, total })
    }

    fn label(&self) -> String {
        match self.list.len() {
            0 => "No changes".into(),
            1 => "1 file".into(),
            n => format!("{n} files"),
        }
    }
}

impl Log {
    fn changed(&self) -> &[Commit] {
        match self.text.get() {
            Some(Ok(changed)) => &changed.rows,
            _ => &[],
        }
    }

    fn row(&self, index: usize) -> &Commit {
        let i = self.matches[index];
        let loaded = &self.page.rows;
        loaded
            .get(i)
            .unwrap_or_else(|| &self.changed()[i - loaded.len()])
    }

    fn by_text(&self, index: usize) -> bool {
        self.matches[index] >= self.page.rows.len()
    }

    fn files(&self, id: &str) -> Option<&Files> {
        self.files.get(id)?.get()?.as_ref()
    }

    fn selected(&self, chosen: usize) -> Option<Start> {
        let row = || (chosen < self.matches.len()).then(|| Start::At(self.row(chosen).id.clone()));
        self.select.clone().or_else(row)
    }

    fn list(&mut self, query: &str, start: Option<Start>) -> usize {
        let words = Words::new(query);
        let id = query.trim().to_lowercase();
        let found = |c: &Commit| {
            let texts = [&c.author, &c.subject, &c.date.full, &c.body];
            c.id.starts_with(&id) || words.matches(texts.into_iter().chain(&c.paths).map(|s| &**s))
        };
        let loaded = &self.page.rows;
        let mut matches: Vec<_> = (0..loaded.len()).filter(|&i| found(&loaded[i])).collect();
        let listed: HashSet<&str> = matches.iter().map(|&i| loaded[i].id.as_str()).collect();
        let changed = self.changed().iter().enumerate();
        let more: Vec<_> = changed
            .filter(|(_, c)| !listed.contains(c.id.as_str()))
            .map(|(i, _)| loaded.len() + i)
            .collect();
        matches.extend(more);
        self.matches = matches;
        let count = self.matches.len();
        let find = |id: &str| (0..count).find(|&i| self.row(i).id == id);
        let left = |i: &usize| {
            let id = &self.row(*i).id;
            !id.is_empty() && !self.reviewed.contains(id)
        };
        // Read in the order the commits were made, then go back to whatever
        // was skipped.
        let found = match start {
            None => None,
            Some(Start::At(id)) => find(&id),
            Some(Start::After(id)) => {
                find(&id).map(|at| (0..at).rev().chain(at + 1..count).find(left).unwrap_or(at))
            }
            Some(Start::Oldest) => (0..count)
                .rfind(left)
                .filter(|_| !self.page.more)
                .or(Some(0)),
        };
        if found.is_some() {
            self.select = None;
        }
        found.unwrap_or(0)
    }

    // Look for the text in the changes themselves, once typing pauses. This
    // covers the whole history, however much of it is listed.
    fn search(&mut self, ctx: &Context, location: &Location, query: &str) {
        self.text = Work::Empty;
        self.text_listed = false;
        let text = query.trim().to_owned();
        let Some(s) = self.snapshot.clone().filter(|_| text.chars().count() > 2) else {
            return;
        };
        let request = self.request.clone();
        let location = location.clone();
        self.text = Work::thread(ctx, move |cancel| {
            std::thread::sleep(Duration::from_millis(250));
            if cancel() {
                return Err("Cancelled".into());
            }
            let mut rows = crate::history::changed_text(&s, request, &text, cancel)
                .map_err(|e| format!("Could not search the changes · {e}"))?;
            for row in &mut rows {
                row.paths.sort_by_cached_key(|p| Purpose::of(p));
            }
            let reviewed = marks::reviewed(&marks::dir(), &location, &rows);
            Ok(Changed { rows, reviewed })
        });
    }

    // One commit at a time, starting with the selected one. Counting lines
    // for a whole history would take seconds.
    fn read_files(&mut self, ctx: &Context, rows: impl Iterator<Item = usize>) {
        let reading = self.reading.as_ref().and_then(|id| self.files.get(id));
        if reading.is_some_and(Work::pending) {
            return;
        }
        let Some(root) = self.snapshot.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        let commit = rows
            .map(|i| self.row(i))
            .find(|c| !c.id.is_empty() && !self.files.contains_key(&c.id));
        let Some((id, base)) = commit.map(|c| (c.id.clone(), c.base.clone())) else {
            return;
        };
        self.reading = Some(id.clone());
        let commit = id.clone();
        let work = Work::thread(ctx, move |cancel| Files::read(&root, &base, &id, cancel));
        self.files.insert(commit, work);
    }
}

#[derive(Clone)]
pub(super) struct Inspection {
    pub original: Location,
    series: Option<Series>,
}

// Keep just the query for stepping through a comparison. Neither a large
// Git log nor the repository index should stay alive for a Back entry.
#[derive(Clone)]
struct Series {
    query: String,
    limit: usize,
    // The followed file, and its name in the commit that was opened.
    file: Option<(Request, String)>,
}

impl Inspection {
    pub fn return_to(&self) -> &'static str {
        if self.original.snapshot_only() {
            "Return to snapshot"
        } else if self.original.remote().is_some() {
            "Return to review"
        } else {
            "Return to comparison"
        }
    }
}

impl Session {
    pub(super) fn single_commit(&self) -> Option<&str> {
        Some(&self.s.as_ref()?.commit.as_ref()?.id)
    }

    // The whole message is a click away.
    pub(super) fn about_commit(&self, ui: &mut Ui) {
        const LINES: usize = 12;
        let Some(commit) = self.s.as_ref().and_then(|s| s.commit.as_ref()) else {
            return;
        };
        ui.set_max_width(MESSAGE);
        ui.strong(&commit.subject);
        let id = crate::git::ref_label(&commit.id);
        ui.weak(format!(
            "{id}    ·    {}    ·    {}",
            commit.author, commit.date.full
        ));
        let message = commit.message();
        let end = message.match_indices('\n').nth(LINES);
        if !message.is_empty() {
            ui.label(end.map_or(message.into(), |(i, _)| format!("{}\n…", &message[..i])));
        }
    }

    // A snapshot, one commit or a local layer has no commit range to
    // traverse. Start the list at the selected commit or worktree HEAD.
    pub(super) fn commit_list(&self) -> (&'static str, Request) {
        use crate::git::{INDEX, PARENT};
        if self.snapshot_only() {
            return ("Snapshot history", Request::History);
        }
        if let Some(remote) = self.location.remote() {
            return match remote.target {
                Target::Review(_) => (REVIEW, Request::Range),
                _ => ("Commit history", Request::History),
            };
        }
        let range = if let Some(cmp) = self.comparison() {
            if cmp.live() || cmp.target == INDEX {
                cmp.base != INDEX
                    && self.s.as_ref().is_some_and(|s| {
                        s.head
                            .as_ref()
                            .is_some_and(|head| s.revision(true) != Some(head))
                    })
            } else {
                cmp.base != PARENT
            }
        } else {
            false
        };
        if range {
            ("Commits in comparison", Request::Range)
        } else {
            ("Commit history", Request::History)
        }
    }
}

impl App {
    // Look up the comparison again after Back/Forward. Its Git snapshot
    // may have refreshed while the commit was out of view.
    fn series(&self) -> Option<(&Session, &Series)> {
        let i = self.session.inspection.as_ref()?;
        let series = i.series.as_ref()?;
        let original = self
            .recent
            .iter()
            .find(|r| r.location == i.original && r.inspection.is_none() && r.s.is_some())?;
        Some((original, series))
    }

    pub(super) fn commit_list(&self) -> (&'static str, Request) {
        self.series()
            .filter(|(_, series)| series.file.is_none())
            .map_or(&self.session, |(r, _)| r)
            .commit_list()
    }

    pub(super) fn file_history(&mut self, path: String, base: bool) {
        self.open_log(Request::File(path, base));
    }

    pub(super) fn line_origin(&mut self, side: usize, line: usize) {
        let Some(path) = self.session.origin_path() else {
            self.message("The target of this link is outside the repository".into());
            return;
        };
        self.open_log(Request::Line {
            path,
            base: side == 0,
            line,
        });
    }

    pub(super) fn open_log(&mut self, request: Request) {
        self.show_log(request, false);
    }

    fn show_log(&mut self, mut request: Request, next: bool) {
        self.dialog(Dialog::Log);
        let mut source = self.session.s.clone();
        let mut limit = crate::history::INITIAL;
        let mut query = String::new();
        let mut select = None;
        let mut session = &self.session;
        if let Some((original, series)) = self.series()
            && match (&request, &series.file) {
                (Request::Range | Request::History, None) => true,
                (Request::File(path, _), Some((_, name))) => path == name,
                _ => false,
            }
        {
            session = original;
            source = original.s.clone();
            limit = series.limit;
            query.clone_from(&series.query);
            let start = if next { Start::After } else { Start::At };
            select = self.session.single_commit().map(|id| start(id.into()));
            if let Some((file, _)) = &series.file {
                request = file.clone();
            }
        }
        let Some(s) = source else {
            self.close();
            return;
        };
        let review = session
            .pull_request()
            .zip(session.location.remote())
            .filter(|_| matches!(request, Request::Range))
            .map(|(about, remote)| Review {
                description: markdown::Preview::text(
                    &about.description,
                    remote.project.provider != Provider::GitLab,
                ),
                about: about.clone(),
                url: remote.url(),
                server: remote.project.provider.name(),
                label: remote.label(),
            });
        self.picker.log.continues = self.session.inspection.is_none() || select.is_some();
        if matches!(request, Request::Range) && review.is_none() {
            select = select.or(Some(Start::Oldest));
        }
        self.picker.log.review = review;
        self.picker.log.select = select;
        self.picker.list.query = query;
        self.picker.log.title = match &request {
            Request::Range if self.picker.log.review.is_some() => REVIEW.into(),
            Request::Range => "Commits in comparison".into(),
            Request::History => match s.history_tip(false) {
                Some(id) if s.head.as_deref() != Some(id) => {
                    let subject = s.commit.as_ref().map(|c| c.subject.as_str());
                    let name = subject.unwrap_or_else(|| crate::git::ref_label(id));
                    format!("History through {name}")
                }
                _ => format!("Commit history · {}", s.branch),
            },
            Request::File(path, base) => {
                let name = s.path_on_side(path, *base);
                format!("File history   ·   {name}")
            }
            Request::Line { path, base, line } => {
                let name = s.path_on_side(path, *base);
                format!("Line origin   ·   {name}:{}", line + 1)
            }
            Request::Commit(_) => "Commit details".into(),
        };
        self.picker.log.request = request;
        // A server refresh can advance the active review while this log is open.
        self.picker.log.snapshot = Some(s);
        self.load_log(limit, false);
    }

    fn load_log(&mut self, limit: usize, deepen: bool) {
        if let Some(s) = &self.picker.log.snapshot {
            self.picker.error.clear();
            self.picker.searching = true;
            let location = self.session.location.clone();
            let request = &self.picker.log.request;
            self.jobs.log(location, s.clone(), request, limit, deepen);
        }
    }

    pub(super) fn log_loaded(&mut self, ctx: &Context, mut page: Page, reviewed: HashSet<String>) {
        let log = &mut self.picker.log;
        // A review ends at its base, however many commits that takes. The
        // branch before it only grows on request.
        let missing = log.review.is_some() && page.shallow && !page.more;
        let selected = log.selected(self.picker.list.chosen);
        let authors = page.rows.iter().map(|c| c.author.as_str());
        log.usual_author = crate::history::usual_author(authors).map(str::to_owned);
        let deepened = log.page.shallow;
        if let Some(review) = &log.review {
            page.rows.insert(0, review.row());
        }
        log.page = page;
        if deepened || matches!(log.text, Work::Empty) {
            log.search(ctx, &self.session.location, &self.picker.list.query);
        }
        log.reviewed.extend(reviewed);
        self.picker.list.chosen = log.list(&self.picker.list.query, selected);
        self.picker.focus |= self.picker.list.chosen != 0;
        if missing && self.session.location.preview() {
            self.load_log(self.picker.log.page.rows.len(), true);
        }
    }

    // Every file in this commit is reviewed. Offer the next one in its list.
    pub(super) fn next_commit(&mut self) -> bool {
        let Some((_, series)) = self.series().filter(|_| self.session.marks.complete()) else {
            return false;
        };
        let request = match &series.file {
            Some((_, name)) => Request::File(name.clone(), false),
            None => self.commit_list().1,
        };
        // The list reads what was saved.
        self.save_marks();
        self.show_log(request, true);
        true
    }

    // Marks go along with changes that were committed.
    pub(super) fn commits_arrived(&mut self, s: &Snapshot, mut commits: Vec<Commit>) {
        let r = &mut self.session;
        if let Some(commit) = &s.commit {
            let subject = (commit.id.clone(), commit.subject.clone());
            self.subjects.learn([subject]);
        }
        let before = r.s.as_ref().map(|s| &s.changes);
        let gone = |path: &String| {
            before.is_some_and(|b| b.contains_key(path)) && !s.changes.contains_key(path)
        };
        // An amended commit takes the place of the first attempt.
        let amended = |a: &Commit, b: &Commit| a.base == b.base;
        commits.retain(|c| c.paths.iter().any(gone) || r.commits.iter().any(|old| amended(c, old)));
        if commits.is_empty() {
            return;
        }
        let (marks, location) = (r.marks.clone(), r.location.clone());
        self.jobs
            .follow_marks(marks, location, s.root.clone(), commits.clone());
        r.commits
            .retain(|old| !commits.iter().any(|c| amended(c, old)));
        r.commits.splice(0..0, commits);
        r.commits.truncate(crate::history::INITIAL);
    }

    // From the change on screen to the same place in the commit it is in now.
    pub(super) fn open_committed(&mut self, ctx: &Context) {
        let r = &self.session;
        let Some(commit) = r.next_committed().cloned() else {
            return;
        };
        let visit = r.visit().filter(|_| r.committed().is_some());
        let focus = visit.map(|mut visit| {
            visit.route = Route::File;
            visit.hit.disk = false;
            visit.caret = Default::default();
            let text = match &r.doc {
                Some(Document::Text(t)) => Some(t.clone()),
                _ => None,
            };
            Focus::Reading(Box::new(visit), text)
        });
        let series = Series {
            query: String::new(),
            limit: 0,
            file: None,
        };
        self.enter_commit(ctx, commit.id, Some(commit.subject), focus, Some(series));
    }

    pub(super) fn inspect(
        &mut self,
        ctx: &Context,
        id: String,
        subject: Option<String>,
        focus: Option<(Hit, Option<Jump>)>,
    ) {
        let log = &self.picker.log;
        // Another file in the commit can be opened from the history of one.
        let file = matches!(log.request, Request::File(..))
            .then(|| {
                Some((
                    log.request.clone(),
                    log.row(self.picker.list.chosen).paths.first()?.clone(),
                ))
            })
            .flatten();
        let listed = file.is_some() || matches!(log.request, Request::Range | Request::History);
        let limit = log.page.rows.len();
        let series =
            (self.dialog == Some(Dialog::Log) && log.continues && listed).then(|| Series {
                query: std::mem::take(&mut self.picker.list.query),
                limit,
                file,
            });
        self.close();
        if self.session.single_commit() == Some(&id) {
            if let Some((hit, jump)) = focus {
                self.open_at(hit, Mode::Compare, jump);
            }
            return;
        }
        let focus = focus.map(|(hit, jump)| Focus::File(hit.into(), jump));
        self.enter_commit(ctx, id, subject, focus, series);
    }

    fn enter_commit(
        &mut self,
        ctx: &Context,
        id: String,
        subject: Option<String>,
        focus: Option<Focus>,
        series: Option<Series>,
    ) {
        let Some(location) = self.session.location.commit(&id) else {
            return;
        };
        self.subjects.learn(subject.map(|subject| (id, subject)));
        let original = self.session.origin().clone();
        self.compare_to(ctx, location, Switch::Inspect);
        self.session.inspection = Some(Inspection { original, series });
        self.focus_after_scan = focus;
        ctx.request_discard("Inspecting commit");
    }

    pub(super) fn inspection_controls(&mut self, ui: &mut Ui, compact: bool) {
        let Some(i) = &self.session.inspection else {
            return;
        };
        // Without a branch point, Branch changes shows something else.
        let original = self.recent.iter().find(|r| r.location == i.original);
        let view = original.map_or(i.original.comparison(), Session::comparison);
        let destination = match (i.original.remote(), view) {
            (Some(remote), _) => remote.label().into(),
            (_, Some(c)) if compact && c.live() && crate::git::branch_ref(&c.base) => {
                "Branch changes".to_owned().into()
            }
            (_, Some(c)) if i.original.one_commit().is_none() => c.label().into(),
            _ => self.subjects.name(&i.original),
        };
        let room = (ui.available_width() - 255.).clamp(74., 210.);
        let title = fit(ui, &destination.text, room);
        let title = (&*title, destination.note(ui, room));
        let back = self
            .icons
            .button(ui, Icon::ArrowLeft, title, false)
            .on_hover_ui(|ui| {
                ui.label(i.return_to());
                ui.label(self.subjects.name(&i.original).to_string());
                ui.weak(i.original.address().as_ref());
            })
            .clicked();
        let name = self.subjects.name(&self.session.location);
        let room = ui.available_width() - Icons::around_title(ui);
        let button = self
            .icons
            .dropdown(
                ui,
                Icon::GitCommitHorizontal,
                (&*name.text, name.note(ui, room)),
                matches!(self.dialog, Some(Dialog::Revisions(_))),
            )
            .on_hover_ui(|ui| self.session.about_commit(ui));
        if back {
            self.end_inspection(ui.ctx());
        } else {
            self.comparison_popup(ui, &button);
        }
    }

    pub(super) fn log_picker(&mut self, ctx: &Context) {
        let mut open = None;
        let mut dismiss = false;
        let mut more = false;
        let mut whole = false;
        let mut page = false;
        let mut link = None;
        // Its description scrolls and holds a selection while it is drawn.
        let mut review = self.picker.log.review.take();
        let before = self.picker.list.chosen;
        if self.picker.log.text.get().is_some() && !self.picker.log.text_listed {
            let log = &mut self.picker.log;
            log.text_listed = true;
            if let Some(Ok(changed)) = log.text.get() {
                log.reviewed.extend(changed.reviewed.iter().cloned());
            }
            let pending = log.select.is_some();
            let selected = log.selected(self.picker.list.chosen);
            self.picker.list.chosen = log.list(&self.picker.list.query, selected);
            self.picker.keys.reveal |= pending;
        }
        let modal = list_modal(ctx, Id::unique("log")).show(ctx, |ui| {
            let log = &mut self.picker.log;
            let history = matches!(
                log.request,
                Request::Range | Request::History | Request::File(..)
            );
            let shallow = log.page.shallow && !matches!(log.request, Request::Commit(_));
            let filter = history
                && (self.picker.searching
                    || log.page.rows.len() > 1
                    || !self.picker.list.query.is_empty()
                    || shallow);
            let width = picker_width(ctx, if history { WIDTH } else { 620. });
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    dismiss = self
                        .icons
                        .button(ui, Icon::X, "", false)
                        .on_hover_text("Close   Esc")
                        .clicked();
                    if self.picker.searching {
                        spinner(ui, 18.);
                    } else if log.page.more || (shallow && self.session.location.preview()) {
                        let (title, tip) = if log.page.more {
                            (
                                "Show older commits",
                                "Show more commits from this repository",
                            )
                        } else {
                            (
                                "Load older history",
                                "Fetch more history into this temporary preview",
                            )
                        };
                        more = button(ui, title, true).on_hover_text(tip).clicked();
                    } else if shallow {
                        ui.label(label("Shallow history", DIM)).on_hover_text(
                            "Fetch older history in the local repository to see more commits",
                        );
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = fit_at(ui, &log.title, ui.available_width() - 4., 17.);
                        ui.add(Label::new(RichText::new(title).size(17.).strong()).truncate())
                            .on_hover_text(&log.title);
                    });
                });
            });
            ui.add_space(6.);
            let mut reset = std::mem::take(&mut self.picker.focus);
            let query = Id::unique("log-query");
            if filter {
                let field = search_field(
                    ui,
                    query_field(&mut self.picker.list.query)
                        .id(query)
                        .hint_text("Message, changed text, author, date or commit ID"),
                    reset,
                );
                if more {
                    field.request_focus();
                }
                if field.changed() {
                    self.picker.keys = ListKeys::default();
                    log.select = None;
                    log.search(ctx, &self.session.location, &self.picker.list.query);
                    self.picker.list.chosen = log.list(&self.picker.list.query, None);
                    reset = true;
                }
                ui.add_space(7.);
            }
            let failed = match log.text.get() {
                Some(Err(e)) => e,
                _ => log.text.error().unwrap_or(&self.picker.error),
            };
            if !failed.is_empty() {
                ui.add(Label::new(label(failed, MINUS)).wrap());
            }
            let count = log.matches.len();
            let available =
                (ctx.content_rect().height() - list_top(ctx) - if filter { 190. } else { 140. })
                    .clamp(ROW_HEIGHT, 8. * ROW_HEIGHT);
            let step = if filter {
                picker_step(ui, query, (available / ROW_HEIGHT) as usize)
            } else {
                0
            };
            // Marking the last file leads here. The same key goes on.
            let advance = |(key, m, repeat): (Key, Modifiers, bool)| {
                key == Key::Enter && m.matches_exact(Modifiers::COMMAND) && !repeat
            };
            let enter = picker_enter(ui, query) || ctx.input(|i| keys::presses(i).any(advance));
            let searching = self.picker.searching || log.text.pending();
            let waiting = count == 0 && searching;
            let keys = self.picker.keys.read(waiting, step, enter);
            reset |= keys.reveal;
            // Results come and go while typing. Don't shrink until they are in.
            let least = if searching { log.height } else { 0. };
            let least = if review.is_some() { available } else { least };
            let height = available.min((ROW_HEIGHT * count as f32).max(LIST_HEIGHT).max(least));
            log.height = height;
            if count == 0 {
                if filter {
                    ui.set_min_height(height + FOOTER);
                }
                if !self.picker.searching && failed.is_empty() {
                    let message = if log.text.pending() {
                        "Looking for commits that changed this text…"
                    } else if log.page.more {
                        let changes = match log.text {
                            Work::Empty => "",
                            _ => "the changes or ",
                        };
                        let n = log.page.rows.len();
                        &format!("No matches in {changes}the latest {n} messages")
                    } else if shallow && !history {
                        "This line may be older than the available history"
                    } else if shallow && log.page.rows.is_empty() {
                        "No changes in the available history"
                    } else if shallow {
                        "No matches in the available history"
                    } else if !log.page.rows.is_empty() {
                        "No matching commits"
                    } else {
                        match log.request {
                            Request::History => "No commits yet",
                            Request::Range => "No commits in this comparison",
                            _ => "No commits found",
                        }
                    };
                    ui.label(label(message, DIM));
                }
                return;
            }
            // One result is already selected. Give its message the full width,
            // keeping an active filter in place as results narrow.
            let mut inspect = keys.enter;
            let mut file = None;
            let mut visible = 0..0;
            let list = List {
                log,
                foil: &self.foil,
                icons: &self.icons,
                pointer: self.hover_rows,
            };
            let mut details = |ui: &mut Ui, i: usize| match &mut review {
                Some(review) if list.log.row(i).id.is_empty() => {
                    link = review.details(ui, &self.icons, &mut self.frames);
                }
                _ => file = list.details(ui, i, height),
            };
            if count > 1 {
                ui.horizontal_top(|ui| {
                    ui.set_height(height);
                    ui.allocate_ui_with_layout(
                        vec2((width * 0.48).min(WIDTH - MESSAGE), height),
                        Layout::top_down(Align::Min),
                        |ui| {
                            let area = picker_list(
                                ui,
                                height,
                                ROW_HEIGHT,
                                count,
                                &mut self.picker.list.chosen,
                                reset,
                                keys.step,
                            );
                            let (hit, rows) = list.commits(
                                ui,
                                area,
                                &mut self.picker.list.chosen,
                                self.picker.list.query.trim(),
                            );
                            inspect |= hit;
                            visible = rows;
                        },
                    );
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_height(height);
                        details(ui, self.picker.list.chosen);
                    });
                });
            } else {
                self.picker.list.chosen = 0;
                ui.vertical(|ui| {
                    ui.set_height(height);
                    details(ui, 0);
                });
            }
            let entry = log.row(self.picker.list.chosen);
            let about = review.as_ref().filter(|_| entry.id.is_empty());
            ui.add_space(8.);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if about.is_some() {
                        whole = button(ui, "Show all changes   Enter", true).clicked() || inspect;
                    } else if self.session.single_commit() != Some(entry.id.as_str()) {
                        inspect |= button(ui, "Inspect commit   Enter", true).clicked();
                    } else if !entry.paths.is_empty() {
                        inspect |= button(ui, "Open file   Enter", true).clicked();
                    }
                    if let Some(review) = about {
                        page = button(ui, format!("Open on {}", review.server), false)
                            .on_hover_text(&review.url)
                            .clicked();
                    } else {
                        if self
                            .icons
                            .button(ui, Icon::Copy, crate::git::ref_label(&entry.id), false)
                            .on_hover_text(format!("Copy full commit ID\n{}", entry.id))
                            .clicked()
                        {
                            ui.ctx().copy_text(entry.id.clone());
                        }
                        if ui.available_width() > 120.
                            && button(ui, "Copy message", false).clicked()
                        {
                            let text = format!("{}\n\n{}", entry.subject, entry.body);
                            ui.ctx().copy_text(text.trim_end().into());
                        }
                    }
                    if !filter || ui.available_width() < 40. {
                        return;
                    }
                    let limit = if log.text.pending() {
                        "  ·  looking in changes…".into()
                    } else if log.page.more && !self.picker.list.query.is_empty() {
                        format!("  ·  messages of the latest {}", log.page.rows.len())
                    } else if shallow {
                        "  ·  partial history".into()
                    } else {
                        String::new()
                    };
                    let status = if count == 1 {
                        "1 match".to_string()
                    } else {
                        format!("{} of {count}", self.picker.list.chosen + 1)
                    };
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(label(format!("{status}{limit}"), DIM)).truncate());
                    });
                });
            });
            if about.is_none() && (inspect || file.is_some()) {
                let path = file.as_ref().or(entry.paths.first());
                let focus = path.map(|path| {
                    let listed = entry.paths.contains(path);
                    let text = self.picker.list.query.trim();
                    let text =
                        (listed && log.by_text(self.picker.list.chosen)).then(|| text.to_owned());
                    let hit = Hit {
                        line: entry.line.filter(|_| listed),
                        mark: text.as_ref().map(|text| 0..text.len()),
                        preview: text.unwrap_or_default(),
                        ..Hit::file(path)
                    };
                    let jump = (hit.mark.is_some()).then_some(Jump::Change { back: false });
                    (hit, jump)
                });
                open = Some((entry.id.clone(), Some(entry.subject.clone()), focus));
            }
            log.read_files(ctx, std::iter::once(self.picker.list.chosen).chain(visible));
        });
        if page {
            link = review.as_ref().map(|review| review.url.clone());
        }
        self.picker.log.review = review;
        if self.picker.list.chosen != before {
            self.picker.log.select = None;
        }
        if let Some(link) = link {
            self.open_web(&link);
        }
        if more {
            let page = &self.picker.log.page;
            let deepen = page.shallow && !page.more;
            self.load_log(2 * page.rows.len(), deepen);
        }
        if whole && self.session.inspection.is_some() {
            self.end_inspection(ctx);
        } else if modal.should_close() || dismiss || whole {
            self.close();
        } else if let Some((id, subject, focus)) = open {
            self.inspect(ctx, id, subject, focus);
        }
    }
}

struct List<'a> {
    log: &'a Log,
    foil: &'a Foil,
    icons: &'a Icons,
    pointer: bool,
}

impl List<'_> {
    fn commits(
        &self,
        ui: &mut Ui,
        area: ScrollArea,
        chosen: &mut usize,
        query: &str,
    ) -> (bool, Range<usize>) {
        let mut inspect = false;
        let count = self.log.matches.len();
        let area = area.auto_shrink([false, false]);
        let visible = area.show_rows(ui, ROW_HEIGHT, count, |ui, range| {
            for i in range.clone() {
                let (rect, hit) = picker_row(ui, ROW_HEIGHT);
                if hit.clicked() {
                    *chosen = i;
                    inspect |= hit.double_clicked();
                }
                let ink = self.foil.row(
                    ui.painter(),
                    Surface::Picker,
                    rect,
                    (*chosen == i).then_some(hit.id),
                    self.pointer && hit.hovered(),
                );
                let clipped = self.commit(ui, rect.shrink2(vec2(10., 0.)), i, query, &ink);
                let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
                if clipped && self.pointer {
                    hit.on_hover_text(&self.log.row(i).subject);
                }
            }
            range
        });
        (inspect, visible.inner)
    }

    // Returns whether the subject is cut off.
    fn commit(&self, ui: &Ui, r: Rect, index: usize, query: &str, ink: &RowInk) -> bool {
        let row = self.log.row(index);
        let p = ui.painter();
        let line = |x, dy| pos2(x, r.center().y + dy);
        let mut right = r.right();
        let mut color = ink.fg;
        if self.log.reviewed.contains(&row.id) {
            let at = line(right - 8., -10.);
            self.icons.paint(p, Icon::CircleCheck, at, 15., ink.plus);
            right -= 24.;
            color = ink.dim;
        }
        let subject = cut(ui, &row.subject, right - r.left(), 13., color);
        let clipped = subject.elided;
        p.galley(line(r.left(), -10. - subject.size().y / 2.), subject, color);

        let put = |x: f32, end: f32, text: &str, color| {
            // Not even a few letters.
            if end - x < 24. {
                return x;
            }
            let galley = cut(ui, text, end - x, 13., color);
            let at = line(x, 10. - galley.size().y / 2.);
            let next = x + galley.size().x + 16.;
            p.galley(at, galley, color);
            next
        };
        let mut x = put(r.left(), r.right(), row.date.short(), ink.dim);
        let mut end = r.right();
        let followed = matches!(self.log.request, Request::File(..));
        if let Some(files) = self.log.files(&row.id) {
            // Following one file, how much of it changed says more.
            let (counts, label) = if followed {
                let file = files.list.iter().find(|(p, _)| row.paths.contains(p));
                let counts = file.and_then(|(_, counts)| *counts);
                (counts.unwrap_or_default(), String::new())
            } else {
                (files.total, files.label())
            };
            end = sidebar::line_counts(p, line(end, 10.), x, counts, ink);
            let left = end - measure(ui, &label);
            if left >= x {
                put(left, end + 1., &label, ink.dim);
                end = left - 12.;
            }
        }
        if self.log.by_text(index) && !followed {
            let place = match row.paths.as_slice() {
                [path] => path.rsplit('/').next().unwrap_or_default().to_owned(),
                paths => format!("{} files", paths.len()),
            };
            let long = format!("“{query}” in {place}");
            let text = if measure(ui, &long) <= end - x {
                long
            } else {
                format!("in {place}")
            };
            x = put(x, end, &text, ink.accent);
        }
        if self.log.usual_author.as_ref() != Some(&row.author) {
            put(x, end, &row.author, ink.dim);
        }
        clipped
    }

    // Returns the file that was clicked.
    fn details(&self, ui: &mut Ui, index: usize, height: f32) -> Option<String> {
        let log = self.log;
        let entry = log.row(index);
        let area = ScrollArea::vertical()
            .id_salt(("detail", &entry.id))
            .auto_shrink([false, false])
            .min_scrolled_height(height)
            .max_height(height);
        let show = |ui: &mut Ui| {
            ui.style_mut().interaction.selectable_labels = true;
            ui.label(RichText::new(&entry.subject).strong().size(16.));
            let kind = match entry.parent_count {
                0 => "    ·    Initial commit",
                1 => "",
                _ => "    ·    Merge, compared with its first parent",
            };
            let about = format!("{}    ·    {}{kind}", entry.author, entry.date.full);
            ui.label(label(about, DIM));
            if let (Some(line), Some(path)) = (entry.line, entry.paths.first())
                && !matches!((&log.snapshot, &log.request),
                    (Some(s), Request::Line { path: asked, base, line: at })
                        if s.path_on_side(asked, *base) == path && *at == line)
            {
                ui.label(label(
                    format!("Original location   {path}:{}", line + 1),
                    FG,
                ));
            }
            if !entry.message().is_empty() {
                ui.add_space(5.);
                ui.label(entry.message());
            }
            log.files(&entry.id)
                .and_then(|files| self.files(ui, files, &entry.paths))
        };
        area.show(ui, show).inner
    }

    // The files a list was made for come first.
    fn files(&self, ui: &mut Ui, files: &Files, wanted: &[String]) -> Option<String> {
        ui.add_space(9.);
        ui.spacing_mut().item_spacing.y = 0.;
        let size = vec2(ui.available_width(), FILE_HEIGHT);
        let (r, _) = ui.allocate_exact_size(size, Sense::hover());
        let p = ui.painter();
        p.text(
            r.left_center(),
            Align2::LEFT_CENTER,
            files.label(),
            FontId::proportional(13.),
            DIM,
        );
        let counts = |ui: &Ui, r: Rect, counts| {
            let limit = r.left() + 80.;
            sidebar::line_counts(
                ui.painter(),
                r.right_center() - vec2(8., 0.),
                limit,
                counts,
                &NORMAL,
            )
        };
        counts(ui, r, files.total);
        let first = wanted
            .iter()
            .filter_map(|path| files.list.iter().find(|(p, _)| p == path));
        let rest = files.list.iter().filter(|(p, _)| !wanted.contains(p));
        let rows = first.map(|f| (f, true)).chain(rest.map(|f| (f, false)));
        let mut clicked = None;
        for ((path, n), wanted) in rows {
            let (r, hit) = ui.allocate_exact_size(size, Sense::CLICK);
            if !ui.is_rect_visible(r) {
                continue;
            }
            let over = self.pointer && hit.hovered();
            let mut ink = self.foil.row(ui.painter(), Surface::Picker, r, None, over);
            if wanted {
                ink.fg = ink.accent;
            }
            let end = n.map_or(r.right(), |n| counts(ui, r, n));
            let label = r.with_min_x(r.left() - 8.).with_max_x(end - 8.);
            let clipped = chooser::path_label(ui, self.icons, label, path, None, &ink, false);
            if hit.clicked() {
                clicked = Some(path.clone());
            }
            let hit = hit.on_hover_cursor(CursorIcon::PointingHand);
            if clipped && over {
                hit.on_hover_text(path);
            }
        }
        clicked
    }
}

#[test]
fn a_list_starts_at_the_oldest_commit_and_goes_on_to_newer_commits_and_then_to_skipped_ones() {
    let commit = |id: &str| Commit {
        id: id.into(),
        subject: format!("Commit {id}"),
        ..Default::default()
    };
    let mut log = Log {
        page: Page {
            rows: ["e", "d", "c", "b", "a"].map(commit).into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut after = |id: &str, reviewed: &[&str]| {
        log.reviewed = reviewed.iter().map(|&id| id.into()).collect();
        let start = match id {
            "" => Start::Oldest,
            id => Start::After(id.into()),
        };
        let i = log.list("commit", Some(start));
        log.row(i).id.clone()
    };
    assert_eq!(after("", &["a", "d"]), "b");
    assert_eq!(after("b", &["b"]), "c");
    assert_eq!(after("b", &["b", "c"]), "d");
    assert_eq!(after("e", &["b", "c", "d", "e"]), "a");
    assert_eq!(after("a", &["a", "b", "c", "d", "e"]), "a");
}
