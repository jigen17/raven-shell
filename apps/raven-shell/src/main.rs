//! raven — the desktop shell: one app, one process.
//!
//! With no arguments it runs the whole shell: wayland surfaces (wallpaper
//! background, wallpaper picker), the wgpu renderers, and the control socket
//! (`$XDG_RUNTIME_DIR/raven.sock`) for external scripts. With arguments it is
//! the client: `raven wall set <path>`, `raven picker toggle`, `raven quit`.

mod auth;
mod bar;
mod jobs;
mod launcher;
mod lock;
mod media;
mod picker;
mod wallpaper;
mod watchdog;

use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use calloop::channel::{channel, Event, Sender};
use calloop::generic::{Generic, NoIoDrop};
use calloop::EventLoop;
use calloop::{Interest, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use jobs::{Done, Job, Workers};
use launcher::Launcher;
use media::{Action as MediaAction, MediaPanel};
use picker::{Action, Picker};
use raven_config::{load_palette_for_style, Config, ConfigWatch};
use raven_core::geometry::Point;
use raven_gfx::DrawList;
use raven_ipc::{attach, bind, socket_path, Command, PickerAction, Route};
use raven_services::auth::{spawn as pam_spawn, PamEvent, PamHandle, PamResult};
use raven_services::dbus::mpris::{self, MprisEvent, PlayerInfo};
use raven_services::dbus::polkit::{self, AuthRequest, PolkitEvent, PolkitHandle, SessionHooks};
use raven_services::dbus::power::{self, PowerEvent, PowerState};
use raven_services::{Clock, SysInfoService, WallpaperConfig, WallpaperService};
use raven_ui::{
    Event as UiEvent, Key as UiKey, PointerButton as UiPointerButton, Style, Theme, Ui,
};
use raven_wayland::input::{InputEvent, InputState, Key as WKey, PointerButton as WPointerButton};
use raven_wayland::layer::{LayerManager, LayerOpts};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_compositor;
use smithay_client_toolkit::delegate_keyboard;
use smithay_client_toolkit::delegate_layer;
use smithay_client_toolkit::delegate_output;
use smithay_client_toolkit::delegate_pointer;
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::delegate_seat;
use smithay_client_toolkit::delegate_session_lock;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::session_lock::{
    SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface,
    SessionLockSurfaceConfigure,
};
use smithay_client_toolkit::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, QueueHandle};

use lock::LockScreen;
use lock::Action as LockAction;
use auth::{Action as AuthAction, AuthPanel};
use wallpaper::Wallpaper;
use bar::Bar;

const USAGE: &str = "\
raven — the raven desktop shell

usage:
  raven                               run the shell
  raven wall set <path> [mode] [x y]   set wallpaper (effect 0..19, origin 0..1)
  raven wall next                      rotate wallpaper
  raven wall status                    show current wallpaper
  raven picker [open|close|toggle]     wallpaper picker panel
  raven media [open|close|toggle]      now-playing popup
  raven lock                           engage the session lock screen
  raven unlock                         release the session lock screen
  raven polkit-test                    pop the polkit password dialog (debug)
  raven quit                           stop the shell
 ";

/// Everything that arrives off the main paths and funnels into the shell
/// through one calloop channel — config reloads, then the event-driven
/// D-Bus watchers (MPRIS players, UPower, polkit prompts), and the
/// session lock's PAM attempt.
enum AppEvent {
    Config(Config),
    Mpris(MprisEvent),
    Power(PowerEvent),
    Polkit(PolkitEvent),
    Pam(PamEvent),
}

