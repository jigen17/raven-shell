//! UPower battery state over D-Bus — event-driven, never polled.
//!
//! [`spawn`] starts one thread that owns an async zbus connection: it
//! waits for the daemon (parked, no polling), reads `OnBattery` and every
//! device once — parallel, 500ms-capped — then only reacts to UPower's
//! own signals (`PropertiesChanged`, `DeviceAdded`, `DeviceRemoved`) and
//! its lifetime (`NameOwnerChanged`), pushing a fresh [`PowerState`]
//! snapshot into the shell's calloop channel on every change. Where the
//! daemon isn't running at all (WSL), the thread parks until it appears.

use std::collections::HashMap;

use futures_util::future::join_all;
use futures_util::StreamExt;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::message::Type;
use zbus::proxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, Message, MessageStream};

use super::{timed, vanished};

pub const UP_SERVICE: &str = "org.freedesktop.UPower";
const UP_PATH: &str = "/org/freedesktop/UPower";
const ROOT_IFACE: &str = "org.freedesktop.UPower";
const DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";

/// One battery (or line-power) device as UPower reports it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DeviceInfo {
    pub path: String,
    pub native_path: String,
    pub percentage: f64,
    /// UPower device state: 0 unknown, 1 charging, 2 discharging,
    /// 3 fully charged, 4 pending charge, 5 pending discharge.
    pub state: u32,
    pub time_to_empty_s: i64,
    pub time_to_full_s: i64,
    pub icon_name: String,
    pub present: bool,
    pub power_supply: bool,
}

/// What the shell needs to draw a battery indicator.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PowerState {
    pub on_battery: bool,
    pub devices: Vec<DeviceInfo>,
}

/// Full-state snapshots: a handful of devices at most, so the diffing
/// (redraw or not) lives in the shell, not here.
#[derive(Clone, Debug, PartialEq)]
pub enum PowerEvent {
    Update(PowerState),
}

#[proxy(
    interface = "org.freedesktop.UPower",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower"
)]
pub trait UPower {
    fn enumerate_devices(&self) -> zbus::Result<Vec<OwnedObjectPath>>;
}

/// Start the watcher on its own thread. `on_event` runs from that thread
/// with a fresh [`PowerState`] whenever anything changed.
pub fn spawn<F>(on_event: F) -> std::io::Result<std::thread::JoinHandle<()>>
where
    F: Fn(PowerEvent) + Send + 'static,
{
    std::thread::Builder::new()
        .name("upower-watcher".into())
        .spawn(move || async_io::block_on(watch(on_event)))
}

async fn watch<F>(on_event: F)
where
    F: Fn(PowerEvent),
{
    loop {
        match drive(&on_event).await {
            // the daemon bounced or appeared: full re-init from scratch
            Ok(()) => log::debug!("upower: reinitializing watcher"),
            Err(e) => {
                log::warn!("upower watcher stopped: {e}");
                return;
            }
        }
    }
}

async fn drive<F>(on_event: &F) -> Result<(), String>
where
    F: Fn(PowerEvent),
{
    let conn = Connection::session()
        .await
        .map_err(|e| format!("session bus: {e}"))?;

    // Parked (never polled) until UPower first owns its name.
    let owner = wait_for_upower(&conn).await?;

    // First contact: root + every device, parallel and capped — a full
    // snapshot before any signal can arrive.
    let mut on_battery = false;
    let mut devices: HashMap<String, DeviceInfo> = HashMap::new();
    seed(&conn, &mut on_battery, &mut devices).await;
    on_event(snapshot(&on_battery, &devices));

    // One stream carries everything UPower itself emits — its unique
    // name is the sender of PropertiesChanged, DeviceAdded and
    // DeviceRemoved alike. The lifetime stream watches the well-known
    // name so a daemon restart re-inits the (now stale) sender filter.
    let sig_rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(owner.as_str())
        .map_err(|e| e.to_string())?
        .build();
    let mut signals = MessageStream::for_match_rule(sig_rule, &conn, None)
        .await
        .map_err(|e| e.to_string())?
        .fuse();
    let life_rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("org.freedesktop.DBus")
        .map_err(|e| e.to_string())?
        .member("NameOwnerChanged")
        .map_err(|e| e.to_string())?
        .arg(0, UP_SERVICE)
        .map_err(|e| e.to_string())?
        .build();
    let mut lifecycle = MessageStream::for_match_rule(life_rule, &conn, None)
        .await
        .map_err(|e| e.to_string())?
        .fuse();

    loop {
        futures_util::select! {
            msg = lifecycle.next() => match msg {
                // left the bus or restarted under a new unique name —
                // either way this stream's sender filter is now wrong
                Some(Ok(_)) => return Ok(()),
                Some(Err(e)) => return Err(format!("name-owner stream: {e}")),
                None => return Err("name-owner stream closed".into()),
            },
            msg = signals.next() => match msg {
                Some(Ok(msg)) => handle_signal(&conn, msg, &mut on_battery, &mut devices, on_event).await?,
                Some(Err(e)) => return Err(format!("upower signal stream: {e}")),
                None => return Err("upower signal stream closed".into()),
            },
        }
    }
}

