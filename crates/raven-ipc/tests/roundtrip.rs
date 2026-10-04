#![cfg(unix)]
//! Real-socket roundtrip: a reply comes back promptly and the server closes
//! the connection afterwards. Guards against the read-side deadlock where the
//! server kept its cloned read fd open, so one-shot clients hung until their
//! timeout fired (EAGAIN / os error 11).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::EventLoop;
use raven_ipc::{attach, bind, Route};

fn with_shell<F>(tag: &str, client: F) -> (String, u32)
where
    F: FnOnce(PathBuf) -> String + Send + 'static,
{
    let dir = std::env::temp_dir().join(format!(
        "raven-ipc-roundtrip-{tag}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.sock");
    let _ = std::fs::remove_file(&path);

    let mut ev: EventLoop<u32> = EventLoop::try_new().unwrap();
    let handle = ev.handle();
    let listener = bind(&path).unwrap();
    attach(&handle, listener, |data, _id, line| {
        *data += 1;
        Route::Respond(format!("got {line}\n"))
    })
    .unwrap();

    let p = path.clone();
    let t = std::thread::spawn(move || client(p));

    let mut count = 0u32;
    let start = Instant::now();
    while !t.is_finished() && start.elapsed() < Duration::from_secs(6) {
        ev.dispatch(Some(Duration::from_millis(5)), &mut count)
            .unwrap();
    }
    let reply = t.join().unwrap();
    let _ = std::fs::remove_file(&path);
    (reply, count)
}

#[test]
fn send_gets_reply() {
    let (reply, count) = with_shell("send", |p| raven_ipc::send(&p, "ping").unwrap());
    assert_eq!(reply, "got ping\n");
    assert_eq!(count, 1);
}

#[test]
fn server_closes_after_reply() {
    let (reply, count) = with_shell("close", |p| {
        let mut s = std::os::unix::net::UnixStream::connect(p).unwrap();
        s.write_all(b"ping\n").unwrap();
        s.shutdown(std::net::Shutdown::Write).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    });
    assert_eq!(reply, "got ping\n");
    assert_eq!(count, 1);
}
