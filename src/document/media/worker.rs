//! Draws what a viewer still misses while the reader looks at the rest. The
//! file loader stays available for opening the next file meanwhile.
use super::Textures;
use eframe::egui::Context;
use std::{
    sync::{Arc, Condvar, Mutex},
    thread,
};

pub type Task = Box<dyn FnOnce(&Textures) + Send>;

#[derive(Default)]
struct Queue {
    // The most urgent comes last.
    tasks: Vec<Task>,
    closed: bool,
}

pub struct Worker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(ctx: Context, textures: Textures) -> Self {
        let queue = Arc::<(Mutex<Queue>, Condvar)>::default();
        let shared = queue.clone();
        let thread = thread::spawn(move || {
            let (queue, wake) = &*shared;
            loop {
                let idle = |queue: &mut Queue| queue.tasks.is_empty() && !queue.closed;
                let mut queue = wake.wait_while(queue.lock().unwrap(), idle).unwrap();
                if queue.closed {
                    return;
                }
                let task = queue.tasks.pop();
                drop(queue);
                if let Some(task) = task {
                    task(&textures);
                    ctx.request_repaint();
                }
            }
        });
        Self {
            queue,
            thread: Some(thread),
        }
    }

    /// What is missing now, the most urgent first. This replaces what an
    /// earlier frame asked for. A task that is asked for again while it runs
    /// has to notice that there is nothing left to do.
    pub fn request(&self, mut tasks: Vec<Task>) {
        tasks.reverse();
        let (queue, wake) = &*self.queue;
        queue.lock().unwrap().tasks = tasks;
        wake.notify_one();
    }

    pub fn shutdown(&mut self) {
        let (queue, wake) = &*self.queue;
        queue.lock().unwrap().closed = true;
        wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
