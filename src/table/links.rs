//! Foreign keys, followed in both directions.
use super::{
    Action, Field, Kind, Point, Sheet, Table, Value,
    database::{self, Limit, Stop},
    next::Goal,
    pager::Seek,
    view::limited,
};
use crate::work::Work;
use anyhow::{Context as _, Result};
use eframe::egui::Context;
use std::{sync::Arc, time::Instant};

/// A foreign key, with the columns it refers to unless that's the primary key.
#[derive(Default)]
pub(super) struct Link {
    pub table: String,
    pub columns: Vec<(String, Option<String>)>,
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.table)?;
        let columns: Vec<_> = self.columns.iter().filter_map(|c| c.1.as_deref()).collect();
        match &columns[..] {
            [] => Ok(()),
            [column] => write!(f, ".{column}"),
            _ => write!(f, " ({})", columns.join(", ")),
        }
    }
}

impl Link {
    /// The place of each column in one table, and of the one it refers to
    /// in the other.
    fn columns(&self, from: &Sheet, to: &Sheet) -> Result<Vec<(usize, usize)>> {
        let place = |s: &Sheet, name: &str| {
            let mut fields = s.fields.iter();
            let place = fields.position(|f| f.name.eq_ignore_ascii_case(name));
            place.with_context(|| format!("{} has no column {name}", s.name))
        };
        let key = Field::primary(&to.fields);
        let columns = self.columns.iter().enumerate().map(|(i, (a, b))| {
            let target = match b {
                Some(name) => place(to, name)?,
                None => *(key.get(i))
                    .with_context(|| format!("{} has no matching primary key", to.name))?,
            };
            Ok((place(from, a)?, target))
        });
        columns.collect()
    }
}

/// The values that single out some rows, by the place of each field.
struct Wanted(Vec<(usize, Value)>);

impl Wanted {
    fn tests(&self, s: &Sheet) -> Result<Vec<(String, rusqlite::types::Value)>> {
        let tests = self.0.iter().map(|(i, value)| {
            let value = database::sql(value).context("This value is too long to look up")?;
            Ok((database::quote(&s.fields[*i].name), value))
        });
        tests.collect()
    }

    /// The rows of a comparison with these values.
    fn rows(&self, s: &Sheet, side: usize) -> impl Iterator<Item = usize> {
        let same = |(col, value): &(usize, Value), row: &super::Row| {
            row.cell(*col as u16).is_some_and(|c| {
                // Binary data can be described in more detail there.
                let blob = (value.kind == Kind::Blob).then(|| database::sql(value));
                let blob = blob.flatten();
                c.value.text == value.text || blob.is_some() && blob == database::sql(&c.value)
            })
        };
        let rows = s.rows.loaded().iter().enumerate();
        rows.filter(move |(_, r)| {
            (!r.changed || r.side == side) && self.0.iter().all(|wanted| same(wanted, r))
        })
        .map(|(i, _)| i)
    }

    fn describe(&self, s: &Sheet) -> String {
        let tests = self.0.iter().map(|(i, value)| {
            let value = limited(&value.text, 40);
            format!("{} = {value}", s.fields[*i].name)
        });
        tests.collect::<Vec<_>>().join(" and ")
    }
}

/// Rows of one table that refer to the selected one.
pub(super) struct Use {
    sheet: usize,
    side: usize,
    wanted: Wanted,
    /// The table, with the column if there are several that refer here.
    pub name: String,
    pub count: usize,
}

pub(super) struct Uses {
    start: Instant,
    /// The list of them is on screen.
    pub open: bool,
    pub found: Work<Result<Vec<Use>, String>>,
    // Dropping this ends a query that is still running.
    _alive: Arc<()>,
}

impl Uses {
    pub fn slow(&self) -> bool {
        self.found.get().is_none() && self.start.elapsed().as_millis() > 200
    }
}

impl Table {
    /// The foreign key of the selected or another cell.
    pub(super) fn link(&self, p: Point) -> Option<&Arc<Link>> {
        let s = &self.sheets[p.sheet];
        let col = s.columns.get(p.col)?.index;
        let link = s.fields.get(usize::from(col))?.link.as_ref()?;
        let row = s.rows.get(p.row)?;
        (row.cell(col)?.value.kind != Kind::Null).then_some(link)
    }

