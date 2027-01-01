//! One window shows a place at a time. Selecting a place that another
//! window has brings that window forward and leaves this one as it was. If
//! the other one is on another display, the place moves here instead.
use super::*;
use crate::{
    claim::{Claim, Handoff, Position, Registry, Request, Watcher},
    location::Place,
    raise::{Permission, Raise},
};
use anyhow::{Context as _, Result};
use std::sync::{Mutex, mpsc};

// The first window claims its place before starting the graphics stack.
pub type Held = (Option<Registry>, Option<Claim>);

pub struct Start {
    pub location: Location,
    pub held: Held,
    pub file: Option<Position>,
    pub source: Option<crate::remote::Source>,
    pub project: Option<crate::remote::Link>,
    pub icons: std::thread::JoinHandle<anyhow::Result<crate::icons::Sheet>>,
}

#[derive(Default)]
struct Shared {
    claim: Option<Claim>,
    raise: Option<Raise>,
}

pub(super) struct Owner {
    registry: Option<Registry>,
    held: Arc<Mutex<Shared>>,
    requests: mpsc::Receiver<Request>,
    sweep: Arc<dyn Fn() + Send + Sync>,
    permission: Permission,
    _watcher: Option<Watcher>,
}

impl Owner {
    pub fn new(cc: &eframe::CreationContext<'_>, (registry, claim): Held) -> Self {
        let raise = Raise::new(cc);
        let permission = Permission::new(&raise);
        let held = Arc::new(Mutex::new(Shared {
            claim,
            raise: Some(raise),
        }));
        let (send, requests) = mpsc::channel();
        let sweep = {
            let (registry, held) = (registry.clone(), held.clone());
            let send = Mutex::new(send);
            let ctx = cc.egui_ctx.clone();
            move || {
                let mut held = held.lock().unwrap();
                let Shared {
                    claim,
                    raise: Some(raise),
                } = &mut *held
                else {
                    return;
                };
                let (Some(registry), Some(owned)) = (&registry, &*claim) else {
                    return;
                };
                for request in registry.requests(owned) {
                    // Release the place here as well. The window may be
                    // hidden, and it has nothing left to save.
                    if registry.elsewhere(&request) {
                        *claim = None;
                        ctx.request_repaint();
                    } else {
                        raise.run(request.token.as_deref());
                    }
                    let _ = send.lock().unwrap().send(request);
                }
            }
        };
        let sweep: Arc<dyn Fn() + Send + Sync> = Arc::new(sweep);
        let changed = sweep.clone();
        let watcher = registry.as_ref().and_then(|registry| {
            registry
                .watch(move || changed())
                .inspect_err(|e| eprintln!("{e:#}"))
                .ok()
        });
        // One may have been waiting since before the window opened.
        sweep();
        Self {
            registry,
            held,
            requests,
            sweep,
            permission,
            _watcher: watcher,
        }
    }

    pub fn claim(&self, place: &Place) -> Result<bool> {
        let Some(registry) = &self.registry else {
            return Ok(true);
        };
        let mut held = self.held.lock().unwrap();
        if held.claim.as_ref().is_some_and(|claim| claim.is(place)) {
            return Ok(true);
        }
        let Some(claim) = registry.claim(place)? else {
            return Ok(false);
        };
        held.claim = Some(claim);
        Ok(true)
    }

    // Another window may have asked for a place just as it was claimed.
    pub fn answer(&self) {
        (self.sweep)();
    }

    fn ask(&mut self, request: &mut Request) -> Result<Handoff> {
        request.token = self.permission.grant();
        self.registry
            .as_ref()
            .context("No access to the runtime folder")?
            .ask(request)
    }

    pub fn release(&self) {
        self.held.lock().unwrap().claim = None;
    }

    // The window handle is about to become invalid.
    pub fn shutdown(&mut self) {
        self.permission = Permission::default();
        *self.held.lock().unwrap() = Shared::default();
    }
}

pub(super) struct Handover {
    location: Location,
    pub request: Request,
    sent: Option<Handoff>,
}

impl App {
    pub(super) fn hand_over(&mut self, location: Location, file: Option<Position>) {
        // A checkout already changed the files on disk. Otherwise the
        // other window keeps the comparison it is showing.
        let checkout = file.is_none() && matches!(location, Location::Checkout { .. });
        let view = checkout.then(|| location.clone());
        self.look_up(Lookup::Handover(Box::new(Handover {
            request: Request {
                place: location.place(),
                view,
                file,
                source: None,
                token: None,
                displays: vec![],
            },
            location,
            sent: None,
        })));
    }

