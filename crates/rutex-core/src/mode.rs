/// A TeX execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Outer vertical mode.
    Vertical,
    /// Vertical mode inside a box.
    InternalVertical,
    /// Outer horizontal mode.
    Horizontal,
    /// Horizontal mode inside an `\hbox`.
    RestrictedHorizontal,
    /// Math mode, with display math distinguished for `\ifinner`.
    Math {
        /// Whether the current formula is display math.
        display: bool,
    },
}

impl Mode {
    /// Returns whether TeX's `\ifinner` is true in this mode.
    pub const fn is_inner(self) -> bool {
        matches!(
            self,
            Self::InternalVertical | Self::RestrictedHorizontal | Self::Math { display: false }
        )
    }

    /// Returns whether this is horizontal or restricted horizontal mode.
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Horizontal | Self::RestrictedHorizontal)
    }

    /// Returns whether this is vertical or internal vertical mode.
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Vertical | Self::InternalVertical)
    }

    /// Returns whether this is math mode.
    pub const fn is_math(self) -> bool {
        matches!(self, Self::Math { .. })
    }
}

/// The current mode stack, with the outermost mode at the bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeStack {
    modes: Vec<Mode>,
}

impl Default for ModeStack {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeStack {
    /// Creates an outer vertical mode stack.
    pub fn new() -> Self {
        Self {
            modes: vec![Mode::Vertical],
        }
    }

    /// Returns the current top mode.
    pub fn top(&self) -> Mode {
        *self
            .modes
            .last()
            .expect("the outermost mode is never removed")
    }

    /// Returns the outermost mode.
    pub fn outermost(&self) -> Mode {
        self.modes[0]
    }

    /// Returns the number of active modes, including the outermost mode.
    pub fn depth(&self) -> usize {
        self.modes.len()
    }

    /// Reports whether `\ifinner` is true in the current mode.
    pub fn is_inner(&self) -> bool {
        self.top().is_inner()
    }

    /// Replaces the current mode without changing stack depth.
    pub fn set_current(&mut self, mode: Mode) {
        *self
            .modes
            .last_mut()
            .expect("the outermost mode is never removed") = mode;
    }

    /// Pushes an inner mode, such as math or a box mode.
    pub fn push(&mut self, mode: Mode) {
        self.modes.push(mode);
    }

    /// Pops an inner mode, returning to the enclosing mode.
    pub fn pop(&mut self) -> Option<Mode> {
        (self.modes.len() > 1).then(|| self.modes.pop().expect("depth checked above"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_outer_inner_and_display_math_modes() {
        let mut modes = ModeStack::new();
        assert_eq!(modes.top(), Mode::Vertical);
        assert!(!modes.is_inner());

        modes.push(Mode::Math { display: false });
        assert!(modes.top().is_math());
        assert!(modes.is_inner());
        assert_eq!(modes.pop(), Some(Mode::Math { display: false }));

        modes.set_current(Mode::Vertical);
        modes.push(Mode::Math { display: true });
        assert!(!modes.is_inner());
        assert_eq!(modes.pop(), Some(Mode::Math { display: true }));
        assert_eq!(modes.top(), Mode::Vertical);

        modes.push(Mode::RestrictedHorizontal);
        assert!(modes.top().is_horizontal());
        assert!(modes.is_inner());
        assert_eq!(modes.pop(), Some(Mode::RestrictedHorizontal));
        assert_eq!(modes.pop(), None);
    }
}
