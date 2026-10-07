//! MPRIS players over D-Bus — event-driven, never polled.
//!
//! [`spawn`] starts one thread that owns an async zbus connection: it
//! subscribes first, discovers every player (building a well-known →
//! unique-owner map), reads them all in parallel with 500ms caps — then
//! only reacts to bus events: a player appeared or left
//! (`NameOwnerChanged`), a player property changed (`PropertiesChanged`),
//! a seek (`Seeked`). Each event re-reads just the player it came from
//! and pushes an [`MprisEvent`] into the shell's calloop channel; the
//! shell builds its player list purely from those events. Transport
//! calls stay blocking: rare key presses, never the event path.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::future::join_all;
use futures_util::StreamExt;
use zbus::blocking::connection::{Builder as BlockingBuilder, Connection as BlockingConn};
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::message::Type;
use zbus::proxy;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, Message, MessageStream};

use super::{timed, vanished};

pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
/// The player interface name — the `PropertiesChanged` arg0 filter at the
/// bus, and the interface both `GetAll` reads use.
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
/// `playerctld` mirrors whichever player is active, so every track would
/// land on the card twice; the mirror loses to the real player.
const MIRROR: &str = "playerctld";

#[proxy(
    interface = "org.mpris.MediaPlayer2.Player",
    default_path = "/org/mpris/MediaPlayer2"
)]
pub trait Player {
    fn play(&self) -> zbus::Result<()>;
    fn pause(&self) -> zbus::Result<()>;
    #[zbus(name = "PlayPause")]
    fn toggle_play_pause(&self) -> zbus::Result<()>;
    fn stop(&self) -> zbus::Result<()>;
    fn next(&self) -> zbus::Result<()>;
    fn previous(&self) -> zbus::Result<()>;
    fn seek(&self, offset_us: i64) -> zbus::Result<()>;
    fn set_position(
        &self,
        track_id: zbus::zvariant::ObjectPath<'_>,
        position_us: i64,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn loop_status(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn set_loop_status(&self, status: &str) -> zbus::Result<()>;
    #[zbus(property)]
    fn shuffle(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_shuffle(&self, shuffle: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn volume(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn set_volume(&self, volume: f64) -> zbus::Result<()>;
    #[zbus(property)]
    fn metadata(&self) -> zbus::Result<HashMap<String, OwnedValue>>;
    /// MPRIS `Position` (µs). Read-only and never signals — the watcher
    /// snapshots it via GetAll; callers should interpolate locally while
    /// playing instead of calling this.
    #[zbus(property)]
    fn position(&self) -> zbus::Result<i64>;
}

#[proxy(
    interface = "org.mpris.MediaPlayer2",
    default_path = "/org/mpris/MediaPlayer2"
)]
pub trait MprisRoot {
    #[zbus(property)]
    fn identity(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn desktop_entry(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn can_raise(&self) -> zbus::Result<bool>;
    fn raise(&self) -> zbus::Result<()>;
    fn quit(&self) -> zbus::Result<()>;
}

/// Consolidated state snapshot for a specific media player.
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
    pub volume: f64,
    pub shuffle: bool,
    pub loop_status: String,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
}

/// What the watcher tells the shell about. The shell's `media_players`
/// list is built purely from these — there is no poll behind them.
#[derive(Clone, Debug, PartialEq)]
pub enum MprisEvent {
    /// A player appeared or one of its properties changed: replace the
    /// entry with this `bus_name` (insert it if new).
    Upsert(PlayerInfo),
    /// The player behind this well-known bus name is gone (or unreadable).
    Removed(String),
}

pub struct MprisManager {
    conn: Connection,
}

impl MprisManager {
    /// Initialize a connection to the session D-Bus.
    pub async fn new() -> Result<Self, zbus::Error> {
        let conn = Connection::session().await?;
        Ok(Self { conn })
    }

    /// List all currently available MPRIS bus names (e.g.
    /// `org.mpris.MediaPlayer2.spotify`), minus the playerctld mirror.
    pub async fn list_players(&self) -> Result<Vec<String>, zbus::Error> {
        let dbus = DBusProxy::new(&self.conn).await?;
        let names = dbus.list_names().await?;
        Ok(names
            .into_iter()
            .filter(|n| n.as_str().starts_with(MPRIS_PREFIX))
            .filter(|n| !n.as_str()[MPRIS_PREFIX.len()..].starts_with(MIRROR))
            .map(|n| n.to_string())
            .collect())
    }

    /// Read every available player in parallel, each read capped at
    /// 500ms: one hung Firefox must not delay the others (let alone a
    /// sequential loop behind it).
    pub async fn get_all_players_info(&self) -> Vec<PlayerInfo> {
        let Ok(names) = self.list_players().await else {
            return Vec::new();
        };
        join_all(names.iter().map(|n| self.read_timed(n)))
            .await
            .into_iter()
            .filter_map(|res| res.ok().flatten())
            .collect()
    }

    /// Select active player automatically (`Playing` > `Paused` > `Stopped`).
    pub async fn snapshot_active(&self) -> Result<Option<PlayerInfo>, zbus::Error> {
        let players = self.get_all_players_info().await;
        if players.is_empty() {
            return Ok(None);
        }

        let best = players.into_iter().min_by_key(|p| match p.status.as_str() {
            "Playing" => 0,
            "Paused" => 1,
            _ => 2,
        });

        Ok(best)
    }

    /// Reads player details via batch property calls (`GetAll` per
    /// interface). `Ok(None)` — the name vanished or exposes no usable
    /// `Player` interface: skip it, never show it. `Err` — a real failure
    /// (timeout, disconnect): the caller keeps its last state instead of
    /// flashing an empty card.
    pub async fn read_player(&self, bus_name: &str) -> Result<Option<PlayerInfo>, String> {
        let props = PropertiesProxy::builder(&self.conn)
            .destination(bus_name)
            .map_err(|e| e.to_string())?
            .path("/org/mpris/MediaPlayer2")
            .map_err(|e| e.to_string())?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|e| e.to_string())?;

        let player_iface: zbus::names::InterfaceName =
            PLAYER_IFACE.try_into().expect("static interface name");
        let root_iface: zbus::names::InterfaceName = "org.mpris.MediaPlayer2"
            .try_into()
            .expect("static interface name");

        let player_props = match props.get_all(player_iface).await {
            Ok(map) => map,
            Err(e) if vanished(&e) => return Ok(None),
            Err(e) => return Err(format!("{bus_name}: {e}")),
        };

        let status = meta_str(&player_props, "PlaybackStatus");
        if status.is_empty() {
            // implements the interface but not the spec — not worth showing
            return Ok(None);
        }

        let identity = meta_str(
            &props.get_all(root_iface).await.unwrap_or_default(),
            "Identity",
        );
        let identity = if identity.is_empty() {
            bus_name
                .strip_prefix(MPRIS_PREFIX)
                .unwrap_or(bus_name)
                .to_string()
        } else {
            identity
        };

        let meta = player_props
            .get("Metadata")
            .cloned()
            .and_then(|v| HashMap::<String, OwnedValue>::try_from(v).ok())
            .unwrap_or_default();

        Ok(Some(PlayerInfo {
            bus_name: bus_name.to_string(),
            identity,
            status,
            title: meta_str(&meta, "xesam:title"),
            artists: meta_list(&meta, "xesam:artist"),
            album: meta_str(&meta, "xesam:album"),
            art_url: meta_str(&meta, "mpris:artUrl"),
            length_us: meta_num(&meta, "mpris:length"),
            position_us: meta_num(&player_props, "Position"),
            volume: prop_f64(&player_props, "Volume", 1.0),
            shuffle: prop_bool(&player_props, "Shuffle", false),
            loop_status: meta_str(&player_props, "LoopStatus"),
            can_play: prop_bool(&player_props, "CanPlay", true),
            can_pause: prop_bool(&player_props, "CanPause", true),
            can_next: prop_bool(&player_props, "CanGoNext", true),
            can_prev: prop_bool(&player_props, "CanGoPrevious", true),
            can_seek: prop_bool(&player_props, "CanSeek", true),
        }))
    }

    /// [`read_player`] capped at 500ms — a busy player delays its own
    /// card, never the watcher loop.
    pub async fn read_timed(&self, bus_name: &str) -> Result<Option<PlayerInfo>, String> {
        timed(format!("read {bus_name}"), self.read_player(bus_name)).await?
    }

    /// Player-specific proxy instance for issuing transport control commands.
    pub async fn player<'a>(&'a self, bus_name: &'a str) -> Result<PlayerProxy<'a>, zbus::Error> {
        PlayerProxy::builder(&self.conn)
            .destination(bus_name)?
            .build()
            .await
    }

    /// `PropertiesChanged` for MPRIS player interfaces only — arg0
    /// filtering happens at the bus, so every other service's property
    /// traffic never wakes this thread. Yields the raw signal; the
    /// sender (a unique name) gets attributed via the discovery map.
    pub async fn listen_player_changes(&self) -> Result<MessageStream, zbus::Error> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("org.freedesktop.DBus.Properties")?
            .member("PropertiesChanged")?
            .arg(0, PLAYER_IFACE)?
            .build();
        MessageStream::for_match_rule(rule, &self.conn, None).await
    }

    /// `Seeked` — a position jump. `Position` is a non-signalling
    /// property, so this (plus a status change) is the only fresh-position
    /// read; between events the UI advances the position locally.
    pub async fn listen_seeked(&self) -> Result<MessageStream, zbus::Error> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface(PLAYER_IFACE)?
            .member("Seeked")?
            .build();
        MessageStream::for_match_rule(rule, &self.conn, None).await
    }

    /// Players appearing on or leaving the bus (e.g. Spotify launched,
    /// VLC closed). Yields raw `NameOwnerChanged` signals; the caller
    /// picks the ones that are MPRIS names.
    pub async fn listen_player_lifecycle(&self) -> Result<MessageStream, zbus::Error> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .build();
        MessageStream::for_match_rule(rule, &self.conn, None).await
    }
}

