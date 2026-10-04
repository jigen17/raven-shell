//! Client side: one-shot requests and long-lived topic subscriptions.

use std::path::{Path, PathBuf};

#[cfg(unix)]
mod imp {
    use super::{Path, PathBuf};
    use crate::IpcError;
    use std::cell::RefCell;
    use std::io::{BufRead, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::rc::Rc;
    use std::time::Duration;

    use calloop::generic::{Generic, NoIoDrop};
    use calloop::timer::Timer;
    use calloop::{Interest, Mode, PostAction};
    use calloop::LoopHandle;

    /// Send one line, half-close, wait for the reply line (5 s timeout).
    /// Reads exactly one line — a server that keeps its side of the socket
    /// open after replying no longer makes this hang until the timeout.
    pub fn send(path: &Path, line: &str) -> Result<String, IpcError> {
        let mut stream = UnixStream::connect(path)?;
        stream.write_all(format!("{}\n", line.trim_end()).as_bytes())?;
        stream.shutdown(std::net::Shutdown::Write)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut reader = std::io::BufReader::new(stream);
        let mut out = String::new();
        reader.read_line(&mut out)?;
        Ok(out)
    }

    type LineHandler<D> =
        Rc<RefCell<Box<dyn FnMut(&mut D, &str) -> Option<String> + 'static>>>;

    /// Connect to `path`, `sub <topic>`, and deliver every incoming line to
    /// `on_line` (returning `Some(reply)` sends a line back). If the shell
    /// isn't up yet — or goes away — the connection is retried every 1.5 s.
    pub fn attach_client<D: 'static>(
        handle: &LoopHandle<'static, D>,
        path: PathBuf,
        topic: String,
        on_line: impl FnMut(&mut D, &str) -> Option<String> + 'static,
    ) -> Result<(), IpcError> {
        let f: LineHandler<D> = Rc::new(RefCell::new(Box::new(on_line)));
        connect_or_retry(handle, path, topic, f);
        Ok(())
    }

    fn connect_or_retry<D: 'static>(
        handle: &LoopHandle<'static, D>,
        path: PathBuf,
        topic: String,
        f: LineHandler<D>,
    ) {
        let mut stream = match UnixStream::connect(&path) {
            Ok(s) => s,
            Err(e) => {
                log::debug!("ipc connect {} failed: {e}, retrying", path.display());
                schedule_retry(handle, path, topic, f);
                return;
            }
        };

        if let Err(e) = stream.write_all(format!("sub {topic}\n").as_bytes()) {
            log::debug!("ipc sub failed: {e}, retrying");
            schedule_retry(handle, path, topic, f);
            return;
        }
        let _ = stream.set_nonblocking(true);

        let h = handle.clone();
        let p = path.clone();
        let t = topic.clone();
        let f2 = f.clone();
        let res = handle.insert_source(
            Generic::new(stream, Interest::READ, Mode::Level),
            move |_, source: &mut NoIoDrop<UnixStream>, data: &mut D| {
                let mut buf = [0u8; 4096];
                let mut incoming = String::new();
                let mut dead = false;
                loop {
                    match source.as_ref().read(&mut buf) {
                        Ok(0) => {
                            dead = true;
                            break;
                        }
                        Ok(n) => incoming.push_str(&String::from_utf8_lossy(&buf[..n])),
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            dead = true;
                            break;
                        }
                    }
                }

                for line in incoming.lines().filter(|l| !l.is_empty()) {
                    let reply = { f2.borrow_mut()(data, line) };
                    if let Some(reply) = reply {
                        let _ = source.as_ref().write_all(reply.as_bytes());
                    }
                }

                if dead {
                    schedule_retry(&h, p.clone(), t.clone(), f2.clone());
                    return Ok(PostAction::Remove);
                }
                Ok(PostAction::Continue)
            },
        );
        if let Err(e) = res {
            let _ = e;
            schedule_retry(handle, path, topic, f);
            return;
        }
        log::info!("ipc connected to {} as '{topic}'", path.display());
    }

    fn schedule_retry<D: 'static>(
        handle: &LoopHandle<'static, D>,
        path: PathBuf,
        topic: String,
        f: LineHandler<D>,
    ) {
        let h = handle.clone();
        let timer = Timer::from_duration(Duration::from_millis(1500));
        let _ = handle.insert_source(timer, move |_, _meta: &mut (), _data: &mut D| {
            connect_or_retry(&h, path.clone(), topic.clone(), f.clone());
            calloop::timer::TimeoutAction::Drop
        });
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{Path, PathBuf};
    use crate::IpcError;
    use calloop::LoopHandle;

    pub fn send(_path: &Path, _line: &str) -> Result<String, IpcError> {
        Err(IpcError::Unsupported)
    }

    pub fn attach_client<D: 'static>(
        _handle: &LoopHandle<'static, D>,
        _path: PathBuf,
        _topic: String,
        _on_line: impl FnMut(&mut D, &str) -> Option<String> + 'static,
    ) -> Result<(), IpcError> {
        Err(IpcError::Unsupported)
    }
}

pub use imp::{attach_client, send};
