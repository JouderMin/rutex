//! TeX tokenization, macro expansion, and source-level state.
//!
//! This crate owns the front end that can be reused without the typesetting
//! pipeline: tokens, group-scoped bindings, registers, conditionals, and
//! semantic expansion events. It has no dependency on layout, fonts, or PDF
//! serialization, so tools such as a TeX language server can consume it
//! directly.
//!
//! ```
//! use rutex_macros::{Event, expand_source};
//!
//! let events = expand_source(r"\catcode`\{=1\catcode`\}=2\def\greet{Hello}\greet").unwrap();
//! assert!(events.contains(&Event::Character('H')));
//! ```

#![warn(missing_docs)]

mod error;
pub mod expand;
pub mod hyphenation;
pub mod lexer;
mod values;

pub use error::{Error, Position, Result};
pub use expand::{
    AlignmentAxis, AlignmentCell, AlignmentEntry, AlignmentEvent, BoxCapture, BoxDimensionField,
    BoxEvent, BoxSize, EquationNumber, EquationSide, Event, ExpansionSession, FontEvent,
    FontMetricProvider, FontSpec, GlueEvent, HyphenCharEvent, HyphenationExceptionEvent,
    HyphenationPatternsEvent, InsertSpec, KernAxis, LayoutQueryProvider, MathEvent, MathFontStyle,
    MathFontTable, RemovedNodeKind, RuleEvent, SkewCharEvent, expand_into, expand_source,
    expand_source_in_dir, expand_source_in_dir_into, expand_source_in_dir_with_session,
    expand_source_in_dir_with_session_and_metrics, expand_source_in_dir_with_session_and_providers,
    expand_source_into,
};
pub use lexer::{Token, TokenKind, decode_tokens, encode_tokens, tokenize};
pub use rutex_core::{Diagnostic, DiagnosticLevel, DiagnosticSink, Mode, ModeStack, Whatsit};
pub use rutex_math::{MathSpacing, Mu, MuGlue, MuSkipKind};
pub use values::{Glue, GlueOrder, LayoutSettings, OrderedGlue, SP_PER_POINT, Scaled};
