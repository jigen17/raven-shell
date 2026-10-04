//! The shell-side socket: accepts connections, relays topic forwards.

/// Identity of a connected client within one server.
pub type ConnId = u64;

/// What the host's router wants done with a command line.
#[derive(Debug, Clone)]
pub enum Route {
    /// Reply to the sender immediately.
    Respond(String),
    /// Relay `line` to whichever connection subscribed to `topic`;
    /// its reply comes back later and is routed to the sender.
    Forward { topic: String, line: String },
}

#[cfg(unix)]
mod imp {
    use super::{ConnId, Route};
    use crate::IpcError;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;
    use std::rc::Rc;

    use calloop::generic::{Generic, NoIoDrop};
    use calloop::{Interest, Mode, PostAction};
    use calloop::LoopHandle;

    pub type IpcListener = UnixListener;

    struct Conn {
        stream: UnixStream,
        subscribed: bool,
        read_buf: String,
    }

    struct Inner {
        next_id: ConnId,
        conns: HashMap<ConnId, Conn>,
        topics: HashMap<String, ConnId>,
        /// (topic handler, waiting client) while a forward is in flight.
        pending: Option<(ConnId, ConnId)>,
        queued: VecDeque<(ConnId, String, String)>,
    }

    impl Inner {
        fn new() -> Self {
            Self {
                next_id: 1,
                conns: HashMap::new(),
                topics: HashMap::new(),
                pending: None,
                queued: VecDeque::new(),
            }
        }

        fn drop_conn(&mut self, id: ConnId) {
            self.conns.remove(&id);
            self.topics.retain(|_, c| *c != id);
            if let Some((target, waiter)) = self.pending {
                if target == id {
                    self.pending = None;
                    self.reply(waiter, "err: daemon disconnected\n");
                    self.flush_queue();
                } else if waiter == id {
                    self.pending = None;
                    self.flush_queue();
                }
            }
        }

        /// Write a reply; one-shot (non-subscribed) connections close after it.
        fn reply(&mut self, id: ConnId, line: &str) {
            let keep = match self.conns.get_mut(&id) {
                Some(c) => {
                    let _ = c.stream.write_all(line.as_bytes());
                    c.subscribed
                }
                None => false,
            };
            if !keep {
                self.conns.remove(&id);
            }
        }

        fn flush_queue(&mut self) {
            while self.pending.is_none() {
                let Some((client, topic, line)) = self.queued.pop_front() else {
                    break;
                };
                if !self.conns.contains_key(&client) {
                    continue;
                }
                self.forward(client, &topic, line);
            }
        }

        fn forward(&mut self, client: ConnId, topic: &str, line: String) -> bool {
            let Some(target) = self.topics.get(topic).copied() else {
                self.reply(
                    client,
                    &format!("err: no '{topic}' daemon connected\n"),
                );
                return true;
            };
            if self.pending.is_some() {
                self.queued.push_back((client, topic.to_string(), line));
                return true;
            }
            let ok = self.conns.get_mut(&target).map(|c| {
                c.stream
                    .write_all(format!("{line}\n").as_bytes())
                    .is_ok()
            });
            if ok == Some(true) {
                self.pending = Some((target, client));
                true
            } else {
                self.reply(client, "err: daemon disconnected\n");
                self.drop_conn(target);
                true
            }
        }
    }

    type Router<D> = Rc<RefCell<Box<dyn FnMut(&mut D, ConnId, &str) -> Route + 'static>>>;

    /// Cloneable handle for the host itself: relays lines to topic daemons
    /// without a client connection (fire-and-forget, replies are dropped).
    #[derive(Clone)]
    pub struct IpcHandle {
        inner: Rc<RefCell<Inner>>,
    }

    impl IpcHandle {
        pub fn topic(&self, topic: &str, line: String) {
            self.inner.borrow_mut().forward(0, topic, line);
        }
    }

    /// Bind the socket path, removing a stale socket if present.
    pub fn bind(path: &Path) -> Result<IpcListener, IpcError> {
        let _ = std::fs::remove_file(path);
        Ok(UnixListener::bind(path)?)
    }

