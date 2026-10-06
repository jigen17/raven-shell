//! raven — the desktop shell: one app, one process.
//!
//! With no arguments it runs the whole shell: wayland surfaces (wallpaper
//! background, wallpaper picker), the wgpu renderers, and the control socket
//! (`$XDG_RUNTIME_DIR/raven.sock`) for external scripts. With arguments it is
//! the client: `raven wall set <path>`, `raven picker toggle`, `raven quit`.

mod jobs;
mod media;
mod picker;
mod wallpaper;
mod watchdog;

use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use calloop::channel::{channel, Event};
use calloop::generic::{Generic, NoIoDrop};
use calloop::EventLoop;
use calloop::{Interest, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use jobs::{Done, Job, Workers};
use media::{Action as MediaAction, MediaPanel};
use picker::{Action, Picker};
use raven_config::{Config, ConfigWatch};
use raven_core::geometry::Point;
use raven_gfx::DrawList;
use raven_ipc::{attach, bind, socket_path, Command, PickerAction, Route};
use raven_services::dbus::mpris::{self, PlayerInfo};
use raven_services::{WallpaperConfig, WallpaperService};
use raven_ui::{Event as UiEvent, Key as UiKey, PointerButton as UiPointerButton, Style, Theme, Ui};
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
  raven media [open|close|toggle]      now-playing popup
  raven quit                           stop the shell
 ";

/// Everything that arrives off the main paths and funnels into the shell
/// through one calloop channel — config reloads now, services later.
enum AppEvent {
    Config(Config),
}

/// The configured `style` preset with the user's `[theme]` overrides
/// applied on top; an unknown style warns and falls back to the default.
fn theme_from(config: &Config) -> Theme {
    let mut t = match config.style.as_deref() {
        Some(name) => match Style::parse(name) {
            Some(Style::Material) => Theme::material(),
            Some(Style::Nothing) => Theme::nothing(),
            Some(Style::OneUi) => Theme::oneui(),
            Some(Style::Default) => Theme::dark(),
            None => {
                log::warn!("unknown style {name:?} (default|material|nothing|oneui)");
                Theme::dark()
            }
        },
        None => Theme::dark(),
    };
    let patch = &config.theme;
    if let Some(v) = patch.background {
        t.background = v;
    }
    if let Some(v) = patch.surface {
        t.surface = v;
    }
    if let Some(v) = patch.surface_hover {
        t.surface_hover = v;
    }
    if let Some(v) = patch.surface_active {
        t.surface_active = v;
    }
    if let Some(v) = patch.accent {
        t.accent = v;
    }
    if let Some(v) = patch.text {
        t.text = v;
    }
    if let Some(v) = patch.text_dim {
        t.text_dim = v;
    }
    if let Some(v) = patch.border {
        t.border = v;
    }
    if let Some(v) = patch.shadow_color {
        t.shadow_color = v;
    }
    if let Some(v) = patch.radius {
        t.radius = v;
    }
    if let Some(v) = patch.radius_small {
        t.radius_small = v;
    }
    if let Some(v) = patch.gap {
        t.gap = v;
    }
    if let Some(v) = patch.padding {
        t.padding = v;
    }
    if let Some(v) = patch.shadow_blur {
        t.shadow_blur = v;
    }
    if let Some(v) = patch.shadow_lift {
        t.shadow_lift = v;
    }
    if let Some(v) = patch.font_size {
        t.font_size = v;
    }
    if let Some(v) = patch.font_size_small {
        t.font_size_small = v;
    }
    t
}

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
    /// The now-playing popup, created on `media open` like the picker.
    media: Option<MediaPanel>,
    /// `media open` received over IPC — created on the next tick.
    want_media: bool,
    /// Last MPRIS poll; the position ticks every second while a track
    /// plays, which is exactly when the card should redraw.
    media_state: Option<PlayerInfo>,
    media_polled: Instant,
    /// Set on open and after transport keys: poll again next tick.
    media_force_poll: bool,
    /// Art bookkeeping: hash of the url we want (0 = none), the decoded
    /// image for it (kept across panel recreations), the key currently on
    /// the workers, and the key of the last failed fetch (never retried
    /// until the track changes).
    media_art_key: u64,
    media_art: Option<(u64, raven_decode::DecodedImage)>,
    media_art_loading: Option<u64>,
    media_art_failed: Option<u64>,
    /// Identity of the current track (bus + title + album): art survives
    /// Firefox clearing and re-fetching `artUrl` on every metadata refresh
    /// and is only dropped when the track itself actually moves on.
    media_track: u64,
    /// Decode workers: results come back through the wake socket source.
    workers: Workers,
    /// Ordering for wallpaper jobs: only results newer than
    /// `wall_applied_seq` are applied (rapid `wall set` can finish out of order).
    wall_seq: u64,
    wall_applied_seq: u64,
    /// Picker instance counter; thumbnail results from older instances drop.
    picker_gen: u32,
    /// Logical size of the output our surfaces are on (learned from
    /// `surface_enter`) — the fallback when a configure says 0×0.
    output_size: (u32, u32),
    last_tick: Instant,
    /// mtime of `wallpaper.json` — when it moves, the config is reloaded so
    /// hand edits (e.g. `animation: "Random"`) apply live instead of being
    /// silently overwritten by the next save.
    wall_cfg_mtime: Option<SystemTime>,
    /// The last loaded `config.toml`; replaced on every hot reload.
    config: Config,
    /// notify watcher for `config.toml` — kept alive here, never polled.
    _config_watch: Option<ConfigWatch>,
    /// Startup thumbnail bake queue: paths not yet in the on-disk cache,
    /// drained in the background so the picker opens warm (skwd bakes its
    /// thumbs offline; we bake them while the shell idles).
    warmup: VecDeque<PathBuf>,
    /// Warmup decodes on workers right now — shares the thumb budget.
    warmup_in_flight: usize,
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

    // Workers decode off-thread and ping this socketpair; the loop wakes,
    // drains results and applies them between wayland events.
    let (workers, wake_r) = Workers::new();
    handle
        .insert_source(
            Generic::new(wake_r, Interest::READ, Mode::Level),
            |_, wake: &mut NoIoDrop<std::os::unix::net::UnixStream>, shell: &mut Shell| {
                let mut buf = [0u8; 256];
                while let Ok(n) = wake.as_ref().read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                }
                shell.on_jobs();
                Ok(PostAction::Continue)
            },
        )
        .expect("job wake source");

    let config_path = raven_config::path();
    let config = raven_config::load(&config_path).unwrap_or_else(|e| {
        log::warn!("config: {e}");
        Config::default()
    });
    let (app_tx, app_rx) = channel::<AppEvent>();
    let config_watch = match raven_config::watch(&config_path, move |cfg| {
        let _ = app_tx.send(AppEvent::Config(cfg));
    }) {
        Ok(w) => {
            log::info!("config watching {}", config_path.display());
            handle
                .insert_source(app_rx, |ev, _, shell: &mut Shell| {
                    if let Event::Msg(AppEvent::Config(cfg)) = ev {
                        shell.apply_config(cfg);
                    }
                })
                .expect("app event source");
            Some(w)
        }
        Err(e) => {
            log::warn!("config watch: {e}");
            None
        }
    };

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
    let warmup: VecDeque<PathBuf> = service
        .provider()
        .list()
        .into_iter()
        .map(|i| i.path)
        .filter(|p| !raven_decode::is_cached(p, jobs::THUMB_MAX))
        .collect();
    if !warmup.is_empty() {
        log::info!("thumbnail bake: {} not cached yet", warmup.len());
    }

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
        theme: theme_from(&config),
        ui: Ui::new(),
        input: InputState::new(),
        pending: Vec::new(),
        picker: None,
        want_picker: false,
        media: None,
        want_media: false,
        media_state: None,
        media_polled: Instant::now(),
        media_force_poll: false,
        media_art_key: 0,
        media_art: None,
        media_art_loading: None,
        media_art_failed: None,
        media_track: 0,
        workers,
        wall_seq: 0,
        wall_applied_seq: 0,
        picker_gen: 0,
        output_size: (0, 0),
        last_tick: Instant::now(),
        wall_cfg_mtime: None,
        config,
        _config_watch: config_watch,
        warmup,
        warmup_in_flight: 0,
    };

    watchdog::spawn();

    while !shell.exit {
        if let Err(e) =
            event_loop.dispatch(Some(Duration::from_millis(500)), &mut shell)
        {
            eprintln!("raven: loop error: {e}");
            break;
        }
        shell.tick();
        watchdog::beat();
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
        Command::Media(action) => {
            shell.media_action(action);
            Route::Respond("ok\n".into())
        }
        Command::WallSet { path, mode, origin } => {
            if !path.is_file() {
                return Route::Respond(format!("err: no such file {}\n", path.display()));
            }
            shell.submit_wallpaper(path, mode, origin);
            Route::Respond("ok\n".into())
        }
        Command::WallNext => match shell.wallpaper.next_path(&mut shell.service) {
            Some(path) => {
                shell.submit_wallpaper(path, None, None);
                Route::Respond("ok\n".into())
            }
            None => Route::Respond("err: no wallpapers available\n".into()),
        },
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
    /// Queue a wallpaper decode on a worker; `on_jobs` applies the result.
    fn submit_wallpaper(&mut self, path: PathBuf, mode: Option<u32>, origin: Option<[f32; 2]>) {
        self.wall_seq += 1;
        self.workers.submit(Job::Wallpaper {
            seq: self.wall_seq,
            path,
            mode,
            origin,
        });
    }

    /// Apply finished jobs (called from the wake source).
    fn on_jobs(&mut self) {
        for done in self.workers.drain() {
            match done {
                Done::Wallpaper {
                    seq,
                    path,
                    mode,
                    origin,
                    result,
                } => {
                    if seq <= self.wall_applied_seq {
                        continue;
                    }
                    self.wall_applied_seq = seq;
                    match result {
                        Ok(img) => {
                            let resp =
                                self.wallpaper
                                    .apply_decoded(&mut self.service, path, img, mode, origin);
                            if let raven_ipc::Response::Err(e) = resp {
                                log::error!("wallpaper apply: {e}");
                            }
                        }
                        Err(e) => log::error!("wallpaper decode: {e}"),
                    }
                }
                Done::Thumbnail { gen, idx, result } => {
                    if gen != self.picker_gen {
                        continue;
                    }
                    if let Some(p) = self.picker.as_mut() {
                        p.on_thumb(idx, result);
                    }
                }
                Done::Warmup => {
                    self.warmup_in_flight = self.warmup_in_flight.saturating_sub(1);
                }
                Done::Art { key, result } => {
                    if Some(key) != self.media_art_loading {
                        continue; // a newer fetch or a track switch owns it
                    }
                    self.media_art_loading = None;
                    match result {
                        Ok(img) => {
                            if let Some(m) = self.media.as_mut() {
                                m.sync_art(key, &img);
                            }
                            self.media_art = Some((key, img));
                        }
                        Err(e) => {
                            self.media_art_failed = Some(key);
                            log::warn!("media art fetch: {e}");
                        }
                    }
                }
            }
        }
    }

    /// Record the logical size of the output our surfaces are on, used as the
    /// size fallback when a layer configure reports 0×0.
    fn note_output(&mut self, output: &wl_output::WlOutput) {
        let Some(info) = self.output_state.info(output) else {
            return;
        };
        let size = info.logical_size.or_else(|| {
            let s = info.scale_factor.max(1);
            info.modes
                .iter()
                .find(|m| m.current)
                .map(|m| (m.dimensions.0 / s, m.dimensions.1 / s))
        });
        if let Some((w, h)) = size {
            if w > 0 && h > 0 {
                log::info!("output {w}x{h} logical");
                self.output_size = (w as u32, h as u32);
            }
        }
    }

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

    /// Apply a reloaded `config.toml`: rebuild the theme, refresh an open
    /// picker (font size and redraw); colors flow through `paint`'s argument.
    fn apply_config(&mut self, cfg: Config) {
        log::info!("config reloaded");
        self.config = cfg;
        self.theme = theme_from(&self.config);
        if let Some(p) = self.picker.as_mut() {
            p.apply_theme(&self.theme);
        }
        if let Some(m) = self.media.as_mut() {
            m.apply_theme(&self.theme);
        }
    }

    fn media_action(&mut self, action: PickerAction) {
        let visible = self.media.as_ref().is_some_and(|m| m.is_visible());
        match action {
            PickerAction::Open => self.queue_media(),
            PickerAction::Close => {
                if visible {
                    if let Some(m) = self.media.as_mut() {
                        m.request_close();
                    }
                }
            }
            PickerAction::Toggle => {
                if visible {
                    if let Some(m) = self.media.as_mut() {
                        m.request_close();
                    }
                } else {
                    self.queue_media();
                }
            }
        }
    }

    /// Queue an open for the next tick, with a fresh player poll first.
    fn queue_media(&mut self) {
        self.media_force_poll = true;
        self.want_media = true;
    }

    fn open_media(&mut self) {
        if self.media.is_none() {
            let surface = self.compositor.create_surface(&self.qh);
            let mut opts = LayerOpts::popup(Layer::Overlay, "raven-media", media::CARD);
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                surface,
                opts.layer,
                Some(opts.namespace.as_str()),
                None,
            );
            opts.apply(&layer);
            layer.commit();
            match MediaPanel::create(&self.conn, layer) {
                Ok(m) => self.media = Some(m),
                Err(e) => {
                    log::error!("media init failed: {e}");
                    eprintln!("raven: media init failed: {e}");
                    return;
                }
            }
            if let Some(m) = self.media.as_mut() {
                m.apply_theme(&self.theme);
                // expect the cover we actually hold, even if artUrl flapped
                // to empty between the last poll and this open
                let want = self.media_art.as_ref().map_or(self.media_art_key, |(k, _)| *k);
                m.expect_art(want);
                if let Some((key, img)) = &self.media_art {
                    m.sync_art(*key, img);
                }
            }
        }
        // one overlay owns the keyboard at a time
        if let Some(p) = self.picker.as_mut() {
            p.request_close();
        }
        if let Some(m) = self.media.as_mut() {
            m.open();
        }
        self.bootstrap_media();
    }

    /// Present one frame right after open/configure — same reason as
    /// `bootstrap_picker`: the surface needs a buffer before the compositor
    /// sends frame callbacks, and a fresh swapchain's first acquire can't
    /// block.
    fn bootstrap_media(&mut self) {
        let Some(m) = self.media.as_mut() else {
            return;
        };
        if !m.configured || !m.is_visible() {
            return;
        }
        let mut list = DrawList::default();
        m.paint(&mut list, &self.theme, self.media_state.as_ref());
        let t = Instant::now();
        watchdog::draw(3);
        let mut result = m.draw(&list.cmds);
        if matches!(
            result,
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated)
        ) {
            let (w, h) = m.size;
            log::warn!("media bootstrap surface lost/outdated at {w}x{h}");
            m.configure(w, h, true);
            if m.configured {
                m.paint(&mut list, &self.theme, self.media_state.as_ref());
                result = m.draw(&list.cmds);
            }
        }
        match result {
            Ok(()) => m.needs_redraw = false,
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                self.exit = true;
            }
            Err(e) => log::warn!("media bootstrap draw: {e}"),
        }
        watchdog::draw(0);
        let took = t.elapsed();
        if took > Duration::from_millis(300) {
            log::warn!("media bootstrap draw took {took:?}");
        }
    }

    /// Refresh the now-playing state once a second (or immediately when
    /// forced). Runs every tick, hidden or not, so opening the card always
    /// lands on a warm state.
    fn poll_media(&mut self) {
        if !self.media_force_poll && self.media_polled.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.media_force_poll = false;
        self.media_polled = Instant::now();
        let next = match mpris::snapshot() {
            Ok(s) => s,
            Err(e) => {
                // a stalled player or a bus hiccup must not empty the card
                log::warn!("mpris poll: {e} — keeping last state");
                return;
            }
        };
        if next == self.media_state {
            return;
        }
        let meaningful = match (&next, &self.media_state) {
            (Some(a), Some(b)) => a.bus_name != b.bus_name || a.status != b.status || a.title != b.title,
            _ => true,
        };
        if meaningful {
            log::info!(
                "mpris: {}",
                next.as_ref().map_or_else(
                    || "no player".to_string(),
                    |p| {
                        let art = short(&p.art_url, 90);
                        format!("{} — {} ({}) art={}", p.identity, p.title, p.status, art)
                    }
                )
            );
        }
        self.media_state = next;
        if let Some(m) = self.media.as_mut() {
            m.needs_redraw = true;
        }
        self.sync_art_request();
    }

    /// Point the panel at the current track's art. Track identity (bus +
    /// title + album) gates the clears: a cover is dropped only when the
    /// track itself moves on, so Firefox blanking `artUrl` on every
    /// metadata refresh leaves the cover standing. Fetches stay keyed by
    /// url, so the same cover never loads twice.
    fn sync_art_request(&mut self) {
        let (track, key) = match &self.media_state {
            Some(p) => {
                let key = if p.art_url.is_empty() {
                    0
                } else {
                    hash64(&p.art_url)
                };
                let track = hash64(&format!("{}\u{0}{}\u{0}{}", p.bus_name, p.title, p.album));
                (track, key)
            }
            None => (0, 0),
        };
        let track_changed = track != self.media_track;
        self.media_track = track;
        if track_changed {
            // the old track's cover, failure mark and in-flight fetch all
            // go — unless they are exactly what this new track wants
            if self.media_art.as_ref().is_some_and(|(k, _)| *k != key) {
                self.media_art = None;
            }
            if self.media_art_failed.is_some_and(|f| f != key) {
                self.media_art_failed = None;
            }
            if self.media_art_loading.is_some_and(|l| l != key) {
                self.media_art_loading = None;
            }
        }
        // art url empty on an otherwise unchanged track (the flap): keep
        // showing what we have instead of wiping the card every refresh
        if track_changed || key != 0 {
            if let Some(m) = self.media.as_mut() {
                m.expect_art(key);
            }
        }
        self.media_art_key = key;
        if key == 0
            || self.media_art_loading == Some(key)
            || self.media_art_failed == Some(key)
            || self.media_art.as_ref().is_some_and(|(k, _)| *k == key)
        {
            return;
        }
        let Some(url) = self.media_state.as_ref().map(|p| p.art_url.clone()) else {
            return;
        };
        self.media_art_loading = Some(key);
        self.workers.submit(Job::Art { key, url });
    }

    /// Execute one transport key press from the card, then refresh state
    /// so the answer (status, position) shows up on the very next tick.
    fn run_media_action(&mut self, action: MediaAction) {
        match action {
            MediaAction::None => return,
            MediaAction::Close => {
                if let Some(m) = self.media.as_mut() {
                    m.request_close();
                }
                return;
            }
            MediaAction::Toggle | MediaAction::Next | MediaAction::Previous => {}
        }
        let Some(state) = self.media_state.clone() else {
            return;
        };
        let call: fn(&str) -> Result<(), String> = match action {
            MediaAction::Toggle => {
                if !state.can_pause {
                    return;
                }
                mpris::play_pause
            }
            MediaAction::Next => {
                if !state.can_next {
                    return;
                }
                mpris::next_track
            }
            MediaAction::Previous => {
                if !state.can_prev {
                    return;
                }
                mpris::previous_track
            }
            _ => return,
        };
        if let Err(e) = call(&state.bus_name) {
            log::warn!("media control: {e}");
        }
        self.media_force_poll = true;
    }

    fn open_picker(&mut self) {
        if self.picker.is_none() {
            let surface = self.compositor.create_surface(&self.qh);
            let mut opts = LayerOpts::fullscreen(Layer::Overlay, "raven-picker");
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                surface,
                opts.layer,
                Some(opts.namespace.as_str()),
                None,
            );
            opts.apply(&layer);
            layer.commit();
            self.picker_gen += 1;
            let gen = self.picker_gen;
            match Picker::create(&self.conn, layer, &self.service) {
                Ok(mut p) => {
                    p.gen = gen;
                    p.apply_theme(&self.theme);
                    self.picker = Some(p);
                }
                Err(e) => {
                    log::error!("picker init failed: {e}");
                    eprintln!("raven: picker init failed: {e}");
                    return;
                }
            }
        }
        if let Some(p) = self.picker.as_mut() {
            p.open(&mut self.ui);
        }
        self.bootstrap_picker();
    }

    /// Present one frame right after open/configure: the surface needs a
    /// buffer before the compositor sends frame callbacks, and a fresh
    /// swapchain's first acquire can't block.
    fn bootstrap_picker(&mut self) {
        let Some(p) = self.picker.as_mut() else {
            return;
        };
        if !p.configured || !p.is_visible() {
            return;
        }
        let mut list = DrawList::default();
        p.paint(&mut list, &self.theme);
        let t = Instant::now();
        watchdog::draw(2);
        let mut result = p.draw(&list.cmds);
        if matches!(
            result,
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated)
        ) {
            let (w, h) = p.size;
            let fallback = self.output_size;
            log::warn!("picker bootstrap surface lost/outdated at {w}x{h}");
            p.configure(w, h, fallback, true);
            if p.configured {
                p.paint(&mut list, &self.theme);
                result = p.draw(&list.cmds);
            }
        }
        match result {
            Ok(()) => p.needs_redraw = false,
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                self.exit = true;
            }
            Err(e) => log::warn!("picker bootstrap draw: {e}"),
        }
        watchdog::draw(0);
        let took = t.elapsed();
        if took > Duration::from_millis(300) {
            log::warn!("picker bootstrap draw took {took:?}");
        }
    }

    /// Reload the wallpaper config when the file changes on disk, so manual
    /// edits take effect immediately instead of being stomped by the next save.
    fn watch_wallpaper_config(&mut self) {
        let mtime = std::fs::metadata(WallpaperConfig::config_path())
            .and_then(|m| m.modified())
            .ok();
        let Some(mtime) = mtime else {
            self.wall_cfg_mtime = None;
            return;
        };
        let Some(previous) = self.wall_cfg_mtime else {
            self.wall_cfg_mtime = Some(mtime);
            return;
        };
        self.wall_cfg_mtime = Some(mtime);
        if mtime <= previous {
            return;
        }
        match self.service.reload() {
            Ok(true) => log::info!("wallpaper config reloaded"),
            Ok(false) => {}
            Err(e) => log::warn!("wallpaper config reload: {e}"),
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.1);
        self.last_tick = now;

        self.watch_wallpaper_config();

        // Wallpaper draws only from frame callbacks (tick just paces them).
        self.wallpaper.tick();

        // Build here, after the IPC route has already replied "ok".
        if self.want_picker {
            self.want_picker = false;
            self.open_picker();
        }
        self.poll_media();
        if self.want_media {
            self.want_media = false;
            self.open_media();
        }

        // Top up thumbnail decodes on the workers (visible-first, a few in
        // flight; results land through the wake socket). This runs before the
        // visibility guard: the startup bake and the post-close backfill both
        // flow while the picker is hidden. The bake shares the budget but
        // always yields to the picker's own queue.
        let mut thumb_jobs: Vec<(usize, PathBuf)> = Vec::new();
        let mut warmup_jobs: Vec<PathBuf> = Vec::new();
        let mut remaining = 4usize.saturating_sub(self.warmup_in_flight);
        if let Some(p) = self.picker.as_mut() {
            while self.warmup_in_flight + p.loading_count() < 4 {
                match p.take_pending_thumb() {
                    Some(t) => thumb_jobs.push(t),
                    None => break,
                }
            }
            remaining = 4usize.saturating_sub(self.warmup_in_flight + p.loading_count());
        }
        while warmup_jobs.len() < remaining {
            match self.warmup.pop_front() {
                Some(path) => warmup_jobs.push(path),
                None => break,
            }
        }
        self.warmup_in_flight += warmup_jobs.len();
        let gen = self.picker_gen;
        for (idx, path) in thumb_jobs {
            self.workers.submit(Job::Thumbnail { gen, idx, path });
        }
        for path in warmup_jobs {
            self.workers.submit(Job::Warmup { path });
        }

        let picker_visible = self.picker.as_ref().is_some_and(|p| p.is_visible());
        let media_visible = self.media.as_ref().is_some_and(|m| m.is_visible());
        if !picker_visible && !media_visible {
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
            if let Some(m) = self.media.as_mut() {
                m.needs_redraw = true;
            }
        }

        // The visible overlay owns the keys; opening one closes the other,
        // so only one can be mid-animation at any moment.
        let mut media_action: Option<MediaAction> = None;
        let mut request_close = false;
        let mut apply: Option<PathBuf> = None;
        if media_visible {
            if let Some(m) = self.media.as_mut() {
                media_action = match m.interact(&mut self.ui) {
                    MediaAction::None => None,
                    a => Some(a),
                };
            }
        } else if let Some(p) = self.picker.as_mut() {
            match p.interact(&mut self.ui) {
                Action::None => {}
                Action::Close => request_close = true,
                Action::Apply(path) => apply = Some(path),
            }
        }
        if let Some(path) = apply {
            self.submit_wallpaper(path, None, None);
            request_close = true;
        }
        if request_close {
            if let Some(p) = self.picker.as_mut() {
                p.request_close();
            }
        }
        if let Some(action) = media_action {
            self.run_media_action(action);
        }

        if let Some(p) = self.picker.as_mut() {
            p.advance(dt);
            if !p.configured && p.is_visible() && p.size.0 > 0 {
                let (w, h) = p.size;
                let fallback = self.output_size;
                p.configure(w, h, fallback, true);
            }
            if (p.needs_redraw || p.is_animating()) && p.configured && !p.frame_pending {
                p.frame_pending = true;
                let surface = p.layer.wl_surface().clone();
                p.layer.wl_surface().frame(&self.qh, surface);
                p.layer.commit();
            }
        }
        if let Some(m) = self.media.as_mut() {
            m.advance(dt);
            if !m.configured && m.is_visible() && m.size.0 > 0 {
                let (w, h) = m.size;
                m.configure(w, h, true);
            }
            if (m.needs_redraw || m.is_animating()) && m.configured && !m.frame_pending {
                m.frame_pending = true;
                let surface = m.layer.wl_surface().clone();
                m.layer.wl_surface().frame(&self.qh, surface);
                m.layer.commit();
            }
        }
    }
}

