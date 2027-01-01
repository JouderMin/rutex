//! Shared execution primitives for rutex.
//!
//! This crate owns dimensions, source positions, execution modes, node lists,
//! and diagnostics without depending on macro expansion, fonts, or an output
//! backend.

#![warn(missing_docs)]

mod diagnostics;
mod dimensions;
mod mode;
mod nodes;
mod position;

pub use diagnostics::{Diagnostic, DiagnosticLevel, DiagnosticSink};
pub use dimensions::{Glue, GlueOrder, OrderedGlue, SP_PER_POINT, Scaled};
pub use mode::{Mode, ModeStack};
pub use nodes::{BoxKind, BoxNode, GlyphNode, LeaderKind, LeaderNode, Node, NodeList, Whatsit};
pub use position::Position;
