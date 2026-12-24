//! One worker owns language-server sessions and schema sources.
use super::{Emit, Event};
use crate::{
    document::Text,
    files::Files,
    json::schema,
    language::Language as Syntax,
    lsp::{self, Position, Target},
    search::{self, Origin},
    watch::Changes,
    work::Ticket,
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc::Receiver},
};

pub(super) enum Language {
    Shutdown,
    Changed(PathBuf, Changes),
    Reset,
    Prepare(Ticket, PathBuf, PathBuf, Syntax),
    Hover(Ticket, PathBuf, Position),
    Schema(Ticket, Files, String, Arc<schema::Sources>, schema::Request),
    Navigate(Ticket, Files, Position, Target),
    Outline(Ticket, Option<(PathBuf, PathBuf)>, Syntax, Arc<Text>, bool),
}

pub(super) fn run(rx: Receiver<Language>, emit: Emit, repaint: egui::Context) {
    let mut schemas = schema::Reader::default();
    let progress = emit.clone();
    let mut session = lsp::Session::new(Arc::new(move |name, status| {
        progress(None, Event::Progress(name.to_owned(), status));
    }));
    while let Ok(job) = rx.recv() {
        match job {
            Language::Shutdown => break,
            Language::Changed(root, changes) => {
                let _ = session.changed(&root, changes);
            }
            Language::Reset => session.clear(),
            Language::Schema(ticket, files, path, index, request) => {
                if schemas.run(&index, &files, &path, request, || ticket.stale()) {
                    repaint.request_repaint();
                }
            }
            Language::Prepare(ticket, root, path, syntax) => {
                if !ticket.stale() {
                    let _ = session.prepare(&root, &path, syntax, || ticket.stale());
                }
            }
            Language::Hover(ticket, root, pos) => {
                if !ticket.stale()
                    && let Ok(text) = session.hover(&root, &pos, || ticket.stale())
                {
                    emit(Some(&ticket), Event::Hover(Arc::new(text)));
                }
            }
            Language::Outline(ticket, live, language, text, base) => {
                if !ticket.stale() {
                    let result = session.outline(live, language, &text, base, || ticket.stale());
                    emit(
                        Some(&ticket),
                        Event::Outline(result.map_err(|e| e.to_string())),
                    );
                }
            }
            Language::Navigate(ticket, files, pos, target) => {
                if !ticket.stale() {
                    emit(
                        Some(&ticket),
                        navigate(&mut session, files, pos, target, || ticket.stale()),
                    );
                }
            }
        }
    }
}

// Only live working copies can use a server. Historical lookups search
// the matching revision, and an empty server answer stays empty.
fn navigate(
    session: &mut lsp::Session,
    files: Files,
    pos: Position,
    target: Target,
    cancel: impl Fn() -> bool + Sync + Copy,
) -> Event {
    let origin = match target {
        Target::Definition => Origin::Definition,
        Target::References => Origin::References,
    };
    if !pos.base && files.comparison().is_none_or(|s| s.right.is_none()) {
        let disk = files.comparison().is_none();
        match target {
            Target::References => {
                if let Ok(mut uses) = session.uses(files.root(), &pos, cancel) {
                    for item in &mut uses.items {
                        item.hit.disk |= disk;
                    }
                    return Event::Uses(uses);
                }
            }
            Target::Definition => {
                if let Ok(mut hit) = session.lookup(files.root(), &pos, cancel) {
                    if let Some(hit) = &mut hit {
                        hit.disk |= disk;
                    }
                    return Event::Results(Ok(hit.into_iter().collect()), origin);
                }
            }
        }
    }
    if pos.path.is_absolute() || cancel() {
        return Event::Results(Ok(vec![]), origin);
    }
    let options = match target {
        Target::Definition => search::Options::definition(pos.language),
        Target::References => search::Options::WORD,
    };
    let hits = search::content(
        &files,
        &pos.word,
        pos.base,
        &options,
        &Default::default(),
        cancel,
    );
    Event::Results(hits.map_err(|e| format!("{e:#}")), Origin::Words)
}
