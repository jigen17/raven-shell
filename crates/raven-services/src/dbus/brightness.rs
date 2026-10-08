//! org.raven.Brightness — session-bus service for the brightness of every
//! controllable display, MPRIS/UPower style: ONE bus name, ONE object per
//! device, no polling on the client side.
//!
//!   /org/raven/Brightness                   org.raven.Brightness
//!       property  Devices -> [object paths]
//!       methods   SetAll(percent), StepAll(delta)
//!       signals   DeviceAdded(path), DeviceRemoved(path)
//!   /org/raven/Brightness/devices/<id>      org.raven.Brightness.Device
//!       properties Name, Connector, Percent, Raw, MaxRaw
//!       methods    Set(percent), Step(delta)
//!       changes    org.freedesktop.DBus.Properties.PropertiesChanged
//!
//! Cargo.toml:
//!   zbus   = "5"
//!   notify = "6"
//!
//! Try it on WSL with fake monitors:
//!   mkdir -p /tmp/fakebl/laptop /tmp/fakebl/dell
//!   for d in laptop dell; do echo 255 > /tmp/fakebl/$d/max_brightness; echo 100 > /tmp/fakebl/$d/brightness; done
//!   RAVEN_BACKLIGHT_ROOT=/tmp/fakebl cargo run
//!
//!   busctl --user tree org.raven.Brightness
//!   busctl --user get-property org.raven.Brightness /org/raven/Brightness org.raven.Brightness Devices
//!   busctl --user call org.raven.Brightness /org/raven/Brightness/devices/dell org.raven.Brightness.Device Set u 30
//!   busctl --user monitor org.raven.Brightness            # watch the signals
//!   echo 200 > /tmp/fakebl/laptop/brightness              # pretend a hotkey
//!   mkdir /tmp/fakebl/hdmi; echo 255 > /tmp/fakebl/hdmi/max_brightness; echo 50 > /tmp/fakebl/hdmi/brightness   # "plug in"
//!   rm -r /tmp/fakebl/dell                                # "unplug"
//!
//! On real hardware leave RAVEN_BACKLIGHT_ROOT unset: every device under
//! /sys/class/backlight is served and writes go through systemd-logind (no
//! root). External monitors show up there only when something exposes them
//! as backlight devices (the ddcci kernel driver does); otherwise they need
//! a DDC/CI backend, which would plug in next to `write_raw` / `read_raw`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use zbus::blocking::connection::Builder;
use zbus::blocking::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};
use zbus::{fdo, interface};

const NAME: &str = "org.raven.Brightness";
const ROOT_PATH: &str = "/org/raven/Brightness";
const MANAGER_IFACE: &str = "org.raven.Brightness";
const DEVICE_IFACE: &str = "org.raven.Brightness.Device";
const DEV_PREFIX: &str = "/org/raven/Brightness/devices/";

/// Safety net: one cheap directory scan + file reads every few seconds.
/// inotify does not see changes the kernel makes by itself (hardware keys)
/// on every driver; a udev monitor would replace this on real hardware.
const SAFETY_RECHECK: Duration = Duration::from_secs(5);

// ───────────────────────── per-device state ─────────────────────────

struct Shared {
    raw: AtomicU32,
    max: AtomicU32,
}

