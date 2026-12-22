use super::{Index, resolve};
use crate::{find::Bar, icons::Icons};
use eframe::egui::{Context, Event, Ui};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Search {
    query: String,
    results: Arc<OnceLock<Vec<usize>>>,
    ready: Option<Instant>,
    // Keep signed steps even before the number of matches is known.
    index: isize,
    reveal: bool,
}

impl Search {
    pub fn restart(&mut self) {
        self.index = 0;
        self.reveal = true;
        self.results = Arc::default();
        self.ready = (!self.query.is_empty()).then(Instant::now);
    }

    fn start(&mut self, ctx: &Context, data: &Arc<Index>, changes_only: bool) {
        let Some(ready) = self.ready else { return };
        let delay = ready.saturating_duration_since(Instant::now());
        if !delay.is_zero() {
            ctx.request_repaint_after(delay);
            return;
        }
        self.ready = None;
        let output = Arc::downgrade(&self.results);
        let ctx = ctx.clone();
        let data = data.clone();
        let query = self.query.clone();
        std::thread::spawn(move || {
            // A copied pointer can designate different fields on either
            // side if an object and array exchanged places.
            let mut found = Vec::new();
            for side in [1, 0] {
                if let Some(id) = resolve(&data, &query, side)
                    && (!changes_only || data.nodes[id].changed())
                    && !found.contains(&id)
                {
                    found.push(id);
                }
            }
            if found.is_empty()
                && let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(&query))
                    .case_insensitive(true)
                    .build()
            {
                let paths = query.contains('/');
                for (id, node) in data.nodes.iter().enumerate() {
                    if id % 512 == 0 && output.strong_count() == 0 {
                        return;
                    }
                    if changes_only && !node.changed() {
                        continue;
                    }
                    if pattern.is_match(&data.key(id))
                        || (paths && pattern.is_match(&data.pointer(id)))
                        || !data.is_records(id)
                            && (0..2).any(|s| {
                                let raw = data.raw(id, s);
                                !raw.starts_with(['[', '{'])
                                    && (pattern.is_match(raw)
                                        || raw.contains('\\')
                                            && serde_json::from_str::<String>(raw)
                                                .is_ok_and(|s| pattern.is_match(&s)))
                            })
                    {
                        found.push(id);
                    }
                }
            }
            if let Some(output) = output.upgrade() {
                let _ = output.set(found);
                ctx.request_repaint();
            }
        });
    }

    pub fn has_matches(&self) -> bool {
        self.results.get().is_some_and(|hits| !hits.is_empty())
    }

    pub fn step(&mut self, back: bool) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.index += if back { -1 } else { 1 };
        self.reveal = true;
        if let Some(ready) = &mut self.ready {
            *ready = Instant::now();
        }
        true
    }

    pub fn bar(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        focus: bool,
        data: &Arc<Index>,
        changes: bool,
    ) -> (Option<usize>, bool) {
        let position = self.results.get().map(|hits| {
            let i = self.index.rem_euclid(hits.len().max(1) as isize);
            (i as usize, hits.len())
        });
        let input = Bar {
            hint: "Find key, value or /path",
            focus,
            position,
            error: None,
        }
        .show(ui, icons, &mut self.query, []);
        if input.close {
            return (None, true);
        }
        if input.changed {
            self.restart();
            // Wait for a pause in typing before launching a large scan.
            if let Some(ready) = &mut self.ready
                && data.nodes.len() > 10000
                && !ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(_))))
            {
                *ready += Duration::from_millis(65);
            }
        }
        if let Some(back) = input.step {
            self.step(back);
        }
        self.start(ui.ctx(), data, changes);
        let pick = self
            .results
            .get()
            .filter(|hits| self.reveal && !hits.is_empty())
            .map(|hits| {
                self.reveal = false;
                self.index = self.index.rem_euclid(hits.len() as isize);
                hits[self.index as usize]
            });
        (pick, false)
    }
}
