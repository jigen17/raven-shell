// MPRIS players: track state, art, playback control (zbus).
use std::collections::HashMap;
use std::time::Duration;

use zbus::blocking::connection::{Builder, Connection};
use zbus::zvariant::{OwnedValue, Value};
use zbus::proxy;

/// Every well-known MPRIS name starts with this; players own e.g.
/// `org.mpris.MediaPlayer2.vlc`.
const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";

#[proxy(
    interface = "org.mpris.MediaPlayer2.Player",
    default_service = "org.mpris.MediaPlayer2",
    default_path = "/org/mpris/MediaPlayer2"
)]
pub trait Player {
    // wire name is PlayPause per the MPRIS spec — zbus pascal-cases the
    // rust name otherwise, which would send "Toggle" to real players
    #[zbus(name = "PlayPause")]
    fn toggle(&self) -> zbus::Result<()>;
    fn next(&self) -> zbus::Result<()>;
    fn previous(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn seeked(&self, position_us: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn metadata(&self) -> zbus::Result<HashMap<String, OwnedValue>>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> zbus::Result<i64>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_play(&self) -> zbus::Result<bool>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_pause(&self) -> zbus::Result<bool>;
    // spec names are CanGoNext / CanGoPrevious
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_go_next(&self) -> zbus::Result<bool>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_go_previous(&self) -> zbus::Result<bool>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn can_seek(&self) -> zbus::Result<bool>;
}
#[proxy(
    interface = "org.mpris.MediaPlayer2",
    default_service = "org.mpris.MediaPlayer2",
    default_path = "/org/mpris/MediaPlayer2"
)]
pub trait MprisRoot {
    #[zbus(property)]
    fn identity(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn desktop_entry(&self) -> zbus::Result<String>;
}

/// One player's now-playing state, as read by [`snapshot`]. `PartialEq` so
/// the shell can diff polls and redraw only when something moved.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PlayerInfo {
    pub bus_name: String,
    pub identity: String,
    pub status: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub art_url: String,
    pub length_us: i64,
    pub position_us: i64,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
}

/// Session-bus address for this process: env override first, then the
/// standard per-user runtime dir (uid read from /proc — no extra deps).
pub fn session_address() -> String {
    if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !a.is_empty() {
            return a;
        }
    }
    if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
        if !d.is_empty() {
            // the wayland runtime dir (WSLg, some sandboxes) often has no
            // bus socket — only claim it when the socket is really there
            let path = format!("{d}/bus");
            if std::path::Path::new(&path).exists() {
                return format!("unix:path={path}");
            }
        }
    }
    let uid = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
        })
        .unwrap_or_else(|| "1000".into());
    format!("unix:path=/run/user/{uid}/bus")
}

/// A fresh connection with a short method timeout: a hung player can stall
/// one poll for half a second, never the shell's main loop for the zbus
/// default (25s).
fn connect() -> Result<Connection, String> {
    Builder::address(session_address().as_str())
        .map_err(|e| e.to_string())?
        .method_timeout(Duration::from_millis(500))
        .build()
        .map_err(|e| e.to_string())
}

/// Read the preferred player on the session bus — `Playing` wins, then
/// `Paused`, then anything else — or `None` when no MPRIS name exists.
/// One blocking poll; the shell paces the calls itself.
pub fn snapshot() -> Option<PlayerInfo> {
    let conn = connect().ok()?;
    let names = zbus::blocking::fdo::DBusProxy::new(&conn)
        .ok()?
        .list_names()
        .ok()?;
    let mut best: Option<(u8, PlayerInfo)> = None;
    for name in names.iter().filter(|n| n.starts_with(MPRIS_PREFIX)) {
        let Some(info) = read_player(&conn, name) else {
            continue;
        };
        let rank = match info.status.as_str() {
            "Playing" => 0,
            "Paused" => 1,
            _ => 2,
        };
        if best.as_ref().map_or(true, |(r, _)| rank < *r) {
            let found_playing = rank == 0;
            best = Some((rank, info));
            if found_playing {
                break;
            }
        }
    }
    best.map(|(_, info)| info)
}

/// Transport: each call builds its own short-lived connection — these run
/// on rare key presses, not on the poll path.
pub fn play_pause(bus_name: &str) -> Result<(), String> {
    control(bus_name, |p| p.toggle())
}

pub fn next_track(bus_name: &str) -> Result<(), String> {
    control(bus_name, |p| p.next())
}

pub fn previous_track(bus_name: &str) -> Result<(), String> {
    control(bus_name, |p| p.previous())
}

fn control(
    bus: &str,
    call: impl FnOnce(&PlayerProxyBlocking<'_>) -> zbus::Result<()>,
) -> Result<(), String> {
    let conn = connect()?;
    let player = PlayerProxyBlocking::builder(&conn)
        .destination(bus)
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    call(&player).map_err(|e| e.to_string())
}

/// Full state of one player; `None` when the name vanished mid-read or
/// exposes no `Player` interface.
fn read_player(conn: &Connection, bus: &str) -> Option<PlayerInfo> {
    let root = MprisRootProxyBlocking::builder(conn)
        .destination(bus)
        .ok()?
        .build()
        .ok()?;
    let player = PlayerProxyBlocking::builder(conn)
        .destination(bus)
        .ok()?
        .build()
        .ok()?;
    // without a Player interface this call fails — skip the name entirely
    let status = player.playback_status().ok()?;
    let meta = player.metadata().unwrap_or_default();
    Some(PlayerInfo {
        bus_name: bus.to_string(),
        identity: root.identity().unwrap_or_else(|_| bus.to_string()),
        status,
        title: meta_str(&meta, "xesam:title"),
        artists: meta_list(&meta, "xesam:artist"),
        album: meta_str(&meta, "xesam:album"),
        art_url: meta_str(&meta, "mpris:artUrl"),
        length_us: meta_num(&meta, "mpris:length"),
        position_us: player.position().unwrap_or(0),
        can_play: player.can_play().unwrap_or(true),
        can_pause: player.can_pause().unwrap_or(true),
        can_next: player.can_go_next().unwrap_or(true),
        can_prev: player.can_go_previous().unwrap_or(true),
        can_seek: player.can_seek().unwrap_or(true),
    })
}

/// Metadata string; some players hand `xesam:artist` as a single-element
/// array instead of a bare string, so both shapes read as one string.
fn meta_str(meta: &HashMap<String, OwnedValue>, key: &str) -> String {
    match meta.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::Array(a)) => a
            .first()
            .and_then(|v| match v {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Metadata string list (`xesam:artist` can be one string or many).
fn meta_list(meta: &HashMap<String, OwnedValue>, key: &str) -> Vec<String> {
    match meta.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => vec![s.to_string()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Metadata integer (`mpris:length`, microseconds).
fn meta_num(meta: &HashMap<String, OwnedValue>, key: &str) -> i64 {
    match meta.get(key).map(|v| &**v) {
        Some(Value::I64(v)) => *v,
        Some(Value::U64(v)) => *v as i64,
        Some(Value::I32(v)) => *v as i64,
        Some(Value::U32(v)) => *v as i64,
        _ => 0,
    }
}
