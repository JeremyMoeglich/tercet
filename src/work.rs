//! Small CPU jobs should be visible in the frame that requested them. Do
//! bounded work here, or resume a scan on a worker between batches. Keep
//! blocking I/O off these workers. Dropping the result cancels the job.
use eframe::egui::Context;
use std::{
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

// Long-lived I/O workers also use these tickets. A generation belongs to
// one stream (file, search, etc.). Replacing work invalidates all its tickets.
#[derive(Clone, Default)]
pub struct Generation(Arc<AtomicU64>);

#[derive(Clone)]
pub struct Ticket {
    current: Arc<AtomicU64>,
    pub id: u64,
}

impl Generation {
    pub fn current(&self) -> Ticket {
        Ticket {
            current: self.0.clone(),
            id: self.0.load(Ordering::Relaxed),
        }
    }

    pub fn start(&self) -> Ticket {
        let id = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        Ticket {
            current: self.0.clone(),
            id,
        }
    }

    pub fn cancel(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Ticket {
    pub fn stale(&self) -> bool {
        self.current.load(Ordering::Relaxed) != self.id
    }
}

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

    /// Move a finished result out. One that isn't ready goes on.
    pub fn take(&mut self) -> Option<T> {
        self.get()?;
        match std::mem::take(self) {
            Self::Empty => None,
            Self::Ready(value) => Some(value),
            Self::Pending(result) => match Arc::try_unwrap(result) {
                Ok(result) => result.into_inner(),
                Err(result) => {
                    *self = Self::Pending(result);
                    None
                }
            },
        }
    }

    pub fn background(
        ctx: &Context,
        run: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> T + Send + 'static,
    ) -> Self {
        let (work, job) = Self::job(ctx, run);
        POOL.send(job).unwrap();
        work
    }

    // For a job that reads from disk.
    pub fn thread(
        ctx: &Context,
        run: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> T + Send + 'static,
    ) -> Self {
        let (work, job) = Self::job(ctx, run);
        std::thread::spawn(job);
        work
    }

    fn job(
        ctx: &Context,
        run: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> T + Send + 'static,
    ) -> (Self, Job) {
        let result = Arc::new(OnceLock::new());
        let target = Arc::downgrade(&result);
        let ctx = ctx.clone();
        let job = move || {
            let cancelled = || target.strong_count() == 0;
            if cancelled() {
                return;
            }
            let value = run(&cancelled);
            if let Some(target) = target.upgrade() {
                let _ = target.set(value);
                // The frame that this asks for may want to take the value.
                drop(target);
                ctx.request_repaint();
            }
        };
        (Self::Pending(result), Box::new(job))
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

#[test]
fn a_result_can_be_taken_in_the_frame_that_it_asks_for() {
    let ctx = Context::default();
    let (repaint, frame) = mpsc::channel();
    let (drawn, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    ctx.set_request_repaint_callback(move |_| {
        let _ = repaint.send(());
        // Hold the worker here while the frame is drawn.
        let _ = wait.lock().unwrap().recv();
    });
    let (finish, gate) = mpsc::channel::<()>();
    let mut work = Work::thread(&ctx, move |cancel| {
        let _ = gate.recv();
        cancel()
    });
    assert_eq!(work.take(), None);
    finish.send(()).unwrap();
    frame.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(work.take(), Some(false));
    assert!(matches!(work, Work::Empty));
    drop(drawn);
}
