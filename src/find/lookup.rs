//! Match navigation shared by the table and JSON explorer. Steps made
//! while searching take effect once the count is known.
use super::Input;
use crate::work::{Slice, Work};
use eframe::egui::{Context, Ui};

#[derive(Default)]
pub struct Lookup<T> {
    pub query: String,
    matches: Work<Vec<T>>,
    index: isize,
    // The first match depends on where the reader was.
    fresh: bool,
    reveal: bool,
}

pub fn pattern(query: &str, case: bool) -> Option<regex::Regex> {
    regex::RegexBuilder::new(&regex::escape(query))
        .case_insensitive(!case)
        .build()
        .ok()
}

impl<T: Send + Sync + Copy + 'static> Lookup<T> {
    // Compile a literal once, even when a scan starts here and finishes on a worker.
    pub fn scan(
        ctx: &Context,
        query: &str,
        case: bool,
        mut visit: impl FnMut(&mut Vec<T>, &regex::Regex, Slice<'_>) -> bool + Send + 'static,
    ) -> Work<Vec<T>> {
        let query = query.to_owned();
        let mut compiled = None;
        Work::scan(ctx, move |hits, slice| {
            if slice.pause(query.len() > 64) {
                return false;
            }
            let Some(re) = compiled.get_or_insert_with(|| pattern(&query, case)) else {
                return true;
            };
            // Regex scratch space belongs to its first thread. A cheap
            // clone avoids taking a lock for every cell after handoff.
            visit(hits, &re.clone(), slice)
        })
    }

    pub fn hits(&self) -> &[T] {
        self.matches.get().map_or(&[], Vec::as_slice)
    }

    pub fn position(&self) -> Option<(usize, usize)> {
        let n = self.matches.get()?.len();
        Some((self.index.rem_euclid(n.max(1) as isize) as usize, n))
    }

    pub fn restart(&mut self) {
        self.index = 0;
        self.fresh = true;
        self.reveal = true;
        self.matches = Work::Empty;
    }

    pub fn step(&mut self, back: bool) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.index += if back { -1 } else { 1 };
        self.reveal = true;
        true
    }

    pub fn update(
        &mut self,
        ui: &mut Ui,
        input: Input,
        passed: impl Fn(&T) -> bool,
        start: impl FnOnce(&Context, &str) -> Work<Vec<T>>,
    ) -> Option<T> {
        if input.changed {
            self.restart();
        }
        if self.query.is_empty() {
            return None;
        }
        if matches!(self.matches, Work::Empty) {
            self.matches = start(ui.ctx(), &self.query);
        }
        if let Some(back) = input.step {
            self.step(back);
        }
        if self.fresh && self.matches.get().is_some() {
            self.fresh = false;
            self.index += self.hits().partition_point(passed) as isize;
        }
        input.status(ui, self.position(), None);
        if !self.reveal {
            return None;
        }
        let (i, _) = self.position()?;
        let hit = self.hits().get(i).copied()?;
        self.reveal = false;
        self.index = i as isize;
        Some(hit)
    }
}
