//! Error types.
//!
//! The split that matters here is between an error the *agent loop* can hand
//! back to the model and expect it to recover from, and an error that ends the
//! turn. A tool that was called with a bad path is the former: the model reads
//! the message and tries again, which is normal operation, not a failure. A
//! 401 from the API is the latter.
//!
//! [`ToolError`] exists so that distinction is in the type system rather than
//! in a convention someone has to remember.

use std::fmt;

/// An error that ends the current operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint URL is not acceptable. See [`crate::client::endpoint_for`].
    #[error("{0}")]
    Endpoint(String),

    /// No API key is available.
    #[error(
        "no Chutes API key. Set CHUTES_API_KEY, or run `tao auth login` to store \
         one in the keychain"
    )]
    NoApiKey,

    /// The OS keychain did not answer in time.
    ///
    /// On macOS a keychain item's access list names the exact binary that
    /// created it. A rebuilt or reinstalled binary is a different one, so the
    /// system raises an authorisation dialog — and until somebody answers it,
    /// the read simply does not return. Observed: an unanswered dialog froze
    /// the desktop app at startup, because deciding whether to enable the
    /// composer reads the key.
    #[error(
        "the macOS keychain did not respond. There is probably a dialog \
         waiting for your password — look for \"wants to use your confidential \
         information\" and choose Always Allow. To skip the keychain entirely, \
         set CHUTES_API_KEY in your environment."
    )]
    KeychainBlocked,

    /// Transport failure: DNS, TLS, timeout, connection reset.
    #[error("network error talking to Chutes: {0}")]
    Transport(String),

    /// The API returned a non-success status. `body` is truncated.
    #[error("Chutes API returned {status}: {body}")]
    Api { status: u16, body: String },

    /// A response did not match the shape we require.
    #[error("malformed response from Chutes: {0}")]
    Malformed(String),

    /// The session's spend cap was reached. Carries the figures so a frontend
    /// can show them without recomputing.
    #[error("spend cap reached: ${spent:.4} of ${cap:.2}")]
    SpendCap { spent: f64, cap: f64 },

    /// The agent loop hit its iteration ceiling. This is a stop, not a crash:
    /// a loop without a ceiling is a hang.
    #[error("agent loop stopped after {turns} turns without finishing")]
    TurnLimit { turns: u32 },

    /// The frontend asked for the turn to stop. Not a failure: it is the
    /// user's stop button, surfaced as an error because that is how the agent
    /// loop unwinds out of a request it is in the middle of.
    #[error("cancelled")]
    Cancelled,

    /// The caller asked for a model the API does not list.
    #[error("unknown model {0:?}; call models::catalog() to see what is available")]
    UnknownModel(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // reqwest's Display includes the URL, which is fine here (the base URL
        // is not secret) but never the Authorization header, which is what
        // actually matters.
        Error::Transport(e.to_string())
    }
}

/// A tool failed in a way the model is expected to read and recover from.
///
/// This is deliberately a plain string rather than an enum: the only consumer
/// is a language model, the text *is* the interface, and an enum would invite
/// callers to branch on a variant instead of writing a message that helps the
/// model do better next time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ToolError {}

/// Convenience: build a [`ToolError`] with formatting.
#[macro_export]
macro_rules! tool_err {
    ($($arg:tt)*) => { $crate::errors::ToolError::new(format!($($arg)*)) };
}