impl Shared {
    fn percent(&self) -> u32 {
        percent_of(
            self.raw.load(Ordering::Relaxed),
            self.max.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone)]
struct Dev {
    path: String,
    dir: PathBuf,
    shared: Arc<Shared>,
}

/// name (folder name, e.g. "intel_backlight") -> device
type Registry = Arc<Mutex<HashMap<String, Dev>>>;

fn percent_of(raw: u32, max: u32) -> u32 {
    if max == 0 {
        return 0;
    }
    ((raw as u64 * 100 + max as u64 / 2) / max as u64) as u32
}

fn raw_of(percent: u32, max: u32) -> u32 {
    let raw = (percent.min(100) as u64 * max as u64 + 50) / 100;
    // never write 0: on many panels that is "screen off"
    (raw as u32).clamp(1.min(max), max)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

// ───────────────────────── sysfs backend ─────────────────────────

fn read_u32(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_raw(dir: &Path) -> Option<u32> {
    // actual_brightness is what the hardware really shows; fall back for
    // drivers (and the fake folders) that only have `brightness`
    read_u32(&dir.join("actual_brightness")).or_else(|| read_u32(&dir.join("brightness")))
}

fn is_real_sysfs(dir: &Path) -> bool {
    dir.starts_with("/sys/class/backlight") || dir.starts_with("/sys/devices")
}

/// Best-effort mapping to a display connector ("eDP-1", "DP-2"), so clients
/// can match a device to a Hyprland monitor name. Empty when unknown (e.g.
/// intel_backlight points at the PCI device, not the connector).
fn connector_of(dir: &Path) -> String {
    let Ok(target) = std::fs::canonicalize(dir.join("device")) else {
        return String::new();
    };
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    match name.split_once('-') {
        Some((card, rest)) if card.starts_with("card") => rest.to_string(),
        _ => String::new(),
    }
}

/// Real panel: ask systemd-logind (works for the active session, no root).
/// Anything else (the fake folders): write the file.
fn write_raw(dir: &Path, raw: u32) -> Result<(), String> {
    if is_real_sysfs(dir) {
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("bad backlight path")?;
        let sys = Connection::system().map_err(|e| format!("system bus: {e}"))?;
        let via_logind = sys.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &("backlight", name, raw),
        );
        match via_logind {
            Ok(_) => Ok(()),
            Err(e) => {
                eprintln!("[brightness] logind SetBrightness failed ({e}), trying sysfs directly");
                std::fs::write(dir.join("brightness"), raw.to_string())
                    .map_err(|e| format!("sysfs write: {e}"))
            }
        }
    } else {
        std::fs::write(dir.join("brightness"), raw.to_string())
            .map_err(|e| format!("write fake brightness: {e}"))
    }
}

fn set_percent(dir: &Path, shared: &Shared, percent: u32) -> Result<(), String> {
    let max = shared.max.load(Ordering::Relaxed);
    let raw = raw_of(percent.max(1), max);
    println!(
        "[brightness] {} -> {percent}% (raw {raw}/{max})",
        dir.display()
    );
    write_raw(dir, raw)
}

// ───────────────────────── D-Bus objects ─────────────────────────

/// /org/raven/Brightness
struct Manager {
    reg: Registry,
    kick: Sender<()>,
}

#[interface(name = "org.raven.Brightness")]
impl Manager {
    /// Object paths of every controllable display.
    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        let reg = self.reg.lock().unwrap();
        let mut paths: Vec<String> = reg.values().map(|d| d.path.clone()).collect();
        paths.sort();
        paths
            .into_iter()
            .filter_map(|p| OwnedObjectPath::try_from(p).ok())
            .collect()
    }

    /// Set every display to `percent`.
    fn set_all(&self, percent: u32) -> fdo::Result<()> {
        let devs: Vec<Dev> = self.reg.lock().unwrap().values().cloned().collect();
        for d in devs {
            set_percent(&d.dir, &d.shared, percent).map_err(fdo::Error::Failed)?;
        }
        let _ = self.kick.send(());
        Ok(())
    }

    /// Change every display by `delta` percentage points.
    fn step_all(&self, delta: i32) -> fdo::Result<()> {
        let devs: Vec<Dev> = self.reg.lock().unwrap().values().cloned().collect();
        for d in devs {
            let target = (d.shared.percent() as i32 + delta).clamp(1, 100) as u32;
            set_percent(&d.dir, &d.shared, target).map_err(fdo::Error::Failed)?;
        }
        let _ = self.kick.send(());
        Ok(())
    }
}

/// /org/raven/Brightness/devices/<id>
struct DeviceObj {
    name: String,
    connector: String,
    dir: PathBuf,
    shared: Arc<Shared>,
    /// Wakes the watcher thread so it re-reads and emits the signal.
    kick: Sender<()>,
}

#[interface(name = "org.raven.Brightness.Device")]
impl DeviceObj {
    /// Kernel device name, e.g. "intel_backlight".
    #[zbus(property)]
    fn name(&self) -> String {
        self.name.clone()
    }

