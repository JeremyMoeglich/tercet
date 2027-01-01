use super::*;
use crate::links;
use crate::search::{self, Area, Kind};

#[derive(Default)]
pub(super) struct List {
    pub query: String,
    pub hits: Vec<Hit>,
    pub chosen: usize,
    // The hits answer an earlier query, and none of them was opened. Start
    // at the top of the next ones.
    pub new_query: bool,
}

impl List {
    // Keep the cursor on its row through a refresh. Without that row a
    // waiting Enter would open something else.
    fn follow(&mut self, next: &[Hit]) -> bool {
        let Some(selected) = self.hits.get(self.chosen) else {
            return true;
        };
        let Some(i) = locate(selected, next) else {
            return false;
        };
        self.chosen = i;
        next[i].preview == selected.preview
    }
}

// A search for text or for the uses of a name. Its dialog and F4 work on the
// same list, which stays with the session when the dialog closes.
#[derive(Default)]
pub(super) struct Search {
    pub list: List,
    pub origin: Origin,
    // The result the reader is on.
    pub(super) active: Option<usize>,
    pub(super) more: bool,
    pub(super) missed: Option<search::Missed>,
    // The hits are waiting for newer ones.
    pub(super) stale: bool,
    pub base: bool,
    pub disk: bool,
    pub options: search::Options,
    // The hits know the function around them.
    pub(super) placed: bool,
    // The name whose uses are listed. The query only narrows the list.
    pub symbol: String,
    pub uses: Option<super::uses::UsesList>,
}

impl Search {
    pub(super) fn counter(&self, index: usize) -> String {
        let hits = &self.list.hits;
        let item = if hits[index].lines > 0 {
            "File"
        } else {
            "Result"
        };
        let more = if self.more { "+" } else { "" };
        format!("{item} {} of {}{more}", index + 1, hits.len())
    }

    // The listed name as it appears in code.
    pub(super) fn word(&self) -> &str {
        (self.uses.as_ref().and_then(|u| u.member())).unwrap_or(&self.symbol)
    }

    pub(super) fn named(&self) -> bool {
        self.origin != Origin::Search
    }

    // There are uses to return to, even if the list is narrowed to none.
    fn has_uses(&self) -> bool {
        self.uses.is_some() || self.origin == Origin::Words
    }

    // Leave closed searches alone until F4 or their dialog needs them.
    // The old matches are anchors, never destinations after a change.
    pub fn changed(&mut self) {
        self.stale = true;
    }

    // The list can be narrowed to some of the places, in the same order.
    pub(super) fn place(&mut self, places: Vec<Hit>) {
        self.placed = true;
        let mut places = places.into_iter();
        for hit in self.list.hits.iter_mut().filter(|h| h.lines == 0) {
            let at = |h: &Hit| h.path == hit.path && (h.line, h.column) == (hit.line, hit.column);
            if let Some(place) = places.find(at) {
                hit.within = place.within;
            }
        }
    }

    // The sidebar filter also narrows the search. Following results after
    // changing it searches again instead of leaving the filtered files.
    fn outdated(&self, filter: &tree::Filter) -> bool {
        self.stale || !self.named() && self.options.paths != filter.query
    }

    fn refreshed_step(&mut self, hits: Vec<Hit>, mut step: isize) -> isize {
        let old = std::mem::replace(&mut self.list.hits, hits);
        self.list.new_query = false;
        self.stale = false;
        if let Some(start) = self.active.take() {
            // If the current match disappeared, the first survivor in the
            // requested direction is already one step away.
            let dir = step.signum();
            for distance in 0..old.len() as isize {
                let i = (start as isize + dir * distance).rem_euclid(old.len() as isize);
                let hit = &old[i as usize];
                let hits = &self.list.hits;
                if let Some(next) = locate(hit, hits)
                    && (hits[next].preview == hit.preview || hit.lines > 0 && hits[next].lines > 0)
                {
                    self.active = Some(next);
                    if distance != 0 {
                        step -= dir;
                    }
                    break;
                }
            }
        }
        step
    }

