//! Direct PAM authentication — raven's own unlock path.
//!
//! The polkit dialog can never use this: `polkitd` only trusts the root
//! agent helper behind `/run/polkit/agent-helper.socket`, so that side
//! stays on [`crate::dbus::polkit`] with its literal wire tokens. This
//! module authenticates *our own* user — the session-lock screen, and
//! anything else asking "is this person who they say they are" without a
//! privileged helper.
//!
//! PAM calls block (a real password hash is a real hash), so callers that
//! care about the event loop use [`spawn`]: a worker thread, an `mpsc`
//! event stream, zero polling — the same contract as `polkit::spawn`.
//!
//! The conversation styles PAM speaks (`echo on/off` prompts, info and
//! error lines) are the same tokens the polkit helper carries over its
//! socket; here they arrive in-process, so the flags the Quickshell
//! `AuthFlow` exposes (`responseVisible`, `supplementaryMessage`, …) are
//! known *before* the result, not after.

#![allow(dead_code)]

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use pam_client::{Context, ConversationHandler, ErrorCode, Flag};

/// The PAM service to consult — decides which `/etc/pam.d` policy runs.
/// `login`'s auth stack is plain `pam_unix` via `common-auth`.
pub const DEFAULT_SERVICE: &str = "login";

/// Hard cap on conversation rounds per attempt. A healthy stack asks
/// once (password) or twice (password + OTP); a runaway module asking
/// forever gets broken off with a conversation error.
const MAX_PROMPTS: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PamResult {
    Success,
    Failed,
    MaxTries,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PamError {
    /// The conversation broke off before PAM could finish (cancel, or
    /// a module asked more questions than [`MAX_PROMPTS`] allows).
    Cancelled,
    TryAuthFailed,
    InternalError,
    StartFailed,
}

/// What a conversation round answered — the ground behind the flags
/// Quickshell's `AuthFlow` exposes (`isSuccessful` / `failed`).
pub type AuthResult = Result<PamResult, PamError>;

/// One step of a PAM run, in arrival order. [`PamEvent::Done`] is always
/// last; [`spawn`] guarantees that ordering across the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PamEvent {
    /// PAM wants input. `text` is the module's prompt (often just
    /// "Password:"), `echo_on` whether the answer is displayed — the
    /// live value behind `AuthFlow.responseVisible`.
    Prompt { echo_on: bool, text: String },
    /// `PAM_TEXT_INFO` (`is_error = false`) or `PAM_ERROR_MSG` (`true`) —
    /// the live value behind `AuthFlow.supplementaryMessage`.
    Info { text: String, is_error: bool },
    /// Terminal result of the attempt.
    Done { result: AuthResult },
}

/// AuthFlow-shaped state, updated in place while the conversation runs.
/// Shared with the conversation handler (which lives inside the PAM
/// `Context` for the duration of one [`PamAuthenticator::authenticate`]).
#[derive(Default)]
struct AuthState {
    active: bool,
    response_visible: bool,
    response_required: bool,
    message: String,
    message_is_error: bool,
}

pub struct PamAuthenticator {
    user: String,
    service: String,
    state: Arc<Mutex<AuthState>>,
    cancelled: Arc<AtomicBool>,
    failed: u32,
    config_directory: PathBuf,
    config: PathBuf,
}

impl PamAuthenticator {
    pub fn new(user: impl Into<String>) -> Self {
        Self::with_service(user, DEFAULT_SERVICE)
    }

    pub fn with_service(user: impl Into<String>, service: impl Into<String>) -> Self {
        let config_directory = dirs::config_dir().unwrap_or_default().join("raven");
        let config = config_directory.join("auth.toml");
        Self {
            user: user.into(),
            service: service.into(),
            state: Arc::new(Mutex::new(AuthState::default())),
            cancelled: Arc::new(AtomicBool::new(false)),
            failed: 0,
            config_directory,
            config,
        }
    }