/// The configured `style` preset with the user's `[theme]` overrides
/// applied on top; an unknown style warns and falls back to the default.
///
/// Loads `assets/palettes/{style}.toml` (or `~/.config/raven/palettes/`)
/// for colors + geometry tokens; the built-in preset is the fallback.
fn theme_from(config: &Config) -> Theme {
    let style = config.style.as_deref().and_then(Style::parse).unwrap_or_else(|| {
        if let Some(name) = &config.style {
            log::warn!("unknown style {name:?} (material|nothing|oneui|macos|rams)");
        }
        Style::Material
    });
    let pf = load_palette_for_style(style.palette_name());
    let mut t = Theme::from_palette(style, &pf);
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
    layers: LayerManager,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    service: WallpaperService,
    wallpaper: Wallpaper,
    /// The always-on top bar (clock + system metrics).
    bar: Option<Bar>,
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
    /// The polkit password dialog — the UI face of the agent; the agent
    /// itself only talks to the bus.
    auth: Option<AuthPanel>,
    /// A prompt waiting to be opened on the next tick.
    want_auth: Option<AuthRequest>,
    /// Channel back into the shell's event loop (helper results).
    app_tx: Sender<AppEvent>,
    /// ext-session-lock state machine (bound at startup; `lock()` starts it).
    session_lock_state: SessionLockState,
    /// The live session lock, `Some` from `lock()` until unlocked or
    /// finished by the compositor.
    lock: Option<LockScreen>,
    /// `lock` received over IPC — engaged on the next tick, after the
    /// route has already replied "ok".
    want_lock: bool,
    /// The lockscreen's PAM attempt, `Some` from submit until the verdict
    /// arrives. The screen stays up either way.
    lock_pam: Option<PamHandle>,
    /// PAM events, forwarded into `app_tx` by one thread started at boot
    /// (`auth::spawn` hands out a plain mpsc sender, the loop wants
    /// `AppEvent`s).
    pam_tx: std::sync::mpsc::Sender<PamEvent>,
    /// Active player (`media_players` first, Playing > Paused > Stopped):
    /// what the media card paints. Kept current by watcher events alone.
    media_state: Option<PlayerInfo>,
    /// Every player the watcher has told us about, sorted for the pick.
    media_players: Vec<PlayerInfo>,
    /// (when, position_us) of the active player's last fresh read.
    /// `Position` never signals, so a Playing card advances it locally
    /// between events (re-anchored on Seeked / status changes).
    media_pos_anchor: (Instant, i64),
    /// Latest UPower snapshot, same event channel as MPRIS.
    power: PowerState,
    /// RAM/CPU/disk metrics, sampled from /proc on the tick.
    sysinfo: SysInfoService,
    /// Wall clock, formatted fresh about once a second.
    clock: Clock,
    /// Polkit agent control side: answers/cancels open authentication
    /// prompts (its events arrive on the same channel as MPRIS/UPower).
    polkit: Option<PolkitHandle>,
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
    /// The app-launcher overlay panel, created on `launcher open`.
    launcher: Option<Launcher>,
    /// `launcher open` received over IPC — created on the next tick.
    want_launcher: bool,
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
    handle
        .insert_source(app_rx, |ev, _, shell: &mut Shell| match ev {
            Event::Msg(AppEvent::Config(cfg)) => shell.apply_config(cfg),
            Event::Msg(AppEvent::Mpris(ev)) => shell.on_mpris(ev),
            Event::Msg(AppEvent::Power(ev)) => shell.on_power(ev),
            Event::Msg(AppEvent::Polkit(ev)) => shell.on_polkit(ev),
            Event::Msg(AppEvent::Pam(ev)) => shell.on_pam(ev),
            Event::Closed => log::warn!("app event channel closed"),
        })
        .expect("app event source");
    // PAM results (the lockscreen's unlock attempts) ride the same
    // channel: one forwarder, created once, that turns each `PamEvent`
    // into an `AppEvent` for the loop.
    let (pam_tx, pam_rx) = std::sync::mpsc::channel::<PamEvent>();
    let pam_fwd_tx = app_tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = pam_rx.recv() {
            if pam_fwd_tx.send(AppEvent::Pam(ev)).is_err() {
                break;
            }
        }
    });
    let config_watch = {
        let cfg_tx = app_tx.clone();
        match raven_config::watch(&config_path, move |cfg| {
            let _ = cfg_tx.send(AppEvent::Config(cfg));
        }) {
            Ok(w) => {
                log::info!("config watching {}", config_path.display());
                Some(w)
            }
            Err(e) => {
                log::warn!("config watch: {e}");
                None
            }
        }
    };

    // Event-driven D-Bus: one thread per watcher, events delivered over
    // the same calloop channel as config reloads. Nothing polls behind
    // them — the shell just applies what arrives.
    let mpris_tx = app_tx.clone();
    if let Err(e) = mpris::spawn(move |ev| {
        let _ = mpris_tx.send(AppEvent::Mpris(ev));
    }) {
        log::warn!("mpris watcher: {e}");
    }
    let power_tx = app_tx.clone();
    if let Err(e) = power::spawn(move |ev| {
        let _ = power_tx.send(AppEvent::Power(ev));
    }) {
        log::warn!("upower watcher: {e}");
    }
    // Polkit agent: holds each prompt's D-Bus reply open until the shell
    // answers (or cancels) through the handle stored below. Its dialog is
    // the `auth` popup; helper round-trips come back over `polkit_tx`.
    let polkit_tx = app_tx.clone();
    let polkit = match polkit::spawn(move |ev| {
        let _ = polkit_tx.send(AppEvent::Polkit(ev));
    }) {
        Ok((_thread, handle)) => {
            if !handle.is_session_registered() {
                log::warn!(
                    "polkit: no session registration — only this pid is covered; \
                     prompts from other apps may not reach the dialog"
                );
            }
            Some(handle)
        }
        Err(e) => {
            log::warn!("polkit agent: {e}");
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
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .expect("wayland source");

    let registry_state = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);
    let session_lock_state = SessionLockState::new(&globals, &qh);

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

    let mut layers = LayerManager::new();
    let wallpaper_id = layers.create(&layer_shell, &compositor, &qh, LayerOpts::fullscreen(Layer::Background, "raven-wallpaper"), None);
    let wallpaper_layer = layers.surface(wallpaper_id).cloned().expect("wallpaper layer");
    let wallpaper = Wallpaper::create(wallpaper_layer, wallpaper_id, qh.clone());
    let bar_id = layers.create(&layer_shell, &compositor, &qh, bar::layer_opts(), None);
    let bar_layer = layers.surface(bar_id).cloned().expect("bar layer");
    let bar = Bar::create(&conn, bar_layer, bar_id)
        .map_err(|e| log::warn!("bar init: {e}"))
        .ok();
    let mut shell = Shell {
        exit: false,
        conn,
        qh,
        registry_state,
        output_state,
        seat_state,
        compositor,
        layer_shell,
        layers,
        keyboard: None,
        pointer: None,
        service,
        wallpaper,
        bar,
        theme: theme_from(&config),
        ui: Ui::new(),
        input: InputState::new(),
        pending: Vec::new(),
        picker: None,
        want_picker: false,
        media: None,
        want_media: false,
        auth: None,
        want_auth: None,
        app_tx,
        session_lock_state,
        lock: None,
        want_lock: false,
        lock_pam: None,
        pam_tx,
        media_state: None,
        media_players: Vec::new(),
        media_pos_anchor: (Instant::now(), 0),
        power: PowerState::default(),
        sysinfo: SysInfoService::new(),
        clock: Clock::new(),
        polkit,
        media_art_key: 0,
        media_art: None,
        media_art_loading: None,
        media_art_failed: None,
        media_track: 0,
        workers,
    wall_seq: 0,
    wall_applied_seq: 0,
        launcher: None,
        want_launcher: false,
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
        Command::Launcher(action) => {
            shell.launcher_action(action);
            Route::Respond("ok\n".into())
        }
        Command::Lock => {
            shell.want_lock = true;
            Route::Respond("ok\n".into())
        }
        Command::Unlock => {
            // The lockscreen's own PAM success unlocks unconditionally;
            // this escape hatch exists for break-glass recovery (a shell
            // started without it cannot be talked out of a lock over IPC).
            if std::env::var_os("RAVEN_UNLOCK_BYPASS").is_some() {
                shell.unlock();
                Route::Respond("ok\n".into())
            } else {
                Route::Respond("err: set RAVEN_UNLOCK_BYPASS=1 to unlock over IPC\n".into())
            }
        }
        Command::PolkitTest => match shell.polkit_test() {
            Ok(()) => Route::Respond("ok\n".into()),
            Err(e) => Route::Respond(format!("err: {e}\n")),
        },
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
                Done::Image { source, result } => {
                    // Whichever panel handed this source out takes it; the
                    // rest never see it. A result for a panel that has
                    // since been torn down finds no owner and drops.
                    if let Some(p) = self.picker.as_mut() {
                        if p.owns(&source) {
                            p.apply(source, result);
                            continue;
                        }
                    }
                    if let Some(l) = self.launcher.as_mut() {
                        if l.owns(&source) {
                            l.apply(source, result);
                            continue;
                        }
                    }
                    if let Some(a) = self.auth.as_mut() {
                        if a.owns(&source) {
                            a.apply(source, result);
                        }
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

    fn launcher_action(&mut self, action: PickerAction) {
        let visible = self.launcher.as_ref().is_some_and(|l| l.is_visible());
        match action {
            PickerAction::Open => self.want_launcher = true,
            PickerAction::Close => {
                if visible {
                    if let Some(l) = self.launcher.as_mut() {
                        l.request_close();
                    }
                }
            }
            PickerAction::Toggle => {
                if visible {
                    if let Some(l) = self.launcher.as_mut() {
                        l.request_close();
                    }
                } else {
                    self.want_launcher = true;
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
        if let Some(a) = self.auth.as_mut() {
            a.apply_theme(&self.theme);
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

    /// Queue an open for the next tick. State is always current — the
    /// watcher keeps it warm even while the card is closed.
    fn queue_media(&mut self) {
        self.want_media = true;
    }

    fn open_media(&mut self) {
        let reopening = self.media.is_some();
        if self.media.is_none() {
            let mut opts = LayerOpts::popup(Layer::Overlay, "raven-media", media::CARD);
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let id = self
                .layers
                .create(&self.layer_shell, &self.compositor, &self.qh, opts, None);
            let layer = self
                .layers
                .surface(id)
                .cloned()
                .expect("media layer just created");
            match MediaPanel::create(&self.conn, layer, id) {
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
        // Unmap reset the layer surface to post-get_layer_surface state;
        // on reopen, re-apply the opts and commit (no buffer) to get a
        // fresh configure before the first draw.
        if reopening {
            if let Some(m) = self.media.as_ref() {
                self.layers.remap(m.layer_id);
            }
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
            m.configure((w, h), true);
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

    /// Apply one watcher event: keep the player list sorted
    /// (Playing → Paused → Stopped), re-derive the active player, and
    /// re-anchor the local position from the fresh read. The media card
    /// redraws only when something visible actually moved.
    fn on_mpris(&mut self, ev: MprisEvent) {
        match &ev {
            MprisEvent::Upsert(info) => match self
                .media_players
                .iter_mut()
                .find(|p| p.bus_name == info.bus_name)
            {
                Some(slot) => *slot = info.clone(),
                None => self.media_players.push(info.clone()),
            },
            MprisEvent::Removed(bus) => {
                self.media_players.retain(|p| p.bus_name.as_str() != bus.as_str())
            }
        }
        self.media_players.sort_by_key(|p| match p.status.as_str() {
            "Playing" => 0,
            "Paused" => 1,
            _ => 2,
        });

        let prev = self.media_state.take();
        self.media_state = self.media_players.first().cloned();
        let active_bus = self
            .media_state
            .as_ref()
            .map(|p| p.bus_name.as_str())
            .unwrap_or_default();
        let for_active = matches!(&ev, MprisEvent::Upsert(i) if i.bus_name == active_bus);
        let moved = prev != self.media_state;
        if moved {
            log::info!(
                "mpris: {}",
                self.media_state.as_ref().map_or_else(
                    || "no player".to_string(),
                    |p| {
                        let art = short(&p.art_url, 90);
                        format!("{} — {} ({}) art={}", p.identity, p.title, p.status, art)
                    }
                )
            );
            if let Some(m) = self.media.as_mut() {
                m.needs_redraw = true;
            }
            self.sync_art_request();
        }
        // a fresh read of the active player (or an active-player switch)
        // restarts the locally interpolated position from that read
        if for_active || moved {
            if let Some(p) = &self.media_state {
                self.media_pos_anchor = (Instant::now(), p.position_us);
            }
        }
    }

    /// Local position interpolation: `Position` isn't a notifying
    /// property, so while the active player is Playing the card advances
    /// it from the last fresh read; only a `Seeked` or a status change
    /// re-reads it from the bus.
    fn tick_media_position(&mut self) {
        let now = Instant::now();
        let Some(state) = self.media_state.as_mut() else {
            return;
        };
        if state.status != "Playing" {
            self.media_pos_anchor = (now, state.position_us);
            return;
        }
        let (anchor_at, anchor_pos) = self.media_pos_anchor;
        let mut pos = anchor_pos + now.duration_since(anchor_at).as_micros() as i64;
        if state.length_us > 0 {
            pos = pos.min(state.length_us);
        }
        if pos == state.position_us {
            return;
        }
        // the card prints seconds — redraw when that visible second
        // flips, not on every microsecond of drift
        let visible_flip = pos / 1_000_000 != state.position_us / 1_000_000;
        state.position_us = pos;
        if visible_flip {
            if let Some(m) = self.media.as_mut() {
                m.needs_redraw = true;
            }
        }
    }

    /// Latest UPower snapshot: store it and log real changes (the state
    /// is read by whoever draws the battery indicator next).
    fn on_power(&mut self, ev: PowerEvent) {
        let PowerEvent::Update(state) = ev;
        if state == self.power {
            return;
        }
        log::info!(
            "power: on_battery={} devices={}",
            state.on_battery,
            state
                .devices
                .iter()
                .map(|d| format!("{} {:.0}%", d.icon_name, d.percentage))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.power = state;
    }

    /// Engage ext-session-lock. Surfaces are created in the `locked`
    /// handler once the compositor confirms — `lock()` itself just asks.
    fn start_lock(&mut self) {
        if self.lock.is_some() {
            return;
        }
        match self.session_lock_state.lock(&self.qh) {
            Ok(session_lock) => {
                log::info!("session lock requested");
                let mut screen = LockScreen::new(session_lock, self.qh.clone());
                // The lock surfaces get their own GPU contexts and can't
                // reach the wallpaper's textures — blur its CPU copy now,
                // while nothing is on screen yet.
                let seed = self.wallpaper.backdrop_seed();
                let t = Instant::now();
                screen.set_backdrop(seed);
                log::info!("lock backdrop ready in {}ms", t.elapsed().as_millis());
                self.lock = Some(screen);
            }
            Err(e) => log::warn!("session lock: {e}"),
        }
    }

    /// Release the session lock (drops the surfaces, then unlocks).
    fn unlock(&mut self) {
        self.lock_pam = None;
        if let Some(screen) = self.lock.take() {
            screen.unlock();
            log::info!("session unlocked");
        }
    }

    /// Enter on the lockscreen: run the typed password through PAM on a
    /// worker — the card shows the busy line until the verdict arrives.
    fn submit_lock(&mut self, password: String) {
        let Some(user) = self.lock.as_ref().map(|s| s.user().to_string()) else {
            return;
        };
        if self.lock_pam.as_ref().is_some_and(|h| h.is_running()) {
            return;
        }
        if let Some(screen) = self.lock.as_mut() {
            screen.set_busy(true);
        }
        // "login": the generic local service every distro ships — the
        // lockers ship their own PAM file, we don't install one.
        self.lock_pam = Some(pam_spawn(user, password, "login", self.pam_tx.clone()));
        log::info!("lock: pam attempt started");
    }

    /// PAM events for the lockscreen. Prompts are already answered (the
    /// password went into the worker with the spawn), info lines land on
    /// the card, and the verdict either unlocks or comes back as an error.
    fn on_pam(&mut self, ev: PamEvent) {
        log::info!("lock: pam event {ev:?}");
        match ev {
            PamEvent::Prompt { .. } => {}
            PamEvent::Info { text, is_error } => {
                if let Some(screen) = self.lock.as_mut() {
                    screen.set_message(text, is_error);
                }
            }
            PamEvent::Done { result } => {
                self.lock_pam = None;
                if matches!(result, Ok(PamResult::Success)) {
                    log::info!("lock: password accepted");
                    self.unlock();
                    return;
                }
                let Some(screen) = self.lock.as_mut() else {
                    return;
                };
                match result {
                    Ok(PamResult::Failed) => screen.auth_failed(),
                    Ok(PamResult::MaxTries) => screen.auth_error("Too many attempts"),
                    _ => screen.auth_error("Authentication unavailable"),
                }
            }
        }
    }

    /// Debug trigger: ask polkitd to authorize against the shell's own
    /// pid, so the auth dialog pops up without an external `pkcheck`.
    fn polkit_test(&mut self) -> Result<(), String> {
        use std::process::{Command as Proc, Stdio};

        if self.polkit.is_none() {
            return Err("no polkit agent running in this shell".into());
        }
        Proc::new("pkcheck")
            .args(["-a", "org.freedesktop.policykit.exec", "-u", "-p"])
            .arg(std::process::id().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|mut child| {
                // Reap it on exit — this process never wait()s on the main
                // thread, and an unreaped child lingers as a zombie forever.
                let _ = std::thread::spawn(move || match child.wait() {
                    Ok(status) => log::info!("pkcheck: exited ({status})"),
                    Err(e) => log::warn!("pkcheck: wait failed: {e}"),
                });
            })
            .map_err(|e| format!("pkcheck: {e}"))
    }

    /// Polkit wants a password dialog: queue it for the next tick. The
    /// D-Bus reply stays held until the dialog answers (`respond`), the
    /// user cancels (`cancel`), or polkitd dismisses the request itself.
    fn on_polkit(&mut self, ev: PolkitEvent) {
        match ev {
            PolkitEvent::ShowPrompt(req) => {
                log::info!(
                    "polkit: prompt for {} as {}",
                    req.action_id,
                    req.identities
                        .first()
                        .map(|i| i.display.as_str())
                        .unwrap_or("root")
                );
                self.want_auth = Some(req);
            }
            PolkitEvent::DismissPrompt { cookie } => {
                // polkitd gave up (timeout, another agent won): drop a
                // queued or open dialog for that cookie without replying —
                // the held answer was released by polkitd's own call.
                if self.want_auth.as_ref().is_some_and(|r| r.cookie == cookie) {
                    self.want_auth = None;
                }
                if self
                    .auth
                    .as_ref()
                    .is_some_and(|a| a.req.cookie == cookie)
                {
                    log::info!("polkit: prompt dismissed ({cookie})");
                    self.close_auth(false);
                }
                // Whoever dismissed it (polkitd timeout, another agent)
                // also ends the helper conversation — nothing waits on it.
                if let Some(polkit) = self.polkit.as_ref() {
                    polkit.end_session(&cookie);
                }
            }
            PolkitEvent::AuthResult { cookie, ok, error } => {
                if !self.auth.as_ref().is_some_and(|a| a.req.cookie == cookie) {
                    return;
                }
                if ok {
                    self.close_auth(false);
                } else if let Some(e) = error {
                    log::info!("polkit: {e}");
                    if let Some(a) = self.auth.as_mut() {
                        a.auth_failed(e);
                    }
                }
            }
            PolkitEvent::SessionStyle { cookie, echo_on } => {
                if self.auth.as_ref().is_some_and(|a| a.req.cookie == cookie) {
                    if let Some(a) = self.auth.as_mut() {
                        a.set_response_visible(echo_on);
                    }
                }
            }
            PolkitEvent::SessionInfo { cookie, text, is_error } => {
                if self.auth.as_ref().is_some_and(|a| a.req.cookie == cookie) {
                    if let Some(a) = self.auth.as_mut() {
                        a.set_supplement(text, is_error);
                    }
                }
            }
        }
    }

    /// Show the password dialog for a held request. One overlay owns the
    /// keyboard, so the other panels close.
    fn open_auth(&mut self, req: AuthRequest) {
        let reopening = self.auth.is_some();
        if self.auth.is_none() {
            let mut opts = LayerOpts::popup(Layer::Overlay, "raven-auth", auth::card_size(&self.theme));
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let id = self
                .layers
                .create(&self.layer_shell, &self.compositor, &self.qh, opts, None);
            let layer = self
                .layers
                .surface(id)
                .cloned()
                .expect("auth layer just created");
            match AuthPanel::create(&self.conn, layer, id, req.clone()) {
                Ok(a) => self.auth = Some(a),
                Err(e) => {
                    log::error!("auth dialog init failed: {e}");
                    // Can't draw the dialog — deny the request instead of
                    // leaving polkitd waiting on our held reply.
                    if let Some(polkit) = &self.polkit {
                        polkit.cancel(&req.cookie);
                    }
                    return;
                }
            }
        } else if let Some(a) = self.auth.as_ref() {
            // polkitd serializes prompts, but a stale one must not stay
            // held under a fresh dialog.
            if a.req.cookie != req.cookie {
                if let Some(polkit) = &self.polkit {
                    polkit.cancel(&a.req.cookie);
                }
            }
        }
        // Unmap reset the layer surface to post-get_layer_surface state;
        // on reopen, re-apply the opts and commit (no buffer) to get a
        // fresh configure before the first draw.
        if reopening {
            if let Some(a) = self.auth.as_ref() {
                self.layers.remap(a.layer_id);
            }
        }
        if let Some(a) = self.auth.as_mut() {
            a.apply_theme(&self.theme);
            a.set_request(req);
            a.open(&mut self.ui);
        }
        // Open the helper conversation now so the echo flag and any PAM
        // messages reach the dialog before the user types.
        self.begin_auth_session();
        // one overlay owns the keyboard at a time
        if let Some(p) = self.picker.as_mut() {
            p.request_close();
        }
        if let Some(m) = self.media.as_mut() {
            m.request_close();
        }
        self.bootstrap_auth();
    }

    /// Session callbacks that push the conversation's echo flag and PAM
    /// messages back into the open dialog (as `PolkitEvent`s, cookie-tagged).
    fn session_hooks(&self, cookie: String) -> SessionHooks {
        let style_cookie = cookie.clone();
        let tx = self.app_tx.clone();
        let on_style = move |echo_on: bool| {
            let _ = tx.send(AppEvent::Polkit(PolkitEvent::SessionStyle {
                cookie: style_cookie.clone(),
                echo_on,
            }));
        };
        let tx = self.app_tx.clone();
        let on_info = move |text: String, is_error: bool| {
            let _ = tx.send(AppEvent::Polkit(PolkitEvent::SessionInfo {
                cookie: cookie.clone(),
                text,
                is_error,
            }));
        };
        SessionHooks {
            on_style: Box::new(on_style),
            on_info: Box::new(on_info),
        }
    }

    /// Open (or restart) the helper conversation for the shown prompt
    /// under the currently selected identity.
    fn begin_auth_session(&mut self) {
        let Some(a) = self.auth.as_ref() else {
            return;
        };
        let Some(identity) = a.selected_identity().cloned() else {
            log::warn!("polkit: prompt without identities, denying");
            self.close_auth(true);
            return;
        };
        let cookie = a.req.cookie.clone();
        let hooks = self.session_hooks(cookie.clone());
        if let Some(polkit) = self.polkit.as_ref() {
            polkit.begin_session(&cookie, &identity, hooks);
        }
    }

    /// Close the dialog; `cancel` also releases the held polkit request
    /// (Esc), while success/dismissal leave the reply to its own path.
    fn close_auth(&mut self, cancel: bool) {
        if cancel {
            if let Some(a) = self.auth.as_ref() {
                let cookie = a.req.cookie.clone();
                if let Some(polkit) = &self.polkit {
                    polkit.cancel(&cookie);
                }
            }
        }
        if let Some(a) = self.auth.as_mut() {
            a.request_close();
        }
    }

    /// Send the typed password through the agent's helper round-trip; the
    /// dialog freezes until [`PolkitEvent::AuthResult`] comes back.
    fn submit_auth(&mut self, password: String) {
        let Some((busy, cookie, identity)) = self.auth.as_ref().map(|a| {
            (
                a.busy(),
                a.req.cookie.clone(),
                a.selected_identity().cloned(),
            )
        }) else {
            return;
        };
        if busy {
            return;
        }
        let Some(identity) = identity else {
            log::warn!("polkit: prompt without identities, denying");
            self.close_auth(true);
            return;
        };
        if !self.polkit.as_ref().is_some_and(|p| p.is_pending(&cookie)) {
            self.close_auth(false);
            return;
        }
        let Some(a) = self.auth.as_mut() else {
            return;
        };
        a.set_busy(true);
        let tx = self.app_tx.clone();
        let Some(polkit) = self.polkit.as_ref() else {
            return;
        };
        let cb_cookie = cookie.clone();
        polkit.respond(&cookie, &identity, &password, move |result| {
            let _ = tx.send(AppEvent::Polkit(PolkitEvent::AuthResult {
                cookie: cb_cookie,
                ok: result.is_ok(),
                error: result.err(),
            }));
        });
    }

    /// Present one dialog frame right after open/configure (same reason
    /// as `bootstrap_picker`/`bootstrap_media`: the surface needs a
    /// buffer before the compositor sends frame callbacks).
    fn bootstrap_auth(&mut self) {
        let Some(a) = self.auth.as_mut() else {
            return;
        };
        if !a.configured || !a.is_visible() {
            return;
        }
        let mut list = DrawList::default();
        a.paint(&mut list, &self.theme);
        let t = Instant::now();
        watchdog::draw(4);
        let mut result = a.draw(&list.cmds);
        if matches!(
            result,
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated)
        ) {
            let (w, h) = a.size;
            log::warn!("auth bootstrap surface lost/outdated at {w}x{h}");
            a.configure((w, h), true);
            if a.configured {
                a.paint(&mut list, &self.theme);
                result = a.draw(&list.cmds);
            }
        }
        match result {
            Ok(()) => a.needs_redraw = false,
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                self.exit = true;
            }
            Err(e) => log::warn!("auth bootstrap draw: {e}"),
        }
        watchdog::draw(0);
        let took = t.elapsed();
        if took > Duration::from_millis(300) {
            log::warn!("auth bootstrap draw took {took:?}");
        }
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
        // no forced refresh: the player answers with its own
        // PropertiesChanged / Seeked, which arrive as Upsert events
    }

    fn open_picker(&mut self) {
        let reopening = self.picker.is_some();
        if self.picker.is_none() {
            let mut opts = LayerOpts::fullscreen(Layer::Overlay, "raven-picker");
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let id = self
                .layers
                .create(&self.layer_shell, &self.compositor, &self.qh, opts, None);
            let layer = self
                .layers
                .surface(id)
                .cloned()
                .expect("picker layer just created");
            match Picker::create(&self.conn, layer, id, &self.service) {
                Ok(mut p) => {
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
        // Unmap reset the layer surface to post-get_layer_surface state;
        // on reopen, re-apply the opts and commit (no buffer) to get a
        // fresh configure before the first draw.
        if reopening {
            if let Some(p) = self.picker.as_ref() {
                self.layers.remap(p.layer_id);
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
            p.configure(fallback, true);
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

    fn open_launcher(&mut self) {
        let reopening = self.launcher.is_some();
        if self.launcher.is_none() {
            let mut opts = LayerOpts::fullscreen(Layer::Overlay, "raven-launcher");
            opts.keyboard = KeyboardInteractivity::Exclusive;
            let id = self
                .layers
                .create(&self.layer_shell, &self.compositor, &self.qh, opts, None);
            let layer = self
                .layers
                .surface(id)
                .cloned()
                .expect("launcher layer just created");
            match Launcher::create(&self.conn, layer, id) {
                Ok(mut l) => {
                    l.apply_theme(&self.theme);
                    self.launcher = Some(l);
                }
                Err(e) => {
                    log::error!("launcher init failed: {e}");
                    eprintln!("raven: launcher init failed: {e}");
                    return;
                }
            }
        }
        // Unmap reset the layer surface to post-get_layer_surface state;
        // on reopen, re-apply the opts and commit (no buffer) to get a
        // fresh configure before the first draw.
        if reopening {
            if let Some(l) = self.launcher.as_ref() {
                self.layers.remap(l.layer_id);
            }
        }
        if let Some(l) = self.launcher.as_mut() {
            l.open(&mut self.ui);
        }
        self.bootstrap_launcher();
    }

    /// Present one frame right after open/configure (same as picker).
    fn bootstrap_launcher(&mut self) {
        let Some(l) = self.launcher.as_mut() else {
            return;
        };
        if !l.configured || !l.is_visible() {
            return;
        }
        let mut list = DrawList::default();
        l.paint(&mut list, &self.theme);
        let mut result = l.draw(&list.cmds);
        if matches!(
            result,
            Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated)
        ) {
            let (w, h) = l.size;
            let fallback = self.output_size;
            log::warn!("launcher bootstrap surface lost/outdated at {w}x{h}");
            l.configure(fallback, true);
            if l.configured {
                l.paint(&mut list, &self.theme);
                result = l.draw(&list.cmds);
            }
        }
        match result {
            Ok(()) => l.needs_redraw = false,
            Err(wgpu::SurfaceError::OutOfMemory) => {
                log::error!("gpu out of memory, exiting");
                self.exit = true;
            }
            Err(e) => log::warn!("launcher bootstrap draw: {e}"),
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

        self.sysinfo.tick(Duration::from_secs_f32(dt));
        self.clock.tick();
        if let Some(b) = self.bar.as_mut() {
            b.tick(dt);
        }

        // Build here, after the IPC route has already replied "ok".
        if self.want_picker {
            self.want_picker = false;
            self.open_picker();
        }
        if self.want_launcher {
            self.want_launcher = false;
            self.open_launcher();
        }
        self.tick_media_position();
        if self.want_media {
            self.want_media = false;
            self.open_media();
        }
        if let Some(req) = self.want_auth.take() {
            self.open_auth(req);
        }
        if self.want_lock {
            self.want_lock = false;
            self.start_lock();
        }

        // Top up decode jobs on the workers (results land through the wake
        // socket). This runs before the visibility guard, so the startup
        // bake flows while the picker is hidden.
        //
        // The bake and the picker used to share one pool of 4, so a bake in
        // flight starved an open picker — every card waited behind a cache
        // write nobody was looking at. Separate budgets: the picker always
        // gets its own slots, and the bake only fills what's left.
        const PICKER_BUDGET: usize = 6;
        const WARMUP_BUDGET: usize = 2;
        const LAUNCHER_BUDGET: usize = 4;

        let mut card_jobs = Vec::new();
        let mut warmup_jobs: Vec<PathBuf> = Vec::new();
        if let Some(p) = self.picker.as_mut() {
            while p.loading_count() < PICKER_BUDGET {
                match p.take_pending() {
                    Some(job) => card_jobs.push(job),
                    None => break,
                }
            }
        }
        let remaining = WARMUP_BUDGET.saturating_sub(self.warmup_in_flight);
        while warmup_jobs.len() < remaining {
            match self.warmup.pop_front() {
                Some(path) => warmup_jobs.push(path),
                None => break,
            }
        }
        self.warmup_in_flight += warmup_jobs.len();
        for job in card_jobs {
            self.workers.submit(Job::Image {
                source: job.source,
                path: job.path,
                kind: job.kind,
            });
        }
        for path in warmup_jobs {
            self.workers.submit(Job::Warmup { path });
        }

        // Launcher icon decodes — a third, independent budget.
        if let Some(l) = self.launcher.as_mut() {
            while l.loading_count() < LAUNCHER_BUDGET {
                match l.take_pending() {
                    Some(job) => {
                        self.workers.submit(Job::Image {
                            source: job.source,
                            path: job.path,
                            kind: job.kind,
                        });
                    }
                    None => break,
                }
            }
        }

        // The polkit dialog shows at most one icon, so it needs no budget
        // of its own — just keep its single decode moving.
        if let Some(a) = self.auth.as_mut() {
            while a.loading_count() < 1 {
                match a.take_pending() {
                    Some(job) => {
                        self.workers.submit(Job::Image {
                            source: job.source,
                            path: job.path,
                            kind: job.kind,
                        });
                    }
                    None => break,
                }
            }
        }

        let picker_visible = self.picker.as_ref().is_some_and(|p| p.is_visible());
        let launcher_visible = self.launcher.as_ref().is_some_and(|l| l.is_visible());
        let media_visible = self.media.as_ref().is_some_and(|m| m.is_visible());
        let auth_visible = self.auth.as_ref().is_some_and(|a| a.is_visible());
        let lock_active = self.lock.is_some();
        if !picker_visible && !launcher_visible && !media_visible && !auth_visible && !lock_active {
            self.pending.clear();
            return;
        }

        self.ui.begin_frame();
        let pointer = self
            .input
            .pointer
            .map(|(x, y)| Point::new(x, y))
            .unwrap_or(Point::ZERO);
        // Input is dispatched but no blanket redraw: each panel marks
        // itself only when its own state actually changed (hover, focus,
        // text, selection). An event the active panel ignores must not
        // repaint the others — or even itself.
        for ev in self.pending.drain(..) {
            if let Some(e) = to_ui(ev, pointer) {
                self.ui.event(e);
            }
        }

        // The visible overlay owns the keys; opening one closes the other,
        // so only one can be mid-animation at any moment. The session lock
        // outranks all of them: it is covering every surface beneath it.
        let mut media_action: Option<MediaAction> = None;
        let mut auth_action = AuthAction::None;
        let mut lock_action = LockAction::None;
        let mut request_close = false;
        let mut apply: Option<PathBuf> = None;
        let mut launcher_action = launcher::Action::None;
        if lock_active {
            if let Some(l) = self.lock.as_mut() {
                lock_action = l.interact(&mut self.ui, &self.theme);
            }
        } else if auth_visible {
            if let Some(a) = self.auth.as_mut() {
                auth_action = a.interact(&mut self.ui);
            }
        } else if media_visible {
            if let Some(m) = self.media.as_mut() {
                media_action = match m.interact(&mut self.ui) {
                    MediaAction::None => None,
                    a => Some(a),
                };
            }
        } else if launcher_visible {
            if let Some(l) = self.launcher.as_mut() {
                launcher_action = l.interact(&mut self.ui);
            }
        } else if let Some(p) = self.picker.as_mut() {
            match p.interact(&mut self.ui) {
                Action::None => {}
                Action::Close => request_close = true,
                Action::Apply(path) => apply = Some(path),
            }
        }
        match launcher_action {
            launcher::Action::None => {}
            launcher::Action::Close => {
                if let Some(l) = self.launcher.as_mut() {
                    l.request_close();
                }
            }
            launcher::Action::Launch(idx) => {
                if let Some(l) = self.launcher.as_ref() {
                    match l.launch(idx) {
                        Ok(()) => {
                            if let Some(l) = self.launcher.as_mut() {
                                l.request_close();
                            }
                        }
                        Err(e) => log::error!("launcher launch failed: {e}"),
                    }
                }
            }
        }
        match auth_action {
            AuthAction::None => {}
            AuthAction::Cancel => self.close_auth(true),
            AuthAction::Submit(pw) => self.submit_auth(pw),
            // The panel already advanced `selected`; restart the
            // conversation under the newly selected username.
            AuthAction::SwitchIdentity => self.begin_auth_session(),
        }
        if let LockAction::Submit(password) = lock_action {
            self.submit_lock(password);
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
                p.configure((w, h), true);
            }
            if (p.needs_redraw || p.is_animating()) && p.configured && !p.frame_pending {
                p.frame_pending = true;
                let surface = p.layer.wl_surface().clone();
                p.layer.wl_surface().frame(&self.qh, surface);
                p.layer.commit();
            }
        }
        if let Some(l) = self.launcher.as_mut() {
            l.advance(dt);
            if !l.configured && l.is_visible() && l.size.0 > 0 {
                let (w, h) = l.size;
                l.configure((w, h), true);
            }
            if (l.needs_redraw || l.is_animating()) && l.configured && !l.frame_pending {
                l.frame_pending = true;
                let surface = l.layer.wl_surface().clone();
                l.layer.wl_surface().frame(&self.qh, surface);
                l.layer.commit();
            }
        }
        if let Some(m) = self.media.as_mut() {
            m.advance(dt);
            if !m.configured && m.is_visible() && m.size.0 > 0 {
                let (w, h) = m.size;
m.configure((w, h), true);
            }
            if (m.needs_redraw || m.is_animating()) && m.configured && !m.frame_pending {
                m.frame_pending = true;
                let surface = m.layer.wl_surface().clone();
                m.layer.wl_surface().frame(&self.qh, surface);
                m.layer.commit();
            }
        }
        if let Some(a) = self.auth.as_mut() {
            a.advance(dt);
            if !a.configured && a.is_visible() && a.size.0 > 0 {
                let (w, h) = a.size;
                a.configure((w, h), true);
            }
            if (a.needs_redraw || a.is_animating()) && a.configured && !a.frame_pending {
                a.frame_pending = true;
                let surface = a.layer.wl_surface().clone();
                a.layer.wl_surface().frame(&self.qh, surface);
                a.layer.commit();
            }
        }
        if let Some(b) = self.bar.as_mut() {
            if b.needs_redraw && b.configured && !b.frame_pending {
                b.frame_pending = true;
                let surface = b.layer.wl_surface().clone();
                b.layer.wl_surface().frame(&self.qh, surface);
                b.layer.commit();
            }
        }
        // The lock draws only from frame callbacks, same as the panels.
        if let Some(l) = self.lock.as_mut() {
            l.pump();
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
        // The lock outranks every panel — it is covering all of them.
        if self
            .lock
            .as_mut()
            .is_some_and(|l| l.handle_frame(surface, &self.theme))
        {
            return;
        }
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
p.configure(fallback, true);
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
m.configure((w, h), true);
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
        } else if self
            .auth
            .as_ref()
            .is_some_and(|a| a.layer.wl_surface() == surface)
        {
            if let Some(a) = self.auth.as_mut() {
                a.on_frame();
                if a.is_visible() && a.needs_redraw && a.configured {
                    let mut list = DrawList::default();
                    a.paint(&mut list, &self.theme);
                    let t = Instant::now();
                    watchdog::draw(4);
                    match a.draw(&list.cmds) {
                        Ok(()) => a.needs_redraw = false,
                        Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                            let (w, h) = a.size;
                            log::warn!("auth surface lost/outdated at {w}x{h}");
a.configure((w, h), true);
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
                        log::warn!("auth draw took {took:?}");
                    }
                }
            }
        } else if self
            .launcher
            .as_ref()
            .is_some_and(|l| l.layer.wl_surface() == surface)
        {
            if let Some(l) = self.launcher.as_mut() {
                l.on_frame();
                if l.is_visible() && l.needs_redraw && l.configured {
                    let mut list = DrawList::default();
                    l.paint(&mut list, &self.theme);
                    let t = Instant::now();
                    watchdog::draw(5);
                    match l.draw(&list.cmds) {
                        Ok(()) => l.needs_redraw = false,
                        Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                            let (w, h) = l.size;
                            let fallback = self.output_size;
                            log::warn!("launcher surface lost/outdated at {w}x{h}");
                            l.configure(fallback, true);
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
                        log::warn!("launcher draw took {took:?}");
                    }
                }
            }
        } else if self
            .bar
            .as_ref()
            .is_some_and(|b| b.layer.wl_surface() == surface)
        {
            if let Some(b) = self.bar.as_mut() {
                b.on_frame();
                if b.needs_redraw && b.configured {
                    let mut list = DrawList::default();
                    b.paint(
                        &mut list,
                        &self.theme,
                        self.clock.state(),
                        self.sysinfo.state(),
                        &self.power,
                    );
                    match b.draw(&list.cmds) {
                        Ok(()) => b.needs_redraw = false,
                        Err(wgpu::SurfaceError::Lost) | Err(wgpu::SurfaceError::Outdated) => {
                            let (w, h) = b.size;
                            log::warn!("bar surface lost/outdated at {w}x{h}");
                            b.configure((w, h), true);
                        }
                        Err(wgpu::SurfaceError::OutOfMemory) => {
                            log::error!("gpu out of memory, exiting");
                            self.exit = true;
                        }
                        Err(wgpu::SurfaceError::Timeout) => {}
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
            || self.lock.as_ref().is_some_and(|l| l.owns(surface))
            || self
                .picker
                .as_ref()
                .is_some_and(|p| p.layer.wl_surface() == surface)
            || self
                .media
                .as_ref()
                .is_some_and(|m| m.layer.wl_surface() == surface)
            || self
                .auth
                .as_ref()
                .is_some_and(|a| a.layer.wl_surface() == surface)
            || self
                .launcher
                .as_ref()
                .is_some_and(|l| l.layer.wl_surface() == surface);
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
        // One manager lookup routes every layer; ids stay stable even if
        // the manager drops an entry before this callback runs.
        let Some(id) = self.layers.id_of(layer) else {
            log::warn!("closed for an unmanaged layer surface");
            return;
        };
        if id == self.wallpaper.layer_id {
            log::info!("wallpaper surface closed by compositor, exiting");
            self.exit = true;
        } else if self.picker.as_ref().is_some_and(|p| p.layer_id == id) {
            log::info!("picker surface closed by compositor");
            if let Some(p) = self.picker.take() {
                self.layers.remove(p.layer_id);
            }
        } else if self.media.as_ref().is_some_and(|m| m.layer_id == id) {
            log::info!("media surface closed by compositor");
            if let Some(m) = self.media.take() {
                self.layers.remove(m.layer_id);
            }
        } else if self.auth.as_ref().is_some_and(|a| a.layer_id == id) {
            log::info!("auth surface closed by compositor");
            // The request is still held — deny it rather than leave
            // polkitd waiting on our reply.
            if let Some(a) = self.auth.take() {
                self.layers.remove(a.layer_id);
                if let Some(polkit) = &self.polkit {
                    polkit.cancel(&a.req.cookie);
                }
            }
        } else if self.launcher.as_ref().is_some_and(|l| l.layer_id == id) {
            log::info!("launcher surface closed by compositor");
            if let Some(l) = self.launcher.take() {
                self.layers.remove(l.layer_id);
            }
        } else {
            self.layers.remove(id);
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
        // The manager resolves 0-sized configures per axis (client picks)
        // against the last known size and the output, so every panel here
        // gets a never-zero size to render at.
        let Some(id) = self.layers.id_of(layer) else {
            log::debug!("configure for an unmanaged layer surface");
            return;
        };
        let fallback = self.output_size;
        let Some(size) = self
            .layers
            .configure(layer, configure.new_size, fallback)
            .map(|c| c.size)
        else {
            return;
        };

        if id == self.wallpaper.layer_id {
            let initial = self
                .wallpaper
                .configure(conn, size.0, size.1, fallback, &mut self.service);
            if let Some(path) = initial {
                self.submit_wallpaper(path, None, None);
            }
        } else if self.picker.as_ref().is_some_and(|p| p.layer_id == id) {
            if let Some(p) = self.picker.as_mut() {
                p.configure(size, true);
            }
            self.bootstrap_picker();
        } else if self.media.as_ref().is_some_and(|m| m.layer_id == id) {
            if let Some(m) = self.media.as_mut() {
                m.configure(size, false);
            }
            self.bootstrap_media();
        } else if self.auth.as_ref().is_some_and(|a| a.layer_id == id) {
            if let Some(a) = self.auth.as_mut() {
                a.configure(size, false);
            }
            self.bootstrap_auth();
        } else if self.launcher.as_ref().is_some_and(|l| l.layer_id == id) {
            if let Some(l) = self.launcher.as_mut() {
                l.configure(size, true);
            }
            self.bootstrap_launcher();
        } else if self.bar.as_ref().is_some_and(|b| b.layer_id == id) {
            if let Some(b) = self.bar.as_mut() {
                b.configure(size, false);
            }
        }
    }
}

impl SessionLockHandler for Shell {
    /// The compositor accepted the lock — surface per output, configured
    /// and painted on the first configure that follows.
    fn locked(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, session_lock: SessionLock) {
        let Some(screen) = self.lock.as_mut() else {
            log::warn!("locked callback without a lock handle");
            return;
        };
        let count = screen.add_surfaces(
            &self.compositor,
            self.output_state.outputs().collect::<Vec<_>>().into_iter(),
            qh,
        );
        log::info!("session locked ({count} lock surfaces)");
        let _ = session_lock;
    }

    /// Compositor ended the lock (denied, or another locker took over).
    /// Drop ours; sctk knows the lock is no longer held.
    fn finished(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _session_lock: SessionLock) {
        if self.lock.take().is_some() {
            log::info!("session lock finished by compositor");
        }
    }

    fn configure(
        &mut self,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: SessionLockSurface,
        configure: SessionLockSurfaceConfigure,
        _serial: u32,
    ) {
        let theme = &self.theme;
        let fallback = self.output_size;
        if let Some(screen) = self.lock.as_mut() {
            screen.configure(conn, surface.wl_surface(), configure.new_size, fallback, theme);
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
        // Route pointer events to whichever overlay surface they landed on.
        let picker_surface = self
            .picker
            .as_ref()
            .filter(|p| p.is_visible())
            .map(|p| p.layer.wl_surface().clone());
        let launcher_surface = self
            .launcher
            .as_ref()
            .filter(|l| l.is_visible())
            .map(|l| l.layer.wl_surface().clone());

        let target = picker_surface
            .as_ref()
            .or(launcher_surface.as_ref());
        let Some(target) = target else {
            return;
        };
        let mine: Vec<PointerEvent> = events
            .iter()
            .filter(|e| &e.surface == target)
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
delegate_session_lock!(Shell);
delegate_registry!(Shell);

impl ProvidesRegistryState for Shell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