    pub fn affected(&self, old: &Snapshot, next: &Snapshot, tree_changed: bool) -> bool {
        // Uses also show which of them the comparison changed.
        if self.uses.is_some() {
            return true;
        }
        if self.disk {
            return false;
        }
        // Files on disk and in the index change under the same name.
        let moving = |base| matches!(next.revision(base), None | Some(crate::git::INDEX));
        let left_changed = old.left != next.left || moving(true);
        let right_changed = old.right != next.right || moving(false);
        let side_changed = if self.base {
            left_changed
        } else {
            right_changed
        };
        match self.options.area {
            Area::All => side_changed,
            Area::ChangedFiles => side_changed || tree_changed,
            Area::ChangedLines => left_changed || right_changed || tree_changed,
        }
    }

    fn result_mode(&self) -> Mode {
        if self.base && self.options.area != Area::ChangedLines {
            Mode::Previous
        } else {
            Mode::Compare
        }
    }
}

// A refreshed list can gain files or matches above the selected one.
// Prefer the same line of text even if its line number has moved.
fn locate(hit: &Hit, hits: &[Hit]) -> Option<usize> {
    hits.iter()
        .enumerate()
        .filter(|(_, h)| h.path == hit.path && h.base == hit.base)
        .min_by_key(|(_, h)| {
            (
                h.preview != hit.preview,
                h.line.unwrap_or(0).abs_diff(hit.line.unwrap_or(0)),
            )
        })
        .map(|(i, _)| i)
}

impl Session {
    // A definition jump can also highlight text. Only continue a search
    // when the reader is still on its result, or is waiting for it.
    fn current_result(&self) -> Option<usize> {
        self.result_in(&self.search)
    }

    fn result_in(&self, search: &Search) -> Option<usize> {
        let i = search.active?;
        let h = search.list.hits.get(i)?;
        let f = self.current.as_ref()?;
        if f.path_on_side(self.s.as_deref(), h.base) != h.path {
            return None;
        }
        let v = &self.view;
        let here = match (&self.doc, v.selection) {
            (None, _) => f.mark.is_some() && f.line == h.line && f.column == h.column,
            (Some(Document::Text(t)), Some(s)) => {
                s.kind == SelectionKind::Search
                    && s.head_page == t.page
                    && v.source_position(t).is_some_and(|(_, line, col)| {
                        // The view already followed the edits that made it stale.
                        (search.stale || h.line == Some(line)) && h.column == col
                    })
            }
            (Some(Document::Text(_)), None) => v.find.following_result(v.focus),
            _ => false,
        };
        here.then_some(i)
    }

    // The words of a name are looked up everywhere.
    pub(super) fn search_filtered(&self) -> bool {
        !self.search.named() && !self.list.filter().query.trim().is_empty()
    }

    fn turn_to_search(&mut self, named: bool) {
        if self.search.named() != named {
            // Nobody follows the files for the one set aside.
            self.search.changed();
            std::mem::swap(&mut self.search, &mut self.other_search);
        }
    }

    // Whether asking for uses means the list the reader is going through. A
    // name they went to on their own is a new question.
    pub(super) fn resumes_uses(&self) -> bool {
        let mut lists = [&self.search, &self.other_search].into_iter();
        lists.find(|s| s.has_uses()).is_some_and(|uses| {
            self.symbol().is_none() && !matches!(self.doc, Some(Document::Table(_)))
                || self.result_in(uses).is_some()
        })
    }

    pub(super) fn can_find(&self) -> bool {
        matches!(self.doc, Some(Document::Text(_))) || self.navigation().is_some()
    }

    pub(super) fn has_matches(&self) -> bool {
        if let Some(viewer) = self.navigation() {
            viewer.has_matches()
        } else {
            matches!(self.doc, Some(Document::Text(_))) && self.view.find.has_matches()
        }
    }

    pub(super) fn find(&mut self) {
        if let Some(viewer) = self.navigation() {
            let selected = viewer.selected_text();
            self.view.find.show(selected, None);
            return;
        }
        match &mut self.doc {
            Some(Document::Text(t)) => self.view.open_find(t),
            Some(Document::Archive(dir)) => dir.focus_search = true,
            _ => {}
        }
    }