    /// Run one full attempt: `pam_authenticate` then `pam_acct_mgmt`.
    ///
    /// Blocks the calling thread — `spawn` is the event-loop-safe entry.
    /// `tx` (when present) receives the prompt/info events and a final
    /// [`PamEvent::Done`], so an event stream and this return value always
    /// agree. The password is only ever handed to the conversation as an
    /// answer; it is never logged and dropped when the run ends.
    pub fn authenticate(&mut self, password: &str, tx: Option<Sender<PamEvent>>) -> AuthResult {
        if self.cancelled.swap(false, Ordering::SeqCst) {
            return self.finish(Err(PamError::Cancelled), &tx);
        }
        {
            let mut st = lock(&self.state);
            st.active = true;
            st.response_visible = false;
            st.response_required = false;
            st.message.clear();
            st.message_is_error = false;
        }
        let password = match CString::new(password) {
            Ok(p) => p,
            Err(_) => return self.finish(Err(PamError::InternalError), &tx),
        };
        let conv = RavenConv {
            password,
            tx: tx.clone(),
            state: self.state.clone(),
            cancelled: self.cancelled.clone(),
            prompts: 0,
        };
        let mut ctx = match Context::new(&self.service, Some(&self.user), conv) {
            Ok(ctx) => ctx,
            Err(e) => {
                log::warn!("pam: context for service {:?}: {}", self.service, e);
                return self.finish(Err(PamError::StartFailed), &tx);
            }
        };
        let result = match ctx.authenticate(Flag::NONE) {
            Ok(()) => match ctx.acct_mgmt(Flag::NONE) {
                Ok(()) => Ok(PamResult::Success),
                Err(e) => map_code(e.code(), &self.cancelled),
            },
            Err(e) => map_code(e.code(), &self.cancelled),
        };
        self.finish(result, &tx)
    }

    /// Break off the attempt: the conversation refuses the next prompt,
    /// and a run already past its prompt returns [`PamError::Cancelled`]
    /// once PAM unwinds. One-shot — the flag is consumed by the run.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_active(&self) -> bool {
        lock(&self.state).active
    }

    /// Is PAM currently asking something whose answer would be shown?
    pub fn response_visible(&self) -> bool {
        lock(&self.state).response_visible
    }

    /// Is an answer required right now?
    pub fn response_required(&self) -> bool {
        lock(&self.state).response_required
    }

    /// Latest supplementary message (last PAM info/error line wins).
    pub fn message(&self) -> String {
        lock(&self.state).message.clone()
    }

    pub fn message_is_error(&self) -> bool {
        lock(&self.state).message_is_error
    }

    /// Failed attempts on this authenticator, this run included.
    pub fn failed(&self) -> u32 {
        self.failed
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    /// Wrap up: state down, attempts counted, `Done` sent, cancel consumed.
    fn finish(&mut self, result: AuthResult, tx: &Option<Sender<PamEvent>>) -> AuthResult {
        let cancelled = self.cancelled.swap(false, Ordering::SeqCst);
        {
            let mut st = lock(&self.state);
            st.active = false;
            st.response_required = false;
            st.response_visible = false;
        }
        let result = if cancelled {
            Err(PamError::Cancelled)
        } else {
            result
        };
        match &result {
            Ok(PamResult::Success) => log::info!("pam: auth ok for {}", self.user),
            Ok(PamResult::Failed) | Ok(PamResult::MaxTries) => self.failed += 1,
            Ok(PamResult::Error) => log::warn!("pam: auth error for {}", self.user),
            Err(PamError::Cancelled) => log::info!("pam: attempt cancelled"),
            Err(e) => log::warn!("pam: attempt broke down: {e:?}"),
        }
        if let Some(tx) = tx {
            let _ = tx.send(PamEvent::Done { result });
        }
        result
    }
}

/// Handle to a running [`spawn`]ed attempt.
pub struct PamHandle {
    state: Arc<Mutex<AuthState>>,
    cancelled: Arc<AtomicBool>,
}

