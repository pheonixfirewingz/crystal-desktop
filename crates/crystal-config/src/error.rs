//! The error type for loading, validating, and saving the configuration.

use std::{error, fmt, io};

/// Why the configuration could not be read, parsed, validated, or saved.
#[derive(Debug)]
#[non_exhaustive]
pub enum ConfigError {
    /// Reading, writing, or watching the file failed.
    Io(io::Error),
    /// The file is not valid JSON, or serializing failed.
    Json(serde_json::Error),
    /// The JSON is well formed but breaks the schema; the message names the
    /// field and its limits.
    Invalid(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Json(error) => write!(formatter, "{error}"),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