    /// Display connector ("eDP-1") when it can be worked out, else "".
    #[zbus(property)]
    fn connector(&self) -> String {
        self.connector.clone()
    }

    /// 0..=100
    #[zbus(property)]
    fn percent(&self) -> u32 {
        self.shared.percent()
    }

    #[zbus(property)]
    fn raw(&self) -> u32 {
        self.shared.raw.load(Ordering::Relaxed)
    }

    #[zbus(property)]
    fn max_raw(&self) -> u32 {
        self.shared.max.load(Ordering::Relaxed)
    }

    /// Set this display to `percent` (clamped to 1..=100).
    fn set(&self, percent: u32) -> fdo::Result<()> {
        set_percent(&self.dir, &self.shared, percent).map_err(fdo::Error::Failed)?;
        let _ = self.kick.send(());
        Ok(())
    }

    /// Change this display by `delta` percentage points (negative = darker).
    fn step(&self, delta: i32) -> fdo::Result<()> {
        let target = (self.shared.percent() as i32 + delta).clamp(1, 100) as u32;
        self.set(target)
    }
}

// ───────────────────────── signals ─────────────────────────

/// Standard Properties signal, so `busctl monitor`, bars and other zbus
/// clients all understand it.
fn emit_changed(conn: &Connection, path: &str, raw: u32, max: u32) -> zbus::Result<()> {
    let mut changed: HashMap<&str, Value<'_>> = HashMap::new();
    changed.insert("Percent", Value::from(percent_of(raw, max)));
    changed.insert("Raw", Value::from(raw));
    changed.insert("MaxRaw", Value::from(max));
    conn.emit_signal(
        None::<&str>,
        path,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &(DEVICE_IFACE, changed, Vec::<&str>::new()),
    )
}

/// DeviceAdded / DeviceRemoved on the manager object.
fn emit_manager_signal(conn: &Connection, member: &str, path: &str) {
    if let Ok(p) = ObjectPath::try_from(path) {
        if let Err(e) = conn.emit_signal(None::<&str>, ROOT_PATH, MANAGER_IFACE, member, &p) {
            eprintln!("[brightness] emit {member} failed: {e}");
        }
    }
}

// ───────────────────────── device discovery ─────────────────────────

/// Sync the registry with what is on disk: export new devices, drop the
/// ones that vanished (monitor unplugged).
fn rescan(
    conn: &Connection,
    root: &Path,
    reg: &Registry,
    kick: &Sender<()>,
    watcher: &mut RecommendedWatcher,
) {
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            let dir = e.path();
            if dir.is_dir() && read_u32(&dir.join("max_brightness")).is_some() {
                found.insert(e.file_name().to_string_lossy().to_string(), dir);
            }
        }
    }

    // decide under the lock, act outside it (object-server calls must not
    // run while a method call could be waiting on the same lock)
    let (gone, new): (Vec<(String, Dev)>, Vec<(String, PathBuf)>) = {
        let reg = reg.lock().unwrap();
        let gone = reg
            .iter()
            .filter(|(n, _)| !found.contains_key(*n))
            .map(|(n, d)| (n.clone(), d.clone()))
            .collect();
        let new = found
            .iter()
            .filter(|(n, _)| !reg.contains_key(*n))
            .map(|(n, d)| (n.clone(), d.clone()))
            .collect();
        (gone, new)
    };

    for (name, dev) in gone {
        println!("[brightness] device gone: {name}");
        let _ = conn
            .object_server()
            .remove::<DeviceObj, _>(dev.path.as_str());
        let _ = watcher.unwatch(&dev.dir);
        reg.lock().unwrap().remove(&name);
        emit_manager_signal(conn, "DeviceRemoved", &dev.path);
    }

    let taken: HashSet<String> = reg
        .lock()
        .unwrap()
        .values()
        .map(|d| d.path.clone())
        .collect();
    for (name, dir) in new {
        let path = format!("{DEV_PREFIX}{}", sanitize(&name));
        if taken.contains(&path) {
            eprintln!("[brightness] skipping {name}: object path {path} already used");
            continue;
        }
        let max = read_u32(&dir.join("max_brightness")).unwrap_or(0);
        let raw = read_raw(&dir).unwrap_or(0);
        let shared = Arc::new(Shared {
            raw: AtomicU32::new(raw),
            max: AtomicU32::new(max),
        });
        let obj = DeviceObj {
            name: name.clone(),
            connector: connector_of(&dir),
            dir: dir.clone(),
            shared: shared.clone(),
            kick: kick.clone(),
        };
        let connector = obj.connector.clone();
        if let Err(e) = conn.object_server().at(path.as_str(), obj) {
            eprintln!("[brightness] export {name} failed: {e}");
            continue;
        }
        if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
            eprintln!(
                "[brightness] watch {} failed: {e} (safety re-read only)",
                dir.display()
            );
        }
        reg.lock().unwrap().insert(
            name.clone(),
            Dev {
                path: path.clone(),
                dir,
                shared,
            },
        );
        println!(
            "[brightness] device added: {name} at {path} raw {raw}/{max} ({}%) connector={connector:?}",
            percent_of(raw, max)
        );
        emit_manager_signal(conn, "DeviceAdded", &path);
    }
}

