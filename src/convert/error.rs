use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConversionError {
    #[error("JSON: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("{0}")]
    Unsupported(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
}

impl ConversionError {
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::Unsupported(msg.into())
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidRequest(msg.into())
    }
}
