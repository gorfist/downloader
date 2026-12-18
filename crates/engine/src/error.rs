use shared::{DownloadId, ErrorCode, UserError};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{}", .0.message)]
    User(UserError),
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("no download with id {0}")]
    NoSuchDownload(DownloadId),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

impl EngineError {
    pub fn user(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::User(UserError {
            code,
            message: message.into(),
        })
    }

    pub fn to_user(&self) -> UserError {
        match self {
            Self::User(u) => u.clone(),
            Self::Io(e) => io_user_error(e),
            other => UserError {
                code: ErrorCode::Other,
                message: other.to_string(),
            },
        }
    }
}

pub(crate) fn user_err(code: ErrorCode, message: impl Into<String>) -> UserError {
    UserError {
        code,
        message: message.into(),
    }
}

pub(crate) fn io_user_error(e: &std::io::Error) -> UserError {
    if is_disk_full(e) {
        user_err(ErrorCode::DiskFull, "The disk is full.")
    } else {
        user_err(ErrorCode::Io, format!("File error: {e}"))
    }
}

pub(crate) fn is_disk_full(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(unix)]
    let full: &[i32] = &[28]; // ENOSPC
    #[cfg(windows)]
    let full: &[i32] = &[112, 39]; // ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL
    #[cfg(not(any(unix, windows)))]
    let full: &[i32] = &[];
    e.raw_os_error().is_some_and(|c| full.contains(&c))
}

/// How a transfer ended when it didn't complete.
#[derive(Debug)]
pub(crate) enum TransferError {
    Cancelled,
    Fatal(UserError),
}

impl From<UserError> for TransferError {
    fn from(e: UserError) -> Self {
        Self::Fatal(e)
    }
}
