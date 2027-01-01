//! Which display a window opens on, and bringing it to the front there for
//! another one. A hidden Wayland window draws no frames, so that runs on the
//! thread that received the request.
use eframe::egui::Context;
#[cfg(target_os = "linux")]
use wgpu::rwh::RawDisplayHandle;
#[cfg(any(target_os = "linux", windows))]
use wgpu::rwh::RawWindowHandle;
use wgpu::rwh::{HasDisplayHandle, HasWindowHandle};

pub struct Raise {
    ctx: Context,
    window: Window,
}

// Pointers are kept as numbers to cross threads. Drop this before the
// window closes.
enum Window {
    #[cfg(target_os = "linux")]
    Wayland {
        display: usize,
        surface: usize,
    },
    #[cfg(target_os = "linux")]
    X11(u32),
    #[cfg(windows)]
    Windows(isize),
    Other,
}

impl Raise {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let window = match (
            cc.window_handle().map(|h| h.as_raw()),
            cc.display_handle().map(|h| h.as_raw()),
        ) {
            #[cfg(target_os = "linux")]
            (Ok(RawWindowHandle::Wayland(w)), Ok(RawDisplayHandle::Wayland(d))) => {
                Window::Wayland {
                    display: d.display.as_ptr() as usize,
                    surface: w.surface.as_ptr() as usize,
                }
            }
            #[cfg(target_os = "linux")]
            (Ok(RawWindowHandle::Xlib(w)), _) => Window::X11(w.window as u32),
            #[cfg(target_os = "linux")]
            (Ok(RawWindowHandle::Xcb(w)), _) => Window::X11(w.window.get()),
            #[cfg(windows)]
            (Ok(RawWindowHandle::Win32(w)), _) => Window::Windows(w.hwnd.get()),
            _ => Window::Other,
        };
        Self {
            ctx: cc.egui_ctx.clone(),
            window,
        }
    }

    pub fn run(&self, _token: Option<&str>) {
        let result: anyhow::Result<()> = match self.window {
            #[cfg(target_os = "linux")]
            Window::Wayland { display, surface } => wayland::activate(display, surface, _token),
            #[cfg(target_os = "linux")]
            Window::X11(window) => x11(window),
            #[cfg(windows)]
            Window::Windows(window) => {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
                };
                let window = window as *mut _;
                // The sender allowed this process to take the foreground.
                unsafe {
                    if IsIconic(window) != 0 {
                        ShowWindowAsync(window, SW_RESTORE);
                    }
                    SetForegroundWindow(window);
                }
                Ok(())
            }
            Window::Other => {
                use eframe::egui::ViewportCommand::{Focus, Minimized};
                self.ctx.send_viewport_cmd(Minimized(false));
                self.ctx.send_viewport_cmd(Focus);
                Ok(())
            }
        };
        if let Err(e) = result {
            eprintln!("Could not bring the window forward · {e:#}");
        }
        self.ctx.request_repaint();
    }
}

// The active window's permission for another one to take focus.
#[derive(Default)]
pub struct Permission {
    #[cfg(target_os = "linux")]
    input: Option<wayland::Input>,
}

impl Permission {
    pub fn new(_raise: &Raise) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            input: match _raise.window {
                Window::Wayland { display, surface } => wayland::Input::new(display, surface)
                    .inspect_err(|e| eprintln!("Could not follow input focus · {e:#}"))
                    .ok(),
                _ => None,
            },
        }
    }

    pub fn follow(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(input) = &mut self.input {
            input.follow();
        }
    }

    pub fn grant(&mut self) -> Option<String> {
        permit();
        #[cfg(target_os = "linux")]
        return self.input.as_mut()?.token();
        #[cfg(not(target_os = "linux"))]
        None
    }
}

// The names of the display windows open on. A Wayland desktop has a second
// one for X11 programs. Other systems have a single desktop.
pub fn displays() -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return vec![];
    }
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|name| !name.is_empty())
        .collect()
}

pub const NO_DISPLAY: &str = "Tercet can’t reach a display to open a window on. Over SSH, connect with ssh -X or use a remote desktop.";

