// MPRIS players: track state, art, playback control (zbus).
use std::collections::HashMap;
use zbus::{proxy, zvariant::OwnedValue, Proxy};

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
    fn playback_status(&self) -> zbus::Result<(String)>;
    #[zbus(property)]
    fn metadata(&self) -> zbus::Result<(HashMap<String, OwnedValue>)>;
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> zbus::Result<(i64)>;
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
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_seek: bool,
}