    pub(super) fn step_match(&mut self, back: bool) {
        let result = self.current_result();
        let v = &mut self.view;
        let search = &self.search;
        if !v.find.open
            && let Some(Document::Text(t)) = &self.doc
            && v.selection
                .is_some_and(|s| s.kind == SelectionKind::Search && s.head_page == t.page)
        {
            if let Some(i) = result {
                let h = &search.list.hits[i];
                let query = match (&h.mark, search.options.kind) {
                    (Some(span), kind) if kind == Kind::Fuzzy || search.uses.is_some() => {
                        &h.preview[span.clone()]
                    }
                    _ => &search.list.query,
                };
                let from = v.origin(t);
                v.selection = None;
                v.find.follow_result(query, &search.options, from);
            } else {
                v.open_find(t);
            }
        }
        if self.view.find.has_query() {
            self.view.find.step(back);
        } else {
            self.find();
        }
    }

    // Each picker validates these paths against its own source.
    fn recent_files(&self) -> impl Iterator<Item = &Visit> {
        self.visits().filter(|v| {
            !v.hit.external && self.current.as_ref().is_none_or(|h| h.path != v.hit.path)
        })
    }
}

impl App {
    fn searches(&self) -> bool {
        matches!(self.dialog, Some(Dialog::Content | Dialog::Uses))
    }

    // A search outlives its dialog. Any other picker starts over.
    pub(super) fn list(&self) -> &List {
        if self.searches() {
            &self.session.search.list
        } else {
            &self.picker.list
        }
    }

    pub(super) fn list_mut(&mut self) -> &mut List {
        if self.searches() {
            &mut self.session.search.list
        } else {
            &mut self.picker.list
        }
    }

    pub(super) fn navigate_symbol(
        &mut self,
        pos: crate::lsp::Position,
        target: crate::lsp::Target,
    ) {
        let Some(files) = self.session.project() else {
            self.message(format!(
                "Definitions and uses need the project · {}",
                self.session.around()
            ));
            return;
        };
        let v = &mut self.session.view;
        if v.selection.is_none()
            && v.find.open
            && let Some(Document::Text(t)) = &self.session.doc
        {
            // Find closes on navigation. Leave its source in Back.
            v.place(t, pos.line, pos.base, pos.column);
            v.mark_result(t, usize::from(!pos.base), pos.line, pos.column, &pos.word);
        }
        if target == crate::lsp::Target::References {
            self.show(Dialog::Uses);
            self.picker.searching = true;
            self.session.turn_to_search(true);
            self.session.search = Search {
                base: pos.base,
                disk: files.comparison().is_none(),
                options: crate::search::Options::word(pos.language),
                origin: Origin::References,
                symbol: pos.word.clone(),
                ..Default::default()
            };
        } else {
            self.look_up(Lookup::Definition(pos.word.clone()));
        }
        self.jobs.navigate(files, pos, target);
    }

    // Where a path in the current text can start and what it can reach.
    pub(super) fn link_origin(&self) -> Option<links::Origin> {
        let r = &self.session;
        let hit = r.current.as_ref()?;
        let files = r.files(hit.disk)?;
        let root = files.root();
        let mut folders = vec![];
        if let Some((parent, _)) = hit.external_file() {
            folders.push(parent);
            folders.push(root.to_owned());
        } else {
            let path = root.join(hit.relative());
            let inside = path.ancestors().skip(1).take_while(|p| p.starts_with(root));
            folders.extend(inside.map(Path::to_owned));
        }
        if let Some(top) = &r.worktree {
            let above = root.ancestors().skip(1);
            let above = above.take_while(|p| p.starts_with(top));
            folders.extend(above.map(Path::to_owned));
        }
        Some(links::Origin { files, folders })
    }

