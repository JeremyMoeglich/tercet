//! Every use of a name and what it does there. For a type this includes its
//! fields and variants, which also find literals that never name the type.
use super::{navigation::preview, *};
use crate::{
    language::Purpose,
    usage::{Kind, Member, Role, Source},
};
use std::io::Read;

const LIMIT: usize = 20_000;
const MEMBERS: usize = 200;
pub(super) const BYTES: u64 = 64 << 20;

#[derive(Clone, Serialize, Deserialize)]
pub struct Use {
    pub hit: Hit,
    // Unknown for a language whose syntax we don't read.
    pub role: Option<Role>,
    pub member: Option<usize>,
    // A literal counts once however many fields it sets.
    pub part: bool,
    // Lines of the same call, literal or implementation below this one.
    pub below: usize,
    test: bool,
}

pub struct Uses {
    pub kind: Kind,
    pub members: Vec<Member>,
    // The type and the member of it that was asked about.
    pub owner: Option<(String, usize)>,
    pub items: Vec<Use>,
    pub limited: bool,
}

impl Session {
    pub fn uses(
        &mut self,
        files: &Files,
        pos: &Position,
        cancel: impl Fn() -> bool,
    ) -> Result<Uses> {
        let question = Question::Elsewhere;
        self.agree(files, &pos.path, pos.language, pos.base, question, &cancel)?;
        let root = files.root();
        // A partial list would look complete.
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let end = Instant::now() + patience("textDocument/references");
        server.settle(end, &cancel)?;
        if let Some(reason) = &server.failed {
            bail!("{reason}");
        }
        let definitions = self.definitions(root, pos, &cancel)?;
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let mut direct = server.references(root, pos.line, pos.column, &cancel)?;

        let several = definitions.len() > 1;
        let own = definitions.first().filter(|h| !h.external);
        let declared = own.and_then(|at| {
            let path = at.relative().into_owned();
            let language = Language::detect(&at.path, "");
            let text = read(root, &path, &mut BYTES.clone())?;
            let declaration =
                Source::parse(language, &text)?.declaration(at.line.unwrap_or(0), at.column)?;
            Some((path, language, declaration))
        });
        let mut found = vec![];
        let mut kind = Kind::Value;
        let mut members = vec![];
        let mut owner = None;
        let mut limited = false;
        if let Some((path, language, d)) = declared {
            kind = d.kind;
            members = d.members;
            let most = MEMBERS.max(d.member.map_or(0, |m| m + 1));
            limited = members.len() > most;
            members.truncate(most);
            owner = d.member.map(|m| (d.name, m));
            // A field read through a union belongs to several types, so none
            // of them can stand for it.
            if let Some((_, m)) = owner
                && several
            {
                kind = members[m].kind;
                members.clear();
                owner = None;
            }
            if !members.is_empty() {
                let server = self.document(root, &path, language, false, &cancel)?;
                let mut references = |line, column, member| -> Result<()> {
                    let hits = server.references(root, line, column, &cancel)?;
                    found.extend(hits.into_iter().map(|hit| (hit, member)));
                    Ok(())
                };
                if owner.is_some() {
                    references(d.line, d.column, None)?;
                }
                for (i, m) in members.iter().enumerate() {
                    references(m.line, m.column, Some(i))?;
                }
            }
            if kind == Kind::Function
                && language.0 == "Rust"
                && let Some(own) = own
                && let Some(calls) = self.through_trait(root, pos, own, &cancel)?
            {
                direct = calls;
            }
            // The uses of a method leave out the classes that implement it.
            let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
            if kind == Kind::Function && server.name == TS {
                let method = "textDocument/implementation";
                let reply = server.query(method, pos.line, pos.column, &cancel)?;
                let mut versions = places(root, &reply);
                // A call leads to one overload, a declaration to all of them.
                for at in &definitions {
                    let language = Language::detect(&at.path, "");
                    let server = self.document(root, &at.relative(), language, false, &cancel)?;
                    let line = at.line.unwrap_or(0);
                    let overloads = server.definitions(root, line, at.column, &cancel)?;
                    versions.retain(|v| !overloads.contains(v));
                }
                direct.extend(versions);
            }
        }
        if owner.is_none() {
            found.extend(direct.into_iter().map(|hit| (hit, None)));
        }
        found.sort_by(|(a, i), (b, j)| {
            (&a.path, a.line, a.column, i).cmp(&(&b.path, b.line, b.column, j))
        });
        found.dedup();
        limited |= found.len() > LIMIT;
        found.truncate(LIMIT);

        let variants: Vec<_> = members
            .iter()
            .filter(|m| m.kind == Kind::Variant)
            .map(|m| m.name.as_str())
            .collect();
        let mut items = vec![];
        let mut budget = BYTES;
        for group in found.chunk_by(|a, b| a.0.path == b.0.path) {
            ensure!(!cancel(), "Cancelled");
            let path = group[0].0.relative().into_owned();
            let text = read(root, &path, &mut budget).unwrap_or_default();
            let source = Source::parse(Language::detect(&group[0].0.path, ""), &text);
            let start = items.len();
            let mut literals = HashSet::new();
            let mut calls = vec![];
            for (hit, member) in group {
                let mut item = Use {
                    hit: hit.clone(),
                    role: None,
                    member: *member,
                    part: false,
                    below: 0,
                    test: Purpose::of(&hit.path) == Purpose::Test,
                };
                if let Some(source) = &source {
                    let kind = member.map_or(kind, |i| members[i].kind);
                    let at = (hit.line.unwrap(), hit.column);
                    let Some(usage) = source.usage(at, kind, &variants) else {
                        continue;
                    };
                    item.role = Some(usage.role);
                    item.below = usage.end.saturating_sub(at.0);
                    item.hit.within = usage.within;
                    item.test |= usage.test;
                    if let Some(method) = usage.method {
                        calls.push((items.len(), method));
                    }
                    if usage.role == Role::Construct && member.is_some() {
                        item.part = kind == Kind::Field;
                    }
                    if usage.role == Role::Construct {
                        if !item.part {
                            literals.insert(usage.site);
                        } else if literals.insert(usage.site) {
                            // No name introduces this literal. Lead to its start.
                            items.push(Use {
                                hit: Hit {
                                    line: Some(usage.site.0),
                                    column: usage.site.1,
                                    ..item.hit.clone()
                                },
                                role: item.role,
                                member: None,
                                part: false,
                                below: usage.end.saturating_sub(usage.site.0),
                                test: item.test,
                            });
                        }
                    }
                }
                items.push(item);
            }
            // rust-analyzer marks the methods that borrow their receiver mutably.
            if !calls.is_empty()
                && let Ok(changing) = self.changing_methods(root, &path, &cancel)
            {
                for (i, at) in calls {
                    if changing.contains(&at) {
                        items[i].role = Some(Role::Write);
                    }
                }
            }
            let part = &mut items[start..];
            part.sort_by_key(|u| (u.hit.line, u.hit.column));
            let mut hits: Vec<_> = part.iter().map(|u| u.hit.clone()).collect();
            preview(&mut hits, &text, pos);
            for (item, hit) in part.iter_mut().zip(hits) {
                item.hit = hit;
            }
        }
        items.sort_by_key(|u| u.test);
        for item in &mut items {
            self.place(files, &mut item.hit);
        }
        Ok(Uses {
            kind,
            members,
            owner,
            items,
            limited,
        })
    }

