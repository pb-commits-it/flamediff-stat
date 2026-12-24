//! Error type shared by parsers, statistics and rendering.

use std::fmt;

/// Every failure the library reports. The CLI maps all of them to exit code 2.
#[derive(Debug)]
pub enum Error {
    /// Reading an input failed.
    Io {
        /// Input name as given by the caller.
        source_name: String,
        /// Underlying error.
        error: std::io::Error,
    },
    /// The input is not a well-formed profile of the expected format.
    Parse {
        /// Input name as given by the caller.
        source_name: String,
        /// 1-based line number for text formats.
        line: Option<u64>,
        /// What is wrong.
        msg: String,
    },
    /// A configured resource limit was exceeded.
    Limit {
        /// Input name, or `"compare"` for limits on the analysis.
        source_name: String,
        /// Which limit.
        what: &'static str,
        /// The configured value.
        limit: u64,
    },
    /// Inputs are individually valid but cannot be compared (mixed units, duplicates, too few runs).
    Input(String),
}

impl Error {
    pub(crate) fn parse(source_name: &str, line: Option<u64>, msg: impl Into<String>) -> Self {
        Error::Parse {
            source_name: source_name.to_string(),
            line,
            msg: msg.into(),
        }
    }

    pub(crate) fn limit(source_name: &str, what: &'static str, limit: u64) -> Self {
        Error::Limit {
            source_name: source_name.to_string(),
            what,
            limit,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { source_name, error } => write!(f, "{source_name}: {error}"),
            Error::Parse {
                source_name,
                line: Some(line),
                msg,
            } => write!(f, "{source_name}: line {line}: {msg}"),
            Error::Parse {
                source_name,
                line: None,
                msg,
            } => write!(f, "{source_name}: {msg}"),
            Error::Limit {
                source_name,
                what,
                limit,
            } => write!(
                f,
                "{source_name}: limit exceeded: {what} (limit {limit}; raise it with the matching --max-* option)"
            ),
            Error::Input(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}
