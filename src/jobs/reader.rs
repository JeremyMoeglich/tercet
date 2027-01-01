//! One worker owns the decoder and all file reuse. A request returns a
//! positioned document first. Adjacent pages are strictly opportunistic.
use super::{Emit, Event, Ticket};
use crate::{
    document::{
        self, Bookmark, Document, Jump, Link, Mode, Page, Request, Side, Text, media::Decoder,
    },
    format::Options,
    git::Snapshot,
    pages::{Book, archive::Stack},
    table::{Stop, Table},
    track::Remap,
    work::caught,
};
use anyhow::Result;
use std::{
    collections::VecDeque,
    sync::{Arc, Weak, mpsc::Receiver},
};

pub struct Loaded {
    pub doc: Document,
    pub remap: Option<Box<Remap>>,
    pub jump: Option<Jump>,
    pub archives: Stack,
    /// The table around the value that was read, at its place.
    pub table: Option<Box<Table>>,
    pub bookmark: Option<Arc<Bookmark>>,
    // The page above when a paged file was read again. At its end, most
    // of the window can be showing that one.
    pub above: Option<Arc<Text>>,
    pub link: Option<Link>,
}

impl Loaded {
    fn new(doc: Document, request: &mut Request) -> Self {
        Self {
            doc,
            remap: None,
            jump: request.jump,
            archives: std::mem::take(&mut request.archives),
            table: request.table.take(),
            bookmark: request.bookmark.take(),
            above: None,
            link: request.link.take(),
        }
    }
}

pub(super) struct Job {
    pub ticket: Ticket,
    /// None forgets what was read.
    pub request: Option<Request>,
    /// Images to keep ready.
    pub ahead: Vec<(Ticket, Request)>,
}

pub(super) fn run(mut loader: Decoder, rx: Receiver<Job>, emit: Emit) {
    let mut cache = Cache::default();
    while let Ok(job) = rx.recv() {
        let Job {
            ticket,
            request,
            ahead,
        } = std::iter::once(job)
            .chain(rx.try_iter())
            .inspect(|job| {
                // Invalidation still applies if the next open is already queued.
                if job.request.is_none() {
                    cache = Cache::default();
                }
            })
            .last()
            .unwrap();
        if ticket.stale() {
            continue;
        }
        let Some(request) = request else {
            loader.clear();
            continue;
        };
        let file = cache.load(&mut loader, request, &ticket);
        let center = match &file.doc {
            Document::Text(text) => text
                .book
                .as_ref()
                .map(|book| (book.clone(), Arc::downgrade(text), text.page)),
            _ => None,
        };
        emit(Some(&ticket), Event::File(file));
        let _ = caught(|| cache.prefetch(center, &ticket, &emit));
        for (wanted, mut request) in ahead {
            // The decoder keeps the pictures. A problem can wait until the
            // file is opened.
            if ticket.stale() {
                break;
            }
            let _ = caught(|| {
                if crate::host::away(request.files.root()) {
                    let _ = crate::ssh::ahead(&request, &|| wanted.stale());
                } else {
                    let _ = crate::document::open(&mut request, &mut loader, || wanted.stale());
                }
            });
        }
    }
}

#[derive(PartialEq)]
struct Key {
    path: String,
    mode: Mode,
    options: Options,
    ignore_space: bool,
}

#[derive(Default)]
struct Cache {
    snapshot: Option<Weak<Snapshot>>,
    texts: VecDeque<(Key, Arc<Text>)>,
    // The UI owns the window. Reuse its pages without keeping an inactive
    // book or its backing files alive.
    window: Vec<Weak<Text>>,
}

impl Cache {
    fn key(&mut self, request: &Request) -> Option<Key> {
        let next = request.files.comparison().map(Arc::downgrade);
        if !matches!((&self.snapshot, &next), (Some(old), Some(new)) if old.ptr_eq(new)) {
            self.texts.clear();
            self.snapshot = next;
        }
        let whole = request.members.is_empty() && request.entry.is_none();
        (self.snapshot.is_some() && whole && request.page.is_none()).then(|| Key {
            path: request.path.clone(),
            mode: request.mode,
            options: request.options,
            ignore_space: request.ignore_space,
        })
    }