// ───────────────────────── main ─────────────────────────

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var_os("RAVEN_BACKLIGHT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/class/backlight"));
    println!("[brightness] scanning {}", root.display());

    let reg: Registry = Arc::new(Mutex::new(HashMap::new()));
    let (tx, rx) = mpsc::channel::<()>();

    let conn = Builder::session()?
        .name(NAME)?
        .serve_at(
            ROOT_PATH,
            Manager {
                reg: reg.clone(),
                kick: tx.clone(),
            },
        )?
        .build()?;
    println!("[brightness] serving {NAME}");

    // file changes (and our own Set calls) wake the loop below
    let watch_tx = tx.clone();
    let mut watcher = notify::recommended_watcher(move |_ev: notify::Result<notify::Event>| {
        let _ = watch_tx.send(());
    })?;
    if let Err(e) = watcher.watch(&root, RecursiveMode::NonRecursive) {
        eprintln!(
            "[brightness] watch {} failed: {e} (rescan on timer only)",
            root.display()
        );
    }

    rescan(&conn, &root, &reg, &tx, &mut watcher);

    loop {
        match rx.recv_timeout(SAFETY_RECHECK) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // many events usually arrive together; handle them as one
        while rx.try_recv().is_ok() {}

        rescan(&conn, &root, &reg, &tx, &mut watcher);

        let devs: Vec<(String, Dev)> = reg
            .lock()
            .unwrap()
            .iter()
            .map(|(n, d)| (n.clone(), d.clone()))
            .collect();
        for (name, d) in devs {
            let Some(new_raw) = read_raw(&d.dir) else {
                eprintln!("[brightness] can't read {name}, keeping last value");
                continue;
            };
            if new_raw == d.shared.raw.load(Ordering::Relaxed) {
                continue;
            }
            d.shared.raw.store(new_raw, Ordering::Relaxed);
            let max = d.shared.max.load(Ordering::Relaxed);
            println!(
                "[brightness] {name}: raw {new_raw}/{max} ({}%)",
                percent_of(new_raw, max)
            );
            if let Err(e) = emit_changed(&conn, &d.path, new_raw, max) {
                eprintln!("[brightness] emit failed: {e}");
            }
        }
    }
    Ok(())
}
