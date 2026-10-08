//! Polkit Authentication Agent over D-Bus — event-driven, zero-poll.
//!
//! [`spawn`] connects to the system bus, exports the
//! [`PolicyKitAgent`] interface and registers it with `polkitd`.
//! Incoming `BeginAuthentication` requests hold their D-Bus reply until
//! the shell answers through [`PolkitHandle::respond`] or
//! [`PolkitHandle::cancel`] — polkitd sees the prompt as open for exactly
//! as long as the dialog is on screen, per the AuthenticationAgent spec.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::proxy;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection};

pub const POLKIT_BUS_NAME: &str = "org.freedesktop.PolicyKit1";
pub const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
pub const AGENT_OBJECT_PATH: &str = "/org/freedesktop/PolicyKit1/AuthenticationAgent";

/// Error name polkitd expects when a prompt is dismissed.
#[derive(Clone, Debug, PartialEq, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
pub enum PolkitError {
    /// The user dismissed the dialog (or `polkitd` canceled the request).
    Cancelled(String),
}

/// Client proxy for talking to the Polkit Authority daemon.
#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
pub trait Authority {
    /// Register our agent interface with Polkit.
    fn register_authentication_agent(
        &self,
        subject: &(String, HashMap<String, Value<'_>>),
        locale: &str,
        object_path: &str,
    ) -> zbus::Result<()>;

    /// Unregister our agent when shutting down.
    fn unregister_authentication_agent(
        &self,
        subject: &(String, HashMap<String, Value<'_>>),
        object_path: &str,
    ) -> zbus::Result<()>;
}

/// logind — used to find the logind session we should cover. Prompts from
/// other processes route through their session (`unix-session` subject),
/// not through pid equality, so session registration is what makes the
/// agent reachable from `pkexec` and friends. polkitd only lets a caller
/// register for the session it is itself in.
#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Logind {
    /// Session object path of the process, if logind tracks it.
    fn get_session_by_pid(&self, pid: u32) -> zbus::Result<OwnedObjectPath>;
}

/// One identity offered by polkitd, kept in its original wire form so it
/// round-trips into `AuthenticationAgentResponse2` unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthIdentity {
    /// `unix-user` / `unix-group` / `unix-netgroup`.
    pub kind: String,
    /// The identity's `a{sv}` details exactly as polkitd sent them.
    pub details: HashMap<String, OwnedValue>,
    /// Best-effort label for the dialog (`id`/`name` from details, else kind).
    pub display: String,
}

impl AuthIdentity {
    fn from_wire((kind, details): (String, HashMap<String, OwnedValue>)) -> Self {
        let display = details
            .get("id")
            .or_else(|| details.get("name"))
            .map(display_value)
            .filter(|s| !s.is_empty())
            // unix-user identities carry a uid, not a name — resolve it
            // so the dialog says "root", not "unix-user".
            .or_else(|| {
                (kind == "unix-user").then(|| {
                    let uid = match details.get("uid").map(|v| &**v) {
                        Some(Value::U32(uid)) => Some(*uid),
                        _ => None,
                    }?;
                    username_for_uid(uid)
                })
                .flatten()
            })
            .unwrap_or_else(|| kind.clone());
        Self { kind, details, display }
    }
}

