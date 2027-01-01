//! Queryable compatibility matrix for TeX-family engine primitives.
//!
//! The matrix records named control-word primitives registered by an initial
//! pdfTeX 1.40.29 engine before loading any Plain or LaTeX format. It therefore
//! includes TeX82 core, eTeX, and pdfTeX extension primitives without counting
//! macros supplied by document formats.

#![warn(missing_docs)]

mod matrix;

use std::fmt;

pub use matrix::PRIMITIVES;

/// Engine family that introduced or enabled a primitive in the probed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    /// Original TeX82 primitive.
    TeX82,
    /// Primitive added by eTeX extensions.
    ETex,
    /// Primitive added by pdfTeX extensions.
    PdfTeX,
}

impl fmt::Display for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TeX82 => "TeX82",
            Self::ETex => "eTeX",
            Self::PdfTeX => "pdfTeX",
        })
    }
}

/// Functional area used to group primitives for roadmap and coverage reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Definitions, expansion, token production, and case conversion.
    Expansion,
    /// Conditional evaluation and branches.
    Conditionals,
    /// Registers, arithmetic, assignment, and scoping.
    Registers,
    /// Boxes, rules, glue, kerns, penalties, and node-list operations.
    BoxesAndGlue,
    /// Alignments and alignment templates.
    Alignments,
    /// Paragraph building parameters and operations.
    Paragraphs,
    /// Page building, output routines, and shipping.
    PageOutput,
    /// Mathematical lists and math typography.
    Math,
    /// Font loading, font selection, and font metrics.
    Fonts,
    /// Hyphenation patterns, exceptions, and limits.
    Hyphenation,
    /// Character-code and ligature-code tables.
    CharacterCodes,
    /// File and terminal input/output primitives.
    InputOutput,
    /// Tracing, diagnostics, and display controls.
    Diagnostics,
    /// pdfTeX output and PDF object extensions.
    PdfExtensions,
    /// Bidirectional text direction (e-TeX TeXXeT).
    TextDirection,
    /// Engine state and parameters not specific to another category.
    EngineState,
}

/// Current implementation status of a primitive in `rutex`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Coverage {
    /// User-visible syntax and behavior are implemented.
    Supported,
    /// A useful subset is implemented, but documented TeX semantics are missing.
    Partial,
    /// The engine has internal structure or fixed behavior, but no primitive syntax.
    Internal,
    /// Not implemented.
    Missing,
}

/// One entry in the engine primitive compatibility matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primitive {
    /// Control-word name without the leading backslash.
    pub name: &'static str,
    /// Engine family that supplied the primitive.
    pub origin: Origin,
    /// Functional area used for grouping and reporting.
    pub category: Category,
    /// Current `rutex` implementation status.
    pub coverage: Coverage,
    /// Short qualification for partial, internal, or otherwise notable entries.
    pub note: &'static str,
}

impl Primitive {
    /// Creates a matrix entry. Used by the generated matrix and downstream tools.
    pub const fn new(
        name: &'static str,
        origin: Origin,
        category: Category,
        coverage: Coverage,
        note: &'static str,
    ) -> Self {
        Self {
            name,
            origin,
            category,
            coverage,
            note,
        }
    }
}

/// Engine baseline from which the matrix was extracted.
pub const PROBED_ENGINE: &str = "pdfTeX 3.141592653-2.6-1.40.29 (TeX Live 2026), -ini -etex";

/// Counts of primitives by current `rutex` coverage status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoverageSummary {
    /// Total number of primitives in the matrix.
    pub total: usize,
    /// Fully supported primitives.
    pub supported: usize,
    /// Partially supported primitives.
    pub partial: usize,
    /// Internally modeled primitives without user-visible syntax.
    pub internal: usize,
    /// Missing primitives.
    pub missing: usize,
}

impl CoverageSummary {
    /// Returns the count for one coverage status.
    pub const fn count(&self, coverage: Coverage) -> usize {
        match coverage {
            Coverage::Supported => self.supported,
            Coverage::Partial => self.partial,
            Coverage::Internal => self.internal,
            Coverage::Missing => self.missing,
        }
    }
}

/// Looks up one primitive by name, accepting either `name` or `\\name`.
pub fn lookup(name: &str) -> Option<&'static Primitive> {
    let name = name.strip_prefix('\\').unwrap_or(name);
    PRIMITIVES
        .binary_search_by(|primitive| primitive.name.cmp(name))
        .ok()
        .map(|index| &PRIMITIVES[index])
}