/// UPower's current unique name. If the daemon isn't up yet, park on
/// `NameOwnerChanged` until it is — no polling, no timeout.
async fn wait_for_upower(conn: &Connection) -> Result<String, String> {
    let dbus = DBusProxy::new(conn)
        .await
        .map_err(|e| format!("dbus proxy: {e}"))?;
    let name: zbus::names::BusName<'_> = UP_SERVICE
        .try_into()
        .expect("static bus name");
    match timed(format!("owner of {UP_SERVICE}"), dbus.get_name_owner(name)).await {
        Ok(Ok(owner)) => return Ok(owner.to_string()),
        // the bus itself misbehaved — not a missing daemon
        Ok(Err(e)) if !vanished(&e) => return Err(format!("bus: {e}")),
        Ok(Err(_)) => {}
        Err(e) => log::debug!("upower: {e} — parking until it appears"),
    }
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("org.freedesktop.DBus")
        .map_err(|e| e.to_string())?
        .member("NameOwnerChanged")
        .map_err(|e| e.to_string())?
        .arg(0, UP_SERVICE)
        .map_err(|e| e.to_string())?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, conn, None)
        .await
        .map_err(|e| e.to_string())?;
    while let Some(msg) = stream.next().await {
        let msg = msg.map_err(|e| format!("name-owner stream: {e}"))?;
        let (_name, _old, new) = msg
            .body()
            .deserialize::<(String, String, String)>()
            .map_err(|e| format!("NameOwnerChanged args: {e}"))?;
        if !new.is_empty() {
            return Ok(new);
        }
    }
    Err("session bus closed while waiting for UPower".into())
}

/// Read the root state and every device in parallel (each capped), then
/// publish the first snapshot.
async fn seed(
    conn: &Connection,
    on_battery: &mut bool,
    devices: &mut HashMap<String, DeviceInfo>,
) {
    match read_on_battery(conn).await {
        Ok(v) => *on_battery = v,
        Err(e) => log::debug!("upower: {e}"),
    }
    let upower = match UPowerProxy::new(conn).await {
        Ok(u) => u,
        Err(e) => {
            log::debug!("upower: proxy: {e}");
            return;
        }
    };
    let paths = match timed("enumerate devices".into(), upower.enumerate_devices()).await {
        Ok(Ok(paths)) => paths,
        Ok(Err(e)) => {
            log::debug!("upower: enumerate: {e}");
            return;
        }
        Err(e) => {
            log::debug!("upower: {e}");
            return;
        }
    };
    let reads = join_all(paths.iter().map(|p| {
        let path = p.to_string();
        async move {
            let res = read_device(conn, &path).await;
            (path, res)
        }
    }))
    .await;
    for (path, res) in reads {
        match res {
            Ok(Some(info)) => {
                devices.insert(path, info);
            }
            Ok(None) => {}
            Err(e) => log::debug!("upower: {path}: {e}"),
        }
    }
}

/// One UPower signal handled: re-read only what the signal names, then
/// publish the updated snapshot.
async fn handle_signal<F>(
    conn: &Connection,
    msg: Message,
    on_battery: &mut bool,
    devices: &mut HashMap<String, DeviceInfo>,
    on_event: &F,
) -> Result<(), String>
where
    F: Fn(PowerEvent),
{
    let member = msg
        .header()
        .member()
        .map(|m| m.as_str().to_owned())
        .unwrap_or_default();
    match member.as_str() {
        "PropertiesChanged" => {
            let body = msg.body();
            let (iface, _changed, _invalidated) = body
                .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                .map_err(|e| format!("PropertiesChanged args: {e}"))?;
            if iface == ROOT_IFACE {
                match read_on_battery(conn).await {
                    Ok(v) => *on_battery = v,
                    Err(e) => log::debug!("upower: {e} — keeping last state"),
                }
            } else if iface == DEVICE_IFACE {
                let Some(path) = msg.header().path().map(|p| p.as_str().to_owned()) else {
                    return Ok(());
                };
                match read_device(conn, &path).await {
                    Ok(Some(info)) => {
                        devices.insert(path, info);
                    }
                    Ok(None) => {
                        devices.remove(&path);
                    }
                    Err(e) => log::debug!("upower: {path}: {e} — keeping last state"),
                }
            }
        }
        "DeviceAdded" => {
            let path = msg
                .body()
                .deserialize::<OwnedObjectPath>()
                .map_err(|e| format!("DeviceAdded args: {e}"))?
                .to_string();
            match read_device(conn, &path).await {
                Ok(Some(info)) => {
                    devices.insert(path, info);
                }
                Ok(None) => {}
                Err(e) => log::debug!("upower: {path}: {e}"),
            }
        }
        "DeviceRemoved" => {
            let path = msg
                .body()
                .deserialize::<OwnedObjectPath>()
                .map_err(|e| format!("DeviceRemoved args: {e}"))?
                .to_string();
            devices.remove(&path);
        }
        // another UPower signal we don't model — nothing to publish
        _ => return Ok(()),
    }
    on_event(snapshot(on_battery, devices));
    Ok(())
}

