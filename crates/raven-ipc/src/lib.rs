//! raven-ipc — shell-wide unix socket protocol + server/client library.
//!
//! Transport and line protocol only. One socket for the whole shell
//! (`$XDG_RUNTIME_DIR/raven.sock`): the `raven` binary hosts it and handles
//! every command in-process (wallpaper, picker, quit), clients send one-shot
//! commands and print the reply, and `sub <topic>` remains available to
//! external relays.
//!
//! Unix sockets are unix-only: on non-unix targets the API still exists but
//! returns [`IpcError::Unsupported`] so the workspace stays checkable.

mod client;
mod protocol;
mod server;

pub use client::{attach_client, send};
pub use protocol::{parse, Command, PickerAction, Response};
pub use server::{attach, bind, ConnId, IpcHandle, IpcListener, Route};

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("ipc io: {0}")]
    Io(#[from] std::io::Error),
    #[error("ipc loop registration: {0}")]
    Loop(String),
    #[error("ipc unsupported on this platform")]
    Unsupported,
}

/// `$XDG_RUNTIME_DIR` (falls back to `/tmp`).
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// e.g. `socket_path("raven.sock")` → `$XDG_RUNTIME_DIR/raven.sock`
pub fn socket_path(name: &str) -> PathBuf {
    runtime_dir().join(name)
}