    /// Attach the server to a calloop loop.
    ///
    /// `sub <topic>` is handled by the transport (registers the connection as
    /// that topic's handler). Every other line goes to `router`, which either
    /// answers [`Route::Respond`] or [`Route::Forward`]s the raw line to a
    /// subscribed daemon; the daemon's next line is relayed back to the
    /// original sender. Connections are closed after their reply unless they
    /// subscribed (half-close from one-shot clients like `raven wall status` is fine —
    /// the write side stays open until the reply goes out).
    pub fn attach<D: 'static>(
        handle: &LoopHandle<'static, D>,
        listener: IpcListener,
        router: impl FnMut(&mut D, ConnId, &str) -> Route + 'static,
    ) -> Result<IpcHandle, IpcError> {
        listener.set_nonblocking(true)?;
        let inner: Rc<RefCell<Inner>> = Rc::new(RefCell::new(Inner::new()));
        let router: Router<D> = Rc::new(RefCell::new(Box::new(router)));

        let h = handle.clone();
        let i = inner.clone();
        let r = router.clone();
        handle
            .insert_source(
                Generic::new(listener, Interest::READ, Mode::Level),
                move |_, listener: &mut NoIoDrop<UnixListener>, _data: &mut D| {
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => add_conn(&h, &i, &r, stream),
                            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| IpcError::Loop(e.to_string()))?;
        Ok(IpcHandle { inner })
    }

    fn add_conn<D: 'static>(
        handle: &LoopHandle<'static, D>,
        inner: &Rc<RefCell<Inner>>,
        router: &Router<D>,
        stream: UnixStream,
    ) {
        let read_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = read_stream.set_nonblocking(true);

        let id = {
            let mut inn = inner.borrow_mut();
            let id = inn.next_id;
            inn.next_id += 1;
            inn.conns.insert(
                id,
                Conn {
                    stream,
                    subscribed: false,
                    read_buf: String::new(),
                },
            );
            id
        };

        let i = inner.clone();
        let r = router.clone();
        let res = handle.insert_source(
            Generic::new(read_stream, Interest::READ, Mode::Level),
            move |_, source: &mut NoIoDrop<UnixStream>, data: &mut D| {
                let mut buf = [0u8; 4096];
                let mut eof = false;
                let mut lines: Vec<String> = Vec::new();

                loop {
                    match source.as_ref().read(&mut buf) {
                        Ok(0) => {
                            eof = true;
                            break;
                        }
                        Ok(n) => {
                            let mut inn = i.borrow_mut();
                            let Some(conn) = inn.conns.get_mut(&id) else {
                                return Ok(PostAction::Remove);
                            };
                            conn.read_buf
                                .push_str(&String::from_utf8_lossy(&buf[..n]));
                            while let Some(pos) = conn.read_buf.find('\n') {
                                let raw: String = conn.read_buf.drain(..=pos).collect();
                                lines.push(raw.trim_end().to_string());
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            eof = true;
                            break;
                        }
                    }
                }

                for line in lines {
                    if line.is_empty() {
                        continue;
                    }

                    // transport-level: subscription
                    if let Some(topic) = line.strip_prefix("sub ") {
                        let topic = topic.trim().to_string();
                        let mut inn = i.borrow_mut();
                        if !inn.conns.contains_key(&id) {
                            continue;
                        }
                        let taken = inn
                            .topics
                            .get(&topic)
                            .map(|&t| t != id)
                            .unwrap_or(false);
                        if taken {
                            inn.reply(id, &format!("err: topic '{topic}' already served\n"));
                        } else {
                            inn.topics.insert(topic, id);
                            if let Some(c) = inn.conns.get_mut(&id) {
                                c.subscribed = true;
                            }
                            inn.reply(id, "ok\n");
                        }
                        continue;
                    }

                    // is this conn the daemon answering a forwarded command?
                    let is_reply = i
                        .borrow()
                        .pending
                        .map(|(target, _)| target == id)
                        .unwrap_or(false);
                    if is_reply {
                        let mut inn = i.borrow_mut();
                        if let Some((_, waiter)) = inn.pending.take() {
                            inn.reply(waiter, &format!("{}\n", line));
                        }
                        inn.flush_queue();
                        continue;
                    }

                    // plain command → router
                    let route = {
                        let mut rt = r.borrow_mut();
                        rt(data, id, &line)
                    };
                    match route {
                        Route::Respond(resp) => i.borrow_mut().reply(id, &resp),
                        Route::Forward { topic, line } => {
                            i.borrow_mut().forward(id, &topic, line);
                        }
                    }
                }

                // A one-shot client already got its reply: drop our read half
                // too, so the connection fully closes and the client sees EOF
                // instead of waiting for its own timeout.
                if !i.borrow().conns.contains_key(&id) {
                    return Ok(PostAction::Remove);
                }

                if eof {
                    // A half-closed one-shot client still gets its async reply;
                    // a subscribed daemon dying must unregister its topic.
                    let mut inn = i.borrow_mut();
                    let subscribed = inn.conns.get(&id).map(|c| c.subscribed).unwrap_or(false);
                    let in_flight = inn
                        .pending
                        .map(|(target, waiter)| target == id || waiter == id)
                        .unwrap_or(false);
                    if subscribed {
                        inn.drop_conn(id);
                    } else if !in_flight {
                        inn.conns.remove(&id);
                    }
                    return Ok(PostAction::Remove);
                }
                Ok(PostAction::Continue)
            },
        );
        if let Err(e) = res {
            inner.borrow_mut().drop_conn(id);
            let _ = e;
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{ConnId, Route};
    use crate::IpcError;
    use calloop::LoopHandle;
    use std::path::Path;

    /// Opaque placeholder on non-unix platforms.
    pub struct IpcListener;

    /// Placeholder handle on non-unix platforms.
    #[derive(Clone)]
    pub struct IpcHandle;

    impl IpcHandle {
        pub fn topic(&self, _topic: &str, _line: String) {}
    }

    pub fn bind(_path: &Path) -> Result<IpcListener, IpcError> {
        Err(IpcError::Unsupported)
    }

    pub fn attach<D: 'static>(
        _handle: &LoopHandle<'static, D>,
        _listener: IpcListener,
        _router: impl FnMut(&mut D, ConnId, &str) -> Route + 'static,
    ) -> Result<IpcHandle, IpcError> {
        Err(IpcError::Unsupported)
    }
}

pub use imp::{attach, bind, IpcHandle, IpcListener};
