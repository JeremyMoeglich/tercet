//! Which pages changed. Pages are compared by what they draw, because writing a
//! PDF again moves and renumbers everything in it.
use super::{Files, Pair};
use crate::work::caught;
use eframe::egui::Context;
use hayro_svg::RenderCache;
use imara_diff::{Algorithm, Diff, Hunk, InternedInput};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    iter::once,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const THREADS: usize = 4;

pub enum Finding {
    /// Everything before this row is the same.
    First(usize),
    /// Which pages belong together, and whether they differ.
    All(Vec<(Pair, bool)>),
}

pub struct Comparison {
    findings: mpsc::Receiver<Finding>,
    // The work stops without it.
    _wanted: Arc<()>,
}

impl Comparison {
    pub fn start(ctx: &Context, files: &Arc<Files>) -> Self {
        let (send, findings) = mpsc::channel();
        let wanted = Arc::new(());
        let (ctx, files, weak) = (ctx.clone(), files.clone(), Arc::downgrade(&wanted));
        thread::spawn(move || {
            let cancelled = || weak.strong_count() == 0;
            let report = |found| {
                let _ = send.send(found);
                ctx.request_repaint();
            };
            run(&files, &cancelled, &report);
        });
        Self {
            findings,
            _wanted: wanted,
        }
    }

    pub fn news(&self) -> Option<Finding> {
        self.findings.try_recv().ok()
    }

    /// Everything that it finds out within this time.
    pub fn wait(&self, time: Duration) -> Vec<Finding> {
        let end = Instant::now() + time;
        let next = || {
            let left = end.saturating_duration_since(Instant::now());
            self.findings.recv_timeout(left).ok()
        };
        std::iter::from_fn(next).collect()
    }
}

fn run(files: &Files, cancelled: &(dyn Fn() -> bool + Sync), report: &(dyn Fn(Finding) + Sync)) {
    let counts = [0, 1].map(|side| files.count(side));
    let count = counts[0].max(counts[1]);
    let hashes = counts.map(|count| vec![OnceLock::new(); count]);
    let next = AtomicUsize::new(0);
    let same = Mutex::new(0);
    // Whether these are the same, if both are known.
    let equal = |page: usize| match hashes.each_ref().map(|side| side.get(page)) {
        [Some(a), Some(b)] => a.get().zip(b.get()).map(|(a, b)| a == b),
        _ => Some(false),
    };
    let work = || {
        // What a file repeats on every page, such as its fonts.
        let caches = [(); 2].map(|()| RenderCache::new());
        loop {
            let page = next.fetch_add(1, Ordering::Relaxed);
            if page >= count || cancelled() {
                return;
            }
            for (side, cache) in caches.iter().enumerate() {
                if let Some(slot) = hashes[side].get(page) {
                    let mut hash = DefaultHasher::new();
                    let drawn = files.svg(side, page, cache).ok();
                    drawn.hash(&mut hash);
                    // Two pages that cannot be drawn can still differ.
                    if drawn.is_none() {
                        let page = files.page(side, page);
                        let content = caught(|| page.and_then(|page| page.page_stream()));
                        content.ok().hash(&mut hash);
                    }
                    let _ = slot.set(hash.finish());
                }
            }
            let mut same = same.lock().unwrap();
            while *same < count
                && let Some(equal) = equal(*same)
            {
                if !equal {
                    report(Finding::First(*same));
                    *same = count;
                }
                *same += 1;
            }
        }
    };
    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(work);
        }
    });
    if cancelled() {
        return;
    }
    let hashes = hashes.map(|side| side.into_iter().filter_map(OnceLock::into_inner).collect());
    let [before, after]: [Vec<u64>; 2] = hashes;
    report(Finding::All(pair(&before, &after)));
}

fn pair(before: &[u64], after: &[u64]) -> Vec<(Pair, bool)> {
    let mut input = InternedInput::default();
    input.update_before(before.iter().copied());
    input.update_after(after.iter().copied());
    let diff = Diff::compute(Algorithm::Histogram, &input);
    let end = Hunk {
        before: before.len() as u32..before.len() as u32,
        after: after.len() as u32..after.len() as u32,
    };
    let mut rows = vec![];
    let mut at = [0, 0];
    for hunk in diff.hunks().chain(once(end)) {
        while at[0] < hunk.before.start {
            rows.push((at.map(|page| Some(page as usize)), false));
            at = at.map(|page| page + 1);
        }
        // Take replaced pages in order. What is left over stands alone.
        let end = [hunk.before.end, hunk.after.end];
        while at != end {
            let mut pages = [None, None];
            for side in 0..2 {
                if at[side] < end[side] {
                    pages[side] = Some(at[side] as usize);
                    at[side] += 1;
                }
            }
            rows.push((pages, true));
        }
    }
    rows
}

#[test]
fn an_added_page_leaves_the_others_next_to_each_other() {
    let row = |a, b, changed| ([a, b], changed);
    assert_eq!(
        pair(&[1, 2, 3, 4, 5], &[1, 9, 2, 8, 4]),
        [
            row(Some(0), Some(0), false),
            row(None, Some(1), true),
            row(Some(1), Some(2), false),
            row(Some(2), Some(3), true),
            row(Some(3), Some(4), false),
            row(Some(4), None, true),
        ]
    );
    assert!(pair(&[], &[]).is_empty());
}
