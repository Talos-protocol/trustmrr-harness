use thiserror::Error;

/// Evidence engine errors. Every variant is a caller mistake the message explains.
#[derive(Debug, Error)]
pub enum Error {
    #[error("unknown passage {0}")]
    UnknownPassage(String),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("register: {0}")]
    Register(String),
}

impl Error {
    pub fn invalid(m: impl Into<String>) -> Error {
        Error::Invalid(m.into())
    }
    pub fn register(m: impl Into<String>) -> Error {
        Error::Register(m.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
