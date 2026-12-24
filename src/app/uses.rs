//! The uses of one name, narrowed by what they do and by field.
//! It answers the question as it was asked. Edits move its entries or strike
//! them off, so whoever goes through them always knows what is left.
use super::*;
use crate::{
    lsp::Uses,
    usage::{Kind, Role},
};
use std::collections::HashSet;

pub(super) struct UsesList {
    uses: Uses,
    role: Option<Role>,
    member: Option<usize>,
    // The use behind each visible result.
    shown: Vec<usize>,
    // The name no longer stands there. Undoing the edit brings it back.
    gone: HashSet<usize>,
    // On lines that the comparison changed.
    touched: HashSet<usize>,
}

const ROLES: [Role; 7] = [
    Role::Call,
    Role::Construct,
    Role::Implement,
    Role::Write,
    Role::Read,
    Role::Mention,
    Role::Import,
];

impl UsesList {
    fn new(uses: Uses) -> Self {
        let member = uses.owner.as_ref().map(|(_, m)| *m);
        let kind = member.map_or(uses.kind, |m| uses.members[m].kind);
        let mut list = Self {
            uses,
            role: None,
            member,
            shown: vec![],
            gone: HashSet::new(),
            touched: HashSet::new(),
        };
        // Start with what the name is for, if it has any.
        let first = match kind {
            Kind::Function => Role::Call,
            Kind::Type | Kind::Variant => Role::Construct,
            Kind::Field | Kind::Value => return list,
        };
        list.role = [first, Role::Implement]
            .map(Some)
            .into_iter()
            .find(|&role| list.count(role, &[]) > 0)
            .flatten();
        list
    }

    fn matches(&self, index: usize, role: Option<Role>, words: &[String]) -> bool {
        let u = &self.uses.items[index];
        !self.gone.contains(&index)
            && (role.is_none() || u.role == role)
            && match self.member {
                Some(m) => u.member == Some(m),
                None => !u.part,
            }
            && contains(&u.hit, words)
    }

    fn count(&self, role: Option<Role>, words: &[String]) -> usize {
        (0..self.uses.items.len())
            .filter(|&i| self.matches(i, role, words))
            .count()
    }

    fn narrow(&mut self, query: &str) -> Vec<Hit> {
        let words = words(query);
        self.shown = (0..self.uses.items.len())
            .filter(|&i| self.matches(i, self.role, &words))
            .collect();
        let hit = |&i: &usize| self.uses.items[i].hit.clone();
        self.shown.iter().map(hit).collect()
    }

    pub fn shrunk(&self) -> bool {
        !self.gone.is_empty()
    }

    pub fn touched(&self, row: usize) -> bool {
        self.touched.contains(&self.shown[row])
    }

    // The chosen field or variant, without the variant that has it.
    pub fn member(&self) -> Option<&str> {
        let name = &self.uses.members[self.member?].name;
        name.rsplit('.').next()
    }

    fn label(&self, role: Role) -> &'static str {
        match role {
            Role::Call => "Calls",
            Role::Construct => "Constructed",
            Role::Implement => "Implemented",
            Role::Write => "Changed",
            Role::Read if self.uses.kind == Kind::Function => "As a value",
            Role::Read => "Read",
            Role::Mention => "Mentioned",
            Role::Import => "Imported",
        }
    }
}

pub(super) fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

pub(super) fn contains(hit: &Hit, words: &[String]) -> bool {
    let texts = [&hit.within, &hit.path, &hit.preview];
    let mut words = words.iter();
    words.all(|w| texts.iter().any(|text| text.to_lowercase().contains(w)))
}

impl App {
    pub(super) fn show_uses(&mut self, uses: Uses) {
        self.picker.searching = false;
        let search = &mut self.session.search;
        search.more = uses.limited;
        if let Some((name, _)) = &uses.owner {
            search.symbol.clone_from(name);
        }
        search.uses = Some(UsesList::new(uses));
        self.filter_uses();
        self.follow_uses();
    }

