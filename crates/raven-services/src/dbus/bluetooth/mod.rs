//! org.bluez — Complete BlueZ Bluetooth Subsystem for Desktop Shells.
//! Includes both `org.bluez.Agent1` (pairing agent) and the state/device
//! manager. Same contract as the other dbus modules: one watcher thread,
//! no polling, snapshots for the UI.
//!
//! - [`agent`]   org.bluez.Agent1 pairing half
//! - [`service`] state/device tracking half

mod agent;
mod service;

pub use agent::{
    AgentError, AgentReply, BluetoothAgentHandle, PairingPayload, PairingRequest,
};
pub use service::{BluetoothDeviceInfo, BluetoothDeviceKind, BluetoothState, BluetoothSubsystem};

const AGENT_PATH: &str = "/org/raven/BluetoothAgent";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_kind_from_icon() {
        assert_eq!(
            BluetoothDeviceKind::from_icon(Some("audio-headset")),
            BluetoothDeviceKind::Headset
        );
        assert_eq!(
            BluetoothDeviceKind::from_icon(Some("input-keyboard")),
            BluetoothDeviceKind::Keyboard
        );
        assert_eq!(BluetoothDeviceKind::from_icon(None), BluetoothDeviceKind::Unknown);
    }
}
