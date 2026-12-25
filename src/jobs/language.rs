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
    work::{Ticket, answer, caught},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{Receiver, RecvTimeoutError},
    },
};

pub(super) enum Language {
    Shutdown,
    Changed(PathBuf, Changes),
    Reset,
    Prepare(Ticket, Files, PathBuf, Syntax),
    Hover(Ticket, Files, Position),
    Schema(Ticket, Files, String, Arc<schema::Sources>, schema::Request),
    Navigate(Ticket, Files, Position, Target),
    Outline(Ticket, Option<(Files, PathBuf)>, Syntax, Arc<Text>, bool),
}

pub(super) fn run(rx: Receiver<Language>, emit: Emit, repaint: egui::Context) {
    let mut schemas = schema::Reader::default();
    let progress = emit.clone();
    let mut session = lsp::Session::new(Arc::new(move |name, status| {
        progress(None, Event::Progress(name.to_owned(), status));
    }));
    loop {
        let job = match rx.recv_timeout(session.retire()) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if matches!(job, Language::Shutdown) {
            break;
        }
        let _ = caught(|| match job {
            Language::Shutdown => {}
            Language::Changed(root, changes) => {
                let _ = session.changed(&root, changes);
            }
            Language::Reset => session.clear(),
            Language::Schema(ticket, files, path, index, request) => {
                if schemas.run(&index, &files, &path, request, || ticket.stale()) {
                    repaint.request_repaint();
                }
            }
            Language::Prepare(ticket, files, path, syntax) => {
                if !ticket.stale() {
                    let _ = session.prepare(&files, &path, syntax, || ticket.stale());
                }
            }
            Language::Hover(ticket, files, pos) => {
                if !ticket.stale()
                    && let Ok(text) = session.hover(&files, &pos, || ticket.stale())
                {
                    emit(Some(&ticket), Event::Hover(Arc::new(text)));
                }
            }
            Language::Outline(ticket, source, language, text, base) => {
                if !ticket.stale() {
                    let stale = || ticket.stale();
                    let result = answer(|| session.outline(source, language, &text, base, stale));
                    emit(Some(&ticket), Event::Outline(result));
                }
            }
            Language::Navigate(ticket, files, pos, target) => {
                if !ticket.stale() {
                    let stale = || ticket.stale();
                    let event = caught(|| navigate(&mut session, files, pos, target, stale));
                    let failed =
                        |e: anyhow::Error| Event::Results(Err(e.to_string()), Origin::Words);
                    emit(Some(&ticket), event.unwrap_or_else(failed));
                }
            }
        });
    }
}

// Where a server can't answer, search the text of the version on screen. An
// empty answer from a server stays empty, except about prose.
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
    match target {
        Target::References => {
            if let Ok(uses) = session.uses(&files, &pos, cancel)
                && !(pos.prose && uses.items.is_empty())
            {
                return Event::Uses(uses);
            }
        }
        Target::Definition => {
            if let Ok(hits) = session.lookup(&files, &pos, cancel)
                && !(pos.prose && hits.is_empty())
            {
                return Event::Results(Ok(hits), origin);
            }
        }
    }
    if pos.path.is_absolute() || cancel() {
        return Event::Results(Ok(vec![]), origin);
    }
    let disk = Default::default();
    let find =
        |options| search::content(&files, &pos.word, pos.base, &options, &disk, |_| {}, cancel);
    let mut hits = match target {
        // A name in another case is only the same to its own language.
        Target::Definition if pos.prose && pos.language.case_sensitive() => {
            search::definitions(&files, &pos.word, pos.base, &disk, cancel)
        }
        Target::Definition => find(search::Options::definition(pos.language)),
        Target::References => find(search::Options::word(pos.language)),
    };
    if let Ok(hits) = &mut hits
        && hits.len() > 1
    {
        for (within, hit) in search::around(&files, hits, cancel).into_iter().zip(hits) {
            hit.within = within;
        }
    }
    Event::Results(hits.map_err(|e| format!("{e:#}")), Origin::Words)
}

#[test]
fn a_name_in_prose_can_be_in_any_language() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("a.rs"),
        "fn load() {\n    let size = 1;\n}\n",
    )?;
    std::fs::write(dir.path().join("b.py"), "def load():\n")?;
    std::fs::write(dir.path().join("c.rpgle"), "**free\ndcl-proc getCust;\n")?;
    let mut session = lsp::Session::new(Arc::new(|_, _| {}));
    let mut find = |word: &str, language, prose| {
        let pos = Position {
            language,
            prose,
            ..Position::prose("notes", word.into(), false)
        };
        let files = Files::Folder(dir.path().into());
        match navigate(&mut session, files, pos, Target::Definition, || false) {
            Event::Results(Ok(hits), _) => hits.into_iter().map(|h| h.path).collect(),
            _ => vec!["No results".into()],
        }
    };
    let lua = Syntax("Lua");
    assert_eq!(find("load", Syntax::MARKDOWN, true), ["a.rs", "b.py"]);
    assert_eq!(find("load", lua, true), ["a.rs", "b.py"]);
    assert_eq!(find("load", lua, false), [""; 0]);
    assert_eq!(find("GETCUST", Syntax::RPG, true), ["c.rpgle"]);
    // Prose hardly means a local value.
    assert_eq!(find("size", lua, true), [""; 0]);
    Ok(())
}
