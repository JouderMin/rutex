//! The horizontal and vertical box model built from TeX scaled points.
//!
//! Fixed-point dimensions and glue live in `rutex-macros` and are re-exported
//! here so layout code can continue to use the box module as its value layer.

use crate::fonts::FontId;
pub use rutex_core::{LeaderKind, Whatsit};
pub use rutex_macros::{Glue, GlueOrder, OrderedGlue, SP_PER_POINT, Scaled};

/// Penalty value that always forces a line break.
pub const FORCED_BREAK_PENALTY: i32 = -10_000;
/// Penalty value that forbids a line break.
pub const INFINITE_PENALTY: i32 = 10_000;

/// A shaped character with its font code and TFM metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph {
    /// Character code in the selected font's encoding.
    pub code: u8,
    /// Loaded font face used to render the glyph.
    pub font: FontId,
    /// Requested font size.
    pub size: Scaled,
    /// Horizontal advance width.
    pub width: Scaled,
    /// Extent above the baseline.
    pub height: Scaled,
    /// Extent below the baseline.
    pub depth: Scaled,
    /// Extra spacing recommended after this glyph.
    pub italic_correction: Scaled,
    /// Vertical baseline displacement; positive values raise the glyph.
    pub shift: Scaled,
}

/// Content that differs depending on whether the engine breaks at this point.
///
/// TeX uses discretionary nodes for hyphenation and other conditional
/// material. Text in pre_break appears at the end of a line ending here,
/// text in post_break appears at the start of the next line, and no_break
/// appears when the line does not break here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discretionary {
    /// Items inserted before a line break at this node.
    pub pre_break: Vec<HItem>,
    /// Items inserted after a line break at this node.
    pub post_break: Vec<HItem>,
    /// Items emitted when no break occurs at this node.
    pub no_break: Vec<HItem>,
}

/// An item in a horizontal list.
#[derive(Debug, PartialEq, Eq)]
pub enum HItem {
    /// A visible character.
    Glyph(Glyph),
    /// Adjustable spacing between horizontal items.
    Glue(Glue),
    /// Adjustable spacing carrying explicit infinite-glue orders.
    OrderedGlue(OrderedGlue),
    /// Line-breaking cost; values at or below FORCED_BREAK_PENALTY force a break.
    Penalty(i32),
    /// Rigid spacing that does not provide a line-break opportunity.
    Kern(Scaled),
    /// A filled horizontal rule such as a fraction bar or radical.
    Rule {
        /// Width of the rule.
        width: Scaled,
        /// Extent above the baseline.
        height: Scaled,
        /// Extent below the baseline.
        depth: Scaled,
    },
    /// Conditional material used by explicit hyphenation and discretionary breaks.
    Discretionary(Box<Discretionary>),
    /// A nested horizontal box positioned relative to the current cursor.
    Box {
        /// Nested content; its baseline is shifted by `shift` from the parent.
        boxed: Box<HBox>,
        /// Horizontal offset from the current cursor without moving the cursor.
        x_offset: Scaled,
        /// Vertical baseline displacement; positive values raise the box.
        shift: Scaled,
        /// Distance added to the parent cursor after drawing the box.
        advance: Scaled,
    },
    /// A nested vertical box positioned relative to the current cursor.
    VBox {
        /// Nested vertical material.
        boxed: Box<VBox>,
        /// Horizontal offset from the current cursor without moving the cursor.
        x_offset: Scaled,
        /// Vertical baseline displacement; positive values raise the box.
        shift: Scaled,
        /// Distance added to the parent cursor after drawing the box.
        advance: Scaled,
    },
    /// A repeating box or rule filling an adjustable glue segment.
    Leader {
        /// Adjustable width filled by repeated copies.
        glue: OrderedGlue,
        /// Alignment of full copies within the available width.
        kind: LeaderKind,
        /// One copy of the repeated material.
        boxed: Box<HItem>,
    },
    /// Vertical material attached to the current paragraph line by `\vadjust`.
    Adjustment(Box<VBox>),
    /// Non-printing output material carried in horizontal lists.
    Whatsit(Box<Whatsit>),
}

impl Clone for HItem {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Glyph(glyph) => Self::Glyph(*glyph),
            Self::Glue(glue) => Self::Glue(*glue),
            Self::OrderedGlue(glue) => Self::OrderedGlue(*glue),
            Self::Penalty(penalty) => Self::Penalty(*penalty),
            Self::Kern(width) => Self::Kern(*width),
            Self::Rule { .. }
            | Self::Discretionary(_)
            | Self::Box { .. }
            | Self::VBox { .. }
            | Self::Leader { .. }
            | Self::Adjustment(_)
            | Self::Whatsit(_) => self.clone_complex(),
        }
    }
}