    pub(super) fn follow_uses(&mut self) {
        let files = self.session.files(self.session.search.disk);
        let search = &mut self.session.search;
        let (Some(files), Some(list)) = (files, &search.uses) else {
            return;
        };
        // Until they are found, the places on hand are only anchors.
        search.stale = true;
        let places = (list.uses.items.iter())
            .map(|u| (u.hit.clone(), u.below))
            .collect();
        let root = files.root().to_owned();
        self.jobs.follow(root, self.session.s.clone(), places);
    }

    pub(super) fn uses_followed(&mut self, ctx: &Context, found: Vec<Option<(Hit, bool)>>) {
        let step = match self.lookup {
            Some((_, Lookup::Step(step))) => step,
            _ => 0,
        };
        let search = &mut self.session.search;
        let Some(list) = &mut search.uses else {
            return;
        };
        self.picker.searching = false;
        search.stale = false;
        list.gone.clear();
        list.touched.clear();
        for (i, place) in found.into_iter().enumerate() {
            let Some((hit, touched)) = place else {
                list.gone.insert(i);
                continue;
            };
            list.uses.items[i].hit = hit;
            if touched {
                list.touched.insert(i);
            }
        }
        let was = std::mem::take(&mut list.shown);
        let rows = &mut search.list;
        rows.hits = list.narrow(&rows.query);
        // The next use takes the row of one that is gone.
        let row = |i: usize| list.shown.partition_point(|&shown| shown < i);
        if let Some(&i) = was.get(rows.chosen) {
            let next = row(i).min(rows.hits.len().saturating_sub(1));
            self.picker.keys.reveal |= next != rows.chosen;
            rows.chosen = next;
            if list.shown.get(next) != Some(&i) {
                self.picker.keys.cancel_open(ctx);
            }
        }
        search.active = search.active.and_then(|n| was.get(n)).and_then(|&i| {
            let next = row(i);
            // Stand before it, so that one step in either direction leads
            // to the first use that is left.
            let gone = list.shown.get(next) != Some(&i);
            if gone && step >= 0 {
                next.checked_sub(1)
            } else {
                Some(next)
            }
        });
        if step != 0 {
            self.lookup = None;
            if self.session.search.list.hits.is_empty() {
                self.message("No uses left".into());
            } else {
                self.advance_result(step);
            }
        }
    }

    pub(super) fn filter_uses(&mut self) {
        let search = &mut self.session.search;
        search.active = None;
        search.list.chosen = 0;
        let Some(list) = &mut search.uses else {
            return;
        };
        search.list.hits = list.narrow(&search.list.query);
    }

    pub(super) fn uses_filter(&mut self, ui: &mut Ui) {
        let search = &mut self.session.search;
        let Some(list) = &mut search.uses else {
            return;
        };
        let words = words(&search.list.query);
        let was = (list.role, list.member);
        let present: Vec<_> = ROLES
            .into_iter()
            .filter(|&role| list.uses.items.iter().any(|u| u.role == Some(role)))
            .collect();
        if present.is_empty() {
            return;
        }
        ui.add_space(6.);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            let options = std::iter::once(None).chain(present.into_iter().map(Some));
            for role in options {
                let name = role.map_or("All", |r| list.label(r));
                let count = list.count(role, &words);
                let color = if count > 0 || list.role == role {
                    FG
                } else {
                    DIM
                };
                let text = label(format!("{name}  {count}"), color);
                if ui.selectable_label(list.role == role, text).clicked() {
                    list.role = role;
                }
            }
            if !list.uses.members.is_empty() {
                let name = |m: Option<usize>| match m {
                    Some(m) => list.uses.members[m].name.as_str(),
                    None if list.uses.members.iter().any(|m| m.kind == Kind::Variant) => {
                        "Every variant"
                    }
                    None => "Every field",
                };
                let mut member = list.member;
                ComboBox::from_id_salt("uses-member")
                    .selected_text(name(member))
                    .width(120.)
                    .height(360.)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut member, None, name(None));
                        for m in 0..list.uses.members.len() {
                            let m = Some(m);
                            ui.selectable_value(&mut member, m, name(m));
                        }
                    });
                list.member = member;
            }
        });
        if was != (list.role, list.member) {
            self.filter_uses();
        }
    }
}
