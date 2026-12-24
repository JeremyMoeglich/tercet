//! Files dropped on the window. egui reports them everywhere but on Wayland,
//! where winit 0.30 doesn't listen for drops.
use eframe::egui::Context;
use std::path::PathBuf;

#[derive(Default)]
pub struct Drops {
    #[cfg(target_os = "linux")]
    wayland: Option<wayland::Listener>,
}

impl Drops {
    // Replace this with the default before the window closes.
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            wayland: wayland::Listener::new(_cc)
                .inspect_err(|e| eprintln!("Could not listen for dropped files · {e:#}"))
                .ok()
                .flatten(),
        }
    }

    pub fn take(&self, ctx: &Context) -> Option<PathBuf> {
        let dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        let dropped = dropped.into_iter().map(|file| file.path().to_owned());
        #[cfg(target_os = "linux")]
        let dropped = dropped.chain(
            self.wayland
                .iter()
                .flat_map(|w| w.drops.try_iter())
                .flatten(),
        );
        // Several may be waiting. Leave none for a later frame.
        let dropped: Vec<_> = dropped.collect();
        dropped.into_iter().find(|p| p.is_dir() || p.is_file())
    }
}

// Shares winit's connection, with a separate queue that leaves its events
// alone. A window draws no frames while something is dragged over it, so
// the queue has its own thread.
#[cfg(target_os = "linux")]
mod wayland {
    use anyhow::{Context as _, Result};
    use eframe::egui::Context;
    use std::{
        io::Read,
        os::fd::AsFd,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, Ordering::Relaxed},
            mpsc::{self, Receiver, Sender},
        },
        thread::JoinHandle,
        time::Duration,
    };
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle, WEnum,
        backend::Backend,
        delegate_noop, event_created_child,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_callback::{self, WlCallback},
            wl_data_device::{self, EVT_DATA_OFFER_OPCODE, WlDataDevice},
            wl_data_device_manager::{DndAction, WlDataDeviceManager},
            wl_data_offer::{self, WlDataOffer},
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
        },
    };
    use wgpu::rwh::{HasDisplayHandle, RawDisplayHandle};

    const FILES: &str = "text/uri-list";

    pub struct Listener {
        // Each drop with all its files.
        pub drops: Receiver<Vec<PathBuf>>,
        conn: Connection,
        queue: QueueHandle<State>,
        thread: Option<JoinHandle<()>>,
    }

    struct State {
        ctx: Context,
        drops: Sender<Vec<PathBuf>>,
        // What is over the window now.
        drag: Option<WlDataOffer>,
        stopped: bool,
    }

    #[derive(Default)]
    struct Offer {
        files: AtomicBool,
        // The source and the desktop agreed to a copy.
        copy: AtomicBool,
    }

    impl Listener {
        pub fn new(cc: &eframe::CreationContext<'_>) -> Result<Option<Self>> {
            let RawDisplayHandle::Wayland(display) = cc.display_handle()?.as_raw() else {
                return Ok(None);
            };
            // SAFETY: the thread stops before the connection closes.
            let conn = Connection::from_backend(unsafe {
                Backend::from_foreign_display(display.display.as_ptr().cast())
            });
            let (globals, mut events) = registry_queue_init::<State>(&conn)?;
            // GNOME gives a program one place for drops and clipboard changes,
            // and egui's clipboard already has it. With two, drops arrive only
            // sometimes and pasting can stop working.
            let desktop = globals.contents().clone_list();
            if desktop.iter().any(|g| g.interface == "gtk_shell1") {
                return Ok(None);
            }
            let queue = events.handle();
            let seat: WlSeat = globals.bind(&queue, 1..=1, ())?;
            let manager: WlDataDeviceManager = globals.bind(&queue, 3..=3, ())?;
            manager.get_data_device(&seat, &queue, ());
            let (send, drops) = mpsc::channel();
            let mut state = State {
                ctx: cc.egui_ctx.clone(),
                drops: send,
                drag: None,
                stopped: false,
            };
            let thread = std::thread::spawn(move || {
                while !state.stopped {
                    if let Err(e) = events.blocking_dispatch(&mut state) {
                        eprintln!("No longer listening for dropped files · {e}");
                        return;
                    }
                }
            });
            Ok(Some(Self {
                drops,
                conn,
                queue,
                thread: Some(thread),
            }))
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // The reply wakes the thread.
            self.conn.display().sync(&self.queue, ());
            let _ = self.conn.flush();
            let _ = self.thread.take().unwrap().join();
        }
    }

    // The source may never answer. Only the pipe goes to the thread that
    // could be left waiting for it.
    fn read(offer: &WlDataOffer, conn: &Connection) -> Result<String> {
        let (mut pipe, theirs) = std::io::pipe()?;
        offer.receive(FILES.into(), theirs.as_fd());
        conn.flush()?;
        drop(theirs);
        let (send, list) = mpsc::channel();
        std::thread::spawn(move || {
            let mut list = String::new();
            let _ = send.send(pipe.read_to_string(&mut list).map(|_| list));
        });
        let list = list.recv_timeout(Duration::from_secs(2));
        Ok(list.context("The other program did not say which files")??)
    }

    pub(super) fn paths(list: &str) -> impl Iterator<Item = PathBuf> {
        list.lines()
            .filter_map(|line| url::Url::parse(line).ok())
            .filter(|url| url.scheme() == "file")
            .filter_map(|url| url.to_file_path().ok())
    }

    impl Dispatch<WlDataDevice, ()> for State {
        fn event(
            state: &mut Self,
            _: &WlDataDevice,
            event: wl_data_device::Event,
            _: &(),
            conn: &Connection,
            _: &QueueHandle<Self>,
        ) {
            use wl_data_device::Event::*;
            match event {
                Enter {
                    serial,
                    id: Some(offer),
                    ..
                } => {
                    let files = offer.data::<Offer>().unwrap().files.load(Relaxed);
                    offer.accept(serial, files.then(|| FILES.into()));
                    if files {
                        // Never a move, which has the source delete the files.
                        offer.set_actions(DndAction::Copy, DndAction::Copy);
                    }
                    state.drag = Some(offer);
                }
                Leave => {
                    if let Some(offer) = state.drag.take() {
                        offer.destroy();
                    }
                }
                Drop => {
                    let Some(offer) = state.drag.take() else {
                        return;
                    };
                    if offer.data::<Offer>().unwrap().copy.load(Relaxed) {
                        match read(&offer, conn) {
                            Ok(list) => {
                                let _ = state.drops.send(paths(&list).collect());
                                offer.finish();
                                state.ctx.request_repaint();
                            }
                            Err(e) => eprintln!("Could not read the dropped files · {e:#}"),
                        }
                    }
                    offer.destroy();
                }
                // The clipboard, which egui follows by itself.
                Selection { id: Some(offer) } => offer.destroy(),
                _ => {}
            }
        }

        event_created_child!(State, WlDataDevice, [
            EVT_DATA_OFFER_OPCODE => (WlDataOffer, Offer::default()),
        ]);
    }

    impl Dispatch<WlDataOffer, Offer> for State {
        fn event(
            _: &mut Self,
            _: &WlDataOffer,
            event: wl_data_offer::Event,
            offer: &Offer,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_data_offer::Event::Offer { mime_type } if mime_type == FILES => {
                    offer.files.store(true, Relaxed);
                }
                wl_data_offer::Event::Action { dnd_action } => {
                    let copy = dnd_action == WEnum::Value(DndAction::Copy);
                    offer.copy.store(copy, Relaxed);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<WlCallback, ()> for State {
        fn event(
            state: &mut Self,
            _: &WlCallback,
            _: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            state.stopped = true;
        }
    }

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: WlDataDeviceManager);
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn reads_only_local_files_from_a_drop() {
        let list = "# from a file manager\r\nfile:///tmp/a%20%C3%BC.rs\r\nhttps://example.com/tmp/b\r\nsmb://localhost/tmp/c\r\nfile://localhost/tmp/d\r\n";
        let found: Vec<_> = super::wayland::paths(list).collect();
        assert_eq!(
            found,
            ["/tmp/a ü.rs", "/tmp/d"].map(std::path::PathBuf::from)
        );
    }
}