impl HItem {
    #[inline(never)]
    fn clone_complex(&self) -> Self {
        match self {
            Self::Rule {
                width,
                height,
                depth,
            } => Self::Rule {
                width: *width,
                height: *height,
                depth: *depth,
            },
            Self::Discretionary(discretionary) => Self::Discretionary(discretionary.clone()),
            Self::Box {
                boxed,
                x_offset,
                shift,
                advance,
            } => Self::Box {
                boxed: boxed.clone(),
                x_offset: *x_offset,
                shift: *shift,
                advance: *advance,
            },
            Self::VBox {
                boxed,
                x_offset,
                shift,
                advance,
            } => Self::VBox {
                boxed: boxed.clone(),
                x_offset: *x_offset,
                shift: *shift,
                advance: *advance,
            },
            Self::Leader { glue, kind, boxed } => Self::Leader {
                glue: *glue,
                kind: *kind,
                boxed: boxed.clone(),
            },
            Self::Adjustment(boxed) => Self::Adjustment(boxed.clone()),
            Self::Whatsit(whatsit) => Self::Whatsit(whatsit.clone()),
            Self::Glyph(_)
            | Self::Glue(_)
            | Self::OrderedGlue(_)
            | Self::Penalty(_)
            | Self::Kern(_) => {
                unreachable!("simple horizontal items clone inline")
            }
        }
    }
    /// Returns the item's natural horizontal width, or zero for a penalty.
    pub fn width(&self) -> Scaled {
        match self {
            Self::Glyph(glyph) => glyph.width,
            Self::Glue(glue) => glue.width,
            Self::OrderedGlue(glue) => glue.width,
            Self::Leader { glue, .. } => glue.width,
            Self::Penalty(_) => Scaled::ZERO,
            Self::Kern(width) => *width,
            Self::Rule { width, .. } => *width,
            Self::Discretionary(discretionary) => {
                discretionary.no_break.iter().map(Self::width).sum()
            }
            Self::Box { advance, .. } => *advance,
            Self::VBox { advance, .. } => *advance,
            Self::Adjustment(_) => Scaled::ZERO,
            Self::Whatsit(_) => Scaled::ZERO,
        }
    }
}

/// A horizontal list with its natural dimensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HBox {
    /// Sum of glyph and glue widths in the box.
    pub width: Scaled,
    /// Extent above the baseline.
    pub height: Scaled,
    /// Extent below the baseline.
    pub depth: Scaled,
    /// Glyphs, glue, and penalties from left to right.
    pub items: Vec<HItem>,
}

impl HBox {
    /// Builds a horizontal box and derives its dimensions from its items.
    ///
    /// Height and depth are the largest glyph metrics in the box.
    pub fn from_items(items: Vec<HItem>) -> Self {
        let mut width = Scaled::ZERO;
        let mut height = Scaled::ZERO;
        let mut depth = Scaled::ZERO;
        for item in &items {
            accumulate_item_metrics(item, &mut width, &mut height, &mut depth);
        }
        Self {
            width,
            height,
            depth,
            items,
        }
    }
}

#[inline]
pub(crate) fn accumulate_item_metrics(
    item: &HItem,
    width: &mut Scaled,
    height: &mut Scaled,
    depth: &mut Scaled,
) {
    match item {
        HItem::Glyph(glyph) => {
            *width += glyph.width;
            *height = (*height).max(glyph.height + glyph.shift);
            *depth = (*depth).max(glyph.depth - glyph.shift);
        }
        HItem::Glue(glue) => *width += glue.width,
        HItem::OrderedGlue(glue) => *width += glue.width,
        HItem::Penalty(_) => {}
        HItem::Kern(kern) => *width += *kern,
        HItem::Rule {
            width: rule_width,
            height: rule_height,
            depth: rule_depth,
        } => {
            *width += *rule_width;
            *height = (*height).max(*rule_height);
            *depth = (*depth).max(*rule_depth);
        }
        HItem::Discretionary(discretionary) => {
            for item in &discretionary.no_break {
                accumulate_item_metrics(item, width, height, depth);
            }
        }
        HItem::Box {
            boxed,
            shift,
            advance,
            ..
        } => {
            *width += *advance;
            *height = (*height).max(boxed.height + *shift);
            *depth = (*depth).max(boxed.depth - *shift);
        }
        HItem::VBox {
            boxed,
            shift,
            advance,
            ..
        } => {
            *width += *advance;
            *height = (*height).max(boxed.height + *shift);
            *depth = (*depth).max(boxed.depth - *shift);
        }
        HItem::Leader { glue, boxed, .. } => {
            *width += glue.width;
            let mut pattern_width = Scaled::ZERO;
            accumulate_item_metrics(boxed, &mut pattern_width, height, depth);
        }
        HItem::Adjustment(_) => {}
        HItem::Whatsit(_) => {}
    }
}