    pub(super) fn look_for_link(
        &mut self,
        candidates: links::Candidates,
        otherwise: Option<(Option<crate::selection::Selection>, Box<TextAction>)>,
    ) {
        let Some(origin) = self.link_origin() else {
            return;
        };
        self.look_up(Lookup::Link(candidates.name().to_owned(), otherwise));
        self.jobs.open_link(origin, candidates);
    }

    // From a symbolic link to what it names, which can be another link.
    pub(super) fn follow_link(&mut self) {
        let (Some(link), Some(mut origin)) = (&self.session.link, self.link_origin()) else {
            return;
        };
        let target = link.target.clone();
        origin.folders.truncate(1);
        let candidates = links::Candidates::path(&target);
        self.look_up(Lookup::Link(target, None));
        self.jobs.open_link(origin, candidates);
    }

    pub(super) fn link_found(&mut self, link: Option<links::Link>) {
        let Some((_, Lookup::Link(name, otherwise))) = self.lookup.take() else {
            return;
        };
        if let Some(link) = link {
            let section = name.split_once('#').map(|(_, section)| section);
            let section = section.filter(|_| matches!(&link.target, links::Target::File(_)));
            self.open_target(link.target);
            if let Some(section) = section {
                self.session.go_to_section(section);
            }
            return;
        }
        let action = otherwise.map(|(at, action)| {
            if let Some(at) = at {
                self.session.view.stand(at, self.session.block);
            }
            *action
        });
        match action {
            Some(TextAction::Navigate(pos, target)) => self.navigate_symbol(pos, target),
            Some(TextAction::Explore) => self.explore_json(),
            _ => self.message(format!("{name} isn’t here")),
        }
    }

    pub(super) fn open_target(&mut self, target: links::Target) {
        match target {
            links::Target::Url(url) => self.open_web(url.as_str()),
            links::Target::Folder(path) => {
                let r = &self.session;
                // A hosted review has no folder on disk, only its files.
                let root = match r.location.root() {
                    Some(_) if r.location.single_file().is_some() => None,
                    None => r.s.as_ref().map(|s| s.root.as_path()),
                    root => root,
                };
                let inside = root.and_then(|root| path.strip_prefix(root).ok());
                if let Some(folder) = inside.and_then(crate::files::display) {
                    self.show_folder(&folder);
                } else {
                    self.open_folder(Folder::Exact(path.into()));
                }
            }
            links::Target::File(hit) => self.open_lookup(hit, Mode::Compare),
        }
    }

    pub(super) fn restore_uses(&mut self) {
        self.session.turn_to_search(true);
        if self.session.search.stale {
            self.refresh_picker(Duration::ZERO);
        }
    }

    // The name in a list of uses, or one that no file or definition has.
    pub(super) fn search_text(&mut self, text: String, base: bool) {
        self.show(Dialog::Content);
        self.session.turn_to_search(false);
        let disk = self.session.on_disk();
        let search = &mut self.session.search;
        search.list.query = text;
        search.options.kind = Kind::Literal;
        search.options.area = Area::All;
        search.base = base && !disk;
        self.search_after(Duration::ZERO);
    }

    pub(super) fn restore_search(&mut self) {
        let r = &mut self.session;
        r.turn_to_search(false);
        let disk = r.on_disk();
        let base = r.active_base() && !disk && !r.snapshot_only();
        let seed = match (&r.doc, &r.view.selection) {
            (Some(Document::Text(t)), Some(s))
                if s.head_page == t.page
                    && s.kind != SelectionKind::Search
                    && s.single_line()
                    && s.head.1.abs_diff(s.anchor.1) <= 512 =>
            {
                Some(s.text(t))
            }
            _ => None,
        };
        let saved = &mut r.search;
        // The disk search ignores Git filters. Keep the chosen area for the
        // next search in the comparison.
        if saved.disk != disk {
            saved.list.hits.clear();
        }
        // The dialog can close before the places of its results arrive.
        let stale = saved.outdated(r.list.filter()) || !saved.placed;
        let list = &mut saved.list;
        if let Some(text) = seed {
            if text != list.query || base != saved.base {
                list.query = text;
                list.hits.clear();
                saved.options.kind = Kind::Literal;
                saved.base = base;
            }
        } else if let Some(find) = r.view.find.open_pattern() {
            list.query.clone_from(&find.query);
            list.hits.clear();
            saved.options.kind = if find.regex {
                Kind::Regex
            } else {
                Kind::Literal
            };
            saved.options.case = find.case;
            saved.options.word = find.word;
            saved.base = base;
        } else if list.hits.is_empty() {
            saved.base = !r.list.all() && base;
        }
        if list.hits.is_empty() {
            self.search_after(Duration::ZERO);
        } else if stale {
            self.refresh_picker(Duration::ZERO);
        }
    }

