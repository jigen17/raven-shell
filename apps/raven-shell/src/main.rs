//! raven-shell — the shell host.
//!
//! One calloop loop runs everything: the shell-wide unix socket
//! (`$XDG_RUNTIME_DIR/raven.sock`), the wayland connection, and the wallpaper
//! picker panel (overlay layer surface, wgpu-rendered thumbnails).

mod picker;

use std::path::PathBuf;
use std::time::Instant;

use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use picker::{Action, Picker};
use raven_core::geometry::Point;
use raven_gfx::DrawList;
use raven_ipc::{attach, bind, socket_path, Command, IpcHandle, PickerAction, Route};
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

struct Shell {
    exit: bool,
    ipc: IpcHandle,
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
    theme: Theme,
    ui: Ui,
    input: InputState,
    pending: Vec<InputEvent>,
    picker: Option<Picker>,
    last_tick: Instant,
}

fn main() {
    env_logger::init();

    let mut event_loop: EventLoop<Shell> =
        EventLoop::try_new().expect("couldn't create event loop");
    let handle = event_loop.handle();

    let path = socket_path("raven.sock");
    let listener = match bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("raven-shell: couldn't bind {}: {e}", path.display());
            std::process::exit(1);
        }
    };
    let ipc = attach(&handle, listener, |shell, _id, line| route(shell, line))
        .expect("couldn't attach ipc server");
    log::info!("listening on {}", path.display());

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("raven-shell: wayland: {e}");
            std::process::exit(1);
        }
    };
    let (globals, event_queue) = registry_queue_init(&conn).expect("wayland registry");
    let qh = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr-layer-shell");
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
        ipc,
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
        theme: Theme::dark(),
        ui: Ui::new(),
        input: InputState::new(),
        pending: Vec::new(),
        picker: None,
        last_tick: Instant::now(),
    };

    while !shell.exit {
        if let Err(e) = event_loop.dispatch(None, &mut shell) {
            eprintln!("raven-shell: loop error: {e}");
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
        Command::WallSet { .. }
        | Command::WallNext
        | Command::WallStatus
        | Command::WallQuit => Route::Forward {
            topic: "wall".into(),
            line: line.to_string(),
        },
        Command::Subscribe(_) => {
            Route::Respond("err: malformed sub (usage: sub <topic>)\n".into())
        }
        Command::Unparsed(raw) => Route::Respond(format!("err: unknown command ({raw})\n")),
    }
}

impl Shell {
    fn picker_action(&mut self, action: PickerAction) {
        let visible = self.picker.as_ref().is_some_and(|p| p.is_visible());
        match action {
            PickerAction::Open => self.open_picker(),
            PickerAction::Close => {
                if let Some(p) = self.picker.as_mut() {
                    p.request_close();
                }
            }
            PickerAction::Toggle => {
                if visible {
                    if let Some(p) = self.picker.as_mut() {
                        p.request_close();
                    }
                } else {
                    self.open_picker();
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
        for ev in self.pending.drain(..) {
            if let Some(e) = to_ui(ev, pointer) {
                self.ui.event(e);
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
            log::info!("picker: apply {}", path.display());
            self.ipc
                .topic("wall", format!("wall set {}", path.display()));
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
        if p.is_animating() && !p.frame_pending {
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
        if let Some(p) = self.picker.as_mut() {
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
        if let Some(p) = &self.picker {
            if p.layer.wl_surface() == layer.wl_surface() {
                log::info!("picker surface closed by compositor");
                self.picker = None;
            }
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(p) = self.picker.as_mut() {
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
