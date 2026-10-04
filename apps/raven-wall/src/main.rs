//! raven-wall — the wallpaper daemon.
//!
//! Background layer surface + wgpu transition renderer, driven by one calloop
//! event loop that also pumps wayland and the shell socket (`sub wall`).
//! Frames are requested only while a transition is running: idle costs nothing.

use std::path::PathBuf;
use std::sync::Arc;

use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use raven_gfx::{GfxContext, Renderer};
use raven_ipc::{attach_client, socket_path, Command, Response};
use raven_services::WallpaperService;
use raven_wayland::panel::LayerOpts;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_compositor;
use smithay_client_toolkit::delegate_layer;
use smithay_client_toolkit::delegate_output;
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::wlr_layer::{
    Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_surface};
use wayland_client::{Connection, QueueHandle};

struct Wall {
    registry_state: RegistryState,
    output_state: OutputState,
    qh: QueueHandle<Wall>,

    layer: LayerSurface,
    exit: bool,
    width: u32,
    height: u32,
    configured: bool,
    frame_pending: bool,

    renderer: Option<Renderer>,
    service: WallpaperService,
    current: Option<PathBuf>,
    /// `wall set` that arrived before the first configure (GPU not ready yet).
    pending_apply: Option<(PathBuf, Option<u32>, Option<[f32; 2]>)>,
}

impl Wall {
    /// One frame: advance the transition, draw, schedule the next frame only
    /// while animating.
    fn draw(&mut self) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let animating = renderer.step();
        let mut oom = false;
        match renderer.draw_frame() {
            Ok(()) => {}
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                let (w, h) = renderer.size;
                renderer.resize(w, h);
            }
            Err(wgpu::SurfaceError::OutOfMemory) => oom = true,
            Err(_) => {}
        }
        if oom {
            log::error!("gpu out of memory, exiting");
            self.exit = true;
            return;
        }
        if animating {
            self.request_redraw();
        }
    }

    fn request_redraw(&mut self) {
        if !self.frame_pending {
            self.frame_pending = true;
            let surface = self.layer.wl_surface().clone();
            self.layer.wl_surface().frame(&self.qh, surface);
            self.layer.commit();
        }
    }

    /// Bring up the GPU now that we know the surface size.
    fn init_gpu(&mut self, conn: &Connection) {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, self.layer.wl_surface());
        let surface = match unsafe { GfxContext::create_surface(&instance, display, window) } {
            Ok(s) => s,
            Err(e) => {
                log::error!("surface: {e}");
                self.exit = true;
                return;
            }
        };
        let ctx = match GfxContext::init(instance, &surface, wgpu::PowerPreference::HighPerformance)
        {
            Ok(ctx) => ctx,
            Err(e) => {
                log::error!("gpu init: {e}");
                self.exit = true;
                return;
            }
        };

        // Pending command wins over whatever the config remembers.
        let (path, mode, origin) = match self.pending_apply.take() {
            Some(p) => p,
            None => (self.service.config().wallpaper.clone(), None, None),
        };
        let first = self.first_image(&path);
        let initial = first.as_ref().map(|(_, img)| img);

        let renderer = match Renderer::new(
            Arc::clone(&ctx),
            surface,
            (self.width, self.height),
            initial,
        ) {
            Ok(r) => r,
            Err(e) => {
                log::error!("renderer: {e}");
                self.exit = true;
                return;
            }
        };
        if let Some((used, _)) = first {
            if let Err(e) = self.service.set_current(used.clone()) {
                log::warn!("save config: {e}");
            }
            self.current = Some(used);
        }
        // The renderer starts static on `initial`; `mode`/`origin` only shape
        // the *next* transition, so a pre-configure `wall set` lands as the
        // starting image.
        let _ = (mode, origin);
        self.renderer = Some(renderer);
    }

    /// Decode `path`, else the first wallpaper in the provider directory.
    fn first_image(&self, path: &PathBuf) -> Option<(PathBuf, raven_decode::DecodedImage)> {
        if !path.as_os_str().is_empty() {
            if let Ok(img) = raven_decode::decode_path(path) {
                return Some((path.clone(), img));
            }
            log::warn!("couldn't decode {path:?}, falling back to first wallpaper");
        }
        let item = self.service.provider().list().into_iter().next()?;
        let img = raven_decode::decode_path(&item.path).ok()?;
        Some((item.path, img))
    }

    /// Apply a wallpaper: decode, transition, persist.
    fn apply(&mut self, path: PathBuf, mode: Option<u32>, origin: Option<[f32; 2]>) -> Response {
        if self.renderer.is_none() {
            self.pending_apply = Some((path, mode, origin));
            return Response::Ok;
        }
        let img = match raven_decode::decode_path(&path) {
            Ok(img) => img,
            Err(e) => return Response::Err(format!("decode {e}")),
        };
        let renderer = self.renderer.as_mut().expect("checked above");
        if let Err(e) = renderer.set_wallpaper(&img, mode, origin) {
            return Response::Err(e.to_string());
        }
        if let Err(e) = self.service.set_current(path.clone()) {
            log::warn!("save config: {e}");
        }
        self.current = Some(path);
        self.request_redraw();
        Response::Ok
    }

    fn next_wallpaper(&mut self) -> Response {
        if let Some(next) = self.service.next_interval() {
            return self.apply(next, None, None);
        }
        // No interval scheduler configured: plain round-robin over the folder.
        let items = self.service.provider().list();
        if items.is_empty() {
            return Response::Err("no wallpapers available".into());
        }
        let idx = self
            .current
            .as_ref()
            .and_then(|c| items.iter().position(|i| &i.path == c))
            .map(|i| (i + 1) % items.len())
            .unwrap_or(0);
        self.apply(items[idx].path.clone(), None, None)
    }
}