/// Start the watcher on its own thread. `on_event` runs from that thread
/// for every player change; the thread rides until the process exits.
pub fn spawn<F>(on_event: F) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(MprisEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("mpris-watcher".into())
        .spawn(move || async_io::block_on(watch(on_event)))
}

async fn watch<F>(on_event: F)
where
    F: Fn(MprisEvent),
{
    if let Err(e) = drive(&on_event).await {
        log::warn!("mpris watcher stopped: {e}");
    }
}

async fn drive<F>(on_event: &F) -> Result<(), String>
where
    F: Fn(MprisEvent),
{
    let mgr = MprisManager::new()
        .await
        .map_err(|e| format!("session bus: {e}"))?;
    let dbus = DBusProxy::new(&mgr.conn)
        .await
        .map_err(|e| format!("dbus proxy: {e}"))?;

    // Subscribe before discovering: a player appearing between the
    // listing and the first read still reaches us (queued, replayed).
    let mut changes = mgr
        .listen_player_changes()
        .await
        .map_err(|e| e.to_string())?
        .fuse();
    let mut seeked = mgr.listen_seeked().await.map_err(|e| e.to_string())?.fuse();
    let mut lifecycle = mgr
        .listen_player_lifecycle()
        .await
        .map_err(|e| e.to_string())?
        .fuse();

    // Discovery: well-known → unique owner map. Signals only carry the
    // unique sender, so without this a changed player is unattributable.
    let players = mgr
        .list_players()
        .await
        .map_err(|e| format!("list names: {e}"))?;
    let owners = join_all(players.iter().map(|n| {
        let n = n.clone();
        let dbus = &dbus;
        async move {
            let bus: zbus::names::BusName<'_> = n
                .as_str()
                .try_into()
                .expect("listed name is a valid bus name");
            let owner = timed(format!("owner of {n}"), dbus.get_name_owner(bus)).await;
            (n, owner)
        }
    }))
    .await;
    let mut by_well: HashMap<String, String> = HashMap::new();
    for (name, owner) in owners {
        match owner {
            Ok(Ok(unique)) => {
                by_well.insert(name, unique.to_string());
            }
            Ok(Err(e)) => log::debug!("mpris: owner of {name}: {e}"),
            Err(e) => log::debug!("mpris: {e}"),
        }
    }

    // First contact: every player read in parallel — the card is warm
    // before it ever opens, and no poll ever runs afterwards.
    for res in join_all(players.iter().map(|n| mgr.read_timed(n))).await {
        match res {
            Ok(Some(info)) => on_event(MprisEvent::Upsert(info)),
            Ok(None) => {}
            Err(e) => log::debug!("mpris: {e}"),
        }
    }

    loop {
        futures_util::select! {
            msg = lifecycle.next() => match msg {
                Some(Ok(msg)) => lifecycle_event(&mgr, msg, &mut by_well, on_event).await?,
                Some(Err(e)) => return Err(format!("name-owner stream: {e}")),
                None => return Err("name-owner stream closed".into()),
            },
            msg = changes.next() => match msg {
                Some(Ok(msg)) => re_read_sender(&mgr, msg, &by_well, on_event).await?,
                Some(Err(e)) => return Err(format!("properties stream: {e}")),
                None => return Err("properties stream closed".into()),
            },
            msg = seeked.next() => match msg {
                Some(Ok(msg)) => re_read_sender(&mgr, msg, &by_well, on_event).await?,
                Some(Err(e)) => return Err(format!("seeked stream: {e}")),
                None => return Err("seeked stream closed".into()),
            },
        }
    }
}