    fn content_query(&mut self, delay: Duration) -> Query {
        let r = &mut self.session;
        // The words of a name are looked up everywhere.
        let (query, paths) = match r.search.origin {
            Origin::Search => (&r.search.list.query, r.list.filter().query.clone()),
            _ => (&r.search.symbol, String::new()),
        };
        let query = query.clone();
        r.search.options.paths = paths;
        r.search.placed = false;
        let (options, base, disk) = (r.search.options.clone(), r.search.base, r.search.disk);
        let ready = Instant::now() + delay;
        Query::Content(query, options, base, self.disk_paths(disk), ready)
    }

    // Use the comparison only if it is already here. Only an open picker can
    // reuse the names it has read.
    fn disk_paths(&self, disk: bool) -> search::paths::DiskPaths {
        let open = self.dialog.map(|_| self.picker.listing.clone());
        search::paths::DiskPaths {
            listing: open.unwrap_or_default(),
            comparison: self.session.s.clone().filter(|_| disk),
        }
    }

    pub(super) fn search(&mut self) {
        self.search_after(Duration::from_millis(65));
    }

    // The rows for the last query stay until there are new ones.
    pub(super) fn search_after(&mut self, delay: Duration) {
        let list = self.list_mut();
        list.chosen = 0;
        list.new_query = true;
        self.picker.keys = ListKeys::default();
        if self.searches() {
            self.session.search.active = None;
        }
        self.refresh_picker(delay);
    }

    pub(super) fn refresh_picker(&mut self, delay: Duration) {
        let disk = if self.searches() {
            let on_disk = self.session.on_disk();
            let search = &mut self.session.search;
            if search.uses.is_some() {
                self.picker.searching = true;
                self.follow_uses();
                return;
            }
            // The server is still looking.
            if search.origin == Origin::References {
                return;
            }
            if !search.named() {
                search.disk = on_disk;
            }
            search.disk
        } else {
            self.session.on_disk()
        };
        let Some(files) = self.session.files(disk) else {
            // Without a folder to fall back on, wait for the first scan.
            self.picker.searching = self.busy;
            let problem = self.session.issue.as_ref().filter(|_| !self.busy);
            self.picker.error = problem.map_or(String::new(), |(_, text)| text.clone());
            return;
        };
        self.jobs.cancel();
        self.picker.searching = false;
        let query = self.list().query.clone();
        let q = if self.dialog == Some(Dialog::Paths) {
            if let (name, Some(line), column) = links::place(&query)
                && name.is_empty()
                && let Some(file) = &self.session.current
            {
                let base = self.session.active_base();
                let hit = Hit {
                    line: Some(line),
                    column,
                    base,
                    disk: file.disk,
                    external: file.external,
                    ..Hit::file(file.path_on_side(self.session.s.as_deref(), base))
                };
                self.picker.error.clear();
                self.answer(vec![hit]);
                return;
            }
            let mut seen = std::collections::HashSet::new();
            let recent = (self.session.recent_files())
                .filter(|v| seen.insert(&v.hit.path))
                .take(20)
                .map(|v| v.hit.path.clone())
                .collect();
            let changes = !self.session.list.all();
            Query::Paths(query, changes, recent, self.disk_paths(disk))
        } else {
            if query.is_empty() && !self.session.search.named() {
                self.picker.error.clear();
                self.answer(vec![]);
                self.picker.unmatched = false;
                return;
            }
            self.session.search.stale = true;
            self.session.search.missed = None;
            self.picker.growing = false;
            self.content_query(delay)
        };
        self.picker.searching = true;
        self.jobs.search(files, q);
    }

