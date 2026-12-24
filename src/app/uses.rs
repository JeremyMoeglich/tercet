//! The uses of one name, narrowed by what they do and by field.
use super::*;
use crate::{
    lsp::{Use, Uses},
    usage::{Kind, Role},
};

pub(super) struct UsesList {
    uses: Uses,
    role: Option<Role>,
    member: Option<usize>,
    // The use behind each visible result.
    shown: Vec<usize>,
}

const ROLES: [Role; 6] = [
    Role::Call,
    Role::Construct,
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
        };
        // Start with what the name is for, if it has any.
        let first = match kind {
            Kind::Function => Role::Call,
            Kind::Type | Kind::Variant => Role::Construct,
            Kind::Field | Kind::Value => return list,
        };
        if list.count(Some(first), &[]) > 0 {
            list.role = Some(first);
        }
        list
    }

    fn matches(&self, u: &Use, role: Option<Role>, words: &[String]) -> bool {
        (role.is_none() || u.role == role)
            && match self.member {
                Some(m) => u.member == Some(m),
                None => !u.part,
            }
            && contains(&u.hit, words)
    }

    fn count(&self, role: Option<Role>, words: &[String]) -> usize {
        self.uses
            .items
            .iter()
            .filter(|u| self.matches(u, role, words))
            .count()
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
    }

    pub(super) fn filter_uses(&mut self) {
        let search = &mut self.session.search;
        search.active = None;
        search.list.chosen = 0;
        let Some(list) = &mut search.uses else {
            return;
        };
        let words = words(&search.list.query);
        list.shown = (0..list.uses.items.len())
            .filter(|&i| list.matches(&list.uses.items[i], list.role, &words))
            .collect();
        search.list.hits = list
            .shown
            .iter()
            .map(|&i| list.uses.items[i].hit.clone())
            .collect();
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
