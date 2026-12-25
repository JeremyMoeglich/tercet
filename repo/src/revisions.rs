//! The range picker has two different actions at a branch tip. A label
//! selects the moving ref, while the commit row pins an object ID.
use crate::{
    git::{self, Compare},
    history::{Date, usual_author},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
pub enum Pick {
    Commit,
    Snapshot,
    Range,
    After,
    Through,
}

impl Pick {
    pub fn range(self) -> bool {
        matches!(self, Self::Range | Self::After | Self::Through)
    }
}

#[derive(Serialize, Deserialize)]
pub enum Choice {
    Commit(String),
    Start { name: String, oid: String },
    View(Compare),
}

impl Choice {
    pub fn check(root: &Path, cmp: Compare, pick: Pick) -> Result<Self> {
        if pick == Pick::Commit {
            return Ok(Self::Commit(git::resolve(root, &cmp.target)?));
        }
        let cmp = cmp.qualified(root)?;
        if pick == Pick::Range {
            let oid = git::resolve(root, &cmp.base)?;
            return Ok(Self::Start {
                name: cmp.base,
                oid,
            });
        }
        cmp.check(root)?;
        Ok(Self::View(cmp))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
pub enum Kind {
    Worktree,
    Index,
    Head,
    Branch,
    Tag,
    Commit,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Node {
    pub lane: usize,
    pub color: usize,
    pub merge: bool,
    // Connections from the lane centers at the top of this row to its bottom.
    pub lines: Vec<(usize, usize, usize)>,
    pub tip: bool,
}

impl Node {
    pub fn last_lane(&self) -> usize {
        let ends = self.lines.iter().flat_map(|&(from, to, _)| [from, to]);
        ends.fold(self.lane, usize::max)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Row {
    pub kind: Kind,
    pub name: String,
    pub oid: String,
    pub subject: String,
    pub author: String,
    pub date: Date,
    pub labels: Vec<usize>,
    pub node: Node,
    // A branch or tag row and the commit it names share one graph position.
    commit: Option<usize>,
    // `choose` fills this in for whoever shows the rows.
    #[serde(skip)]
    pub disabled: Option<&'static str>,
    pub split: Option<usize>,
}

impl Row {
    fn new(kind: Kind, name: &str, oid: &str) -> Self {
        Self {
            kind,
            name: name.into(),
            oid: oid.into(),
            subject: String::new(),
            author: String::new(),
            date: Date::default(),
            labels: vec![],
            node: Node::default(),
            commit: None,
            disabled: None,
            split: None,
        }
    }

    pub fn title(&self) -> &str {
        match self.kind {
            Kind::Worktree => "On disk",
            Kind::Commit if self.subject.is_empty() => "(no subject)",
            Kind::Commit => &self.subject,
            _ => git::ref_label(&self.name),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct History {
    pub rows: Vec<Row>,
    pub lanes: usize,
    pub usual_author: Option<String>,
    parents: Vec<Vec<Option<usize>>>,
    base: Option<usize>,
    target: Option<usize>,
}

impl History {
    pub fn graph_len(&self) -> usize {
        self.parents.len()
    }

    pub fn load(
        root: &Path,
        cmp: &Compare,
        range: bool,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let head = git::resolve(root, "HEAD").ok();
        let endpoint = |rev: &str| match rev {
            "" | "HEAD" | git::INDEX | git::PARENT => head.clone(),
            _ => git::resolve(root, rev).ok(),
        };
        let base = endpoint(&cmp.base);
        let target = if cmp.target == cmp.base {
            base.clone()
        } else {
            endpoint(&cmp.target)
        };
        let mut command = git::git(root);
        command.args([
            "log",
            "--no-show-signature",
            "--topo-order",
            "-1000",
            "-z",
            Date::FORMAT,
            "--format=%H%x00%P%x00%an%x00%cd%x00%s",
            "--branches",
            "--remotes",
            "--tags",
        ]);
        command
            .args(head.iter())
            .args(base.iter())
            .args(target.iter())
            .arg("--");
        let log = git::run(&mut command, cancel)?;
        let mut rows = vec![];
        let mut parents: Vec<Vec<&str>> = vec![];
        if range {
            let oid = head.as_deref().unwrap_or_default();
            rows.push(Row::new(Kind::Worktree, "", oid));
            rows.push(Row::new(Kind::Index, git::INDEX, oid));
            parents.push(vec![git::INDEX]);
            parents.push(head.as_deref().into_iter().collect());
        }
        let text = String::from_utf8_lossy(&log);
        let mut fields = text.split_terminator('\0');
        let mut by_id = HashMap::new();
        while let (Some(oid), Some(links), Some(author), Some(date), Some(subject)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) {
            let mut item = Row::new(Kind::Commit, oid, oid);
            item.author = author.into();
            item.date = Date::read(date);
            item.subject = subject.into();
            item.commit = Some(rows.len());
            by_id.insert(oid, rows.len());
            rows.push(item);
            parents.push(links.split_ascii_whitespace().collect());
        }
        let lanes = layout(&mut rows, &parents);
        let refs = git::run(git::git(root).args([
            "for-each-ref", "--sort=-committerdate", "--sort=-HEAD",
            "--format=%(refname)%09%(objecttype)%09%(objectname)%09%(*objecttype)%09%(*objectname)",
            "refs/heads", "refs/remotes", "refs/tags",
        ]), cancel)?;
        let mut add = |kind, name: &str, oid: &str| {
            let index = rows.len();
            let mut item = Row::new(kind, name, oid);
            if let Some(&j) = by_id.get(oid) {
                item.commit = Some(j);
                let labels = &mut rows[j].labels;
                if name == cmp.base || name == cmp.target {
                    labels.insert(0, index);
                } else {
                    labels.push(index);
                }
                item.subject.clone_from(&rows[j].subject);
                item.date.clone_from(&rows[j].date);
            }
            rows.push(item);
        };
        if let Some(oid) = &head {
            add(Kind::Head, "HEAD", oid);
        }
        for line in refs.split(|b| *b == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else {
                continue;
            };
            let mut fields = line.split('\t');
            let Some(name) = fields.next() else { continue };
            let oid = match (fields.next(), fields.next(), fields.next(), fields.next()) {
                (Some("commit"), Some(oid), _, _) | (_, _, Some("commit"), Some(oid)) => oid,
                _ => continue,
            };
            let kind = if git::branch_ref(name) {
                Kind::Branch
            } else {
                Kind::Tag
            };
            add(kind, name, oid);
        }
        let position = |oid: &str| {
            if range && oid == git::INDEX {
                Some(1)
            } else {
                by_id.get(oid).copied()
            }
        };
        if range {
            rows[0].commit = head.as_deref().and_then(position);
            rows[1].commit = rows[0].commit;
        }
        let commits = rows.iter().filter(|r| r.kind == Kind::Commit);
        let usual_author = usual_author(commits.map(|r| r.author.as_str())).map(str::to_owned);
        Ok(Self {
            rows,
            lanes,
            usual_author,
            parents: parents
                .into_iter()
                .map(|links| links.into_iter().map(position).collect())
                .collect(),
            base: base.as_deref().and_then(position),
            target: target.as_deref().and_then(position),
        })
    }

    // Mark exactly the visible part of "git log end ^start". A merge
    // can bring in commits outside the rows between the two endpoints.
    pub fn included(
        &self,
        pick: Pick,
        cmp: &Compare,
        endpoints: (Option<&str>, Option<&str>),
        choice: Option<usize>,
    ) -> Option<Vec<bool>> {
        let find = |id: Option<&str>| {
            self.rows[..self.graph_len()]
                .iter()
                .position(|r| Some(r.name.as_str()) == id)
        };
        let mut start = find(endpoints.0);
        let mut end = find(endpoints.1);
        if let Some(i) = choice {
            let row = &self.rows[i];
            if row.disabled.is_some() {
                return None;
            }
            let point = match row.kind {
                Kind::Worktree | Kind::Index => i,
                _ => row.commit?,
            };
            if pick == Pick::After {
                start = if row.kind == Kind::Branch {
                    row.split
                } else {
                    Some(point)
                };
            } else {
                end = Some(point);
                if git::branch_ref(&cmp.base) {
                    start = row.split;
                }
            }
        }
        let mut included = ancestors(&self.parents, end?);
        for (in_range, before) in included.iter_mut().zip(ancestors(&self.parents, start?)) {
            *in_range &= !before;
        }
        Some(included)
    }

    pub fn start(&self, name: &str) -> Option<Choice> {
        let row = self.rows.iter().find(|r| r.name == name)?;
        Some(Choice::Start {
            name: row.name.clone(),
            oid: row.oid.clone(),
        })
    }

    pub fn set_start(&mut self, oid: &str) {
        self.base = self.rows[..self.graph_len()]
            .iter()
            .position(|r| r.kind == Kind::Commit && r.oid == oid);
    }

    // Switching endpoints only changes which choices are legal. Keep the
    // graph for this picker and recheck the selected pair with Git on submit.
    pub fn choose(&mut self, cmp: &Compare, pick: Pick) {
        if !pick.range() || self.rows.is_empty() {
            return;
        }
        for row in &mut self.rows {
            row.disabled = None;
            row.split = None;
        }
        let source = pick != Pick::Through;
        let pivot = match pick {
            Pick::After => self.target,
            Pick::Through => self.base,
            _ => None,
        };
        if let Some(pivot) = pivot {
            restrict(&mut self.rows, &self.parents, pivot, cmp, source);
        }
        if source {
            self.rows[0].disabled = Some("Files on disk can only be the end");
            self.rows[1].disabled = (pick == Pick::After && !cmp.live())
                .then_some("Choose On disk as the end to see unstaged changes");
        } else if cmp.base == git::INDEX {
            for row in &mut self.rows[1..] {
                row.disabled = Some(
                    "Staged files can only be compared to the ones on disk. Change the start first.",
                );
            }
        }
    }
}

fn ancestors(parents: &[Vec<Option<usize>>], tip: usize) -> Vec<bool> {
    let mut reached = vec![false; parents.len()];
    reached[tip] = true;
    for (i, links) in parents.iter().enumerate().skip(tip) {
        if reached[i] {
            for &j in links.iter().flatten() {
                reached[j] = true;
            }
        }
    }
    reached
}

// Git's topological order places children before parents. Compute eligibility
// for the entire visible history in two walks. A truncated path is unknown,
// not unrelated.
fn restrict(
    rows: &mut [Row],
    parents: &[Vec<Option<usize>>],
    pivot: usize,
    cmp: &Compare,
    source: bool,
) {
    let ancestors = ancestors(parents, pivot);
    let mut incomplete = vec![false; parents.len()];
    let mut descendants = vec![false; parents.len()];
    let mut common = vec![None; parents.len()];
    for i in (1..parents.len()).rev() {
        descendants[i] = i == pivot;
        common[i] = ancestors[i].then_some(i);
        for &parent in &parents[i] {
            if let Some(j) = parent {
                descendants[i] |= descendants[j];
                // The first shared ancestor in topological order is a
                // split point. Git resolves the final pair on selection.
                if let Some(k) = common[j] {
                    common[i] = Some(common[i].map_or(k, |n| n.min(k)));
                }
                incomplete[i] |= incomplete[j];
            } else {
                incomplete[i] = true;
            }
        }
    }
    for row in rows {
        let Some(i) = row.commit else {
            continue;
        };
        let live = if source {
            cmp.live() || cmp.target == git::INDEX
        } else {
            matches!(row.kind, Kind::Worktree | Kind::Index)
        };
        let branch = if source {
            row.kind == Kind::Branch
        } else {
            git::branch_ref(&cmp.base)
        };
        let (before, after) = if source {
            (ancestors[i], descendants[i])
        } else {
            (descendants[i], ancestors[i])
        };
        if branch {
            row.split = common[i];
        }
        row.disabled = if branch && common[i].is_none() && !incomplete[i] && !incomplete[pivot] {
            Some("This branch and the target have no shared history")
        } else if branch && after && !live {
            Some("The end is already on this branch. Its branch point would be the end itself.")
        } else if !branch && i == pivot && !live {
            Some("Choose two different commits")
        } else if !branch && !before {
            Some("The start must be an ancestor of the end commit")
        } else {
            None
        };
    }
}

// Lanes track the next parent expected on each path. New tips take a new
// color, first parents retain it, and shared parents join the existing lane.
fn layout(rows: &mut [Row], parents: &[Vec<&str>]) -> usize {
    let mut lanes: Vec<(&str, usize)> = vec![];
    let mut colors = 0;
    let mut width = 1;
    for (row, links) in rows.iter_mut().zip(parents) {
        let lane = lanes
            .iter()
            .position(|&(id, _)| id == row.name)
            .unwrap_or(lanes.len());
        let tip = lane == lanes.len();
        let color = if tip {
            colors += 1;
            colors - 1
        } else {
            lanes[lane].1
        };
        let mut node = Node {
            lane,
            color,
            tip,
            merge: links.len() > 1,
            lines: vec![],
        };
        let mut next: Vec<_> = lanes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != lane)
            .map(|(i, &(id, c))| (id, c, Some(i)))
            .collect();
        for (j, &parent) in links.iter().enumerate() {
            if next.iter().any(|&(id, _, _)| id == parent) {
                continue;
            }
            let col = if j == 0 {
                color
            } else {
                colors += 1;
                colors - 1
            };
            next.insert((lane + j).min(next.len()), (parent, col, None));
        }
        lanes.clear();
        for (to, (id, c, old)) in next.into_iter().enumerate() {
            lanes.push((id, c));
            if let Some(from) = old {
                node.lines.push((from, to, c));
            }
            if links.contains(&id) {
                node.lines
                    .push((lane, to, if to == lane { color } else { c }));
            }
        }
        width = width.max(lanes.len()).max(lane + 1);
        row.node = node;
    }
    width
}