fn handle_command(wall: &mut Wall, line: &str) -> String {
    let response = match raven_ipc::parse(line) {
        Command::WallSet { path, mode, origin } => wall.apply(path, mode, origin),
        Command::WallNext => wall.next_wallpaper(),
        Command::WallStatus => Response::OkMsg(
            wall.current
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".into()),
        ),
        Command::WallQuit => {
            wall.exit = true;
            Response::Ok
        }
        other => Response::Err(format!("wall: unexpected command ({other:?})")),
    };
    response.to_wire()
}

fn main() {
    env_logger::init();

    let mut event_loop: EventLoop<Wall> = match EventLoop::try_new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("raven-wall: event loop: {e}");
            std::process::exit(1);
        }
    };
    let handle = event_loop.handle();

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("raven-wall: wayland: {e}");
            std::process::exit(1);
        }
    };
    let (globals, event_queue) = registry_queue_init(&conn).expect("wayland registry");
    let qh = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr-layer-shell");

    let surface = compositor.create_surface(&qh);
    let opts = LayerOpts::fullscreen(Layer::Background, "raven-wallpaper");
    let layer = layer_shell.create_layer_surface(&qh, surface, opts.layer, Some(opts.namespace), None);
    opts.apply(&layer);
    layer.commit();

    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .expect("wayland source");

    let service = WallpaperService::new().unwrap_or_else(|e| {
        log::warn!("wallpaper config: {e}, using defaults");
        WallpaperService::with_config(Default::default())
    });

    let mut wall = Wall {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        qh: qh.clone(),
        layer,
        exit: false,
        width: 0,
        height: 0,
        configured: false,
        frame_pending: false,
        renderer: None,
        service,
        current: None,
        pending_apply: None,
    };

    attach_client(
        &handle,
        socket_path("raven.sock"),
        "wall".into(),
        |wall: &mut Wall, line| Some(handle_command(wall, line)),
    )
    .expect("ipc attach");

    while !wall.exit {
        if let Err(e) = event_loop.dispatch(None, &mut wall) {
            eprintln!("raven-wall: loop error: {e}");
            break;
        }
    }
    log::info!("raven-wall exiting");
}

impl CompositorHandler for Wall {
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
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        self.frame_pending = false;
        self.draw();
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

impl LayerShellHandler for Wall {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let (w, h) = if configure.new_size.0 == 0 || configure.new_size.1 == 0 {
            (self.width.max(1920), self.height.max(1080))
        } else {
            configure.new_size
        };
        self.width = w;
        self.height = h;

        if !self.configured {
            self.configured = true;
            self.init_gpu(conn);
            if !self.exit {
                self.draw();
            }
        } else if let Some(renderer) = self.renderer.as_mut() {
            renderer.resize(w, h);
            self.draw();
        }
    }
}

impl OutputHandler for Wall {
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

delegate_compositor!(Wall);
delegate_output!(Wall);
delegate_layer!(Wall);
delegate_registry!(Wall);

impl ProvidesRegistryState for Wall {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}