    /// Whether the selected cell refers to another row.
    pub fn has_link(&self) -> bool {
        self.current().is_some() && self.link(self.selection).is_some()
    }

    fn named(&self, name: &str) -> Option<usize> {
        // The first sheet lists the others.
        let mut sheets = self.sheets.iter().skip(1);
        let place = sheets.position(|s| s.name.eq_ignore_ascii_case(name));
        place.map(|i| i + 1)
    }

    /// Look for the row that the selected cell refers to.
    pub fn follow(&mut self, ctx: &Context) -> Option<Action> {
        let link = self.link(self.selection)?;
        match self.target(link) {
            Ok((sheet, side, wanted)) => {
                let s = &self.sheets[sheet];
                let col = wanted.0[0].0 as u16;
                let col = s.columns.partition_point(|c| c.index < col);
                // Only a comparison leaves out rows that exist.
                let what = if s.rows.pager().is_none() && s.note.is_some() {
                    "shows no changed row"
                } else {
                    "has no row"
                };
                let missing = format!("{} {what} where {}", s.name, wanted.describe(s));
                let (goal, seek) = if s.rows.pager().is_some() {
                    let tests = match wanted.tests(s) {
                        Ok(tests) => tests,
                        Err(error) => return Some(Action::Missing(format!("{error:#}"))),
                    };
                    (
                        Goal::Record { col, missing },
                        Some(Seek {
                            tests,
                            near: 0,
                            reveal: true,
                        }),
                    )
                } else if let Some(row) = wanted.rows(s, side).next() {
                    (Goal::Row(Point { sheet, row, col }), None)
                } else {
                    return Some(Action::Missing(missing));
                };
                self.request(Some(ctx), sheet, None, None, goal, seek);
                None
            }
            Err(error) => Some(Action::Missing(format!("{error:#}"))),
        }
    }

    fn target(&self, link: &Link) -> Result<(usize, usize, Wanted)> {
        let s = &self.sheets[self.selection.sheet];
        let row = self.current().context("Still reading")?;
        let sheet = (self.named(&link.table))
            .with_context(|| format!("There is no table named {}", link.table))?;
        let columns = link.columns(s, &self.sheets[sheet])?;
        let wanted = columns.into_iter().map(|(from, to)| {
            let cell = row.cell(from as u16);
            let value = cell.filter(|c| c.value.kind != Kind::Null);
            let value = value.with_context(|| {
                let name = &s.fields[from].name;
                format!("{name} is NULL, so this refers to no row")
            })?;
            Ok((to, value.value.clone()))
        });
        let wanted = wanted.collect::<Result<_>>()?;
        Ok((sheet, s.change.unwrap_or(row.side), Wanted(wanted)))
    }

    /// The foreign keys that lead to a table, by where they come from. Each
    /// comes with the place of its columns there and here.
    fn referring(&self, sheet: usize) -> Vec<(usize, Vec<(usize, usize)>)> {
        let to = &self.sheets[sheet];
        let mut found = vec![];
        for (i, from) in self.sheets.iter().enumerate().skip(1) {
            let mut seen: Vec<&Arc<Link>> = vec![];
            for link in from.fields.iter().filter_map(|f| f.link.as_ref()) {
                if link.table.eq_ignore_ascii_case(&to.name)
                    && !seen.iter().any(|other| Arc::ptr_eq(other, link))
                    && let Ok(columns) = link.columns(from, to)
                {
                    found.push((i, columns));
                    seen.push(link);
                }
            }
        }
        found
    }

    /// The tables that refer to a column.
    pub(super) fn referrers(&self, sheet: usize, col: u16) -> Vec<&str> {
        let links = self.referring(sheet).into_iter();
        let links = links.filter(|(_, columns)| columns.iter().any(|c| c.1 == usize::from(col)));
        let mut names: Vec<_> = links.map(|(i, _)| &*self.sheets[i].name).collect();
        names.dedup();
        names
    }