/// An item in a vertical list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VItem {
    /// A typeset horizontal box.
    HBox(HBox),
    /// A nested vertical box.
    VBox(VBox),
    /// Space between consecutive horizontal boxes.
    Glue(Glue),
    /// Space with explicit infinite-glue orders.
    OrderedGlue(OrderedGlue),
    /// Page-breaking cost retained between vertical items.
    Penalty(i32),
    /// Rigid vertical spacing.
    Kern(Scaled),
    /// A horizontal rule in a vertical list.
    Rule {
        /// Width of the rule.
        width: Scaled,
        /// Extent above the rule's reference point.
        height: Scaled,
        /// Extent below the rule's reference point.
        depth: Scaled,
    },
    /// A box displaced horizontally or vertically within a vertical list.
    Positioned {
        /// Underlying horizontal or vertical box.
        boxed: Box<VItem>,
        /// Horizontal displacement, positive to the right.
        x_offset: Scaled,
        /// Vertical displacement, positive upward.
        shift: Scaled,
    },
    /// A repeating vertical pattern controlled by adjustable glue.
    Leader {
        /// Adjustable height filled by repeated copies.
        glue: OrderedGlue,
        /// Alignment of full copies within the available height.
        kind: LeaderKind,
        /// One copy of the repeated material.
        boxed: Box<VItem>,
    },
    /// A page mark retained inside a vertical list.
    Mark {
        /// Mark class.
        class: u16,
        /// Encoded mark tokens.
        value: String,
    },
    /// Non-printing output material carried in vertical lists.
    Whatsit(Box<Whatsit>),
}

impl HItem {
    pub(crate) fn from_ordered_glue(glue: OrderedGlue) -> Self {
        if glue.stretch_order == GlueOrder::Normal && glue.shrink_order == GlueOrder::Normal {
            Self::Glue(glue.to_glue())
        } else {
            Self::OrderedGlue(glue)
        }
    }

    pub(crate) fn glue(&self) -> Option<OrderedGlue> {
        match self {
            Self::Glue(glue) => Some(OrderedGlue::from_glue(*glue)),
            Self::OrderedGlue(glue) => Some(*glue),
            Self::Leader { glue, .. } => Some(*glue),
            _ => None,
        }
    }
}

impl VItem {
    pub(crate) fn from_ordered_glue(glue: OrderedGlue) -> Self {
        if glue.stretch_order == GlueOrder::Normal && glue.shrink_order == GlueOrder::Normal {
            Self::Glue(glue.to_glue())
        } else {
            Self::OrderedGlue(glue)
        }
    }

    pub(crate) fn glue(&self) -> Option<OrderedGlue> {
        match self {
            Self::Glue(glue) => Some(OrderedGlue::from_glue(*glue)),
            Self::OrderedGlue(glue) => Some(*glue),
            Self::Leader { glue, .. } => Some(*glue),
            _ => None,
        }
    }
}

/// A vertical list of horizontal boxes and spacing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VBox {
    /// Width available to child horizontal boxes.
    pub width: Scaled,
    /// Extent above the final baseline.
    pub height: Scaled,
    /// Extent below the final baseline.
    pub depth: Scaled,
    /// Content from top to bottom.
    pub items: Vec<VItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_box_derives_width_and_font_metrics() {
        let size = Scaled::whole_points(10);
        let boxed = HBox::from_items(vec![
            HItem::Glyph(Glyph {
                code: b'A',
                font: FontId::new(0),
                size,
                width: Scaled::from_sp(1000),
                height: Scaled::from_font_units(718, size),
                depth: Scaled::from_font_units(207, size),
                italic_correction: Scaled::ZERO,
                shift: Scaled::ZERO,
            }),
            HItem::Glue(Glue::fixed(Scaled::from_sp(200))),
        ]);

        assert_eq!(boxed.width, Scaled::from_sp(1200));
        assert_eq!(boxed.height, Scaled::from_font_units(718, size));
        assert_eq!(boxed.depth, Scaled::from_font_units(207, size));
    }

    #[test]
    fn positioned_box_combines_advance_and_shifted_metrics() {
        let nested = HBox {
            width: Scaled::from_sp(300),
            height: Scaled::from_sp(400),
            depth: Scaled::from_sp(100),
            items: Vec::new(),
        };
        let outer = HBox::from_items(vec![HItem::Box {
            boxed: Box::new(nested),
            x_offset: Scaled::from_sp(50),
            shift: Scaled::from_sp(200),
            advance: Scaled::from_sp(250),
        }]);

        assert_eq!(outer.width, Scaled::from_sp(250));
        assert_eq!(outer.height, Scaled::from_sp(600));
        assert_eq!(outer.depth, Scaled::ZERO);
    }

    #[test]
    fn horizontal_items_stay_compact() {
        assert!(std::mem::size_of::<HItem>() <= 64);
    }
}
