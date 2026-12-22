/// Why a command stopped, and the exit code it leaves.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// Something went wrong. Exit 1.
    Message(String),
    /// The arguments don't make a command. Exit 2.
    Usage(String),
    /// There is no usable sign-in. Exit 3.
    SignedOut(String),
    /// The server has no such tool, as one older than this command has not. Exit 1.
    UnknownTool(String),
}

impl Failure {
    pub fn message(error: impl std::fmt::Display) -> Self {
        Self::Message(error.to_string())
    }

    pub const fn code(&self) -> i32 {
        match self {
            Self::Message(_) | Self::UnknownTool(_) => 1,
            Self::Usage(_) => 2,
            Self::SignedOut(_) => 3,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Message(text)
            | Self::Usage(text)
            | Self::SignedOut(text)
            | Self::UnknownTool(text) => text,
        }
    }
}
