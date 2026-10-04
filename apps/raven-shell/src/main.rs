//! raven — the desktop shell: one app, one process.
//!
//! With no arguments it runs the whole shell: wayland surfaces (wallpaper
//! background, wallpaper picker), the wgpu renderers, and the control socket
//! (`$XDG_RUNTIME_DIR/raven.sock`) for external scripts. With arguments it is
//! the client: `raven wall set <path>`, `raven picker toggle`, `raven quit`.

mod picker;
mod wallpaper;

use std::path::PathBuf;
use std::time::Instant;

use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use picker::{Action, Picker};
use raven_core::geometry::Point;
use raven_gfx::DrawList;
use raven_ipc::{attach, bind, socket_path, Command, PickerAction, Response, Route};
use raven_services::WallpaperService;
use raven_ui::{Event as UiEvent, Key as UiKey, PointerButton as UiPointerButton, Theme, Ui};
use raven_wayland::input::{InputEvent, InputState, Key as WKey, PointerButton as WPointerButton};
use raven_wayland::panel::LayerOpts;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_compositor;
use smithay_client_toolkit::delegate_keyboard;
use smithay_client_toolkit::delegate_layer;
use smithay_client_toolkit::delegate_output;
use smithay_client_toolkit::delegate_pointer;
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::delegate_seat;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, QueueHandle};

use wallpaper::Wallpaper;

const USAGE: &str = "\
raven — the raven desktop shell

usage:
  raven                               run the shell
  raven wall set <path> [mode] [x y]   set wallpaper (effect 0..19, origin 0..1)
  raven wall next                      rotate wallpaper
  raven wall status                    show current wallpaper
  raven picker [open|close|toggle]     wallpaper picker panel
  raven quit                           stop the shell
";

struct Shell {
    exit: bool,
    conn: Connection,
    qh: QueueHandle<Shell>,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    service: WallpaperService,
    wallpaper: Wallpaper,
    theme: Theme,
    ui: Ui,
    input: InputState,
    pending: Vec<InputEvent>,
    picker: Option<Picker>,
    /// `picker open` received over IPC — created on the next tick, not in the
    /// route callback, so the client always gets an instant reply.
    want_picker: bool,
    last_tick: Instant,
}

fn main() {
    env_logger::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        run();
        return;
    }
    if args[0] == "help" || args[0] == "--help" {
        print!("{USAGE}");
        return;
    }

    let line = args.join(" ");
    match raven_ipc::send(&socket_path("raven.sock"), &line) {
        Ok(reply) => {
            print!("{reply}");
            if reply.starts_with("err") {
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("raven: {e} (is the shell running?)");
            std::process::exit(1);
        }
    }
}

fn run() {
    let mut event_loop: EventLoop<Shell> =
        EventLoop::try_new().expect("couldn't create event loop");
    let handle = event_loop.handle();

    let path = socket_path("raven.sock");
    let listener = match bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("raven: couldn't bind {}: {e}", path.display());
            std::process::exit(1);
        }
    };
    attach(&handle, listener, |shell, _id, line| route(shell, line))
        .expect("couldn't attach ipc server");
    log::info!("listening on {}", path.display());

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("raven: wayland: {e}");
            std::process::exit(1);
        }
    };
    let (globals, event_queue) = registry_queue_init(&conn).expect("wayland registry");
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr-layer-shell");
    let wallpaper = Wallpaper::create(&compositor, &layer_shell, &qh);
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .expect("wayland source");

    let registry_state = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);

    let service = WallpaperService::new().unwrap_or_else(|e| {
        log::warn!("wallpaper config: {e}, using defaults");
        WallpaperService::with_config(Default::default())
    });

    let mut shell = Shell {
        exit: false,
        conn,
        qh,
        registry_state,
        output_state,
        seat_state,
        compositor,
        layer_shell,
        keyboard: None,
        pointer: None,
        service,
        wallpaper,
        theme: Theme::dark(),
        ui: Ui::new(),
        input: InputState::new(),
        pending: Vec::new(),
        picker: None,
        want_picker: false,
        last_tick: Instant::now(),
    };

    while !shell.exit {
        if let Err(e) = event_loop.dispatch(None, &mut shell) {
            eprintln!("raven: loop error: {e}");
            break;
        }
        shell.tick();
    }

    let _ = std::fs::remove_file(socket_path("raven.sock"));
    log::info!("shell exiting");
}

