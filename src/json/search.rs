use super::{Index, resolve};
use crate::{
    find::{Bar, Lookup},
    icons::Icons,
    work::Work,
};
use eframe::egui::Ui;
use std::sync::Arc;
pub(super) type Search = Lookup<usize>;

fn search(
    ctx: &eframe::egui::Context,
    data: Arc<Index>,
    query: &str,
    changes_only: bool,
) -> Work<Vec<usize>> {
    let mut pointer = query.starts_with('/').then(|| query.to_owned());
    let paths = query.contains('/');
    let numeric = query.bytes().all(|b| b.is_ascii_digit());
    let mut path = [String::new(), String::new()];
    let mut levels = vec![(0..1, [0; 2])];
    Search::scan(ctx, query, false, move |found, pattern, slice| {
        // A pointer can designate different records on either side of an
        // insertion. Prefer the current version and make both reachable.
        if pointer.is_some() && slice.pause(data.nodes.len() > 4096) {
            return false;
        }
        if let Some(q) = pointer.take() {
            for side in [1, 0] {
                if let Some(id) = resolve(&data, &q, side)
                    && (!changes_only || data.nodes[id].changed())
                    && !found.contains(&id)
                {
                    found.push(id);
                }
            }
            if !found.is_empty() {
                return true;
            }
        }
        let scalar = |raw: &str| {
            !raw.starts_with(['[', '{'])
                && (pattern.is_match(raw)
                    || raw.contains('\\')
                        && serde_json::from_str::<String>(raw).is_ok_and(|s| pattern.is_match(&s)))
        };
        // Siblings are contiguous. Keep a depth-first cursor and both
        // pointer buffers so the worker resumes at the next unvisited node.
        while let Some((siblings, start)) = levels.last_mut() {
            if siblings.start == siblings.end {
                levels.pop();
                continue;
            }
            let id = siblings.start;
            let node = &data.nodes[id];
            if slice.checkpoint(id, || {
                node.field().is_some_and(|s| s.len() > 4096)
                    || node.span.iter().enumerate().any(|(side, span)| {
                        span.len() > 4096
                            && !data.is_records(id)
                            && !data.raw(id, side).starts_with(['[', '{'])
                    })
            }) {
                return false;
            }
            siblings.start += 1;
            if changes_only && !node.changed() {
                continue;
            }
            if paths && id != 0 {
                for side in 0..2 {
                    path[side].truncate(start[side]);
                    if !node.span[side].is_empty() {
                        data.append_key(&mut path[side], id, side);
                    }
                }
            }
            // Only decimal queries can match array indices. Unchanged
            // values need one comparison even when both paths exist.
            if (numeric || node.field().is_some() || id == 0) && pattern.is_match(&data.key(id))
                || paths && (0..2).any(|s| !node.span[s].is_empty() && pattern.is_match(&path[s]))
                || !data.is_records(id)
                    && (scalar(data.value(id))
                        || (node.changed()
                            && node.span.iter().all(|s| !s.is_empty())
                            && scalar(data.raw(id, 0))))
            {
                found.push(id);
            }
            if !node.children.is_empty() {
                levels.push((node.children.clone(), path.each_ref().map(String::len)));
            }
        }
        true
    })
}

impl Search {
    pub(super) fn bar(
        &mut self,
        ui: &mut Ui,
        icons: &Icons,
        focus: bool,
        data: &Arc<Index>,
        changes: bool,
    ) -> (Option<usize>, bool) {
        let input = Bar {
            hint: "Find key, value or /path",
            focus,
            position: self.position(),
        }
        .show(ui, icons, &mut self.query, []);
        if input.close {
            return (None, true);
        }
        let pick = self.update(
            ui,
            input,
            |_| false,
            |ctx, query| search(ctx, data.clone(), query, changes),
        );
        (pick, false)
    }
}