fn snapshot(on_battery: &bool, devices: &HashMap<String, DeviceInfo>) -> PowerEvent {
    let mut list: Vec<DeviceInfo> = devices.values().cloned().collect();
    list.sort_by(|a, b| a.path.cmp(&b.path));
    PowerEvent::Update(PowerState {
        on_battery: *on_battery,
        devices: list,
    })
}

/// `OnBattery` from the root object, capped like every other read.
async fn read_on_battery(conn: &Connection) -> Result<bool, String> {
    timed("read OnBattery".into(), read_on_battery_inner(conn)).await?
}

async fn read_on_battery_inner(conn: &Connection) -> Result<bool, String> {
    let props = props_at(conn, UP_PATH).await?;
    let root_iface: zbus::names::InterfaceName = ROOT_IFACE
        .try_into()
        .expect("static interface name");
    let map = props
        .get_all(root_iface)
        .await
        .map_err(|e| format!("root properties: {e}"))?;
    Ok(prop_bool(&map, "OnBattery", false))
}

/// One device via a single `GetAll`. `Ok(None)` — the device left the
/// bus (or never existed): remove it, don't error. `Err` — timeout or
/// real failure: keep the last state.
async fn read_device(conn: &Connection, path: &str) -> Result<Option<DeviceInfo>, String> {
    timed(format!("read {path}"), read_device_inner(conn, path)).await?
}

async fn read_device_inner(conn: &Connection, path: &str) -> Result<Option<DeviceInfo>, String> {
    let props = props_at(conn, path).await?;
    let iface: zbus::names::InterfaceName = DEVICE_IFACE
        .try_into()
        .expect("static interface name");
    let map = match props.get_all(iface).await {
        Ok(map) => map,
        Err(e) if vanished(&e) => return Ok(None),
        Err(e) => return Err(format!("{path}: {e}")),
    };
    Ok(Some(DeviceInfo {
        path: path.to_string(),
        native_path: prop_str(&map, "NativePath"),
        percentage: prop_f64(&map, "Percentage", 0.0),
        state: prop_u32(&map, "State"),
        time_to_empty_s: prop_i64(&map, "TimeToEmpty"),
        time_to_full_s: prop_i64(&map, "TimeToFull"),
        icon_name: prop_str(&map, "IconName"),
        present: prop_bool(&map, "IsPresent", true),
        power_supply: prop_bool(&map, "PowerSupply", true),
    }))
}

/// A `org.freedesktop.DBus.Properties` proxy aimed at one object of the
/// UPower service — the batch-`GetAll` read every helper shares.
async fn props_at<'a>(conn: &'a Connection, path: &'a str) -> Result<PropertiesProxy<'a>, String> {
    PropertiesProxy::builder(conn)
        .destination(UP_SERVICE)
        .map_err(|e| e.to_string())?
        .path(path)
        .map_err(|e| e.to_string())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())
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

fn prop_u32(map: &HashMap<String, OwnedValue>, key: &str) -> u32 {
    match map.get(key).map(|v| &**v) {
        Some(Value::U32(v)) => *v,
        Some(Value::I32(v)) => *v as u32,
        _ => 0,
    }
}

fn prop_i64(map: &HashMap<String, OwnedValue>, key: &str) -> i64 {
    match map.get(key).map(|v| &**v) {
        Some(Value::I64(v)) => *v,
        Some(Value::U64(v)) => *v as i64,
        Some(Value::I32(v)) => *v as i64,
        Some(Value::U32(v)) => *v as i64,
        _ => 0,
    }
}

fn prop_str(map: &HashMap<String, OwnedValue>, key: &str) -> String {
    match map.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    }
}
