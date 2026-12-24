//! Each independent stream of replaceable work gets one generation. Check
//! freshness in the worker to save work and again at delivery for correctness.
//! Handling one result can invalidate the next one already in the queue.
use super::{Event, Ticket};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Instant,
};

// None is for events independent of a request, such as a confirmed checkout.
pub(super) type Emit = Arc<dyn Fn(Option<&Ticket>, Event) + Send + Sync>;
pub(super) struct Inbox(Receiver<(Option<Ticket>, Event)>);

impl Inbox {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> (Self, Emit) {
        let (tx, rx) = mpsc::channel();
        let emit = move |ticket: Option<&Ticket>, event| {
            if ticket.is_none_or(|t| !t.stale()) && tx.send((ticket.cloned(), event)).is_ok() {
                wake();
            }
        };
        (Self(rx), Arc::new(emit))
    }

    pub fn next(&self) -> Option<Event> {
        self.0
            .try_iter()
            .find_map(|(ticket, event)| ticket.is_none_or(|t| !t.stale()).then_some(event))
    }

    pub fn next_before(&self, until: Instant) -> Option<Event> {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let (ticket, event) = self.0.recv_timeout(left).ok()?;
            if ticket.is_none_or(|t| !t.stale()) {
                return Some(event);
            }
        }
    }
}

#[test]
fn replacing_a_request_discards_already_queued_results_only_in_its_own_stream() {
    use crate::work::Generation;
    let (inbox, emit) = Inbox::new(|| {});
    let query = Generation::default();
    let file = Generation::default();
    let first = query.start();
    emit(Some(&first), Event::Current);
    emit(Some(&first), Event::Error("stale".into()));
    emit(Some(&file.start()), Event::Error("file".into()));
    assert!(matches!(inbox.next(), Some(Event::Current)));
    let next = query.start();
    emit(Some(&first), Event::Error("late".into()));
    emit(Some(&next), Event::Error("next".into()));
    emit(None, Event::Current);
    assert!(matches!(inbox.next(), Some(Event::Error(s)) if s == "file"));
    assert!(matches!(inbox.next(), Some(Event::Error(s)) if s == "next"));
    assert!(matches!(inbox.next(), Some(Event::Current)));
    assert!(inbox.next().is_none());
}