fn route(shell: &mut Shell, line: &str) -> Route {
    match raven_ipc::parse(line) {
        Command::Quit => {
            shell.exit = true;
            Route::Respond("ok\n".into())
        }
        Command::Picker(action) => {
            shell.picker_action(action);
            Route::Respond("ok\n".into())
        }
        Command::WallSet { path, mode, origin } => {
            let resp = shell.wallpaper.apply(&mut shell.service, path, mode, origin);
            Route::Respond(resp.to_wire())
        }
        Command::WallNext => {
            let resp = shell.wallpaper.next(&mut shell.service);
            Route::Respond(resp.to_wire())
        }
        Command::WallStatus => Route::Respond(shell.wallpaper.status().to_wire()),
        Command::WallQuit => Route::Respond(
            "err: the wallpaper runs inside the shell now (use quit)\n".into(),
        ),
        Command::Subscribe(_) => {
            Route::Respond("err: everything runs in-process; no topics\n".into())
        }
        Command::Unparsed(raw) => Route::Respond(format!("err: unknown command ({raw})\n")),
    }
}

impl Shell {
    fn picker_action(&mut self, action: PickerAction) {
        let visible = self.picker.as_ref().is_some_and(|p| p.is_visible());
        match action {
            PickerAction::Open => self.want_picker = true,
            PickerAction::Close => {
                if visible {
                    if let Some(p) = self.picker.as_mut() {
                        p.request_close();
                    }
                }
            }
            PickerAction::Toggle => {
                if visible {
                    if let Some(p) = self.picker.as_mut() {
                        p.request_close();
                    }
                } else {
                    self.want_picker = true;
                }
            }
        }
    }

    fn open_picker(&mut self) {
        if self.picker.is_none() {
            let surface = self.compositor.create_surface(&self.qh);
            let mut opts = LayerOpts::fullscreen(Layer::Overlay, "raven-picker");
            opts.keyboard = KeyboardInteractivity::OnDemand;
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                surface,
                opts.layer,
                Some(opts.namespace),
                None,
            );
            opts.apply(&layer);
            layer.commit();
            match Picker::create(&self.conn, layer, &self.service) {
                Ok(p) => self.picker = Some(p),
                Err(e) => {
                    log::error!("picker init failed: {e}");
                    return;
                }
            }
        }
        if let Some(p) = self.picker.as_mut() {
            p.open();
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;

        // Build here, after the IPC route has already replied "ok".
        if self.want_picker {
            self.want_picker = false;
            self.open_picker();
        }

        let visible = self.picker.as_ref().is_some_and(|p| p.is_visible());
        if !visible {
            self.pending.clear();
            return;
        }

        self.ui.begin_frame();
        let pointer = self
            .input
            .pointer
            .map(|(x, y)| Point::new(x, y))
            .unwrap_or(Point::ZERO);
        let had_input = !self.pending.is_empty();
        for ev in self.pending.drain(..) {
            if let Some(e) = to_ui(ev, pointer) {
                self.ui.event(e);
            }
        }
        if had_input {
            if let Some(p) = self.picker.as_mut() {
                p.needs_redraw = true;
            }
        }

        let mut request_close = false;
        let mut apply: Option<PathBuf> = None;
        if let Some(p) = self.picker.as_mut() {
            match p.interact(&mut self.ui, &self.theme) {
                Action::None => {}
                Action::Close => request_close = true,
                Action::Apply(path) => apply = Some(path),
            }
        }
        if let Some(path) = apply {
            match self.wallpaper.apply(&mut self.service, path, None, None) {
                Response::Ok | Response::OkMsg(_) => {
                    log::info!("picker: wallpaper applied")
                }
                Response::Err(e) => log::error!("picker apply: {e}"),
            }
            request_close = true;
        }
        if request_close {
            if let Some(p) = self.picker.as_mut() {
                p.request_close();
            }
        }

        let Some(p) = self.picker.as_mut() else {
            return;
        };
        p.advance(dt);
        p.pump_thumbs(6.0);
        if (p.is_animating() || p.thumbs_pending()) && !p.frame_pending {
            p.frame_pending = true;
            let surface = p.layer.wl_surface().clone();
            p.layer.wl_surface().frame(&self.qh, surface);
            p.layer.commit();
        }
        if p.needs_redraw && p.configured {
            let mut list = DrawList::default();
            p.paint(&mut list, &self.theme);
            match p.draw(&list.cmds) {
                Ok(()) => p.needs_redraw = false,
                Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                    let (w, h) = p.size;
                    p.configure(w, h);
                }
                Err(wgpu::SurfaceError::OutOfMemory) => {
                    log::error!("gpu out of memory, exiting");
                    self.exit = true;
                }
                Err(_) => {}
            }
        }
    }
}