    pub(super) fn exchange_places(&mut self, ctx: &Context) {
        self.owner.permission.follow();
        while let Ok(request) = self.owner.requests.try_recv() {
            self.requested(ctx, request);
        }
        let asking = |(_, lookup): &mut (_, Lookup)| matches!(lookup, Lookup::Handover(_));
        let Some((since, Lookup::Handover(mut handover))) = self.lookup.take_if(asking) else {
            return;
        };
        let name = handover.location.name();
        if let Some(sent) = &handover.sent {
            if sent.accepted() {
                self.message(format!("{name} is open in another window"));
                return;
            }
            // It gave the place up, closed or moved on in the meantime.
            if let Ok(true) = self.owner.claim(&handover.request.place) {
                // Withdraw the request before this window answers any.
                handover.sent = None;
                let Handover {
                    location, request, ..
                } = *handover;
                self.open_place(ctx, location, Switch::Recent, request.file);
                if let Some(source) = request.source {
                    self.read_source(source, false);
                }
                return;
            }
            if sent.expired() {
                self.warn(format!(
                    "{name} is open in another window that isn’t responding"
                ));
                return;
            }
        } else {
            match self.owner.ask(&mut handover.request) {
                Ok(sent) => handover.sent = Some(sent),
                Err(e) => {
                    self.warn(format!("Could not reach the other window · {e:#}"));
                    return;
                }
            }
        }
        self.lookup = Some((since, Lookup::Handover(handover)));
        ctx.request_repaint_after(Duration::from_millis(12));
    }

    fn requested(&mut self, ctx: &Context, request: Request) {
        if let Some(registry) = &self.owner.registry
            && registry.elsewhere(&request)
        {
            if request.place == self.session.place() {
                self.give_up_place(ctx);
            }
            return;
        }
        // Leave a running checkout alone. The window is already in front.
        if self.picker.destination.applying {
            return;
        }
        let Request {
            place,
            view,
            file,
            source,
            ..
        } = request;
        if place != self.session.place() {
            // This window moved on just after the request was read.
            let location = view.clone().unwrap_or_else(|| match place {
                Place::Folder(root) => places::remembered(root),
                Place::File(file) => Location::file(file),
                Place::Hosted(remote) => Location::Remote { remote },
                Place::Pair(pair) => Location::Pair(pair),
            });
            if !self.open_place(ctx, location, Switch::Recent, None) {
                return;
            }
        }
        match (view, file) {
            (Some(view), Some(file)) => self.open_in(ctx, view, file),
            (None, Some(file)) => self.arrive(ctx, file),
            (Some(view), None) if view != self.session.location => {
                let checkout = matches!(view, Location::Checkout { .. });
                self.compare_to(ctx, view, Switch::Compare);
                if checkout {
                    self.edits = Default::default();
                    self.session.leave_text();
                }
            }
            _ => {}
        }
        if let Some(source) = source {
            self.close();
            self.read_source(source, false);
        }
    }

    // A window on another display has this place now. Keep the session, so
    // that taking the place back returns to the same line.
    fn give_up_place(&mut self, ctx: &Context) {
        let name = self.session.origin().name().into_owned();
        let empty = Location::local(PathBuf::new(), None);
        self.recent
            .switch(&mut self.session, empty, &Switch::Recent);
        self.clear_session(ctx);
        let back = ctx.format_shortcut(&keys::PREVIOUS_PLACE);
        self.picker.news = format!("{name} moved to another display · {back} brings it back");
    }

    // A file of the project being read opens in it.
    pub(super) fn opened(&mut self, ctx: &Context, location: Location, file: Option<Position>) {
        let here = &self.session.location;
        let inside = location
            .single_file()
            .filter(|_| location.pair().is_none())
            .filter(|_| !here.empty() && here.single_file().is_none())
            .zip(here.root())
            .and_then(|(path, root)| {
                let (line, column) = file.as_ref().map_or((None, 0), |p| (p.line, p.column));
                crate::open::within(root, path, line, column)
            });
        if let Some(file) = inside {
            self.arrive(ctx, file);
        } else {
            self.open_place(ctx, location, Switch::Recent, file);
        }
    }

