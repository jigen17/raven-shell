//! Live end-to-end exercise of the polkit agent against the system bus.
//!
//! Covers the dialog-side mechanics polkit drives us with: the prompt
//! arrives for a registered `unix-process` subject, the `BeginAuthentication`
//! reply is held while the dialog is open, and dismissing it answers with
//! `org.freedesktop.PolicyKit1.Error.Cancelled`. The grant path (helper
//! conversation with the real admin password) is deliberately not exercised
//! here — that needs a human at the dialog.
//!
//! Requires the real stack (system bus, polkitd, `pkcheck`); skips by
//! returning early anywhere that stack is unavailable, so the suite stays
//! green on machines without polkit.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use raven_services::dbus::polkit::{self, AuthRequest, PolkitEvent};

const ACTION: &str = "org.freedesktop.policykit.exec";

/// Test logger: raven-services logs through `log` with no subscriber in
/// tests, and the agent's messages we need to see land there.
struct EprintlnLogger;
impl log::Log for EprintlnLogger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        eprintln!("[{}] {}", record.level(), record.args());
    }
    fn flush(&self) {}
}
static LOGGER: EprintlnLogger = EprintlnLogger;

fn install_logger() {
    let _ = log::set_logger(&LOGGER).map(|()| log::set_max_level(log::LevelFilter::Info));
}

/// Drain events until a `ShowPrompt` arrives (older events skipped).
fn recv_prompt(
    rx: &std::sync::mpsc::Receiver<PolkitEvent>,
    timeout: Duration,
) -> Option<AuthRequest> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        match rx.recv_timeout(left) {
            Ok(PolkitEvent::ShowPrompt(req)) => return Some(req),
            Ok(PolkitEvent::DismissPrompt { .. }) => continue,
            Ok(PolkitEvent::AuthResult { .. }) => continue,
            Ok(PolkitEvent::SessionStyle { .. }) => continue,
            Ok(PolkitEvent::SessionInfo { .. }) => continue,
            Err(_) => return None,
        }
    }
}

fn spawn_pkcheck(pid: u32) -> std::io::Result<std::process::Child> {
    Command::new("pkcheck")
        .args(["-a", ACTION, "-u", "-p"])
        .arg(pid.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

#[test]
fn agent_holds_reply_until_dismissed() {
    install_logger();
    let (tx, rx) = std::sync::mpsc::channel();
    let (_thread, handle) = match polkit::spawn(move |ev| {
        let _ = tx.send(ev);
    }) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("polkit e2e skipped: agent spawn failed: {e}");
            return;
        }
    };

    // Flow 1: prompt for our own subject, reply held until we dismiss.
    let mut auth = match spawn_pkcheck(std::process::id()) {
        Ok(child) => child,
        Err(e) => {
            eprintln!("polkit e2e skipped: pkcheck unavailable: {e}");
            return;
        }
    };
    let Some(req) = recv_prompt(&rx, Duration::from_secs(20)) else {
        panic!("flow1: prompt never arrived for our own pid");
    };
    eprintln!(
        "flow1: prompt action={} identities={:?}",
        req.action_id, req.identities
    );
    assert_eq!(req.action_id, ACTION, "flow1: action should round-trip");
    assert!(!req.identities.is_empty(), "flow1: polkitd must offer an identity");

    // The reply must be held: pkcheck is still blocked while we sit on the
    // cookie, proving polkitd is waiting for our BeginAuthentication reply.
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        auth.try_wait().expect("flow1: try_wait").is_none(),
        "flow1: pkcheck finished before we answered — reply was not held"
    );
    assert!(handle.is_pending(&req.cookie), "flow1: cookie should be pending");

    // Dismiss: BeginAuthentication replies Cancelled, no authorization.
    handle.cancel(&req.cookie);
    assert!(!handle.is_pending(&req.cookie), "flow1: cancel must drop the pending");
    let out = auth.wait_with_output().expect("flow1: pkcheck exit");
    assert!(
        !out.status.success(),
        "flow1: dismissed check must not grant, status {:?}",
        out.status
    );
    eprintln!("flow1: dismissed cleanly, pkcheck status {:?}", out.status.code());

    // Flow 2 (informational): does routing work for a subject that is not
    // our own process? Equality-only matching would say no; uid/lineage
    // matching (what real apps like pkexec rely on) would say yes.
    if let Ok(mut sleeper) = Command::new("sleep").arg("30").spawn() {
        if let Ok(mut other) = spawn_pkcheck(sleeper.id()) {
            match recv_prompt(&rx, Duration::from_secs(8)) {
                Some(req2) => {
                    eprintln!("flow2: prompt for a foreign pid — matching resolves lineage/uid");
                    handle.cancel(&req2.cookie);
                }
                None => {
                    eprintln!("flow2: no prompt for a foreign pid — subject-equality only");
                }
            }
            let _ = other.wait();
        }
        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}
