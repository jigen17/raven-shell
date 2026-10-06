// MPRIS players: track state, art, playback control (zbus).
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use zbus::blocking::connection::{Builder, Connection};
use zbus::proxy;
use zbus::zvariant::{OwnedValue, Value};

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

thread_local! {
    /// Shared session-bus connection, reused across polls: the handshake
    /// alone cost more than the reads it carried. Taken for the duration
    /// of a poll and put back, so the borrow checker never sees it in use.
    static CONN: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

/// Read the preferred player on the session bus — `Playing` wins, then
/// `Paused`, then anything else. One blocking poll; the shell paces the
/// calls itself.
///
/// `Ok(None)` means no MPRIS name exists (nothing is playing — show the
/// empty card). `Err` means the bus or every player misbehaved — a Firefox
/// busy decoding can blow the 500ms timeout answering property reads — and
/// the caller keeps its last state instead of flashing an empty card.
pub fn snapshot() -> Result<Option<PlayerInfo>, String> {
    let conn = match CONN.with(|slot| slot.borrow_mut().take()) {
        Some(conn) => conn,
        None => connect()?,
    };
    let (result, bus_ok) = poll_players(&conn);
    if bus_ok {
        CONN.with(|slot| *slot.borrow_mut() = Some(conn));
    }
    result
}

/// Read every MPRIS name on `conn`. The bool reports whether the bus
/// itself behaved: a failed name listing indicts the connection (the
/// caller drops it), a stalled player does not (reconnecting every poll
/// would waste the reuse).
fn poll_players(conn: &Connection) -> (Result<Option<PlayerInfo>, String>, bool) {
    let names = match zbus::blocking::fdo::DBusProxy::new(conn) {
        Ok(bus) => match bus.list_names() {
            Ok(names) => names,
            Err(e) => return (Err(format!("list names: {e}")), false),
        },
        Err(e) => return (Err(format!("bus proxy: {e}")), false),
    };
    let mut best: Option<(u8, PlayerInfo)> = None;
    let mut first_err: Option<String> = None;
    for name in names.iter().filter(|n| n.starts_with(MPRIS_PREFIX)) {
        match read_player(conn, name) {
            Ok(Some(info)) => {
                let rank = match info.status.as_str() {
                    "Playing" => 0,
                    "Paused" => 1,
                    _ => 2,
                };
                if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                    let found_playing = rank == 0;
                    best = Some((rank, info));
                    if found_playing {
                        break;
                    }
                }
            }
            // vanished mid-poll or exposes no Player interface: skip it
            Ok(None) => continue,
            // one hung player must not hide a playing one — remember the
            // error and only report it if nothing at all was readable
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let out = if let Some((_, info)) = best {
        Ok(Some(info))
    } else {
        match first_err {
            Some(e) => Err(e),
            None => Ok(None),
        }
    };
    (out, true)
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
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .map_err(|e| e.to_string())?;
    call(&player).map_err(|e| e.to_string())
}

/// Full state of one player via a single `GetAll` per interface — the
/// per-property reads of the old version meant ~10 round trips per player,
/// each one more opportunity for a busy browser to miss the timeout.
/// `Ok(None)` — the name vanished or exposes no `Player` interface (skip
/// it). `Err` — a real failure (stall, disconnect): the caller must not
/// treat a slow player as "no player".
fn read_player(conn: &Connection, bus: &str) -> Result<Option<PlayerInfo>, String> {
    let props = zbus::blocking::fdo::PropertiesProxy::builder(conn)
        .destination(bus)
        .map_err(|e| e.to_string())?
        // Properties is a served interface — without a path the call has no
        // destination object ("Parameter `path` was not specified"). MPRIS
        // serves it at the standard object path for both interfaces.
        .path("/org/mpris/MediaPlayer2")
        .map_err(|e| e.to_string())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .map_err(|e| e.to_string())?;
    let player_iface: zbus::names::InterfaceName = "org.mpris.MediaPlayer2.Player"
        .try_into()
        .expect("static interface name");
    let root_iface: zbus::names::InterfaceName = "org.mpris.MediaPlayer2"
        .try_into()
        .expect("static interface name");
    let player = match props.get_all(player_iface) {
        Ok(all) => all,
        Err(e) if vanished(&e) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let status = meta_str(&player, "PlaybackStatus");
    if status.is_empty() {
        // implements the interface but not the spec — not worth showing
        return Ok(None);
    }
    let identity = props
        .get_all(root_iface)
        .map(|root| meta_str(&root, "Identity"))
        .unwrap_or_else(|_| bus.to_string());
    let meta = player
        .get("Metadata")
        .cloned()
        .and_then(|v| HashMap::<String, OwnedValue>::try_from(v).ok())
        .unwrap_or_default();
    Ok(Some(PlayerInfo {
        bus_name: bus.to_string(),
        identity,
        status,
        title: meta_str(&meta, "xesam:title"),
        artists: meta_list(&meta, "xesam:artist"),
        album: meta_str(&meta, "xesam:album"),
        art_url: meta_str(&meta, "mpris:artUrl"),
        length_us: meta_num(&meta, "mpris:length"),
        position_us: meta_num(&player, "Position"),
        can_play: prop_bool(&player, "CanPlay", true),
        can_pause: prop_bool(&player, "CanPause", true),
        can_next: prop_bool(&player, "CanGoNext", true),
        can_prev: prop_bool(&player, "CanGoPrevious", true),
        can_seek: prop_bool(&player, "CanSeek", true),
    }))
}

/// True when the error only means the name or interface is gone — the
/// player left the bus or never had a `Player` interface (skip, don't
/// report). Everything else — timeouts, disconnects — is real.
fn vanished(e: &zbus::fdo::Error) -> bool {
    matches!(
        e,
        zbus::fdo::Error::ServiceUnknown(_)
            | zbus::fdo::Error::NameHasNoOwner(_)
            | zbus::fdo::Error::UnknownMethod(_)
            | zbus::fdo::Error::UnknownObject(_)
            | zbus::fdo::Error::UnknownInterface(_)
            | zbus::fdo::Error::UnknownProperty(_)
    )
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

/// Boolean player property (`CanPlay` and friends) with the spec's
/// permissive default when the key is absent.
fn prop_bool(all: &HashMap<String, OwnedValue>, key: &str, default: bool) -> bool {
    match all.get(key).map(|v| &**v) {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}
