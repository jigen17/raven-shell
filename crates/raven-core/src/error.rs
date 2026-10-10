use std::{
    io,
    path::{Path, PathBuf},
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum LaunchError {
    #[error("command is empty")]
    EmptyCommand,

    #[error("'{program}' not found on $PATH")]
    ProgramNotFound {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("terminal '{terminal}' not found (set $TERMINAL)")]
    TerminalNotFound {
        terminal: String,
        #[source]
        source: io::Error,
    },

    #[error("working directory '{}' does not exist", path.display())]
    WorkingDirMissing { path: PathBuf },

    #[error("working directory '{}' is not a directory", path.display())]
    WorkingDirNotADir { path: PathBuf },

    #[error("permission denied running '{program}'")]
    PermissionDenied {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("'{program}' is not a valid executable (no shebang / wrong format)")]
    ExecFormat {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("argument list too long for '{program}'")]
    ArgumentListTooLong {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("'{program}' is busy (open for writing)")]
    ExecutableBusy {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("an argument contains a NUL byte")]
    InvalidArgument(#[source] io::Error),

    #[error("system limit hit while spawning '{program}' (fds, memory or processes)")]
    ResourceLimit {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("failed to spawn '{program}'")]
    Other {
        program: String,
        #[source]
        source: io::Error,
    },

    #[error("action '{action_id}' does not exist in entry '{entry_id}'")]
    ActionNotFound { entry_id: String, action_id: String },
}

impl LaunchError {
    /// Call this BEFORE spawning. A missing cwd and a missing program are both
    /// ENOENT, so after spawn you can't tell them apart.
    pub fn check_cwd(dir: &Path) -> Result<(), Self> {
        if !dir.exists() {
            return Err(Self::WorkingDirMissing {
                path: dir.to_path_buf(),
            });
        }
        if !dir.is_dir() {
            return Err(Self::WorkingDirNotADir {
                path: dir.to_path_buf(),
            });
        }
        Ok(())
    }

    /// Turn the io::Error from `Command::spawn()` into the right variant.
    /// `program` is what you actually tried to run: the terminal if
    /// `via_terminal`, otherwise the app binary.
    pub fn from_spawn(e: io::Error, program: &str, via_terminal: bool) -> Self {
        let program = program.to_string();
        match (e.raw_os_error(), e.kind()) {
            (_, io::ErrorKind::InvalidInput) => Self::InvalidArgument(e),
            (Some(libc::ENOENT), _) if via_terminal => Self::TerminalNotFound {
                terminal: program,
                source: e,
            },
            (Some(libc::ENOENT), _) => Self::ProgramNotFound { program, source: e },
            (Some(libc::EACCES), _) => Self::PermissionDenied { program, source: e },
            (Some(libc::ENOEXEC), _) => Self::ExecFormat { program, source: e },
            (Some(libc::E2BIG), _) => Self::ArgumentListTooLong { program, source: e },
            (Some(libc::ETXTBSY), _) => Self::ExecutableBusy { program, source: e },
            (Some(libc::EMFILE | libc::ENFILE | libc::EAGAIN | libc::ENOMEM), _) => {
                Self::ResourceLimit { program, source: e }
            }
            _ => Self::Other { program, source: e },
        }
    }
}
