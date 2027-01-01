use crate::Position;

/// Severity of a diagnostic emitted by an engine stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticLevel {
    /// User-visible message such as `\message`.
    Message,
    /// Entry written only to the engine transcript.
    Log,
    /// Non-fatal warning.
    Warning,
    /// Error diagnostic.
    Error,
}

/// One diagnostic with its source position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity of the diagnostic.
    pub level: DiagnosticLevel,
    /// Source position where the diagnostic originated.
    pub position: Position,
    /// Human-readable text.
    pub message: String,
}

/// Collects diagnostics without writing them to a terminal or log file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagnosticSink {
    entries: Vec<Diagnostic>,
}

impl DiagnosticSink {
    /// Creates an empty diagnostic sink.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Appends one diagnostic.
    pub fn push(&mut self, level: DiagnosticLevel, position: Position, message: impl Into<String>) {
        self.entries.push(Diagnostic {
            level,
            position,
            message: message.into(),
        });
    }

    /// Records a user message.
    pub fn message(&mut self, position: Position, message: impl Into<String>) {
        self.push(DiagnosticLevel::Message, position, message);
    }

    /// Records a transcript-only log entry.
    pub fn log(&mut self, position: Position, message: impl Into<String>) {
        self.push(DiagnosticLevel::Log, position, message);
    }

    /// Records a warning.
    pub fn warning(&mut self, position: Position, message: impl Into<String>) {
        self.push(DiagnosticLevel::Warning, position, message);
    }

    /// Records an error.
    pub fn error(&mut self, position: Position, message: impl Into<String>) {
        self.push(DiagnosticLevel::Error, position, message);
    }

    /// Returns collected diagnostics in emission order.
    pub fn entries(&self) -> &[Diagnostic] {
        &self.entries
    }

    /// Returns the number of diagnostics collected.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns whether no diagnostics were collected.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Consumes the sink and returns its diagnostics.
    pub fn into_entries(self) -> Vec<Diagnostic> {
        self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_diagnostic_order_and_levels() {
        let position = Position { line: 3, column: 7 };
        let mut sink = DiagnosticSink::new();
        sink.message(position, "hello");
        sink.warning(position, "watch");
        sink.error(position, "broken");

        assert_eq!(sink.len(), 3);
        assert_eq!(sink.entries()[0].level, DiagnosticLevel::Message);
        assert_eq!(sink.entries()[2].message, "broken");
    }
}
