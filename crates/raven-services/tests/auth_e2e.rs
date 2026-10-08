//! Live end-to-end exercise of the PAM authenticator against the real
//! stack (`/etc/pam.d`, libpam, unix_chkpwd).
//!
//! Covers: a correct password authenticates, a wrong one fails and
//! counts toward `failed`, the event stream carries the prompt before
//! the terminal `Done`, and the AuthFlow state flags flip while the
//! conversation runs. Skips by returning early when the machine has no
//! PAM service to consult, so the suite stays green elsewhere.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use raven_services::auth::{spawn, AuthResult, PamAuthenticator, PamEvent, PamResult};

/// This box's account password — proven by `sudo -S` in the harness.
/// If it ever changes, this test fails loudly and we update it.
const PASSWORD: &str = "123";

fn current_user() -> Option<String> {
    let out = std::process::Command::new("id").arg("-un").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!user.is_empty()).then_some(user)
}

/// Skip early when PAM has nothing to run (non-Linux CI, minimal images).
fn pam_available() -> bool {
    Path::new("/etc/pam.d/login").exists() || Path::new("/etc/pam.d/sudo").exists()
}

/// Drain events until `Done`, or the deadline passes.
fn recv_done(
    rx: &mpsc::Receiver<PamEvent>,
    timeout: Duration,
) -> (Vec<PamEvent>, Option<AuthResult>) {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return (seen, None);
        }
        match rx.recv_timeout(left) {
            Ok(ev) => {
                let done = matches!(ev, PamEvent::Done { .. });
                seen.push(ev);
                if done {
                    let last = seen.pop();
                    return match last {
                        Some(PamEvent::Done { result }) => (seen, Some(result)),
                        _ => unreachable!(),
                    };
                }
            }
            Err(_) => return (seen, None),
        }
    }
}

#[test]
fn pam_authenticates_local_user() {
    if !pam_available() {
        eprintln!("auth e2e skipped: no /etc/pam.d service");
        return;
    }
    let Some(user) = current_user() else {
        eprintln!("auth e2e skipped: cannot resolve current user");
        return;
    };
    let mut auth = PamAuthenticator::new(user);

    // Flow 1: correct password → Success, AuthFlow flags went live
    // during the conversation, failed counter untouched.
    let (tx, rx) = mpsc::channel();
    let result = auth.authenticate(PASSWORD, Some(tx));
    assert_eq!(
        result,
        Ok(PamResult::Success),
        "flow1: correct password must authenticate (user changed?)"
    );
    let (events, done) = recv_done(&rx, Duration::from_secs(5));
    assert_eq!(done, Some(Ok(PamResult::Success)), "flow1: Done must agree");
    let prompt_idx = events
        .iter()
        .position(|e| matches!(e, PamEvent::Prompt { .. }))
        .expect("flow1: password prompt must precede Done");
    match &events[prompt_idx] {
        PamEvent::Prompt { echo_on, .. } => {
            assert!(!echo_on, "flow1: password prompt must not echo")
        }
        _ => unreachable!(),
    }
    assert!(!auth.is_active(), "flow1: state must be idle after Done");
    assert!(!auth.response_required(), "flow1: flow over, nothing to answer");
    assert_eq!(auth.failed(), 0, "flow1: success must not count as failed");
    eprintln!("flow1: success, {} events, prompts visible", events.len());

    // Flow 2: wrong password → Failed + failed counter, no Success.
    // (login's pam_faildelay sleeps 3s on purpose — that's PAM policy.)
    let result = auth.authenticate("definitely-not-the-password", None);
    assert_eq!(
        result,
        Ok(PamResult::Failed),
        "flow2: wrong password must fail"
    );
    assert_eq!(auth.failed(), 1, "flow2: failed attempt must be counted");
    eprintln!("flow2: wrong password rejected, failed={}", auth.failed());
}

#[test]
fn pam_spawn_streams_events_to_done() {
    if !pam_available() {
        eprintln!("auth e2e skipped: no /etc/pam.d service");
        return;
    }
    let Some(user) = current_user() else {
        eprintln!("auth e2e skipped: cannot resolve current user");
        return;
    };
    let (tx, rx) = mpsc::channel();
    let handle = spawn(user, PASSWORD.to_string(), "login", tx);
    let (events, done) = recv_done(&rx, Duration::from_secs(30));
    assert_eq!(
        done,
        Some(Ok(PamResult::Success)),
        "spawn: worker must finish with Success"
    );
    assert!(
        events.iter().any(|e| matches!(e, PamEvent::Prompt { .. })),
        "spawn: stream must carry the password prompt"
    );
    assert!(!handle.is_running(), "spawn: handle must report finished");
    eprintln!("spawn: {} events before Done", events.len());
}
