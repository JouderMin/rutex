//! Source locations and user-facing diagnostics shared by compiler stages.

pub use rutex_core::Position;

/// A compilation error associated with a source position.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {}, column {}: {}{}", .position.line, .position.column, .message, .help.as_ref().map(|help| format!("\nhelp: {help}")).unwrap_or_default())]
pub struct Error {
    message: String,
    position: Position,
    help: Option<String>,
}

impl Error {
    /// Creates an error with a human-readable message at a source position.
    pub fn at(message: impl Into<String>, position: Position) -> Self {
        Self {
            message: message.into(),
            position,
            help: None,
        }
    }

    /// Attaches optional TeX-style help text to the error.
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Returns the diagnostic message without location formatting.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Returns the one-based source line.
    pub fn line(&self) -> usize {
        self.position.line
    }

    /// Returns the one-based source column.
    pub fn column(&self) -> usize {
        self.position.column
    }

    /// Returns optional TeX-style help text for the error.
    pub fn help(&self) -> Option<&str> {
        self.help.as_deref()
    }
}

/// Result type returned by lexer and expander operations.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_includes_source_position() {
        let error = Error::at("unexpected token", Position { line: 3, column: 7 });

        assert_eq!(error.to_string(), "line 3, column 7: unexpected token");
        assert_eq!(error.line(), 3);
        assert_eq!(error.column(), 7);
        assert_eq!(error.message(), "unexpected token");
    }
}
