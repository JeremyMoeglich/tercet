//! Hands work to the graphics card. wgpu gives up if some arrives from another
//! thread while the window gets its size, so that of others waits until the
//! thread of the window takes it along.
use anyhow::{Result, ensure};
use eframe::egui::Context;
use std::{
    sync::{Arc, Condvar, Mutex},
    thread::{self, ThreadId},
};

pub struct Turn<T>(Arc<Shared<T>>);

struct Shared<T> {
    ctx: Context,
    window: ThreadId,
    waiting: Mutex<Waiting<T>>,
    taken: Condvar,
}

struct Waiting<T> {
    work: Vec<T>,
    asked: u64,
    taken: u64,
    closed: bool,
}

impl<T> Clone for Turn<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Turn<T> {
    /// Call it on the thread of the window.
    pub fn new(ctx: Context) -> Self {
        Self(Arc::new(Shared {
            ctx,
            window: thread::current().id(),
            waiting: Mutex::new(Waiting {
                work: vec![],
                asked: 0,
                taken: 0,
                closed: false,
            }),
            taken: Condvar::new(),
        }))
    }

    /// Do it now or with the next frame, always in the order of these calls.
    /// Returns its number to wait for.
    pub fn hand(&self, work: T, submit: impl FnOnce(Vec<T>)) -> u64 {
        let mut waiting = self.0.waiting.lock().unwrap();
        waiting.asked += 1;
        let number = waiting.asked;
        if !waiting.closed {
            waiting.work.push(work);
        }
        drop(waiting);
        if thread::current().id() == self.0.window {
            self.take(submit);
        } else {
            self.0.ctx.request_repaint();
        }
        number
    }

    /// What has gathered. Only for the thread of the window.
    pub fn take(&self, submit: impl FnOnce(Vec<T>)) {
        let mut waiting = self.0.waiting.lock().unwrap();
        if waiting.work.is_empty() {
            return;
        }
        submit(std::mem::take(&mut waiting.work));
        waiting.taken = waiting.asked;
        drop(waiting);
        self.0.taken.notify_all();
    }

    /// Until this has been handed over.
    pub fn wait(&self, number: u64) -> Result<()> {
        let waiting = self.0.waiting.lock().unwrap();
        let early = |waiting: &mut Waiting<T>| waiting.taken < number && !waiting.closed;
        let waiting = self.0.taken.wait_while(waiting, early).unwrap();
        ensure!(waiting.taken >= number, "The window was closed");
        Ok(())
    }

    /// Nobody takes anything from now on.
    pub fn close(&self) {
        let mut waiting = self.0.waiting.lock().unwrap();
        waiting.closed = true;
        waiting.work.clear();
        drop(waiting);
        self.0.taken.notify_all();
    }
}

#[test]
fn work_from_other_threads_waits_for_the_window_and_stays_in_order() {
    let turn = Turn::new(Context::default());
    let done = Mutex::new(vec![]);
    let submit = |work: Vec<_>| done.lock().unwrap().extend(work);
    let other = |turn: Turn<_>, work| {
        thread::spawn(move || turn.hand(work, |_| panic!("not on this thread")))
    };
    other(turn.clone(), 1).join().unwrap();
    assert!(done.lock().unwrap().is_empty());
    turn.hand(2, submit);
    assert_eq!(*done.lock().unwrap(), [1, 2]);

    let number = other(turn.clone(), 3).join().unwrap();
    let waiter = turn.clone();
    let waits = thread::spawn(move || waiter.wait(number));
    turn.take(submit);
    waits.join().unwrap().unwrap();
    assert_eq!(*done.lock().unwrap(), [1, 2, 3]);

    // Closing lets go of whoever still waits.
    let number = other(turn.clone(), 4).join().unwrap();
    let waiter = turn.clone();
    let waits = thread::spawn(move || waiter.wait(number));
    turn.close();
    assert!(waits.join().unwrap().is_err());
    assert_eq!(*done.lock().unwrap(), [1, 2, 3]);
}
