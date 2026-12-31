//! Open a worktree, look at a branch without checking it out, or switch one.
use super::*;

enum Choice {
    Worktree(PathBuf),
    Branch(String),
    Switch(String),
}

impl App {
    pub(super) fn worktree_picker(&mut self, ctx: &Context) {
        let modal = list_modal(ctx, Id::unique("worktrees"));
        match self.list_dialog(ctx, modal, 700., Self::worktree_list) {
            None => {}
            Some(Choice::Switch(name)) => {
                self.start_checkout(crate::checkout::Goal::Branch(name), None);
            }
            Some(Choice::Branch(name)) => {
                if let Some(root) = self.session.location.root() {
                    let cmp = Compare::through(format!("refs/heads/{name}"));
                    self.compare_to(
                        ctx,
                        Location::local(root.to_owned(), Some(cmp)),
                        Switch::Compare,
                    );
                    ctx.request_discard("Viewing local branch");
                }
            }
            Some(Choice::Worktree(path)) => {
                self.open_worktree(ctx, path);
                ctx.request_discard("Switched place");
            }
        }
    }

    fn worktree_list(&mut self, ui: &mut Ui) -> Option<Choice> {
        let d = Dialog::Trees;
        let searching = self.picker.searching;
        let title = "Worktrees and local branches";
        list_title(ui, title, "", searching, "", |_| {});
        ui.add_space(6.);
        let hint = "Branch, commit subject or worktree path";
        let (_, reset) = self.list_query(ui, d, hint, f32::INFINITY);
        let rows = Rows::new(&self.foil, self.hover_rows, 48., list_room(ui));
        let switch_key =
            !searching && ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter));
        let keys = self.picker.read_keys(ui, query_id(d), rows.fit(), true);

        let query = &self.picker.list.query;
        let words = Words::new(query);
        let checkouts = &self.picker.checkouts;
        let trees: Vec<_> = (checkouts.trees.iter())
            .filter(|w| words.matches([&*w.branch, &w.subject, &w.root.to_string_lossy()]))
            .collect();
        let branches: Vec<_> = (checkouts.branches.iter())
            .filter(|(name, subject)| words.matches([&**name, subject]))
            .collect();
        let home = trees
            .iter()
            .position(|w| Some(w.root.as_path()) == self.session.location.root());
        let branch = |i: usize| i.checked_sub(trees.len()).and_then(|i| branches.get(i));
        let mut chosen = self.picker.list.chosen;
        if reset || keys.reveal {
            let tree = if query.is_empty() && self.session.snapshot() {
                home
            } else {
                trees.iter().position(|w| w.branch == *query)
            };
            let named = || branches.iter().position(|(name, _)| name == query);
            chosen = tree
                .or_else(|| named().map(|i| i + trees.len()))
                .unwrap_or(0);
        }
        let returning = self.session.worktree_return().is_some();
        // Checking out over SSH isn't possible yet.
        let here = self.session.location.host().is_none();
        let count = trees.len() + branches.len();
        let mut switch = None;
        let picked = rows.show(ui, count, &mut chosen, &keys, reset, |ui, row| {
            if let Some((name, subject)) = branch(row.index) {
                // Reserve the secondary action's space even when hidden.
                // "View" must never turn into "Switch" under the cursor.
                let area =
                    Rect::from_center_size(row.rect.right_center() - vec2(46., 0.), vec2(80., 30.));
                if here && (row.chosen || row.hover) && switch_button(ui, area, row.ink.dim) {
                    switch = Some(name.clone());
                }
                let verb = if self.session.viewed_branch() == Some(name.as_str()) {
                    "Viewing"
                } else {
                    "View"
                };
                self.checkout_row(
                    ui,
                    row,
                    Icon::GitBranch,
                    (name, ""),
                    subject,
                    (verb, area.left()),
                );
                return;
            }
            let tree = trees[row.index];
            let verb = match (home == Some(row.index), self.session.snapshot()) {
                (false, _) => "Open",
                (true, false) => "Current",
                (true, true) if returning => "Return",
                (true, true) => "On disk",
            };
            let place = self.places.checked_out(tree);
            let name = place.map_or_else(|| tree.branch.clone(), Location::label);
            let note = format!("    {}", tree.summary);
            let mut detail = tree.root.display().to_string();
            if !tree.subject.is_empty() {
                detail = format!("{}   ·   {detail}", tree.subject);
            }
            let right = row.rect.right();
            self.checkout_row(
                ui,
                row,
                Icon::FolderOpen,
                (&name, &note),
                &detail,
                (verb, right),
            );
        });
        let none = if query.is_empty() { "" } else { "No matches" };
        if !self.picker.note(ui, count, none) {
            let help = if returning && Some(chosen) == home {
                "Enter   Return to previous comparison"
            } else if chosen < trees.len() {
                "Enter   Open existing worktree"
            } else if !here {
                "Enter   View read-only"
            } else {
                "Enter   View read-only      Shift+Enter   Switch…"
            };
            list_footer(ui, &format!("{} of {count}", chosen + 1), help, |_| {});
        }
        if switch_key && let Some((name, _)) = branch(chosen) {
            switch = Some(name.clone());
        }
        let picked = picked.map(|i| match branch(i) {
            Some((name, _)) => Choice::Branch(name.clone()),
            None => Choice::Worktree(trees[i].root.clone()),
        });
        self.picker.list.chosen = chosen;
        switch.map(Choice::Switch).or(picked)
    }

    fn checkout_row(
        &self,
        ui: &Ui,
        row: Row,
        icon: Icon,
        (title, note): (&str, &str),
        detail: &str,
        (verb, right): (&str, f32),
    ) {
        let r = row.rect;
        let p = ui.painter().with_clip_rect(r.shrink2(vec2(8., 0.)));
        let at = r.left_center() + vec2(20., 0.);
        self.icons.paint(&p, icon, at, 16., row.ink.dim);
        p.text(
            pos2(right - 12., r.center().y),
            Align2::RIGHT_CENTER,
            verb,
            FontId::proportional(12.),
            row.ink.dim,
        );
        let text = r.with_min_x(r.left() + 40.).with_max_x(right - 76.);
        row.details(ui, text, title, note, detail);
    }
}

fn switch_button(ui: &mut Ui, area: Rect, color: Color32) -> bool {
    let switch = Button::new(label("Switch…", color)).frame_when_inactive(false);
    ui.place(area, switch)
        .on_hover_text("Choose a worktree to check out this branch  ·  Shift+Enter")
        .clicked()
}