/// A name's owner changed: a player appeared (read it once, `Upsert`) or
/// left (`Removed`). Mirrors (`playerctld`) and non-MPRIS names are
/// filtered before anything else happens.
async fn lifecycle_event<F>(
    mgr: &MprisManager,
    msg: Message,
    by_well: &mut HashMap<String, String>,
    on_event: &F,
) -> Result<(), String>
where
    F: Fn(MprisEvent),
{
    let (name, _old, new) = msg
        .body()
        .deserialize::<(String, String, String)>()
        .map_err(|e| format!("NameOwnerChanged args: {e}"))?;
    if !name.starts_with(MPRIS_PREFIX) || name[MPRIS_PREFIX.len()..].starts_with(MIRROR) {
        return Ok(());
    }
    if new.is_empty() {
        by_well.remove(&name);
        log::debug!("mpris: {name} left the bus");
        on_event(MprisEvent::Removed(name));
        return Ok(());
    }
    by_well.insert(name.clone(), new);
    match mgr.read_timed(&name).await {
        Ok(Some(info)) => on_event(MprisEvent::Upsert(info)),
        // a name with no usable Player interface (a launcher, a stub):
        // nothing to show, and nothing that was shown stays
        Ok(None) => {}
        Err(e) => log::debug!("mpris: {name}: {e} — keeping last state"),
    }
    Ok(())
}

