use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("driver error: {0}")]
    Driver(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("storage error: {0}")]
    Storage(#[from] rusqlite::Error),
    #[error("sign-in required")]
    AuthRequired,
    #[error("upload limit reached: {0}")]
    UploadLimit(String),
    #[error("transient: {0}")]
    Transient(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("not implemented")]
    NotImplemented,
}

pub type CoreResult<T> = Result<T, CoreError>;