    fn answer(&mut self, hits: Vec<Hit>) {
        // Definitions can still follow the files.
        self.picker.unmatched =
            hits.is_empty() && (self.picker.unmatched || !self.picker.searching);
        let list = self.list_mut();
        list.hits = hits;
        list.new_query = false;
    }

    fn results(&mut self, ctx: &Context, hits: Vec<Hit>) {
        if !self.list().new_query {
            if self.searches() {
                let search = &mut self.session.search;
                search.active = search
                    .active
                    .and_then(|i| search.list.hits.get(i))
                    .and_then(|h| locate(h, &hits));
            }
            // The first row is the best file until the reader picks another.
            let best = self.picker.growing && self.list().chosen == 0;
            let list = self.list_mut();
            let was = list.chosen;
            let kept = best || list.follow(&hits);
            self.picker.keys.reveal |= was != self.list().chosen;
            if !kept {
                self.picker.keys.cancel_open(ctx);
            }
        }
        self.answer(hits);
    }

    // The files on disk and those of the comparison report their changes
    // separately. Text means the text covered by the last content search.
    pub(super) fn refresh_results(&mut self, disk: bool, paths: bool, text: bool) {
        let listed = self.session.on_disk() == disk;
        if paths && listed {
            self.picker.listing = Default::default();
        }
        if text && !self.searches() {
            self.session.search.changed();
            if matches!(self.lookup, Some((_, Lookup::Step(_)))) {
                self.update_step();
            }
        }
        match self.dialog {
            // An edit can move a definition without changing any path.
            Some(Dialog::Paths) if listed => {}
            Some(Dialog::Content | Dialog::Uses) if text => {}
            _ => return,
        }
        self.refresh_picker(Duration::from_millis(65));
    }

    pub(super) fn open_result(&mut self, index: usize) {
        let list = self.list_mut();
        let Some(hit) = list.hits.get(index).cloned() else {
            return;
        };
        list.chosen = index;
        list.new_query = false;
        let line = hit.line.filter(|_| {
            self.dialog == Some(Dialog::Paths)
                && links::place(&self.picker.list.query).0.is_empty()
                && matches!(self.session.doc, Some(Document::Text(_)))
        });
        let dialog = self.dialog;
        self.close();
        if let Some(line) = line {
            self.seek(hit.base, line, hit.column);
            return;
        }
        match dialog {
            Some(Dialog::Content | Dialog::Uses) => {
                let search = &mut self.session.search;
                search.active = Some(index);
                let grouped = hit.lines > 0 && !search.stale;
                let mode = search.result_mode();
                self.open_lookup(hit, mode);
                if grouped {
                    self.result_message(index);
                }
            }
            Some(Dialog::Definition(_)) => self.open_lookup(hit, Mode::Compare),
            _ if hit.mark.is_some() => self.open_lookup(hit, Mode::Compare),
            _ => {
                let mode = if hit.base {
                    Mode::Previous
                } else {
                    self.list_mode()
                };
                self.open(hit, mode);
            }
        }
    }

    // Better results can still turn up. Starting over finds only a few at
    // first, which is no reason to take away the ones already listed. Text
    // that is searched again keeps them until the end.
    pub(super) fn partial_results(&mut self, ctx: &Context, hits: Vec<Hit>) {
        let list = self.list();
        let better = match self.dialog {
            Some(Dialog::Content) => self.picker.growing,
            Some(Dialog::Paths) => {
                hits.len() >= list.hits.iter().filter(|h| h.mark.is_none()).count()
            }
            // F4 waits for the end. A later file can still come next.
            _ => return,
        };
        if list.new_query || better {
            self.picker.growing = true;
            self.search_results(ctx, Origin::Search, Ok(hits), true);
        }
    }

