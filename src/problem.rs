//! Why ServeMate could not answer a request, in words a client can act
//! on. Every part of the server reports its failures this way.

use serde::Serialize;

/// Why a request could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// The request itself is wrong.
    BadRequest,
    UnknownProvider,
    /// No speech model has that id.
    UnknownModel,
    /// The provider's program is not on this computer.
    NotInstalled,
    NotSignedIn,
    /// The account's plan has no usage left for now.
    UsageLimit,
    /// The provider did not answer in time.
    Timeout,
    /// The provider failed or refused.
    Upstream,
}

#[derive(Debug, Clone)]
pub struct ServerError {
    pub problem: Problem,
    pub message: String,
}

impl ServerError {
    pub fn new(problem: Problem, message: impl Into<String>) -> Self {
        Self {
            problem,
            message: message.into(),
        }
    }

    pub fn upstream(message: impl std::fmt::Display) -> Self {
        Self::new(Problem::Upstream, message.to_string())
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServerError {}

/// A failure of the server's own, such as a file it could not write.
impl From<anyhow::Error> for ServerError {
    fn from(error: anyhow::Error) -> Self {
        Self::upstream(format!("{error:#}"))
    }
}