fn display_value(v: &OwnedValue) -> String {
    let value: &Value = v;
    match value {
        Value::Str(s) => s.to_string(),
        Value::U32(n) => n.to_string(),
        Value::I32(n) => n.to_string(),
        Value::U64(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Consolidated request details sent to the shell to draw a password dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthRequest {
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    /// Polkit's own hints (`polkit.message`, `polkit.gettext`, …).
    pub details: HashMap<String, String>,
    pub cookie: String,
    pub identities: Vec<AuthIdentity>,
}

/// Events pushed into Raven's calloop event loop.
#[derive(Clone, Debug, PartialEq)]
pub enum PolkitEvent {
    /// Polkit demands a password UI for this authorization request.
    ShowPrompt(AuthRequest),
    /// Request was canceled externally or timed out — close the open dialog matching `cookie`.
    DismissPrompt { cookie: String },
    /// The helper finished checking a password submitted through
    /// [`PolkitHandle::respond`]: close the dialog on `ok`; on failure
    /// show `error` and keep the prompt open when the request still is.
    AuthResult {
        cookie: String,
        ok: bool,
        error: Option<String>,
    },
    /// The conversation's first PAM prompt arrived: `echo_on` says the
    /// response will be echoed back (Quickshell's `responseVisible`).
    SessionStyle { cookie: String, echo_on: bool },
    /// A `PAM_ERROR_MSG` / `PAM_TEXT_INFO` line from the conversation —
    /// the dialog shows it as a supplementary message (`is_error` colors
    /// it like Quickshell's `supplementaryIsError`).
    SessionInfo {
        cookie: String,
        text: String,
        is_error: bool,
    },
}

/// Single-shot result slot shared between the held `BeginAuthentication`
/// D-Bus method task and the shell's reply. First completion wins; the
/// waiter parks on a `Waker`, never on a poll timer.
struct OneShot {
    inner: Mutex<OneShotInner>,
}

#[derive(Default)]
struct OneShotInner {
    result: Option<std::result::Result<(), ()>>,
    waker: Option<std::task::Waker>,
}

impl OneShot {
    fn new() -> Arc<Self> {
        Arc::new(Self { inner: Mutex::new(OneShotInner::default()) })
    }

    fn complete(&self, result: std::result::Result<(), ()>) {
        let mut g = self.inner.lock().unwrap();
        if g.result.is_some() {
            return;
        }
        g.result = Some(result);
        if let Some(waker) = g.waker.take() {
            waker.wake();
        }
    }

    async fn wait(&self) -> std::result::Result<(), ()> {
        std::future::poll_fn(|cx| {
            let mut g = self.inner.lock().unwrap();
            if let Some(result) = g.result.take() {
                return std::task::Poll::Ready(result);
            }
            g.waker = Some(cx.waker().clone());
            std::task::Poll::Pending
        })
        .await
    }
}

type Pending = Arc<Mutex<HashMap<String, Arc<OneShot>>>>;

/// Cookie → the open helper conversation. Removing (or replacing) an
/// entry drops the password sender and shuts the helper socket down,
/// which the conversation thread sees as an abort — how a dismissal or
/// an identity switch kills the previous username's session.
type Sessions = Arc<Mutex<HashMap<String, Session>>>;

type DoneCb = Box<dyn FnOnce(Result<(), String>) + Send>;

struct Session {
    pwd_tx: std::sync::mpsc::Sender<String>,
    /// Set by `respond` while the conversation may still run; taken by
    /// the thread when it ends (once).
    done: Arc<Mutex<Option<DoneCb>>>,
    /// The thread's socket clone — `shutdown(Both)` frees every blocking
    /// read on the conversation when the session is replaced or dropped.
    sock: Option<std::os::unix::net::UnixStream>,
}

/// How the dialog hears from a running helper conversation.
pub struct SessionHooks {
    /// First PAM prompt: is the response echoed back to the user?
    pub on_style: Box<dyn Fn(bool) + Send>,
    /// `PAM_ERROR_MSG` / `PAM_TEXT_INFO` line for the supplementary slot.
    pub on_info: Box<dyn Fn(String, bool) + Send>,
}

/// `Err` marker for a conversation killed on purpose (dismissal or
/// identity switch) — never releases the held reply on its own.
const SESSION_ABORTED: &str = "session replaced";

/// Which subjects agent registration succeeded for (Quickshell's
/// `isRegistered`, split so the dialog can tell full coverage from the
/// own-pid fallback).
#[derive(Clone, Copy, Default)]
pub struct Registration {
    /// Registered for a logind session — other apps' prompts reach us.
    pub session: bool,
    /// Registered for our own pid only — `pkexec` and friends may not.
    pub own_process: bool,
}

impl Registration {
    pub fn any(self) -> bool {
        self.session || self.own_process
    }
}

/// The server-side D-Bus interface exported by Raven.
pub struct PolicyKitAgent {
    tx: std::sync::mpsc::Sender<PolkitEvent>,
    pending: Pending,
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolicyKitAgent {
    /// Inbound RPC from `polkitd` when an app triggers a privileged action.
    ///
    /// The reply is held until the dialog is answered (spec: respond with
    /// `AuthenticationAgentResponse2` *before* returning), and answers with
    /// `org.freedesktop.PolicyKit1.Error.Cancelled` when it is dismissed.
    async fn begin_authentication(
        &self,
        action_id: &str,
        message: &str,
        icon_name: &str,
        details: HashMap<String, String>,
        cookie: &str,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitError> {
        let shot = OneShot::new();
        self.pending.lock().unwrap().insert(cookie.to_string(), Arc::clone(&shot));

        let request = AuthRequest {
            action_id: action_id.to_string(),
            message: message.to_string(),
            icon_name: icon_name.to_string(),
            details,
            cookie: cookie.to_string(),
            identities: identities.into_iter().map(AuthIdentity::from_wire).collect(),
        };

        if self.tx.send(PolkitEvent::ShowPrompt(request)).is_err() {
            self.pending.lock().unwrap().remove(cookie);
            return Err(PolkitError::Cancelled("no listener".into()));
        }

        let result = shot.wait().await;
        self.pending.lock().unwrap().remove(cookie);
        result.map_err(|()| PolkitError::Cancelled("dismissed".into()))
    }

    /// Inbound RPC from `polkitd` to dismiss an active authentication request.
    async fn cancel_authentication(&self, cookie: &str) {
        let shot = self.pending.lock().unwrap().remove(cookie);
        if let Some(shot) = shot {
            shot.complete(Err(()));
        }
        let _ = self.tx.send(PolkitEvent::DismissPrompt {
            cookie: cookie.to_string(),
        });
    }
}

/// Control side of a running agent: answers or cancels open prompts.
///
/// Not `Clone`: dropping it cancels every held `BeginAuthentication`
/// reply, which must happen exactly once.
pub struct PolkitHandle {
    pending: Pending,
    sessions: Sessions,
    /// What registration succeeded for at spawn time.
    registered: Registration,
    /// Keeps the system-bus connection (and our exported, registered
    /// agent) alive for exactly as long as the shell holds the handle.
    _conn: Connection,
}

impl PolkitHandle {
    /// An open prompt is waiting on this cookie.
    pub fn is_pending(&self, cookie: &str) -> bool {
        self.pending.lock().unwrap().contains_key(cookie)
    }

    /// The agent is registered with polkitd (spawn fails otherwise).
    pub fn is_registered(&self) -> bool {
        self.registered.any()
    }

    /// Registered for a logind session — without it only our own pid is
    /// covered and other apps' prompts may never reach the dialog.
    pub fn is_session_registered(&self) -> bool {
        self.registered.session
    }

    /// Open the helper conversation as soon as the prompt appears, so the
    /// PAM prompt's echo flag and any PAM messages reach the dialog
    /// before the user types — the way libpolkit's `PolkitAgentSession`
    /// behaves. Called again on identity change: the old conversation is
    /// aborted first and a fresh one starts under the new username.
    pub fn begin_session(&self, cookie: &str, identity: &AuthIdentity, hooks: SessionHooks) {
        self.end_session(cookie);
        self.spawn_session(cookie, username_for(identity), hooks);
    }

    /// Abort the conversation for `cookie` (dismissal, identity switch,
    /// shell shutdown) without touching the held reply.
    pub fn end_session(&self, cookie: &str) {
        let session = self.sessions.lock().unwrap().remove(cookie);
        if let Some(s) = session {
            if let Some(sock) = s.sock {
                use std::net::Shutdown;
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
    }

    fn spawn_session(&self, cookie: &str, username: String, hooks: SessionHooks) {
        let (pwd_tx, pwd_rx) = std::sync::mpsc::channel();
        let done: Arc<Mutex<Option<DoneCb>>> = Arc::new(Mutex::new(None));
        self.sessions
            .lock()
            .unwrap()
            .insert(cookie.to_string(), Session { pwd_tx, done: Arc::clone(&done), sock: None });
        if let Err(e) = spawn_session_thread(
            &self.sessions,
            &self.pending,
            cookie,
            username,
            pwd_rx,
            done,
            hooks,
        ) {
            log::warn!("polkit: session thread: {e}");
            self.end_session(cookie);
        }
    }

    /// Answer an open prompt with the password the user typed.
    ///
    /// The password check itself is delegated the way every polkit agent
    /// does it: polkit's own helper conversation over
    /// `/run/polkit/agent-helper.socket` — the root helper verifies the
    /// password and calls `AuthenticationAgentResponse2` on its own (the
    /// Authority refuses that method from anyone but root).
    ///
    /// A live conversation from [`Self::begin_session`] gets the password
    /// fed into it; if none is running (session died, begin failed) a
    /// fresh one is opened right here, exactly like the old
    /// connect-at-submit path. The held `BeginAuthentication` reply is
    /// released with a success only when the helper says `SUCCESS`. A
    /// rejected password keeps the reply held (the dialog can retry);
    /// any other failure releases it as `Cancelled` so polkitd is never
    /// left waiting on us. `on_done` reports the outcome either way.
    pub fn respond<F>(&self, cookie: &str, identity: &AuthIdentity, password: &str, on_done: F)
    where
        F: FnOnce(Result<(), String>) + Send + 'static,
    {
        if !self.is_pending(cookie) {
            on_done(Err("the authentication request is no longer pending".into()));
            return;
        }
        let mut done: Option<DoneCb> = Some(Box::new(on_done));
        let password = password.to_string();
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(sess) = sessions.get(cookie) {
            // Attach the outcome callback first — the conversation can
            // end any moment after the password is fed in.
            *sess.done.lock().unwrap() = done.take();
            if sess.pwd_tx.send(password).is_ok() {
                return;
            }
            sessions.remove(cookie);
        }
        // No live conversation: open one now (log-only hooks — the
        // password is already on screen, style/info arrive too late).
        let (pwd_tx, pwd_rx) = std::sync::mpsc::channel();
        let slot: Arc<Mutex<Option<DoneCb>>> = Arc::new(Mutex::new(done));
        sessions.insert(cookie.to_string(), Session { pwd_tx, done: Arc::clone(&slot), sock: None });
        drop(sessions);
        let hooks = SessionHooks {
            on_style: Box::new(|_| {}),
            on_info: Box::new(|text, _| log::info!("polkit: {text}")),
        };
        if let Err(e) = spawn_session_thread(
            &self.sessions,
            &self.pending,
            cookie,
            username_for(identity),
            pwd_rx,
            Arc::clone(&slot),
            hooks,
        ) {
            log::warn!("polkit: respond session thread: {e}");
            self.end_session(cookie);
            if let Some(f) = slot.lock().unwrap().take() {
                f(Err(format!("respond thread: {e}")));
            }
        }
    }

    /// Dismiss an open prompt: abort the conversation and let
    /// `BeginAuthentication` reply `Cancelled`.
    pub fn cancel(&self, cookie: &str) {
        self.end_session(cookie);
        if let Some(shot) = self.pending.lock().unwrap().remove(cookie) {
            shot.complete(Err(()));
        }
    }
}

impl Drop for PolkitHandle {
    /// Never strand a held `BeginAuthentication` reply if the shell goes
    /// away — and wake every conversation thread out of its blocking read
    /// so it can exit too.
    fn drop(&mut self) {
        let sessions: Vec<Session> =
            self.sessions.lock().unwrap().drain().map(|(_, s)| s).collect();
        for s in sessions {
            if let Some(sock) = s.sock {
                use std::net::Shutdown;
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
        let shots: Vec<Arc<OneShot>> =
            self.pending.lock().unwrap().drain().map(|(_, shot)| shot).collect();
        for shot in shots {
            shot.complete(Err(()));
        }
    }
}

const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

/// What the helper answers when PAM rejects the password (retryable:
/// the request stays open for another attempt).
pub const PASSWORD_REJECTED: &str = "password rejected";

/// Spawn the conversation thread for a session entry.
fn spawn_session_thread(
    sessions: &Sessions,
    pending: &Pending,
    cookie: &str,
    username: String,
    pwd_rx: std::sync::mpsc::Receiver<String>,
    done: Arc<Mutex<Option<DoneCb>>>,
    hooks: SessionHooks,
) -> std::io::Result<()> {
    let sessions = Arc::clone(sessions);
    let pending = Arc::clone(pending);
    let cookie = cookie.to_string();
    std::thread::Builder::new()
        .name("polkit-session".into())
        .spawn(move || session_thread(username, cookie, pwd_rx, done, sessions, pending, hooks))
        .map(|_| ())
}

/// One conversation's life: run it, then release the held reply per the
/// outcome — success completes it, a rejected password keeps it held for
/// a retry, anything else denies it, and an abort (dismissal or identity
/// switch) never touches the reply because whoever aborted owns it.
fn session_thread(
    username: String,
    cookie: String,
    pwd_rx: std::sync::mpsc::Receiver<String>,
    done: Arc<Mutex<Option<DoneCb>>>,
    sessions: Sessions,
    pending: Pending,
    hooks: SessionHooks,
) {
    let outcome = run_conversation(&username, &cookie, &pwd_rx, &hooks, &sessions, &done);
    let ours = {
        let mut g = sessions.lock().unwrap();
        match g.get(&cookie) {
            Some(s) if Arc::ptr_eq(&s.done, &done) => {
                g.remove(&cookie);
                true
            }
            // Gone or replaced — this thread was aborted on purpose.
            _ => false,
        }
    };
    if !ours {
        log::info!("polkit: session for {cookie} replaced");
        if let Some(f) = done.lock().unwrap().take() {
            f(Err(SESSION_ABORTED.into()));
        }
        return;
    }
    match &outcome {
        Ok(()) => {
            log::info!("polkit: authentication succeeded for {username}");
            if let Some(shot) = pending.lock().unwrap().get(&cookie).cloned() {
                shot.complete(Ok(()));
            }
        }
        // Wrong password: leave the reply held so the dialog can show
        // the error and let the user try again.
        Err(e) if *e == PASSWORD_REJECTED => {
            log::info!("polkit: password rejected for {username}");
        }
        // Anything else (helper gone, comms broken): deny cleanly
        // instead of hanging the request.
        Err(e) => {
            log::warn!("polkit helper: {e}");
            if let Some(shot) = pending.lock().unwrap().get(&cookie).cloned() {
                shot.complete(Err(()));
            }
        }
    }
    if let Some(f) = done.lock().unwrap().take() {
        f(outcome);
    }
}

/// Polkit's helper conversation over its root-owned socket, line protocol
/// identical to `libpolkit-agent`'s `PolkitAgentSession`: username, then
/// cookie, then answer the helper's prompts until `SUCCESS`/`FAILURE`.
/// The first prompt is reported through `hooks` *before* the password is
/// asked for — that is where the echo flag and the PAM messages come from.
fn run_conversation(
    username: &str,
    cookie: &str,
    pwd_rx: &std::sync::mpsc::Receiver<String>,
    hooks: &SessionHooks,
    sessions: &Sessions,
    done: &Arc<Mutex<Option<DoneCb>>>,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let stream = UnixStream::connect(HELPER_SOCKET).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .map_err(|e| e.to_string())?;
    // Hand an abort handle to `end_session`: shutting this clone down
    // frees every blocking read below.
    {
        let mut g = sessions.lock().unwrap();
        match g.get_mut(cookie) {
            Some(s) if Arc::ptr_eq(&s.done, done) => {
                s.sock = Some(stream.try_clone().map_err(|e| e.to_string())?);
            }
            _ => return Err(SESSION_ABORTED.into()),
        }
    }
    let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
    writer.write_all(username.as_bytes()).map_err(|e| e.to_string())?;
    writer.write_all(b"\n").map_err(|e| e.to_string())?;
    writer.write_all(cookie.as_bytes()).map_err(|e| e.to_string())?;
    writer.write_all(b"\n").map_err(|e| e.to_string())?;
    writer.flush().map_err(|e| e.to_string())?;

    let mut reader = BufReader::new(stream);
    let mut password: Option<String> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if read == 0 {
            return Err("helper closed the conversation".into());
        }
        let line = line.trim_end();
        if line.starts_with("PAM_PROMPT_ECHO_OFF ") || line.starts_with("PAM_PROMPT_ECHO_ON ")
        {
            let echo_on = line.starts_with("PAM_PROMPT_ECHO_ON ");
            if password.is_none() {
                // Report the style, then wait for the user to type —
                // this is where responseVisible comes from.
                (hooks.on_style)(echo_on);
                match pwd_rx.recv() {
                    Ok(p) => password = Some(p),
                    Err(_) => return Err(SESSION_ABORTED.into()),
                }
            }
            let password = password.as_deref().unwrap_or_default();
            writer.write_all(password.as_bytes()).map_err(|e| e.to_string())?;
            writer.write_all(b"\n").map_err(|e| e.to_string())?;
            writer.flush().map_err(|e| e.to_string())?;
        } else if line.starts_with("PAM_ERROR_MSG ") || line.starts_with("PAM_TEXT_INFO ") {
            let is_error = line.starts_with("PAM_ERROR_MSG ");
            let text = line.split_once(' ').map(|(_, t)| t.to_string()).unwrap_or_default();
            (hooks.on_info)(text, is_error);
            log::info!("polkit: {line}");
        } else if line == "SUCCESS" {
            // The helper has already told polkitd (as root) that the
            // password checked out; releasing our held reply finishes it.
            return Ok(());
        } else if line == "FAILURE" {
            return Err(PASSWORD_REJECTED.into());
        } else {
            // Helper chatter we don't relay (e.g. its PAM failure note) —
            // skip it and keep reading for the real SUCCESS/FAILURE verdict.
            log::info!("polkit helper: {line}");
        }
    }
}

/// Username for a `unix-user` identity (uid from the wire → `/etc/passwd`).
fn username_for(identity: &AuthIdentity) -> String {
    let uid = identity.details.get("uid").map(|v| {
        let value: &Value = v;
        match value {
            Value::U32(uid) => Some(*uid),
            _ => None,
        }
    });
    match uid.flatten().and_then(username_for_uid) {
        Some(name) => name,
        None => std::env::var("USER").unwrap_or_default(),
    }
}

fn username_for_uid(uid: u32) -> Option<String> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _pw = fields.next()?;
        let id: u32 = fields.next()?.parse().ok()?;
        (id == uid).then(|| name.to_string())
    })
}

/// The logind session this process belongs to: the session our login
/// handed us, or logind's cgroup tracking of our pid. `None` when we are
/// running outside any session (fresh `wsl -e` scripts, containers) — the
/// caller can still be covered by the unix-process subject below.
async fn session_of_this_process(conn: &Connection) -> Option<String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID") {
        if !id.is_empty() {
            return Some(id);
        }
    }
    let logind = LogindProxy::new(conn).await.ok()?;
    let path = logind.get_session_by_pid(std::process::id()).await.ok()?;
    let name = path.as_str().rsplit('/').next()?;
    let id = unescape_logind_name(name);
    (!id.is_empty()).then_some(id)
}

/// logind escapes session ids into object-path components (`_31` for `1`).
fn unescape_logind_name(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_' && i + 3 <= bytes.len() {
            if let Ok(b) = u8::from_str_radix(&name[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// UnixProcess subject for the current process.
fn current_subject() -> (String, HashMap<String, Value<'static>>) {
    let pid = std::process::id();
    let mut details = HashMap::new();
    details.insert("pid".to_string(), Value::U32(pid));
    details.insert("start-time".to_string(), Value::U64(0)); // 0 lets polkitd read it from /proc
    ("unix-process".to_string(), details)
}

/// Spawns the dedicated Polkit agent: system-bus connection, exported
/// interface and registration with `polkitd`, then one thread forwarding
/// [`PolkitEvent`]s into the shell. Errors (no system bus, no polkitd,
/// registration refused) surface as `Err` before anything is left behind.
pub fn spawn<F>(on_event: F) -> std::io::Result<(std::thread::JoinHandle<()>, PolkitHandle)>
where
    F: Fn(PolkitEvent) + Send + 'static,
{
    async_io::block_on(async move {
        // 1. Channel for bridging D-Bus async RPC invocations to calloop.
        let (tx, rx) = std::sync::mpsc::channel();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));

        // 2. System connection hosting our agent interface.
        let conn = zbus::connection::Builder::system()
            .map_err(|e| std::io::Error::other(format!("system bus: {e}")))?
            .serve_at(AGENT_OBJECT_PATH, PolicyKitAgent {
                tx,
                pending: Arc::clone(&pending),
            })
            .map_err(|e| std::io::Error::other(format!("export agent: {e}")))?
            .build()
            .await
            .map_err(|e| std::io::Error::other(format!("connect system bus: {e}")))?;

        // 3. Register our agent: one unix-session per session of ours (what
        //    actually routes other apps' prompts to us — polkitd matches
        //    request subjects against registered ones, it does not walk
        //    pids), plus our own unix-process as a backstop.
        let authority = AuthorityProxy::new(&conn)
            .await
            .map_err(|e| std::io::Error::other(format!("polkit authority: {e}")))?;
        let locale = std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".into());
        let mut session_registered = false;

        match session_of_this_process(&conn).await {
            Some(id) => {
                let mut details = HashMap::new();
                details.insert("session-id".to_string(), Value::Str(id.as_str().into()));
                let subject = ("unix-session".to_string(), details);
                match authority
                    .register_authentication_agent(&subject, &locale, AGENT_OBJECT_PATH)
                    .await
                {
                    Ok(()) => {
                        session_registered = true;
                        log::info!("polkit: agent registered for session {id}");
                    }
                    Err(e) => log::warn!("polkit: session {id}: {e}"),
                }
            }
            None => {
                log::info!(
                    "polkit: no logind session for this process — covering our own pid only"
                );
            }
        }

        let subject = current_subject();
        let own_registered = match authority
            .register_authentication_agent(&subject, &locale, AGENT_OBJECT_PATH)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                log::warn!("polkit: own-process registration: {e}");
                false
            }
        };
        if !session_registered && !own_registered {
            return Err(std::io::Error::other(
                "could not register the polkit agent for any subject",
            ));
        }
        let registered = Registration { session: session_registered, own_process: own_registered };
        log::info!(
            "Polkit authentication agent registered (session: {session_registered}, own process: {own_registered}) on {AGENT_OBJECT_PATH}"
        );

        // 4. One thread delivers events to Raven's calloop handler.
        let thread = std::thread::Builder::new()
            .name("polkit-agent".into())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    on_event(event);
                }
            })
            .map_err(|e| std::io::Error::other(format!("spawn event thread: {e}")))?;

        Ok::<_, std::io::Error>((thread, PolkitHandle { pending, sessions, registered, _conn: conn }))
    })
}