    pub(super) fn search_results(
        &mut self,
        ctx: &Context,
        origin: Origin,
        mut hits: Result<Vec<Hit>, String>,
        partial: bool,
    ) {
        // Definitions of the same name come right after the files.
        self.picker.searching = partial || self.dialog == Some(Dialog::Paths);
        // The extra row distinguishes an exact fit from a partial list.
        if (self.searches() || matches!(self.lookup, Some((_, Lookup::Step(_)))))
            && let Ok(list) = &mut hits
        {
            let grouped = list.first().is_some_and(|h| h.lines > 0);
            let limit = if grouped {
                search::FILE_LIMIT
            } else {
                search::LIMIT
            };
            self.session.search.more = partial || list.len() > limit;
            list.truncate(limit);
            // The reader can narrow the words of a name before they are found.
            if self.session.search.named() {
                let words = Words::new(&self.session.search.list.query);
                list.retain(|h| words.matches(uses::texts(h)));
            }
            // The folder reader never waits for Git. Use change metadata
            // only if it is already available when the results arrive.
            if grouped
                && let Some(s) = &self.session.s
                && !s.changes.is_empty()
            {
                list.sort_by_cached_key(|h| h.result_change(Some(s)).is_none());
            }
        }
        if self.searches() {
            let search = &mut self.session.search;
            if search.origin == Origin::References {
                search.origin = origin;
            }
            search.stale = partial || hits.is_err();
        }
        if self.dialog.is_some() {
            // Definitions stay until the next ones as well, but Enter waits
            // if they would be all there is to open.
            let mut waiting = false;
            self.picker.error.clear();
            if self.dialog == Some(Dialog::Paths)
                && let Ok(hits) = &mut hits
            {
                waiting = self.picker.list.new_query && hits.is_empty();
                let definitions = self.picker.list.hits.iter().filter(|h| h.mark.is_some());
                hits.extend(definitions.cloned());
            }
            match hits {
                Ok(h) => {
                    self.results(ctx, h);
                    self.list_mut().new_query = waiting;
                }
                Err(e) => {
                    // What the same query found before still says something.
                    if self.list().new_query {
                        self.answer(vec![]);
                    }
                    self.picker.error = e;
                }
            }
            return;
        }
        match self.lookup.take() {
            Some((_, Lookup::Definition(word))) => match hits {
                // The definition itself leads to its uses.
                Ok(h)
                    if let Some(here) =
                        self.session.symbol().filter(|p| h.iter().any(|h| p.at(h))) =>
                {
                    self.navigate_symbol(here, crate::lsp::Target::References);
                }
                Ok(mut h) if h.len() == 1 => {
                    self.open_lookup(h.pop().unwrap(), Mode::Compare);
                    if origin == Origin::Words {
                        self.message(format!("Possible definition of {word} · From text"));
                    }
                }
                Ok(h) if !h.is_empty() => {
                    self.show(Dialog::Definition(origin));
                    self.picker.list.query = word;
                    self.picker.list.hits = h;
                }
                result => self.message(
                    result
                        .err()
                        .unwrap_or_else(|| format!("No definition found for {word}")),
                ),
            },
            Some((_, Lookup::Step(step))) => match hits {
                Ok(h) if !h.is_empty() => {
                    let step = self.session.search.refreshed_step(h, step);
                    self.advance_result(step);
                }
                result => {
                    let none = if self.session.search_filtered() {
                        "No matches left in these paths"
                    } else {
                        "No matches left"
                    };
                    self.message(result.err().unwrap_or_else(|| none.into()));
                }
            },
            Some((_, Lookup::Link(..) | Lookup::Place | Lookup::Handover(_))) | None => (),
        }
    }

    // Files never wait for the definitions or move because of them.
    pub(super) fn definitions_found(&mut self, ctx: &Context, found: Result<Vec<Hit>, String>) {
        self.picker.searching = false;
        let mut hits = self.picker.list.hits.clone();
        hits.retain(|h| h.mark.is_none());
        match found {
            Ok(found) => hits.extend(found),
            Err(e) if hits.is_empty() && self.picker.error.is_empty() => self.picker.error = e,
            Err(_) => {}
        }
        self.results(ctx, hits);
    }