impl PamHandle {
    /// Ask the attempt to stop; takes effect at PAM's next prompt or
    /// once the current call unwinds (a hash in flight can't be
    /// interrupted — same honesty as the polkit agent's cancel).
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// True from [`spawn`] until the worker finishes. The state flips
    /// before `PamEvent::Done` is sent, so once `Done` arrives this is
    /// guaranteed false — react to the event, poll nothing.
    pub fn is_running(&self) -> bool {
        lock(&self.state).active
    }
}

/// Authenticate on a worker thread, streaming events into `tx`.
///
/// Event order: any number of `Prompt`/`Info`, then exactly one `Done`
/// — always the last message. The password is moved into the worker and
/// dropped with the attempt.
pub fn spawn(
    user: impl Into<String>,
    password: String,
    service: impl Into<String>,
    tx: Sender<PamEvent>,
) -> PamHandle {
    let mut auth = PamAuthenticator::with_service(user.into(), service.into());
    // Mark the run live before the thread exists so `is_running` never
    // lies during the gap between spawn and first schedule.
    lock(&auth.state).active = true;
    let state = auth.state.clone();
    let cancelled = auth.cancelled.clone();
    std::thread::spawn(move || {
        let _ = auth.authenticate(&password, Some(tx));
        drop(password);
    });
    PamHandle { state, cancelled }
}

/// The bridge: answers every prompt from the pre-collected password and
/// mirrors the conversation into [`PamEvent`]s + shared state.
struct RavenConv {
    password: CString,
    tx: Option<Sender<PamEvent>>,
    state: Arc<Mutex<AuthState>>,
    cancelled: Arc<AtomicBool>,
    prompts: u32,
}

impl ConversationHandler for RavenConv {
    fn prompt_echo_on(&mut self, prompt: &CStr) -> Result<CString, ErrorCode> {
        self.answer(prompt, true)
    }

    fn prompt_echo_off(&mut self, prompt: &CStr) -> Result<CString, ErrorCode> {
        self.answer(prompt, false)
    }

    fn text_info(&mut self, msg: &CStr) {
        self.message(msg, false);
    }

    fn error_msg(&mut self, msg: &CStr) {
        self.message(msg, true);
    }
}

impl RavenConv {
    fn answer(&mut self, prompt: &CStr, echo_on: bool) -> Result<CString, ErrorCode> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(ErrorCode::CONV_ERR);
        }
        self.prompts += 1;
        if self.prompts > MAX_PROMPTS {
            log::warn!("pam: conversation exceeded {MAX_PROMPTS} prompts, breaking off");
            return Err(ErrorCode::CONV_ERR);
        }
        {
            let mut st = lock(&self.state);
            st.response_required = true;
            st.response_visible = echo_on;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(PamEvent::Prompt {
                echo_on,
                text: prompt.to_string_lossy().into_owned(),
            });
        }
        Ok(self.password.clone())
    }

    fn message(&mut self, msg: &CStr, is_error: bool) {
        let text = msg.to_string_lossy().into_owned();
        {
            let mut st = lock(&self.state);
            st.message = text.clone();
            st.message_is_error = is_error;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(PamEvent::Info { text, is_error });
        }
    }
}

/// PAM return code → our answer. `Ok(_)` means PAM reached a verdict,
/// `Err(_)` means we never let it (start/conversation/cancel problems).
fn map_code(code: ErrorCode, cancelled: &AtomicBool) -> AuthResult {
    if cancelled.load(Ordering::SeqCst) {
        return Err(PamError::Cancelled);
    }
    match code {
        ErrorCode::AUTH_ERR
        | ErrorCode::USER_UNKNOWN
        | ErrorCode::PERM_DENIED
        | ErrorCode::CRED_INSUFFICIENT
        | ErrorCode::ACCT_EXPIRED
        | ErrorCode::NEW_AUTHTOK_REQD => Ok(PamResult::Failed),
        ErrorCode::MAXTRIES => Ok(PamResult::MaxTries),
        ErrorCode::CONV_ERR => Err(PamError::TryAuthFailed),
        ErrorCode::ABORT => Err(PamError::InternalError),
        other => {
            log::warn!("pam: unhandled code {other:?}");
            Ok(PamResult::Error)
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
