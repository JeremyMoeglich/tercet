//! Every use of a name and what it does there. For a type this includes its
//! fields and variants, which also find literals that never name the type.
use super::{navigation::preview, *};
use crate::{
    files,
    search::Hit,
    usage::{Kind, Member, Role, Source},
};
use std::{collections::HashSet, io::Read};

const LIMIT: usize = 20_000;
const MEMBERS: usize = 200;
const BYTES: u64 = 64 << 20;

pub struct Use {
    pub hit: Hit,
    // Unknown for a language whose syntax we don't read.
    pub role: Option<Role>,
    pub within: String,
    pub member: Option<usize>,
    // A literal counts once however many fields it sets.
    pub part: bool,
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
    pub fn uses(&mut self, root: &Path, pos: &Position, cancel: impl Fn() -> bool) -> Result<Uses> {
        ensure!(!pos.base, "Historical source");
        // A partial list would look complete.
        self.document(root, &pos.path, pos.language, false, &cancel)?
            .settle(&cancel)?;
        let declared = self.lookup(root, pos, &cancel)?;
        let server = self.document(root, &pos.path, pos.language, false, &cancel)?;
        let direct = server.query("textDocument/references", pos.line, pos.column, &cancel)?;
        let places = server.query("textDocument/definition", pos.line, pos.column, &cancel)?;

        let declared = declared.filter(|h| !h.external).and_then(|at| {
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
        if let Some((path, language, d)) = declared {
            kind = d.kind;
            members = d.members;
            members.truncate(MEMBERS.max(d.member.map_or(0, |m| m + 1)));
            owner = d.member.map(|m| (d.name, m));
            // A field read through a union belongs to several types, so none
            // of them can stand for it.
            if let Some((_, m)) = owner
                && places.as_array().is_some_and(|p| p.len() > 1)
            {
                kind = members[m].kind;
                members.clear();
                owner = None;
            }
            if !members.is_empty() {
                let server = self.document(root, &path, language, false, &cancel)?;
                let mut references = |line, column, member| -> Result<()> {
                    let reply = server.query("textDocument/references", line, column, &cancel)?;
                    collect(root, &reply, member, &mut found);
                    Ok(())
                };
                if owner.is_some() {
                    references(d.line, d.column, None)?;
                }
                for (i, m) in members.iter().enumerate() {
                    references(m.line, m.column, Some(i))?;
                }
            }
        }
        if owner.is_none() {
            collect(root, &direct, None, &mut found);
        }
        found.sort_by(|(a, i), (b, j)| {
            (&a.path, a.line, a.column, i).cmp(&(&b.path, b.line, b.column, j))
        });
        found.dedup();
        let limited = found.len() > LIMIT;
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
                    within: String::new(),
                    member: *member,
                    part: false,
                    test: test_file(&hit.path),
                };
                if let Some(source) = &source {
                    let kind = member.map_or(kind, |i| members[i].kind);
                    let at = (hit.line.unwrap(), hit.column);
                    let Some(usage) = source.usage(at, kind, &variants) else {
                        continue;
                    };
                    item.role = Some(usage.role);
                    item.within = usage.within;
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
                                    ..hit.clone()
                                },
                                role: item.role,
                                within: item.within.clone(),
                                member: None,
                                part: false,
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
        Ok(Uses {
            kind,
            members,
            owner,
            items,
            limited,
        })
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

fn collect(root: &Path, reply: &Value, member: Option<usize>, out: &mut Vec<(Hit, Option<usize>)>) {
    out.extend(
        reply
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|loc| navigation::location(root, loc, Target::References))
            .map(|hit| (hit, member)),
    );
}

fn read(root: &Path, path: &Path, budget: &mut u64) -> Option<String> {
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

// Uses in tests go last. They rarely explain how a name is meant to be used.
fn test_file(path: &str) -> bool {
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = name.split('.').next().unwrap_or_default();
    folders
        .split('/')
        .any(|f| matches!(f, "test" | "tests" | "__tests__" | "testing"))
        || name.contains(".test.")
        || name.contains(".spec.")
        || matches!(stem, "test" | "tests")
        || stem.ends_with("_test")
        || stem.starts_with("test_")
}