    fn update_step(&mut self) {
        if self.session.search.uses.is_some() {
            self.follow_uses();
            return;
        }
        // The results on hand stay outdated until new ones replace them.
        self.session.search.stale = true;
        self.session.search.missed = None;
        let saved = &self.session.search;
        if let Some(files) = self.session.files(saved.disk) {
            let query = self.content_query(Duration::ZERO);
            self.jobs.search(files, query);
        }
    }

    pub(super) fn step_result(&mut self, back: bool) {
        let step = if back { -1 } else { 1 };
        if let Some((_, Lookup::Step(pending))) = &mut self.lookup {
            *pending += step;
            if *pending == 0 {
                self.interrupt();
            }
        } else if self.session.search.list.hits.is_empty() {
            self.dialog(if self.session.search.has_uses() {
                Dialog::Uses
            } else {
                Dialog::Content
            });
        } else if self.session.search.outdated(self.session.list.filter()) {
            self.look_up(Lookup::Step(step));
            self.update_step();
        } else {
            self.advance_result(step);
        }
    }

    pub(super) fn advance_result(&mut self, step: isize) {
        // Shift+F4 retraces results. Back returns to the departure point,
        // unless the reader has since moved somewhere else.
        let previous = if self.session.current_result().is_some() {
            None
        } else {
            self.session.visit()
        };
        let saved = &mut self.session.search;
        let count = saved.list.hits.len();
        let start = saved.active.unwrap_or(if step > 0 { count - 1 } else { 0 });
        let index = (start as isize + step).rem_euclid(count as isize) as usize;
        saved.active = Some(index);
        saved.list.chosen = index;
        let hit = saved.list.hits[index].clone();
        let mode = saved.result_mode();
        self.open_from(hit, mode, None, previous, Route::Lookup);
        self.result_message(index);
    }
    fn result_message(&mut self, index: usize) {
        let saved = &self.session.search;
        let keys = if saved.list.hits[index].lines > 0 {
            "F4 next file   F3 in file"
        } else {
            "F4 next   Shift+F4 previous"
        };
        self.message(format!(
            "{}   ·   {}   ·   {keys}",
            short(
                if saved.named() {
                    saved.word()
                } else {
                    &saved.list.query
                },
                52
            ),
            saved.counter(index)
        ));
    }
}

#[test]
fn a_refresh_keeps_the_cursor_on_its_line_and_says_when_it_is_gone() {
    let hit = |path: &str, line, text: &str| Hit {
        line: Some(line),
        preview: text.into(),
        ..Hit::file(path)
    };
    let mut list = List {
        hits: vec![hit("a", 1, "one"), hit("b", 5, "two"), hit("b", 9, "two")],
        chosen: 2,
        ..Default::default()
    };
    // Lines were added above, and the file ahead of it has another match.
    let moved = [
        hit("a", 1, "one"),
        hit("a", 2, "two"),
        hit("b", 6, "two"),
        hit("b", 10, "two"),
    ];
    assert!(list.follow(&moved));
    assert_eq!(list.chosen, 3);
    list.hits = moved.into();
    assert!(!list.follow(&[hit("a", 1, "one")]));
    assert!(!list.follow(&[hit("b", 10, "three")]));
}

#[test]
fn the_uses_of_a_name_leave_the_text_search_as_it_was() {
    let mut r = Session::new(Location::local("/project".into(), None));
    r.search.list.query = "text".into();
    assert!(!r.resumes_uses());
    r.turn_to_search(true);
    r.search = Search {
        origin: Origin::Words,
        options: search::Options::word(crate::language::Language::RPG),
        symbol: "name".into(),
        ..Default::default()
    };
    r.turn_to_search(false);
    assert_eq!(r.search.list.query, "text");
    assert_eq!(r.search.options, Default::default());
    assert!(r.resumes_uses());
    r.turn_to_search(true);
    assert!(r.search.symbol == "name" && r.search.stale);
}