/// `PropertiesChanged` / `Seeked` carry only the unique sender: attribute
/// it through the discovery map, then re-read just that one player.
async fn re_read_sender<F>(
    mgr: &MprisManager,
    msg: Message,
    by_well: &HashMap<String, String>,
    on_event: &F,
) -> Result<(), String>
where
    F: Fn(MprisEvent),
{
    let header = msg.header();
    let Some(sender) = header.sender() else {
        return Ok(());
    };
    let Some(well) = by_well
        .iter()
        .find(|(_, unique)| unique.as_str() == sender.as_str())
        .map(|(well, _)| well.clone())
    else {
        // filtered mirror or a player we never discovered — not ours
        return Ok(());
    };
    match mgr.read_timed(&well).await {
        Ok(Some(info)) => on_event(MprisEvent::Upsert(info)),
        // vanished mid-read or a stub interface: drop it from the card
        Ok(None) => on_event(MprisEvent::Removed(well)),
        // timeout / disconnect: keep the last state, never flash empty
        Err(e) => log::debug!("mpris: {well}: {e} — keeping last state"),
    }
    Ok(())
}

/// Transport: each call builds its own short-lived connection — these run
/// on rare key presses, not on the watcher path.
pub fn play_pause(bus_name: &str) -> Result<(), String> {
    control(bus_name, |p| p.toggle_play_pause())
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

/// A fresh connection with a short method timeout: a hung player can
/// stall one transport call for half a second, never longer (the zbus
/// default is 25s).
fn connect() -> Result<BlockingConn, String> {
    BlockingBuilder::address(session_address().as_str())
        .map_err(|e| e.to_string())?
        .method_timeout(Duration::from_millis(500))
        .build()
        .map_err(|e| e.to_string())
}

// Helpers for reading zvariant variants safely
fn meta_str(map: &HashMap<String, OwnedValue>, key: &str) -> String {
    match map.get(key).map(|v| &**v) {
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

fn meta_list(map: &HashMap<String, OwnedValue>, key: &str) -> Vec<String> {
    match map.get(key).map(|v| &**v) {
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

/// Metadata number (`mpris:length`, `Position`): players disagree on the
/// wire type, so every integer flavour — plus f64 and a stringified
/// number — reads as `i64`.
fn meta_num(map: &HashMap<String, OwnedValue>, key: &str) -> i64 {
    match map.get(key).map(|v| &**v) {
        Some(Value::I64(v)) => *v,
        Some(Value::U64(v)) => *v as i64,
        Some(Value::I32(v)) => *v as i64,
        Some(Value::U32(v)) => *v as i64,
        Some(Value::I16(v)) => *v as i64,
        Some(Value::U16(v)) => *v as i64,
        Some(Value::U8(v)) => *v as i64,
        Some(Value::F64(v)) => *v as i64,
        Some(Value::Str(s)) => s.to_string().parse().unwrap_or(0),
        _ => 0,
    }
}

fn prop_bool(map: &HashMap<String, OwnedValue>, key: &str, default: bool) -> bool {
    match map.get(key).map(|v| &**v) {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}

fn prop_f64(map: &HashMap<String, OwnedValue>, key: &str, default: f64) -> f64 {
    match map.get(key).map(|v| &**v) {
        Some(Value::F64(f)) => *f,
        _ => default,
    }
}
