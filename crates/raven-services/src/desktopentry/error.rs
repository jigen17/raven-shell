//! Application-launch errors. Full detail including `io::Error`; the
//! serializable wire version lives in `raven_core::error::LaunchFailure`.

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("empty command")]
    EmptyCommand,

    #[error("action `{action_id}` not found in entry `{entry_id}`")]
    ActionNotFound {
        entry_id: String,
        action_id: String,
    },

    #[error("failed to spawn process: {0}")]
    Io(#[from] std::io::Error),
}

impl From<&LaunchError> for raven_core::error::LaunchFailure {
    fn from(e: &LaunchError) -> Self {
        let kind = match e {
            LaunchError::EmptyCommand => raven_core::error::FailureKind::EmptyCommand,
            LaunchError::ActionNotFound { .. } => raven_core::error::FailureKind::ActionNotFound,
            LaunchError::Io(_) => raven_core::error::FailureKind::SpawnFailed,
        };
        Self {
            kind,
            message: e.to_string(),
        }
    }
}