/// Stable id for an art url: the same cover maps to the same key across
/// polls, panel recreations and worker results.
fn hash64(s: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// One-line log truncation by chars, keeping multi-byte text intact.
fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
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
        } else if self
            .picker
            .as_ref()
            .is_some_and(|p| p.layer.wl_surface() == surface)
        {
            if let Some(p) = self.picker.as_mut() {
                p.on_frame();
                if p.is_visible() && p.needs_redraw && p.configured {
                    let mut list = DrawList::default();
                    p.paint(&mut list, &self.theme);
                    let t = Instant::now();
                    watchdog::draw(2);
                    match p.draw(&list.cmds) {
                        Ok(()) => p.needs_redraw = false,
                        Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                            let (w, h) = p.size;
                            let fallback = self.output_size;
                            log::warn!("picker surface lost/outdated at {w}x{h}");
                            p.configure(w, h, fallback, true);
                        }
                        Err(wgpu::SurfaceError::OutOfMemory) => {
                            log::error!("gpu out of memory, exiting");
                            self.exit = true;
                        }
                        Err(wgpu::SurfaceError::Timeout) => {}
                    }
                    watchdog::draw(0);
                    let took = t.elapsed();
                    if took > Duration::from_millis(300) {
                        log::warn!("picker draw took {took:?}");
                    }
                }
            }
        } else if self
            .media
            .as_ref()
            .is_some_and(|m| m.layer.wl_surface() == surface)
        {
            if let Some(m) = self.media.as_mut() {
                m.on_frame();
                if m.is_visible() && m.needs_redraw && m.configured {
                    let mut list = DrawList::default();
                    m.paint(&mut list, &self.theme, self.media_state.as_ref());
                    let t = Instant::now();
                    watchdog::draw(3);
                    match m.draw(&list.cmds) {
                        Ok(()) => m.needs_redraw = false,
                        Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                            let (w, h) = m.size;
                            log::warn!("media surface lost/outdated at {w}x{h}");
                            m.configure(w, h, true);
                        }
                        Err(wgpu::SurfaceError::OutOfMemory) => {
                            log::error!("gpu out of memory, exiting");
                            self.exit = true;
                        }
                        Err(wgpu::SurfaceError::Timeout) => {}
                    }
                    watchdog::draw(0);
                    let took = t.elapsed();
                    if took > Duration::from_millis(300) {
                        log::warn!("media draw took {took:?}");
                    }
                }
            }
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        let mine = self.wallpaper.wl_surface() == surface
            || self
                .picker
                .as_ref()
                .is_some_and(|p| p.layer.wl_surface() == surface)
            || self
                .media
                .as_ref()
                .is_some_and(|m| m.layer.wl_surface() == surface);
        if mine {
            self.note_output(output);
        }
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
        } else if self
            .picker
            .as_ref()
            .is_some_and(|p| p.layer.wl_surface() == layer.wl_surface())
        {
            log::info!("picker surface closed by compositor");
            self.picker = None;
        } else if self
            .media
            .as_ref()
            .is_some_and(|m| m.layer.wl_surface() == layer.wl_surface())
        {
            log::info!("media surface closed by compositor");
            self.media = None;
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
            let fallback = self.output_size;
            let initial = self
                .wallpaper
                .configure(conn, w, h, fallback, &mut self.service);
            if let Some(path) = initial {
                self.submit_wallpaper(path, None, None);
            }
        } else if self
            .picker
            .as_ref()
            .is_some_and(|p| p.layer.wl_surface() == layer.wl_surface())
        {
            let fallback = self.output_size;
            if let Some(p) = self.picker.as_mut() {
                p.configure(configure.new_size.0, configure.new_size.1, fallback, false);
            }
            self.bootstrap_picker();
        } else if self
            .media
            .as_ref()
            .is_some_and(|m| m.layer.wl_surface() == layer.wl_surface())
        {
            if let Some(m) = self.media.as_mut() {
                m.configure(configure.new_size.0, configure.new_size.1, false);
            }
            self.bootstrap_media();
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