    // Open a file on disk in this place, leaving a snapshot for the
    // working files.
    pub(super) fn arrive(&mut self, ctx: &Context, file: Position) {
        let r = &self.session;
        let view = match r.location.root() {
            Some(root) if r.snapshot() => {
                let view = r.last_working_comparison(false).cloned();
                Location::local(root.into(), Some(view.unwrap_or_else(Compare::branch)))
            }
            _ => r.location.clone(),
        };
        self.open_in(ctx, view, file);
    }

    fn open_in(&mut self, ctx: &Context, view: Location, file: Position) {
        self.close();
        let crossing = view != self.session.location;
        if crossing {
            self.compare_to(ctx, view, Switch::Compare);
        }
        self.open_position(file);
        if crossing {
            // What this comparison last had open was never on screen. Back
            // leads straight to where the reader was.
            self.session.history.files.clear();
        }
    }

    // Open a file in the comparison being shown, at its changes if it has
    // any.
    pub(super) fn open_position(&mut self, file: Position) {
        let single = self.session.location.single_file().is_some();
        if single && !self.session.location.scanned() {
            self.open_single_file(Some(file));
            return;
        }
        if self.session.location.scanned() && self.session.s.is_none() {
            self.focus_after_scan = Some(Focus::Position(file));
            return;
        }
        if single {
            self.open_pair(file);
            return;
        }
        let mut hit = Hit {
            line: file.line,
            column: file.column,
            ..Hit::file(file.path)
        };
        if hit.change(self.session.s.as_deref()).is_some() {
            self.open(hit, Mode::Compare);
        } else {
            if !self.session.list.all() {
                self.show_all(true);
            }
            hit.disk = !self.session.snapshot();
            self.open(hit, Mode::Current);
        }
        self.session.leave_text();
    }

    // Two files, which can be the same.
    pub(super) fn open_pair(&mut self, position: Position) {
        let Some(s) = &self.session.s else { return };
        let Some(path) = s.changes.keys().chain(&s.files).next() else {
            return;
        };
        let hit = Hit {
            line: position.line,
            column: position.column,
            ..Hit::file(path)
        };
        self.open(hit, Mode::Compare);
        // Equal files become a diff as soon as one of them changes.
        self.session.file_mode = Mode::Compare;
        self.session.leave_text();
    }

    pub(super) fn open_single_file(&mut self, position: Option<Position>) {
        let location = &self.session.location;
        let Some(name) = location
            .single_file()
            .filter(|_| !location.scanned())
            .and_then(|file| crate::files::display(Path::new(file.file_name()?)))
        else {
            return;
        };
        if self.session.current.is_some() && position.is_none() {
            return;
        }
        let (line, column) = position.map_or((None, 0), |p| (p.line, p.column));
        let hit = Hit {
            disk: true,
            line,
            column,
            ..Hit::file(name)
        };
        self.open(hit, Mode::Current);
        self.session.leave_text();
    }

    // Open a folder of this project on its own. A repository shows what this
    // comparison says about it, or its own last comparison.
    pub(super) fn open_inside(&mut self, ctx: &Context, path: &str) {
        let r = &self.session;
        let Some(root) = r.folder(path, false) else {
            return;
        };
        let folder = root.join(crate::files::relative(path));
        let folder = crate::open::canonical(&folder).unwrap_or(folder);
        let change = r.s.as_ref().and_then(|s| s.changes.get(path));
        if let Some(cmp) = change.and_then(|c| c.submodule(!r.snapshot())) {
            self.select_place(ctx, Location::local(folder, Some(cmp)));
        } else if folder.join(".git").exists() || crate::host::away(&folder) {
            self.open_folder(Folder::Open(folder.into()));
        } else {
            self.select_place(ctx, Location::local(folder, None));
        }
    }

    // Continue in the folder or worktree around a single file.
    pub(super) fn open_around(&mut self) {
        let Some(file) = self.session.location.single_file().map(Path::to_owned) else {
            return;
        };
        let (line, column) = match &self.session.doc {
            // Rows of hex or formatted JSON aren't lines of the file. Keep
            // the place in hex if the folder shows the file that way too.
            Some(Document::Text(t))
                if match self.session.view.options.format {
                    Format::JsonFormatted | Format::Compressed => false,
                    _ => !t.file_info.lines || t.book.as_ref().is_none_or(|b| !b.hex),
                } =>
            {
                self.session
                    .view
                    .capture_reading(t)
                    .map_or((None, 0), |reading| {
                        let (_, line, column) = reading.position();
                        (Some(line), column)
                    })
            }
            _ => (None, 0),
        };
        self.open_folder(Folder::Around(file, line, column));
    }
}
