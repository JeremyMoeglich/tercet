//! Language servers run where the files are. One thread owns them and takes one
//! question after the other.
use super::{
    Answer, Caller, Output, hits,
    messages::{About, Reply, Say},
};
use crate::{
    document::Text,
    files::{self, Files},
    jobs::{self, Event},
    language::Language as Syntax,
    lsp::{Position, Session, Target},
    watch::Changes,
    work::caught,
};
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

type Question = Box<dyn FnOnce(&mut Session) + Send>;

pub struct Language(Mutex<Option<(mpsc::Sender<Question>, thread::JoinHandle<()>)>>);

// How often to say how far one is. They report every file.
const PAUSE: Duration = Duration::from_millis(500);

impl Language {
    pub fn new(out: Arc<Mutex<Output>>) -> Self {
        let (send, questions) = mpsc::channel::<Question>();
        let last = Mutex::new(Instant::now() - PAUSE);
        let report = move |server: &str, status: Option<String>| {
            let mut last = last.lock().unwrap();
            if status.is_some() && last.elapsed() < PAUSE {
                return;
            }
            *last = Instant::now();
            let server = server.to_owned();
            let say = Say::Progress { server, status };
            super::send(&mut out.lock().unwrap(), Reply::new(0, true, say), &[]);
        };
        let worker = thread::spawn(move || {
            let mut session = Session::new(Arc::new(report));
            loop {
                match questions.recv_timeout(session.retire()) {
                    Ok(question) => {
                        let _ = caught(|| question(&mut session));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self(Mutex::new(Some((send, worker))))
    }

    fn send(&self, question: impl FnOnce(&mut Session) + Send + 'static) {
        if let Some((send, _)) = &*self.0.lock().unwrap() {
            let _ = send.send(Box::new(question));
        }
    }

    /// What runs may have been allowed more than it is now.
    pub fn clear(&self) {
        self.send(Session::clear);
    }

    /// Something was written, which a server may not notice by itself.
    pub fn changed(&self, root: PathBuf, changes: Changes) {
        self.send(move |session| {
            let _ = session.changed(&root, changes);
        });
    }

    pub fn shutdown(&self) {
        let worker = self.0.lock().unwrap().take();
        if let Some((send, worker)) = worker {
            drop(send);
            let _ = worker.join();
        }
    }
}

fn ask<T: Send + 'static>(
    call: &Caller,
    question: impl FnOnce(&mut Session, &(dyn Fn() -> bool + Sync)) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (send, answer) = mpsc::channel();
    let caller = call.clone();
    call.server.language.send(move |session| {
        // Its turn may come long after nobody waits any more.
        if !caller.stopped() {
            let _ = send.send(question(session, &|| caller.stopped()));
        }
    });
    answer.recv().context("No answer")?
}

pub fn prepare(call: &Caller, files: Files, path: String, language: Syntax) -> Result<Answer> {
    ask(call, move |session, stopped| {
        session.prepare(&files, &files::relative(&path), language, stopped)
    })?;
    Ok(Say::Done.into())
}

pub fn hover(call: &Caller, files: Files, at: Position) -> Result<Answer> {
    let contents = ask(call, move |session, stopped| {
        session.describe(&files, &at, stopped)
    })?;
    Ok(Say::Hover(contents).into())
}

pub fn navigate(
    call: &Caller,
    files: Files,
    at: Position,
    target: Target,
    limit: usize,
) -> Result<Answer> {
    let found = ask(call, move |session, stopped| {
        Ok(jobs::navigate(session, files, at, target, stopped))
    })?;
    match found {
        Event::Uses(uses) => {
            let about = Mutex::new(Some(About {
                kind: uses.kind,
                members: uses.members,
                owner: uses.owner,
                limited: uses.limited,
            }));
            Ok(call.rows(uses.items, limit, move |uses| Say::Uses {
                about: about.lock().unwrap().take(),
                uses,
            }))
        }
        Event::Results(found, origin) => {
            let found = found.map_err(anyhow::Error::msg)?;
            Ok(call.list(found.len(), limit, hits(found, origin)))
        }
        _ => unreachable!("these are the answers to it"),
    }
}

pub fn outline(
    call: &Caller,
    files: Files,
    path: String,
    language: Syntax,
    base: bool,
) -> Result<Answer> {
    let outline = ask(call, move |session, stopped| {
        let path = files::relative(&path).into_owned();
        // What follows without a server needs only the text.
        session.outline(
            Some((files, path)),
            language,
            &Text::default(),
            base,
            stopped,
        )
    })?;
    Ok(Say::Outline((!outline.local).then(|| outline.symbols())).into())
}
