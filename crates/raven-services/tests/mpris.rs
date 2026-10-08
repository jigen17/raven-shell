#![cfg(target_os = "linux")]
//! MPRIS proxy integration test.
//!
//! A spec-correct mock player is exported on the real WSL session bus under
//! a test-only name, then driven through raven's own generated proxies —
//! proving the wire-level member/property names match the MPRIS spec
//! (PlayPause/Next/Previous, PlaybackStatus/Metadata/Position), not just
//! that both sides of our code agree with each other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use raven_services::dbus::mpris::{MprisRootProxyBlocking, PlayerProxyBlocking};
use zbus::blocking::connection::Builder;
use zbus::zvariant::{OwnedValue, Str};

const TEST_NAME: &str = "org.mpris.MediaPlayer2.raventest";
const OBJ: &str = "/org/mpris/MediaPlayer2";

/// Session-bus address for this process: env override first, then the
/// standard per-user runtime dir (uid read from /proc — no extra deps).
fn session_address() -> String {
    if let Ok(a) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !a.is_empty() {
            return a;
        }
    }
    if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
        if !d.is_empty() {
            return format!("unix:path={d}/bus");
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

/// Every method call the mock saw, in order — proves *which* wire member
/// the proxy actually used, not merely that a call arrived.
#[derive(Default)]
struct CallLog(Mutex<Vec<String>>);

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    #[zbus(property)]
    fn identity(&self) -> String {
        "Raven Test Player".into()
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "raven-test".into()
    }
}

struct Player {
    log: Arc<CallLog>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn play_pause(&self) {
        self.log.0.lock().unwrap().push("PlayPause".into());
    }

    fn next(&self) {
        self.log.0.lock().unwrap().push("Next".into());
    }

    fn previous(&self) {
        self.log.0.lock().unwrap().push("Previous".into());
    }

    #[zbus(property)]
    fn playback_status(&self) -> String {
        "Playing".into()
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut m: HashMap<String, OwnedValue> = HashMap::new();
        m.insert(
            "xesam:title".into(),
            OwnedValue::from(Str::from("Raven Test Track")),
        );
        m.insert("mpris:length".into(), 42_000_000_i64.into());
        m
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        1_234
    }
}

#[test]
fn mpris_proxy_talks_spec_correct_mpris() {
    let addr = session_address();
    let log = Arc::new(CallLog::default());

    // spec-correct server: our side must match *this*, not vice versa
    let _server = Builder::address(addr.as_str())
        .expect("connect to session bus")
        .name(TEST_NAME)
        .expect("own test bus name")
        .serve_at(OBJ, Root)
        .expect("serve root interface")
        .serve_at(
            OBJ,
            Player {
                log: log.clone(),
            },
        )
        .expect("serve player interface")
        .build()
        .expect("build serving connection");

    let conn = Builder::address(addr.as_str())
        .expect("client connect to session bus")
        .build()
        .expect("client connection");

    let root = MprisRootProxyBlocking::builder(&conn)
        .destination(TEST_NAME)
        .expect("destination parses")
        .build()
        .expect("root proxy");
    assert_eq!(root.identity().expect("Identity property"), "Raven Test Player");
    assert_eq!(root.desktop_entry().expect("DesktopEntry property"), "raven-test");

    let player = PlayerProxyBlocking::builder(&conn)
        .destination(TEST_NAME)
        .expect("destination parses")
        .build()
        .expect("player proxy");

    assert_eq!(
        player.playback_status().expect("PlaybackStatus property"),
        "Playing"
    );
    let meta = player.metadata().expect("Metadata property");
    assert!(meta.contains_key("xesam:title"), "missing title in {meta:?}");
    assert!(meta.contains_key("mpris:length"), "missing length in {meta:?}");
    assert_eq!(player.position().expect("Position property"), 1_234);

    // the three control calls: wire members must be PlayPause/Next/Previous
    player.toggle_play_pause().expect("toggle → PlayPause");
    player.next().expect("next → Next");
    player.previous().expect("previous → Previous");
    assert_eq!(
        *log.0.lock().unwrap(),
        vec!["PlayPause", "Next", "Previous"],
        "wire member mismatch"
    );

    // opportunistic live probe: discover real players by name prefix (that's
    // how MPRIS discovery actually works — players own
    // org.mpris.MediaPlayer2.<name>, never the canonical name). Prints what
    // it finds and passes either way.
    use zbus::blocking::fdo::DBusProxy;
    let names: Vec<String> = DBusProxy::new(&conn)
        .expect("fdo proxy")
        .list_names()
        .expect("ListNames")
        .into_iter()
        .map(|n| n.to_string())
        .collect();
    match names.iter().find(|n| {
        n.starts_with("org.mpris.MediaPlayer2.") && n.as_str() != TEST_NAME
    }) {
        Some(dest) => {
            let live_root = MprisRootProxyBlocking::builder(&conn)
                .destination(dest.as_str())
                .expect("player destination parses")
                .build()
                .expect("live root proxy");
            let identity = live_root.identity().unwrap_or_else(|_| "<unknown>".into());
            let live = PlayerProxyBlocking::builder(&conn)
                .destination(dest.as_str())
                .expect("player destination parses")
                .build()
                .expect("live player proxy");
            let status = live.playback_status().expect("live PlaybackStatus");
            let title = live
                .metadata()
                .ok()
                .and_then(|m| m.get("xesam:title").cloned())
                .map(|v| format!("{v:?}"))
                .unwrap_or_else(|| "<none>".into());
            println!("live player {dest}: identity={identity} status={status} title={title}");
        }
        None => println!("no live MPRIS player on the session bus"),
    }
}