    fn load(&mut self, loader: &mut Decoder, mut request: Request, ticket: &Ticket) -> Loaded {
        let loaded = caught(|| self.open(loader, &mut request, ticket)).flatten();
        loaded.unwrap_or_else(|error| {
            let gone = error.root_cause().is::<crate::ssh::Gone>();
            let mut other = || {
                let failed = error.downcast_ref::<Side>()?.0;
                let alone = [Mode::Current, Mode::Previous][failed];
                let both = request.mode == Mode::Compare;
                let mut other = both.then(|| request.alone(alone))?;
                let opened = caught(|| document::open(&mut other, loader, || ticket.stale()));
                opened.flatten().ok()
            };
            let doc = if gone || request.files.missing(&request.path) {
                Document::Missing
            } else {
                Document::Error {
                    info: request.detected,
                    other: other().is_some(),
                    error,
                }
            };
            Loaded::new(doc, &mut request)
        })
    }

    fn open(
        &mut self,
        loader: &mut Decoder,
        request: &mut Request,
        ticket: &Ticket,
    ) -> Result<Loaded> {
        let key = self.key(request);
        let cancel = || ticket.stale();
        let result = match &request.page {
            Some(Page(book, page)) => seek(book, *page, request.jump, false, ticket)
                .and_then(|page| self.page(book, page, ticket))
                .map(Document::Text),
            None if let Some(key) = &key
                && !matches!(request.jump, Some(Jump::Formatted { .. }))
                && let Some(i) = self.texts.iter().position(|(k, _)| k == key) =>
            {
                Ok(Document::Text(self.texts.remove(i).unwrap().1))
            }
            None => crate::document::open(request, loader, cancel),
        };
        if request.page.is_none() {
            request.link = crate::document::link(request, || {
                let Ok(Document::Text(t)) = &result else {
                    return false;
                };
                (0..2).any(|side| t.lines[side].len() == 1 && t.missing_newline(side))
            });
        }
        let stale = ticket.clone();
        let stale: Stop = Arc::new(move || stale.stale());
        if let (Some(table), Some(entry)) = (&mut request.table, &request.entry) {
            table.restore(None, Some(&entry.location), Some(stale.clone()));
        }
        let linked = request.link.is_some();
        let mut remap = None;
        let mut above = None;
        let mut doc = result?;
        if let Document::Text(text) = &mut doc {
            remap = self.position(text, request, ticket)?.map(Box::new);
            if remap.is_some()
                && let Some(book) = &text.book
                && let Some(page) = text.page.checked_sub(1)
            {
                above = self.page(book, page, ticket).ok();
                self.window = above.iter().map(Arc::downgrade).collect();
            }
            // The snapshot doesn't cover what is behind a link.
            if let Some(key) = key
                && !linked
                && text.cacheable()
            {
                self.texts.push_front((key, text.clone()));
                self.texts.truncate(8);
            }
        }
        doc.restore(request.jump, request.bookmark.as_deref(), Some(stale));
        if let Document::Pdf(pages) = &doc {
            pages.prepare(&loader.textures());
        }
        Ok(Loaded {
            remap,
            above,
            ..Loaded::new(doc, request)
        })
    }

