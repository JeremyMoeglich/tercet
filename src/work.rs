//! Small CPU jobs should be visible in the frame that requested them. Do
//! bounded work here, or resume a scan on a worker between batches. Keep
//! blocking I/O off these workers. Dropping the result cancels the job.
use eframe::egui::Context;
use std::{
    sync::{Arc, LazyLock, Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

type Job = Box<dyn FnOnce() + Send>;
static POOL: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
    let (send, rx) = mpsc::channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..2 {
        let rx = rx.clone();
        std::thread::spawn(move || {
            loop {
                let job = rx.lock().unwrap().recv();
                let Ok(run) = job else { return };
                run();
            }
        });
    }
    send
});

#[derive(Default)]
pub enum Work<T> {
    #[default]
    Empty,
    Ready(T),
    Pending(Arc<OnceLock<T>>),
}

impl<T: Send + Sync + 'static> Work<T> {
    pub fn get(&self) -> Option<&T> {
        match self {
            Self::Empty => None,
            Self::Ready(value) => Some(value),
            Self::Pending(result) => result.get(),
        }
    }

    pub fn background(
        ctx: &Context,
        run: impl FnOnce(&dyn Fn() -> bool) -> T + Send + 'static,
    ) -> Self {
        let result = Arc::new(OnceLock::new());
        let target = Arc::downgrade(&result);
        let ctx = ctx.clone();
        POOL.send(Box::new(move || {
            let cancelled = || target.strong_count() == 0;
            if cancelled() {
                return;
            }
            let value = run(&cancelled);
            if let Some(target) = target.upgrade() {
                let _ = target.set(value);
                ctx.request_repaint();
            }
        }))
        .unwrap();
        Self::Pending(result)
    }

    // The scan owns its cursor. Return false at a checkpoint to resume
    // the same scan (and output) on a worker, without repeating a prefix.
    pub fn scan(
        ctx: &Context,
        mut scan: impl FnMut(&mut T, Slice<'_>) -> bool + Send + 'static,
    ) -> Self
    where
        T: Default,
    {
        let mut result = T::default();
        if scan(&mut result, Slice::Frame(Instant::now())) {
            return Self::Ready(result);
        }
        Self::background(ctx, move |cancel| {
            scan(&mut result, Slice::Worker(cancel));
            result
        })
    }
}

pub enum Slice<'a> {
    Frame(Instant),
    Worker(&'a dyn Fn() -> bool),
}

impl Slice<'_> {
    // Don't measure individual items on the worker. A cancellation
    // check every batch is enough there.
    pub fn checkpoint(&self, index: usize, expensive: impl FnOnce() -> bool) -> bool {
        matches!(self, Self::Frame(_)) && expensive()
            || index.is_multiple_of(128) && self.pause(false)
    }

    pub fn pause(&self, expensive: bool) -> bool {
        match self {
            Self::Frame(start) => expensive || start.elapsed() >= Duration::from_micros(250),
            Self::Worker(cancel) => cancel(),
        }
    }
}
