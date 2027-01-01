/// A one-based line and column in the input source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Position {
    /// One-based physical source line.
    pub line: usize,
    /// One-based character column within the line.
    pub column: usize,
}