fn to_ui(e: InputEvent, pointer: Point) -> Option<UiEvent> {
    Some(match e {
        InputEvent::PointerMove { x, y } => UiEvent::PointerMove(Point::new(x, y)),
        InputEvent::PointerButton { button, pressed } => {
            let button = match button {
                WPointerButton::Left => UiPointerButton::Left,
                WPointerButton::Right => UiPointerButton::Right,
                WPointerButton::Middle => UiPointerButton::Middle,
                WPointerButton::Other => UiPointerButton::Middle,
            };
            if pressed {
                UiEvent::PointerDown(pointer, button)
            } else {
                UiEvent::PointerUp(pointer, button)
            }
        }
        InputEvent::Scroll { dy, .. } => UiEvent::Scroll(-dy),
        InputEvent::Key { key, pressed } => {
            let key = match key {
                WKey::Escape => UiKey::Escape,
                WKey::Enter => UiKey::Enter,
                WKey::Space => UiKey::Space,
                WKey::Tab => UiKey::Tab,
                WKey::Backspace => UiKey::Backspace,
                WKey::ArrowLeft => UiKey::ArrowLeft,
                WKey::ArrowRight => UiKey::ArrowRight,
                WKey::ArrowUp => UiKey::ArrowUp,
                WKey::ArrowDown => UiKey::ArrowDown,
                WKey::PageUp => UiKey::PageUp,
                WKey::PageDown => UiKey::PageDown,
                WKey::Home => UiKey::Home,
                WKey::End => UiKey::End,
                WKey::Char(c) => UiKey::Char(c),
            };
            if pressed {
                UiEvent::KeyDown(key)
            } else {
                UiEvent::KeyUp(key)
            }
        }
    })
}

impl CompositorHandler for Shell {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if self.wallpaper.wl_surface() == surface {
            if self.wallpaper.on_frame() {
                self.exit = true;
            }
        } else if let Some(p) = self.picker.as_mut() {
            if p.layer.wl_surface() == surface {
                p.on_frame();
            }
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl LayerShellHandler for Shell {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.wallpaper.wl_surface() == layer.wl_surface() {
            log::info!("wallpaper surface closed by compositor, exiting");
            self.exit = true;
        } else if let Some(p) = &self.picker {
            if p.layer.wl_surface() == layer.wl_surface() {
                log::info!("picker surface closed by compositor");
                self.picker = None;
            }
        }
    }

    fn configure(
        &mut self,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if self.wallpaper.wl_surface() == layer.wl_surface() {
            let (w, h) = configure.new_size;
            self.wallpaper.configure(conn, w, h, &mut self.service);
        } else if let Some(p) = self.picker.as_mut() {
            if p.layer.wl_surface() == layer.wl_surface() {
                p.configure(configure.new_size.0, configure.new_size.1);
            }
        }
    }
}

impl OutputHandler for Shell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl SeatHandler for Shell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl KeyboardHandler for Shell {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if let Some(e) = InputState::key_event(&event, true) {
            self.pending.push(e);
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if let Some(e) = InputState::key_event(&event, false) {
            self.pending.push(e);
        }
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _modifiers: Modifiers,
        _layout: u32,
    ) {
    }
}

impl PointerHandler for Shell {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let Some(p) = self.picker.as_ref() else {
            return;
        };
        if !p.is_visible() {
            return;
        }
        let mine: Vec<PointerEvent> = events
            .iter()
            .filter(|e| &e.surface == p.layer.wl_surface())
            .cloned()
            .collect();
        if mine.is_empty() {
            return;
        }
        let evs = self.input.pointer_events(&mine);
        self.pending.extend(evs);
    }
}

delegate_compositor!(Shell);
delegate_output!(Shell);
delegate_seat!(Shell);
delegate_keyboard!(Shell);
delegate_pointer!(Shell);
delegate_layer!(Shell);
delegate_registry!(Shell);

impl ProvidesRegistryState for Shell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
