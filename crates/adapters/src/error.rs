//! Adapter parsing errors shared by every protocol.

/// Parsing failure: the payload is malformed (`Invalid`) or uses a shape the
/// adapter cannot represent (`Unsupported`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    Invalid(String),
    Unsupported(String),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(problem) => write!(f, "invalid payload: {problem}"),
            Self::Unsupported(problem) => write!(f, "unsupported payload: {problem}"),
        }
    }
}

impl std::error::Error for AdapterError {}

pub(crate) fn invalid(problem: impl Into<String>) -> AdapterError {
    AdapterError::Invalid(problem.into())
}

pub(crate) fn unsupported(problem: impl Into<String>) -> AdapterError {
    AdapterError::Unsupported(problem.into())
}