    // A call through a trait can reach any version of a method, but the server
    // lists it only for the trait. Of what it lists there, leave out the calls
    // that name another version. None if this is no version of a trait's method
    // or the trait comes from a library, whose methods are called everywhere.
    fn through_trait(
        &mut self,
        root: &Path,
        pos: &Position,
        own: &Hit,
        cancel: &impl Fn() -> bool,
    ) -> Result<Option<Vec<Hit>>> {
        const REFERENCES: &str = "textDocument/references";
        let mut ask = |path: &Path, (line, column), question| -> Result<Vec<Hit>> {
            let server = self.document(root, path, pos.language, false, cancel)?;
            Ok(places(root, &server.query(question, line, column, cancel)?))
        };
        let place = |h: &Hit| (h.line.unwrap_or(0), h.column);
        let same = |h: &Hit| h.path == own.path && place(h) == place(own);
        let declared = ask(
            &pos.path,
            (pos.line, pos.column),
            "textDocument/declaration",
        )?;
        let Some(method) = declared.first().filter(|h| !same(h)) else {
            return Ok(None);
        };
        let versions = ask(
            &method.relative(),
            place(method),
            "textDocument/implementation",
        )?;
        let mut found = ask(&method.relative(), place(method), REFERENCES)?;
        let mut others = HashSet::new();
        for version in versions {
            if !same(&version) {
                let calls = ask(&version.relative(), place(&version), REFERENCES)?;
                others.extend(calls.into_iter().map(|h| (place(&h), h.path)));
            }
            others.insert((place(&version), version.path));
        }
        found.retain(|h| !others.contains(&(place(h), h.path.clone())));
        Ok(Some(found))
    }

    fn changing_methods(
        &mut self,
        root: &Path,
        path: &Path,
        cancel: &impl Fn() -> bool,
    ) -> Result<HashSet<(usize, usize)>> {
        let server = self
            .servers
            .iter_mut()
            .find(|s| s.name == RA)
            .context("No server")?;
        let uri = Url::from_file_path(root.join(path))
            .map_err(|_| anyhow::anyhow!("Invalid file path"))?;
        let bit = server.mutable.context("No token types")?;
        let reply = server.call(
            "textDocument/semanticTokens/full",
            json!({"textDocument":{"uri":uri.as_str()}}),
            cancel,
        )?;
        // Each token is five numbers, positioned from the one before it.
        let data: Vec<_> = reply["data"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| n.as_u64().unwrap_or(0) as usize)
            .collect();
        let (mut line, mut column) = (0, 0);
        let mut found = HashSet::new();
        for t in data.as_chunks::<5>().0 {
            if t[0] > 0 {
                line += t[0];
                column = 0;
            }
            column += t[1];
            if t[4] >> bit & 1 == 1 {
                found.insert((line, column));
            }
        }
        Ok(found)
    }
}

fn places(root: &Path, reply: &Value) -> Vec<Hit> {
    let list = reply.as_array().into_iter().flatten();
    list.filter_map(|loc| navigation::location(root, loc, Target::References))
        .collect()
}

impl Server {
    fn references(
        &mut self,
        root: &Path,
        line: usize,
        column: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<Vec<Hit>> {
        let reply = self.query("textDocument/references", line, column, cancel)?;
        Ok(places(root, &reply))
    }
}

pub(super) fn read(root: &Path, path: &Path, budget: &mut u64) -> Option<String> {
    if !files::entry_type(root, path)?.is_file() {
        return None;
    }
    let mut reader = std::fs::File::open(root.join(path))
        .ok()?
        .take((*budget).min(16 << 20));
    let limit = reader.limit();
    let mut text = String::new();
    let result = reader.read_to_string(&mut text);
    *budget -= limit - reader.limit();
    result.ok()?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Some(text)
}