// Check before a window elsewhere gives up its place for one that can't open.
pub fn reach() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let result = if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty()) {
            wayland_client::Connection::connect_to_env()
                .map(drop)
                .map_err(anyhow::Error::from)
        } else {
            x11rb::connect(None).map(drop).map_err(anyhow::Error::from)
        };
        result.map_err(|e| anyhow::anyhow!("{NO_DISPLAY}\n\n{e:#}"))?;
    }
    Ok(())
}

// Permission for a launch that is about to exit in favor of a window.
pub fn borrow() -> Option<String> {
    permit();
    #[cfg(target_os = "linux")]
    if let Ok(token) = std::env::var("XDG_ACTIVATION_TOKEN") {
        return Some(token);
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return wayland::borrow().unwrap_or_default();
    }
    None
}

// Windows only lets the active program give focus away.
fn permit() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        AllowSetForegroundWindow(ASFW_ANY);
    }
}

#[cfg(target_os = "linux")]
fn x11(window: u32) -> anyhow::Result<()> {
    use x11rb::{connection::Connection, protocol::xproto::*};
    let (conn, screen) = x11rb::connect(None)?;
    let atom = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
        .reply()?
        .atom;
    // Source 2 is a direct user action, as from a taskbar. It also
    // restores a minimized window.
    let event = ClientMessageEvent::new(32, window, atom, [2, x11rb::CURRENT_TIME, 0, 0, 0]);
    conn.send_event(
        false,
        conn.setup().roots[screen].root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    )?
    .check()?;
    Ok(())
}

