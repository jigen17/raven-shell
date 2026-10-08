//! org.bluez.Agent1 pairing-agent half of the bluetooth subsystem.
//!
//! The agent registers on the bus and, whenever BlueZ asks the user to
//! enter/confirm something, parks the request in [`SharedAgentState`]
//! until the UI replies through [`BluetoothAgentHandle`].

use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};
use zbus::{interface, proxy, Connection};

use super::AGENT_PATH;

pub(crate) const CAPABILITY: &str = "KeyboardDisplay";

#[derive(Debug, Clone)]
pub enum PairingPayload {
    PinCode,
    Passkey,
    DisplayPinCode { pin: String },
    DisplayPasskey { passkey: u32, entered: u16 },
    Confirm { passkey: u32 },
    Authorize,
    AuthorizeService { uuid: String },
}

#[derive(Debug, Clone)]
pub struct PairingRequest {
    pub device_path: String,
    pub payload: PairingPayload,
}

#[derive(Debug, Clone)]
pub enum AgentReply {
    Accept,
    Reject,
    Pin(String),
    Passkey(u32),
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

impl AgentError {
    pub fn rejected() -> Self {
        Self::Rejected("Request was rejected by the user".into())
    }
    pub fn canceled() -> Self {
        Self::Canceled("Request was canceled".into())
    }
}

struct PendingPairing {
    req: PairingRequest,
    tx: oneshot::Sender<AgentReply>,
}

#[derive(Default)]
pub(crate) struct SharedAgentState {
    pending: Mutex<Option<PendingPairing>>,
}

impl SharedAgentState {
    async fn ask(&self, req: PairingRequest) -> Result<AgentReply, AgentError> {
        let (tx, rx) = oneshot::channel();
        {
            let mut slot = self.pending.lock().unwrap();
            if slot.is_some() {
                return Err(AgentError::rejected());
            }
            *slot = Some(PendingPairing {
                req: req.clone(),
                tx,
            });
        }

        rx.await.map_err(|_| AgentError::canceled())
    }

    pub(crate) fn cancel(&self) {
        self.pending.lock().unwrap().take();
    }

    pub(crate) fn reply(&self, r: AgentReply) {
        if let Some(p) = self.pending.lock().unwrap().take() {
            let _ = p.tx.send(r);
        }
    }

    pub(crate) fn pending_request(&self) -> Option<PairingRequest> {
        self.pending.lock().unwrap().as_ref().map(|p| p.req.clone())
    }
}

struct BluezAgent {
    shared: Arc<SharedAgentState>,
}

fn req(payload: PairingPayload, device: &OwnedObjectPath) -> PairingRequest {
    PairingRequest {
        device_path: device.to_string(),
        payload,
    }
}

#[interface(name = "org.bluez.Agent1")]
impl BluezAgent {
    async fn release(&self) {}

    async fn request_pin_code(&self, device: OwnedObjectPath) -> Result<String, AgentError> {
        match self
            .shared
            .ask(req(PairingPayload::PinCode, &device))
            .await?
        {
            AgentReply::Pin(p) => Ok(p),
            _ => Err(AgentError::rejected()),
        }
    }

    async fn display_pin_code(
        &self,
        device: OwnedObjectPath,
        pincode: String,
    ) -> Result<(), AgentError> {
        let payload = PairingPayload::DisplayPinCode { pin: pincode };
        self.shared.ask(req(payload, &device)).await.map(|_| ())
    }

    async fn request_passkey(&self, device: OwnedObjectPath) -> Result<u32, AgentError> {
        match self
            .shared
            .ask(req(PairingPayload::Passkey, &device))
            .await?
        {
            AgentReply::Passkey(k) => Ok(k),
            _ => Err(AgentError::rejected()),
        }
    }

    async fn display_passkey(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
        entered: u16,
    ) -> Result<(), AgentError> {
        let payload = PairingPayload::DisplayPasskey { passkey, entered };
        self.shared.ask(req(payload, &device)).await.map(|_| ())
    }

    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
    ) -> Result<(), AgentError> {
        let payload = PairingPayload::Confirm { passkey };
        match self.shared.ask(req(payload, &device)).await? {
            AgentReply::Accept => Ok(()),
            _ => Err(AgentError::rejected()),
        }
    }

    async fn request_authorization(&self, device: OwnedObjectPath) -> Result<(), AgentError> {
        match self
            .shared
            .ask(req(PairingPayload::Authorize, &device))
            .await?
        {
            AgentReply::Accept => Ok(()),
            _ => Err(AgentError::rejected()),
        }
    }

    async fn authorize_service(
        &self,
        device: OwnedObjectPath,
        uuid: String,
    ) -> Result<(), AgentError> {
        let payload = PairingPayload::AuthorizeService { uuid };
        match self.shared.ask(req(payload, &device)).await? {
            AgentReply::Accept => Ok(()),
            _ => Err(AgentError::rejected()),
        }
    }

    async fn cancel(&self) {
        self.shared.cancel();
    }
}

#[proxy(
    interface = "org.bluez.AgentManager1",
    default_service = "org.bluez",
    default_path = "/org/bluez"
)]
trait AgentManager {
    fn register_agent(&self, agent: &ObjectPath<'_>, capability: &str) -> zbus::Result<()>;
    fn request_default_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
    fn unregister_agent(&self, agent: &ObjectPath<'_>) -> zbus::Result<()>;
}

pub(crate) async fn install(
    conn: &Connection,
    shared: Arc<SharedAgentState>,
) -> zbus::Result<()> {
    conn.object_server()
        .at(AGENT_PATH, BluezAgent { shared })
        .await?;
    let agent_path = ObjectPath::try_from(AGENT_PATH)?;
    let mgr = AgentManagerProxy::new(conn).await?;
    mgr.register_agent(&agent_path, CAPABILITY).await?;
    mgr.request_default_agent(&agent_path).await?;
    Ok(())
}

#[derive(Clone)]
pub struct BluetoothAgentHandle {
    pub(crate) shared: Arc<SharedAgentState>,
}

impl BluetoothAgentHandle {
    pub fn accept_confirm(&self) {
        self.shared.reply(AgentReply::Accept);
    }

    pub fn reject_confirm(&self) {
        self.shared.reply(AgentReply::Reject);
    }

    pub fn submit_pin(&self, pin: String) {
        self.shared.reply(AgentReply::Pin(pin));
    }

    pub fn submit_passkey(&self, passkey: u32) {
        self.shared.reply(AgentReply::Passkey(passkey));
    }

    pub fn cancel_pending(&self) {
        self.shared.cancel();
    }

    pub fn pending_request(&self) -> Option<PairingRequest> {
        self.shared.pending_request()
    }
}
