use super::*;
use crate::links;
use crate::search::{self, Area, Kind};

#[derive(Default)]
pub(super) struct Search {
    pub query: String,
    pub origin: Origin,
    pub hits: Vec<Hit>,
    pub chosen: usize,
    pub(super) active: Option<usize>,
    pub(super) more: bool,
    stale: bool,
    pub base: bool,
    pub disk: bool,
    pub options: search::Options,
    // The name whose uses are listed. The query only narrows the list.
    pub symbol: String,
    pub uses: Option<super::uses::UsesList>,
}

impl Search {
    pub(super) fn counter(&self, hits: &[Hit], index: usize) -> String {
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

    pub fn invalidate(&mut self) {
        self.origin = Origin::Search;
        self.hits.clear();
        self.uses = None;
        self.active = None;
        self.stale = false;
    }

    // Leave closed searches alone until F4 or Ctrl+Shift+F needs them.
    // The old matches are anchors, never destinations after a change.
    pub fn changed(&mut self) {
        if self.origin == Origin::Search {
            self.stale = !self.hits.is_empty();
        } else {
            self.invalidate();
        }
    }

    // The sidebar filter also narrows the search. Following results after
    // changing it searches again instead of leaving the filtered files.
    fn outdated(&self, filter: &tree::Filter) -> bool {
        self.origin == Origin::Search && (self.stale || self.options.paths != filter.query)
    }

    fn refreshed_step(&mut self, hits: Vec<Hit>, mut step: isize) -> isize {
        let old = std::mem::replace(&mut self.hits, hits);
        self.stale = false;
        if let Some(start) = self.active.take() {
            // If the current match disappeared, the first survivor in the
            // requested direction is already one step away.
            let dir = step.signum();
            for distance in 0..old.len() as isize {
                let i = (start as isize + dir * distance).rem_euclid(old.len() as isize);
                let hit = &old[i as usize];
                if let Some(next) = locate(hit, &self.hits)
                    && (self.hits[next].preview == hit.preview
                        || hit.lines > 0 && self.hits[next].lines > 0)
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
        if self.disk {
            return false;
        }
        let left_changed = old.left != next.left || next.left == crate::git::INDEX;
        let right_changed = matches!(next.right.as_deref(), None | Some(crate::git::INDEX))
            || old.right != next.right;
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
        let i = self.search.active?;
        let h = self.search.hits.get(i)?;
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
                    && v.source_position(t)
                        .is_some_and(|(_, line, col)| h.line == Some(line) && h.column == col)
            }
            (Some(Document::Text(_)), None) => v.find.following_result(v.focus),
            _ => false,
        };
        here.then_some(i)
    }

    // The words of a name are looked up everywhere.
    pub(super) fn search_filtered(&self) -> bool {
        self.search.origin == Origin::Search && !self.filter.query.trim().is_empty()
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
        if let Some(viewer) = self.navigation_mut() {
            viewer.find();
            return;
        }
        match &mut self.doc {
            Some(Document::Text(t)) => self.view.open_find(t),
            Some(Document::Archive(dir)) => dir.focus_search = true,
            _ => {}
        }
    }

    pub(super) fn step_match(&mut self, back: bool) {
        if let Some(viewer) = self.navigation_mut() {
            viewer.step_match(back);
            return;
        }
        let result = self.current_result();
        let v = &mut self.view;
        let search = &self.search;
        if !v.find.open
            && let Some(Document::Text(t)) = &self.doc
            && v.selection
                .is_some_and(|s| s.kind == SelectionKind::Search && s.head_page == t.page)
        {
            if let Some(i) = result {
                let h = &search.hits[i];
                let query = match (&h.mark, search.options.kind) {
                    (Some(span), kind) if kind == Kind::Fuzzy || search.uses.is_some() => {
                        &h.preview[span.clone()]
                    }
                    _ => &search.query,
                };
                v.find
                    .follow_result(query, &search.options, v.selection.take());
            } else {
                v.open_find(t);
            }
        }
        v.find.step(back);
    }

    // Each picker validates these paths against its own source.
    fn recent_files(&self) -> impl Iterator<Item = &Visit> {
        self.visits().filter(|v| {
            !v.hit.external && self.current.as_ref().is_none_or(|h| h.path != v.hit.path)
        })
    }
}

impl App {
    pub(super) fn navigate_symbol(
        &mut self,
        pos: crate::lsp::Position,
        target: crate::lsp::Target,
    ) {
        let Some(files) = self.session.project() else {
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
        self.close();
        if target == crate::lsp::Target::References {
            self.dialog = Some(Dialog::Content);
            self.query.clear();
            self.focus = true;
            self.chosen = 0;
            self.searching = true;
            self.session.search = Search {
                base: pos.base,
                disk: files.comparison().is_none(),
                options: crate::search::Options::WORD,
                origin: Origin::References,
                symbol: pos.word.clone(),
                ..Default::default()
            };
        } else {
            self.lookup = Some((Instant::now(), Lookup::Definition(pos.word.clone())));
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
        self.close();
        let name = candidates.name().to_owned();
        self.lookup = Some((Instant::now(), Lookup::Link(name, otherwise)));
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
            links::Target::Url(url) => self
                .jobs
                .hand_off(url.to_string(), move || crate::desktop::browse(&url)),
            links::Target::Folder(path) => {
                self.jobs.hand_off(path.display().to_string(), move || {
                    crate::desktop::show_folder(&path)
                })
            }
            links::Target::File(hit) => self.open_lookup(hit, Mode::Compare),
        }
    }

    pub(super) fn restore_search(&mut self) {
        let r = &mut self.session;
        let disk = r.disk_list();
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
        if saved.disk != disk {
            saved.disk = disk;
            // The disk search ignores Git filters. Keep the chosen area
            // for the next search in the comparison.
            saved.invalidate();
        }
        self.query = std::mem::take(&mut saved.query);
        self.hits = std::mem::take(&mut saved.hits);
        self.chosen = saved.chosen;
        let stale = saved.outdated(&r.filter);
        saved.stale = false;
        if let Some(text) = seed {
            if text != self.query || base != saved.base {
                self.query = text;
                saved.options.kind = Kind::Literal;
                saved.base = base;
                self.hits.clear();
            }
        } else if let Some(find) = r.view.find.open_pattern() {
            self.query.clone_from(&find.query);
            saved.options.kind = if find.regex {
                Kind::Regex
            } else {
                Kind::Literal
            };
            saved.options.case = find.case;
            saved.options.word = find.word;
            saved.base = base;
            self.hits.clear();
        } else if self.hits.is_empty() {
            saved.base = !r.filter.all && base;
        }
        if self.hits.is_empty() && self.session.search.uses.is_none() {
            self.search_after(Duration::ZERO);
        } else if stale {
            self.refresh_picker(Duration::ZERO);
        }
    }

    fn content_query(&mut self, query: String, delay: Duration) -> Query {
        let r = &mut self.session;
        r.search.options.paths.clone_from(&r.filter.query);
        let (options, base, disk) = (r.search.options.clone(), r.search.base, r.search.disk);
        let ready = Instant::now() + delay;
        Query::Content(query, options, base, self.disk_paths(disk), ready)
    }

    // Use the comparison only if it is already here.
    fn disk_paths(&self, disk: bool) -> search::paths::DiskPaths {
        search::paths::DiskPaths {
            listing: self.listing.clone(),
            comparison: self.session.s.clone().filter(|_| disk),
        }
    }

    pub(super) fn search(&mut self) {
        self.search_after(Duration::from_millis(65));
    }

    pub(super) fn search_after(&mut self, delay: Duration) {
        self.chosen = 0;
        self.picker_keys = ListKeys::default();
        self.hits.clear();
        if self.dialog == Some(Dialog::Content) {
            self.session.search.origin = Origin::Search;
            self.session.search.uses = None;
            self.session.search.active = None;
        }
        self.refresh_picker(delay);
    }

    pub(super) fn refresh_picker(&mut self, delay: Duration) {
        let disk = if self.dialog == Some(Dialog::Content) {
            // A file change must never convert semantic references to a
            // text search for every identifier with the same spelling.
            if self.session.search.origin != Origin::Search {
                return;
            }
            self.session.search.disk
        } else {
            self.session.disk_list()
        };
        let Some(files) = self.session.files(disk) else {
            return;
        };
        self.search_error.clear();
        self.jobs.cancel();
        self.searching = false;
        let q = if self.dialog == Some(Dialog::Paths) {
            if let (name, Some(line), column) = links::place(&self.query)
                && name.is_empty()
                && let Some(file) = &self.session.current
            {
                let base = self.session.active_base();
                self.hits = vec![Hit {
                    line: Some(line),
                    column,
                    base,
                    disk: file.disk,
                    external: file.external,
                    ..Hit::file(file.path_on_side(self.session.s.as_deref(), base))
                }];
                return;
            }
            let mut seen = std::collections::HashSet::new();
            let recent = (self.session.recent_files())
                .filter(|v| seen.insert(&v.hit.path))
                .take(20)
                .map(|v| v.hit.path.clone())
                .collect();
            let changes = !self.session.filter.all;
            Query::Paths(self.query.clone(), changes, recent, self.disk_paths(disk))
        } else {
            if self.query.is_empty() {
                return;
            }
            self.content_query(self.query.clone(), delay)
        };
        self.searching = true;
        self.jobs.search(files, q);
    }

    fn results(&mut self, ctx: &Context, hits: Vec<Hit>) {
        if let Some(selected) = self.hits.get(self.chosen) {
            if self.dialog == Some(Dialog::Content) {
                let active = &mut self.session.search.active;
                *active = active
                    .and_then(|i| self.hits.get(i))
                    .and_then(|h| locate(h, &hits));
            }
            if let Some(next) = locate(selected, &hits) {
                if self.dialog == Some(Dialog::Content) && hits[next].preview != selected.preview {
                    self.picker_keys.cancel_open(ctx);
                }
                self.picker_keys.reveal |= next != self.chosen;
                self.chosen = next;
            } else {
                self.picker_keys.cancel_open(ctx);
            }
        }
        self.hits = hits;
    }

    // The files on disk and those of the comparison report their changes
    // separately. Text means the text covered by the last content search.
    pub(super) fn refresh_results(&mut self, disk: bool, paths: bool, text: bool) {
        let listed = self.session.disk_list() == disk;
        if paths && listed {
            self.listing = Default::default();
        }
        if text && self.dialog != Some(Dialog::Content) {
            self.session.search.changed();
            if matches!(self.lookup, Some((_, Lookup::Step(_)))) {
                self.update_step();
            }
        }
        match self.dialog {
            // An edit can move a definition without changing any path.
            Some(Dialog::Paths) if listed => {}
            Some(Dialog::Content) if text => {}
            _ => return,
        }
        self.refresh_picker(Duration::from_millis(65));
    }

    fn open_definition(&mut self, hit: Hit) {
        if let Some(here) = self.session.symbol()
            && hit.base == here.base
            && hit.line == Some(here.line)
            && hit.column == here.column
            && hit.relative() == here.path
        {
            self.close();
            self.message("Already at definition · Shift+F12 for references".into());
            return;
        }
        self.open_lookup(hit, Mode::Compare);
    }

    pub(super) fn open_result(&mut self, index: usize) {
        let Some(hit) = self.hits.get(index).cloned() else {
            return;
        };
        self.chosen = index;
        if self.dialog == Some(Dialog::Paths)
            && let Some(n) = hit.line
            && links::place(&self.query).0.is_empty()
            && matches!(self.session.doc, Some(Document::Text(_)))
        {
            self.seek(hit.base, n, hit.column);
            return;
        }
        match self.dialog {
            Some(Dialog::Content) => {
                self.session.search.active = Some(index);
                let grouped = hit.lines > 0;
                self.open_lookup(hit, self.session.search.result_mode());
                if grouped {
                    self.result_message(index);
                }
            }
            Some(Dialog::Definition) => self.open_definition(hit),
            _ if hit.mark.is_some() => self.open_definition(hit),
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

    pub(super) fn search_results(
        &mut self,
        ctx: &Context,
        origin: Origin,
        mut hits: Result<Vec<Hit>, String>,
    ) {
        // Definitions of the same name come right after the files.
        self.searching = self.dialog == Some(Dialog::Paths);
        // The extra row distinguishes an exact fit from a partial list.
        if (self.dialog == Some(Dialog::Content)
            || matches!(self.lookup, Some((_, Lookup::Step(_)))))
            && let Ok(list) = &mut hits
        {
            let grouped = list.first().is_some_and(|h| h.lines > 0);
            let limit = if grouped {
                search::FILE_LIMIT
            } else {
                search::LIMIT
            };
            self.session.search.more = list.len() > limit;
            list.truncate(limit);
            // The folder reader never waits for Git. Use change metadata
            // only if it is already available when the results arrive.
            if grouped
                && let Some(s) = &self.session.s
                && !s.changes.is_empty()
            {
                list.sort_by_cached_key(|h| h.result_change(Some(s)).is_none());
            }
        }
        if self.dialog == Some(Dialog::Content) {
            let search = &mut self.session.search;
            if search.origin == Origin::References {
                self.query = search.word().to_owned();
            }
            search.origin = origin;
        }
        if self.dialog.is_some() {
            if self.dialog == Some(Dialog::Paths)
                && let Ok(hits) = &mut hits
            {
                hits.extend(self.hits.extract_if(.., |h| h.mark.is_some()));
            }
            match hits {
                Ok(h) => self.results(ctx, h),
                Err(e) => {
                    self.hits.clear();
                    self.search_error = e;
                }
            }
            return;
        }
        match self.lookup.take() {
            Some((_, Lookup::Definition(word))) => match hits {
                Ok(mut h) if h.len() == 1 => {
                    self.open_definition(h.pop().unwrap());
                    if origin == Origin::Words {
                        self.message(format!("Possible definition of {word} · From text"));
                    }
                }
                Ok(h) if !h.is_empty() => {
                    self.dialog(Dialog::Definition);
                    self.query = word;
                    self.hits = h;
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
            Some((_, Lookup::Link(..))) | None => (),
        }
    }

    // Files never wait for the definitions or move because of them.
    pub(super) fn definitions_found(&mut self, ctx: &Context, found: Result<Vec<Hit>, String>) {
        self.searching = false;
        match found {
            Ok(found) => {
                let mut hits = self.hits.clone();
                hits.retain(|h| h.mark.is_none());
                hits.extend(found);
                self.results(ctx, hits);
            }
            Err(e) if self.hits.is_empty() && self.search_error.is_empty() => self.search_error = e,
            Err(_) => {}
        }
    }

    fn update_step(&mut self) {
        // The results on hand stay outdated until new ones replace them.
        self.session.search.stale = true;
        let saved = &self.session.search;
        if let Some(files) = self.session.files(saved.disk) {
            let query = self.content_query(saved.query.clone(), Duration::ZERO);
            self.jobs.search(files, query);
        }
    }

    pub(super) fn step_result(&mut self, back: bool) {
        let step = if back { -1 } else { 1 };
        if let Some((_, Lookup::Step(pending))) = &mut self.lookup {
            *pending += step;
            if *pending == 0 {
                self.close();
            }
        } else if self.session.search.hits.is_empty() {
            self.dialog(Dialog::Content);
        } else if self.session.search.outdated(&self.session.filter) {
            self.lookup = Some((Instant::now(), Lookup::Step(step)));
            self.update_step();
        } else {
            self.advance_result(step);
        }
    }

    fn advance_result(&mut self, step: isize) {
        // Shift+F4 retraces results. Back returns to the departure point,
        // unless the reader has since moved somewhere else.
        let previous = if self.session.current_result().is_some() {
            None
        } else {
            self.session.visit()
        };
        let saved = &mut self.session.search;
        let count = saved.hits.len();
        let start = saved.active.unwrap_or(if step > 0 { count - 1 } else { 0 });
        let index = (start as isize + step).rem_euclid(count as isize) as usize;
        saved.active = Some(index);
        saved.chosen = index;
        let hit = saved.hits[index].clone();
        let mode = saved.result_mode();
        self.open_from(hit, mode, None, previous, Route::Lookup);
        self.result_message(index);
    }
    fn result_message(&mut self, index: usize) {
        let saved = &self.session.search;
        let keys = if saved.hits[index].lines > 0 {
            "F4 next file   F3 in file"
        } else {
            "F4 next   Shift+F4 previous"
        };
        self.message(format!(
            "{}   ·   {}   ·   {keys}",
            short(
                if saved.uses.is_some() {
                    saved.word()
                } else {
                    &saved.query
                },
                52
            ),
            saved.counter(&saved.hits, index)
        ));
    }
}
