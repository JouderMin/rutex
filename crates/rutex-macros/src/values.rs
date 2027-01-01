//! Source-controlled layout parameters.

use rutex_math::MathSpacing;

pub use rutex_core::{Glue, GlueOrder, OrderedGlue, SP_PER_POINT, Scaled};

/// Mutable layout parameters controlled by source-level assignments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutSettings {
    /// Target width of a paragraph line.
    pub hsize: Scaled,
    /// Empty space inserted before the first line of each paragraph.
    pub par_indent: Scaled,
    /// Baseline-to-baseline distance within a paragraph.
    pub baseline_skip: Scaled,
    /// Extra space between consecutive paragraphs.
    pub par_skip: Scaled,
    /// Stretchable component of the paragraph gap.
    pub par_skip_stretch: Scaled,
    /// Shrinkable component of the paragraph gap.
    pub par_skip_shrink: Scaled,
    /// Maximum vertical extent of page contents.
    pub vsize: Scaled,
    /// Base term added to badness when calculating line demerits.
    pub line_penalty: i64,
    /// Demerit penalty for breaking at a discretionary hyphenation node.
    pub hyphen_penalty: i32,
    /// Demerit penalty for a break after an explicit hyphen character.
    pub ex_hyphen_penalty: i32,
    /// Badness threshold for the first, non-hyphenating pass.
    pub pretolerance: i64,
    /// Badness threshold for the second pass.
    pub tolerance: i64,
    /// Extra stretch used by the emergency pass.
    pub emergency_stretch: Scaled,
    /// Penalty for non-adjacent line fitness classes.
    pub adjacent_demerits: i64,
    /// Penalty for consecutive hyphenated lines.
    pub double_hyphen_demerits: i64,
    /// Penalty when the penultimate line is hyphenated.
    pub final_hyphen_demerits: i64,
    /// Minimum letters before a dictionary-generated hyphen.
    pub left_hyphen_min: i32,
    /// Minimum letters after a dictionary-generated hyphen.
    pub right_hyphen_min: i32,
    /// Requested line-count change for the next paragraph.
    pub looseness: i32,
    /// Math-unit spacing controlled by `\thinmuskip`, `\medmuskip`, and `\thickmuskip`.
    pub math_spacing: MathSpacing,
    /// Optional explicit width of a displayed formula; `None` follows `\hsize`.
    pub display_width: Option<Scaled>,
    /// Optional left indentation applied to displayed formulas.
    pub display_indent: Option<Scaled>,
    /// Vertical glue above a long displayed formula.
    pub above_display_skip: Glue,
    /// Vertical glue above a short displayed formula.
    pub above_display_short_skip: Glue,
    /// Vertical glue below a long displayed formula.
    pub below_display_skip: Glue,
    /// Vertical glue below a short displayed formula.
    pub below_display_short_skip: Glue,
    /// Penalty placed before a displayed formula.
    pub pre_display_penalty: i32,
    /// Penalty placed after a displayed formula.
    pub post_display_penalty: i32,
    /// Penalty used against a display separated from the preceding paragraph.
    pub display_widow_penalty: i32,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            hsize: Scaled::ZERO,
            par_indent: Scaled::ZERO,
            baseline_skip: Scaled::ZERO,
            par_skip: Scaled::ZERO,
            par_skip_stretch: Scaled::ZERO,
            par_skip_shrink: Scaled::ZERO,
            vsize: Scaled::ZERO,
            line_penalty: 0,
            hyphen_penalty: 0,
            ex_hyphen_penalty: 0,
            pretolerance: 0,
            tolerance: 10_000,
            emergency_stretch: Scaled::ZERO,
            adjacent_demerits: 0,
            double_hyphen_demerits: 0,
            final_hyphen_demerits: 0,
            left_hyphen_min: 0,
            right_hyphen_min: 0,
            looseness: 0,
            math_spacing: MathSpacing::default(),
            display_width: None,
            display_indent: None,
            above_display_skip: Glue::new(Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
            above_display_short_skip: Glue::new(Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
            below_display_skip: Glue::new(Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
            below_display_short_skip: Glue::new(Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
            pre_display_penalty: 0,
            post_display_penalty: 0,
            display_widow_penalty: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_widths_are_rounded_to_scaled_points() {
        let size = Scaled::whole_points(11);

        assert_eq!(Scaled::from_font_units(278, size).raw(), 200_409);
        assert_eq!(Scaled::from_font_units(556, size).raw(), 400_818);
    }

    #[test]
    fn converts_scaled_points_to_typographic_points() {
        assert_eq!(Scaled::whole_points(10).to_points(), 10.0);
        assert!((Scaled::from_sp(4_736_287).to_points() - 72.27).abs() < 0.001);
    }

    #[test]
    fn glue_adjustment_uses_stretch_and_shrink() {
        let glue = Glue::new(
            Scaled::from_sp(100),
            Scaled::from_sp(20),
            Scaled::from_sp(40),
        );

        assert_eq!(glue.adjusted(0.5).width, Scaled::from_sp(110));
        assert_eq!(glue.adjusted(-0.5).width, Scaled::from_sp(80));
    }

    #[test]
    fn layout_settings_have_tex82_initial_values() {
        let settings = LayoutSettings::default();

        assert_eq!(settings.hsize, Scaled::ZERO);
        assert_eq!(settings.par_indent, Scaled::ZERO);
        assert_eq!(settings.baseline_skip, Scaled::ZERO);
        assert_eq!(settings.vsize, Scaled::ZERO);
        assert_eq!(settings.pretolerance, 0);
        assert_eq!(settings.tolerance, 10_000);
    }
}