// winit asks for a token without the key press or click behind it, which
// KWin then ignores. It also gives an open window no way to use one. Share
// its connection, with a separate queue that leaves its events alone.
#[cfg(target_os = "linux")]
mod wayland {
    use anyhow::Result;
    use std::{
        os::fd::AsFd,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
        backend::{Backend, ObjectId},
        delegate_noop,
        globals::{GlobalList, GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_keyboard::{self, WlKeyboard},
            wl_pointer::{self, WlPointer},
            wl_registry,
            wl_seat::{self, WlSeat},
            wl_shm::{self, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        },
    };
    use wayland_protocols::xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::{self, XdgActivationTokenV1},
            xdg_activation_v1::XdgActivationV1,
        },
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::XdgToplevel,
            xdg_wm_base::{self, XdgWmBase},
        },
    };

    #[derive(Default)]
    struct State {
        input: Option<(u32, WlSeat)>,
        token: Option<String>,
    }

    delegate_noop!(State: XdgActivationV1);
    delegate_noop!(State: WlCompositor);
    delegate_noop!(State: WlShmPool);
    delegate_noop!(State: ignore WlShm);
    delegate_noop!(State: ignore WlBuffer);
    delegate_noop!(State: ignore WlSurface);
    delegate_noop!(State: ignore XdgToplevel);
    impl Dispatch<XdgWmBase, ()> for State {
        fn event(
            _: &mut Self,
            shell: &XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                shell.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, (WlSurface, WlBuffer)> for State {
        fn event(
            _: &mut Self,
            shell: &XdgSurface,
            event: xdg_surface::Event,
            (surface, pixel): &(WlSurface, WlBuffer),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                shell.ack_configure(serial);
                surface.attach(Some(pixel), 0, 0);
                surface.damage(0, 0, 1, 1);
                surface.commit();
            }
        }
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSeat, ()> for State {
        fn event(
            _: &mut Self,
            seat: &WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            queue: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(found),
            } = event
            {
                if found.contains(wl_seat::Capability::Keyboard) {
                    seat.get_keyboard(queue, seat.clone());
                }
                if found.contains(wl_seat::Capability::Pointer) {
                    seat.get_pointer(queue, seat.clone());
                }
            }
        }
    }
    impl Dispatch<WlKeyboard, WlSeat> for State {
        fn event(
            state: &mut Self,
            _: &WlKeyboard,
            event: wl_keyboard::Event,
            seat: &WlSeat,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_keyboard::Event::Key { serial, .. }
            | wl_keyboard::Event::Enter { serial, .. } = event
            {
                state.input = Some((serial, seat.clone()));
            }
        }
    }
    impl Dispatch<WlPointer, WlSeat> for State {
        fn event(
            state: &mut Self,
            _: &WlPointer,
            event: wl_pointer::Event,
            seat: &WlSeat,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Button { serial, .. } = event {
                state.input = Some((serial, seat.clone()));
            }
        }
    }
    impl Dispatch<XdgActivationTokenV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &XdgActivationTokenV1,
            event: xdg_activation_token_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_activation_token_v1::Event::Done { token } = event {
                state.token = Some(token);
            }
        }
    }

    pub struct Input {
        queue: EventQueue<State>,
        state: State,
        surface: WlSurface,
        activation: XdgActivationV1,
    }

    // SAFETY: every caller stops before the window and its connection close.
    fn connect(
        display: usize,
        surface: usize,
    ) -> Result<(WlSurface, GlobalList, EventQueue<State>)> {
        let (conn, surface) = unsafe {
            (
                Connection::from_backend(Backend::from_foreign_display(display as *mut _)),
                ObjectId::from_ptr(WlSurface::interface(), surface as *mut _)?,
            )
        };
        let surface = WlSurface::from_id(&conn, surface)?;
        let (globals, queue) = registry_queue_init(&conn)?;
        Ok((surface, globals, queue))
    }

    impl Input {
        pub fn new(display: usize, surface: usize) -> Result<Self> {
            let (surface, globals, mut queue) = connect(display, surface)?;
            let handle = queue.handle();
            let _: WlSeat = globals.bind(&handle, 1..=5, ())?;
            let activation = globals.bind(&handle, 1..=1, ())?;
            let mut state = State::default();
            queue.roundtrip(&mut state)?;
            Ok(Self {
                queue,
                state,
                surface,
                activation,
            })
        }

        // winit reads the socket for every queue. Take ours each frame.
        pub fn follow(&mut self) {
            let _ = self.queue.dispatch_pending(&mut self.state);
        }

        pub fn token(&mut self) -> Option<String> {
            self.follow();
            let request = self
                .activation
                .get_activation_token(&self.queue.handle(), ());
            if let Some((serial, seat)) = &self.state.input {
                request.set_serial(*serial, seat);
            }
            request.set_surface(&self.surface);
            request.set_app_id("tercet".into());
            request.commit();
            self.state.token = None;
            self.queue.roundtrip(&mut self.state).ok()?;
            request.destroy();
            self.state.token.take()
        }
    }

    // A terminal starts programs without permission to take focus. New
    // windows get it, so open a transparent pixel for a moment and pass
    // its focus on.
    pub fn borrow() -> Result<Option<String>> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let handle = queue.handle();
        let _: WlSeat = globals.bind(&handle, 1..=5, ())?;
        let compositor: WlCompositor = globals.bind(&handle, 1..=4, ())?;
        let memory: WlShm = globals.bind(&handle, 1..=1, ())?;
        let shell: XdgWmBase = globals.bind(&handle, 1..=1, ())?;
        let activation = globals.bind(&handle, 1..=1, ())?;
        let file = tempfile::tempfile()?;
        file.set_len(4)?;
        let pixel = memory
            .create_pool(file.as_fd(), 4, &handle, ())
            .create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, &handle, ());
        let surface = compositor.create_surface(&handle, ());
        let window = shell.get_xdg_surface(&surface, &handle, (surface.clone(), pixel));
        let top = window.get_toplevel(&handle, ());
        top.set_app_id("tercet".into());
        top.set_title("Tercet".into());
        surface.commit();
        let mut state = State::default();
        let since = Instant::now();
        while state.input.is_none() && since.elapsed() < Duration::from_millis(300) {
            queue.roundtrip(&mut state)?;
            std::thread::sleep(Duration::from_millis(3));
        }
        let mut input = Input {
            queue,
            state,
            surface,
            activation,
        };
        Ok(input.state.input.is_some().then(|| input.token()).flatten())
    }

    pub fn activate(display: usize, surface: usize, token: Option<&str>) -> Result<()> {
        let (surface, globals, mut queue) = connect(display, surface)?;
        let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ())?;
        // Without permission the desktop marks the window as needing attention.
        activation.activate(token.unwrap_or_default().to_owned(), &surface);
        activation.destroy();
        queue.roundtrip(&mut State::default())?;
        Ok(())
    }
}