    fn position(
        &self,
        text: &mut Arc<Text>,
        request: &mut Request,
        ticket: &Ticket,
    ) -> Result<Option<Remap>> {
        let cancel = || ticket.stale();
        let jump = &mut request.jump;
        if let Some(reading) = &request.reading
            && jump.is_none()
            && !Arc::ptr_eq(&reading.text, text)
        {
            let (new, map) = reading.reload(text, cancel)?;
            map.keep_colors(&new);
            *text = new;
            return Ok(Some(map));
        }
        if request.page.is_none() && (jump.is_some() || request.block != 0)
            && let Some(book) = &text.book
            // This would skip a change on the first page.
            && !(matches!(jump, Some(Jump::Start | Jump::Change { back: false })) && text.unified.iter().any(|row| row.changed))
        {
            let page = seek(book, request.block, *jump, true, ticket)?;
            if page != text.page {
                *text = self.page(book, page, ticket)?;
            }
        }
        if let Some(target) = jump {
            target.follow(text, cancel);
        }
        match jump {
            Some(Jump::Line {
                side: 1,
                line,
                column,
            }) => {
                if let Some(from) = &request.reading
                    && let Some(point) = from.on_disk(text)
                {
                    (*line, *column) = point;
                }
            }
            Some(Jump::Lines { side, first, last }) => {
                let end = text.book.as_ref().and_then(|book| {
                    let page = book.page_for(*side, (*last, usize::MAX), cancel).ok()?;
                    (page != text.page)
                        .then(|| self.page(book, page, ticket).ok())
                        .flatten()
                });
                if let Some(selection) = crate::selection::Selection::lines(
                    text,
                    end.as_deref().unwrap_or(text),
                    *side,
                    *first,
                    *last,
                ) {
                    *jump = Some(Jump::Selection(selection));
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn page(&self, book: &Arc<Book>, page: usize, ticket: &Ticket) -> Result<Arc<Text>> {
        if let Some(text) = self
            .window
            .iter()
            .filter_map(Weak::upgrade)
            .find(|t| t.page == page && t.book.as_ref().is_some_and(|b| Arc::ptr_eq(b, book)))
        {
            return Ok(text);
        }
        book.page(page, || ticket.stale()).map(Arc::new)
    }

    fn prefetch(
        &mut self,
        center: Option<(Arc<Book>, Weak<Text>, usize)>,
        ticket: &Ticket,
        emit: &Emit,
    ) {
        let Some((book, text, page)) = center else {
            self.window.clear();
            return;
        };
        let mut next = vec![text];
        for page in [page.checked_add(1), page.checked_sub(1)]
            .into_iter()
            .flatten()
        {
            if ticket.stale() {
                break;
            }
            if let Ok(t) = self.page(&book, page, ticket) {
                next.push(Arc::downgrade(&t));
                emit(Some(ticket), Event::Neighbor(t));
            }
        }
        self.window = next;
    }
}

fn seek(
    book: &Book,
    page: usize,
    jump: Option<Jump>,
    opening: bool,
    ticket: &Ticket,
) -> Result<usize> {
    let cancel = || ticket.stale();
    match jump {
        Some(
            Jump::Line { side, line, column }
            | Jump::Restore {
                side, line, column, ..
            },
        ) => book.page_for(side, (line, column), cancel),
        Some(Jump::Gutter { line, .. }) => book.page_for(1, (line, 0), cancel),
        Some(Jump::Lines { side, first, .. }) => book.page_for(side, (first, 0), cancel),
        Some(Jump::Start) => book.change_page(page, false, cancel),
        Some(Jump::Change { back }) => book.change_page(page, back, cancel),
        None if opening => book.available_page(page, cancel),
        _ => Ok(page),
    }
}

#[test]
fn a_paged_file_opens_at_its_first_change() -> Result<()> {
    use crate::{
        pages::{ROWS, Source},
        work::Generation,
    };
    let dir = tempfile::tempdir()?;
    let lines = |edited: &[usize]| -> String {
        (0..4 * ROWS)
            .map(|i| format!("{}{i}\n", if edited.contains(&i) { "new " } else { "" }))
            .collect()
    };
    std::fs::write(dir.path().join("old"), lines(&[]))?;
    for (edited, page) in [(&[2 * ROWS + 9][..], 2), (&[9, 2 * ROWS + 9], 0), (&[], 0)] {
        std::fs::write(dir.path().join("new"), lines(edited))?;
        let source = |name| Source::disk(dir.path(), name).map(Some);
        let sources = [source("old")?, source("new")?];
        let (compare, exact) = (Mode::Compare, Default::default());
        let book = Book::new(sources, compare, exact, false, 0, Default::default())?;
        let mut text = Arc::new(book.page(0, || false)?);
        let files = crate::files::Files::Folder(dir.path().into());
        let mut request = Request::new(files, "new".into(), Mode::Compare);
        request.jump = Some(Jump::Start);
        let ticket = Generation::default().start();
        Cache::default().position(&mut text, &mut request, &ticket)?;
        assert_eq!(text.page, page);
    }
    Ok(())
}
