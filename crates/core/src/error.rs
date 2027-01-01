use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("driver error: {0}")]
    Driver(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("not implemented")]
    NotImplemented,
}

pub type CoreResult<T> = Result<T, CoreError>;