    /// Whether other rows can refer to the selected one.
    pub fn has_uses(&self) -> bool {
        self.current().is_some() && !self.referring(self.selection.sheet).is_empty()
    }

    /// Whether the selected cell is what other rows refer to.
    pub(super) fn referred(&self, p: Point) -> bool {
        let s = &self.sheets[p.sheet];
        let col = s.columns.get(p.col).map(|c| c.index);
        col.is_some_and(|col| !self.referrers(p.sheet, col).is_empty())
    }

    /// Look for the rows that refer to the selected one.
    pub fn find_uses(&mut self, ctx: &Context) {
        let s = &self.sheets[self.selection.sheet];
        let Some(row) = self.current() else { return };
        let side = s.change.unwrap_or(row.side);
        let links = self.referring(self.selection.sheet);
        let sheets: Vec<_> = links.iter().map(|(sheet, _)| *sheet).collect();
        let uses = links.into_iter().filter_map(|(sheet, columns)| {
            let s = &self.sheets[sheet];
            let mut name = s.name.to_string();
            if sheets.iter().filter(|other| **other == sheet).count() > 1 {
                name = format!("{name}.{}", s.fields[columns[0].0].name);
            }
            let wanted = columns.into_iter().map(|(from, to)| {
                let value = &row.cell(to as u16)?.value;
                (value.kind != Kind::Null).then(|| (from, value.clone()))
            });
            Some(Use {
                sheet,
                side,
                wanted: Wanted(wanted.collect::<Option<_>>()?),
                name,
                count: 0,
            })
        });
        let mut uses: Vec<_> = uses.collect();
        let sheets = self.sheets.clone();
        let alive = Arc::new(());
        let watch = Arc::downgrade(&alive);
        let stop: Stop = Arc::new(move || watch.strong_count() == 0);
        let limit = Limit {
            until: None,
            stop: Some(stop),
        };
        let found = Work::thread(ctx, move |_| {
            for found in &mut uses {
                let s = &sheets[found.sheet];
                let s = s.whole.as_ref().unwrap_or(s);
                found.count = match s.rows.pager() {
                    Some(pager) => {
                        let tests = found.wanted.tests(s);
                        let count = tests.and_then(|tests| pager.matching(&tests, &limit));
                        count.map_err(|e| format!("{}: {e:#}", s.name))?
                    }
                    None => found.wanted.rows(s, found.side).count(),
                };
            }
            uses.retain(|found| found.count > 0);
            Ok(uses)
        });
        self.uses = Some(Uses {
            start: Instant::now(),
            open: false,
            found,
            _alive: alive,
        });
    }

    /// Show the rows that refer to the one selected.
    pub(super) fn open_use(&mut self, ctx: &Context, i: usize) {
        let uses = self.uses.take();
        let found = uses
            .as_ref()
            .and_then(|uses| uses.found.get()?.as_ref().ok()?.get(i));
        let Some(found) = found else { return };
        let sheet = found.sheet;
        let s = &self.sheets[sheet];
        let col = found.wanted.0[0].0 as u16;
        let col = s.columns.partition_point(|c| c.index < col);
        let tests = found.wanted.0.iter();
        let tests = tests.filter_map(|(i, value)| database::condition(&s.fields[*i].name, value));
        let tests = tests.collect::<Vec<_>>().join(" AND ");
        // A table with changes can't be filtered.
        let row = found.wanted.rows(s, found.side).next();
        let filter = row.is_none().then_some(tests.as_str());
        let row = row.unwrap_or_default();
        let goal = Goal::Row(Point { sheet, row, col });
        self.request(Some(ctx), sheet, filter, None, goal, None);
    }

    /// The condition that the selected cell meets.
    pub(super) fn condition(&self) -> Option<String> {
        let s = &self.sheets[self.selection.sheet];
        let col = s.columns.get(self.selection.col)?.index;
        let row = self.current()?;
        let value = &row.cell(col)?.value;
        database::condition(&s.fields.get(usize::from(col))?.name, value)
    }
}
