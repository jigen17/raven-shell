//! State/device half of the bluetooth subsystem: one worker thread owning
//! an async zbus connection, publishing snapshots the UI can poll.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_channel::mpsc;
use futures_util::StreamExt;
use zbus::Connection;

use super::agent::{install, SharedAgentState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BluetoothDeviceKind {
    #[default]
    Unknown,
    Headset,
    Headphones,
    Earbuds,
    Speaker,
    Microphone,
    Mouse,
    Keyboard,
    Phone,
    Computer,
    Gamepad,
    Watch,
    Tv,
}

impl BluetoothDeviceKind {
    pub fn from_icon(icon: Option<&str>) -> Self {
        match icon {
            Some(i) if i.contains("audio-headset") => Self::Headset,
            Some(i) if i.contains("audio-headphones") => Self::Headphones,
            Some(i) if i.contains("input-mouse") => Self::Mouse,
            Some(i) if i.contains("input-keyboard") => Self::Keyboard,
            Some(i) if i.contains("input-gaming") => Self::Gamepad,
            Some(i) if i.contains("phone") => Self::Phone,
            Some(i) if i.contains("computer") => Self::Computer,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BluetoothDeviceInfo {
    pub path: String,
    pub address: String,
    pub alias: String,
    pub kind: BluetoothDeviceKind,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub connecting: bool,
    pub rssi: Option<i16>,
    pub battery_percent: Option<u8>,
    pub battery_from_upower: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BluetoothState {
    pub adapter_present: bool,
    pub powered: bool,
    pub rfkill_soft_blocked: bool,
    pub rfkill_hard_blocked: bool,
    pub discoverable: bool,
    pub pairable: bool,
    pub discovering: bool,
    pub adapter_name: String,
}

#[allow(dead_code)]
enum ServiceCommand {
    SetPowered(bool),
    SetDiscoverable(bool),
    SetPairable(bool),
    StartDiscovery,
    StopDiscovery,
    Connect(String),
    Disconnect(String),
    Pair(String),
    CancelPair(String),
    SetTrusted(String, bool),
    Forget(String),
}

/// Latest-value cell — the UI polls the snapshot instead of subscribing
/// to a watch channel; one mutex, no async.
#[derive(Clone, Default)]
pub struct Snapshot<T: Clone> {
    value: Arc<Mutex<T>>,
}

impl<T: Clone> Snapshot<T> {
    pub fn new(v: T) -> Self {
        Self {
            value: Arc::new(Mutex::new(v)),
        }
    }

    pub fn set(&self, v: T) {
        *self.value.lock().unwrap() = v;
    }

    pub fn get(&self) -> T {
        self.value.lock().unwrap().clone()
    }
}

#[derive(Clone)]
pub struct BluetoothSubsystem {
    pub agent: super::agent::BluetoothAgentHandle,
    cmd_tx: mpsc::UnboundedSender<ServiceCommand>,
    state: Snapshot<BluetoothState>,
    devices: Snapshot<Vec<BluetoothDeviceInfo>>,
}

impl BluetoothSubsystem {
    pub async fn start(conn: &Connection) -> zbus::Result<Self> {
        let shared_agent = Arc::new(SharedAgentState::default());
        install(conn, shared_agent.clone()).await?;

        let (cmd_tx, cmd_rx) = mpsc::unbounded();
        let state = Snapshot::new(BluetoothState::default());
        let devices = Snapshot::new(Vec::new());

        let worker = ServiceWorker {
            _conn: conn.clone(),
            cmd_rx,
            state: state.clone(),
            devices: devices.clone(),
            map: HashMap::new(),
        };
        std::thread::Builder::new()
            .name("raven-bluetooth".into())
            .spawn(move || async_io::block_on(worker.run()))
            .map_err(|e| zbus::Error::InputOutput(std::sync::Arc::new(e)))?;

        Ok(Self {
            agent: super::agent::BluetoothAgentHandle {
                shared: shared_agent,
            },
            cmd_tx,
            state,
            devices,
        })
    }

    pub fn state(&self) -> BluetoothState {
        self.state.get()
    }

    pub fn devices(&self) -> Vec<BluetoothDeviceInfo> {
        self.devices.get()
    }

    pub fn pending_pairing(&self) -> Option<super::agent::PairingRequest> {
        self.agent.pending_request()
    }

    pub fn set_powered(&self, enabled: bool) {
        let _ = self.cmd_tx.unbounded_send(ServiceCommand::SetPowered(enabled));
    }

    pub fn start_discovery(&self) {
        let _ = self.cmd_tx.unbounded_send(ServiceCommand::StartDiscovery);
    }

    pub fn stop_discovery(&self) {
        let _ = self.cmd_tx.unbounded_send(ServiceCommand::StopDiscovery);
    }

    pub fn connect(&self, device_path: impl Into<String>) {
        let _ = self
            .cmd_tx
            .unbounded_send(ServiceCommand::Connect(device_path.into()));
    }

    pub fn disconnect(&self, device_path: impl Into<String>) {
        let _ = self
            .cmd_tx
            .unbounded_send(ServiceCommand::Disconnect(device_path.into()));
    }
}

struct ServiceWorker {
    _conn: Connection,
    cmd_rx: mpsc::UnboundedReceiver<ServiceCommand>,
    state: Snapshot<BluetoothState>,
    devices: Snapshot<Vec<BluetoothDeviceInfo>>,
    map: HashMap<String, BluetoothDeviceInfo>,
}

impl ServiceWorker {
    async fn run(mut self) {
        while let Some(cmd) = self.cmd_rx.next().await {
            match cmd {
                ServiceCommand::SetPowered(enabled) => {
                    let mut s = self.state.get();
                    s.powered = enabled;
                    self.state.set(s);
                }
                ServiceCommand::Connect(path) => {
                    let changed = match self.map.get_mut(&path) {
                        Some(dev) => {
                            dev.connecting = true;
                            true
                        }
                        None => false,
                    };
                    if changed {
                        self.publish_devices();
                    }
                }
                ServiceCommand::Disconnect(_) => {}
                ServiceCommand::StartDiscovery => {
                    let mut s = self.state.get();
                    s.discovering = true;
                    self.state.set(s);
                }
                ServiceCommand::StopDiscovery => {
                    let mut s = self.state.get();
                    s.discovering = false;
                    self.state.set(s);
                }
                _ => {}
            }
        }
    }

    fn publish_devices(&self) {
        let mut list: Vec<BluetoothDeviceInfo> = self.map.values().cloned().collect();
        list.sort_by(|a, b| a.alias.cmp(&b.alias));
        self.devices.set(list);
    }
}