/// Iterates over primitives from one engine family.
pub fn by_origin(origin: Origin) -> impl Iterator<Item = &'static Primitive> {
    PRIMITIVES
        .iter()
        .filter(move |primitive| primitive.origin == origin)
}

/// Iterates over primitives with one coverage status.
pub fn by_coverage(coverage: Coverage) -> impl Iterator<Item = &'static Primitive> {
    PRIMITIVES
        .iter()
        .filter(move |primitive| primitive.coverage == coverage)
}

/// Iterates over primitives in one functional category.
pub fn by_category(category: Category) -> impl Iterator<Item = &'static Primitive> {
    PRIMITIVES
        .iter()
        .filter(move |primitive| primitive.category == category)
}

/// Computes the current coverage totals for the complete matrix.
pub fn summary() -> CoverageSummary {
    let mut summary = CoverageSummary::default();
    for primitive in PRIMITIVES {
        summary.total += 1;
        match primitive.coverage {
            Coverage::Supported => summary.supported += 1,
            Coverage::Partial => summary.partial += 1,
            Coverage::Internal => summary.internal += 1,
            Coverage::Missing => summary.missing += 1,
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_is_sorted_unique_and_matches_probed_engine() {
        assert_eq!(PRIMITIVES.len(), 551);
        assert!(
            PRIMITIVES
                .windows(2)
                .all(|pair| pair[0].name < pair[1].name)
        );
        assert!(PRIMITIVES.iter().all(|primitive| {
            primitive
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphabetic())
        }));
        assert_eq!(by_origin(Origin::TeX82).count(), 322);
        assert_eq!(by_origin(Origin::ETex).count(), 70);
        assert_eq!(by_origin(Origin::PdfTeX).count(), 159);
    }

    #[test]
    fn lookups_accept_control_word_notation() {
        assert_eq!(lookup("par").map(|primitive| primitive.name), Some("par"));
        assert_eq!(
            lookup("\\pdfoutput").map(|primitive| primitive.origin),
            Some(Origin::PdfTeX)
        );
        assert!(
            lookup("rm").is_none(),
            "Plain TeX macros are not primitives"
        );
    }

    #[test]
    fn current_engine_coverage_is_explicit() {
        assert_eq!(lookup("hsize").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("def").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("font").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("hbox").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("vcenter").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("lastbox").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("leaders").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("vsplit").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("chardef").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("input").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("parskip").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("hfuzz").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("vfill").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("hfill").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("hskip").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("vskip").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("penalty").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("end").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("output").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("shipout").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("delimiter").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("edef").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("ifdefined").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("csname").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("ifnum").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("count").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("skip").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("the").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("expanded").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("futurelet").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("uppercase").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("long").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("outer").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("protected").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("ifmmode").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("over").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("overline").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("radical").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("mathaccent").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("skewchar").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("mathbin").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mathchar").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mathchardef").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mathchoice").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mathop").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("limits").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("muskip").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mskip").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mkern").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("nonscript").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("thinmuskip").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("mathcode").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("catcode").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("fam").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("textfont").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("left").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("middle").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("right").unwrap().coverage, Coverage::Partial);
        assert_eq!(lookup("eqno").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("leqno").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("showthe").unwrap().coverage, Coverage::Partial);
        assert_eq!(
            lookup("abovedisplayshortskip").unwrap().coverage,
            Coverage::Supported
        );
        assert_eq!(
            lookup("belowdisplayskip").unwrap().coverage,
            Coverage::Supported
        );
        assert_eq!(
            lookup("predisplaypenalty").unwrap().coverage,
            Coverage::Partial
        );
        assert_eq!(lookup("pdfoutput").unwrap().coverage, Coverage::Internal);
        assert_eq!(lookup("halign").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("valign").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("tabskip").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("openin").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("write").unwrap().coverage, Coverage::Supported);
        assert_eq!(lookup("special").unwrap().coverage, Coverage::Supported);
        assert_eq!(
            lookup("overwithdelims").unwrap().coverage,
            Coverage::Supported
        );
        assert_eq!(
            lookup("mathsurround").unwrap().coverage,
            Coverage::Supported
        );
        assert_eq!(lookup("relpenalty").unwrap().coverage, Coverage::Supported);
        let summary = summary();
        assert_eq!(summary.total, 551);
        assert_eq!(summary.supported, 220);
        assert_eq!(summary.partial, 105);
        assert_eq!(summary.internal, 6);
        assert_eq!(summary.missing, 220);
    }
}
