//! Paragraph construction, font shaping, line breaking, and vertical pagination.
//!
//! Layout converts semantic events into scaled-point boxes. Text runs use TFM
//! metrics and ligature/kern programs from the selected Type 1 font face.

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::sync::Arc;

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use rutex_core::{
    BoxKind, BoxNode, Diagnostic, DiagnosticLevel, GlyphNode, LeaderNode, Mode, Node, NodeList,
    Whatsit,
};
pub use rutex_macros::LayoutSettings;
use rutex_macros::{Error, Position, Result, Token, decode_tokens, encode_tokens};
use rutex_math::{LimitsMode, MathList, MathSpacing, Mu, MuGlue, Style};

use crate::boxes::{
    Discretionary, FORCED_BREAK_PENALTY, Glue, Glyph, HBox, HItem, LeaderKind, OrderedGlue, Scaled,
    VBox, VItem,
};
use crate::expand::{
    AlignmentAxis, AlignmentEntry, AlignmentEvent, BoxCapture, BoxEvent, BoxSize, EquationNumber,
    EquationSide, Event, FontSpec, InsertSpec, MathFontStyle, MathFontTable,
};
use crate::fonts::{FontCatalog, FontFace, FontId, RenderOptions, ShapedItem};
use crate::hyphenation::{HyphenationPatterns, Hyphenator, break_positions_with_dictionary};
use crate::linebreak::{
    LineBreakOptions, LineBreakWorkspace, LineGlue, LineShape, break_paragraph_with_hyphenation,
    try_first_pass_with,
};

/// Width of the 210 mm A4 output page in TeX scaled points.
pub const PAGE_WIDTH: Scaled = Scaled::from_sp(39_158_276);
/// Height of the 297 mm A4 output page in TeX scaled points.
pub const PAGE_HEIGHT: Scaled = Scaled::from_sp(55_380_990);
/// One-inch margin in TeX scaled points.
pub const MARGIN: Scaled = Scaled::from_sp(4_736_287);
// Fixed folio placement is an explicit rutex output feature, independent of
// text parameters supplied by a format.
const FOOTLINE_SKIP: Scaled = Scaled::whole_points(24);
const NO_INTERLINE_DEPTH: Scaled = Scaled::from_sp(-65_536_000);

#[derive(Debug, Clone, Copy)]
struct LayoutParameters {
    top_skip: OrderedGlue,
    split_top_skip: OrderedGlue,
    lineskip: Scaled,
    lineskiplimit: Scaled,
    script_space: Scaled,
    null_delimiter_space: Scaled,
    delimiter_shortfall: Scaled,
    delimiter_factor: i32,
    bin_op_penalty: i32,
    rel_penalty: i32,
    box_max_depth: Scaled,
    split_max_depth: Scaled,
    max_depth: Scaled,
    hfuzz: Scaled,
    vfuzz: Scaled,
    overfull_rule: Scaled,
    hbadness: i32,
    vbadness: i32,
    hoffset: Scaled,
    voffset: Scaled,
    above_display_skip: OrderedGlue,
    above_display_short_skip: OrderedGlue,
    below_display_skip: OrderedGlue,
    below_display_short_skip: OrderedGlue,
}

impl Default for LayoutParameters {
    fn default() -> Self {
        Self {
            top_skip: OrderedGlue::fixed(Scaled::ZERO),
            split_top_skip: OrderedGlue::fixed(Scaled::ZERO),
            lineskip: Scaled::ZERO,
            lineskiplimit: Scaled::ZERO,
            script_space: Scaled::ZERO,
            null_delimiter_space: Scaled::ZERO,
            delimiter_shortfall: Scaled::ZERO,
            delimiter_factor: 0,
            bin_op_penalty: 0,
            rel_penalty: 0,
            box_max_depth: Scaled::from_sp(i64::from(i32::MAX)),
            split_max_depth: Scaled::from_sp(i64::from(i32::MAX)),
            max_depth: Scaled::from_sp(i64::from(i32::MAX)),
            hfuzz: Scaled::ZERO,
            vfuzz: Scaled::ZERO,
            overfull_rule: Scaled::ZERO,
            hbadness: 0,
            vbadness: 0,
            hoffset: Scaled::ZERO,
            voffset: Scaled::ZERO,
            above_display_skip: OrderedGlue::fixed(Scaled::ZERO),
            above_display_short_skip: OrderedGlue::fixed(Scaled::ZERO),
            below_display_skip: OrderedGlue::fixed(Scaled::ZERO),
            below_display_short_skip: OrderedGlue::fixed(Scaled::ZERO),
        }
    }
}

/// One output page and the vertical box positioned inside its margins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Full page width, including margins.
    pub width: Scaled,
    /// Full page height, including margins.
    pub height: Scaled,
    /// Stack of line boxes and vertical glue placed within the margins.
    pub content: VBox,
    /// Centered page number set in the document's final text font, when numbered.
    pub folio: Option<HBox>,
    /// Baseline of `folio`, measured from the bottom edge of the page.
    pub folio_baseline: Scaled,
    /// Horizontal displacement applied when placing the page box.
    pub hoffset: Scaled,
    /// Vertical displacement applied when placing the page box.
    pub voffset: Scaled,
}

/// Paginated output together with every font face embedded in the document.
#[derive(Debug, Clone)]
pub struct Document {
    /// Pages in reading order.
    pub pages: Vec<Page>,
    /// Font catalog containing only faces referenced by the pages.
    pub fonts: FontCatalog,
    /// Diagnostics emitted while expanding and laying out the source document.
    pub diagnostics: Vec<Diagnostic>,
    /// Transcript assembled from diagnostics, tracing, and `\write` log output.
    pub log: String,
    /// Output magnification factor written to the XDV preamble and postamble.
    pub mag: u32,
}

struct Segment {
    lines: Vec<HBox>,
    gap_after: OrderedGlue,
    baseline_skip: OrderedGlue,
    vsize: Scaled,
    hsize: Scaled,
}

struct DisplayBlock {
    rows: Vec<HBox>,
    row_gaps: Vec<OrderedGlue>,
    formula_shift: Scaled,
    short_extra: Scaled,
    short_without_line: Scaled,
    interrupted: bool,
    above_skip: OrderedGlue,
    above_short_skip: OrderedGlue,
    below_skip: OrderedGlue,
    below_short_skip: OrderedGlue,
    pre_penalty: i32,
    post_penalty: i32,
    baseline_skip: Scaled,
    vsize: Scaled,
}

#[allow(clippy::large_enum_variant)]
enum FlowBlock {
    Paragraph(ParagraphJob),
    Prebroken(FlowSegment),
    Display(DisplayBlock),
    Vertical {
        material: VerticalMaterial,
        vsize: Scaled,
    },
}

enum FlowSegment {
    Paragraph(Segment),
    Display(DisplayBlock),
    Vertical {
        material: VerticalMaterial,
        vsize: Scaled,
    },
}

enum VerticalMaterial {
    Glue(OrderedGlue),
    Penalty(i32),
    Kern(Scaled),
    Rule {
        width: Scaled,
        height: Scaled,
        depth: Scaled,
    },
    Whatsit(Box<Whatsit>),
}

enum LeaderPattern {
    Box(BoxNode),
    Rule {
        width: Scaled,
        height: Scaled,
        depth: Scaled,
    },
}

// Thread-pool startup costs more than line breaking on small documents.
const PARALLEL_PARAGRAPH_THRESHOLD: usize = 16;

struct ParagraphJob {
    content: ParagraphContent,
    target_width: Scaled,
    options: LineBreakOptions,
    gap_after: OrderedGlue,
    baseline_skip: OrderedGlue,
    vsize: Scaled,
    hsize: Scaled,
    paragraph_glues: ParagraphGlues,
    ragged_last: bool,
}

#[derive(Debug, Clone)]
struct ParagraphGlues {
    baseline_skip: OrderedGlue,
    left_skip: OrderedGlue,
    right_skip: OrderedGlue,
    space_skip: OrderedGlue,
    x_space_skip: OrderedGlue,
    par_fill_skip: OrderedGlue,
    hang_indent: Scaled,
    hang_after: i32,
    parshape: Vec<(Scaled, Scaled)>,
}

impl Default for ParagraphGlues {
    fn default() -> Self {
        Self {
            baseline_skip: OrderedGlue::fixed(Scaled::ZERO),
            left_skip: OrderedGlue::fixed(Scaled::ZERO),
            right_skip: OrderedGlue::fixed(Scaled::ZERO),
            space_skip: OrderedGlue::fixed(Scaled::ZERO),
            x_space_skip: OrderedGlue::fixed(Scaled::ZERO),
            par_fill_skip: OrderedGlue::with_orders(
                Scaled::ZERO,
                Scaled::from_sp(65_536),
                crate::boxes::GlueOrder::Fil,
                Scaled::ZERO,
                crate::boxes::GlueOrder::Normal,
            ),
            hang_indent: Scaled::ZERO,
            hang_after: 1,
            parshape: Vec::new(),
        }
    }
}

impl ParagraphJob {
    fn into_segment(
        self,
        fonts: &FontCatalog,
        shapes: &ShapeStore,
        workspace: &mut LineBreakWorkspace,
    ) -> Result<Segment> {
        let normal = finalize_items(
            self.content.materialize_normal(shapes),
            self.options.ex_hyphen_penalty,
        );
        let has_internal_forced_break = normal.iter().take(normal.len().saturating_sub(1)).any(
            |item| matches!(item, HItem::Penalty(penalty) if *penalty <= FORCED_BREAK_PENALTY),
        );
        let line_glue = LineGlue {
            left: self.paragraph_glues.left_skip,
            right: self.paragraph_glues.right_skip,
            parfill: self.paragraph_glues.par_fill_skip,
        };
        let line_shape = LineShape {
            hsize: self.target_width,
            hang_indent: self.paragraph_glues.hang_indent,
            hang_after: self.paragraph_glues.hang_after,
            parshape: &self.paragraph_glues.parshape,
        };
        let lines = if !has_internal_forced_break
            && let Some(lines) = try_first_pass_with(
                &normal,
                self.target_width,
                self.ragged_last,
                self.options,
                line_glue,
                line_shape,
                workspace,
            ) {
            lines
        } else {
            let alternate = finalize_items(
                self.content.materialize_alternate(fonts, shapes)?,
                self.options.ex_hyphen_penalty,
            );
            break_paragraph_with_hyphenation(
                &normal,
                Some(&alternate),
                self.target_width,
                self.options,
                self.ragged_last,
                line_glue,
                line_shape,
                workspace,
            )
        };
        Ok(Segment {
            lines,
            gap_after: self.gap_after,
            baseline_skip: self.baseline_skip,
            vsize: self.vsize,
            hsize: self.hsize,
        })
    }
}

struct ParagraphContent {
    parts: Vec<ParagraphPart>,
    codes: Vec<u8>,
    patterns: Vec<HyphenationPatterns>,
    exceptions: Vec<Arc<HashMap<String, Vec<usize>>>>,
    normal_len: usize,
}

impl ParagraphContent {
    fn materialize_normal(&self, shapes: &ShapeStore) -> Vec<HItem> {
        let mut items = Vec::with_capacity(self.normal_len + 2);
        for part in &self.parts {
            match part {
                ParagraphPart::Fixed(item) => items.push(item.clone()),
                ParagraphPart::Run(run) => {
                    items.extend(shapes.entries[run.shape as usize].iter().cloned());
                }
            }
        }
        items
    }

    fn materialize_alternate(
        &self,
        fonts: &FontCatalog,
        shapes: &ShapeStore,
    ) -> Result<Vec<HItem>> {
        let mut items = Vec::with_capacity(self.normal_len + 16);
        for part in &self.parts {
            let ParagraphPart::Run(run) = part else {
                if let ParagraphPart::Fixed(item) = part {
                    items.push(item.clone());
                }
                continue;
            };
            let codes = &self.codes[run.code_start..run.code_start + run.code_len];
            let mut positions = break_positions_with_dictionary(
                codes,
                run.left_hyphen_min,
                run.right_hyphen_min,
                &self.patterns[run.pattern_index],
                &self.exceptions[run.exception_index],
            );
            if run.manual_word_prefix && codes[0].is_ascii_alphabetic() {
                let first_word_end = codes
                    .iter()
                    .position(|code| !code.is_ascii_alphabetic())
                    .unwrap_or(codes.len());
                positions.retain(|&position| position >= first_word_end);
            }
            if run.suppress_trailing_word {
                let last_word_start = codes
                    .iter()
                    .rposition(|code| !code.is_ascii_alphabetic())
                    .map_or(0, |index| index + 1);
                positions.retain(|&position| position <= last_word_start);
            }
            if positions.is_empty() {
                items.extend(shapes.entries[run.shape as usize].iter().cloned());
                continue;
            }
            let face = fonts
                .face(run.font)
                .expect("paragraph fonts remain loaded in the catalog");
            let hyphen = fonts
                .hyphen_char(face.logical_name())
                .map(|code| shape_hyphen(face, run.font, run.size, code, run.position))
                .transpose()?
                .flatten();
            let mut segment_start = 0;
            for position in positions.into_iter().chain(std::iter::once(codes.len())) {
                items.extend(shape_codes(
                    face,
                    run.font,
                    run.size,
                    &codes[segment_start..position],
                    run.position,
                )?);
                segment_start = position;
                if segment_start < codes.len()
                    && let Some(hyphen) = &hyphen
                {
                    items.push(HItem::Discretionary(Box::new(Discretionary {
                        pre_break: vec![hyphen.clone()],
                        post_break: Vec::new(),
                        no_break: Vec::new(),
                    })));
                }
            }
        }
        Ok(items)
    }
}

enum ParagraphPart {
    Fixed(HItem),
    Run(PendingRun),
}

struct PendingRun {
    shape: u32,
    code_start: usize,
    code_len: usize,
    font: FontId,
    size: Scaled,
    position: Position,
    left_hyphen_min: usize,
    right_hyphen_min: usize,
    manual_word_prefix: bool,
    suppress_trailing_word: bool,
    pattern_index: usize,
    exception_index: usize,
}

struct ParagraphBuilder {
    font: Option<FontSpec>,
    font_position: Position,
    resolved_font: Option<ResolvedFont>,
    font_stack: Vec<(Option<FontSpec>, Position)>,
    parts: Vec<ParagraphPart>,
    source_codes: Vec<u8>,
    patterns: Vec<HyphenationPatterns>,
    exceptions: Vec<Arc<HashMap<String, Vec<usize>>>>,
    shapes: ShapeStore,
    pending_nodes: NodeList,
    pending_codes: Vec<u8>,
    manual_word_prefix: bool,
    space_skip: OrderedGlue,
    x_space_skip: OrderedGlue,
    paragraph_glues: ParagraphGlues,
    paragraph_glues_stack: Vec<ParagraphGlues>,
    last_badness: i32,
    language: i32,
    language_stack: Vec<i32>,
}

#[derive(Clone)]
struct ResolvedFont {
    spec: FontSpec,
    id: FontId,
    face: Arc<FontFace>,
    size: Scaled,
}

fn glue_is_zero(glue: OrderedGlue) -> bool {
    glue.width == Scaled::ZERO && glue.stretch == Scaled::ZERO && glue.shrink == Scaled::ZERO
}

fn added_is_finite(glue: OrderedGlue) -> bool {
    glue.stretch_order == rutex_core::GlueOrder::Normal
        && glue.shrink_order == rutex_core::GlueOrder::Normal
}

fn effective_space_glue(
    resolved: &ResolvedFont,
    factor: i32,
    space_skip: OrderedGlue,
    x_space_skip: OrderedGlue,
) -> OrderedGlue {
    if factor >= 2000 && !glue_is_zero(x_space_skip) {
        x_space_skip
    } else if !glue_is_zero(space_skip) {
        space_skip
    } else {
        OrderedGlue::from_glue(resolved.face.space_glue(resolved.size, factor))
    }
}

const SHAPE_CACHE_LIMIT: usize = 8_192;
type ShapedRuns = FxHashMap<Box<[u8]>, u32>;

#[derive(Default)]
struct ShapeStore {
    cache: FxHashMap<(FontId, Scaled), ShapedRuns>,
    entries: Vec<Box<[HItem]>>,
    cache_entries: usize,
}

impl ParagraphBuilder {
    fn new() -> Self {
        Self::with_font(None, Position { line: 1, column: 1 })
    }

    fn with_font(font: Option<FontSpec>, font_position: Position) -> Self {
        Self {
            font,
            font_position,
            resolved_font: None,
            font_stack: Vec::new(),
            parts: Vec::new(),
            source_codes: Vec::new(),
            patterns: Vec::new(),
            exceptions: Vec::new(),
            shapes: ShapeStore::default(),
            pending_nodes: NodeList::new(),
            pending_codes: Vec::new(),
            manual_word_prefix: false,
            space_skip: OrderedGlue::fixed(Scaled::ZERO),
            x_space_skip: OrderedGlue::fixed(Scaled::ZERO),
            paragraph_glues: ParagraphGlues::default(),
            paragraph_glues_stack: Vec::new(),
            last_badness: 0,
            language: 0,
            language_stack: Vec::new(),
        }
    }

    fn resolve_current(&mut self, fonts: &mut FontCatalog) -> Result<ResolvedFont> {
        let Some(font) = self.font.clone() else {
            return Err(Error::at(
                "no font selected; declare one with \\font\\name=... and select it before using text",
                self.font_position,
            ));
        };
        if let Some(resolved) = &self.resolved_font
            && resolved.spec == font
        {
            return Ok(resolved.clone());
        }
        let (id, face, size) = resolve_font(fonts, &font, self.font_position)?;
        let resolved = ResolvedFont {
            spec: font,
            id,
            face,
            size,
        };
        self.resolved_font = Some(resolved.clone());
        Ok(resolved)
    }

    fn hyphen_glyph(
        &mut self,
        resolved: &ResolvedFont,
        fonts: &FontCatalog,
    ) -> Result<Option<HItem>> {
        let Some(code) = fonts.hyphen_char(resolved.face.logical_name()) else {
            return Ok(None);
        };
        let shape = shaped_run(&mut self.shapes, resolved, &[code], self.font_position)?;
        Ok(self.shapes.entries[shape as usize]
            .iter()
            .find_map(|item| match item {
                HItem::Glyph(_) => Some(item.clone()),
                _ => None,
            }))
    }

    fn push_character(&mut self, character: char) {
        debug_assert!(u8::try_from(character as u32).is_ok());
        self.pending_nodes.push(Node::Character(character));
    }

    fn push_space(
        &mut self,
        factor: i32,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.pending_nodes.push(Node::SpaceFactor(factor));
        self.flush_nodes(fonts, settings, hyphenator)
    }

    fn push_hyphenation(
        &mut self,
        _fonts: &mut FontCatalog,
        _settings: &LayoutSettings,
        _hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.pending_nodes.push(Node::Discretionary {
            pre_break: Box::new(NodeList::from_nodes(vec![Node::Character('-')])),
            post_break: Box::new(NodeList::new()),
            no_break: Box::new(NodeList::new()),
        });
        Ok(())
    }

    fn push_italic_correction(
        &mut self,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_nodes(fonts, settings, hyphenator)?;
        let correction = self.parts.iter().rev().find_map(|part| match part {
            ParagraphPart::Fixed(HItem::Glyph(glyph)) => Some(glyph.italic_correction),
            ParagraphPart::Run(run) => self.shapes.entries[run.shape as usize]
                .iter()
                .rev()
                .find_map(|item| match item {
                    HItem::Glyph(glyph) => Some(glyph.italic_correction),
                    _ => None,
                }),
            _ => None,
        });
        if let Some(correction) = correction
            && correction != Scaled::ZERO
        {
            self.parts
                .push(ParagraphPart::Fixed(HItem::Kern(correction)));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_accent(
        &mut self,
        accent: u8,
        character: u8,
        position: Position,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_nodes(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        let resolved = self.resolve_current(fonts)?;
        let base_items = shape_codes(
            &resolved.face,
            resolved.id,
            resolved.size,
            &[character],
            position,
        )?;
        let accent_items = shape_codes(
            &resolved.face,
            resolved.id,
            resolved.size,
            &[accent],
            position,
        )?;
        let Some(HItem::Glyph(base)) = base_items
            .iter()
            .find(|item| matches!(item, HItem::Glyph(_)))
            .cloned()
        else {
            return Ok(());
        };
        let Some(HItem::Glyph(accent_glyph)) = accent_items
            .iter()
            .find(|item| matches!(item, HItem::Glyph(_)))
            .cloned()
        else {
            self.parts.push(ParagraphPart::Fixed(HItem::Glyph(base)));
            return Ok(());
        };
        let accent_box = HBox::from_items(accent_items);
        let x_offset = Scaled::from_sp((base.width - accent_glyph.width).raw() / 2);
        let shift = base.height + accent_glyph.depth;
        let composite = HBox::from_items(vec![
            HItem::Box {
                boxed: Box::new(accent_box),
                x_offset,
                shift,
                advance: Scaled::ZERO,
            },
            HItem::Glyph(base),
        ]);
        self.parts.push(ParagraphPart::Fixed(HItem::Box {
            boxed: Box::new(composite),
            x_offset: Scaled::ZERO,
            shift: Scaled::ZERO,
            advance: base.width,
        }));
        Ok(())
    }

    fn push_rule(
        &mut self,
        width: Scaled,
        height: Scaled,
        depth: Scaled,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.pending_nodes.push(Node::Rule {
            width,
            height,
            depth,
        });
        self.flush_nodes(fonts, settings, hyphenator)
    }

    fn push_glue(
        &mut self,
        glue: OrderedGlue,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts
            .push(ParagraphPart::Fixed(HItem::from_ordered_glue(glue)));
        Ok(())
    }

    fn push_penalty(
        &mut self,
        value: i32,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts.push(ParagraphPart::Fixed(HItem::Penalty(value)));
        Ok(())
    }

    fn push_kern(
        &mut self,
        value: Scaled,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts.push(ParagraphPart::Fixed(HItem::Kern(value)));
        Ok(())
    }

    fn push_leader(
        &mut self,
        glue: OrderedGlue,
        kind: LeaderKind,
        pattern: HItem,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts.push(ParagraphPart::Fixed(HItem::Leader {
            glue,
            kind,
            boxed: Box::new(pattern),
        }));
        Ok(())
    }

    fn push_adjustment(
        &mut self,
        boxed: VBox,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts
            .push(ParagraphPart::Fixed(HItem::Adjustment(Box::new(boxed))));
        Ok(())
    }

    fn push_materialized_nodes(
        &mut self,
        nodes: &NodeList,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        self.parts.extend(
            node_list_to_hitems(nodes)?
                .into_iter()
                .map(ParagraphPart::Fixed),
        );
        Ok(())
    }

    fn push_box_node(
        &mut self,
        node: BoxNode,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.pending_nodes.push(Node::Box(Box::new(node)));
        self.flush_nodes(fonts, settings, hyphenator)
    }

    fn push_whatsit(
        &mut self,
        whatsit: Whatsit,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.pending_nodes.push(Node::Whatsit(Box::new(whatsit)));
        self.flush_nodes(fonts, settings, hyphenator)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_math(
        &mut self,
        list: &MathList,
        display: bool,
        math_fonts: &MathFontTable,
        spacing: MathSpacing,
        surround: Scaled,
        params: &LayoutParameters,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_run(fonts, settings, hyphenator)?;
        self.manual_word_prefix = false;
        let resolved = self.resolve_current(fonts)?;
        let style = if display { Style::Display } else { Style::Text };
        let items = render_math_list(
            list,
            style,
            resolved.size,
            fonts,
            math_fonts,
            spacing,
            params,
            self.font_position,
        )?;
        if !display && surround != Scaled::ZERO {
            self.parts.push(ParagraphPart::Fixed(HItem::Kern(surround)));
        }
        self.parts
            .extend(items.into_iter().map(ParagraphPart::Fixed));
        if !display && surround != Scaled::ZERO {
            self.parts.push(ParagraphPart::Fixed(HItem::Kern(surround)));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_display(
        &mut self,
        formula: &MathList,
        equation: Option<&EquationNumber>,
        math_fonts: &MathFontTable,
        spacing: MathSpacing,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        params: &LayoutParameters,
        interrupted: bool,
        after_display: bool,
    ) -> Result<DisplayBlock> {
        let resolved = self.resolve_current(fonts)?;
        let position = self.font_position;
        let formula_items = render_math_list(
            formula,
            Style::Display,
            resolved.size,
            fonts,
            math_fonts,
            spacing,
            params,
            position,
        )?;
        let formula_box = HBox::from_items(formula_items);
        let number_box = equation
            .map(|number| {
                render_math_list(
                    &number.list,
                    Style::Text,
                    resolved.size,
                    fonts,
                    math_fonts,
                    spacing,
                    params,
                    position,
                )
                .map(HBox::from_items)
            })
            .transpose()?;
        let quad = resolved
            .face
            .fontdimen(6, resolved.size)
            .unwrap_or(resolved.size);
        let two_em = Scaled::from_sp(quad.raw() * 2);
        let width = settings.display_width.unwrap_or(settings.hsize);
        let indent = settings.display_indent.unwrap_or(Scaled::ZERO);
        let line_width = settings.hsize.max(width + indent);
        let (rows, row_gaps, formula_shift) = build_display_rows(
            formula_box,
            number_box,
            equation.map(|number| number.side),
            width,
            indent,
            line_width,
            settings.baseline_skip,
            params,
        );
        let short_base = if after_display {
            Scaled::ZERO
        } else {
            settings.par_indent
        };
        Ok(DisplayBlock {
            rows,
            row_gaps,
            formula_shift,
            short_extra: two_em,
            short_without_line: short_base + two_em,
            interrupted,
            above_skip: params.above_display_skip,
            above_short_skip: params.above_display_short_skip,
            below_skip: params.below_display_skip,
            below_short_skip: params.below_display_short_skip,
            pre_penalty: settings.pre_display_penalty,
            post_penalty: settings.post_display_penalty,
            baseline_skip: settings.baseline_skip,
            vsize: settings.vsize,
        })
    }

    fn has_content(&self) -> bool {
        !self.parts.is_empty() || !self.pending_nodes.is_empty()
    }

    fn set_font(
        &mut self,
        font: FontSpec,
        position: Position,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        if self.font.as_ref() != Some(&font) {
            self.flush_run(fonts, settings, hyphenator)?;
            self.font = Some(font);
            self.resolved_font = None;
        }
        self.font_position = position;
        Ok(())
    }

    fn begin_group(&mut self) {
        self.font_stack
            .push((self.font.clone(), self.font_position));
        self.paragraph_glues_stack
            .push(self.paragraph_glues.clone());
        self.language_stack.push(self.language);
    }

    fn end_group(
        &mut self,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        if let Some(glues) = self.paragraph_glues_stack.pop() {
            self.space_skip = glues.space_skip;
            self.x_space_skip = glues.x_space_skip;
            self.paragraph_glues = glues;
        }
        if let Some(language) = self.language_stack.pop() {
            self.language = language;
        }
        if let Some((font, position)) = self.font_stack.pop()
            && self.font != font
        {
            self.flush_run(fonts, settings, hyphenator)?;
            self.font = font;
            self.font_position = position;
            self.resolved_font = None;
        }
        Ok(())
    }

    fn flush_run(
        &mut self,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        self.flush_nodes(fonts, settings, hyphenator)
    }

    fn flush_nodes(
        &mut self,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
    ) -> Result<()> {
        let mut storage = mem::take(&mut self.pending_nodes).into_vec();
        for node in storage.drain(..) {
            let node = match node {
                Node::Space => Node::SpaceFactor(1000),
                node => node,
            };
            match node {
                Node::Character(character) => {
                    debug_assert!(u8::try_from(character as u32).is_ok());
                    self.pending_codes.push(character as u8);
                }
                Node::SpaceFactor(factor) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.manual_word_prefix = false;
                    if self.parts.is_empty() {
                        continue;
                    }
                    if self
                        .font
                        .as_ref()
                        .is_some_and(|font| font.name == "nullfont")
                    {
                        continue;
                    }
                    let resolved = self.resolve_current(fonts)?;
                    let added =
                        effective_space_glue(&resolved, factor, self.space_skip, self.x_space_skip);
                    let merged = if let Some(ParagraphPart::Fixed(item)) = self.parts.last_mut() {
                        match item {
                            HItem::Glue(existing) if added_is_finite(added) => {
                                existing.width += added.width;
                                existing.stretch += added.stretch;
                                existing.shrink += added.shrink;
                                true
                            }
                            HItem::Glue(existing) => {
                                *item = HItem::OrderedGlue(
                                    OrderedGlue::from_glue(*existing).adding(added),
                                );
                                true
                            }
                            HItem::OrderedGlue(existing) => {
                                *existing = existing.adding(added);
                                true
                            }
                            _ => false,
                        }
                    } else {
                        false
                    };
                    if !merged {
                        self.parts
                            .push(ParagraphPart::Fixed(HItem::from_ordered_glue(added)));
                    }
                }
                Node::Discretionary {
                    pre_break,
                    post_break,
                    no_break,
                } if matches!(pre_break.as_slice(), [Node::Character('-')])
                    && post_break.is_empty()
                    && no_break.is_empty() =>
                {
                    let manual_starts_inside_word = self
                        .pending_codes
                        .last()
                        .is_some_and(u8::is_ascii_alphabetic);
                    self.flush_pending_codes(
                        fonts,
                        settings,
                        hyphenator,
                        manual_starts_inside_word,
                    )?;
                    self.manual_word_prefix = manual_starts_inside_word;
                    let resolved = self.resolve_current(fonts)?;
                    if let Some(hyphen) = self.hyphen_glyph(&resolved, fonts)? {
                        let discretionary = HItem::Discretionary(Box::new(Discretionary {
                            pre_break: vec![hyphen],
                            post_break: Vec::new(),
                            no_break: Vec::new(),
                        }));
                        self.parts.push(ParagraphPart::Fixed(discretionary));
                    }
                }
                Node::Glue(glue) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts.push(ParagraphPart::Fixed(HItem::Glue(glue)));
                }
                Node::OrderedGlue(glue) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts
                        .push(ParagraphPart::Fixed(HItem::from_ordered_glue(glue)));
                }
                Node::Kern(width) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts.push(ParagraphPart::Fixed(HItem::Kern(width)));
                }
                Node::Penalty(value) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts.push(ParagraphPart::Fixed(HItem::Penalty(value)));
                }
                Node::Rule {
                    width,
                    height,
                    depth,
                } => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts.push(ParagraphPart::Fixed(HItem::Rule {
                        width,
                        height,
                        depth,
                    }));
                }
                Node::Box(boxed) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    let item = box_node_to_hitem(&boxed)?;
                    self.parts.push(ParagraphPart::Fixed(item));
                }
                Node::Leader(leader) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    let pattern = node_to_hitem(&leader.pattern)?;
                    self.parts.push(ParagraphPart::Fixed(HItem::Leader {
                        glue: leader.glue,
                        kind: leader.kind,
                        boxed: Box::new(pattern),
                    }));
                }
                Node::Special(bytes) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts
                        .push(ParagraphPart::Fixed(HItem::Whatsit(Box::new(
                            Whatsit::Special(bytes),
                        ))));
                }
                Node::Whatsit(whatsit) => {
                    self.flush_pending_codes(fonts, settings, hyphenator, false)?;
                    self.parts
                        .push(ParagraphPart::Fixed(HItem::Whatsit(whatsit)));
                }
                Node::Glyph(_) => {
                    return Err(Error::at(
                        "resolved glyph node appeared before shaping",
                        self.font_position,
                    ));
                }
                Node::Space
                | Node::Discretionary { .. }
                | Node::Mark { .. }
                | Node::Insert { .. }
                | Node::Adjustment(_) => {
                    return Err(Error::at(
                        "execution node is not supported by paragraph layout yet",
                        self.font_position,
                    ));
                }
            }
        }
        self.flush_pending_codes(fonts, settings, hyphenator, false)?;
        self.pending_nodes = NodeList::from_nodes(storage);
        Ok(())
    }

    fn flush_pending_codes(
        &mut self,
        fonts: &mut FontCatalog,
        settings: &LayoutSettings,
        hyphenator: &Hyphenator,
        suppress_trailing_word: bool,
    ) -> Result<()> {
        if self.pending_codes.is_empty() {
            return Ok(());
        }
        if self
            .font
            .as_ref()
            .is_some_and(|font| font.name == "nullfont")
        {
            self.pending_codes.clear();
            return Ok(());
        }
        let resolved = self.resolve_current(fonts)?;
        let shape = shaped_run(
            &mut self.shapes,
            &resolved,
            &self.pending_codes,
            self.font_position,
        )?;
        let code_start = self.source_codes.len();
        let code_len = self.pending_codes.len();
        self.source_codes.extend_from_slice(&self.pending_codes);
        let (patterns, exceptions) = hyphenator.snapshot_for_language(self.language);
        let pattern_index = if self
            .patterns
            .last()
            .is_some_and(|existing| existing.generation() == patterns.generation())
        {
            self.patterns.len() - 1
        } else {
            self.patterns.push(patterns);
            self.patterns.len() - 1
        };
        let exception_index = if self
            .exceptions
            .last()
            .is_some_and(|existing| Arc::ptr_eq(existing, &exceptions))
        {
            self.exceptions.len() - 1
        } else {
            self.exceptions.push(exceptions);
            self.exceptions.len() - 1
        };
        let run = PendingRun {
            shape,
            code_start,
            code_len,
            font: resolved.id,
            size: resolved.size,
            position: self.font_position,
            left_hyphen_min: settings.left_hyphen_min.max(0) as usize,
            right_hyphen_min: settings.right_hyphen_min.max(0) as usize,
            manual_word_prefix: self.manual_word_prefix,
            suppress_trailing_word,
            pattern_index,
            exception_index,
        };
        self.manual_word_prefix = false;
        self.parts.push(ParagraphPart::Run(run));
        self.pending_codes.clear();
        Ok(())
    }

    fn finish_horizontal_box(
        &mut self,
        settings: &LayoutSettings,
        fonts: &mut FontCatalog,
        hyphenator: &Hyphenator,
        size: Option<BoxSize>,
    ) -> Result<HBox> {
        self.flush_nodes(fonts, settings, hyphenator)?;
        if self.parts.is_empty() {
            self.source_codes.clear();
            self.patterns.clear();
            self.exceptions.clear();
            return Ok(HBox {
                width: Scaled::ZERO,
                height: Scaled::ZERO,
                depth: Scaled::ZERO,
                items: Vec::new(),
            });
        }

        let normal_len = self
            .parts
            .iter()
            .map(|part| match part {
                ParagraphPart::Fixed(_) => 1,
                ParagraphPart::Run(run) => self.shapes.entries[run.shape as usize].len(),
            })
            .sum();
        let parts_capacity = self.parts.len();
        let codes_capacity = self.source_codes.len();
        let patterns_capacity = self.patterns.len().max(1);
        let exceptions_capacity = self.exceptions.len().max(1);
        let content = ParagraphContent {
            parts: mem::take(&mut self.parts),
            codes: mem::take(&mut self.source_codes),
            patterns: mem::take(&mut self.patterns),
            exceptions: mem::take(&mut self.exceptions),
            normal_len,
        };
        let mut items = content.materialize_normal(&self.shapes);
        self.parts = Vec::with_capacity(parts_capacity);
        self.source_codes = Vec::with_capacity(codes_capacity);
        self.patterns = Vec::with_capacity(patterns_capacity);
        self.exceptions = Vec::with_capacity(exceptions_capacity);

        let mut boxed = HBox::from_items(items.clone());
        if let Some(size) = size {
            let target = match size {
                BoxSize::To(width) => width,
                BoxSize::Spread(delta) => boxed.width + delta,
            };
            fit_horizontal_glue(&mut items, boxed.width, target);
            self.last_badness = horizontal_badness(&items, boxed.width, target);
            boxed.items = items;
            boxed.width = target;
        } else {
            self.last_badness = 0;
        }
        Ok(boxed)
    }

    fn snapshot_nodes(
        &mut self,
        settings: &LayoutSettings,
        fonts: &mut FontCatalog,
        hyphenator: &Hyphenator,
    ) -> Result<NodeList> {
        self.flush_nodes(fonts, settings, hyphenator)?;
        let mut nodes = Vec::new();
        for part in &self.parts {
            match part {
                ParagraphPart::Fixed(item) => nodes.push(hitem_to_node(item)),
                ParagraphPart::Run(run) => nodes.extend(
                    self.shapes.entries[run.shape as usize]
                        .iter()
                        .map(hitem_to_node),
                ),
            }
        }
        Ok(NodeList::from_nodes(nodes))
    }

    fn finish(
        &mut self,
        settings: &LayoutSettings,
        fonts: &mut FontCatalog,
        hyphenator: &Hyphenator,
        gap_after: OrderedGlue,
        ragged_last: bool,
    ) -> Result<Option<ParagraphJob>> {
        self.flush_run(fonts, settings, hyphenator)?;
        trim_trailing_parts(&mut self.parts);
        if self.parts.is_empty() {
            self.source_codes.clear();
            self.patterns.clear();
            self.exceptions.clear();
            return Ok(None);
        }

        let normal_len = self
            .parts
            .iter()
            .map(|part| match part {
                ParagraphPart::Fixed(_) => 1,
                ParagraphPart::Run(run) => self.shapes.entries[run.shape as usize].len(),
            })
            .sum();
        let parts_capacity = self.parts.len();
        let codes_capacity = self.source_codes.len();
        let patterns_capacity = self.patterns.len().max(1);
        let exceptions_capacity = self.exceptions.len().max(1);
        let content = ParagraphContent {
            parts: mem::take(&mut self.parts),
            codes: mem::take(&mut self.source_codes),
            patterns: mem::take(&mut self.patterns),
            exceptions: mem::take(&mut self.exceptions),
            normal_len,
        };
        // Paragraph jobs retain their buffers, so size the next paragraph from this one.
        self.parts = Vec::with_capacity(parts_capacity);
        self.source_codes = Vec::with_capacity(codes_capacity);
        self.patterns = Vec::with_capacity(patterns_capacity);
        self.exceptions = Vec::with_capacity(exceptions_capacity);
        let paragraph_glues = self.paragraph_glues.clone();
        self.paragraph_glues.hang_indent = Scaled::ZERO;
        self.paragraph_glues.hang_after = 1;
        self.paragraph_glues.parshape.clear();
        Ok(Some(ParagraphJob {
            content,
            target_width: settings.hsize,
            options: LineBreakOptions {
                pretolerance: settings.pretolerance,
                tolerance: settings.tolerance,
                emergency_stretch: settings.emergency_stretch,
                line_penalty: settings.line_penalty,
                hyphen_penalty: settings.hyphen_penalty,
                ex_hyphen_penalty: settings.ex_hyphen_penalty,
                adjacent_demerits: settings.adjacent_demerits,
                double_hyphen_demerits: settings.double_hyphen_demerits,
                final_hyphen_demerits: settings.final_hyphen_demerits,
                looseness: settings.looseness,
            },
            gap_after,
            baseline_skip: paragraph_glues.baseline_skip,
            vsize: settings.vsize,
            hsize: settings.hsize,
            paragraph_glues,
            ragged_last,
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_display_rows(
    formula: HBox,
    number: Option<HBox>,
    side: Option<EquationSide>,
    width: Scaled,
    indent: Scaled,
    line_width: Scaled,
    baseline_skip: Scaled,
    params: &LayoutParameters,
) -> (Vec<HBox>, Vec<OrderedGlue>, Scaled) {
    let formula_width = formula.width;
    let right_edge = indent + width;
    let centered_shift = if formula_width > width {
        indent
    } else {
        indent + Scaled::from_sp((width - formula_width).raw() / 2)
    };

    let Some(number) = number else {
        let row = display_row(
            vec![
                HItem::Kern(centered_shift),
                math_flow_box(formula),
                HItem::Kern(line_width - centered_shift - formula_width),
            ],
            line_width,
        );
        return (vec![row], Vec::new(), centered_shift);
    };

    let number_width = number.width;
    let side = side.expect("an equation number always has a side");
    let combined_width = formula_width + number_width;
    if combined_width > width {
        let formula_row = display_row(
            vec![
                HItem::Kern(centered_shift),
                math_flow_box(formula),
                HItem::Kern(line_width - centered_shift - formula_width),
            ],
            line_width,
        );
        let number_x = match side {
            EquationSide::Left => indent,
            EquationSide::Right => right_edge - number_width,
        };
        let number_row = display_row(
            vec![
                HItem::Kern(number_x),
                math_flow_box(number),
                HItem::Kern(line_width - number_x - number_width),
            ],
            line_width,
        );
        let natural_gap = baseline_skip - formula_row.depth - number_row.height;
        let gap = if natural_gap < params.lineskiplimit {
            params.lineskip
        } else {
            natural_gap
        };
        return (
            vec![formula_row, number_row],
            vec![OrderedGlue::fixed(gap)],
            centered_shift,
        );
    }

    let remaining = width - combined_width;
    let half_remaining = Scaled::from_sp(remaining.raw() / 2);
    let (shift, number_x) = match side {
        EquationSide::Right => {
            let number_x = right_edge - number_width;
            let centered_gap = number_x - (centered_shift + formula_width);
            let shift = if centered_gap >= number_width {
                centered_shift
            } else {
                indent + half_remaining
            };
            (shift, number_x)
        }
        EquationSide::Left => {
            let number_x = indent;
            let centered_gap = centered_shift - (number_x + number_width);
            let shift = if centered_gap >= number_width {
                centered_shift
            } else {
                number_x + number_width + half_remaining
            };
            (shift, number_x)
        }
    };
    let mut items = Vec::with_capacity(5);
    let mut trailing = line_width - shift - formula_width;
    if side == EquationSide::Left {
        items.push(HItem::Kern(number_x));
        items.push(math_flow_box(number));
        items.push(HItem::Kern(shift - (number_x + number_width)));
        items.push(math_flow_box(formula));
    } else {
        items.push(HItem::Kern(shift));
        items.push(math_flow_box(formula));
        items.push(HItem::Kern(number_x - (shift + formula_width)));
        items.push(math_flow_box(number));
        trailing = line_width - (number_x + number_width);
    }
    items.push(HItem::Kern(trailing));
    let row = display_row(items, line_width);
    (vec![row], Vec::new(), shift)
}

fn display_row(items: Vec<HItem>, width: Scaled) -> HBox {
    let row = HBox::from_items(items);
    debug_assert_eq!(row.width, width);
    row
}

fn shaped_run(
    store: &mut ShapeStore,
    resolved: &ResolvedFont,
    codes: &[u8],
    position: Position,
) -> Result<u32> {
    let key = (resolved.id, resolved.size);
    if let Some(&shape) = store.cache.get(&key).and_then(|runs| runs.get(codes)) {
        return Ok(shape);
    }
    let shaped: Box<[HItem]> =
        shape_codes(&resolved.face, resolved.id, resolved.size, codes, position)?.into();
    if store.cache_entries >= SHAPE_CACHE_LIMIT {
        store.cache.clear();
        store.cache_entries = 0;
    }
    let shape = u32::try_from(store.entries.len()).expect("shaped run table exceeds u32");
    store.entries.push(shaped);
    store
        .cache
        .entry(key)
        .or_default()
        .insert(codes.into(), shape);
    store.cache_entries += 1;
    Ok(shape)
}

fn shape_codes(
    face: &FontFace,
    font_id: FontId,
    size: Scaled,
    codes: &[u8],
    position: Position,
) -> Result<Vec<HItem>> {
    let shaped = face
        .shape(codes, size)
        .map_err(|error| Error::at(error.to_string(), position))?;
    Ok(shaped
        .into_iter()
        .map(|item| match item {
            ShapedItem::Glyph(glyph) => HItem::Glyph(sized_glyph(font_id, size, glyph)),
            ShapedItem::Kern(kern) => HItem::Kern(kern),
        })
        .collect())
}

fn shape_hyphen(
    face: &FontFace,
    font_id: FontId,
    size: Scaled,
    code: u8,
    position: Position,
) -> Result<Option<HItem>> {
    Ok(shape_codes(face, font_id, size, &[code], position)?
        .into_iter()
        .find(|item| matches!(item, HItem::Glyph(_))))
}

fn glyph_to_node(glyph: &Glyph) -> GlyphNode {
    GlyphNode {
        code: glyph.code,
        font: glyph.font.index() as u32,
        size: glyph.size,
        width: glyph.width,
        height: glyph.height,
        depth: glyph.depth,
        italic_correction: glyph.italic_correction,
        shift: glyph.shift,
    }
}

fn glyph_from_node(glyph: &GlyphNode) -> Glyph {
    Glyph {
        code: glyph.code,
        font: FontId::from_index(glyph.font),
        size: glyph.size,
        width: glyph.width,
        height: glyph.height,
        depth: glyph.depth,
        italic_correction: glyph.italic_correction,
        shift: glyph.shift,
    }
}

fn hitems_to_node_list(items: &[HItem]) -> NodeList {
    NodeList::from_nodes(items.iter().map(hitem_to_node).collect())
}

fn strip_node_list_whatsits(list: &mut NodeList, output: &mut Vec<Whatsit>) {
    let mut kept = Vec::new();
    for mut node in mem::take(list).into_vec() {
        match &mut node {
            Node::Whatsit(whatsit) => match whatsit.as_ref() {
                Whatsit::Special(_) => kept.push(node),
                _ => output.push((**whatsit).clone()),
            },
            Node::Box(boxed) => {
                strip_node_list_whatsits(&mut boxed.list, output);
                kept.push(node);
            }
            Node::Leader(leader) => {
                if let Node::Box(boxed) = leader.pattern.as_mut() {
                    strip_node_list_whatsits(&mut boxed.list, output);
                }
                kept.push(node);
            }
            Node::Insert { list: insert, .. } => {
                strip_node_list_whatsits(insert.as_mut(), output);
                kept.push(node);
            }
            Node::Adjustment(list) => {
                strip_node_list_whatsits(list.as_mut(), output);
                kept.push(node);
            }
            Node::Discretionary {
                pre_break,
                post_break,
                no_break,
            } => {
                strip_node_list_whatsits(pre_break.as_mut(), output);
                strip_node_list_whatsits(post_break.as_mut(), output);
                strip_node_list_whatsits(no_break.as_mut(), output);
                kept.push(node);
            }
            _ => kept.push(node),
        }
    }
    *list = NodeList::from_nodes(kept);
}

fn hitem_to_node(item: &HItem) -> Node {
    match item {
        HItem::Glyph(glyph) => Node::Glyph(Box::new(glyph_to_node(glyph))),
        HItem::Glue(glue) => Node::Glue(*glue),
        HItem::OrderedGlue(glue) => Node::OrderedGlue(*glue),
        HItem::Penalty(value) => Node::Penalty(*value),
        HItem::Kern(width) => Node::Kern(*width),
        HItem::Rule {
            width,
            height,
            depth,
        } => Node::Rule {
            width: *width,
            height: *height,
            depth: *depth,
        },
        HItem::Discretionary(discretionary) => Node::Discretionary {
            pre_break: Box::new(hitems_to_node_list(&discretionary.pre_break)),
            post_break: Box::new(hitems_to_node_list(&discretionary.post_break)),
            no_break: Box::new(hitems_to_node_list(&discretionary.no_break)),
        },
        HItem::Box {
            boxed,
            x_offset,
            shift,
            advance,
        } => Node::Box(Box::new(hbox_to_box_node(
            BoxKind::Horizontal,
            boxed,
            *x_offset,
            *shift,
            *advance,
        ))),
        HItem::VBox {
            boxed,
            x_offset,
            shift,
            advance,
        } => Node::Box(Box::new(vbox_to_box_node(
            boxed,
            BoxKind::Vertical,
            *x_offset,
            *shift,
            *advance,
        ))),
        HItem::Leader { glue, kind, boxed } => Node::Leader(Box::new(LeaderNode {
            glue: *glue,
            kind: *kind,
            pattern: Box::new(hitem_to_node(boxed)),
        })),
        HItem::Adjustment(boxed) => Node::Adjustment(Box::new(
            vbox_to_box_node(
                boxed,
                BoxKind::Vertical,
                Scaled::ZERO,
                Scaled::ZERO,
                boxed.width,
            )
            .list,
        )),
        HItem::Whatsit(whatsit) => match whatsit.as_ref() {
            Whatsit::Special(bytes) => Node::Special(bytes.clone()),
            other => Node::Whatsit(Box::new(other.clone())),
        },
    }
}

fn hbox_to_box_node(
    kind: BoxKind,
    boxed: &HBox,
    x_offset: Scaled,
    shift: Scaled,
    advance: Scaled,
) -> BoxNode {
    BoxNode {
        kind,
        width: boxed.width,
        height: boxed.height,
        depth: boxed.depth,
        shift,
        x_offset,
        advance,
        list: hitems_to_node_list(&boxed.items),
    }
}

pub(crate) fn vbox_to_box_node(
    boxed: &VBox,
    kind: BoxKind,
    x_offset: Scaled,
    shift: Scaled,
    advance: Scaled,
) -> BoxNode {
    let nodes = boxed.items.iter().map(vitem_to_node).collect();
    BoxNode {
        kind,
        width: boxed.width,
        height: boxed.height,
        depth: boxed.depth,
        shift,
        x_offset,
        advance,
        list: NodeList::from_nodes(nodes),
    }
}

fn vitem_to_node(item: &VItem) -> Node {
    match item {
        VItem::HBox(line) => Node::Box(Box::new(hbox_to_box_node(
            BoxKind::Horizontal,
            line,
            Scaled::ZERO,
            Scaled::ZERO,
            line.width,
        ))),
        VItem::VBox(inner) => Node::Box(Box::new(vbox_to_box_node(
            inner,
            BoxKind::Vertical,
            Scaled::ZERO,
            Scaled::ZERO,
            inner.width,
        ))),
        VItem::Glue(glue) => Node::Glue(*glue),
        VItem::OrderedGlue(glue) => Node::OrderedGlue(*glue),
        VItem::Penalty(value) => Node::Penalty(*value),
        VItem::Kern(width) => Node::Kern(*width),
        VItem::Rule {
            width,
            height,
            depth,
        } => Node::Rule {
            width: *width,
            height: *height,
            depth: *depth,
        },
        VItem::Positioned {
            boxed,
            x_offset,
            shift,
        } => match vitem_to_node(boxed) {
            Node::Box(mut inner) => {
                inner.x_offset = *x_offset;
                inner.shift = *shift;
                Node::Box(inner)
            }
            other => other,
        },
        VItem::Leader { glue, kind, boxed } => Node::Leader(Box::new(LeaderNode {
            glue: *glue,
            kind: *kind,
            pattern: Box::new(vitem_to_node(boxed)),
        })),
        VItem::Mark { class, value } => Node::Mark {
            class: *class,
            value: value.clone(),
        },
        VItem::Whatsit(whatsit) => match whatsit.as_ref() {
            Whatsit::Special(bytes) => Node::Special(bytes.clone()),
            other => Node::Whatsit(Box::new(other.clone())),
        },
    }
}

fn empty_box_node() -> BoxNode {
    BoxNode {
        kind: BoxKind::Horizontal,
        width: Scaled::ZERO,
        height: Scaled::ZERO,
        depth: Scaled::ZERO,
        shift: Scaled::ZERO,
        x_offset: Scaled::ZERO,
        advance: Scaled::ZERO,
        list: NodeList::new(),
    }
}

fn vitem_vertical_extent(item: &VItem) -> Scaled {
    match item {
        VItem::HBox(line) => line.height + line.depth,
        VItem::VBox(inner) => inner.height + inner.depth,
        VItem::Glue(glue) => glue.width,
        VItem::OrderedGlue(glue) => glue.width,
        VItem::Penalty(_) => Scaled::ZERO,
        VItem::Kern(width) => *width,
        VItem::Rule { height, depth, .. } => *height + *depth,
        VItem::Positioned { boxed, .. } => vitem_vertical_extent(boxed),
        VItem::Leader { glue, .. } => glue.width,
        VItem::Mark { .. } => Scaled::ZERO,
        VItem::Whatsit(_) => Scaled::ZERO,
    }
}

fn measure_vbox_items(items: Vec<VItem>, width: Scaled) -> VBox {
    let mut used = Scaled::ZERO;
    let mut depth = Scaled::ZERO;
    for item in &items {
        used += vitem_vertical_extent(item);
        depth = match item {
            VItem::HBox(line) => line.depth,
            VItem::VBox(inner) => inner.depth,
            VItem::Rule { depth, .. } => *depth,
            VItem::Positioned { boxed, .. } => match boxed.as_ref() {
                VItem::HBox(line) => line.depth,
                VItem::VBox(inner) => inner.depth,
                VItem::Rule { depth, .. } => *depth,
                _ => Scaled::ZERO,
            },
            VItem::Leader { .. } => depth,
            VItem::Mark { .. } => depth,
            VItem::Whatsit(_) => depth,
            VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Kern(_) | VItem::Penalty(_) => {
                Scaled::ZERO
            }
        };
    }
    let natural_height = used - depth;
    VBox {
        width,
        height: natural_height,
        depth,
        items,
    }
}

fn append_vbox_node(existing: Option<&BoxNode>, appended: BoxNode) -> BoxNode {
    let Some(existing) = existing else {
        return appended;
    };
    let kind = appended.kind;
    if !existing.kind.is_vertical() || !kind.is_vertical() {
        return appended;
    }
    let (Ok(existing), Ok(appended)) =
        (vbox_from_box_node(existing), vbox_from_box_node(&appended))
    else {
        return appended;
    };
    let width = existing.width.max(appended.width);
    let mut items = existing.items;
    items.extend(appended.items);
    let merged = measure_vbox_items(items, width);
    vbox_to_box_node(&merged, kind, Scaled::ZERO, Scaled::ZERO, merged.width)
}

fn materialize_alignment(
    event: &AlignmentEvent,
    settings: &LayoutSettings,
    params: &LayoutParameters,
) -> Result<BoxNode> {
    match event.axis {
        AlignmentAxis::Horizontal => materialize_halign(event, settings, params),
        AlignmentAxis::Vertical => materialize_valign(event),
    }
}

fn alignment_hbox_from_segments(segments: &[BoxNode], target: Scaled) -> Result<HBox> {
    let mut items = Vec::new();
    for segment in segments {
        items.extend(hbox_from_box_node(segment)?.items);
    }
    let natural = HBox::from_items(items.clone()).width;
    fit_horizontal_glue(&mut items, natural, target);
    let mut boxed = HBox::from_items(items);
    boxed.width = target;
    Ok(boxed)
}

fn alignment_segments_natural_width(segments: &[BoxNode]) -> Scaled {
    segments.iter().map(|segment| segment.width).sum()
}

fn materialize_halign(
    event: &AlignmentEvent,
    settings: &LayoutSettings,
    params: &LayoutParameters,
) -> Result<BoxNode> {
    let columns = event.tabskips.len().saturating_sub(1);
    let mut widths = vec![Scaled::ZERO; columns];
    for entry in &event.entries {
        let AlignmentEntry::Row { cells } = entry else {
            continue;
        };
        for cell in cells {
            if cell.span != 1 || cell.column >= columns {
                continue;
            }
            let width = cell
                .segments
                .iter()
                .map(|segment| segment.width)
                .sum::<Scaled>();
            widths[cell.column] = widths[cell.column].max(width);
        }
    }
    // A spanning entry can widen the columns it crosses; TeX assigns the
    // excess to the last spanned column so the row can contain the entry.
    for entry in &event.entries {
        let AlignmentEntry::Row { cells } = entry else {
            continue;
        };
        for cell in cells {
            if cell.span <= 1 || cell.column >= columns {
                continue;
            }
            let end = (cell.column + cell.span).min(columns);
            let natural = alignment_segments_natural_width(&cell.segments);
            let available = widths[cell.column..end].iter().copied().sum::<Scaled>()
                + event.tabskips[cell.column + 1..end]
                    .iter()
                    .map(|glue| glue.width)
                    .sum::<Scaled>();
            if natural > available {
                widths[end - 1] += natural - available;
            }
        }
    }
    let natural_row_width = widths.iter().copied().sum::<Scaled>()
        + event.tabskips.iter().map(|glue| glue.width).sum::<Scaled>();
    let target_row_width = match event.size {
        Some(BoxSize::To(width)) => width,
        Some(BoxSize::Spread(delta)) => natural_row_width + delta,
        None => natural_row_width,
    };
    if target_row_width < Scaled::ZERO {
        return Err(Error::at(
            "alignment target width cannot be negative",
            Position::default(),
        ));
    }

    let mut items = Vec::new();
    let mut last_depth: Option<Scaled> = None;
    let mut alignment_width = target_row_width;
    for entry in &event.entries {
        match entry {
            AlignmentEntry::Row { cells } => {
                let mut row_items = Vec::new();
                if let Some(leading) = event.tabskips.first() {
                    row_items.push(HItem::OrderedGlue(*leading));
                }
                for cell in cells {
                    let end = (cell.column + cell.span).min(columns);
                    let column_width = widths[cell.column.min(columns)..end]
                        .iter()
                        .copied()
                        .sum::<Scaled>();
                    let internal_tabskip = if cell.span > 1 {
                        event.tabskips[cell.column.min(columns) + 1..end]
                            .iter()
                            .map(|glue| glue.width)
                            .sum::<Scaled>()
                    } else {
                        Scaled::ZERO
                    };
                    let target = column_width + internal_tabskip;
                    let cell_box = alignment_hbox_from_segments(&cell.segments, target)?;
                    row_items.push(HItem::Box {
                        boxed: Box::new(cell_box),
                        x_offset: Scaled::ZERO,
                        shift: Scaled::ZERO,
                        advance: target,
                    });
                    if let Some(boundary) = event.tabskips.get(end) {
                        row_items.push(HItem::OrderedGlue(*boundary));
                    }
                }
                let natural = HBox::from_items(row_items.clone()).width;
                fit_horizontal_glue(&mut row_items, natural, target_row_width);
                let mut row = HBox::from_items(row_items);
                row.width = target_row_width;
                if let Some(previous_depth) = last_depth
                    && previous_depth > NO_INTERLINE_DEPTH
                {
                    let baseline_gap = settings.baseline_skip - previous_depth - row.height;
                    let gap = if baseline_gap < params.lineskiplimit {
                        params.lineskip
                    } else {
                        baseline_gap
                    };
                    if gap != Scaled::ZERO {
                        items.push(VItem::Glue(Glue::fixed(gap)));
                    }
                }
                last_depth = Some(row.depth);
                items.push(VItem::HBox(row));
            }
            AlignmentEntry::NoAlign(node) => {
                let content = vbox_from_box_node(node)?;
                alignment_width = alignment_width.max(content.width);
                for item in content.items {
                    last_depth = match &item {
                        VItem::HBox(line) => Some(line.depth),
                        VItem::VBox(inner) => Some(inner.depth),
                        VItem::Rule { depth, .. } => Some(*depth),
                        VItem::Positioned { boxed, shift, .. } => match boxed.as_ref() {
                            VItem::HBox(line) => Some(line.depth - *shift),
                            VItem::VBox(inner) => Some(inner.depth - *shift),
                            VItem::Rule { depth, .. } => Some(*depth - *shift),
                            _ => None,
                        },
                        VItem::Leader { boxed, .. } => match boxed.as_ref() {
                            VItem::HBox(line) => Some(line.depth),
                            VItem::VBox(inner) => Some(inner.depth),
                            VItem::Rule { depth, .. } => Some(*depth),
                            _ => None,
                        },
                        VItem::Glue(_)
                        | VItem::OrderedGlue(_)
                        | VItem::Kern(_)
                        | VItem::Penalty(_)
                        | VItem::Mark { .. }
                        | VItem::Whatsit(_) => last_depth,
                    };
                    items.push(item);
                }
            }
        }
    }
    let boxed = measure_vbox_items(items, alignment_width);
    Ok(vbox_to_box_node(
        &boxed,
        BoxKind::Vertical,
        Scaled::ZERO,
        Scaled::ZERO,
        boxed.width,
    ))
}

fn alignment_vbox_from_segments(
    segments: &[BoxNode],
    target: Scaled,
    width: Scaled,
) -> Result<VBox> {
    let mut items = Vec::new();
    for segment in segments {
        items.extend(vbox_from_box_node(segment)?.items);
    }
    let natural_box = measure_vbox_items(items.clone(), Scaled::ZERO);
    let natural = natural_box.height + natural_box.depth;
    fit_vertical_glue(&mut items, natural, target);
    let mut boxed = measure_vbox_items(items, width);
    boxed.height = target;
    boxed.depth = Scaled::ZERO;
    Ok(boxed)
}

fn materialize_valign(event: &AlignmentEvent) -> Result<BoxNode> {
    let rows = event.tabskips.len().saturating_sub(1);
    let mut heights = vec![Scaled::ZERO; rows];
    for entry in &event.entries {
        let AlignmentEntry::Row { cells } = entry else {
            continue;
        };
        for cell in cells {
            if cell.span != 1 || cell.column >= rows {
                continue;
            }
            let extent = cell
                .segments
                .iter()
                .map(|segment| segment.height + segment.depth)
                .sum::<Scaled>();
            heights[cell.column] = heights[cell.column].max(extent);
        }
    }
    for entry in &event.entries {
        let AlignmentEntry::Row { cells } = entry else {
            continue;
        };
        for cell in cells {
            if cell.span <= 1 || cell.column >= rows {
                continue;
            }
            let end = (cell.column + cell.span).min(rows);
            let natural = cell
                .segments
                .iter()
                .map(|segment| segment.height + segment.depth)
                .sum::<Scaled>();
            let available = heights[cell.column..end].iter().copied().sum::<Scaled>()
                + event.tabskips[cell.column + 1..end]
                    .iter()
                    .map(|glue| glue.width)
                    .sum::<Scaled>();
            if natural > available {
                heights[end - 1] += natural - available;
            }
        }
    }
    let natural_height = heights.iter().copied().sum::<Scaled>()
        + event.tabskips.iter().map(|glue| glue.width).sum::<Scaled>();
    let target_height = match event.size {
        Some(BoxSize::To(height)) => Some(height),
        Some(BoxSize::Spread(delta)) => Some(natural_height + delta),
        None => None,
    };
    if target_height.is_some_and(|height| height < Scaled::ZERO) {
        return Err(Error::at(
            "alignment target height cannot be negative",
            Position::default(),
        ));
    }

    let mut items = Vec::new();
    for entry in &event.entries {
        match entry {
            AlignmentEntry::Row { cells } => {
                let mut column_items = Vec::new();
                let column_width = cells
                    .iter()
                    .flat_map(|cell| cell.segments.iter())
                    .map(|segment| segment.width)
                    .max()
                    .unwrap_or(Scaled::ZERO);
                if let Some(leading) = event.tabskips.first() {
                    column_items.push(VItem::from_ordered_glue(*leading));
                }
                for cell in cells {
                    let end = (cell.column + cell.span).min(rows);
                    let target = heights[cell.column.min(rows)..end]
                        .iter()
                        .copied()
                        .sum::<Scaled>()
                        + event.tabskips[cell.column.min(rows) + 1..end]
                            .iter()
                            .map(|glue| glue.width)
                            .sum::<Scaled>();
                    let row = alignment_vbox_from_segments(&cell.segments, target, column_width)?;
                    column_items.push(VItem::VBox(row));
                    if let Some(boundary) = event.tabskips.get(end) {
                        column_items.push(VItem::from_ordered_glue(*boundary));
                    }
                }
                if let Some(target) = target_height {
                    fit_vertical_glue(&mut column_items, natural_height, target);
                }
                let mut column = measure_vbox_items(column_items, column_width);
                if let Some(target) = target_height {
                    column.height = target;
                    column.depth = Scaled::ZERO;
                }
                items.push(HItem::VBox {
                    boxed: Box::new(column),
                    x_offset: Scaled::ZERO,
                    shift: Scaled::ZERO,
                    advance: column_width,
                });
            }
            AlignmentEntry::NoAlign(node) => {
                let horizontal = hbox_from_box_node(node)?;
                items.extend(horizontal.items);
            }
        }
    }
    let boxed = HBox::from_items(items);
    Ok(hbox_to_box_node(
        BoxKind::Horizontal,
        &boxed,
        Scaled::ZERO,
        Scaled::ZERO,
        boxed.width,
    ))
}

struct SplitVBox {
    top: BoxNode,
    remainder: Option<BoxNode>,
    first_mark: Option<Vec<Token>>,
    bot_mark: Option<Vec<Token>>,
}

fn split_vbox_node(
    node: &BoxNode,
    target_height: Scaled,
    params: &LayoutParameters,
) -> Result<SplitVBox> {
    let source = vbox_from_box_node(node)?;
    let mut best: Option<(i64, usize, usize)> = None;
    for (index, item) in source.items.iter().enumerate() {
        let (top_end, remainder_start, penalty, legal) = match item {
            VItem::Penalty(value) if *value < 10_000 => (index, index + 1, *value, true),
            VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Leader { .. } => (
                index,
                index + 1,
                0,
                index > 0 && is_nondiscardable(&source.items[index - 1]),
            ),
            _ => (index, index, 0, false),
        };
        if !legal || top_end == 0 || !source.items[..top_end].iter().any(is_page_content) {
            continue;
        }
        if penalty <= FORCED_BREAK_PENALTY {
            best = Some((i64::from(penalty), top_end, remainder_start));
            break;
        }
        let (height, stretch, shrink) = page_glue_totals(&source.items[..top_end]);
        let badness = page_badness(height, stretch, shrink, target_height);
        let cost = i64::from(badness) + i64::from(penalty);
        if best.is_none_or(|(best_cost, _, _)| cost <= best_cost) {
            best = Some((cost, top_end, remainder_start));
        }
    }

    let (top_end, remainder_start) = best
        .map(|(_, top_end, remainder_start)| (top_end, remainder_start))
        .unwrap_or((source.items.len(), source.items.len()));
    let mut top = source.items[..top_end].to_vec();
    let top_marks: Vec<Vec<Token>> = top
        .iter()
        .filter_map(|item| match item {
            VItem::Mark { value, .. } => Some(decode_tokens(value)),
            _ => None,
        })
        .collect();
    let first_mark = top_marks.first().cloned();
    let bot_mark = top_marks.last().cloned();
    let target_height = target_height.max(Scaled::ZERO);
    let (natural_height, _, _) = page_glue_totals(&top);
    fit_vertical_glue(&mut top, natural_height, target_height);
    let mut top_box = measure_vbox_items(top, source.width);
    top_box.height = target_height;
    top_box.depth = top_box.depth.min(params.split_max_depth);
    let top_node = vbox_to_box_node(
        &top_box,
        BoxKind::Vertical,
        Scaled::ZERO,
        Scaled::ZERO,
        top_box.width,
    );
    let mut bottom = source.items[remainder_start..].to_vec();
    while matches!(
        bottom.first(),
        Some(VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Kern(_) | VItem::Penalty(_))
    ) {
        bottom.remove(0);
    }
    if let Some(height) = bottom.first().and_then(vitem_box_height)
        && params.split_top_skip.width > height
    {
        let glue = OrderedGlue {
            width: params.split_top_skip.width - height,
            ..params.split_top_skip
        };
        bottom.insert(0, VItem::from_ordered_glue(glue));
    }
    let remainder = if bottom.is_empty() {
        None
    } else {
        let bottom_box = measure_vbox_items(bottom, source.width);
        Some(vbox_to_box_node(
            &bottom_box,
            BoxKind::Vertical,
            Scaled::ZERO,
            Scaled::ZERO,
            bottom_box.width,
        ))
    };
    Ok(SplitVBox {
        top: top_node,
        remainder,
        first_mark,
        bot_mark,
    })
}

fn hbox_from_box_node(boxed: &BoxNode) -> Result<HBox> {
    Ok(HBox {
        width: boxed.width,
        height: boxed.height,
        depth: boxed.depth,
        items: node_list_to_hitems(&boxed.list)?,
    })
}

fn vbox_from_box_node(boxed: &BoxNode) -> Result<VBox> {
    let mut items = Vec::with_capacity(boxed.list.len());
    for node in &boxed.list {
        items.push(match node {
            Node::Box(inner) if inner.kind.is_horizontal() => {
                let boxed = VItem::HBox(hbox_from_box_node(inner)?);
                if inner.x_offset != Scaled::ZERO || inner.shift != Scaled::ZERO {
                    VItem::Positioned {
                        boxed: Box::new(boxed),
                        x_offset: inner.x_offset,
                        shift: inner.shift,
                    }
                } else {
                    boxed
                }
            }
            Node::Box(inner) => {
                let boxed = VItem::VBox(vbox_from_box_node(inner)?);
                if inner.x_offset != Scaled::ZERO || inner.shift != Scaled::ZERO {
                    VItem::Positioned {
                        boxed: Box::new(boxed),
                        x_offset: inner.x_offset,
                        shift: inner.shift,
                    }
                } else {
                    boxed
                }
            }
            Node::Glue(glue) => VItem::Glue(*glue),
            Node::OrderedGlue(glue) => VItem::OrderedGlue(*glue),
            Node::Penalty(value) => VItem::Penalty(*value),
            Node::Kern(width) => VItem::Kern(*width),
            Node::Rule {
                width,
                height,
                depth,
            } => VItem::Rule {
                width: *width,
                height: *height,
                depth: *depth,
            },
            Node::Leader(leader) => VItem::Leader {
                glue: leader.glue,
                kind: leader.kind,
                boxed: Box::new(node_to_vitem(&leader.pattern)?),
            },
            Node::Mark { class, value } => VItem::Mark {
                class: *class,
                value: value.clone(),
            },
            Node::Special(bytes) => VItem::Whatsit(Box::new(Whatsit::Special(bytes.clone()))),
            Node::Whatsit(whatsit) => VItem::Whatsit(whatsit.clone()),
            _ => {
                return Err(Error::at(
                    "vertical box contains an unsupported node",
                    Position::default(),
                ));
            }
        });
    }
    Ok(VBox {
        width: boxed.width,
        height: boxed.height,
        depth: boxed.depth,
        items,
    })
}

fn node_list_to_hitems(list: &NodeList) -> Result<Vec<HItem>> {
    list.as_slice().iter().map(node_to_hitem).collect()
}

fn node_to_hitem(node: &Node) -> Result<HItem> {
    match node {
        Node::Glyph(glyph) => Ok(HItem::Glyph(glyph_from_node(glyph))),
        Node::Glue(glue) => Ok(HItem::Glue(*glue)),
        Node::OrderedGlue(glue) => Ok(HItem::OrderedGlue(*glue)),
        Node::Penalty(value) => Ok(HItem::Penalty(*value)),
        Node::Kern(width) => Ok(HItem::Kern(*width)),
        Node::Rule {
            width,
            height,
            depth,
        } => Ok(HItem::Rule {
            width: *width,
            height: *height,
            depth: *depth,
        }),
        Node::Discretionary {
            pre_break,
            post_break,
            no_break,
        } => Ok(HItem::Discretionary(Box::new(Discretionary {
            pre_break: node_list_to_hitems(pre_break)?,
            post_break: node_list_to_hitems(post_break)?,
            no_break: node_list_to_hitems(no_break)?,
        }))),
        Node::Box(inner) => box_node_to_hitem(inner),
        Node::Leader(leader) => Ok(HItem::Leader {
            glue: leader.glue,
            kind: leader.kind,
            boxed: Box::new(node_to_hitem(&leader.pattern)?),
        }),
        Node::Adjustment(list) => {
            let root = BoxNode {
                kind: BoxKind::Vertical,
                width: Scaled::ZERO,
                height: Scaled::ZERO,
                depth: Scaled::ZERO,
                shift: Scaled::ZERO,
                x_offset: Scaled::ZERO,
                advance: Scaled::ZERO,
                list: (**list).clone(),
            };
            Ok(HItem::Adjustment(Box::new(vbox_from_box_node(&root)?)))
        }
        Node::Special(bytes) => Ok(HItem::Whatsit(Box::new(Whatsit::Special(bytes.clone())))),
        Node::Whatsit(whatsit) => Ok(HItem::Whatsit(whatsit.clone())),
        _ => Err(Error::at(
            "materialized horizontal box contains an unshaped or unsupported node",
            Position::default(),
        )),
    }
}

fn node_to_vitem(node: &Node) -> Result<VItem> {
    match node {
        Node::Glue(glue) => Ok(VItem::Glue(*glue)),
        Node::OrderedGlue(glue) => Ok(VItem::OrderedGlue(*glue)),
        Node::Penalty(value) => Ok(VItem::Penalty(*value)),
        Node::Kern(width) => Ok(VItem::Kern(*width)),
        Node::Rule {
            width,
            height,
            depth,
        } => Ok(VItem::Rule {
            width: *width,
            height: *height,
            depth: *depth,
        }),
        Node::Box(boxed) if boxed.kind.is_horizontal() => {
            Ok(VItem::HBox(hbox_from_box_node(boxed)?))
        }
        Node::Box(boxed) => Ok(VItem::VBox(vbox_from_box_node(boxed)?)),
        Node::Leader(leader) => Ok(VItem::Leader {
            glue: leader.glue,
            kind: leader.kind,
            boxed: Box::new(node_to_vitem(&leader.pattern)?),
        }),
        Node::Mark { class, value } => Ok(VItem::Mark {
            class: *class,
            value: value.clone(),
        }),
        Node::Special(bytes) => Ok(VItem::Whatsit(Box::new(Whatsit::Special(bytes.clone())))),
        Node::Whatsit(whatsit) => Ok(VItem::Whatsit(whatsit.clone())),
        _ => Err(Error::at(
            "materialized vertical box contains an unsupported node",
            Position::default(),
        )),
    }
}

fn box_node_to_hitem(boxed: &BoxNode) -> Result<HItem> {
    if boxed.kind.is_horizontal() {
        Ok(HItem::Box {
            boxed: Box::new(hbox_from_box_node(boxed)?),
            x_offset: boxed.x_offset,
            shift: boxed.shift,
            advance: boxed.advance,
        })
    } else {
        Ok(HItem::VBox {
            boxed: Box::new(vbox_from_box_node(boxed)?),
            x_offset: boxed.x_offset,
            shift: boxed.shift,
            advance: boxed.advance,
        })
    }
}

fn trim_trailing_parts(parts: &mut Vec<ParagraphPart>) {
    loop {
        match parts.last() {
            Some(ParagraphPart::Fixed(HItem::Glue(_) | HItem::OrderedGlue(_))) => {
                parts.pop();
            }
            Some(ParagraphPart::Fixed(HItem::Discretionary(discretionary)))
                if discretionary.no_break.is_empty() =>
            {
                parts.pop();
            }
            _ => break,
        }
    }
}

fn finalize_items(mut items: Vec<HItem>, ex_hyphen_penalty: i32) -> Vec<HItem> {
    let explicit_hyphens = items
        .iter()
        .filter(|item| matches!(item, HItem::Glyph(glyph) if glyph.code == b'-'))
        .count();
    if explicit_hyphens != 0 {
        items.reserve(explicit_hyphens + 1);
        let original_len = items.len();
        let mut inserted = 0;
        for original_index in 0..original_len {
            let index = original_index + inserted;
            if matches!(&items[index], HItem::Glyph(glyph) if glyph.code == b'-') {
                items.insert(index + 1, HItem::Penalty(ex_hyphen_penalty));
                inserted += 1;
            }
        }
    }
    items.push(HItem::Penalty(FORCED_BREAK_PENALTY));
    items
}

pub(crate) fn resolve_font(
    fonts: &mut FontCatalog,
    spec: &FontSpec,
    position: Position,
) -> Result<(FontId, Arc<FontFace>, Scaled)> {
    let (font_id, face) = fonts
        .load(&spec.name)
        .map_err(|error| Error::at(error.to_string(), position))?;
    let design = face.design_size();
    let size = if let Some(at) = spec.at {
        at
    } else if let Some(scale) = spec.scale {
        Scaled::from_sp((i128::from(design.raw()) * i128::from(scale) / 1000) as i64)
    } else {
        design
    };
    if size <= Scaled::ZERO {
        return Err(Error::at("font size must be positive", position));
    }
    Ok((font_id, face, size))
}

fn scale_mu(value: Mu, quad: Scaled) -> Scaled {
    let points = i128::from(quad.raw()) * i128::from(value.raw()) / (18 * 65_536);
    Scaled::from_sp(points as i64)
}

fn scale_muglue(glue: MuGlue, quad: Scaled) -> Glue {
    Glue::new(
        scale_mu(glue.width, quad),
        scale_mu(glue.stretch, quad),
        scale_mu(glue.shrink, quad),
    )
}

fn math_style_size(size: Scaled, style: Style) -> Scaled {
    match style {
        Style::Display | Style::DisplayCramped | Style::Text | Style::TextCramped => size,
        Style::Script | Style::ScriptCramped => Scaled::from_sp(size.raw() * 7 / 10),
        Style::ScriptScript | Style::ScriptScriptCramped => Scaled::from_sp(size.raw() * 5 / 10),
    }
}

#[derive(Debug, Clone, Copy)]
struct MathMetrics {
    axis_height: Scaled,
    rule_thickness: Scaled,
    x_height: Scaled,
    num1: Scaled,
    num2: Scaled,
    num3: Scaled,
    denom1: Scaled,
    denom2: Scaled,
    sup1: Scaled,
    sup2: Scaled,
    sup3: Scaled,
    sub1: Scaled,
    sub2: Scaled,
    sup_drop: Scaled,
    sub_drop: Scaled,
    big_op_spacing1: Scaled,
    big_op_spacing2: Scaled,
    big_op_spacing3: Scaled,
    big_op_spacing4: Scaled,
    big_op_spacing5: Scaled,
}

impl MathMetrics {
    fn bar_clearance(self) -> Scaled {
        // TeX adds a quarter-rule allowance when the default rule is below x-height.
        if self.rule_thickness < self.x_height {
            self.rule_thickness + Scaled::from_sp(self.rule_thickness.raw().abs() / 4)
        } else {
            self.rule_thickness
        }
    }
}

fn math_metrics(
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<MathMetrics> {
    let visual_size = math_style_size(base_size, style);
    let (_, symbol, symbol_size) = resolve_math_font(
        rutex_math::SYMBOL_FAMILY,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?;
    let dimension = |index: u8| symbol.fontdimen(index, symbol_size).unwrap_or(Scaled::ZERO);
    let (_, extension, extension_size) = resolve_math_font(
        rutex_math::EXTENSION_FAMILY,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?;
    let extension_dimension = |index: u8| {
        extension
            .fontdimen(index, extension_size)
            .unwrap_or(Scaled::ZERO)
    };
    Ok(MathMetrics {
        axis_height: dimension(22),
        rule_thickness: extension_dimension(8),
        x_height: dimension(5),
        num1: dimension(8),
        num2: dimension(9),
        num3: dimension(10),
        denom1: dimension(11),
        denom2: dimension(12),
        sup1: dimension(13),
        sup2: dimension(14),
        sup3: dimension(15),
        sub1: dimension(16),
        sub2: dimension(17),
        sup_drop: dimension(18),
        sub_drop: dimension(19),
        big_op_spacing1: extension_dimension(9),
        big_op_spacing2: extension_dimension(10),
        big_op_spacing3: extension_dimension(11),
        big_op_spacing4: extension_dimension(12),
        big_op_spacing5: extension_dimension(13),
    })
}

fn math_quad(
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<Scaled> {
    let visual_size = math_style_size(base_size, style);
    let (_, symbol, symbol_size) = resolve_math_font(
        rutex_math::SYMBOL_FAMILY,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?;
    Ok(symbol.fontdimen(6, symbol_size).unwrap_or(symbol_size))
}

#[allow(clippy::too_many_arguments)]
fn render_math_list(
    list: &MathList,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    let mut items = Vec::new();
    let mut current_style = style;
    let mut current_quad = None;
    let mut previous_class = None;
    let mut current_spacing = spacing;
    render_math_sequence(
        list,
        &mut current_style,
        &mut current_quad,
        &mut previous_class,
        &mut current_spacing,
        params,
        base_size,
        fonts,
        math_fonts,
        position,
        &mut items,
    )?;
    Ok(items)
}

#[allow(clippy::too_many_arguments)]
fn render_math_sequence(
    list: &MathList,
    current_style: &mut Style,
    current_quad: &mut Option<Scaled>,
    previous_class: &mut Option<rutex_math::AtomClass>,
    spacing: &mut MathSpacing,
    params: &LayoutParameters,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
    items: &mut Vec<HItem>,
) -> Result<()> {
    let mut nonscript = false;
    for node in &list.nodes {
        if let rutex_math::MathNode::Style(style) = node {
            *current_style = *style;
            *current_quad = None;
            continue;
        }
        if matches!(node, rutex_math::MathNode::Choice { .. }) {
            let selected = select_math_choice(node, *current_style)
                .expect("a math choice node has four branches");
            let mut branch_spacing = *spacing;
            render_math_sequence(
                selected,
                current_style,
                current_quad,
                previous_class,
                &mut branch_spacing,
                params,
                base_size,
                fonts,
                math_fonts,
                position,
                items,
            )?;
            continue;
        }
        match node {
            rutex_math::MathNode::SetMuSkip { kind, value } => {
                spacing.set(*kind, *value);
                continue;
            }
            rutex_math::MathNode::NoScript => {
                nonscript = is_script_style(*current_style);
                continue;
            }
            rutex_math::MathNode::MathGlue(glue) => {
                if nonscript {
                    nonscript = false;
                    continue;
                }
                let quad = math_quad_cached(
                    *current_style,
                    current_quad,
                    base_size,
                    fonts,
                    math_fonts,
                    position,
                )?;
                items.push(HItem::Glue(scale_muglue(*glue, quad)));
                continue;
            }
            rutex_math::MathNode::MathKern(kern) => {
                if nonscript {
                    nonscript = false;
                    continue;
                }
                let quad = math_quad_cached(
                    *current_style,
                    current_quad,
                    base_size,
                    fonts,
                    math_fonts,
                    position,
                )?;
                items.push(HItem::Kern(scale_mu(*kern, quad)));
                continue;
            }
            _ => {}
        }
        nonscript = false;
        if let Some(previous) = *previous_class
            && let Some(kind) = rutex_math::spacing_kind(previous, node.class(), *current_style)
        {
            let quad = math_quad_cached(
                *current_style,
                current_quad,
                base_size,
                fonts,
                math_fonts,
                position,
            )?;
            items.push(HItem::Glue(scale_muglue(spacing.get(kind), quad)));
        }
        items.extend(render_math_node(
            node,
            *current_style,
            base_size,
            fonts,
            math_fonts,
            *spacing,
            params,
            position,
        )?);
        let class = node.class();
        if !is_script_style(*current_style) {
            match class {
                rutex_math::AtomClass::Bin => items.push(HItem::Penalty(params.bin_op_penalty)),
                rutex_math::AtomClass::Rel => items.push(HItem::Penalty(params.rel_penalty)),
                _ => {}
            }
        }
        *previous_class = Some(class);
    }
    Ok(())
}

fn is_script_style(style: Style) -> bool {
    matches!(
        style,
        Style::Script | Style::ScriptCramped | Style::ScriptScript | Style::ScriptScriptCramped
    )
}

fn math_quad_cached(
    style: Style,
    quad: &mut Option<Scaled>,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<Scaled> {
    if let Some(value) = *quad {
        return Ok(value);
    }
    let value = math_quad(style, base_size, fonts, math_fonts, position)?;
    *quad = Some(value);
    Ok(value)
}

fn select_math_choice(node: &rutex_math::MathNode, style: Style) -> Option<&MathList> {
    let rutex_math::MathNode::Choice {
        display,
        text,
        script,
        script_script,
    } = node
    else {
        return None;
    };
    Some(match style {
        Style::Display | Style::DisplayCramped => display,
        Style::Text | Style::TextCramped => text,
        Style::Script | Style::ScriptCramped => script,
        Style::ScriptScript | Style::ScriptScriptCramped => script_script,
    })
}

fn flatten_math_nodes<'a>(
    list: &'a MathList,
    style: &mut Style,
    nodes: &mut Vec<&'a rutex_math::MathNode>,
) {
    for node in &list.nodes {
        match node {
            rutex_math::MathNode::Style(next) => {
                *style = *next;
                nodes.push(node);
            }
            rutex_math::MathNode::Choice { .. } => {
                let selected =
                    select_math_choice(node, *style).expect("a math choice node has four branches");
                flatten_math_nodes(selected, style, nodes);
            }
            _ => nodes.push(node),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_script_base(
    node: &rutex_math::MathNode,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<(HBox, Scaled)> {
    if let rutex_math::MathNode::Atom(atom) = node {
        return render_math_atom_box(atom, style, base_size, fonts, math_fonts, position);
    }
    let boxed = HBox::from_items(render_math_node(
        node, style, base_size, fonts, math_fonts, spacing, params, position,
    )?);
    Ok((boxed, Scaled::ZERO))
}

#[allow(clippy::too_many_arguments)]
fn render_math_node(
    node: &rutex_math::MathNode,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    use rutex_math::MathNode;
    match node {
        MathNode::Atom(atom) => {
            render_math_atom(atom, style, base_size, fonts, math_fonts, position)
        }
        MathNode::Script {
            base,
            superscript,
            subscript,
        } => {
            if is_operator_base(base) {
                return render_math_operator(
                    base,
                    LimitsMode::DisplayLimits,
                    superscript.as_deref(),
                    subscript.as_deref(),
                    style,
                    base_size,
                    fonts,
                    math_fonts,
                    spacing,
                    params,
                    position,
                );
            }
            let (base_box, italic_correction) = render_script_base(
                base, style, base_size, fonts, math_fonts, spacing, params, position,
            )?;
            let sup_style = style.superscript();
            let sub_style = style.subscript();
            let metrics = math_metrics(style, base_size, fonts, math_fonts, position)?;
            let superscript = superscript
                .as_ref()
                .map(|list| {
                    render_math_list(
                        list, sup_style, base_size, fonts, math_fonts, spacing, params, position,
                    )
                    .map(HBox::from_items)
                })
                .transpose()?;
            let subscript = subscript
                .as_ref()
                .map(|list| {
                    render_math_list(
                        list, sub_style, base_size, fonts, math_fonts, spacing, params, position,
                    )
                    .map(HBox::from_items)
                })
                .transpose()?;
            let sup_base = if style.is_cramped() {
                metrics.sup3
            } else if matches!(style, Style::Display) {
                metrics.sup1
            } else {
                metrics.sup2
            };
            let sub_base = if superscript.is_some() {
                metrics.sub2
            } else {
                metrics.sub1
            };
            let sup_shift = superscript
                .as_ref()
                .map(|script| sup_base.max(base_box.height + script.depth - metrics.sup_drop));
            let mut sub_down = subscript
                .as_ref()
                .map(|_| sub_base.max(base_box.depth + metrics.sub_drop));
            if let (Some(sup), Some(sub)) = (&superscript, &subscript) {
                let required_gap =
                    Scaled::from_sp(metrics.rule_thickness.max(Scaled::ZERO).raw() * 4);
                let gap = sup_shift.unwrap() - sup.depth - sub.height + sub_down.unwrap();
                if gap < required_gap {
                    sub_down = Some(sub_down.unwrap() + required_gap - gap);
                }
            }
            let sup_width = superscript
                .as_ref()
                .map_or(Scaled::ZERO, |script| script.width);
            let sub_width = subscript
                .as_ref()
                .map_or(Scaled::ZERO, |script| script.width);
            let correction_width = if superscript.is_some() {
                italic_correction
            } else {
                Scaled::ZERO
            };
            let script_width = (sup_width + correction_width + params.script_space)
                .max(sub_width + params.script_space);
            let base_width = base_box.width;
            let mut items = Vec::with_capacity(5);
            items.push(positioned_math_box(base_box, Scaled::ZERO, Scaled::ZERO));
            if let Some(sup) = superscript {
                items.push(positioned_math_box(
                    sup,
                    base_width + correction_width,
                    sup_shift.unwrap(),
                ));
            }
            if let Some(sub) = subscript {
                items.push(positioned_math_box(sub, base_width, -sub_down.unwrap()));
            }
            items.push(HItem::Kern(base_width + script_width));
            Ok(vec![math_flow_box(HBox::from_items(items))])
        }
        MathNode::Operator {
            base,
            limits,
            superscript,
            subscript,
        } => render_math_operator(
            base,
            *limits,
            superscript.as_deref(),
            subscript.as_deref(),
            style,
            base_size,
            fonts,
            math_fonts,
            spacing,
            params,
            position,
        ),
        MathNode::Accent { accent, body } => render_math_accent(
            accent, body, style, base_size, fonts, math_fonts, spacing, params, position,
        ),
        MathNode::Fraction {
            numerator,
            denominator,
            bar,
            thickness_sp,
            left_delimiter,
            right_delimiter,
        } => {
            let numerator_style = style.fraction_numerator();
            let denominator_style = style.fraction_denominator();
            let metrics = math_metrics(style, base_size, fonts, math_fonts, position)?;
            let numerator_box = HBox::from_items(render_math_list(
                numerator,
                numerator_style,
                base_size,
                fonts,
                math_fonts,
                spacing,
                params,
                position,
            )?);
            let denominator_box = HBox::from_items(render_math_list(
                denominator,
                denominator_style,
                base_size,
                fonts,
                math_fonts,
                spacing,
                params,
                position,
            )?);
            let width = numerator_box.width.max(denominator_box.width);
            let numerator_lead = Scaled::from_sp((width - numerator_box.width).raw() / 2);
            let denominator_lead = Scaled::from_sp((width - denominator_box.width).raw() / 2);
            let axis = metrics.axis_height;
            let default_thickness = metrics.rule_thickness.max(Scaled::from_sp(1));
            let thickness = thickness_sp
                .map(|thickness| Scaled::from_sp(thickness.max(1)))
                .unwrap_or(default_thickness);
            let (half_up, half_down) = if *bar {
                let half_up = Scaled::from_sp(thickness.raw() / 2);
                (half_up, thickness - half_up)
            } else {
                (Scaled::ZERO, Scaled::ZERO)
            };
            let clearance = if *bar {
                default_thickness
            } else {
                Scaled::from_sp(default_thickness.raw() * 3)
            };
            let numerator_base = match style {
                Style::Display | Style::DisplayCramped => metrics.num1,
                Style::Text | Style::TextCramped => metrics.num2,
                Style::Script
                | Style::ScriptCramped
                | Style::ScriptScript
                | Style::ScriptScriptCramped => metrics.num3,
            };
            let denominator_base = if matches!(style, Style::Display | Style::DisplayCramped) {
                metrics.denom1
            } else {
                metrics.denom2
            };
            let numerator_shift =
                numerator_base.max(axis + half_up + clearance + numerator_box.depth);
            let denominator_down =
                denominator_base.max(denominator_box.height + half_down + clearance - axis);
            let denominator_shift = -denominator_down;
            let left_space = if left_delimiter.is_some() {
                Scaled::ZERO
            } else {
                params.null_delimiter_space
            };
            let right_space = if right_delimiter.is_some() {
                Scaled::ZERO
            } else {
                params.null_delimiter_space
            };
            let mut items = Vec::with_capacity(6);
            items.push(HItem::Kern(left_space));
            items.push(positioned_math_box(
                numerator_box,
                numerator_lead,
                numerator_shift,
            ));
            items.push(positioned_math_box(
                denominator_box,
                denominator_lead,
                denominator_shift,
            ));
            if *bar {
                items.push(positioned_math_box(
                    math_rule_box(width, half_up, half_down),
                    Scaled::ZERO,
                    axis,
                ));
            }
            items.push(HItem::Kern(width + right_space));
            let fraction_box = HBox::from_items(items);
            if left_delimiter.is_none() && right_delimiter.is_none() {
                return Ok(vec![math_flow_box(fraction_box)]);
            }
            let height = (fraction_box.height - axis).max(Scaled::ZERO);
            let depth = (fraction_box.depth + axis).max(Scaled::ZERO);
            let extent = Scaled::from_sp(height.max(depth).raw().max(0) * 2);
            let desired = Scaled::from_sp(
                (extent.raw() * i64::from(params.delimiter_factor.max(0)) / 1000)
                    .max((extent - params.delimiter_shortfall).raw())
                    .max(0),
            );
            let visual_size = math_style_size(base_size, style);
            let mut parts = Vec::with_capacity(3);
            if let Some(delimiter) = left_delimiter {
                parts.push(math_flow_box(render_math_delimiter(
                    delimiter,
                    style,
                    visual_size,
                    desired,
                    axis,
                    fonts,
                    math_fonts,
                    position,
                )?));
            }
            parts.push(math_flow_box(fraction_box));
            if let Some(delimiter) = right_delimiter {
                parts.push(math_flow_box(render_math_delimiter(
                    delimiter,
                    style,
                    visual_size,
                    desired,
                    axis,
                    fonts,
                    math_fonts,
                    position,
                )?));
            }
            Ok(vec![math_flow_box(HBox::from_items(parts))])
        }
        MathNode::Overline(body) | MathNode::Underline(body) => {
            let body_style = if matches!(node, MathNode::Overline(_)) {
                style.cramped()
            } else {
                style
            };
            let body_box = HBox::from_items(render_math_list(
                body, body_style, base_size, fonts, math_fonts, spacing, params, position,
            )?);
            let width = body_box.width;
            let metrics = math_metrics(style, base_size, fonts, math_fonts, position)?;
            let clearance = metrics.bar_clearance();
            let thickness = metrics.rule_thickness.max(Scaled::from_sp(1));
            let rule_shift = if matches!(node, MathNode::Overline(_)) {
                body_box.height + clearance
            } else {
                -(body_box.depth + clearance + thickness)
            };
            let items = vec![
                positioned_math_box(body_box, Scaled::ZERO, Scaled::ZERO),
                positioned_math_box(
                    math_rule_box(width, thickness, Scaled::ZERO),
                    Scaled::ZERO,
                    rule_shift,
                ),
                HItem::Kern(width),
            ];
            Ok(vec![math_flow_box(HBox::from_items(items))])
        }
        MathNode::Group(body) => render_math_list(
            body, style, base_size, fonts, math_fonts, spacing, params, position,
        ),
        MathNode::Radical { body, degree, sign } => render_math_radical(
            body,
            degree.as_deref(),
            sign,
            style,
            base_size,
            fonts,
            math_fonts,
            spacing,
            params,
            position,
        ),
        MathNode::Class {
            class: rutex_math::AtomClass::Op,
            body,
        } => {
            let boxed = HBox::from_items(render_math_list(
                body, style, base_size, fonts, math_fonts, spacing, params, position,
            )?);
            let axis = math_metrics(style, base_size, fonts, math_fonts, position)?.axis_height;
            Ok(vec![math_flow_box(center_math_operator_box(boxed, axis))])
        }
        MathNode::Class { body, .. } => render_math_list(
            body, style, base_size, fonts, math_fonts, spacing, params, position,
        ),
        MathNode::Choice { .. } => {
            let selected =
                select_math_choice(node, style).expect("a math choice node has four branches");
            render_math_list(
                selected, style, base_size, fonts, math_fonts, spacing, params, position,
            )
        }
        MathNode::Fenced { left, right, body } => render_math_fenced(
            left.as_ref(),
            right.as_ref(),
            body,
            style,
            base_size,
            fonts,
            math_fonts,
            spacing,
            params,
            position,
        ),
        MathNode::Box {
            boxed,
            vertical_center,
            ..
        } => {
            let item = if boxed.kind.is_horizontal() {
                let line = hbox_from_box_node(boxed)?;
                HItem::Box {
                    advance: line.width,
                    boxed: Box::new(line),
                    x_offset: boxed.x_offset,
                    shift: boxed.shift,
                }
            } else {
                let inner = vbox_from_box_node(boxed)?;
                let shift = if *vertical_center {
                    let axis =
                        math_metrics(style, base_size, fonts, math_fonts, position)?.axis_height;
                    axis - Scaled::from_sp((inner.height - inner.depth).raw() / 2)
                } else {
                    Scaled::ZERO
                };
                HItem::VBox {
                    advance: inner.width,
                    boxed: Box::new(inner),
                    x_offset: boxed.x_offset,
                    shift,
                }
            };
            Ok(vec![item])
        }
        MathNode::HorizontalGlue(glue) => Ok(vec![HItem::from_ordered_glue(*glue)]),
        MathNode::MathGlue(_)
        | MathNode::MathKern(_)
        | MathNode::NoScript
        | MathNode::SetMuSkip { .. } => Ok(Vec::new()),
        MathNode::Middle(_) => Err(Error::at(
            "\\middle is only allowed inside \\left...\\right",
            position,
        )),
        MathNode::Style(_) => Ok(Vec::new()),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_math_accent(
    accent: &rutex_math::MathAtom,
    body: &MathList,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    let body_box = HBox::from_items(render_math_list(
        body, style, base_size, fonts, math_fonts, spacing, params, position,
    )?);
    let skew = math_accent_skew(body, style, base_size, fonts, math_fonts, position)?;
    let visual_size = math_style_size(base_size, style);
    let (font_id, face, accent_size) = resolve_math_font(
        accent.family,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?;
    let mut code = accent.code;
    let mut metrics = face.metrics(code, accent_size).ok_or_else(|| {
        Error::at(
            format!(
                "math accent glyph {code} is unavailable in {}",
                face.logical_name()
            ),
            position,
        )
    })?;
    if accent.family == rutex_math::EXTENSION_FAMILY {
        while let Some(next) = face.next_larger(code) {
            let Some(next_metrics) = face.metrics(next, accent_size) else {
                break;
            };
            if next_metrics.width <= body_box.width {
                code = next;
                metrics = next_metrics;
            } else {
                break;
            }
        }
    }
    let accent_box = HBox::from_items(render_math_resolved_glyph(
        font_id,
        &face,
        code,
        accent_size,
        position,
    )?);
    let x_offset = Scaled::from_sp((body_box.width - metrics.width).raw() / 2) + skew;
    let boxed = HBox::from_items(vec![
        positioned_math_box(accent_box, x_offset, Scaled::ZERO),
        math_flow_box(body_box),
    ]);
    Ok(vec![math_flow_box(boxed)])
}

fn math_accent_skew(
    body: &MathList,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<Scaled> {
    let [rutex_math::MathNode::Atom(atom)] = body.nodes.as_slice() else {
        return Ok(Scaled::ZERO);
    };
    if atom.class == rutex_math::AtomClass::Op {
        return Ok(Scaled::ZERO);
    }
    let visual_size = math_style_size(base_size, style);
    let (_, face, size) =
        resolve_math_font(atom.family, style, visual_size, fonts, math_fonts, position)?;
    let Some(skew_char) = fonts.skew_char(face.logical_name()) else {
        return Ok(Scaled::ZERO);
    };
    Ok(face
        .kern_between(atom.code, skew_char, size)
        .unwrap_or(Scaled::ZERO))
}

#[allow(clippy::too_many_arguments)]
fn render_math_radical(
    body: &MathList,
    degree: Option<&MathList>,
    sign: &rutex_math::Delimiter,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    let visual_size = math_style_size(base_size, style);
    let metrics = math_metrics(style, base_size, fonts, math_fonts, position)?;
    let thickness = metrics.rule_thickness.max(Scaled::from_sp(1));
    let clearance = metrics.bar_clearance();
    let body_box = HBox::from_items(render_math_list(
        body,
        style.cramped(),
        base_size,
        fonts,
        math_fonts,
        spacing,
        params,
        position,
    )?);
    let required = body_box.height + body_box.depth + clearance + thickness;
    let sign_box = resolve_radical_sign(
        sign,
        style,
        visual_size,
        required,
        fonts,
        math_fonts,
        position,
    )?;
    let excess = sign_box.height + sign_box.depth - required;
    let gap = Scaled::from_sp(clearance.raw() * 2 + excess.raw().max(0) / 2);
    let rule_shift = body_box.height + gap;
    let sign_shift = rule_shift + thickness - sign_box.height;
    let sign_width = sign_box.width;
    let body_width = body_box.width;
    let width = sign_width + body_width;
    let mut radical_box = HBox::from_items(vec![
        positioned_math_box(sign_box, Scaled::ZERO, sign_shift),
        positioned_math_box(body_box, sign_width, Scaled::ZERO),
        positioned_math_box(
            math_rule_box(body_width, thickness, Scaled::ZERO),
            sign_width,
            rule_shift,
        ),
        HItem::Kern(width),
    ]);
    // TeX reserves one extra rule thickness above the vinculum.
    radical_box.height += thickness;

    let Some(degree) = degree else {
        return Ok(vec![math_flow_box(radical_box)]);
    };
    let degree_box = HBox::from_items(render_math_list(
        degree,
        Style::ScriptScript,
        base_size,
        fonts,
        math_fonts,
        spacing,
        params,
        position,
    )?);
    let quad = math_quad(style, base_size, fonts, math_fonts, position)?;
    let five_mu = scale_mu(Mu::from_whole(5), quad);
    let raise = Scaled::from_sp((radical_box.height - radical_box.depth).raw() * 3 / 5);
    let degree_width = degree_box.width;
    let boxed = HBox::from_items(vec![
        HItem::Kern(five_mu),
        HItem::Box {
            boxed: Box::new(degree_box),
            x_offset: Scaled::ZERO,
            shift: raise,
            advance: degree_width,
        },
        HItem::Kern(-(five_mu + five_mu)),
        math_flow_box(radical_box),
    ]);
    Ok(vec![math_flow_box(boxed)])
}

fn resolve_radical_sign(
    sign: &rutex_math::Delimiter,
    style: Style,
    visual_size: Scaled,
    required: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<HBox> {
    if let Some(small) = resolve_delimiter_glyph(
        sign.small_family,
        sign.small_code,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )? && small.metrics.height + small.metrics.depth >= required
    {
        return Ok(HBox::from_items(render_math_resolved_glyph(
            small.font.id,
            &small.font,
            small.code,
            small.size,
            position,
        )?));
    }
    let mut current = resolve_delimiter_glyph(
        sign.large_family,
        sign.large_code,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?
    .ok_or_else(|| {
        Error::at(
            format!(
                "large radical sign glyph {} is unavailable in family {}",
                sign.large_code, sign.large_family
            ),
            position,
        )
    })?;
    let mut seen = [false; 256];
    seen[usize::from(current.code)] = true;
    loop {
        if current.metrics.height + current.metrics.depth >= required {
            return Ok(HBox::from_items(render_math_resolved_glyph(
                current.font.id,
                &current.font,
                current.code,
                current.size,
                position,
            )?));
        }
        if let Some(recipe) = current.font.extensible_recipe(current.code) {
            return assemble_extensible_delimiter(
                &current,
                recipe,
                required,
                Scaled::ZERO,
                position,
            );
        }
        let Some(next) = current.font.next_larger(current.code) else {
            return Ok(HBox::from_items(render_math_resolved_glyph(
                current.font.id,
                &current.font,
                current.code,
                current.size,
                position,
            )?));
        };
        if seen[usize::from(next)] {
            return Err(Error::at(
                "radical sign growth chain contains a cycle",
                position,
            ));
        }
        seen[usize::from(next)] = true;
        current = resolve_delimiter_glyph(
            sign.large_family,
            next,
            style,
            visual_size,
            fonts,
            math_fonts,
            position,
        )?
        .ok_or_else(|| {
            Error::at(
                format!("radical sign glyph {next} is unavailable"),
                position,
            )
        })?;
    }
}

fn is_operator_base(node: &rutex_math::MathNode) -> bool {
    matches!(
        node,
        rutex_math::MathNode::Atom(atom) if atom.class == rutex_math::AtomClass::Op
    ) || matches!(
        node,
        rutex_math::MathNode::Class {
            class: rutex_math::AtomClass::Op,
            ..
        }
    )
}

#[allow(clippy::too_many_arguments)]
fn render_math_operator(
    base: &rutex_math::MathNode,
    limits: LimitsMode,
    superscript: Option<&MathList>,
    subscript: Option<&MathList>,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    let (operator_box, italic_correction) = render_operator_base(
        base, style, base_size, fonts, math_fonts, spacing, params, position,
    )?;
    let metrics = math_metrics(style, base_size, fonts, math_fonts, position)?;
    let sup_style = style.superscript();
    let sub_style = style.subscript();
    let superscript = superscript
        .map(|list| {
            render_math_list(
                list, sup_style, base_size, fonts, math_fonts, spacing, params, position,
            )
            .map(HBox::from_items)
        })
        .transpose()?;
    let subscript = subscript
        .map(|list| {
            render_math_list(
                list, sub_style, base_size, fonts, math_fonts, spacing, params, position,
            )
            .map(HBox::from_items)
        })
        .transpose()?;

    let boxed = if limits.applies_in(style) {
        layout_operator_limits(
            operator_box,
            superscript,
            subscript,
            metrics,
            italic_correction,
        )
    } else if superscript.is_some() || subscript.is_some() {
        let sup_metrics = if superscript.is_some() {
            Some(math_metrics(
                sup_style, base_size, fonts, math_fonts, position,
            )?)
        } else {
            None
        };
        let sub_metrics = if subscript.is_some() {
            Some(math_metrics(
                sub_style, base_size, fonts, math_fonts, position,
            )?)
        } else {
            None
        };
        layout_operator_side_scripts(
            operator_box,
            superscript,
            subscript,
            style,
            metrics,
            sup_metrics,
            sub_metrics,
            italic_correction,
            params.script_space,
        )
    } else {
        operator_box
    };
    Ok(vec![math_flow_box(boxed)])
}

#[allow(clippy::too_many_arguments)]
fn render_operator_base(
    base: &rutex_math::MathNode,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<(HBox, Scaled)> {
    let (boxed, italic_correction) = match base {
        rutex_math::MathNode::Atom(atom) if atom.class == rutex_math::AtomClass::Op => {
            render_math_atom_box(atom, style, base_size, fonts, math_fonts, position)?
        }
        rutex_math::MathNode::Class {
            class: rutex_math::AtomClass::Op,
            body,
        } => (
            HBox::from_items(render_math_list(
                body, style, base_size, fonts, math_fonts, spacing, params, position,
            )?),
            match body.nodes.as_slice() {
                [rutex_math::MathNode::Atom(atom)] => {
                    render_math_atom_box(atom, style, base_size, fonts, math_fonts, position)?.1
                }
                _ => Scaled::ZERO,
            },
        ),
        _ => (
            HBox::from_items(render_math_node(
                base, style, base_size, fonts, math_fonts, spacing, params, position,
            )?),
            Scaled::ZERO,
        ),
    };
    let axis = math_metrics(style, base_size, fonts, math_fonts, position)?.axis_height;
    Ok((center_math_operator_box(boxed, axis), italic_correction))
}

fn layout_operator_limits(
    operator: HBox,
    superscript: Option<HBox>,
    subscript: Option<HBox>,
    metrics: MathMetrics,
    italic_correction: Scaled,
) -> HBox {
    let operator_width = operator.width;
    let operator_height = operator.height;
    let operator_depth = operator.depth;
    let operator_full_width = operator_width + italic_correction;
    let mut width = operator_full_width;
    if let Some(sup) = &superscript {
        width = width.max(sup.width);
    }
    if let Some(sub) = &subscript {
        width = width.max(sub.width);
    }
    let mut items = Vec::with_capacity(4);
    items.push(positioned_math_box(
        operator,
        Scaled::from_sp((width - operator_full_width).raw() / 2),
        Scaled::ZERO,
    ));
    if let Some(sup) = &superscript {
        let gap = metrics
            .big_op_spacing1
            .max(metrics.big_op_spacing3 - sup.depth);
        let shift = operator_height + gap + sup.depth;
        items.push(positioned_math_box(
            sup.clone(),
            Scaled::from_sp((width - sup.width).raw() / 2 + italic_correction.raw() / 2),
            shift,
        ));
    }
    if let Some(sub) = &subscript {
        let gap = metrics
            .big_op_spacing2
            .max(metrics.big_op_spacing4 - sub.height);
        let down = operator_depth + gap + sub.height;
        items.push(positioned_math_box(
            sub.clone(),
            Scaled::from_sp((width - sub.width).raw() / 2 - italic_correction.raw() / 2),
            -down,
        ));
    }
    items.push(HItem::Kern(width));
    let mut boxed = HBox::from_items(items);
    if superscript.is_some() {
        boxed.height += metrics.big_op_spacing5;
    }
    if subscript.is_some() {
        boxed.depth += metrics.big_op_spacing5;
    }
    boxed
}

#[allow(clippy::too_many_arguments)]
fn layout_operator_side_scripts(
    operator: HBox,
    superscript: Option<HBox>,
    subscript: Option<HBox>,
    style: Style,
    metrics: MathMetrics,
    sup_metrics: Option<MathMetrics>,
    sub_metrics: Option<MathMetrics>,
    italic_correction: Scaled,
    script_space: Scaled,
) -> HBox {
    let sup_base = if style.is_cramped() {
        metrics.sup3
    } else if matches!(style, Style::Display | Style::DisplayCramped) {
        metrics.sup1
    } else {
        metrics.sup2
    };
    let sub_base = if superscript.is_some() {
        metrics.sub2
    } else {
        metrics.sub1
    };
    let base_width = operator.width;
    let sup_shift = superscript.as_ref().map(|script| {
        let child = sup_metrics.expect("superscript metrics exist");
        sup_base.max(operator.height + script.depth - child.sup_drop)
    });
    let sub_down = subscript.as_ref().map(|_| {
        let child = sub_metrics.expect("subscript metrics exist");
        sub_base.max(operator.depth + child.sub_drop)
    });
    let script_width = superscript
        .as_ref()
        .map_or(Scaled::ZERO, |script| {
            script.width + italic_correction + script_space
        })
        .max(
            subscript
                .as_ref()
                .map_or(Scaled::ZERO, |script| script.width + script_space),
        );
    let mut items = Vec::with_capacity(4);
    items.push(positioned_math_box(operator, Scaled::ZERO, Scaled::ZERO));
    if let Some(sup) = superscript {
        items.push(positioned_math_box(
            sup,
            base_width + italic_correction,
            sup_shift.expect("superscript shift exists"),
        ));
    }
    if let Some(sub) = subscript {
        items.push(positioned_math_box(
            sub,
            base_width,
            -sub_down.expect("subscript shift exists"),
        ));
    }
    items.push(HItem::Kern(base_width + script_width));
    HBox::from_items(items)
}

#[allow(clippy::too_many_arguments)]
fn render_math_fenced(
    left: Option<&rutex_math::Delimiter>,
    right: Option<&rutex_math::Delimiter>,
    body: &MathList,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<HItem>> {
    let segments = render_math_fenced_segments(
        body, style, base_size, fonts, math_fonts, spacing, params, position,
    )?;
    let has_middle = segments.iter().any(|(_, middle)| middle.is_some());
    let has_delimiters = left.is_some() || right.is_some() || has_middle;
    if !has_delimiters {
        let items = segments
            .into_iter()
            .map(|(boxed, _)| math_flow_box(boxed))
            .collect();
        return Ok(vec![math_flow_box(HBox::from_items(items))]);
    }

    let visual_size = math_style_size(base_size, style);
    let axis = math_metrics(style, base_size, fonts, math_fonts, position)?.axis_height;
    let max_height = segments
        .iter()
        .map(|(boxed, _)| boxed.height)
        .fold(Scaled::ZERO, Scaled::max);
    let max_depth = segments
        .iter()
        .map(|(boxed, _)| boxed.depth)
        .fold(Scaled::ZERO, Scaled::max);
    let half_extent = (max_height - axis).max(max_depth + axis).max(Scaled::ZERO);
    let centered_extent = half_extent + half_extent;
    let shortfall = params.delimiter_shortfall;
    let factor = i64::from(params.delimiter_factor.max(0));
    let desired = Scaled::from_sp(
        (centered_extent.raw() * factor / 1000)
            .max((centered_extent - shortfall).raw())
            .max(0),
    );
    let mut parts = Vec::new();
    if has_delimiters && let Some(delimiter) = left {
        parts.push(render_math_delimiter(
            delimiter,
            style,
            visual_size,
            desired,
            axis,
            fonts,
            math_fonts,
            position,
        )?);
    }
    for (segment, middle) in segments {
        parts.push(segment);
        if has_delimiters && let Some(Some(delimiter)) = middle {
            parts.push(render_math_delimiter(
                &delimiter,
                style,
                visual_size,
                desired,
                axis,
                fonts,
                math_fonts,
                position,
            )?);
        }
    }
    if has_delimiters && let Some(delimiter) = right {
        parts.push(render_math_delimiter(
            delimiter,
            style,
            visual_size,
            desired,
            axis,
            fonts,
            math_fonts,
            position,
        )?);
    }
    let items = parts.into_iter().map(math_flow_box).collect();
    Ok(vec![math_flow_box(HBox::from_items(items))])
}

#[allow(clippy::too_many_arguments)]
fn render_math_fenced_segments(
    body: &MathList,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    spacing: MathSpacing,
    params: &LayoutParameters,
    position: Position,
) -> Result<Vec<(HBox, Option<Option<rutex_math::Delimiter>>)>> {
    let mut segments = Vec::new();
    let mut items = Vec::new();
    let mut current_style = style;
    let mut current_quad = None;
    let mut previous_class = None;
    let mut current_spacing = spacing;
    let mut nonscript = false;
    let mut flattened = Vec::with_capacity(body.nodes.len());
    let mut resolved_style = style;
    flatten_math_nodes(body, &mut resolved_style, &mut flattened);
    for node in flattened {
        if let rutex_math::MathNode::Style(style) = node {
            current_style = *style;
            current_quad = None;
            continue;
        }
        match node {
            rutex_math::MathNode::SetMuSkip { kind, value } => {
                current_spacing.set(*kind, *value);
                continue;
            }
            rutex_math::MathNode::NoScript => {
                nonscript = is_script_style(current_style);
                continue;
            }
            rutex_math::MathNode::MathGlue(glue) => {
                if nonscript {
                    nonscript = false;
                    continue;
                }
                let quad = math_quad_cached(
                    current_style,
                    &mut current_quad,
                    base_size,
                    fonts,
                    math_fonts,
                    position,
                )?;
                items.push(HItem::Glue(scale_muglue(*glue, quad)));
                continue;
            }
            rutex_math::MathNode::MathKern(kern) => {
                if nonscript {
                    nonscript = false;
                    continue;
                }
                let quad = math_quad_cached(
                    current_style,
                    &mut current_quad,
                    base_size,
                    fonts,
                    math_fonts,
                    position,
                )?;
                items.push(HItem::Kern(scale_mu(*kern, quad)));
                continue;
            }
            _ => {}
        }
        nonscript = false;
        if let rutex_math::MathNode::Middle(delimiter) = node {
            if let Some(previous) = previous_class
                && let Some(kind) =
                    rutex_math::spacing_kind(previous, rutex_math::AtomClass::Ord, current_style)
            {
                let quad = math_quad_cached(
                    current_style,
                    &mut current_quad,
                    base_size,
                    fonts,
                    math_fonts,
                    position,
                )?;
                items.push(HItem::Glue(scale_muglue(current_spacing.get(kind), quad)));
            }
            segments.push((HBox::from_items(mem::take(&mut items)), Some(*delimiter)));
            previous_class = Some(rutex_math::AtomClass::Ord);
            continue;
        }
        if let Some(previous) = previous_class
            && let Some(kind) = rutex_math::spacing_kind(previous, node.class(), current_style)
        {
            let quad = math_quad_cached(
                current_style,
                &mut current_quad,
                base_size,
                fonts,
                math_fonts,
                position,
            )?;
            items.push(HItem::Glue(scale_muglue(current_spacing.get(kind), quad)));
        }
        items.extend(render_math_node(
            node,
            current_style,
            base_size,
            fonts,
            math_fonts,
            current_spacing,
            params,
            position,
        )?);
        let class = node.class();
        if !is_script_style(current_style) {
            match class {
                rutex_math::AtomClass::Bin => items.push(HItem::Penalty(params.bin_op_penalty)),
                rutex_math::AtomClass::Rel => items.push(HItem::Penalty(params.rel_penalty)),
                _ => {}
            }
        }
        previous_class = Some(class);
    }
    segments.push((HBox::from_items(items), None));
    Ok(segments)
}

#[derive(Clone)]
struct DelimiterGlyph {
    font: Arc<FontFace>,
    code: u8,
    size: Scaled,
    metrics: crate::fonts::GlyphMetrics,
}

#[allow(clippy::too_many_arguments)]
fn render_math_delimiter(
    delimiter: &rutex_math::Delimiter,
    style: Style,
    visual_size: Scaled,
    desired: Scaled,
    axis: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<HBox> {
    if let Some(small) = resolve_delimiter_glyph(
        delimiter.small_family,
        delimiter.small_code,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )? && small.metrics.height + small.metrics.depth >= desired
    {
        return center_delimiter_glyph(&small, axis, position);
    }

    let mut current = resolve_delimiter_glyph(
        delimiter.large_family,
        delimiter.large_code,
        style,
        visual_size,
        fonts,
        math_fonts,
        position,
    )?
    .ok_or_else(|| {
        Error::at(
            format!(
                "large math delimiter glyph {} is unavailable in family {}",
                delimiter.large_code, delimiter.large_family
            ),
            position,
        )
    })?;
    let mut seen = [false; 256];
    seen[usize::from(current.code)] = true;
    loop {
        if current.metrics.height + current.metrics.depth >= desired {
            return center_delimiter_glyph(&current, axis, position);
        }
        if let Some(recipe) = current.font.extensible_recipe(current.code) {
            return assemble_extensible_delimiter(&current, recipe, desired, axis, position);
        }
        let Some(next) = current.font.next_larger(current.code) else {
            return center_delimiter_glyph(&current, axis, position);
        };
        if seen[usize::from(next)] {
            return Err(Error::at(
                "math delimiter growth chain contains a cycle",
                position,
            ));
        }
        seen[usize::from(next)] = true;
        current = resolve_delimiter_glyph(
            delimiter.large_family,
            next,
            style,
            visual_size,
            fonts,
            math_fonts,
            position,
        )?
        .ok_or_else(|| {
            Error::at(
                format!("math delimiter glyph {next} is unavailable"),
                position,
            )
        })?;
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_delimiter_glyph(
    family: u8,
    code: u8,
    style: Style,
    visual_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<Option<DelimiterGlyph>> {
    let (_font_id, face, size) =
        resolve_math_font(family, style, visual_size, fonts, math_fonts, position)?;
    let Some(metrics) = face.metrics(code, size) else {
        return Ok(None);
    };
    Ok(Some(DelimiterGlyph {
        font: face,
        code,
        size,
        metrics,
    }))
}

fn center_delimiter_glyph(
    glyph: &DelimiterGlyph,
    axis: Scaled,
    position: Position,
) -> Result<HBox> {
    let glyph_box = HBox::from_items(render_math_resolved_glyph(
        glyph.font.id,
        &glyph.font,
        glyph.code,
        glyph.size,
        position,
    )?);
    let intrinsic_center = Scaled::from_sp((glyph.metrics.height - glyph.metrics.depth).raw() / 2);
    let shift = axis - intrinsic_center;
    Ok(HBox::from_items(vec![
        positioned_math_box(glyph_box, Scaled::ZERO, shift),
        HItem::Kern(glyph.metrics.width),
    ]))
}

fn assemble_extensible_delimiter(
    starter: &DelimiterGlyph,
    recipe: crate::fonts::ExtensibleRecipe,
    desired: Scaled,
    axis: Scaled,
    position: Position,
) -> Result<HBox> {
    let piece_metrics = |code: u8| {
        starter.font.metrics(code, starter.size).ok_or_else(|| {
            Error::at(
                format!(
                    "extensible delimiter glyph {code} is unavailable in {}",
                    starter.font.logical_name()
                ),
                position,
            )
        })
    };
    let extent = |code: Option<u8>| -> Result<Scaled> {
        code.map(piece_metrics)
            .transpose()
            .map(|metrics| metrics.map_or(Scaled::ZERO, |metric| metric.height + metric.depth))
    };
    let base_extent = extent(recipe.top)? + extent(recipe.middle)? + extent(recipe.bottom)?;
    let repeat_extent = extent(recipe.repeat)?;
    let repeat_count = if desired > base_extent && repeat_extent > Scaled::ZERO {
        let needed = (desired - base_extent).raw();
        ((needed + repeat_extent.raw() - 1) / repeat_extent.raw()).min(4096) as usize
    } else {
        0
    };

    let mut codes = Vec::with_capacity(repeat_count + 3);
    if let Some(code) = recipe.top {
        codes.push(code);
    }
    let before = if recipe.middle.is_some() {
        repeat_count / 2
    } else {
        repeat_count
    };
    if let Some(code) = recipe.repeat {
        codes.extend(std::iter::repeat_n(code, before));
    }
    if let Some(code) = recipe.middle {
        codes.push(code);
    }
    if let Some(code) = recipe.repeat {
        codes.extend(std::iter::repeat_n(code, repeat_count - before));
    }
    if let Some(code) = recipe.bottom {
        codes.push(code);
    }

    let total_extent = base_extent + Scaled::from_sp(repeat_extent.raw() * repeat_count as i64);
    if codes.is_empty() || total_extent == Scaled::ZERO {
        return Err(Error::at("empty extensible delimiter recipe", position));
    }
    let mut cursor_top = axis + Scaled::from_sp(total_extent.raw() / 2);
    let mut width = Scaled::ZERO;
    let mut placements = Vec::with_capacity(codes.len());
    for code in codes {
        let metrics = piece_metrics(code)?;
        let glyph_box = HBox::from_items(render_math_resolved_glyph(
            starter.font.id,
            &starter.font,
            code,
            starter.size,
            position,
        )?);
        let shift = cursor_top - metrics.height;
        cursor_top = shift - metrics.depth;
        width = width.max(metrics.width);
        placements.push((glyph_box, shift, metrics.width));
    }
    let mut items = Vec::with_capacity(placements.len() + 1);
    for (glyph_box, shift, glyph_width) in placements {
        items.push(positioned_math_box(
            glyph_box,
            Scaled::from_sp((width - glyph_width).raw() / 2),
            shift,
        ));
    }
    items.push(HItem::Kern(width));
    Ok(HBox::from_items(items))
}

fn positioned_math_box(boxed: HBox, x_offset: Scaled, shift: Scaled) -> HItem {
    HItem::Box {
        boxed: Box::new(boxed),
        x_offset,
        shift,
        advance: Scaled::ZERO,
    }
}

fn math_flow_box(boxed: HBox) -> HItem {
    let advance = boxed.width;
    HItem::Box {
        boxed: Box::new(boxed),
        x_offset: Scaled::ZERO,
        shift: Scaled::ZERO,
        advance,
    }
}

fn math_rule_box(width: Scaled, height: Scaled, depth: Scaled) -> HBox {
    HBox::from_items(vec![HItem::Rule {
        width,
        height,
        depth,
    }])
}

fn render_math_atom(
    atom: &rutex_math::MathAtom,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<Vec<HItem>> {
    let (boxed, italic_correction) =
        render_math_atom_box(atom, style, base_size, fonts, math_fonts, position)?;
    if atom.class == rutex_math::AtomClass::Op {
        let axis = math_metrics(style, base_size, fonts, math_fonts, position)?.axis_height;
        Ok(vec![math_flow_box(center_math_operator_box(boxed, axis))])
    } else {
        let mut items = boxed.items;
        if italic_correction != Scaled::ZERO {
            items.push(HItem::Kern(italic_correction));
        }
        Ok(items)
    }
}

fn render_math_atom_box(
    atom: &rutex_math::MathAtom,
    style: Style,
    base_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<(HBox, Scaled)> {
    let size = math_style_size(base_size, style);
    let (font_id, face, size) =
        resolve_math_font(atom.family, style, size, fonts, math_fonts, position)?;
    let code = if atom.class == rutex_math::AtomClass::Op
        && matches!(style, Style::Display | Style::DisplayCramped)
    {
        face.next_larger(atom.code).unwrap_or(atom.code)
    } else {
        atom.code
    };
    let items = render_math_resolved_glyph(font_id, &face, code, size, position)?;
    let italic_correction = items
        .iter()
        .filter_map(|item| match item {
            HItem::Glyph(glyph) => Some(glyph.italic_correction),
            _ => None,
        })
        .next()
        .unwrap_or(Scaled::ZERO);
    Ok((HBox::from_items(items), italic_correction))
}

fn center_math_operator_box(boxed: HBox, axis: Scaled) -> HBox {
    let intrinsic_center = Scaled::from_sp((boxed.height - boxed.depth).raw() / 2);
    let shift = axis - intrinsic_center;
    let width = boxed.width;
    HBox::from_items(vec![
        positioned_math_box(boxed, Scaled::ZERO, shift),
        HItem::Kern(width),
    ])
}

fn math_font_style(style: Style) -> MathFontStyle {
    match style {
        Style::Display | Style::DisplayCramped | Style::Text | Style::TextCramped => {
            MathFontStyle::Text
        }
        Style::Script | Style::ScriptCramped => MathFontStyle::Script,
        Style::ScriptScript | Style::ScriptScriptCramped => MathFontStyle::ScriptScript,
    }
}

fn resolve_math_font(
    family: u8,
    style: Style,
    _default_size: Scaled,
    fonts: &mut FontCatalog,
    math_fonts: &MathFontTable,
    position: Position,
) -> Result<(FontId, Arc<FontFace>, Scaled)> {
    let table_style = math_font_style(style);
    let Some(spec) = math_fonts.get(table_style, family) else {
        return Err(Error::at(
            format!(
                "math family {family} is not assigned to a font for {table_style:?}; use \\textfont, \\scriptfont, or \\scriptscriptfont"
            ),
            position,
        ));
    };
    resolve_font(fonts, spec, position)
}

fn render_math_resolved_glyph(
    font_id: FontId,
    face: &FontFace,
    code: u8,
    size: Scaled,
    position: Position,
) -> Result<Vec<HItem>> {
    let shaped = face
        .shape(&[code], size)
        .map_err(|error| Error::at(error.to_string(), position))?;
    Ok(shaped
        .into_iter()
        .map(|item| match item {
            ShapedItem::Glyph(glyph) => HItem::Glyph(sized_glyph(font_id, size, glyph)),
            ShapedItem::Kern(kern) => HItem::Kern(kern),
        })
        .collect())
}

fn sized_glyph(font: FontId, size: Scaled, shaped: crate::fonts::ShapedGlyph) -> Glyph {
    Glyph {
        code: shaped.code,
        font,
        size,
        width: shaped.metrics.width,
        height: shaped.metrics.height,
        depth: shaped.metrics.depth,
        italic_correction: shaped.metrics.italic_correction,
        shift: Scaled::ZERO,
    }
}

fn materialize_flow(
    flow: FlowBlock,
    fonts: &FontCatalog,
    shapes: &ShapeStore,
    workspace: &mut LineBreakWorkspace,
) -> Result<FlowSegment> {
    match flow {
        FlowBlock::Paragraph(job) => job
            .into_segment(fonts, shapes, workspace)
            .map(FlowSegment::Paragraph),
        FlowBlock::Prebroken(segment) => Ok(segment),
        FlowBlock::Display(display) => Ok(FlowSegment::Display(display)),
        FlowBlock::Vertical { material, vsize } => Ok(FlowSegment::Vertical { material, vsize }),
    }
}

struct PaginatedPage {
    page: Page,
    penalty: i32,
    inserts: Vec<(u8, BoxNode)>,
    insert_penalties: i32,
}

struct PendingInsert {
    spec: InsertSpec,
    content: VBox,
}

struct Paginator {
    pages: VecDeque<PaginatedPage>,
    items: Vec<VItem>,
    pending_inserts: Vec<PendingInsert>,
    carried_inserts: Vec<PendingInsert>,
    insert_penalties: i32,
    carried_insert_penalties: i32,
    last_badness: i32,
    params: LayoutParameters,
    used_extent: Scaled,
    last_depth: Option<Scaled>,
    pending_extra_gap: OrderedGlue,
    page_vsize: Scaled,
    content_width: Scaled,
    last_line_width: Scaled,
}

impl Paginator {
    fn new(params: LayoutParameters) -> Self {
        Self {
            pages: VecDeque::new(),
            items: Vec::new(),
            pending_inserts: Vec::new(),
            carried_inserts: Vec::new(),
            insert_penalties: 0,
            carried_insert_penalties: 0,
            last_badness: 0,
            params,
            used_extent: Scaled::ZERO,
            last_depth: None,
            pending_extra_gap: OrderedGlue::fixed(Scaled::ZERO),
            page_vsize: Scaled::ZERO,
            content_width: Scaled::ZERO,
            last_line_width: Scaled::ZERO,
        }
    }

    fn take_ready_page(&mut self) -> Option<PaginatedPage> {
        self.pages.pop_front()
    }

    fn page_dimension(&self, name: &str) -> Option<Scaled> {
        let (_, stretch, shrink) = page_glue_totals(&self.items);
        Some(match name {
            "pagegoal" => {
                if self.items.is_empty() {
                    Scaled::ZERO
                } else {
                    self.page_vsize
                }
            }
            "pagetotal" => self.used_extent,
            "pagedepth" => self.last_depth.unwrap_or(Scaled::ZERO),
            "pageshrink" => Scaled::from_sp(shrink.iter().sum()),
            "pagestretch" => Scaled::from_sp(stretch[0]),
            "pagefilstretch" => Scaled::from_sp(stretch[1]),
            "pagefillstretch" => Scaled::from_sp(stretch[2]),
            "pagefilllstretch" => Scaled::from_sp(stretch[3]),
            _ => return None,
        })
    }

    fn recompute_metrics(&mut self) {
        self.used_extent = self.items.iter().map(vitem_vertical_extent).sum();
        self.last_depth = self.items.iter().rev().find_map(vitem_box_depth);
        self.content_width = self
            .items
            .iter()
            .filter_map(vitem_horizontal_width)
            .max()
            .unwrap_or(Scaled::ZERO);
        self.last_line_width = self
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                VItem::HBox(line) => Some(line.width),
                _ => None,
            })
            .unwrap_or(Scaled::ZERO);
    }

    fn add_insert(&mut self, spec: InsertSpec, content: VBox, vsize: Scaled) {
        if self.page_vsize == Scaled::ZERO {
            self.page_vsize = vsize;
        }
        if spec.holding_inserts {
            self.insert_penalties = self
                .insert_penalties
                .saturating_add(spec.floating_penalty.max(0));
            self.carried_insert_penalties = self
                .carried_insert_penalties
                .saturating_add(spec.floating_penalty.max(0));
            self.carried_inserts.push(PendingInsert { spec, content });
            return;
        }
        self.pending_inserts.push(PendingInsert { spec, content });
        self.normalize_inserts();
        if self.insert_reserved_height() > self.page_vsize.max(Scaled::ZERO) {
            self.insert_penalties = self.insert_penalties.saturating_add(
                self.pending_inserts
                    .iter()
                    .map(|insert| insert.spec.floating_penalty.max(0))
                    .sum::<i32>(),
            );
            self.carried_insert_penalties = self.carried_insert_penalties.saturating_add(
                self.pending_inserts
                    .iter()
                    .map(|insert| insert.spec.floating_penalty.max(0))
                    .sum::<i32>(),
            );
            let moved = mem::take(&mut self.pending_inserts);
            self.carried_inserts.extend(moved);
        }
        self.break_overfull_pages();
    }

    fn normalize_inserts(&mut self) {
        let mut classes = Vec::new();
        for insert in &self.pending_inserts {
            if !classes.contains(&insert.spec.class) {
                classes.push(insert.spec.class);
            }
        }
        let pending = mem::take(&mut self.pending_inserts);
        let mut grouped: Vec<PendingInsert> = Vec::new();
        for class in classes {
            let mut matching = Vec::new();
            let mut width = Scaled::ZERO;
            let matching_inserts: Vec<_> = pending
                .iter()
                .filter(|insert| insert.spec.class == class)
                .collect();
            let Some(spec) = matching_inserts.first().map(|insert| insert.spec.clone()) else {
                continue;
            };
            let mut last_depth = None;
            for insert in matching_inserts {
                width = width.max(insert.content.width);
                if last_depth.is_some() {
                    matching.push(VItem::from_ordered_glue(OrderedGlue::fixed(Scaled::ZERO)));
                }
                matching.extend(insert.content.items.iter().cloned());
                last_depth = Some(insert.content.depth);
            }
            let combined = measure_vbox_items(matching, width);
            let limit = (spec.height.max(Scaled::ZERO) + combined.depth)
                .min(spec.height.max(Scaled::ZERO) + self.params.max_depth.max(Scaled::ZERO));
            if combined.height > limit && limit == Scaled::ZERO {
                self.carried_inserts.push(PendingInsert {
                    spec: spec.clone(),
                    content: combined,
                });
                self.insert_penalties = self
                    .insert_penalties
                    .saturating_add(spec.floating_penalty.max(0));
                self.carried_insert_penalties = self
                    .carried_insert_penalties
                    .saturating_add(spec.floating_penalty.max(0));
                continue;
            }
            if combined.height > limit {
                let node = vbox_to_box_node(
                    &combined,
                    BoxKind::Vertical,
                    Scaled::ZERO,
                    Scaled::ZERO,
                    combined.width,
                );
                let split = split_vbox_node(&node, limit, &self.params)
                    .expect("captured insert material converts to a vertical box");
                let top =
                    vbox_from_box_node(&split.top).expect("split result remains a vertical box");
                grouped.push(PendingInsert {
                    spec: spec.clone(),
                    content: top,
                });
                if let Some(remainder) = split.remainder {
                    let remainder = vbox_from_box_node(&remainder)
                        .expect("insert remainder remains a vertical box");
                    self.carried_inserts.push(PendingInsert {
                        spec: spec.clone(),
                        content: remainder,
                    });
                    self.insert_penalties = self
                        .insert_penalties
                        .saturating_add(spec.floating_penalty.max(0));
                    self.carried_insert_penalties = self
                        .carried_insert_penalties
                        .saturating_add(spec.floating_penalty.max(0));
                }
            } else {
                grouped.push(PendingInsert {
                    spec,
                    content: combined,
                });
            }
        }
        self.pending_inserts = grouped;
    }

    fn insert_reserved_height(&self) -> Scaled {
        let mut classes = Vec::new();
        for insert in &self.pending_inserts {
            if !classes.contains(&insert.spec.class) {
                classes.push(insert.spec.class);
            }
        }
        let mut total = 0_i128;
        for class in classes {
            let mut height = 0_i128;
            let mut count = 1000_i128;
            let mut skip = 0_i128;
            for insert in self
                .pending_inserts
                .iter()
                .filter(|insert| insert.spec.class == class)
            {
                height += i128::from((insert.content.height + insert.content.depth).raw());
                count = i128::from(insert.spec.count.max(0));
                skip = i128::from(insert.spec.skip.width.raw());
            }
            total += height * count / 1000 + skip;
        }
        Scaled::from_sp(total.clamp(0, i128::from(i64::MAX)) as i64)
    }

    fn effective_vsize(&self) -> Scaled {
        (self.page_vsize - self.insert_reserved_height()).max(Scaled::ZERO)
    }

    fn push_line(
        &mut self,
        line: HBox,
        gap_after: OrderedGlue,
        baseline_skip: OrderedGlue,
        vsize: Scaled,
        hsize: Scaled,
    ) {
        if let Some(previous_depth) = self.last_depth
            && previous_depth > NO_INTERLINE_DEPTH
        {
            let baseline_gap = baseline_skip.width - previous_depth - line.height;
            let interline = if baseline_gap < self.params.lineskiplimit {
                OrderedGlue::fixed(self.params.lineskip)
            } else {
                OrderedGlue {
                    width: baseline_gap,
                    ..baseline_skip
                }
            };
            let gap = interline.adding(self.pending_extra_gap);
            if gap.width != Scaled::ZERO
                || gap.stretch != Scaled::ZERO
                || gap.shrink != Scaled::ZERO
            {
                self.used_extent += gap.width;
                self.items.push(VItem::from_ordered_glue(gap));
            }
        }
        if self.last_depth.is_none() {
            self.page_vsize = vsize;
            if self.params.top_skip.width > line.height {
                let top_gap = self.params.top_skip.width - line.height;
                let glue = OrderedGlue {
                    width: top_gap,
                    ..self.params.top_skip
                };
                self.used_extent += glue.width;
                self.items.push(VItem::from_ordered_glue(glue));
            }
        }
        self.used_extent += line.height + line.depth;
        self.last_depth = Some(line.depth);
        let adjustments: Vec<VBox> = line
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Adjustment(boxed) if !boxed.items.is_empty() => Some((**boxed).clone()),
                _ => None,
            })
            .collect();
        self.items.push(VItem::HBox(line));
        for adjustment in adjustments {
            self.used_extent += adjustment.height + adjustment.depth;
            self.content_width = self.content_width.max(adjustment.width);
            self.items.push(VItem::VBox(adjustment));
        }
        self.pending_extra_gap = gap_after;
        self.content_width = self.content_width.max(hsize);
        self.last_line_width = self
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                VItem::HBox(line) => Some(line.width),
                _ => None,
            })
            .unwrap_or(Scaled::ZERO);
        self.break_overfull_pages();
    }

    fn push_alignment(
        &mut self,
        mut alignment: VBox,
        vsize: Scaled,
        hsize: Scaled,
        baseline_skip: Scaled,
    ) {
        let first_height = alignment.items.iter().find_map(vitem_box_height);
        let mut leading_gap = Scaled::ZERO;
        if let Some(previous_depth) = self.last_depth
            && previous_depth > NO_INTERLINE_DEPTH
            && let Some(height) = first_height
        {
            let baseline_gap = baseline_skip - previous_depth - height;
            let gap = if baseline_gap < self.params.lineskiplimit {
                self.params.lineskip
            } else {
                baseline_gap
            };
            if gap != Scaled::ZERO {
                alignment.items.insert(0, VItem::Glue(Glue::fixed(gap)));
                leading_gap = gap;
            }
        } else if self.last_depth.is_none() {
            self.page_vsize = vsize;
            if let Some(height) = first_height
                && self.params.top_skip.width > height
            {
                let top_gap = self.params.top_skip.width - height;
                let glue = OrderedGlue {
                    width: top_gap,
                    ..self.params.top_skip
                };
                alignment.items.insert(0, VItem::from_ordered_glue(glue));
                leading_gap = top_gap;
            }
        }
        self.used_extent += alignment.height + alignment.depth + leading_gap;
        self.last_depth = alignment.items.iter().rev().find_map(vitem_box_depth);
        self.content_width = self.content_width.max(hsize).max(alignment.width);
        self.last_line_width = alignment.width;
        self.items.extend(alignment.items);
        self.break_overfull_pages();
    }

    fn push_display(&mut self, display: DisplayBlock) {
        let trailing_gap = mem::replace(
            &mut self.pending_extra_gap,
            OrderedGlue::fixed(Scaled::ZERO),
        );
        if self.last_depth.is_some()
            && (trailing_gap.width != Scaled::ZERO
                || trailing_gap.stretch != Scaled::ZERO
                || trailing_gap.shrink != Scaled::ZERO)
        {
            self.used_extent += trailing_gap.width;
            self.items.push(VItem::from_ordered_glue(trailing_gap));
        }
        let threshold = if display.interrupted {
            self.last_line_width + display.short_extra
        } else {
            display.short_without_line
        };
        let short = display.formula_shift >= threshold;
        let above = if short {
            display.above_short_skip
        } else {
            display.above_skip
        };
        let below = if short {
            display.below_short_skip
        } else {
            display.below_skip
        };

        let interline_gap = self.last_depth.map(|previous_depth| {
            let baseline_gap = display.baseline_skip - previous_depth - display.rows[0].height;
            if baseline_gap < self.params.lineskiplimit {
                self.params.lineskip
            } else {
                baseline_gap
            }
        });
        if self.last_depth.is_none() {
            self.page_vsize = display.vsize;
            self.used_extent += self.params.top_skip.width;
            self.items
                .push(VItem::from_ordered_glue(self.params.top_skip));
        }
        self.items.push(VItem::Penalty(display.pre_penalty));
        self.used_extent += above.width;
        self.items.push(VItem::from_ordered_glue(above));
        if self.last_depth.is_some()
            && let Some(gap) = interline_gap
        {
            self.used_extent += gap;
            self.items
                .push(VItem::from_ordered_glue(OrderedGlue::fixed(gap)));
        }

        let row_count = display.rows.len();
        for (index, row) in display.rows.into_iter().enumerate() {
            if index > 0 {
                let gap = display.row_gaps[index - 1];
                self.items.push(VItem::Penalty(10_000));
                self.used_extent += gap.width;
                self.items.push(VItem::from_ordered_glue(gap));
            }
            let width = row.width;
            self.used_extent += row.height + row.depth;
            self.last_depth = Some(row.depth);
            self.content_width = self.content_width.max(width);
            self.items.push(VItem::HBox(row));
            if index + 1 == row_count {
                self.last_line_width = width;
            }
        }
        self.items.push(VItem::Penalty(display.post_penalty));
        self.used_extent += below.width;
        self.items.push(VItem::from_ordered_glue(below));
        self.pending_extra_gap = OrderedGlue::fixed(Scaled::ZERO);
        self.break_overfull_pages();
    }

    fn push_vertical_glue(&mut self, glue: OrderedGlue, vsize: Scaled) {
        if !self.items.iter().any(is_page_content) {
            self.discard_top_material();
            return;
        }
        if self.items.is_empty() {
            self.page_vsize = vsize;
        }
        self.flush_pending_gap();
        self.used_extent += glue.width;
        self.items.push(VItem::from_ordered_glue(glue));
        self.break_overfull_pages();
    }

    fn push_vertical_kern(&mut self, width: Scaled, vsize: Scaled) {
        if !self.items.iter().any(is_page_content) {
            self.discard_top_material();
            return;
        }
        if self.items.is_empty() {
            self.page_vsize = vsize;
        }
        self.flush_pending_gap();
        self.used_extent += width;
        self.items.push(VItem::Kern(width));
        self.break_overfull_pages();
    }

    fn push_vertical_rule(&mut self, width: Scaled, height: Scaled, depth: Scaled, vsize: Scaled) {
        if !self.items.iter().any(is_page_content) {
            self.discard_top_material();
        }
        if self.items.is_empty() {
            self.page_vsize = vsize;
        }
        self.flush_pending_gap();
        self.used_extent += height + depth;
        self.last_depth = Some(depth);
        self.content_width = self.content_width.max(width);
        self.items.push(VItem::Rule {
            width,
            height,
            depth,
        });
        self.break_overfull_pages();
    }

    fn push_vertical_penalty(&mut self, value: i32, vsize: Scaled) {
        if value <= FORCED_BREAK_PENALTY && !self.items.iter().any(is_page_content) {
            if !self.pending_inserts.is_empty() {
                self.publish_insert_only(value);
            } else {
                self.discard_top_material();
            }
            return;
        }
        if !self.items.iter().any(is_page_content) {
            self.discard_top_material();
            return;
        }
        if value <= FORCED_BREAK_PENALTY {
            if self.page_vsize == Scaled::ZERO {
                self.page_vsize = vsize;
            }
            self.items.push(VItem::Penalty(value));
            self.publish_at(self.items.len(), value, true);
            return;
        }
        if self.items.is_empty() {
            self.page_vsize = vsize;
        }
        self.items.push(VItem::Penalty(value));
    }

    fn discard_top_material(&mut self) {
        if !self.items.iter().any(is_page_content) {
            self.items.clear();
            self.used_extent = Scaled::ZERO;
            self.last_depth = None;
            self.content_width = Scaled::ZERO;
            self.last_line_width = Scaled::ZERO;
            self.pending_extra_gap = OrderedGlue::fixed(Scaled::ZERO);
        }
    }

    fn flush_pending_gap(&mut self) {
        let gap = mem::replace(
            &mut self.pending_extra_gap,
            OrderedGlue::fixed(Scaled::ZERO),
        );
        if gap.width == Scaled::ZERO && gap.stretch == Scaled::ZERO && gap.shrink == Scaled::ZERO {
            return;
        }
        self.used_extent += gap.width;
        self.items.push(VItem::from_ordered_glue(gap));
        self.break_overfull_pages();
    }

    fn push_vertical_whatsit(&mut self, whatsit: Whatsit) {
        self.items.push(VItem::Whatsit(Box::new(whatsit)));
    }

    fn break_overfull_pages(&mut self) {
        loop {
            if self.items.is_empty() || self.page_vsize == Scaled::ZERO {
                return;
            }
            let natural_height = self.used_extent - self.last_depth.unwrap_or(Scaled::ZERO);
            if natural_height <= self.effective_vsize() {
                return;
            }
            let Some((end, penalty)) = self.best_breakpoint() else {
                self.publish_at(self.items.len(), 0, true);
                continue;
            };
            self.publish_at(end, penalty, true);
        }
    }

    fn best_breakpoint(&self) -> Option<(usize, i32)> {
        let goal = self.effective_vsize();
        let mut best: Option<(i64, usize, i32)> = None;
        for (index, item) in self.items.iter().enumerate() {
            let (end, penalty, legal) = match item {
                VItem::Penalty(value) if *value < 10_000 => (index + 1, *value, true),
                VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Leader { .. } => {
                    let legal = index > 0 && is_nondiscardable(&self.items[index - 1]);
                    (index, 0, legal)
                }
                _ => (index, 0, false),
            };
            if !legal || end == 0 {
                continue;
            }
            let top = &self.items[..end];
            if !top.iter().any(is_page_content) {
                continue;
            }
            let (natural_height, stretch, shrink) = page_glue_totals(top);
            let badness = page_badness(natural_height, stretch, shrink, goal);
            let cost = i64::from(badness) + i64::from(penalty);
            if best.is_none_or(|(best_cost, _, _)| cost <= best_cost) {
                best = Some((cost, end, penalty));
            }
        }
        best.map(|(_, end, penalty)| (end, penalty))
    }

    fn publish_at(&mut self, end: usize, penalty: i32, justify: bool) {
        if end == 0 || end > self.items.len() {
            return;
        }
        if !self.items[..end].iter().any(is_page_content) {
            self.items.drain(..end);
            self.recompute_metrics();
            return;
        }
        let discard_break = matches!(
            self.items.get(end),
            Some(VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Leader { .. })
        );
        let mut remainder = self.items.split_off(end);
        if discard_break && !remainder.is_empty() {
            remainder.remove(0);
        }
        let mut top = mem::take(&mut self.items);
        let raw_depth = top
            .iter()
            .rev()
            .find_map(vitem_box_depth)
            .unwrap_or(Scaled::ZERO);
        let depth = raw_depth.min(self.params.max_depth.max(Scaled::ZERO));
        let natural_height = top.iter().map(vitem_vertical_extent).sum::<Scaled>() - depth;
        let goal = self.effective_vsize();
        let (_, stretch, shrink) = page_glue_totals(&top);
        self.last_badness = page_badness(natural_height, stretch, shrink, goal);
        let content_height = if justify {
            natural_height.max(goal)
        } else {
            natural_height
        };
        let shortfall = content_height - natural_height;
        if shortfall > Scaled::ZERO {
            stretch_vertical_glue(&mut top, shortfall);
        }
        let width = top
            .iter()
            .filter_map(vitem_horizontal_width)
            .max()
            .unwrap_or(self.content_width);
        let content = VBox {
            width,
            height: content_height,
            depth,
            items: top,
        };
        let inserts = self.take_page_inserts();
        self.pages.push_back(PaginatedPage {
            page: Page {
                width: PAGE_WIDTH,
                height: PAGE_HEIGHT,
                content,
                folio: None,
                folio_baseline: PAGE_HEIGHT - MARGIN - self.page_vsize - FOOTLINE_SKIP,
                hoffset: self.params.hoffset,
                voffset: self.params.voffset,
            },
            penalty,
            inserts,
            insert_penalties: mem::take(&mut self.insert_penalties),
        });
        self.pending_inserts = mem::take(&mut self.carried_inserts);
        self.insert_penalties = mem::take(&mut self.carried_insert_penalties);
        if let Some(first) = remainder.first()
            && let Some(height) = vitem_box_height(first)
            && self.params.top_skip.width > height
        {
            let top_gap = OrderedGlue {
                width: self.params.top_skip.width - height,
                ..self.params.top_skip
            };
            remainder.insert(0, VItem::from_ordered_glue(top_gap));
        }
        self.items = remainder;
        self.pending_extra_gap = OrderedGlue::fixed(Scaled::ZERO);
        self.recompute_metrics();
    }

    fn flush_remaining(&mut self) {
        self.break_overfull_pages();
        if !self.items.is_empty() {
            self.publish_at(self.items.len(), 0, false);
        } else if !self.pending_inserts.is_empty() {
            self.publish_insert_only(0);
        }
    }

    fn publish_insert_only(&mut self, penalty: i32) {
        if self.pending_inserts.is_empty() {
            return;
        }
        let inserts = self.take_page_inserts();
        self.pages.push_back(PaginatedPage {
            page: Page {
                width: PAGE_WIDTH,
                height: PAGE_HEIGHT,
                content: VBox {
                    width: Scaled::ZERO,
                    height: Scaled::ZERO,
                    depth: Scaled::ZERO,
                    items: Vec::new(),
                },
                folio: None,
                folio_baseline: PAGE_HEIGHT - MARGIN - self.page_vsize - FOOTLINE_SKIP,
                hoffset: self.params.hoffset,
                voffset: self.params.voffset,
            },
            penalty,
            inserts,
            insert_penalties: mem::take(&mut self.insert_penalties),
        });
        self.pending_inserts = mem::take(&mut self.carried_inserts);
        self.insert_penalties = mem::take(&mut self.carried_insert_penalties);
    }

    fn finish(mut self) -> Vec<Page> {
        self.flush_remaining();
        self.pages.into_iter().map(|ready| ready.page).collect()
    }
}

impl Paginator {
    fn take_page_inserts(&mut self) -> Vec<(u8, BoxNode)> {
        let mut classes = Vec::new();
        for insert in &self.pending_inserts {
            if !classes.contains(&insert.spec.class) {
                classes.push(insert.spec.class);
            }
        }
        let pending = mem::take(&mut self.pending_inserts);
        let mut result = Vec::new();
        for class in classes {
            let mut items = Vec::new();
            let mut width = Scaled::ZERO;
            for insert in pending.iter().filter(|insert| insert.spec.class == class) {
                width = width.max(insert.content.width);
                items.extend(insert.content.items.iter().cloned());
            }
            let combined = measure_vbox_items(items, width);
            result.push((
                class,
                vbox_to_box_node(
                    &combined,
                    BoxKind::Vertical,
                    Scaled::ZERO,
                    Scaled::ZERO,
                    combined.width,
                ),
            ));
        }
        result
    }
}

fn is_page_content(item: &VItem) -> bool {
    matches!(
        item,
        VItem::HBox(_)
            | VItem::VBox(_)
            | VItem::Rule { .. }
            | VItem::Positioned { .. }
            | VItem::Whatsit(_)
    )
}

fn is_nondiscardable(item: &VItem) -> bool {
    is_page_content(item) || matches!(item, VItem::Mark { .. })
}

fn vitem_box_depth(item: &VItem) -> Option<Scaled> {
    match item {
        VItem::HBox(line) => Some(line.depth),
        VItem::VBox(inner) => Some(inner.depth),
        VItem::Rule { depth, .. } => Some(*depth),
        VItem::Positioned { boxed, shift, .. } => {
            vitem_box_depth(boxed).map(|depth| depth - *shift)
        }
        _ => None,
    }
}

fn vitem_box_height(item: &VItem) -> Option<Scaled> {
    match item {
        VItem::HBox(line) => Some(line.height),
        VItem::VBox(inner) => Some(inner.height),
        VItem::Rule { height, .. } => Some(*height),
        VItem::Positioned { boxed, shift, .. } => vitem_box_height(boxed).map(|h| h + *shift),
        _ => None,
    }
}

fn vitem_horizontal_width(item: &VItem) -> Option<Scaled> {
    match item {
        VItem::HBox(line) => Some(line.width),
        VItem::VBox(inner) => Some(inner.width),
        VItem::Rule { width, .. } => Some(*width),
        VItem::Positioned {
            boxed, x_offset, ..
        } => vitem_horizontal_width(boxed).map(|width| width + *x_offset),
        _ => None,
    }
}

fn page_glue_totals(items: &[VItem]) -> (Scaled, [i64; 4], [i64; 4]) {
    let depth = items
        .iter()
        .rev()
        .find_map(vitem_box_depth)
        .unwrap_or(Scaled::ZERO);
    let total = items.iter().map(vitem_vertical_extent).sum::<Scaled>();
    let mut stretch = [0_i64; 4];
    let mut shrink = [0_i64; 4];
    for item in items {
        if let Some(glue) = item.glue() {
            stretch[usize::from(glue.stretch_order.rank())] =
                stretch[usize::from(glue.stretch_order.rank())].saturating_add(glue.stretch.raw());
            shrink[usize::from(glue.shrink_order.rank())] =
                shrink[usize::from(glue.shrink_order.rank())].saturating_add(glue.shrink.raw());
        }
    }
    (total - depth, stretch, shrink)
}

fn page_badness(height: Scaled, stretch: [i64; 4], shrink: [i64; 4], goal: Scaled) -> i32 {
    let difference = goal.raw() - height.raw();
    if difference == 0 {
        return 0;
    }
    let (total, order) = if difference > 0 {
        (0..4)
            .rev()
            .map(|rank| (stretch[rank], rank))
            .find(|(amount, _)| *amount > 0)
            .unwrap_or((0, 0))
    } else {
        let total = shrink.iter().sum::<i64>();
        (total, 0)
    };
    if total <= 0 {
        return 10_000;
    }
    if difference > 0 && order > 0 {
        return 0;
    }
    let ratio = difference as f64 / total as f64;
    if ratio < -1.0 {
        return 10_000;
    }
    ((100.0 * ratio.abs().powi(3)).round() as i64).clamp(0, 10_000) as i32
}

fn stretch_vertical_glue(items: &mut [VItem], shortfall: Scaled) {
    let Some(order) = (0..4)
        .rev()
        .find(|rank| component_total(items, true, *rank as u8) > 0)
    else {
        return;
    };
    let total_stretch = component_total(items, true, order as u8);
    if total_stretch == 0 {
        return;
    }

    let mut remaining_shortfall = shortfall.raw();
    let mut remaining_stretch = total_stretch;
    for item in items {
        let Some(glue) = item.glue() else {
            continue;
        };
        if glue.stretch <= Scaled::ZERO || glue.stretch_order.rank() != order as u8 {
            continue;
        }
        let stretch = glue.stretch.raw();
        let delta = if stretch == remaining_stretch {
            remaining_shortfall
        } else {
            (remaining_shortfall * stretch + remaining_stretch / 2) / remaining_stretch
        };
        if let Some(width) = vitem_glue_width_mut(item) {
            *width += Scaled::from_sp(delta);
        }
        remaining_shortfall -= delta;
        remaining_stretch -= stretch;
    }
}

fn fit_horizontal_glue(items: &mut [HItem], natural: Scaled, target: Scaled) {
    let difference = target.raw() - natural.raw();
    if difference == 0 {
        return;
    }
    let stretch = difference > 0;
    let Some(order) = (0..4)
        .rev()
        .find(|rank| horizontal_component_total(items, stretch, *rank as u8) > 0)
    else {
        return;
    };
    let total = horizontal_component_total(items, stretch, order as u8);
    if total == 0 {
        return;
    }
    // TeX stops shrinking at the glue's shrink limit and leaves the box overfull.
    let difference = if stretch {
        difference
    } else {
        difference.max(-total)
    };
    let mut remaining_difference = difference;
    let mut remaining_total = total;
    for item in items {
        let Some(glue) = item.glue() else {
            continue;
        };
        let (component, component_order) = if stretch {
            (glue.stretch.raw(), glue.stretch_order.rank())
        } else {
            (glue.shrink.raw(), glue.shrink_order.rank())
        };
        if component <= 0 || component_order != order as u8 {
            continue;
        }
        let delta = if component == remaining_total {
            remaining_difference
        } else {
            remaining_difference * component / remaining_total
        };
        if let Some(width) = hitem_glue_width_mut(item) {
            *width += Scaled::from_sp(delta);
        }
        remaining_difference -= delta;
        remaining_total -= component;
    }
}

fn horizontal_badness(items: &[HItem], natural: Scaled, target: Scaled) -> i32 {
    let difference = target.raw() - natural.raw();
    if difference == 0 {
        return 0;
    }
    let stretch = difference > 0;
    let Some(order) = (0..4)
        .rev()
        .find(|rank| horizontal_component_total(items, stretch, *rank as u8) > 0)
    else {
        return 10_000;
    };
    let total = horizontal_component_total(items, stretch, order as u8);
    if total <= 0 {
        return 10_000;
    }
    let ratio = difference as f64 / total as f64;
    if ratio < -1.0 {
        return 10_000;
    }
    ((100.0 * ratio.abs().powi(3)).round() as i64).clamp(0, 10_000) as i32
}

fn fit_vertical_glue(items: &mut [VItem], natural: Scaled, target: Scaled) {
    let difference = target.raw() - natural.raw();
    if difference > 0 {
        stretch_vertical_glue(items, Scaled::from_sp(difference));
        return;
    }
    if difference == 0 {
        return;
    }
    let Some(order) = (0..4)
        .rev()
        .find(|rank| component_total(items, false, *rank as u8) > 0)
    else {
        return;
    };
    let total = component_total(items, false, order as u8);
    if total == 0 {
        return;
    }
    let mut remaining = difference;
    let mut remaining_total = total;
    for item in items {
        let Some(glue) = item.glue() else {
            continue;
        };
        let component = glue.shrink.raw();
        if component <= 0 || glue.shrink_order.rank() != order as u8 {
            continue;
        }
        let delta = if component == remaining_total {
            remaining
        } else {
            remaining * component / remaining_total
        };
        if let Some(width) = vitem_glue_width_mut(item) {
            *width += Scaled::from_sp(delta);
        }
        remaining -= delta;
        remaining_total -= component;
    }
}

fn horizontal_component_total(items: &[HItem], stretch: bool, order: u8) -> i64 {
    items
        .iter()
        .filter_map(|item| {
            let glue = item.glue()?;
            if stretch && glue.stretch > Scaled::ZERO {
                (glue.stretch_order.rank() == order).then_some(glue.stretch.raw())
            } else if !stretch && glue.shrink > Scaled::ZERO {
                (glue.shrink_order.rank() == order).then_some(glue.shrink.raw())
            } else {
                None
            }
        })
        .sum()
}

fn component_total(items: &[VItem], stretch: bool, order: u8) -> i64 {
    items
        .iter()
        .filter_map(|item| {
            let glue = item.glue()?;
            if stretch && glue.stretch > Scaled::ZERO {
                (glue.stretch_order.rank() == order).then_some(glue.stretch.raw())
            } else if !stretch && glue.shrink > Scaled::ZERO {
                (glue.shrink_order.rank() == order).then_some(glue.shrink.raw())
            } else {
                None
            }
        })
        .sum()
}

fn hitem_glue_width_mut(item: &mut HItem) -> Option<&mut Scaled> {
    match item {
        HItem::Glue(glue) => Some(&mut glue.width),
        HItem::OrderedGlue(glue) => Some(&mut glue.width),
        HItem::Leader { glue, .. } => Some(&mut glue.width),
        _ => None,
    }
}

fn vitem_glue_width_mut(item: &mut VItem) -> Option<&mut Scaled> {
    match item {
        VItem::Glue(glue) => Some(&mut glue.width),
        VItem::OrderedGlue(glue) => Some(&mut glue.width),
        VItem::Leader { glue, .. } => Some(&mut glue.width),
        _ => None,
    }
}

/// Lays out events using default font lookup and layout parameters.
pub fn layout(events: &[Event]) -> Result<Document> {
    layout_with_options(events, &RenderOptions::default())
}

/// Lays out events with explicit font lookup options.
///
/// Parameter assignment events override default values as they are
/// encountered. Changed paragraph parameters take effect when the current
/// paragraph ends. All referenced fonts are loaded into the returned Document.
pub fn layout_with_options(events: &[Event], options: &RenderOptions) -> Result<Document> {
    let mut accumulator = LayoutAccumulator::new(options);
    for event in events {
        accumulator.push(event)?;
    }
    accumulator.finish()
}

struct HorizontalFrame {
    kind: BoxKind,
    size: Option<BoxSize>,
    inline: bool,
    shipout: bool,
    capture: Option<BoxCapture>,
    register: Option<(u8, bool)>,
    append: bool,
    insert: Option<Box<InsertSpec>>,
    detached: bool,
    builder: ParagraphBuilder,
    position: Position,
}

struct VerticalFrame {
    kind: BoxKind,
    size: Option<BoxSize>,
    inline: bool,
    shipout: bool,
    capture: Option<BoxCapture>,
    register: Option<(u8, bool)>,
    append: bool,
    insert: Option<Box<InsertSpec>>,
    detached: bool,
    builder: ParagraphBuilder,
    items: Vec<VItem>,
    used_extent: Scaled,
    last_depth: Option<Scaled>,
    first_height: Option<Scaled>,
    width: Scaled,
    prevgraf: i32,
    position: Position,
}

enum BoxFrame {
    Horizontal(HorizontalFrame),
    Vertical(VerticalFrame),
}

fn active_builder<'a>(frames: &'a [BoxFrame], root: &'a ParagraphBuilder) -> &'a ParagraphBuilder {
    match frames.last() {
        Some(BoxFrame::Horizontal(frame)) => &frame.builder,
        Some(BoxFrame::Vertical(frame)) => &frame.builder,
        None => root,
    }
}

fn active_builder_mut<'a>(
    frames: &'a mut [BoxFrame],
    root: &'a mut ParagraphBuilder,
) -> &'a mut ParagraphBuilder {
    match frames.last_mut() {
        Some(BoxFrame::Horizontal(frame)) => &mut frame.builder,
        Some(BoxFrame::Vertical(frame)) => &mut frame.builder,
        None => root,
    }
}

impl VerticalFrame {
    fn append_glue(&mut self, glue: OrderedGlue) {
        self.used_extent += glue.width;
        self.items.push(VItem::from_ordered_glue(glue));
        self.last_depth = None;
    }

    fn append_penalty(&mut self, value: i32) {
        self.items.push(VItem::Penalty(value));
    }

    fn append_kern(&mut self, value: Scaled) {
        self.used_extent += value;
        self.items.push(VItem::Kern(value));
        self.last_depth = None;
    }

    fn append_rule(&mut self, width: Scaled, height: Scaled, depth: Scaled) {
        self.first_height.get_or_insert(height);
        self.used_extent += height + depth;
        self.last_depth = Some(depth);
        self.width = self.width.max(width);
        self.items.push(VItem::Rule {
            width,
            height,
            depth,
        });
    }

    fn append_positioned(
        &mut self,
        boxed: VItem,
        x_offset: Scaled,
        shift: Scaled,
        settings: &LayoutSettings,
        params: &LayoutParameters,
    ) {
        let (width, height, depth) = match &boxed {
            VItem::HBox(line) => (line.width, line.height, line.depth),
            VItem::VBox(inner) => (inner.width, inner.height, inner.depth),
            _ => unreachable!("positioned boxes wrap horizontal or vertical boxes"),
        };
        if let Some(previous_depth) = self.last_depth
            && previous_depth > NO_INTERLINE_DEPTH
        {
            let baseline_gap = settings.baseline_skip - previous_depth - height;
            let gap = if baseline_gap < params.lineskiplimit {
                params.lineskip
            } else {
                baseline_gap
            };
            if gap != Scaled::ZERO {
                self.items.push(VItem::Glue(Glue::fixed(gap)));
                self.used_extent += gap;
            }
        }
        let shifted_height = height + shift;
        let shifted_depth = depth - shift;
        self.first_height.get_or_insert(shifted_height);
        self.used_extent += height + depth;
        self.last_depth = Some(shifted_depth);
        self.width = self.width.max(width + x_offset);
        self.items.push(VItem::Positioned {
            boxed: Box::new(boxed),
            x_offset,
            shift,
        });
    }

    fn append_leader(&mut self, glue: OrderedGlue, kind: LeaderKind, pattern: VItem) {
        let (height, depth) = match &pattern {
            VItem::HBox(line) => (line.height, line.depth),
            VItem::VBox(inner) => (inner.height, inner.depth),
            VItem::Rule { height, depth, .. } => (*height, *depth),
            _ => (Scaled::ZERO, Scaled::ZERO),
        };
        self.first_height.get_or_insert(height);
        self.used_extent += glue.width;
        self.last_depth = Some(depth);
        self.items.push(VItem::Leader {
            glue,
            kind,
            boxed: Box::new(pattern),
        });
    }

    fn recompute_metrics(&mut self) {
        self.used_extent = Scaled::ZERO;
        self.last_depth = None;
        self.first_height = None;
        self.width = Scaled::ZERO;
        for item in &self.items {
            match item {
                VItem::HBox(line) => {
                    self.first_height.get_or_insert(line.height);
                    self.used_extent += line.height + line.depth;
                    self.last_depth = Some(line.depth);
                    self.width = self.width.max(line.width);
                }
                VItem::VBox(inner) => {
                    self.first_height.get_or_insert(inner.height);
                    self.used_extent += inner.height + inner.depth;
                    self.last_depth = Some(inner.depth);
                    self.width = self.width.max(inner.width);
                }
                VItem::Glue(glue) => {
                    self.used_extent += glue.width;
                    self.last_depth = None;
                }
                VItem::OrderedGlue(glue) => {
                    self.used_extent += glue.width;
                    self.last_depth = None;
                }
                VItem::Leader { glue, .. } => {
                    self.used_extent += glue.width;
                }
                VItem::Penalty(_) => {}
                VItem::Mark { .. } | VItem::Whatsit(_) => {}
                VItem::Kern(width) => {
                    self.used_extent += *width;
                    self.last_depth = None;
                }
                VItem::Rule {
                    width,
                    height,
                    depth,
                } => {
                    self.first_height.get_or_insert(*height);
                    self.used_extent += *height + *depth;
                    self.last_depth = Some(*depth);
                    self.width = self.width.max(*width);
                }
                VItem::Positioned {
                    boxed,
                    x_offset,
                    shift,
                } => {
                    let (width, height, depth) = match boxed.as_ref() {
                        VItem::HBox(line) => (line.width, line.height, line.depth),
                        VItem::VBox(inner) => (inner.width, inner.height, inner.depth),
                        _ => (Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
                    };
                    self.first_height.get_or_insert(height + *shift);
                    self.used_extent += height + depth;
                    self.last_depth = Some(depth - *shift);
                    self.width = self.width.max(width + *x_offset);
                }
            }
        }
    }

    fn append_unboxed_nodes(&mut self, nodes: &NodeList) -> Result<()> {
        let root = BoxNode {
            kind: BoxKind::Vertical,
            width: Scaled::ZERO,
            height: Scaled::ZERO,
            depth: Scaled::ZERO,
            shift: Scaled::ZERO,
            x_offset: Scaled::ZERO,
            advance: Scaled::ZERO,
            list: nodes.clone(),
        };
        let content = vbox_from_box_node(&root)?;
        for item in content.items {
            match &item {
                VItem::HBox(line) => {
                    self.first_height.get_or_insert(line.height);
                    self.used_extent += line.height + line.depth;
                    self.last_depth = Some(line.depth);
                    self.width = self.width.max(line.width);
                }
                VItem::VBox(boxed) => {
                    self.first_height.get_or_insert(boxed.height);
                    self.used_extent += boxed.height + boxed.depth;
                    self.last_depth = Some(boxed.depth);
                    self.width = self.width.max(boxed.width);
                }
                VItem::Glue(glue) => {
                    self.used_extent += glue.width;
                    self.last_depth = None;
                }
                VItem::OrderedGlue(glue) => {
                    self.used_extent += glue.width;
                    self.last_depth = None;
                }
                VItem::Penalty(_) => {}
                VItem::Mark { .. } | VItem::Whatsit(_) => {}
                VItem::Kern(width) => {
                    self.used_extent += *width;
                    self.last_depth = None;
                }
                VItem::Rule {
                    width: rule_width,
                    height,
                    depth,
                } => {
                    self.first_height.get_or_insert(*height);
                    self.used_extent += *height + *depth;
                    self.last_depth = Some(*depth);
                    self.width = self.width.max(*rule_width);
                }
                VItem::Positioned {
                    boxed,
                    x_offset,
                    shift,
                } => {
                    let (box_width, height, depth) = match boxed.as_ref() {
                        VItem::HBox(line) => (line.width, line.height, line.depth),
                        VItem::VBox(inner) => (inner.width, inner.height, inner.depth),
                        _ => (Scaled::ZERO, Scaled::ZERO, Scaled::ZERO),
                    };
                    self.first_height.get_or_insert(height + *shift);
                    self.used_extent += height + depth;
                    self.last_depth = Some(depth - *shift);
                    self.width = self.width.max(box_width + *x_offset);
                }
                VItem::Leader { glue, boxed, .. } => {
                    self.used_extent += glue.width;
                    let pattern_height = match boxed.as_ref() {
                        VItem::HBox(line) => line.height,
                        VItem::VBox(inner) => inner.height,
                        VItem::Rule { height, .. } => *height,
                        _ => Scaled::ZERO,
                    };
                    let pattern_depth = match boxed.as_ref() {
                        VItem::HBox(line) => line.depth,
                        VItem::VBox(inner) => inner.depth,
                        VItem::Rule { depth, .. } => *depth,
                        _ => Scaled::ZERO,
                    };
                    self.first_height.get_or_insert(pattern_height);
                    self.last_depth = Some(pattern_depth);
                }
            }
            self.items.push(item);
        }
        Ok(())
    }

    fn append_line(&mut self, line: HBox, settings: &LayoutSettings, params: &LayoutParameters) {
        if let Some(previous_depth) = self.last_depth
            && previous_depth > NO_INTERLINE_DEPTH
        {
            let baseline_gap = settings.baseline_skip - previous_depth - line.height;
            let gap = if baseline_gap < params.lineskiplimit {
                params.lineskip
            } else {
                baseline_gap
            };
            if gap != Scaled::ZERO {
                self.items.push(VItem::Glue(Glue::fixed(gap)));
                self.used_extent += gap;
            }
        }
        self.first_height.get_or_insert(line.height);
        self.used_extent += line.height + line.depth;
        self.last_depth = Some(line.depth);
        self.width = self.width.max(line.width);
        self.items.push(VItem::HBox(line));
    }

    fn append_vbox(&mut self, boxed: VBox, settings: &LayoutSettings, params: &LayoutParameters) {
        if let Some(previous_depth) = self.last_depth
            && previous_depth > NO_INTERLINE_DEPTH
        {
            let baseline_gap = settings.baseline_skip - previous_depth - boxed.height;
            let gap = if baseline_gap < params.lineskiplimit {
                params.lineskip
            } else {
                baseline_gap
            };
            if gap != Scaled::ZERO {
                self.items.push(VItem::Glue(Glue::fixed(gap)));
                self.used_extent += gap;
            }
        }
        self.first_height.get_or_insert(boxed.height);
        self.used_extent += boxed.height + boxed.depth;
        self.last_depth = Some(boxed.depth);
        self.width = self.width.max(boxed.width);
        self.items.push(VItem::VBox(boxed));
    }

    fn finish_paragraph(
        &mut self,
        fonts: &mut FontCatalog,
        hyphenator: &Hyphenator,
        settings: &LayoutSettings,
        params: &LayoutParameters,
    ) -> Result<()> {
        let Some(paragraph) = self.builder.finish(
            settings,
            fonts,
            hyphenator,
            OrderedGlue::fixed(Scaled::ZERO),
            false,
        )?
        else {
            return Ok(());
        };
        let mut workspace = LineBreakWorkspace::default();
        let segment = paragraph.into_segment(fonts, &self.builder.shapes, &mut workspace)?;
        self.prevgraf = segment.lines.len() as i32;
        for line in segment.lines {
            self.append_line(line, settings, params);
        }
        Ok(())
    }

    fn into_vbox(mut self, box_max_depth: Scaled) -> VBox {
        let natural_height = if self.kind == BoxKind::VerticalTop {
            self.first_height.unwrap_or(Scaled::ZERO)
        } else {
            self.used_extent - self.last_depth.unwrap_or(Scaled::ZERO)
        };
        let natural_depth = if self.kind == BoxKind::VerticalTop {
            (self.used_extent - natural_height).max(Scaled::ZERO)
        } else {
            self.last_depth.unwrap_or(Scaled::ZERO)
        };
        let mut height = natural_height;
        let mut depth = natural_depth;
        if let Some(size) = self.size {
            let target = match size {
                BoxSize::To(value) => value,
                BoxSize::Spread(delta) => natural_height + delta,
            };
            fit_vertical_glue(&mut self.items, natural_height, target);
            if self.kind == BoxKind::VerticalTop {
                let old_total = height + depth;
                height = target;
                depth = (old_total - height).max(Scaled::ZERO);
            } else {
                height = target;
            }
        }
        let max_depth = box_max_depth.max(Scaled::ZERO);
        if depth > max_depth {
            height += depth - max_depth;
            depth = max_depth;
        }
        VBox {
            width: self.width,
            height,
            depth,
            items: self.items,
        }
    }
}

/// Incrementally accumulates semantic events into paragraph flows and pages.
pub struct LayoutAccumulator {
    fonts: FontCatalog,
    settings: LayoutSettings,
    layout_params: LayoutParameters,
    par_skip_glue: OrderedGlue,
    builder: ParagraphBuilder,
    frames: Vec<BoxFrame>,
    flows: Vec<FlowBlock>,
    settings_stack: Vec<LayoutSettings>,
    layout_params_stack: Vec<LayoutParameters>,
    par_skip_stack: Vec<OrderedGlue>,
    hyphenator: Hyphenator,
    after_display: bool,
    diagnostics: Vec<Diagnostic>,
    mag: u32,
    mag_stack: Vec<u32>,
    pending_shipout: bool,
    shipped_pages: Vec<Page>,
    shipped_whatsits: Vec<Whatsit>,
    box_registers: [Option<BoxNode>; 256],
    box_register_groups: Vec<Vec<(u8, Option<BoxNode>)>>,
    pending_stored_box: Option<(u8, BoxNode, bool, bool)>,
    pending_insert_box: Option<(InsertSpec, BoxNode)>,
    pending_motion: Option<(Scaled, Scaled)>,
    pending_leader: Option<LeaderKind>,
    leader_kind: Option<LeaderKind>,
    leader_result: Option<LeaderPattern>,
    last_badness: i32,
    last_prevgraf: i32,
    last_prevdepth: Scaled,
    paginator: Paginator,
    linebreak_workspace: LineBreakWorkspace,
    pending_marks: Vec<Vec<Token>>,
    previous_botmark: Option<Vec<Token>>,
    output_marks: Option<OutputMarks>,
    split_firstmark: Option<Vec<Token>>,
    split_botmark: Option<Vec<Token>>,
    output_inserts: Vec<(u8, BoxNode)>,
    output_insert_penalties: i32,
    output_enabled: bool,
}

#[derive(Clone, Default)]
struct OutputMarks {
    top: Option<Vec<Token>>,
    first: Option<Vec<Token>>,
    bot: Option<Vec<Token>>,
}

impl LayoutAccumulator {
    /// Creates an accumulator using explicit font lookup options.
    pub fn new(options: &RenderOptions) -> Self {
        let settings = LayoutSettings::default();
        Self {
            fonts: FontCatalog::new(options.clone()),
            settings,
            layout_params: LayoutParameters::default(),
            par_skip_glue: OrderedGlue::new(
                settings.par_skip,
                settings.par_skip_stretch,
                settings.par_skip_shrink,
            ),
            builder: ParagraphBuilder::new(),
            frames: Vec::new(),
            flows: Vec::new(),
            settings_stack: Vec::new(),
            layout_params_stack: Vec::new(),
            par_skip_stack: Vec::new(),
            hyphenator: Hyphenator::new(),
            after_display: false,
            diagnostics: Vec::new(),
            mag: 1000,
            mag_stack: Vec::new(),
            pending_shipout: false,
            shipped_pages: Vec::new(),
            shipped_whatsits: Vec::new(),
            box_registers: std::array::from_fn(|_| None),
            box_register_groups: Vec::new(),
            pending_stored_box: None,
            pending_insert_box: None,
            pending_motion: None,
            pending_leader: None,
            leader_kind: None,
            leader_result: None,
            last_badness: 0,
            last_prevgraf: 0,
            last_prevdepth: Scaled::from_sp(-65_536_000),
            paginator: Paginator::new(LayoutParameters::default()),
            linebreak_workspace: LineBreakWorkspace::default(),
            pending_marks: Vec::new(),
            previous_botmark: None,
            output_marks: None,
            split_firstmark: None,
            split_botmark: None,
            output_inserts: Vec::new(),
            output_insert_penalties: 0,
            output_enabled: false,
        }
    }

    pub(crate) fn take_ready_page(&mut self) -> Option<(Page, i32)> {
        let ready = self.paginator.take_ready_page()?;
        self.output_inserts = ready.inserts;
        self.output_insert_penalties = ready.insert_penalties;
        let marks = mem::take(&mut self.pending_marks);
        let top = self.previous_botmark.clone();
        let (first, bot) = if marks.is_empty() {
            (self.previous_botmark.clone(), self.previous_botmark.clone())
        } else {
            let first = marks.first().cloned();
            let bot = marks.last().cloned();
            self.previous_botmark = bot.clone();
            (first, bot)
        };
        self.output_marks = Some(OutputMarks { top, first, bot });
        Some((ready.page, ready.penalty))
    }

    pub(crate) fn take_ready_inserts(&mut self) -> Vec<(u8, BoxNode)> {
        mem::take(&mut self.output_inserts)
    }

    pub(crate) fn take_ready_insert_penalties(&self) -> i32 {
        self.output_insert_penalties
    }

    pub(crate) fn take_shipped_whatsits(&mut self) -> Vec<Whatsit> {
        mem::take(&mut self.shipped_whatsits)
    }

    pub(crate) fn query_tokens(&self, name: &str) -> Option<Vec<Token>> {
        match name {
            "splitfirstmark" => return self.split_firstmark.clone(),
            "splitbotmark" => return self.split_botmark.clone(),
            _ => {}
        }
        let marks = self.output_marks.as_ref()?;
        match name {
            "topmark" => marks.top.clone(),
            "firstmark" => marks.first.clone(),
            "botmark" => marks.bot.clone(),
            _ => None,
        }
    }

    pub(crate) fn flush_final_page(&mut self) -> Result<()> {
        if let Some(paragraph) = self.builder.finish(
            &self.settings,
            &mut self.fonts,
            &self.hyphenator,
            OrderedGlue::fixed(Scaled::ZERO),
            false,
        )? {
            self.flows.push(FlowBlock::Paragraph(paragraph));
        }
        self.flush_flows_to_paginator()?;
        self.paginator.flush_remaining();
        self.last_badness = self.paginator.last_badness;
        Ok(())
    }

    fn flush_flows_to_paginator(&mut self) -> Result<()> {
        self.paginator.params = self.layout_params;
        let flows = mem::take(&mut self.flows);
        for flow in flows {
            self.materialize_flow(flow)?;
        }
        Ok(())
    }

    fn materialize_flow(&mut self, flow: FlowBlock) -> Result<()> {
        let segment = materialize_flow(
            flow,
            &self.fonts,
            &self.builder.shapes,
            &mut self.linebreak_workspace,
        )?;
        self.feed_segment(segment);
        Ok(())
    }

    fn flush_flows_to_paginator_parallel(&mut self) -> Result<()> {
        self.paginator.params = self.layout_params;
        let flows = mem::take(&mut self.flows);
        let segments: Vec<Result<FlowSegment>> = if flows.len() >= PARALLEL_PARAGRAPH_THRESHOLD {
            flows
                .into_par_iter()
                .map_init(LineBreakWorkspace::default, |workspace, flow| {
                    materialize_flow(flow, &self.fonts, &self.builder.shapes, workspace)
                })
                .collect()
        } else {
            flows
                .into_iter()
                .map(|flow| {
                    materialize_flow(
                        flow,
                        &self.fonts,
                        &self.builder.shapes,
                        &mut self.linebreak_workspace,
                    )
                })
                .collect()
        };
        for segment in segments {
            self.feed_segment(segment?);
        }
        Ok(())
    }

    fn feed_segment(&mut self, segment: FlowSegment) {
        match segment {
            FlowSegment::Paragraph(segment) => {
                self.last_prevgraf = segment.lines.len() as i32;
                self.last_prevdepth = segment.lines.last().map_or(Scaled::ZERO, |line| line.depth);
                let last_line = segment.lines.len().saturating_sub(1);
                for (index, line) in segment.lines.into_iter().enumerate() {
                    self.paginator.push_line(
                        line,
                        if index == last_line {
                            segment.gap_after
                        } else {
                            OrderedGlue::fixed(Scaled::ZERO)
                        },
                        segment.baseline_skip,
                        segment.vsize,
                        segment.hsize,
                    );
                }
            }
            FlowSegment::Display(display) => self.paginator.push_display(display),
            FlowSegment::Vertical { material, vsize } => match material {
                VerticalMaterial::Glue(glue) => self.paginator.push_vertical_glue(glue, vsize),
                VerticalMaterial::Penalty(value) => {
                    self.paginator.push_vertical_penalty(value, vsize)
                }
                VerticalMaterial::Kern(width) => self.paginator.push_vertical_kern(width, vsize),
                VerticalMaterial::Rule {
                    width,
                    height,
                    depth,
                } => self
                    .paginator
                    .push_vertical_rule(width, height, depth, vsize),
                VerticalMaterial::Whatsit(whatsit) => {
                    self.paginator.push_vertical_whatsit(*whatsit)
                }
            },
        }
        self.last_badness = self.paginator.last_badness;
    }

    pub(crate) fn query_integer(&mut self, name: &str) -> Result<Option<i32>> {
        match name {
            "prevgraf" => {
                if let Some(BoxFrame::Vertical(frame)) = self.frames.last() {
                    return Ok(Some(frame.prevgraf));
                }
                let count = self.materialize_last_paragraph_metrics()?;
                Ok(Some(count))
            }
            "badness" => Ok(Some(self.last_badness)),
            _ => Ok(None),
        }
    }

    pub(crate) fn query_dimension(&mut self, name: &str) -> Result<Option<Scaled>> {
        match name {
            "prevdepth" => {
                if let Some(BoxFrame::Vertical(frame)) = self.frames.last() {
                    return Ok(Some(frame.last_depth.unwrap_or(Scaled::ZERO)));
                }
                self.materialize_last_paragraph_metrics()?;
                Ok(Some(self.last_prevdepth))
            }
            "pagegoal" | "pagetotal" | "pagedepth" | "pageshrink" | "pagestretch"
            | "pagefilstretch" | "pagefillstretch" | "pagefilllstretch" => {
                self.flush_flows_to_paginator()?;
                Ok(self.paginator.page_dimension(name))
            }
            _ => Ok(None),
        }
    }

    fn materialize_last_paragraph_metrics(&mut self) -> Result<i32> {
        let Some(index) = self
            .flows
            .iter()
            .rposition(|flow| matches!(flow, FlowBlock::Paragraph(_)))
        else {
            if let Some(FlowBlock::Prebroken(FlowSegment::Paragraph(segment))) = self.flows.last()
                && let Some(line) = segment.lines.last()
            {
                self.last_prevdepth = line.depth;
            }
            return Ok(self.last_prevgraf);
        };
        let FlowBlock::Paragraph(job) = self.flows.remove(index) else {
            unreachable!("selected flow is a paragraph");
        };
        let mut workspace = LineBreakWorkspace::default();
        let segment = job.into_segment(&self.fonts, &self.builder.shapes, &mut workspace)?;
        self.last_prevgraf = segment.lines.len() as i32;
        self.last_prevdepth = segment.lines.last().map_or(Scaled::ZERO, |line| line.depth);
        self.flows
            .insert(index, FlowBlock::Prebroken(FlowSegment::Paragraph(segment)));
        Ok(self.last_prevgraf)
    }

    fn save_box_register(&mut self, index: u8, global: bool) {
        if global {
            for group in &mut self.box_register_groups {
                group.retain(|(saved, _)| *saved != index);
            }
            return;
        }
        let Some(group) = self.box_register_groups.last_mut() else {
            return;
        };
        if group.iter().any(|(saved, _)| *saved == index) {
            return;
        }
        group.push((index, self.box_registers[usize::from(index)].clone()));
    }

    fn write_box_register(&mut self, index: u8, value: Option<BoxNode>, global: bool) {
        self.save_box_register(index, global);
        self.box_registers[usize::from(index)] = value;
    }

    fn use_box_register(&mut self, index: u8, clear: bool, global: bool) -> Option<BoxNode> {
        let node = self.box_registers[usize::from(index)].clone();
        if clear {
            self.write_box_register(index, None, global);
        }
        node
    }

    fn assign_box_dimension(
        &mut self,
        index: u8,
        field: crate::expand::BoxDimensionField,
        value: Scaled,
        global: bool,
    ) {
        self.save_box_register(index, global);
        let boxed = self.box_registers[usize::from(index)].get_or_insert_with(empty_box_node);
        match field {
            crate::expand::BoxDimensionField::Width => {
                boxed.width = value;
                if boxed.kind.is_horizontal() {
                    boxed.advance = value;
                }
            }
            crate::expand::BoxDimensionField::Height => boxed.height = value,
            crate::expand::BoxDimensionField::Depth => boxed.depth = value,
        }
    }

    fn finish_current_vertical_paragraph(&mut self) -> Result<()> {
        let settings = self.settings;
        if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
            frame.finish_paragraph(
                &mut self.fonts,
                &self.hyphenator,
                &settings,
                &self.layout_params,
            )?;
        }
        Ok(())
    }

    fn begin_box(&mut self, event: &BoxEvent) -> Result<()> {
        let (font, position, paragraph_glues, language) = {
            let builder = active_builder(&self.frames, &self.builder);
            (
                builder.font.clone(),
                builder.font_position,
                builder.paragraph_glues.clone(),
                builder.language,
            )
        };
        let mut builder = ParagraphBuilder::with_font(font, position);
        builder.space_skip = paragraph_glues.space_skip;
        builder.x_space_skip = paragraph_glues.x_space_skip;
        builder.paragraph_glues = paragraph_glues;
        builder.language = language;
        let shipout = mem::take(&mut self.pending_shipout);
        let frame = if event.kind.is_horizontal() {
            BoxFrame::Horizontal(HorizontalFrame {
                kind: event.kind,
                size: event.size,
                inline: event.inline,
                shipout,
                capture: None,
                register: None,
                append: false,
                insert: None,
                detached: false,
                builder,
                position: event.position,
            })
        } else {
            BoxFrame::Vertical(VerticalFrame {
                kind: event.kind,
                size: event.size,
                inline: event.inline,
                shipout,
                capture: None,
                register: None,
                append: false,
                insert: None,
                detached: false,
                builder,
                items: Vec::new(),
                used_extent: Scaled::ZERO,
                last_depth: None,
                first_height: None,
                width: Scaled::ZERO,
                prevgraf: 0,
                position: event.position,
            })
        };
        self.frames.push(frame);
        Ok(())
    }

    fn end_box(&mut self) -> Result<()> {
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| Error::at("unexpected end of box", Position::default()))?;
        let settings = self.settings;
        let box_max_depth = self.layout_params.box_max_depth;
        let mut box_badness = 0;
        let (mut node, inline, shipout, capture, register, append, insert, detached) = match frame {
            BoxFrame::Horizontal(mut frame) => {
                let boxed = frame.builder.finish_horizontal_box(
                    &settings,
                    &mut self.fonts,
                    &self.hyphenator,
                    frame.size,
                )?;
                box_badness = frame.builder.last_badness;
                let node =
                    hbox_to_box_node(frame.kind, &boxed, Scaled::ZERO, Scaled::ZERO, boxed.width);
                (
                    node,
                    frame.inline,
                    frame.shipout,
                    frame.capture.take(),
                    frame.register.take(),
                    frame.append,
                    frame.insert.take(),
                    frame.detached,
                )
            }
            BoxFrame::Vertical(mut frame) => {
                frame.finish_paragraph(
                    &mut self.fonts,
                    &self.hyphenator,
                    &settings,
                    &self.layout_params,
                )?;
                let kind = frame.kind;
                let inline = frame.inline;
                let shipout = frame.shipout;
                let capture = frame.capture.take();
                let register = frame.register.take();
                let append = frame.append;
                let insert = frame.insert.take();
                let detached = frame.detached;
                let boxed = frame.into_vbox(box_max_depth);
                let node = vbox_to_box_node(&boxed, kind, Scaled::ZERO, Scaled::ZERO, boxed.width);
                (
                    node, inline, shipout, capture, register, append, insert, detached,
                )
            }
        };
        self.last_badness = box_badness;
        if let Some(capture) = capture {
            capture.store(node.clone());
        }
        if detached {
            return Ok(());
        }
        if let Some((x_offset, shift)) = mem::take(&mut self.pending_motion) {
            node.x_offset += x_offset;
            node.shift += shift;
        }
        if let Some((index, global)) = register {
            if let Some(spec) = insert {
                self.pending_insert_box = Some((*spec, node));
            } else {
                self.pending_stored_box = Some((index, node, global, append));
            }
            return Ok(());
        }
        if self.pending_leader.take().is_some() {
            self.leader_result = Some(LeaderPattern::Box(node));
            return Ok(());
        }
        if shipout {
            return self.ship_box_node(node);
        }
        self.append_box_node(node, inline)?;
        if !inline && self.frames.is_empty() {
            if let Some(paragraph) = self.builder.finish(
                &self.settings,
                &mut self.fonts,
                &self.hyphenator,
                OrderedGlue::fixed(Scaled::ZERO),
                false,
            )? {
                self.flows.push(FlowBlock::Paragraph(paragraph));
            }
            self.after_display = false;
            self.settings.looseness = 0;
        }
        Ok(())
    }

    fn ship_box_node(&mut self, mut node: BoxNode) -> Result<()> {
        strip_node_list_whatsits(&mut node.list, &mut self.shipped_whatsits);
        let content = if node.kind.is_horizontal() {
            let line = hbox_from_box_node(&node)?;
            VBox {
                width: line.width,
                height: line.height,
                depth: line.depth,
                items: vec![VItem::HBox(line)],
            }
        } else {
            vbox_from_box_node(&node)?
        };
        self.shipped_pages.push(Page {
            width: PAGE_WIDTH,
            height: PAGE_HEIGHT,
            content,
            folio: None,
            folio_baseline: PAGE_HEIGHT - MARGIN - FOOTLINE_SKIP,
            hoffset: self.layout_params.hoffset,
            voffset: self.layout_params.voffset,
        });
        Ok(())
    }

    fn push_whatsit_event(&mut self, whatsit: Whatsit) -> Result<()> {
        if matches!(self.frames.last(), Some(BoxFrame::Vertical(_))) {
            let settings = self.settings;
            if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                frame.finish_paragraph(
                    &mut self.fonts,
                    &self.hyphenator,
                    &settings,
                    &self.layout_params,
                )?;
                frame.items.push(VItem::Whatsit(Box::new(whatsit)));
            }
            return Ok(());
        }
        if !self.frames.is_empty() || self.builder.has_content() {
            let settings = self.settings;
            let builder = active_builder_mut(&mut self.frames, &mut self.builder);
            builder.push_whatsit(whatsit, &mut self.fonts, &settings, &self.hyphenator)?;
            return Ok(());
        }
        self.flows.push(FlowBlock::Vertical {
            material: VerticalMaterial::Whatsit(Box::new(whatsit)),
            vsize: self.settings.vsize,
        });
        Ok(())
    }

    fn push_vertical_material(
        &mut self,
        material: VerticalMaterial,
        position: Position,
    ) -> Result<()> {
        if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
            let settings = self.settings;
            frame.finish_paragraph(
                &mut self.fonts,
                &self.hyphenator,
                &settings,
                &self.layout_params,
            )?;
            match material {
                VerticalMaterial::Glue(glue) => frame.append_glue(glue),
                VerticalMaterial::Penalty(value) => frame.append_penalty(value),
                VerticalMaterial::Kern(width) => frame.append_kern(width),
                VerticalMaterial::Rule {
                    width,
                    height,
                    depth,
                } => frame.append_rule(width, height, depth),
                VerticalMaterial::Whatsit(whatsit) => {
                    frame.items.push(VItem::Whatsit(whatsit));
                }
            }
            return Ok(());
        }
        if !self.frames.is_empty() {
            return Err(Error::at(
                "vertical material is not allowed inside a horizontal box",
                position,
            ));
        }
        if self.builder.has_content() {
            let gap_after = self.par_skip_glue;
            if let Some(paragraph) = self.builder.finish(
                &self.settings,
                &mut self.fonts,
                &self.hyphenator,
                gap_after,
                false,
            )? {
                self.flows.push(FlowBlock::Paragraph(paragraph));
            }
            self.after_display = false;
        }
        self.flows.push(FlowBlock::Vertical {
            material,
            vsize: self.settings.vsize,
        });
        if matches!(
            self.flows.last(),
            Some(FlowBlock::Vertical {
                material: VerticalMaterial::Penalty(value),
                ..
            }) if *value <= FORCED_BREAK_PENALTY
        ) {
            self.flush_flows_to_paginator()?;
        }
        Ok(())
    }

    fn append_box_node(&mut self, node: BoxNode, inline: bool) -> Result<()> {
        let settings = self.settings;
        if !inline && matches!(self.frames.last(), Some(BoxFrame::Vertical(_))) {
            if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                if node.x_offset != Scaled::ZERO || node.shift != Scaled::ZERO {
                    let (x_offset, shift) = (node.x_offset, node.shift);
                    let boxed = if node.kind.is_horizontal() {
                        VItem::HBox(hbox_from_box_node(&node)?)
                    } else {
                        VItem::VBox(vbox_from_box_node(&node)?)
                    };
                    frame.append_positioned(boxed, x_offset, shift, &settings, &self.layout_params);
                    return Ok(());
                }
                if node.kind.is_horizontal() {
                    frame.append_line(hbox_from_box_node(&node)?, &settings, &self.layout_params);
                } else {
                    frame.append_vbox(vbox_from_box_node(&node)?, &settings, &self.layout_params);
                }
            }
            return Ok(());
        }
        let builder = active_builder_mut(&mut self.frames, &mut self.builder);
        builder.push_box_node(node, &mut self.fonts, &settings, &self.hyphenator)
    }

    fn finish_leader(&mut self, glue: OrderedGlue) -> Result<()> {
        let pattern = self.leader_result.take().ok_or_else(|| {
            Error::at("leaders did not receive a box or rule", Position::default())
        })?;
        let kind = self.leader_kind.take().unwrap_or(LeaderKind::Leaders);
        if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
            let pattern = match pattern {
                LeaderPattern::Box(node) if node.kind.is_horizontal() => {
                    VItem::HBox(hbox_from_box_node(&node)?)
                }
                LeaderPattern::Box(node) => VItem::VBox(vbox_from_box_node(&node)?),
                LeaderPattern::Rule {
                    width,
                    height,
                    depth,
                } => VItem::Rule {
                    width,
                    height,
                    depth,
                },
            };
            frame.append_leader(glue, kind, pattern);
            return Ok(());
        }
        let pattern = match pattern {
            LeaderPattern::Box(node) if node.kind.is_horizontal() => HItem::Box {
                advance: node.advance.max(node.width),
                boxed: Box::new(hbox_from_box_node(&node)?),
                x_offset: node.x_offset,
                shift: node.shift,
            },
            LeaderPattern::Box(node) => HItem::VBox {
                advance: node.advance,
                boxed: Box::new(vbox_from_box_node(&node)?),
                x_offset: node.x_offset,
                shift: node.shift,
            },
            LeaderPattern::Rule {
                width,
                height,
                depth,
            } => HItem::Rule {
                width,
                height,
                depth,
            },
        };
        let settings = self.settings;
        let builder = active_builder_mut(&mut self.frames, &mut self.builder);
        builder.push_leader(
            glue,
            kind,
            pattern,
            &mut self.fonts,
            &settings,
            &self.hyphenator,
        )
    }

    fn remove_last_node(&mut self, kind: crate::expand::RemovedNodeKind) -> bool {
        use crate::expand::RemovedNodeKind;
        let matches_h = |item: &HItem| match kind {
            RemovedNodeKind::Glue => matches!(
                item,
                HItem::Glue(_) | HItem::OrderedGlue(_) | HItem::Leader { .. }
            ),
            RemovedNodeKind::Kern => matches!(item, HItem::Kern(_)),
            RemovedNodeKind::Penalty => matches!(item, HItem::Penalty(_)),
        };
        let matches_v = |item: &VItem| match kind {
            RemovedNodeKind::Glue => matches!(
                item,
                VItem::Glue(_) | VItem::OrderedGlue(_) | VItem::Leader { .. }
            ),
            RemovedNodeKind::Kern => matches!(item, VItem::Kern(_)),
            RemovedNodeKind::Penalty => matches!(item, VItem::Penalty(_)),
        };
        if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
            if frame.items.last().is_some_and(matches_v) {
                frame.items.pop();
                frame.recompute_metrics();
                return true;
            }
            return false;
        }
        if let Some(BoxFrame::Horizontal(frame)) = self.frames.last_mut() {
            if matches!(frame.builder.parts.last(), Some(ParagraphPart::Fixed(item)) if matches_h(item))
            {
                frame.builder.parts.pop();
                return true;
            }
            return false;
        }
        if matches!(self.builder.parts.last(), Some(ParagraphPart::Fixed(item)) if matches_h(item))
        {
            self.builder.parts.pop();
            return true;
        }
        let matches_material = |material: &VerticalMaterial| match kind {
            RemovedNodeKind::Glue => matches!(material, VerticalMaterial::Glue(_)),
            RemovedNodeKind::Kern => matches!(material, VerticalMaterial::Kern(_)),
            RemovedNodeKind::Penalty => matches!(material, VerticalMaterial::Penalty(_)),
        };
        if matches!(self.flows.last(), Some(FlowBlock::Vertical { material, .. }) if matches_material(material))
        {
            self.flows.pop();
            return true;
        }
        false
    }

    fn take_last_box(&mut self) -> Option<BoxNode> {
        if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
            let item = frame.items.pop()?;
            let boxed = match item {
                VItem::HBox(line) => hbox_to_box_node(
                    BoxKind::Horizontal,
                    &line,
                    Scaled::ZERO,
                    Scaled::ZERO,
                    line.width,
                ),
                VItem::VBox(inner) => vbox_to_box_node(
                    &inner,
                    BoxKind::Vertical,
                    Scaled::ZERO,
                    Scaled::ZERO,
                    inner.width,
                ),
                other => {
                    frame.items.push(other);
                    return None;
                }
            };
            frame.recompute_metrics();
            return Some(boxed);
        }
        let parts = if let Some(BoxFrame::Horizontal(frame)) = self.frames.last_mut() {
            &mut frame.builder.parts
        } else if self.frames.is_empty() {
            &mut self.builder.parts
        } else {
            return None;
        };
        let Some(ParagraphPart::Fixed(item)) = parts.last() else {
            return None;
        };
        let boxed = match item {
            HItem::Box {
                boxed,
                x_offset,
                shift,
                advance,
            } => hbox_to_box_node(BoxKind::Horizontal, boxed, *x_offset, *shift, *advance),
            HItem::VBox {
                boxed,
                x_offset,
                shift,
                advance,
            } => vbox_to_box_node(boxed, BoxKind::Vertical, *x_offset, *shift, *advance),
            _ => return None,
        };
        parts.pop();
        Some(boxed)
    }

    fn snapshot_current_nodes(&mut self) -> Result<NodeList> {
        let settings = self.settings;
        match self.frames.last_mut() {
            Some(BoxFrame::Horizontal(frame)) => {
                frame
                    .builder
                    .snapshot_nodes(&settings, &mut self.fonts, &self.hyphenator)
            }
            Some(BoxFrame::Vertical(frame)) => {
                let mut nodes = frame.items.iter().map(vitem_to_node).collect::<Vec<_>>();
                let current =
                    frame
                        .builder
                        .snapshot_nodes(&settings, &mut self.fonts, &self.hyphenator)?;
                nodes.extend(current.into_vec());
                Ok(NodeList::from_nodes(nodes))
            }
            None => self
                .builder
                .snapshot_nodes(&settings, &mut self.fonts, &self.hyphenator),
        }
    }

    fn show_lists(&mut self, position: Position, mode: Mode) -> Result<()> {
        let mode_name = match mode {
            Mode::Vertical => "vertical mode",
            Mode::InternalVertical => "internal vertical mode",
            Mode::Horizontal => "horizontal mode",
            Mode::RestrictedHorizontal => "restricted horizontal mode",
            Mode::Math { display: true } => "display math mode",
            Mode::Math { display: false } => "math mode",
        };
        let nodes = self.snapshot_current_nodes()?;
        let message = format!("{mode_name}; current list:\n{}", nodes.describe());
        self.diagnostics.push(Diagnostic {
            level: DiagnosticLevel::Message,
            position,
            message,
        });
        Ok(())
    }

    /// Processes one semantic event.
    pub fn push(&mut self, event: &Event) -> Result<()> {
        match event {
            Event::Character(character) => {
                active_builder_mut(&mut self.frames, &mut self.builder).push_character(*character)
            }
            Event::Space => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_space(1000, &mut self.fonts, &self.settings, &self.hyphenator)?;
            }
            Event::SpaceFactor(factor) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_space(*factor, &mut self.fonts, &self.settings, &self.hyphenator)?;
            }
            Event::ItalicCorrection => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_italic_correction(&mut self.fonts, &settings, &self.hyphenator)?;
            }
            Event::Hyphenation => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_hyphenation(&mut self.fonts, &self.settings, &self.hyphenator)?;
            }
            Event::Indent(width) => {
                let mut node = empty_box_node();
                node.width = *width;
                node.advance = *width;
                self.append_box_node(node, true)?;
            }
            Event::Paragraph => {
                if matches!(self.frames.last(), Some(BoxFrame::Vertical(_))) {
                    self.finish_current_vertical_paragraph()?;
                } else {
                    let gap_after = self.par_skip_glue;
                    if let Some(paragraph) = self.builder.finish(
                        &self.settings,
                        &mut self.fonts,
                        &self.hyphenator,
                        gap_after,
                        false,
                    )? {
                        self.flows.push(FlowBlock::Paragraph(paragraph));
                    }
                    self.after_display = false;
                    self.settings.looseness = 0;
                }
            }
            Event::LineBreak => {
                if !self.frames.is_empty() {
                    if matches!(self.frames.last(), Some(BoxFrame::Vertical(_))) {
                        self.finish_current_vertical_paragraph()?;
                    }
                } else {
                    if let Some(paragraph) = self.builder.finish(
                        &self.settings,
                        &mut self.fonts,
                        &self.hyphenator,
                        OrderedGlue::fixed(Scaled::ZERO),
                        false,
                    )? {
                        self.flows.push(FlowBlock::Paragraph(paragraph));
                        self.after_display = false;
                    }
                }
            }
            Event::Font(event) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.set_font(
                    event.spec.clone(),
                    event.position,
                    &mut self.fonts,
                    &settings,
                    &self.hyphenator,
                )?;
            }
            Event::Accent {
                accent,
                character,
                position,
            } => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_accent(
                    *accent,
                    *character,
                    *position,
                    &mut self.fonts,
                    &settings,
                    &self.hyphenator,
                )?;
            }
            Event::Math(event) => {
                if event.display {
                    if !self.frames.is_empty() {
                        let position = active_builder(&self.frames, &self.builder).font_position;
                        return Err(Error::at(
                            "display math inside a box is not supported yet",
                            position,
                        ));
                    }
                    let interrupted = self.builder.has_content();
                    if interrupted {
                        if let Some(paragraph) = self.builder.finish(
                            &self.settings,
                            &mut self.fonts,
                            &self.hyphenator,
                            OrderedGlue::fixed(Scaled::ZERO),
                            true,
                        )? {
                            self.flows.push(FlowBlock::Paragraph(paragraph));
                        }
                        self.after_display = false;
                    }
                    let params = self.layout_params;
                    let display = self.builder.render_display(
                        &event.list,
                        event.equation_number.as_ref(),
                        &event.fonts,
                        event.spacing,
                        &mut self.fonts,
                        &self.settings,
                        &params,
                        interrupted,
                        self.after_display,
                    )?;
                    self.flows.push(FlowBlock::Display(display));
                    self.after_display = true;
                } else {
                    let settings = self.settings;
                    let params = self.layout_params;
                    let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                    builder.push_math(
                        &event.list,
                        false,
                        &event.fonts,
                        event.spacing,
                        event.surround,
                        &params,
                        &mut self.fonts,
                        &settings,
                        &self.hyphenator,
                    )?;
                }
            }
            Event::BeginBox(event) => self.begin_box(event)?,
            Event::EndBox => self.end_box()?,
            Event::CaptureCurrentBox {
                capture,
                register,
                global,
                append,
                insert,
                detached,
            } => match self.frames.last_mut() {
                Some(BoxFrame::Horizontal(frame)) => {
                    frame.capture = Some(capture.clone());
                    frame.register = register.map(|index| (index, *global));
                    frame.append = *append;
                    frame.insert = insert.clone();
                    frame.detached = *detached;
                }
                Some(BoxFrame::Vertical(frame)) => {
                    frame.capture = Some(capture.clone());
                    frame.register = register.map(|index| (index, *global));
                    frame.append = *append;
                    frame.insert = insert.clone();
                    frame.detached = *detached;
                }
                None => {
                    return Err(Error::at(
                        "box capture has no active frame",
                        Position::default(),
                    ));
                }
            },
            Event::Rule(event) => {
                if self.pending_leader.take().is_some() {
                    self.leader_result = Some(LeaderPattern::Rule {
                        width: event.width,
                        height: event.height,
                        depth: event.depth,
                    });
                    return Ok(());
                }
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_rule(
                    event.width,
                    event.height,
                    event.depth,
                    &mut self.fonts,
                    &settings,
                    &self.hyphenator,
                )?;
            }
            Event::VerticalRule(event) => {
                if self.pending_leader.take().is_some() {
                    self.leader_result = Some(LeaderPattern::Rule {
                        width: event.width,
                        height: event.height,
                        depth: event.depth,
                    });
                    return Ok(());
                }
                self.push_vertical_material(
                    VerticalMaterial::Rule {
                        width: event.width,
                        height: event.height,
                        depth: event.depth,
                    },
                    event.position,
                )?;
            }
            Event::Kern { value, axis } => match axis {
                crate::expand::KernAxis::Vertical => self
                    .push_vertical_material(VerticalMaterial::Kern(*value), Position::default())?,
                crate::expand::KernAxis::Horizontal => {
                    let settings = self.settings;
                    let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                    builder.push_kern(*value, &mut self.fonts, &settings, &self.hyphenator)?;
                }
            },
            Event::Glue(event) if event.vertical => {
                self.push_vertical_material(
                    VerticalMaterial::Glue(event.glue),
                    Position::default(),
                )?;
            }
            Event::Glue(event) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_glue(event.glue, &mut self.fonts, &settings, &self.hyphenator)?;
            }
            Event::Alignment(event) => {
                if self.frames.is_empty()
                    && !self.builder.has_content()
                    && event.axis == AlignmentAxis::Horizontal
                {
                    self.flush_flows_to_paginator()?;
                    let node = materialize_alignment(event, &self.settings, &self.layout_params)?;
                    if let Ok(alignment) = vbox_from_box_node(&node) {
                        self.paginator.push_alignment(
                            alignment,
                            self.settings.vsize,
                            self.settings.hsize,
                            self.settings.baseline_skip,
                        );
                        return Ok(());
                    }
                }
                let starts_valign_paragraph = self.frames.is_empty()
                    && !self.builder.has_content()
                    && event.axis == AlignmentAxis::Vertical;
                if starts_valign_paragraph && self.settings.par_indent != Scaled::ZERO {
                    let mut indent = empty_box_node();
                    indent.width = self.settings.par_indent;
                    indent.advance = self.settings.par_indent;
                    self.builder.push_box_node(
                        indent,
                        &mut self.fonts,
                        &self.settings,
                        &self.hyphenator,
                    )?;
                }
                let inline = starts_valign_paragraph
                    || self.frames.last().map_or_else(
                        || self.builder.has_content(),
                        |frame| matches!(frame, BoxFrame::Horizontal(_)),
                    );
                let mut node = materialize_alignment(event, &self.settings, &self.layout_params)?;
                if let Some((x_offset, shift)) = mem::take(&mut self.pending_motion) {
                    node.x_offset += x_offset;
                    node.shift += shift;
                }
                self.append_box_node(node, inline)?;
            }
            Event::Whatsit(whatsit) => self.push_whatsit_event((**whatsit).clone())?,
            Event::Penalty { value, vertical } if *vertical => {
                self.push_vertical_material(
                    VerticalMaterial::Penalty(*value),
                    Position::default(),
                )?;
            }
            Event::Penalty { value, .. } => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_penalty(*value, &mut self.fonts, &settings, &self.hyphenator)?;
            }
            Event::MaterializedBox(node) => {
                let mut node = (**node).clone();
                if let Some((x_offset, shift)) = mem::take(&mut self.pending_motion) {
                    node.x_offset += x_offset;
                    node.shift += shift;
                }
                if self.pending_leader.take().is_some() {
                    self.leader_result = Some(LeaderPattern::Box(node));
                    return Ok(());
                }
                if mem::take(&mut self.pending_shipout) {
                    self.ship_box_node(node)?;
                } else {
                    let inline = self.frames.last().map_or_else(
                        || self.builder.has_content(),
                        |frame| matches!(frame, BoxFrame::Horizontal(_)),
                    );
                    self.append_box_node(node, inline)?;
                }
            }
            Event::SetBoxRegister { index, node } => {
                self.box_registers[usize::from(*index)] = Some((**node).clone());
            }
            Event::Mark { class, tokens } => {
                if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                    frame.items.push(VItem::Mark {
                        class: *class,
                        value: encode_tokens(tokens),
                    });
                } else {
                    self.pending_marks.push(tokens.clone());
                }
            }
            Event::UseBoxRegister {
                index,
                clear,
                unbox,
                global,
                inline,
            } => {
                let Some(mut node) = self.use_box_register(*index, *clear, *global) else {
                    return Ok(());
                };
                if *unbox {
                    let horizontal = node.kind.is_horizontal();
                    if horizontal {
                        let settings = self.settings;
                        let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                        builder.push_materialized_nodes(
                            &node.list,
                            &mut self.fonts,
                            &settings,
                            &self.hyphenator,
                        )?;
                    } else if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                        let settings = self.settings;
                        frame.finish_paragraph(
                            &mut self.fonts,
                            &self.hyphenator,
                            &settings,
                            &self.layout_params,
                        )?;
                        frame.append_unboxed_nodes(&node.list)?;
                    } else {
                        return Err(Error::at(
                            "vertical unboxing requires an internal vertical list",
                            Position::default(),
                        ));
                    }
                } else {
                    if let Some((x_offset, shift)) = mem::take(&mut self.pending_motion) {
                        node.x_offset += x_offset;
                        node.shift += shift;
                    }
                    if self.pending_leader.take().is_some() {
                        self.leader_result = Some(LeaderPattern::Box(node));
                        return Ok(());
                    }
                    if mem::take(&mut self.pending_shipout) {
                        self.ship_box_node(node)?;
                    } else {
                        self.append_box_node(node, *inline)?;
                    }
                }
            }
            Event::CopyBoxRegister {
                target,
                source,
                copy,
                global,
            } => {
                let node = self.use_box_register(*source, !*copy, *global);
                self.write_box_register(*target, node, *global);
            }
            Event::SplitBoxRegister {
                source,
                target,
                height,
                top,
                bottom,
                global,
            } => {
                if source == target {
                    return Err(Error::at(
                        "\\vsplit source and destination registers must differ",
                        Position::default(),
                    ));
                }
                let Some(node) = self.use_box_register(*source, true, *global) else {
                    return Err(Error::at(
                        "cannot split a void box register",
                        Position::default(),
                    ));
                };
                if node.kind.is_horizontal() {
                    return Err(Error::at(
                        "\\vsplit requires a vertical box register",
                        Position::default(),
                    ));
                }
                let split = split_vbox_node(&node, *height, &self.layout_params)?;
                self.split_firstmark = split.first_mark;
                self.split_botmark = split.bot_mark;
                top.store(split.top.clone());
                self.write_box_register(*target, Some(split.top), *global);
                if let Some(remainder) = split.remainder {
                    bottom.store(remainder.clone());
                    self.write_box_register(*source, Some(remainder), *global);
                }
            }
            Event::TakeLastBox(capture) => {
                if let Some(node) = self.take_last_box() {
                    capture.store(node);
                }
            }
            Event::AssignCapturedBox {
                index,
                capture,
                global,
            } => self.write_box_register(*index, capture.node(), *global),
            Event::RemoveLastNode(kind) => {
                let _ = self.remove_last_node(*kind);
            }
            Event::SetBoxDimension {
                index,
                field,
                value,
                global,
            } => self.assign_box_dimension(*index, *field, *value, *global),
            Event::SetNextBoxMotion { x_offset, shift } => {
                self.pending_motion = Some((*x_offset, *shift));
            }
            Event::BeginLeader(kind) => {
                self.pending_leader = Some(*kind);
                self.leader_kind = Some(*kind);
            }
            Event::EndLeader(glue) => self.finish_leader(**glue)?,
            Event::Adjustment(node) => {
                let boxed = vbox_from_box_node(node)?;
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.push_adjustment(boxed, &mut self.fonts, &settings, &self.hyphenator)?;
            }
            Event::MaterializedNodes { nodes, horizontal } => {
                if *horizontal {
                    let settings = self.settings;
                    let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                    builder.push_materialized_nodes(
                        nodes,
                        &mut self.fonts,
                        &settings,
                        &self.hyphenator,
                    )?;
                } else if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                    let settings = self.settings;
                    frame.finish_paragraph(
                        &mut self.fonts,
                        &self.hyphenator,
                        &settings,
                        &self.layout_params,
                    )?;
                    frame.append_unboxed_nodes(nodes)?;
                } else {
                    return Err(Error::at(
                        "vertical unboxing requires an internal vertical list",
                        Position::default(),
                    ));
                }
            }
            Event::BeginShipout => {
                if self.pending_shipout {
                    return Err(Error::at(
                        "nested \\shipout is not supported",
                        Position::default(),
                    ));
                }
                self.pending_shipout = true;
            }
            Event::EndShipout => {
                if self.pending_shipout {
                    return Err(Error::at(
                        "\\shipout did not receive a box",
                        Position::default(),
                    ));
                }
            }
            Event::ShowLists { position, mode } => self.show_lists(*position, *mode)?,
            Event::BeginGroup => {
                self.mag_stack.push(self.mag);
                self.settings_stack.push(self.settings);
                self.layout_params_stack.push(self.layout_params);
                self.par_skip_stack.push(self.par_skip_glue);
                self.box_register_groups.push(Vec::new());
                active_builder_mut(&mut self.frames, &mut self.builder).begin_group();
            }
            Event::EndGroup => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.end_group(&mut self.fonts, &settings, &self.hyphenator)?;
                if let Some(saved) = self.settings_stack.pop() {
                    self.settings = saved;
                }
                if let Some(saved) = self.layout_params_stack.pop() {
                    self.layout_params = saved;
                }
                if let Some(saved) = self.par_skip_stack.pop() {
                    self.par_skip_glue = saved;
                }
                if let Some(saved) = self.mag_stack.pop() {
                    self.mag = saved;
                }
                if let Some(group) = self.box_register_groups.pop() {
                    for (index, previous) in group.into_iter().rev() {
                        self.box_registers[usize::from(index)] = previous;
                    }
                }
                if let Some((index, node, global, append)) = self.pending_stored_box.take() {
                    let node = if append {
                        append_vbox_node(self.box_registers[usize::from(index)].as_ref(), node)
                    } else {
                        node
                    };
                    self.write_box_register(index, Some(node), global);
                }
                if let Some((spec, node)) = self.pending_insert_box.take()
                    && let Ok(content) = vbox_from_box_node(&node)
                {
                    self.paginator
                        .add_insert(spec, content, self.settings.vsize);
                }
            }
            Event::SetHSize(value) => self.settings.hsize = *value,
            Event::SetMag { value, global } => {
                self.mag = *value;
                if *global {
                    self.mag_stack.fill(*value);
                }
            }
            Event::SetParIndent(value) => self.settings.par_indent = *value,
            Event::SetOutputRoutine(installed) => {
                self.output_enabled |= *installed;
            }
            Event::SetBaselineSkip(value) => {
                self.settings.baseline_skip = *value;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.baseline_skip = OrderedGlue::fixed(*value);
            }
            Event::SetOrderedBaselineSkip(value) => {
                self.settings.baseline_skip = value.width;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.baseline_skip = **value;
            }
            Event::SetParSkip(value) => {
                self.settings.par_skip = value.width;
                self.settings.par_skip_stretch = value.stretch;
                self.settings.par_skip_shrink = value.shrink;
                self.par_skip_glue = OrderedGlue::from_glue(**value);
            }
            Event::SetOrderedParSkip(value) => {
                let finite = value.to_glue();
                self.settings.par_skip = finite.width;
                self.settings.par_skip_stretch = finite.stretch;
                self.settings.par_skip_shrink = finite.shrink;
                self.par_skip_glue = **value;
            }
            Event::SetVSize(value) => self.settings.vsize = *value,
            Event::SetTopSkip(value) => {
                self.layout_params.top_skip = OrderedGlue::fixed(*value);
            }
            Event::SetOrderedTopSkip(value) => self.layout_params.top_skip = **value,
            Event::SetSplitTopSkip(value) => self.layout_params.split_top_skip = **value,
            Event::SetLineSkip(value) => self.layout_params.lineskip = value.width,
            Event::SetLeftSkip(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.left_skip = **value;
            }
            Event::SetRightSkip(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.right_skip = **value;
            }
            Event::SetSpaceSkip(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.space_skip = **value;
                builder.space_skip = **value;
            }
            Event::SetXSpaceSkip(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.x_space_skip = **value;
                builder.x_space_skip = **value;
            }
            Event::SetParFillSkip(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.par_fill_skip = **value;
            }
            Event::SetHangIndent(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.hang_indent = *value;
            }
            Event::SetHangAfter(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.hang_after = *value;
            }
            Event::SetParshape(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.paragraph_glues.parshape = (**value).clone();
            }
            Event::SetLineSkipLimit(value) => self.layout_params.lineskiplimit = *value,
            Event::SetScriptSpace(value) => self.layout_params.script_space = *value,
            Event::SetBoxMaxDepth(value) => self.layout_params.box_max_depth = *value,
            Event::SetSplitMaxDepth(value) => self.layout_params.split_max_depth = *value,
            Event::SetMaxDepth(value) => self.layout_params.max_depth = *value,
            Event::SetHBadness(value) => self.layout_params.hbadness = *value,
            Event::SetVBadness(value) => self.layout_params.vbadness = *value,
            Event::SetHFuzz(value) => self.layout_params.hfuzz = *value,
            Event::SetVFuzz(value) => self.layout_params.vfuzz = *value,
            Event::SetOverfullRule(value) => self.layout_params.overfull_rule = *value,
            Event::SetHOffset(value) => self.layout_params.hoffset = *value,
            Event::SetVOffset(value) => self.layout_params.voffset = *value,
            Event::SetPrevdepth(value) => {
                self.last_prevdepth = *value;
                if let Some(BoxFrame::Vertical(frame)) = self.frames.last_mut() {
                    frame.last_depth = Some(*value);
                } else if self.frames.is_empty() && !self.paginator.items.is_empty() {
                    self.paginator.last_depth = Some(*value);
                }
            }
            Event::SetNullDelimiterSpace(value) => {
                self.layout_params.null_delimiter_space = *value;
            }
            Event::SetDelimiterShortfall(value) => {
                self.layout_params.delimiter_shortfall = *value;
            }
            Event::SetDelimiterFactor(value) => self.layout_params.delimiter_factor = *value,
            Event::SetBinOpPenalty(value) => self.layout_params.bin_op_penalty = *value,
            Event::SetRelPenalty(value) => self.layout_params.rel_penalty = *value,
            Event::SetDisplayWidth(value) => self.settings.display_width = Some(*value),
            Event::SetDisplayIndent(value) => self.settings.display_indent = Some(*value),
            Event::SetAboveDisplaySkip(value) => {
                self.settings.above_display_skip = **value;
                self.layout_params.above_display_skip = OrderedGlue::from_glue(**value);
            }
            Event::SetOrderedAboveDisplaySkip(value) => {
                self.settings.above_display_skip = value.to_glue();
                self.layout_params.above_display_skip = **value;
            }
            Event::SetAboveDisplayShortSkip(value) => {
                self.settings.above_display_short_skip = **value;
                self.layout_params.above_display_short_skip = OrderedGlue::from_glue(**value);
            }
            Event::SetOrderedAboveDisplayShortSkip(value) => {
                self.settings.above_display_short_skip = value.to_glue();
                self.layout_params.above_display_short_skip = **value;
            }
            Event::SetBelowDisplaySkip(value) => {
                self.settings.below_display_skip = **value;
                self.layout_params.below_display_skip = OrderedGlue::from_glue(**value);
            }
            Event::SetOrderedBelowDisplaySkip(value) => {
                self.settings.below_display_skip = value.to_glue();
                self.layout_params.below_display_skip = **value;
            }
            Event::SetBelowDisplayShortSkip(value) => {
                self.settings.below_display_short_skip = **value;
                self.layout_params.below_display_short_skip = OrderedGlue::from_glue(**value);
            }
            Event::SetOrderedBelowDisplayShortSkip(value) => {
                self.settings.below_display_short_skip = value.to_glue();
                self.layout_params.below_display_short_skip = **value;
            }
            Event::SetLinePenalty(value) => self.settings.line_penalty = *value,
            Event::SetHyphenPenalty(value) => self.settings.hyphen_penalty = *value,
            Event::SetExHyphenPenalty(value) => self.settings.ex_hyphen_penalty = *value,
            Event::SetPreDisplayPenalty(value) => self.settings.pre_display_penalty = *value,
            Event::SetPostDisplayPenalty(value) => self.settings.post_display_penalty = *value,
            Event::SetDisplayWidowPenalty(value) => {
                self.settings.display_widow_penalty = *value;
            }
            Event::SetSkewChar(event) => self.fonts.set_skew_char(&event.font, event.value),
            Event::SetHyphenChar(event) => self.fonts.set_hyphen_char(&event.font, event.value),
            Event::SetDefaultHyphenChar(value) => self.fonts.set_default_hyphen_char(*value),
            Event::SetDefaultSkewChar(value) => self.fonts.set_default_skew_char(*value),
            Event::SetFontDimen { spec, index, value } => {
                let (_, face, size) = resolve_font(&mut self.fonts, spec, Position::default())?;
                face.set_fontdimen(*index, size, *value);
            }
            Event::SetPretolerance(value) => self.settings.pretolerance = *value,
            Event::SetTolerance(value) => self.settings.tolerance = *value,
            Event::SetEmergencyStretch(value) => self.settings.emergency_stretch = *value,
            Event::SetAdjDemerits(value) => self.settings.adjacent_demerits = *value,
            Event::SetDoubleHyphenDemerits(value) => {
                self.settings.double_hyphen_demerits = *value;
            }
            Event::SetFinalHyphenDemerits(value) => {
                self.settings.final_hyphen_demerits = *value;
            }
            Event::SetLanguage(value) => {
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.language = *value;
            }
            Event::SetLeftHyphenMin(value) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.flush_run(&mut self.fonts, &settings, &self.hyphenator)?;
                self.settings.left_hyphen_min = *value;
            }
            Event::SetRightHyphenMin(value) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.flush_run(&mut self.fonts, &settings, &self.hyphenator)?;
                self.settings.right_hyphen_min = *value;
            }
            Event::SetLooseness(value) => self.settings.looseness = *value,
            Event::SetMuSkip { kind, value } => self.settings.math_spacing.set(*kind, *value),
            Event::HyphenationException(event) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.flush_run(&mut self.fonts, &settings, &self.hyphenator)?;
                self.hyphenator.set_exception_for_language(
                    event.language,
                    event.word.clone(),
                    event.points.clone(),
                );
            }
            Event::HyphenationPatterns(event) => {
                let settings = self.settings;
                let builder = active_builder_mut(&mut self.frames, &mut self.builder);
                builder.flush_run(&mut self.fonts, &settings, &self.hyphenator)?;
                self.hyphenator
                    .add_patterns_for_language(event.language, event.patterns.iter())
                    .map_err(|message| Error::at(message, Position::default()))?;
            }
        }
        if self.output_enabled && !self.flows.is_empty() {
            self.flush_flows_to_paginator()?;
        }
        self.paginator.params = self.layout_params;
        Ok(())
    }

    /// Finishes line breaking, pagination, and folio generation.
    pub fn finish(mut self) -> Result<Document> {
        if let Some(frame) = self.frames.last() {
            let position = match frame {
                BoxFrame::Horizontal(frame) => frame.position,
                BoxFrame::Vertical(frame) => frame.position,
            };
            return Err(Error::at("box body is still open", position));
        }
        if let Some(paragraph) = self.builder.finish(
            &self.settings,
            &mut self.fonts,
            &self.hyphenator,
            OrderedGlue::fixed(Scaled::ZERO),
            false,
        )? {
            self.flows.push(FlowBlock::Paragraph(paragraph));
        }
        let folio_font = self.builder.font.clone();
        self.flush_flows_to_paginator_parallel()?;
        let paginator = mem::replace(&mut self.paginator, Paginator::new(self.layout_params));
        let mut pages = paginator.finish();
        if let Some(spec) = folio_font {
            add_page_numbers(&mut pages, &mut self.fonts, &spec)?;
        }
        Ok(Document {
            pages,
            fonts: self.fonts,
            diagnostics: mem::take(&mut self.diagnostics),
            log: String::new(),
            mag: self.mag,
        })
    }

    /// Collects pages emitted by an explicit `\output` routine.
    pub(crate) fn finish_shipped(mut self) -> Result<Document> {
        if let Some(frame) = self.frames.last() {
            let position = match frame {
                BoxFrame::Horizontal(frame) => frame.position,
                BoxFrame::Vertical(frame) => frame.position,
            };
            return Err(Error::at("box body is still open", position));
        }
        if self.pending_shipout {
            return Err(Error::at(
                "\\shipout did not receive a box",
                Position::default(),
            ));
        }
        Ok(Document {
            pages: mem::take(&mut self.shipped_pages),
            fonts: self.fonts,
            diagnostics: mem::take(&mut self.diagnostics),
            log: String::new(),
            mag: self.mag,
        })
    }
}

fn add_page_numbers(pages: &mut [Page], fonts: &mut FontCatalog, spec: &FontSpec) -> Result<()> {
    let (font_id, face, size) = resolve_font(fonts, spec, Position::default())?;
    for (index, page) in pages.iter_mut().enumerate() {
        let digits = (index + 1).to_string();
        let items = shape_codes(&face, font_id, size, digits.as_bytes(), Position::default())?;
        page.folio = Some(HBox::from_items(items));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expand;
    use crate::fonts::RenderOptions;
    use crate::lexer;

    const PLAIN_SCRIPT_SPACE: Scaled = Scaled::from_sp(32_768);
    const PLAIN_LEADING: Scaled = Scaled::whole_points(12);
    const PLAIN_TOP_SKIP: Scaled = Scaled::whole_points(10);
    const PLAIN_MAX_LINE_WIDTH: Scaled = Scaled::from_sp(30_785_864);
    const PLAIN_LINESKIP: Scaled = Scaled::whole_points(1);
    const PLAIN_CATCODES: &str = concat!(
        "\\catcode`\\{=1 \\catcode`\\}=2 \\catcode`\\$=3 \\catcode`\\&=4 ",
        "\\catcode`\\#=6 \\catcode`\\^=7 \\catcode`\\_=8 ",
        "\\catcode`\\~=13 \\catcode`\\@=11 ",
    );

    const PLAIN_TEST_PRELUDE: &str = concat!(
        include_str!("../tests/fixtures/plain-test-format.tex"),
        r#"
\skewchar\teni='177 \skewchar\tensy='60
\tenrm "#,
    );

    fn layout_raw(source: &str) -> Result<Document> {
        let mut accumulator = LayoutAccumulator::new(&RenderOptions::default());
        accumulator.hyphenator = Hyphenator::plain_test_fixture();
        let mut diagnostics = crate::DiagnosticSink::new();
        expand::expand_source_into(
            source,
            &mut |event| accumulator.push(&event),
            &mut diagnostics,
        )?;
        let mut document = accumulator.finish()?;
        document.diagnostics.extend(diagnostics.into_entries());
        document
            .diagnostics
            .sort_by_key(|diagnostic| (diagnostic.position.line, diagnostic.position.column));
        Ok(document)
    }

    fn layout_source(source: &str) -> Result<Document> {
        layout_raw(&format!("{PLAIN_TEST_PRELUDE}{source}"))
    }

    fn plain_math_fonts() -> MathFontTable {
        let events = expand::expand_source(&format!("{PLAIN_TEST_PRELUDE}$x$")).unwrap();
        events
            .into_iter()
            .find_map(|event| match event {
                Event::Math(event) => Some(*event.fonts),
                _ => None,
            })
            .expect("the Plain test prelude defines math fonts")
    }

    fn horizontal_boxes(document: &Document) -> Vec<&HBox> {
        document
            .pages
            .iter()
            .flat_map(|page| page.content.items.iter())
            .filter_map(|item| match item {
                VItem::HBox(boxed) => Some(boxed),
                VItem::VBox(_)
                | VItem::Glue(_)
                | VItem::OrderedGlue(_)
                | VItem::Penalty(_)
                | VItem::Kern(_)
                | VItem::Rule { .. }
                | VItem::Positioned { .. }
                | VItem::Leader { .. }
                | VItem::Mark { .. }
                | VItem::Whatsit(_) => None,
            })
            .collect()
    }

    fn line_text(document: &Document, boxed: &HBox) -> String {
        let mut text = String::new();
        append_box_text(document, boxed, &mut text);
        text.trim_end().to_owned()
    }

    fn append_box_text(document: &Document, boxed: &HBox, text: &mut String) {
        for item in &boxed.items {
            match item {
                HItem::Glyph(glyph) => {
                    let face = document.fonts.face(glyph.font).unwrap();
                    let name = face
                        .type1
                        .encoding_entries()
                        .into_iter()
                        .find_map(|(code, name)| (code == glyph.code).then_some(name))
                        .unwrap_or("");
                    match name {
                        "ff" | "fi" | "fl" | "ffi" | "ffl" => text.push_str(name),
                        "hyphen" => text.push('-'),
                        "comma" => text.push(','),
                        "period" => text.push('.'),
                        "colon" => text.push(':'),
                        "semicolon" => text.push(';'),
                        "quoteright" => text.push('\''),
                        "exclam" => text.push('!'),
                        "question" => text.push('?'),
                        "zero" => text.push('0'),
                        "one" => text.push('1'),
                        "two" => text.push('2'),
                        "three" => text.push('3'),
                        "four" => text.push('4'),
                        "five" => text.push('5'),
                        "six" => text.push('6'),
                        "seven" => text.push('7'),
                        "eight" => text.push('8'),
                        "nine" => text.push('9'),
                        name if name.len() == 1 => text.push_str(name),
                        _ => text.push('?'),
                    }
                }
                HItem::Glue(_) => text.push(' '),
                HItem::OrderedGlue(_) => text.push(' '),
                HItem::Box { boxed, .. } => append_box_text(document, boxed, text),
                HItem::VBox { boxed, .. } => append_vbox_text(document, boxed, text),
                HItem::Kern(_)
                | HItem::Rule { .. }
                | HItem::Penalty(_)
                | HItem::Leader { .. }
                | HItem::Adjustment(_)
                | HItem::Whatsit(_)
                | HItem::Discretionary(_) => {}
            }
        }
    }

    fn append_vbox_text(document: &Document, boxed: &VBox, text: &mut String) {
        for item in &boxed.items {
            match item {
                VItem::HBox(line) => append_box_text(document, line, text),
                VItem::VBox(inner) => append_vbox_text(document, inner, text),
                VItem::Glue(_) => text.push(' '),
                VItem::OrderedGlue(_) => text.push(' '),
                VItem::Penalty(_) | VItem::Mark { .. } | VItem::Whatsit(_) => {}
                VItem::Kern(_) | VItem::Rule { .. } | VItem::Leader { .. } => {}
                VItem::Positioned { boxed, .. } => match boxed.as_ref() {
                    VItem::HBox(line) => append_box_text(document, line, text),
                    VItem::VBox(inner) => append_vbox_text(document, inner, text),
                    _ => {}
                },
            }
        }
    }

    fn collect_items<'a>(items: &'a [HItem], collected: &mut Vec<&'a HItem>) {
        for item in items {
            collected.push(item);
            if let HItem::Box { boxed, .. } = item {
                collect_items(&boxed.items, collected);
            }
        }
    }

    fn all_items(boxed: &HBox) -> Vec<&HItem> {
        let mut collected = Vec::new();
        collect_items(&boxed.items, &mut collected);
        collected
    }

    fn math_box_shifts(source: &str) -> Vec<Scaled> {
        let document = layout_source(source).unwrap();
        horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Box { shift, .. } | HItem::VBox { shift, .. } if *shift != Scaled::ZERO => {
                    Some(*shift)
                }
                _ => None,
            })
            .collect()
    }

    fn math_glyph_codes(source: &str) -> Vec<u8> {
        let document = layout_source(source).unwrap();
        horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph.code),
                _ => None,
            })
            .collect()
    }

    fn first_math_box(document: &Document) -> &HBox {
        let line = horizontal_boxes(document)[0];
        line.items
            .iter()
            .find_map(|item| match item {
                HItem::Box { boxed, .. } if !boxed.items.is_empty() => Some(boxed.as_ref()),
                _ => None,
            })
            .expect("expected a boxed math item")
    }

    fn top_level_box_positions(boxed: &HBox) -> Vec<(Scaled, Scaled)> {
        let mut x = Scaled::ZERO;
        let mut placed = Vec::new();
        for item in &boxed.items {
            match item {
                HItem::Kern(width) => x += *width,
                HItem::Glue(glue) => x += glue.width,
                HItem::OrderedGlue(glue) => x += glue.width,
                HItem::Glyph(glyph) => x += glyph.width,
                HItem::Rule { width, .. } => x += *width,
                HItem::Box { advance, .. } => {
                    placed.push((x, *advance));
                    x += *advance;
                }
                HItem::VBox { advance, .. } => {
                    placed.push((x, *advance));
                    x += *advance;
                }
                HItem::Leader { glue, .. } => x += glue.width,
                HItem::Adjustment(_) => {}
                HItem::Penalty(_) | HItem::Discretionary(_) | HItem::Whatsit(_) => {}
            }
        }
        placed
    }

    fn display_vertical_spacing(
        document: &Document,
        width: Scaled,
    ) -> ((i32, Glue, Option<Glue>), (i32, Glue)) {
        let page = &document.pages[0];
        let index = page
            .content
            .items
            .iter()
            .position(|item| {
                matches!(item, VItem::HBox(boxed) if boxed.width == width
                    && boxed.items.iter().any(|item| matches!(item, HItem::Box { .. })))
            })
            .expect("display row was placed in the page");
        let penalty_index = page.content.items[..index]
            .iter()
            .rposition(|item| matches!(item, VItem::Penalty(_)))
            .expect("display has a pre-display penalty");
        let VItem::Penalty(pre) = page.content.items[penalty_index] else {
            unreachable!("penalty index points at a penalty");
        };
        let glues: Vec<Glue> = page.content.items[penalty_index + 1..index]
            .iter()
            .filter_map(|item| match item {
                VItem::Glue(glue) => Some(*glue),
                _ => None,
            })
            .collect();
        let above = glues[0];
        let interline = glues.get(1).copied();
        let post = page.content.items[index + 1..]
            .iter()
            .find_map(|item| match item {
                VItem::Penalty(value) => Some(*value),
                _ => None,
            })
            .expect("display has a post-display penalty");
        let below = page.content.items[index + 1..]
            .iter()
            .find_map(|item| match item {
                VItem::Glue(glue) => Some(*glue),
                _ => None,
            })
            .expect("display has glue below it");
        ((pre, above, interline), (post, below))
    }

    fn lines(document: &Document) -> Vec<String> {
        horizontal_boxes(document)
            .into_iter()
            .map(|boxed| line_text(document, boxed))
            .collect()
    }

    fn baseline_distances(page: &Page) -> Vec<Scaled> {
        let mut distances = Vec::new();
        let mut previous_depth = None;
        let mut vertical_gap = Scaled::ZERO;
        for item in &page.content.items {
            match item {
                VItem::Glue(glue) => vertical_gap = glue.width,
                VItem::OrderedGlue(glue) => vertical_gap = glue.width,
                VItem::HBox(boxed) => {
                    if let Some(depth) = previous_depth {
                        distances.push(vertical_gap + depth + boxed.height);
                    }
                    previous_depth = Some(boxed.depth);
                }
                VItem::VBox(boxed) => {
                    if let Some(depth) = previous_depth {
                        distances.push(vertical_gap + depth + boxed.height);
                    }
                    previous_depth = Some(boxed.depth);
                }
                VItem::Penalty(_) => {}
                VItem::Kern(width) => vertical_gap += *width,
                VItem::Rule {
                    width,
                    height,
                    depth,
                } => {
                    let _ = width;
                    if let Some(dep) = previous_depth {
                        distances.push(vertical_gap + dep + *height);
                    }
                    previous_depth = Some(*depth);
                }
                VItem::Positioned { boxed, .. } => {
                    if let VItem::HBox(boxed) = boxed.as_ref() {
                        if let Some(dep) = previous_depth {
                            distances.push(vertical_gap + dep + boxed.height);
                        }
                        previous_depth = Some(boxed.depth);
                    }
                }
                VItem::Leader { glue, .. } => vertical_gap += glue.width,
                VItem::Mark { .. } | VItem::Whatsit(_) => {}
            }
        }
        distances
    }

    #[test]
    fn plain_test_prelude_selects_computer_modern_roman() {
        let document = layout_source("Hello").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let glyph = boxed
            .items
            .iter()
            .find_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph),
                _ => None,
            })
            .unwrap();

        assert_eq!(document.fonts.len(), 1);
        assert_eq!(
            document.fonts.face(glyph.font).unwrap().logical_name(),
            "cmr10"
        );
        assert_eq!(glyph.size, Scaled::whole_points(10));
        assert_eq!(line_text(&document, boxed), "Hello");
    }

    #[test]
    fn core_starts_without_a_current_font_or_math_fallbacks() {
        let error = layout_raw(&format!("{PLAIN_CATCODES}Hello")).unwrap_err();
        assert!(error.message().contains("no font selected"));

        let blank = layout_raw("").unwrap();
        assert!(blank.fonts.is_empty());
        assert!(blank.pages.is_empty());

        let math_error =
            layout_raw(&format!("{PLAIN_CATCODES}\\font\\teni=cmmi10\\teni $x$")).unwrap_err();
        assert!(
            math_error
                .message()
                .contains("math family 1 is not assigned to a font")
        );
    }

    #[test]
    fn lays_out_inline_math_with_math_italic_and_atom_spacing() {
        let document = layout_source("value $x+y$ end").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let font_names: Vec<&str> = boxed
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => {
                    Some(document.fonts.face(glyph.font).unwrap().logical_name())
                }
                _ => None,
            })
            .collect();
        assert!(font_names.contains(&"cmmi10"));
        assert!(font_names.contains(&"cmr10"));

        let four_mu = Scaled::from_sp(Scaled::whole_points(10).raw() * 4 / 18);
        let spacing = boxed
            .items
            .iter()
            .filter(
                |item| matches!(item, HItem::Glue(glue) if (glue.width.raw() - four_mu.raw()).abs() <= 2),
            )
            .count();
        assert_eq!(spacing, 2);
    }

    #[test]
    fn left_right_uses_small_delimiters_for_short_formulas() {
        let document = layout_source("$\\left(x+y\\right)$").unwrap();
        let glyphs: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    document.fonts.face(glyph.font).unwrap().logical_name(),
                    glyph.code,
                )),
                _ => None,
            })
            .collect();

        assert!(glyphs.contains(&("cmr10", b'(')));
        assert!(glyphs.contains(&("cmr10", b')')));
        assert!(!glyphs.iter().any(|(font, _)| *font == "cmex10"));
    }

    #[test]
    fn left_right_grows_cmex_delimiters_for_tall_fractions() {
        let document = layout_source("$\\displaystyle\\left({a\\over b}\\right)$").unwrap();
        let codes: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if document.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                {
                    Some(glyph.code)
                }
                _ => None,
            })
            .collect();

        assert!(!codes.is_empty());
        assert!(
            codes
                .iter()
                .all(|code| [0, 1, 16, 17, 18, 19, 32, 33, 48, 49, 64, 65, 66, 67].contains(code))
        );
    }

    #[test]
    fn left_right_assembles_extensible_delimiter_recipes() {
        let mut body = "x".to_owned();
        for _ in 0..40 {
            body = format!("\\overline{{{body}}}");
        }
        let document = layout_source(&format!("$\\left({body}\\right)$")).unwrap();
        let codes: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if document.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                {
                    Some(glyph.code)
                }
                _ => None,
            })
            .collect();

        assert!(codes.contains(&48));
        assert!(codes.contains(&64));
        assert!(codes.contains(&49));
        assert!(codes.contains(&65));
    }

    #[test]
    fn braces_use_top_middle_bottom_and_repeat_recipe_pieces() {
        let mut body = "x".to_owned();
        for _ in 0..40 {
            body = format!("\\overline{{{body}}}");
        }
        let document = layout_source(&format!("$\\left\\{{{body}\\right\\}}$")).unwrap();
        let codes: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if document.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                {
                    Some(glyph.code)
                }
                _ => None,
            })
            .collect();

        assert!(codes.contains(&56));
        assert!(codes.contains(&58));
        assert!(codes.contains(&60));
        assert!(codes.contains(&62));
        assert!(codes.contains(&57));
        assert!(codes.contains(&59));
        assert!(codes.contains(&61));
    }

    #[test]
    fn middle_delimiter_uses_small_glyph_or_extensible_bar() {
        let short = layout_source("$\\left(x\\middle|y\\right)$").unwrap();
        let short_glyphs: Vec<_> = horizontal_boxes(&short)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    short.fonts.face(glyph.font).unwrap().logical_name(),
                    glyph.code,
                )),
                _ => None,
            })
            .collect();
        assert!(short_glyphs.contains(&("cmsy10", 106)));

        let tall = layout_source("$\\displaystyle\\left({a\\over b}\\middle|{c\\over d}\\right)$")
            .unwrap();
        let tall_codes: Vec<_> = horizontal_boxes(&tall)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if tall.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                {
                    Some(glyph.code)
                }
                _ => None,
            })
            .collect();
        assert!(tall_codes.contains(&12));
    }

    #[test]
    fn chooses_math_fonts_from_packed_family_and_code() {
        let document =
            layout_source("$\\alpha\\beta+\\sum\\le\\infty$ + $\\mathchar\"0231$").unwrap();
        let glyphs: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    document.fonts.face(glyph.font).unwrap().logical_name(),
                    glyph.code,
                )),
                _ => None,
            })
            .collect();

        assert!(glyphs.contains(&("cmmi10", 0x0b)));
        assert!(glyphs.contains(&("cmmi10", 0x0c)));
        assert!(glyphs.contains(&("cmex10", 0x50)));
        assert!(glyphs.contains(&("cmsy10", 0x14)));
        assert_eq!(
            glyphs
                .iter()
                .filter(|(font, code)| *font == "cmsy10" && *code == 0x31)
                .count(),
            2
        );
    }

    #[test]
    fn reads_math_parameters_from_symbol_and_extension_fontdimens() {
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let math_fonts = plain_math_fonts();
        let size = Scaled::whole_points(10);
        let metrics = math_metrics(
            Style::Text,
            size,
            &mut fonts,
            &math_fonts,
            Position::default(),
        )
        .unwrap();
        let (_, symbol) = fonts.load("cmsy10").unwrap();
        let (_, extension) = fonts.load("cmex10").unwrap();
        let symbol_size = symbol.design_size();
        let extension_size = extension.design_size();

        assert_eq!(
            metrics.axis_height,
            symbol.fontdimen(22, symbol_size).unwrap()
        );
        assert_eq!(metrics.x_height, symbol.fontdimen(5, symbol_size).unwrap());
        assert_eq!(metrics.num1, symbol.fontdimen(8, symbol_size).unwrap());
        assert_eq!(metrics.num2, symbol.fontdimen(9, symbol_size).unwrap());
        assert_eq!(metrics.num3, symbol.fontdimen(10, symbol_size).unwrap());
        assert_eq!(metrics.denom1, symbol.fontdimen(11, symbol_size).unwrap());
        assert_eq!(metrics.denom2, symbol.fontdimen(12, symbol_size).unwrap());
        assert_eq!(metrics.sup1, symbol.fontdimen(13, symbol_size).unwrap());
        assert_eq!(metrics.sup2, symbol.fontdimen(14, symbol_size).unwrap());
        assert_eq!(metrics.sup3, symbol.fontdimen(15, symbol_size).unwrap());
        assert_eq!(metrics.sub1, symbol.fontdimen(16, symbol_size).unwrap());
        assert_eq!(metrics.sub2, symbol.fontdimen(17, symbol_size).unwrap());
        assert_eq!(metrics.sup_drop, symbol.fontdimen(18, symbol_size).unwrap());
        assert_eq!(metrics.sub_drop, symbol.fontdimen(19, symbol_size).unwrap());
        assert_eq!(
            metrics.rule_thickness,
            extension.fontdimen(8, extension_size).unwrap()
        );
        assert_eq!(
            metrics.big_op_spacing1,
            extension.fontdimen(9, extension_size).unwrap()
        );
        assert_eq!(
            metrics.big_op_spacing2,
            extension.fontdimen(10, extension_size).unwrap()
        );
        assert_eq!(
            metrics.big_op_spacing3,
            extension.fontdimen(11, extension_size).unwrap()
        );
        assert_eq!(
            metrics.big_op_spacing4,
            extension.fontdimen(12, extension_size).unwrap()
        );
        assert_eq!(
            metrics.big_op_spacing5,
            extension.fontdimen(13, extension_size).unwrap()
        );
    }

    #[test]
    fn fraction_shifts_and_rule_use_assigned_tfm_math_metrics() {
        let document = layout_source(
            "\\font\\wide=cmsy10 at 12pt \\textfont2=\\wide \\font\\ex=cmex10 at 12pt \\textfont3=\\ex $\\displaystyle a\\over b$",
        )
        .unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let (_, symbol) = fonts.load("cmsy10").unwrap();
        let (_, extension) = fonts.load("cmex10").unwrap();
        let twelve = Scaled::whole_points(12);
        let numerator_shift = symbol.fontdimen(8, twelve).unwrap();
        let denominator_shift = -symbol.fontdimen(11, twelve).unwrap();
        let rule_thickness = extension.fontdimen(8, twelve).unwrap();

        let shifts: Vec<_> = all_items(boxed)
            .into_iter()
            .filter_map(|item| match item {
                HItem::Box { shift, .. } if *shift != Scaled::ZERO => Some(*shift),
                _ => None,
            })
            .collect();
        assert!(
            shifts.contains(&numerator_shift),
            "shifts={shifts:?} numerator={numerator_shift:?}"
        );
        assert!(
            shifts.contains(&denominator_shift),
            "shifts={shifts:?} denominator={denominator_shift:?}"
        );

        let rule_height = all_items(boxed)
            .into_iter()
            .find_map(|item| match item {
                HItem::Rule { height, depth, .. } => Some(*height + *depth),
                _ => None,
            })
            .unwrap();
        assert_eq!(rule_height, rule_thickness);
    }

    #[test]
    fn atom_spacing_uses_assigned_symbol_font_quad() {
        let document =
            layout_source("\\font\\wide=cmsy10 at 12pt \\textfont2=\\wide $x+y$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let (_, symbol) = fonts.load("cmsy10").unwrap();
        let quad = symbol.fontdimen(6, Scaled::whole_points(12)).unwrap();
        let expected = scale_mu(Mu::from_whole(4), quad);
        assert_eq!(
            boxed
                .items
                .iter()
                .filter(|item| matches!(item, HItem::Glue(glue) if glue.width == expected))
                .count(),
            2
        );
    }

    #[test]
    fn atom_spacing_uses_plain_tex_muskip_values_and_stretch() {
        let document = layout_source("$x+y$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap();
        let expected = Glue::new(
            scale_mu(Mu::from_whole(4), quad),
            scale_mu(Mu::from_whole(2), quad),
            scale_mu(Mu::from_whole(4), quad),
        );
        assert_eq!(
            boxed
                .items
                .iter()
                .filter(|item| matches!(item, HItem::Glue(glue) if *glue == expected))
                .count(),
            2
        );
    }

    #[test]
    fn muskip_assignments_scale_explicit_glue_with_the_current_style() {
        let document = layout_source(
            "\\medmuskip=8mu $x\\mskip 18mu plus 2mu minus 3mu y$ $\\scriptstyle x\\mskip 18mu y$",
        )
        .unwrap();
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let html = plain_math_fonts();
        let text_quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &html,
            Position::default(),
        )
        .unwrap();
        let script_quad = math_quad(
            Style::Script,
            Scaled::whole_points(10),
            &mut fonts,
            &html,
            Position::default(),
        )
        .unwrap();
        let items: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(|boxed| boxed.items.iter())
            .collect();

        assert!(items.iter().any(|item| matches!(
            item,
            HItem::Glue(glue)
                if *glue
                    == Glue::new(
                        scale_mu(Mu::from_whole(18), text_quad),
                        scale_mu(Mu::from_whole(2), text_quad),
                        scale_mu(Mu::from_whole(3), text_quad),
                    )
        )));
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(
                    item,
                    HItem::Glue(glue) if glue.width == scale_mu(Mu::from_whole(18), script_quad)
                ))
                .count(),
            1
        );
    }

    #[test]
    fn inline_muskip_assignments_apply_to_following_atoms_and_restore() {
        let document = layout_source("\\medmuskip=4mu $x\\medmuskip=8mu+y$ $x+y$").unwrap();
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap();
        let four = scale_mu(Mu::from_whole(4), quad);
        let eight = scale_mu(Mu::from_whole(8), quad);
        let glues: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(|boxed| boxed.items.iter())
            .filter_map(|item| match item {
                HItem::Glue(glue) => Some(glue.width),
                _ => None,
            })
            .collect();

        assert_eq!(glues.iter().filter(|width| **width == eight).count(), 2);
        assert_eq!(glues.iter().filter(|width| **width == four).count(), 2);
    }

    #[test]
    fn mkern_is_rigid_and_nonscript_suppresses_spacing_only_in_scripts() {
        let document = layout_source(
            "$a\\mkern-4mu b$ $a\\nonscript\\mskip 18mu b$ $\\scriptstyle a\\mskip 18mu b$ $\\scriptstyle a\\nonscript\\mskip 18mu\\nonscript\\mkern 4mu b$",
        )
        .unwrap();
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let html = plain_math_fonts();
        let text_quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &html,
            Position::default(),
        )
        .unwrap();
        let script_quad = math_quad(
            Style::Script,
            Scaled::whole_points(10),
            &mut fonts,
            &html,
            Position::default(),
        )
        .unwrap();
        let items: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(|boxed| boxed.items.iter())
            .collect();

        assert!(items.iter().any(|item| matches!(
            item,
            HItem::Kern(kern) if *kern == scale_mu(Mu::from_whole(-4), text_quad)
        )));
        assert!(items.iter().any(|item| matches!(
            item,
            HItem::Glue(glue) if glue.width == scale_mu(Mu::from_whole(18), text_quad)
        )));
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(
                    item,
                    HItem::Glue(glue) if glue.width == scale_mu(Mu::from_whole(18), script_quad)
                ))
                .count(),
            1
        );
        assert!(!items.iter().any(|item| matches!(
            item,
            HItem::Kern(kern) if *kern == scale_mu(Mu::from_whole(4), script_quad)
        )));
    }

    #[test]
    fn uses_explicit_text_script_and_scriptscript_math_fonts() {
        let document = layout_source(
            "\\font\\body=cmmi10 at 12pt \\textfont1=\\body \\scriptfont1=cmmi10 at 6pt \\scriptscriptfont1=cmmi10 at 4pt $x^{y^z}$",
        )
        .unwrap();
        let glyphs: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    document.fonts.face(glyph.font).unwrap().logical_name(),
                    glyph.size,
                    glyph.code,
                )),
                _ => None,
            })
            .collect();

        assert!(glyphs.contains(&("cmmi10", Scaled::whole_points(12), b'x')));
        assert!(glyphs.contains(&("cmmi10", Scaled::whole_points(6), b'y')));
        assert!(glyphs.contains(&("cmmi10", Scaled::whole_points(4), b'z')));
    }

    #[test]
    fn mathfont_assignments_are_local_to_math_groups_and_global_when_requested() {
        let document = layout_source(
            "$\\textfont0=cmr10 at 13pt 1{\\textfont0=cmr10 at 9pt 1}1$ $1$ {\\global\\textfont0=cmr10 at 11pt}$1$",
        )
        .unwrap();
        let sizes: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if document.fonts.face(glyph.font).unwrap().logical_name() == "cmr10"
                        && glyph.code == b'1' =>
                {
                    Some(glyph.size)
                }
                _ => None,
            })
            .collect();

        assert_eq!(
            sizes,
            [
                Scaled::whole_points(13),
                Scaled::whole_points(13),
                Scaled::whole_points(13),
                Scaled::whole_points(10),
                Scaled::whole_points(11),
            ]
        );
    }

    #[test]
    fn fam_and_mathcode_select_fonts_and_codes_during_layout() {
        let document = layout_source("$A{\\fam=2 A}\\fam=-1 A$ \\mathcode`\\A=\"7142 $A$").unwrap();
        let glyphs: Vec<_> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    document.fonts.face(glyph.font).unwrap().logical_name(),
                    glyph.code,
                )),
                _ => None,
            })
            .collect();

        assert_eq!(
            glyphs,
            [
                ("cmmi10", b'A'),
                ("cmsy10", b'A'),
                ("cmmi10", b'A'),
                ("cmmi10", b'B'),
            ]
        );
    }

    #[test]
    fn explicit_mathfont_assignment_can_define_a_new_family() {
        let document = layout_source("\\textfont4=cmr10 at 8pt $\\mathchar\"4401$").unwrap();
        let glyph = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .find_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph),
                _ => None,
            })
            .unwrap();

        assert_eq!(
            document.fonts.face(glyph.font).unwrap().logical_name(),
            "cmr10"
        );
        assert_eq!(glyph.size, Scaled::whole_points(8));
        assert_eq!(glyph.code, 1);
    }

    #[test]
    fn lays_out_math_scripts_in_positioned_boxes() {
        let document = layout_source("$x_i^2 + y^{z^2}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        let glyphs: Vec<&Glyph> = items
            .iter()
            .filter_map(|item| match *item {
                HItem::Glyph(glyph) => Some(glyph),
                _ => None,
            })
            .collect();
        let script_size = Scaled::from_sp(Scaled::whole_points(10).raw() * 7 / 10);
        let script_script_size = Scaled::from_sp(Scaled::whole_points(10).raw() / 2);
        assert!(glyphs.iter().all(|glyph| glyph.shift == Scaled::ZERO));
        assert!(glyphs.iter().any(|glyph| glyph.size == script_size));
        assert!(glyphs.iter().any(|glyph| glyph.size == script_script_size));
        let shifts: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                HItem::Box { shift, .. } if *shift != Scaled::ZERO => Some(*shift),
                _ => None,
            })
            .collect();
        assert!(shifts.iter().any(|shift| *shift > Scaled::ZERO));
        assert!(shifts.iter().any(|shift| *shift < Scaled::ZERO));
        assert!(boxed.height > Scaled::whole_points(7));
        assert!(boxed.depth > Scaled::whole_points(1));
    }

    #[test]
    fn large_operators_center_on_the_axis_and_grow_in_display_style() {
        let text = layout_source("$\\sum$").unwrap();
        let text_box = first_math_box(&text);
        let text_codes = all_items(text_box)
            .into_iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph.code),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(text_codes, [0x50]);

        let display = layout_source("$\\displaystyle\\sum$").unwrap();
        let display_box = first_math_box(&display);
        let display_codes = all_items(display_box)
            .into_iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph.code),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut catalog = FontCatalog::new(RenderOptions::default());
        let (_, face) = catalog.load("cmex10").unwrap();
        assert_eq!(
            display_codes,
            [face.next_larger(0x50).expect("display sum glyph exists")]
        );

        let mut fonts = FontCatalog::new(RenderOptions::default());
        let text_axis = math_metrics(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap()
        .axis_height;
        let display_axis = math_metrics(
            Style::Display,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap()
        .axis_height;
        assert!(
            ((text_box.height - text_axis) - (text_box.depth + text_axis))
                .raw()
                .abs()
                <= 1
        );
        assert!(
            ((display_box.height - display_axis) - (display_box.depth + display_axis))
                .raw()
                .abs()
                <= 1
        );
    }

    #[test]
    fn display_limits_use_big_op_spacing_and_center_each_limit() {
        let document = layout_source("$\\displaystyle\\sum_{i=1}^n$").unwrap();
        let outer = first_math_box(&document);
        let placed: Vec<_> = outer
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        assert_eq!(placed.len(), 3);
        let (operator, _, _) = placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .copied()
            .expect("centered operator exists");
        let (superscript, _, sup_shift) = placed
            .iter()
            .find(|(_, _, shift)| *shift > Scaled::ZERO)
            .copied()
            .expect("upper limit exists");
        let (subscript, _, sub_shift) = placed
            .iter()
            .find(|(_, _, shift)| *shift < Scaled::ZERO)
            .copied()
            .expect("lower limit exists");
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let metrics = math_metrics(
            Style::Display,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap();

        let top_gap = sup_shift - superscript.depth - operator.height;
        assert_eq!(
            top_gap,
            metrics
                .big_op_spacing1
                .max(metrics.big_op_spacing3 - superscript.depth)
        );
        let sub_down = -sub_shift;
        let bottom_gap = sub_down - operator.depth - subscript.height;
        assert_eq!(
            bottom_gap,
            metrics
                .big_op_spacing2
                .max(metrics.big_op_spacing4 - subscript.height)
        );
        assert_eq!(
            outer.height,
            superscript.height + sup_shift + metrics.big_op_spacing5
        );
        assert_eq!(
            outer.depth,
            subscript.depth + sub_down + metrics.big_op_spacing5
        );
        for (boxed, x_offset, _) in placed {
            assert_eq!(
                x_offset,
                Scaled::from_sp((outer.width - boxed.width).raw() / 2)
            );
        }
    }

    #[test]
    fn integral_limits_account_for_the_operator_italic_correction() {
        let document = layout_source("$\\displaystyle\\int\\limits_0^1$").unwrap();
        let outer = first_math_box(&document);
        let placed: Vec<_> = outer
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let (operator, _, _) = placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .copied()
            .unwrap();
        let (superscript, sup_x, _) = placed
            .iter()
            .find(|(_, _, shift)| *shift > Scaled::ZERO)
            .copied()
            .unwrap();
        let (subscript, sub_x, _) = placed
            .iter()
            .find(|(_, _, shift)| *shift < Scaled::ZERO)
            .copied()
            .unwrap();
        let mut catalog = FontCatalog::new(RenderOptions::default());
        let (_, face) = catalog.load("cmex10").unwrap();
        let integral = face.next_larger(0x52).unwrap();
        let italic_correction = face
            .metrics(integral, Scaled::whole_points(10))
            .unwrap()
            .italic_correction;

        assert!(italic_correction > Scaled::ZERO);
        assert_eq!(outer.width, operator.width + italic_correction);
        assert_eq!(
            sup_x,
            Scaled::from_sp(
                (outer.width - superscript.width).raw() / 2 + italic_correction.raw() / 2
            )
        );
        assert_eq!(
            sub_x,
            Scaled::from_sp(
                (outer.width - subscript.width).raw() / 2 - italic_correction.raw() / 2
            )
        );
        assert!(sup_x > sub_x);
    }

    #[test]
    fn operator_limits_modifiers_choose_stacked_or_side_scripts() {
        let side = layout_source("$\\displaystyle\\sum\\nolimits_{i=1}^n$").unwrap();
        let side_box = first_math_box(&side);
        let side_placed: Vec<_> = side_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let (side_operator, _, _) = side_placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .copied()
            .unwrap();
        let side_scripts: Vec<_> = side_placed
            .iter()
            .filter(|(_, _, shift)| *shift != Scaled::ZERO)
            .collect();
        assert_eq!(side_scripts.len(), 2);
        assert!(
            side_scripts
                .iter()
                .all(|(_, x_offset, _)| *x_offset == side_operator.width)
        );

        let forced_text = layout_source("$\\sum\\limits_{i=1}^n$").unwrap();
        let forced_box = first_math_box(&forced_text);
        let forced_placed: Vec<_> = forced_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let (_, _, _) = forced_placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .copied()
            .unwrap();
        let forced_scripts: Vec<_> = forced_placed
            .iter()
            .filter(|(_, _, shift)| *shift != Scaled::ZERO)
            .collect();
        assert!(forced_scripts.iter().all(|(boxed, x_offset, _)| *x_offset
            == Scaled::from_sp((forced_box.width - boxed.width).raw() / 2)));
        assert!(forced_box.height > side_box.height);

        let display_limited =
            layout_source("$\\displaystyle\\sum\\displaylimits_{i=1}^n$").unwrap();
        let limited_box = first_math_box(&display_limited);
        let limited_scripts: Vec<_> = limited_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } if *shift != Scaled::ZERO => Some((boxed, *x_offset)),
                _ => None,
            })
            .collect();
        assert!(limited_scripts.iter().all(|(boxed, x_offset)| *x_offset
            == Scaled::from_sp((limited_box.width - boxed.width).raw() / 2)));
    }

    #[test]
    fn integrals_default_to_side_scripts_and_mathop_supports_limits() {
        let integral = layout_source("$\\displaystyle\\int_0^1$").unwrap();
        let integral_box = first_math_box(&integral);
        let integral_placed: Vec<_> = integral_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let integral_operator = integral_placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .unwrap();
        let integral_superscript = integral_placed
            .iter()
            .find(|(_, _, shift)| *shift > Scaled::ZERO)
            .unwrap();
        let integral_subscript = integral_placed
            .iter()
            .find(|(_, _, shift)| *shift < Scaled::ZERO)
            .unwrap();
        let mut catalog = FontCatalog::new(RenderOptions::default());
        let (_, face) = catalog.load("cmex10").unwrap();
        let integral = face.next_larger(0x52).unwrap();
        let italic_correction = face
            .metrics(integral, Scaled::whole_points(10))
            .unwrap()
            .italic_correction;

        assert_eq!(
            integral_superscript.1,
            integral_operator.0.width + italic_correction
        );
        assert_eq!(integral_subscript.1, integral_operator.0.width);
        assert_eq!(
            integral_box.width,
            integral_operator.0.width
                + (integral_superscript.0.width + italic_correction + PLAIN_SCRIPT_SPACE)
                    .max(integral_subscript.0.width + PLAIN_SCRIPT_SPACE)
        );

        let only_subscript = layout_source("$\\displaystyle\\int_0$").unwrap();
        let only_subscript_box = first_math_box(&only_subscript);
        let placed: Vec<_> = only_subscript_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let operator = placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .unwrap();
        let subscript = placed
            .iter()
            .find(|(_, _, shift)| *shift < Scaled::ZERO)
            .unwrap();
        assert_eq!(subscript.1, operator.0.width);
        assert_eq!(
            only_subscript_box.width,
            operator.0.width + subscript.0.width + PLAIN_SCRIPT_SPACE
        );

        let only_superscript = layout_source("$\\displaystyle\\int^1$").unwrap();
        let only_superscript_box = first_math_box(&only_superscript);
        let placed: Vec<_> = only_superscript_box
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Box {
                    boxed,
                    x_offset,
                    shift,
                    ..
                } => Some((boxed, *x_offset, *shift)),
                _ => None,
            })
            .collect();
        let operator = placed
            .iter()
            .find(|(_, _, shift)| *shift == Scaled::ZERO)
            .unwrap();
        let superscript = placed
            .iter()
            .find(|(_, _, shift)| *shift > Scaled::ZERO)
            .unwrap();
        assert_eq!(superscript.1, operator.0.width + italic_correction);
        assert_eq!(
            only_superscript_box.width,
            operator.0.width + italic_correction + superscript.0.width + PLAIN_SCRIPT_SPACE
        );

        let mathop = layout_source("$\\mathop{A}\\limits_i^n$").unwrap();
        let mathop_box = first_math_box(&mathop);
        assert!(mathop_box.height > Scaled::whole_points(5));
        assert!(mathop_box.depth > Scaled::whole_points(1));
    }

    #[test]
    fn operator_atoms_keep_thin_muskip_spacing() {
        let document = layout_source("$a\\sum b$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap();
        let thin = scale_mu(Mu::from_whole(3), quad);
        assert_eq!(
            boxed
                .items
                .iter()
                .filter(|item| matches!(item, HItem::Glue(glue) if glue.width == thin))
                .count(),
            2
        );
    }

    #[test]
    fn cramped_styles_adjust_scripts_denominators_radicals_and_overlines() {
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let math_fonts = plain_math_fonts();
        let size = Scaled::whole_points(10);
        let text = math_metrics(
            Style::Text,
            size,
            &mut fonts,
            &math_fonts,
            Position::default(),
        )
        .unwrap();
        let script = math_metrics(
            Style::Script,
            size,
            &mut fonts,
            &math_fonts,
            Position::default(),
        )
        .unwrap();

        assert!(text.sup3 < text.sup2);
        assert!(math_box_shifts("$x^2$").contains(&text.sup2));
        assert!(math_box_shifts("$\\sqrt{x^2}$").contains(&text.sup3));
        assert!(math_box_shifts("$\\overline{x^2}$").contains(&text.sup3));
        assert!(math_box_shifts("$\\underline{x^2}$").contains(&text.sup2));
        assert!(math_box_shifts("$x^{2^3}$").contains(&script.sup2));
        assert!(math_box_shifts("$x_{2^3}$").contains(&script.sup3));

        let fraction = math_box_shifts("$\\displaystyle {x^2\\over y^2}$");
        assert!(fraction.contains(&text.sup2));
        assert!(fraction.contains(&text.sup3));
    }

    #[test]
    fn mathchoice_selects_the_branch_for_the_active_style() {
        assert_eq!(math_glyph_codes("$\\mathchoice{D}{T}{A}{B}$"), [b'T']);
        assert_eq!(
            math_glyph_codes("$\\displaystyle\\mathchoice{D}{T}{A}{B}$"),
            [b'D']
        );
        assert_eq!(
            math_glyph_codes("$x^{\\mathchoice{D}{T}{A}{B}}$"),
            [b'x', b'A']
        );
        assert_eq!(
            math_glyph_codes("$x^{y^{\\mathchoice{D}{T}{A}{B}}}$"),
            [b'x', b'y', b'B']
        );
    }

    #[test]
    fn mathchoice_branches_contribute_their_own_spacing_class() {
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let quad = math_quad(
            Style::Text,
            Scaled::whole_points(10),
            &mut fonts,
            &plain_math_fonts(),
            Position::default(),
        )
        .unwrap();
        let thick = scale_mu(Mu::from_whole(5), quad);

        let document = layout_source("$a\\mathchoice{=}{=}{=}{=}b$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        assert_eq!(
            all_items(boxed)
                .into_iter()
                .filter(|item| matches!(item, HItem::Glue(glue) if glue.width == thick))
                .count(),
            2
        );

        let grouped = layout_source("$a\\mathchoice{{=}}{{=}}{{=}}{{=}}b$").unwrap();
        let boxed = horizontal_boxes(&grouped)[0];
        assert!(
            !all_items(boxed)
                .into_iter()
                .any(|item| matches!(item, HItem::Glue(glue) if glue.width == thick))
        );
    }

    #[test]
    fn lays_out_fractions_with_positioned_numerator_denominator_and_rule() {
        let document = layout_source("$a\\over b$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        let rule = items
            .iter()
            .find_map(|item| match *item {
                HItem::Rule {
                    width,
                    height,
                    depth,
                } => Some((*width, *height, *depth)),
                _ => None,
            })
            .expect("fraction rule was emitted");
        assert!(rule.0 > Scaled::ZERO);
        assert!(rule.1 > Scaled::ZERO);
        assert!(rule.2 > Scaled::ZERO);

        let shifts: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                HItem::Box { shift, .. } if *shift != Scaled::ZERO => Some(*shift),
                _ => None,
            })
            .collect();
        assert!(shifts.iter().any(|shift| *shift > Scaled::ZERO));
        assert!(shifts.iter().any(|shift| *shift < Scaled::ZERO));
    }

    #[test]
    fn lays_out_overline_and_underline_with_math_rules() {
        let document = layout_source("$\\overline{a+b}\\underline{x_i}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        let rules: Vec<_> = items
            .iter()
            .filter_map(|item| match *item {
                HItem::Rule {
                    width,
                    height,
                    depth,
                } => Some((*width, *height, *depth)),
                _ => None,
            })
            .collect();
        assert_eq!(rules.len(), 2);
        assert!(
            rules
                .iter()
                .all(|rule| rule.0 > Scaled::ZERO && rule.1 > Scaled::ZERO)
        );
        assert!(
            items
                .iter()
                .any(|item| matches!(item, HItem::Box { shift, .. } if *shift > Scaled::ZERO))
        );
        assert!(
            items
                .iter()
                .any(|item| matches!(item, HItem::Box { shift, .. } if *shift < Scaled::ZERO))
        );
    }

    #[test]
    fn lays_out_radicals_with_growing_signs_and_vinculum() {
        let document = layout_source("$\\sqrt{x+1}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        assert!(items.iter().any(|item| matches!(item, HItem::Rule { .. })));
        assert!(items.iter().any(|item| matches!(
            *item,
            HItem::Glyph(glyph)
                if document.fonts.face(glyph.font).unwrap().logical_name() == "cmsy10"
                    && glyph.code == 112
        )));

        let display = layout_source("$\\displaystyle\\sqrt{{a\\over b}}$").unwrap();
        let items = {
            let boxed = horizontal_boxes(&display)[0];
            let items = all_items(boxed);
            items
                .into_iter()
                .filter_map(|item| match item {
                    HItem::Glyph(glyph)
                        if display.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                    {
                        Some(glyph.code)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(items.contains(&114), "unexpected radical glyphs: {items:?}");
    }

    #[test]
    fn assembles_extensible_signs_for_very_tall_radicals() {
        let document =
            layout_source("$\\displaystyle\\sqrt{\\sqrt{\\sqrt{{a\\over b}}}}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let extension_codes: Vec<u8> = all_items(boxed)
            .into_iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph)
                    if document.fonts.face(glyph.font).unwrap().logical_name() == "cmex10" =>
                {
                    Some(glyph.code)
                }
                _ => None,
            })
            .collect();
        assert!(
            extension_codes.contains(&118) && extension_codes.contains(&117),
            "expected extensible radical top and repeat pieces, got {extension_codes:?}"
        );
    }

    #[test]
    fn lays_out_math_accents_and_grows_wide_accents() {
        let document =
            layout_source("$\\hat{x}+\\tilde{x}+\\bar{x}+\\vec{x}+\\widehat{xyz}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let glyphs: Vec<(String, u8)> = all_items(boxed)
            .into_iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some((
                    document
                        .fonts
                        .face(glyph.font)
                        .unwrap()
                        .logical_name()
                        .to_owned(),
                    glyph.code,
                )),
                _ => None,
            })
            .collect();
        assert!(glyphs.contains(&("cmr10".to_owned(), 0x5e)));
        assert!(glyphs.contains(&("cmr10".to_owned(), 0x7e)));
        assert!(glyphs.contains(&("cmr10".to_owned(), 0x16)));
        assert!(glyphs.contains(&("cmmi10".to_owned(), 0x7e)));
        assert!(glyphs.contains(&("cmex10".to_owned(), 100)));
    }

    #[test]
    fn math_accent_applies_tfm_skew_kern_and_respects_skewchar() {
        let offset_of = |document: &Document| -> Scaled {
            let accent = first_math_box(document);
            let HItem::Box { x_offset, .. } = &accent.items[0] else {
                panic!("positioned accent glyph expected");
            };
            *x_offset
        };
        let offset = |source: &str| offset_of(&layout_source(source).unwrap());
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let (_, face) = fonts.load("cmmi10").unwrap();
        let expected_skew = face
            .kern_between(b'x', 127, Scaled::whole_points(10))
            .expect("CMMI10 provides the Plain skew kern for x");
        assert!(expected_skew > Scaled::ZERO);

        let default_offset =
            offset("\\font\\teni=cmmi10 \\skewchar\\teni='177 \\parindent=0pt $\\hat{x}$");
        let no_skew = offset("\\font\\teni=cmmi10 \\skewchar\\teni=-1 \\parindent=0pt $\\hat{x}$");
        let formatless =
            PLAIN_TEST_PRELUDE.replace("\\skewchar\\teni='177 \\skewchar\\tensy='60", "");
        let unassigned = layout_raw(&format!("{formatless}\\parindent=0pt $\\hat{{x}}$")).unwrap();
        assert_eq!(offset_of(&unassigned), no_skew);
        assert_eq!(
            offset("\\font\\teni=cmmi10 \\skewchar\\teni=0 \\parindent=0pt $\\hat{x}$"),
            no_skew
        );
        assert_eq!(default_offset, no_skew + expected_skew);
        let other_skew =
            offset("\\font\\teni=cmmi10 \\skewchar\\teni='176 \\parindent=0pt $\\hat{x}$");
        assert_eq!(other_skew, no_skew);
    }

    #[test]
    fn plain_fixture_sqrt_macro_renders_a_radical() {
        let document = layout_source("$\\sqrt{x}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        assert!(items.iter().any(|item| matches!(
            *item,
            HItem::Glyph(glyph) if glyph.code == 112
        )));
    }

    #[test]
    fn lays_out_nested_scripts_wrappers_and_group_fractions() {
        let document = layout_source("$x^{y^2}+\\overline{\\sqrt{x_1}}+{a\\over b}$").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let items = all_items(boxed);
        assert!(boxed.width > Scaled::whole_points(5));
        assert!(boxed.height > Scaled::whole_points(2));
        assert!(boxed.depth > Scaled::whole_points(1));
        assert!(
            items
                .iter()
                .filter(|item| matches!(item, HItem::Rule { .. }))
                .count()
                >= 3
        );
        assert!(
            items
                .iter()
                .any(|item| matches!(item, HItem::Box { shift, .. } if *shift > Scaled::ZERO))
        );
        assert!(
            items
                .iter()
                .any(|item| matches!(item, HItem::Box { shift, .. } if *shift < Scaled::ZERO))
        );
    }

    #[test]
    fn uses_lineskip_before_tall_nested_math_lines() {
        let mut tall = "x".to_owned();
        for _ in 0..12 {
            tall = format!("\\overline{{{tall}}}");
        }
        let document = layout_source(&format!(
            "\\parindent=0pt Before\\newline $\\left({tall}\\right)$"
        ))
        .unwrap();

        assert!(horizontal_boxes(&document).len() >= 2);
        assert!(
            baseline_distances(&document.pages[0])
                .iter()
                .any(|distance| *distance > PLAIN_LEADING)
        );
    }

    #[test]
    fn applies_explicit_atom_classes_and_math_style_sizes() {
        let display = layout_source("$\\displaystyle a\\mathbin{+}b$").unwrap();
        let boxed = horizontal_boxes(&display)[0];
        let four_mu = Scaled::from_sp(Scaled::whole_points(10).raw() * 4 / 18);
        assert_eq!(
            boxed
                .items
                .iter()
                .filter(|item| {
                    matches!(item, HItem::Glue(glue) if (glue.width.raw() - four_mu.raw()).abs() <= 2)
                })
                .count(),
            2
        );

        let script = layout_source("$\\scriptstyle a\\mathbin{+}b$").unwrap();
        let boxed = horizontal_boxes(&script)[0];
        let script_size = Scaled::from_sp(Scaled::whole_points(10).raw() * 7 / 10);
        assert!(
            boxed
                .items
                .iter()
                .filter_map(|item| match item {
                    HItem::Glyph(glyph) => Some(glyph),
                    _ => None,
                })
                .all(|glyph| glyph.size == script_size)
        );
        assert!(
            !boxed
                .items
                .iter()
                .any(|item| matches!(item, HItem::Glue(glue) if (glue.width.raw() - four_mu.raw()).abs() <= 2))
        );
    }

    #[test]
    fn font_declaration_supports_logical_names_and_explicit_size() {
        let document = layout_source("\\font\\large=cmr10 at 11pt\\large Hello\\bye").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let glyphs: Vec<&Glyph> = boxed
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph),
                _ => None,
            })
            .collect();
        let face = document.fonts.face(glyphs[0].font).unwrap();

        assert_eq!(glyphs.len(), 5);
        assert!(
            glyphs
                .iter()
                .all(|glyph| glyph.size == Scaled::whole_points(11))
        );
        assert_eq!(
            glyphs[0].width,
            face.tfm
                .metrics(b'H', Scaled::whole_points(11))
                .unwrap()
                .width
        );
    }

    #[test]
    fn default_shortcuts_switch_between_roman_bold_and_italic() {
        let document = layout_source("\\rm roman {\\bf bold {\\it italic}} roman").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let mut font_order = Vec::new();
        for item in &boxed.items {
            if let HItem::Glyph(glyph) = item
                && font_order.last().copied() != Some(glyph.font)
            {
                font_order.push(glyph.font);
            }
        }
        let names: Vec<&str> = font_order
            .iter()
            .map(|id| document.fonts.face(*id).unwrap().logical_name())
            .collect();

        assert_eq!(names, ["cmr10", "cmbx10", "cmti10", "cmr10"]);
        assert_eq!(line_text(&document, boxed), "roman bold italic roman");
    }

    #[test]
    fn font_bindings_share_group_scope_with_macros() {
        let document = layout_source(
            "\\rm Roman {\\font\\rm=cmbx10\\rm Bold} \\rm Roman\\par \\font\\word=cmr10 at 10pt\\word alias",
        )
        .unwrap();
        let boxes = horizontal_boxes(&document);
        let names: Vec<&str> = boxes[..2]
            .iter()
            .flat_map(|boxed| boxed.items.iter())
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => {
                    Some(document.fonts.face(glyph.font).unwrap().logical_name())
                }
                _ => None,
            })
            .collect();

        assert!(names.contains(&"cmbx10"));
        assert!(names.iter().filter(|name| **name == "cmr10").count() >= 2);
        assert_eq!(boxes.len(), 2);
        assert_eq!(line_text(&document, boxes[1]), "alias");
    }

    #[test]
    fn applies_tfm_ligatures_and_kerning_during_layout() {
        let document = layout_source("office flow first WA").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let codes: Vec<u8> = boxed
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph.code),
                _ => None,
            })
            .collect();

        assert!(codes.windows(4).any(|codes| codes == [111, 14, 99, 101]));
        assert!(codes.windows(3).any(|codes| codes == [13, 111, 119]));
        assert!(codes.windows(4).any(|codes| codes == [12, 114, 115, 116]));
        assert!(
            boxed
                .items
                .iter()
                .any(|item| matches!(item, HItem::Kern(kern) if *kern < Scaled::ZERO))
        );
        assert_eq!(line_text(&document, boxed), "office flow first WA");
    }

    #[test]
    fn sfcode_and_spacefactor_change_interword_glue() {
        let first_glue = |source: &str| -> Glue {
            let document = layout_source(source).unwrap();
            horizontal_boxes(&document)[0]
                .items
                .iter()
                .find_map(|item| match item {
                    HItem::Glue(glue) => Some(*glue),
                    _ => None,
                })
                .expect("word space glue")
        };
        let normal = first_glue("A B");
        let punctuation = first_glue("\\sfcode`A=2000 A B");
        assert!(punctuation.stretch > normal.stretch);
        assert!(punctuation.shrink < normal.shrink);
        assert!(punctuation.width > normal.width);

        let restored = first_glue("{\\sfcode`A=2000}A B");
        assert_eq!(restored, normal);

        let manual = first_glue("A\\spacefactor=1500 B");
        assert!(
            (manual.stretch.raw() - normal.stretch.raw() * 3 / 2).abs() <= 256,
            "{}",
            manual.stretch.raw() - normal.stretch.raw() * 3 / 2
        );
    }

    #[test]
    fn mag_assignments_reach_the_xdv_document_with_group_scope() {
        assert_eq!(layout_source("\\mag=2000 A\\bye").unwrap().mag, 2000);
        assert_eq!(
            layout_source("\\mag=1200 {\\mag=2000} A\\bye").unwrap().mag,
            1200
        );
        assert_eq!(
            layout_source("{\\global\\mag=1800} A\\bye").unwrap().mag,
            1800
        );
    }

    #[test]
    fn manual_hyphenation_only_appears_on_a_broken_line() {
        let narrow = layout_source(
            "\\hsize=60pt\\parindent=16pt\\font\\body=cmr10 at 11pt\\body An extra\\-ordinary\\bye",
        )
        .unwrap();
        assert_eq!(lines(&narrow), ["An extra-", "ordinary"]);

        let wide = layout_source(
            "\\hsize=100pt\\parindent=16pt\\font\\body=cmr10 at 11pt\\body An extra\\-ordinary\\bye",
        )
        .unwrap();
        assert_eq!(lines(&wide), ["An extraordinary"]);
    }

    #[test]
    fn patterns_event_installs_a_dictionary_for_layout() {
        let source = format!(
            "{PLAIN_CATCODES}\\hsize=20pt\\vsize=200pt\\parindent=0pt\\baselineskip=12pt\\pretolerance=-1\\tolerance=10000\\lefthyphenmin=0\\righthyphenmin=0\\font\\body=cmr10 \\body\\patterns{{a1b}} abcd abcd abcd\\par"
        );
        let events = expand::expand_source(&source).unwrap();
        let mut accumulator = LayoutAccumulator::new(&RenderOptions::default());
        for event in &events {
            accumulator.push(event).unwrap();
        }
        let document = accumulator.finish().unwrap();
        assert_eq!(lines(&document), ["a-", "bcd", "a-", "bcd", "a-", "bcd"]);
    }

    #[test]
    fn automatic_dictionary_hyphenation_and_exceptions_affect_line_breaks() {
        let document = layout_source(
            "\\pretolerance=-1\\tolerance=10000\\hsize=130pt\\parindent=0pt hyphenation photograph computer different international extraordinary",
        )
        .unwrap();
        assert_eq!(
            lines(&document),
            [
                "hyphenation photograph com-",
                "puter different international",
                "extraordinary",
            ]
        );

        // TeX keeps \hyphenation entries global even when declared in a group.
        let custom = layout_source(
            "{\\hyphenation{hyphen-ation}}\\pretolerance=-1\\tolerance=1000\\hsize=120pt\\parindent=0pt aaaa bbbb cccc dddd hyphenation",
        )
        .unwrap();
        assert_eq!(lines(&custom), ["aaaa bbbb cccc dddd hyphen-", "ation"]);

        let disabled = layout_source(
            "\\hyphenation{hyphenation}\\pretolerance=-1\\tolerance=1000\\hsize=120pt\\parindent=0pt aaaa bbbb cccc dddd hyphenation",
        )
        .unwrap();
        assert_eq!(lines(&disabled), ["aaaa bbbb cccc dddd hyphenation"]);

        let limited = layout_source(
            "\\lefthyphenmin=3\\pretolerance=-1\\tolerance=1000\\hsize=120pt\\parindent=0pt aaaa bbbb cccc dddd hyphenation",
        )
        .unwrap();
        assert_eq!(lines(&limited), ["aaaa bbbb cccc dddd hyphen-", "ation"]);
    }

    #[test]
    fn looseness_changes_line_count_and_resets_after_each_paragraph() {
        let paragraph = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
            "juliet",
        ]
        .repeat(4)
        .join(" ");
        let preamble = "\\pretolerance=-1\\tolerance=10000\\lefthyphenmin=63\\righthyphenmin=63\\hsize=180pt\\parindent=0pt";

        let loose = layout_source(&format!("{preamble}\\looseness=2 {paragraph}\\par")).unwrap();
        assert_eq!(horizontal_boxes(&loose).len(), 8);

        let reset = layout_source(&format!(
            "{preamble}\\looseness=2 {paragraph}\\par {paragraph}\\par"
        ))
        .unwrap();
        assert_eq!(horizontal_boxes(&reset).len(), 14);

        let grouped = layout_source(&format!(
            "{preamble}{{\\looseness=2 {paragraph}}}\\par {paragraph}\\par"
        ))
        .unwrap();
        assert_eq!(horizontal_boxes(&grouped).len(), 12);
    }

    #[test]
    fn matches_tex82_three_pass_breaks_for_mixed_fonts_and_punctuation() {
        let document = layout_source(
            "\\hsize=420pt\\parindent=16pt\\font\\body=cmr10 at 11pt\\def\\name{rutex}\\body A second paragraph shows grouping in action. A {\\bf bold phrase} and an {\\it italic phrase} return to roman after their groups, and local definitions stay local: {\\def\\name{local}\\name} inside the group, then \\name\\ outside. The words office, flow, first, and WA exercise ligatures and kerning.",
        )
        .unwrap();

        assert_eq!(
            lines(&document),
            [
                "A second paragraph shows grouping in action. A bold phrase and an italic phrase",
                "return to roman after their groups, and local definitions stay local: local inside the group,",
                "then rutex outside. The words office, flow, first, and WA exercise ligatures and kerning.",
            ]
        );
    }

    #[test]
    fn preserves_adjacent_spaces_across_a_group_boundary() {
        let document = layout_source("a {\\bf b } c").unwrap();
        let boxed = horizontal_boxes(&document)[0];
        let glues: Vec<Glue> = boxed
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Glue(glue) => Some(*glue),
                _ => None,
            })
            .collect();
        let roman = document
            .fonts
            .face(FontId::new(0))
            .unwrap()
            .space_glue(Scaled::whole_points(10), 1000);
        let bold = document
            .fonts
            .face(FontId::new(1))
            .unwrap()
            .space_glue(Scaled::whole_points(10), 1000);

        assert_eq!(glues.len(), 2);
        assert_eq!(glues[0], roman);
        assert_eq!(glues[1].width.raw(), roman.width.raw() + bold.width.raw());
        assert_eq!(
            glues[1].stretch.raw(),
            roman.stretch.raw() + bold.stretch.raw()
        );
        assert_eq!(
            glues[1].shrink.raw(),
            roman.shrink.raw() + bold.shrink.raw()
        );
    }

    #[test]
    fn emergency_and_artificial_breaks_match_tex82() {
        let document = layout_source(
            "\\pretolerance=200\\tolerance=30\\emergencystretch=10pt\\linepenalty=10\\hyphenpenalty=100\\exhyphenpenalty=10000\\adjdemerits=20000\\doublehyphendemerits=0\\finalhyphendemerits=10000\\hsize=150pt\\parindent=0pt CASE11 dolore trans\\-formation dolor amet do penalty penalty extra\\-ordinary et first magna magna amet ipsum elit consectetur first inter\\-national do magna elit ipsum differ inter\\-national elit;",
        )
        .unwrap();

        assert_eq!(
            lines(&document),
            [
                "CASE11 dolore transformation dolor",
                "amet do penalty penalty extraordinary",
                "et first magna magna amet ipsum",
                "elit consectetur first international",
                "do magna elit ipsum differ inter-",
                "national elit;",
            ]
        );
    }

    #[test]
    fn applies_hsize_parindent_baseline_paragraph_gap_and_vsize() {
        let document = layout_source(
            "\\hsize=120pt\\parindent=18pt\\pretolerance=-1\\tolerance=10000 The quick brown fox jumps over the lazy dog and keeps running.",
        )
        .unwrap();
        let boxes = horizontal_boxes(&document);
        let first = boxes[0];

        assert!(
            matches!(&first.items[0], HItem::Box { boxed, .. } if boxed.items.is_empty() && boxed.width == Scaled::whole_points(18))
        );
        assert!(boxes.len() >= 2);
        for boxed in &boxes[..boxes.len() - 1] {
            assert_eq!(boxed.width, Scaled::whole_points(120));
        }
        assert_eq!(document.pages[0].content.width, Scaled::whole_points(120));
        assert!(boxes.last().unwrap().width <= Scaled::whole_points(120));

        let spacing = layout_source("\\baselineskip=22pt\\parskip=7pt one\\par two").unwrap();
        let distances = baseline_distances(&spacing.pages[0]);
        assert!(distances.contains(&Scaled::whole_points(22 + 7)));

        let paged = layout_source("\\vsize=10pt one\\newline two").unwrap();
        assert_eq!(paged.pages.len(), 2);
    }

    #[test]
    fn initial_layout_defaults_are_intex_and_plain_fixture_supplies_page_values() {
        let settings = LayoutSettings::default();

        assert_eq!(settings.hsize, Scaled::ZERO);
        assert_eq!(settings.par_indent, Scaled::ZERO);
        assert_eq!(settings.baseline_skip, Scaled::ZERO);
        assert_eq!(settings.par_skip, Scaled::ZERO);
        assert_eq!(settings.par_skip_stretch, Scaled::ZERO);
        assert_eq!(settings.vsize, Scaled::ZERO);

        let document = layout_source("Hello").unwrap();
        let [VItem::Glue(top_gap), VItem::HBox(first_line), ..] =
            document.pages[0].content.items.as_slice()
        else {
            panic!("a page starts with top-skip glue and a line box");
        };
        assert_eq!(top_gap.width + first_line.height, PLAIN_TOP_SKIP);
    }

    #[test]
    fn centers_cmr10_page_numbers_and_justifies_only_full_pages() {
        let numbered = layout_source("\\vsize=10pt\\parindent=0pt one\\newline two").unwrap();
        assert_eq!(numbered.pages.len(), 2);
        for (index, page) in numbered.pages.iter().enumerate() {
            let folio = page.folio.as_ref().expect("every page has a folio");
            assert_eq!(line_text(&numbered, folio), (index + 1).to_string());
            for glyph in folio.items.iter().filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(glyph),
                _ => None,
            }) {
                let face = numbered.fonts.face(glyph.font).unwrap();
                assert_eq!(face.logical_name(), "cmr10");
                assert_eq!(glyph.size, Scaled::whole_points(10));
            }
            assert!(page.folio_baseline > MARGIN && page.folio_baseline < page.height);
        }

        let justified = layout_source(
            "\\vsize=50pt\\parindent=0pt one\\par two\\par three\\par four\\par five\\par six\\par",
        )
        .unwrap();
        assert_eq!(justified.pages.len(), 2);
        let first_page_distances = baseline_distances(&justified.pages[0]);
        assert_eq!(first_page_distances.len(), 3);
        assert!(
            first_page_distances
                .iter()
                .all(|distance| *distance > Scaled::whole_points(12))
        );
        assert!(
            first_page_distances
                .iter()
                .all(|distance| *distance < Scaled::whole_points(14))
        );
        assert_eq!(
            baseline_distances(&justified.pages[1]),
            [Scaled::whole_points(12)]
        );
    }

    #[test]
    fn groups_scope_layout_assignments() {
        let document = layout_source(
            "{\\hsize=100pt\\parindent=12pt This grouped paragraph wraps across several short lines to demonstrate the narrow measure.\\par}Outside text returns to the default four hundred fifty one point measure.",
        )
        .unwrap();
        let boxes = horizontal_boxes(&document);

        assert!(
            matches!(&boxes[0].items[0], HItem::Box { boxed, .. } if boxed.items.is_empty() && boxed.width == Scaled::whole_points(12))
        );
        assert!(
            boxes
                .iter()
                .any(|boxed| boxed.width > Scaled::whole_points(100))
        );
        assert!(boxes.last().unwrap().width <= PLAIN_MAX_LINE_WIDTH);
    }

    #[test]
    fn explicit_font_directories_work_without_texmf_search() {
        let searcher = rutex_fontdb::FontSearcher::new(Vec::new(), true);
        let tfm = searcher.locate_font("cmr10", "tfm").unwrap();
        let pfb = searcher.locate_font("cmr10", "pfb").unwrap();
        let dirs = vec![
            tfm.parent().unwrap().to_path_buf(),
            pfb.parent().unwrap().to_path_buf(),
        ];
        let options = RenderOptions {
            font_dirs: dirs,
            use_texmf: false,
        };
        let tokens = lexer::tokenize("\\font\\direct=cmr10\\direct Directory lookup").unwrap();
        let events = expand::expand(tokens).unwrap();
        let document = layout_with_options(&events, &options).unwrap();

        assert_eq!(document.fonts.len(), 1);
        assert_eq!(
            document.fonts.face(FontId::new(0)).unwrap().logical_name(),
            "cmr10"
        );
    }

    #[test]
    fn display_math_breaks_the_paragraph_and_centers_on_its_own_line() {
        let document = layout_source("\\hsize=200pt\\parindent=20pt Before $$x+y$$ After").unwrap();
        let boxes = horizontal_boxes(&document);
        assert_eq!(boxes.len(), 3);
        assert_eq!(line_text(&document, boxes[0]), "Before");
        assert!(
            matches!(&boxes[0].items[0], HItem::Box { boxed, .. } if boxed.items.is_empty() && boxed.width == Scaled::whole_points(20))
        );
        assert!(matches!(boxes[2].items[0], HItem::Glyph(_)));

        let row = boxes[1];
        assert_eq!(row.width, Scaled::whole_points(200));
        let placed = top_level_box_positions(row);
        assert_eq!(placed.len(), 1);
        let (formula_x, formula_width) = placed[0];
        assert_eq!(
            formula_x,
            Scaled::from_sp((row.width - formula_width).raw() / 2)
        );
        assert!(
            row.items
                .iter()
                .any(|item| matches!(item, HItem::Box { .. }))
        );
    }

    #[test]
    fn display_glue_selects_short_or_long_around_the_formula() {
        let controls = "\\hsize=200pt\\parindent=0pt\\abovedisplayskip=12pt\\belowdisplayskip=11pt\\abovedisplayshortskip=1pt\\belowdisplayshortskip=2pt\\predisplaypenalty=123\\postdisplaypenalty=456";
        let short = layout_source(&format!("{controls} A$$x$$B")).unwrap();
        let ((pre, above, interline), (post, below)) =
            display_vertical_spacing(&short, Scaled::whole_points(200));
        assert_eq!((pre, post), (123, 456));
        assert_eq!(above, Glue::fixed(Scaled::whole_points(1)));
        assert_eq!(below, Glue::fixed(Scaled::whole_points(2)));
        assert!(interline.is_some());

        let long = layout_source(&format!(
            "{controls} Before text before text $$x+y+z+w+u+v$$"
        ))
        .unwrap();
        let ((pre, above, interline), (post, below)) =
            display_vertical_spacing(&long, Scaled::whole_points(200));
        assert_eq!((pre, post), (123, 456));
        assert_eq!(above, Glue::fixed(Scaled::whole_points(12)));
        assert_eq!(below, Glue::fixed(Scaled::whole_points(11)));
        assert!(interline.is_some());

        let after_paragraph =
            layout_source("\\hsize=200pt\\parindent=0pt\\parskip=5pt A\\par$$x$$").unwrap();
        assert!(after_paragraph.pages[0].content.items.iter().any(
            |item| matches!(item, VItem::Glue(glue) if *glue == Glue::fixed(Scaled::whole_points(5)))
        ));
    }

    #[test]
    fn display_width_and_indent_position_the_formula_and_number() {
        let width = Scaled::whole_points(200);
        let wide = layout_source("\\hsize=200pt\\parindent=0pt $$x+y$$").unwrap();
        let row = horizontal_boxes(&wide)[0];
        let placed = top_level_box_positions(row);
        let (formula_x, formula_width) = placed[0];
        assert_eq!(
            formula_x,
            Scaled::from_sp((width - formula_width).raw() / 2)
        );

        let indented = layout_source(
            "\\hsize=200pt\\parindent=0pt\\displaywidth=120pt\\displayindent=30pt $$x$$",
        )
        .unwrap();
        let row = horizontal_boxes(&indented)[0];
        let placed = top_level_box_positions(row);
        let (formula_x, formula_width) = placed[0];
        assert_eq!(
            formula_x,
            Scaled::whole_points(30)
                + Scaled::from_sp((Scaled::whole_points(120) - formula_width).raw() / 2)
        );

        let right = layout_source("\\hsize=200pt\\parindent=0pt $$x+y\\eqno(1)$$").unwrap();
        let row = horizontal_boxes(&right)[0];
        let placed = top_level_box_positions(row);
        assert_eq!(placed.len(), 2);
        let (formula_x, formula_width) = placed[0];
        let (number_x, number_width) = placed[1];
        assert_eq!(
            formula_x,
            Scaled::from_sp((width - formula_width).raw() / 2)
        );
        assert_eq!(number_x + number_width, width);

        let left = layout_source("\\hsize=200pt\\parindent=0pt $$x+y\\leqno(1)$$").unwrap();
        let row = horizontal_boxes(&left)[0];
        let placed = top_level_box_positions(row);
        assert_eq!(placed.len(), 2);
        let (number_x, _) = placed[0];
        let (formula_x, formula_width) = placed[1];
        assert_eq!(number_x, Scaled::ZERO);
        assert_eq!(
            formula_x,
            Scaled::from_sp((width - formula_width).raw() / 2)
        );

        let tight = layout_source("\\hsize=110pt\\parindent=0pt $$x+y+z+w+u+v\\eqno(1)$$").unwrap();
        let row = horizontal_boxes(&tight)[0];
        let placed = top_level_box_positions(row);
        let (formula_x, formula_width) = placed[0];
        let (number_x, number_width) = placed[1];
        assert!(formula_x < Scaled::from_sp((Scaled::whole_points(110) - formula_width).raw() / 2));
        assert_eq!(
            formula_x,
            Scaled::from_sp((Scaled::whole_points(110) - formula_width - number_width).raw() / 2)
        );
        assert_eq!(number_x + number_width, Scaled::whole_points(110));
    }

    #[test]
    fn display_math_uses_display_style_for_large_operators() {
        let document = layout_source("$$\\sum$$").unwrap();
        let code = math_glyph_codes("$$\\sum$$")[0];
        let font = FontCatalog::new(RenderOptions::default())
            .load("cmex10")
            .unwrap()
            .1;
        assert_eq!(code, font.next_larger(0x50).unwrap());
        assert!(document.pages[0].content.items.len() >= 4);
    }

    #[test]
    fn ordinary_math_italic_atoms_append_italic_correction_before_spacing() {
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let (_, face) = fonts.load("cmmi10").unwrap();
        let italic_correction = face
            .metrics(b'E', Scaled::whole_points(10))
            .unwrap()
            .italic_correction;
        assert!(italic_correction > Scaled::ZERO);

        let document = layout_source("\\parindent=0pt $E=1$").unwrap();
        let line = horizontal_boxes(&document)[0];
        let position = line
            .items
            .iter()
            .position(|item| matches!(item, HItem::Glyph(glyph) if glyph.code == b'E'))
            .expect("math italic E was rendered");
        assert_eq!(line.items[position + 1], HItem::Kern(italic_correction));
        assert!(matches!(line.items[position + 2], HItem::Glue(_)));
    }

    #[test]
    fn math_scripts_place_superscripts_after_italic_correction_only() {
        let mut fonts = FontCatalog::new(RenderOptions::default());
        let (_, face) = fonts.load("cmmi10").unwrap();
        let italic_correction = face
            .metrics(b'E', Scaled::whole_points(10))
            .unwrap()
            .italic_correction;

        let script_box = |source: &str| -> HBox {
            let document = layout_source(source).unwrap();
            let line = horizontal_boxes(&document)[0];
            line.items
                .iter()
                .find_map(|item| match item {
                    HItem::Box { boxed, .. } if !boxed.items.is_empty() => {
                        Some(boxed.as_ref().clone())
                    }
                    _ => None,
                })
                .expect("scripted atom was boxed")
        };

        let superscript = script_box("\\parindent=0pt $E^2$");
        let base_width = match &superscript.items[0] {
            HItem::Box { boxed, .. } => boxed.width,
            _ => panic!("base atom box expected"),
        };
        let sup_x = match &superscript.items[1] {
            HItem::Box { x_offset, .. } => *x_offset,
            _ => panic!("superscript box expected"),
        };
        assert_eq!(sup_x, base_width + italic_correction);

        let subscript = script_box("\\parindent=0pt $E_2$");
        let base_width = match &subscript.items[0] {
            HItem::Box { boxed, .. } => boxed.width,
            _ => panic!("base atom box expected"),
        };
        let sub_x = match &subscript.items[1] {
            HItem::Box { x_offset, .. } => *x_offset,
            _ => panic!("subscript box expected"),
        };
        assert_eq!(sub_x, base_width);
    }

    #[test]
    fn display_math_inserts_interline_glue_after_above_display_skip() {
        let tall = layout_source(
            "\\hsize=360pt\\parindent=20pt A display interrupts this paragraph without stretching it to a full line: $$\\sum_{i=1}^{n} i = {n(n+1)\\over 2} \\eqno (1)$$ and the text resumes without first-line indentation.",
        )
        .unwrap();
        let ((pre, above, interline), _) =
            display_vertical_spacing(&tall, Scaled::whole_points(360));
        assert_eq!(pre, 10_000);
        assert_eq!(above.width, Scaled::whole_points(12));
        assert_eq!(interline, Some(Glue::fixed(PLAIN_LINESKIP)));

        let medium = layout_source(
            "\\hsize=360pt\\parindent=20pt A second display places its number on the left: $$E=mc^2 \\leqno (2)$$",
        )
        .unwrap();
        let ((pre, above, interline), _) =
            display_vertical_spacing(&medium, Scaled::whole_points(360));
        assert_eq!(pre, 10_000);
        assert_eq!(above.width, Scaled::whole_points(12));
        let interline = interline.expect("display follows a text line");
        assert_eq!(interline.width.raw(), 92_768);
        assert!(interline.width > PLAIN_LINESKIP);
    }

    #[test]
    fn missing_fonts_return_actionable_errors() {
        let options = RenderOptions {
            font_dirs: Vec::new(),
            use_texmf: false,
        };
        let tokens =
            lexer::tokenize("\\font\\missingfont=missingfont\\missingfont missing").unwrap();
        let events = expand::expand(tokens).unwrap();
        let error = layout_with_options(&events, &options).unwrap_err();

        assert!(error.message().contains("cannot find missingfont.tfm"));
    }

    #[test]
    fn direct_boxes_materialize_text_rules_and_target_widths() {
        let document = layout_source("\\hbox{office}\\bye").unwrap();
        let line = horizontal_boxes(&document)[0];
        let nested = line
            .items
            .iter()
            .find_map(|item| match item {
                HItem::Box { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .expect("direct hbox produced a nested box item");
        assert_eq!(line_text(&document, nested), "office");
        assert!(nested.items.iter().any(|item| matches!(
            item,
            HItem::Glyph(glyph) if glyph.code == 14
        )));

        let target = layout_source("\\hbox to 50pt{Hi}\\par\\hbox spread -2pt{Hi}").unwrap();
        let boxes: Vec<&HBox> = horizontal_boxes(&target)
            .into_iter()
            .filter_map(|line| {
                line.items.iter().find_map(|item| match item {
                    HItem::Box { boxed, .. } => Some(boxed.as_ref()),
                    _ => None,
                })
            })
            .collect();
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].width, Scaled::whole_points(50));
        assert!(
            boxes[1].width
                < boxes[1]
                    .items
                    .iter()
                    .map(|item| item.width())
                    .sum::<Scaled>()
        );

        let ruled = layout_source("\\hbox{\\vrule width 2pt height 3pt depth 1pt A}\\bye").unwrap();
        let nested = horizontal_boxes(&ruled)[0]
            .items
            .iter()
            .find_map(|item| match item {
                HItem::Box { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .unwrap();
        assert!(nested.items.iter().any(|item| matches!(
            item,
            HItem::Rule { width, height, depth }
                if *width == Scaled::whole_points(2)
                    && *height == Scaled::whole_points(3)
                    && *depth == Scaled::whole_points(1)
        )));
    }

    #[test]
    fn plain_bye_fills_and_ships_the_final_page() {
        let document = layout_source(
            "\\def\\bye{\\par\\vfill\\supereject\\end}\\def\\supereject{\\par\\penalty-20000}\\vsize=100pt Hello\\bye ignored",
        )
        .unwrap();

        assert_eq!(document.pages.len(), 1);
        let page = &document.pages[0];
        assert_eq!(page.content.height, Scaled::whole_points(100));
        let fill = page
            .content
            .items
            .iter()
            .find_map(|item| match item {
                VItem::OrderedGlue(glue) if glue.stretch_order == crate::boxes::GlueOrder::Fill => {
                    Some(*glue)
                }
                _ => None,
            })
            .expect("vfill remains as fill-order glue");
        assert!(fill.width > Scaled::ZERO);
        assert_eq!(lines(&document), ["Hello"]);
    }

    #[test]
    fn forced_vertical_penalties_start_a_new_page() {
        let document = layout_source(
            "\\vsize=100pt First\\par\\penalty-10000 Second\\par\\penalty-20000 Third",
        )
        .unwrap();

        assert_eq!(document.pages.len(), 3);
        assert_eq!(lines(&document), ["First", "Second", "Third"]);
        assert_eq!(document.pages[0].content.height, Scaled::whole_points(100));
        assert_eq!(document.pages[1].content.height, Scaled::whole_points(100));
        assert!(document.pages[2].content.height < Scaled::whole_points(100));
    }

    #[test]
    fn horizontal_fill_glue_stretches_inside_fixed_width_boxes() {
        let document = layout_source("\\hbox to 50pt{A\\hfill B}\\bye").unwrap();
        let line = horizontal_boxes(&document)[0];
        let nested = line
            .items
            .iter()
            .find_map(|item| match item {
                HItem::Box { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .expect("fixed-width box is nested in the page line");

        assert_eq!(nested.width, Scaled::whole_points(50));
        assert_eq!(
            nested.items.iter().map(HItem::width).sum::<Scaled>(),
            Scaled::whole_points(50)
        );
        assert!(nested.items.iter().any(|item| matches!(
            item,
            HItem::OrderedGlue(glue)
                if glue.stretch_order == crate::boxes::GlueOrder::Fill
                    && glue.width > Scaled::ZERO
        )));
    }

    #[test]
    fn materialized_box_registers_preserve_text_dimensions_and_group_scope() {
        let document = layout_source(
            "\\setbox0=\\hbox{office}\\wd0=30pt \\copy0 X\\par{\\setbox0=\\hbox{local}}\\box0",
        )
        .unwrap();
        assert_eq!(lines(&document).join(""), "officeXoffice");
        let materialized: Vec<Scaled> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Box { boxed, advance, .. } if !boxed.items.is_empty() => Some(*advance),
                _ => None,
            })
            .collect();
        assert_eq!(materialized, [Scaled::whole_points(30); 2]);
    }

    #[test]
    fn leaders_expand_to_adjusted_glue_with_a_repeating_pattern() {
        let document =
            layout_source("\\hbox to 120pt{Dots\\cleaders\\hbox{+}\\hfill End}\\bye").unwrap();
        let line = horizontal_boxes(&document)[0];
        let leader = all_items(line)
            .into_iter()
            .find_map(|item| match item {
                HItem::Leader { glue, kind, .. } => Some((*glue, *kind)),
                _ => None,
            })
            .expect("leaders produced a horizontal leader node");
        assert_eq!(leader.1, LeaderKind::Cleaders);
        assert!(leader.0.width > Scaled::ZERO);
        assert!(leader.0.stretch > Scaled::ZERO);
    }

    #[test]
    fn raise_lower_moveright_moveleft_kerns_and_vertical_rules_are_materialized() {
        let document = layout_source(
            "\\setbox0=\\hbox{R}\\hbox{A\\raise 5pt\\copy0 B\\lower 3pt\\copy0 C}\\par\\vbox{\\moveright 20pt\\hbox{R}\\moveleft 10pt\\hbox{L}\\kern 2pt\\hrule width 80pt height 1pt depth 0pt}",
        )
        .unwrap();
        let shifts: Vec<Scaled> = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .filter_map(|item| match item {
                HItem::Box { shift, .. } if *shift != Scaled::ZERO => Some(*shift),
                _ => None,
            })
            .collect();
        assert_eq!(shifts, [Scaled::whole_points(5), -Scaled::whole_points(3)]);

        let vbox = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .expect("vertical box materialized");
        let offsets: Vec<Scaled> = vbox
            .items
            .iter()
            .filter_map(|item| match item {
                VItem::Positioned { x_offset, .. } => Some(*x_offset),
                _ => None,
            })
            .collect();
        assert_eq!(
            offsets,
            [Scaled::whole_points(20), -Scaled::whole_points(10)]
        );
        assert!(
            vbox.items.iter().any(
                |item| matches!(item, VItem::Kern(width) if *width == Scaled::whole_points(2))
            )
        );
        assert!(vbox.items.iter().any(|item| matches!(item, VItem::Rule { width, height, depth } if *width == Scaled::whole_points(80) && *height == Scaled::whole_points(1) && *depth == Scaled::ZERO)));
    }

    #[test]
    fn unboxing_lastbox_vsplit_and_vadjust_keep_vertical_order() {
        let extracted = layout_source(
            "\\setbox0=\\vbox{\\hbox{One}\\hbox{Two}}\\setbox1=\\hbox{}\\vbox{\\unvbox0\\global\\setbox1=\\lastbox}\\box1",
        )
        .unwrap();
        let extracted_text: String = lines(&extracted)
            .join("")
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        assert_eq!(extracted_text, "OneTwo");

        let split = layout_source(
            "\\setbox0=\\vbox{\\hbox{One}\\hbox{Two}}\\setbox1=\\vsplit0 to 12pt\\box1\\box0",
        )
        .unwrap();
        let split_height = horizontal_boxes(&split)
            .into_iter()
            .flat_map(all_items)
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.height),
                _ => None,
            });
        assert_eq!(split_height, Some(Scaled::whole_points(12)));

        let adjusted = layout_source("Before\\vadjust{\\kern 2pt\\hbox{Adj}}\\par After").unwrap();
        let items = &adjusted.pages[0].content.items;
        let adjustment = items
            .iter()
            .position(|item| matches!(item, VItem::VBox(boxed) if boxed.items.iter().any(|inner| matches!(inner, VItem::HBox(_)))))
            .expect("vadjust material is inserted after its paragraph line");
        assert!(matches!(items[adjustment - 1], VItem::HBox(_)));
        assert!(
            items[adjustment + 1..]
                .iter()
                .any(|item| matches!(item, VItem::HBox(_)))
        );
    }

    #[test]
    fn math_boxes_vcenter_and_boxmaxdepth_use_materialized_metrics() {
        let source = "$a+\\hbox{text}+b$ $$\\vcenter{\\vbox{\\hbox{Top}\\hbox{Bottom}}}+x$$";
        assert!(!math_box_shifts(source).is_empty());

        let document =
            layout_source("\\boxmaxdepth=2pt\\vbox{\\hbox{g}\\hrule width10pt height0pt depth8pt}")
                .unwrap();
        let depth = horizontal_boxes(&document)
            .into_iter()
            .flat_map(all_items)
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.depth),
                _ => None,
            });
        assert_eq!(depth, Some(Scaled::whole_points(2)));
    }

    #[test]
    fn vertical_boxes_compute_natural_dimensions_and_vtop_baselines() {
        let document = layout_source("\\vbox{\\hbox{A}\\hbox{B}}\\bye").unwrap();
        let line = horizontal_boxes(&document)[0];
        let boxed = line
            .items
            .iter()
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .expect("direct vbox produced a nested vertical box");
        let VItem::HBox(first) = &boxed.items[0] else {
            panic!("first vertical child is a line box");
        };
        let VItem::HBox(last) = boxed.items.last().unwrap() else {
            panic!("last vertical child is a line box");
        };
        assert_eq!(boxed.width, first.width.max(last.width));
        assert_eq!(boxed.depth, last.depth);
        assert_eq!(boxed.height, first.height + Scaled::whole_points(12));

        let top = layout_source("\\vtop{\\hbox{A}\\hbox{B}}\\bye").unwrap();
        let line = horizontal_boxes(&top)[0];
        let boxed = line
            .items
            .iter()
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .unwrap();
        assert_eq!(boxed.height, first.height);
        assert_eq!(
            boxed.height + boxed.depth,
            first.height + Scaled::whole_points(12)
        );
    }

    #[test]
    fn inline_boxes_join_surrounding_text_and_showlists_reports_modes() {
        let document = layout_source(
            "A\\hbox{B}C\\par\\vbox{text\\par\\showlists}\\par\\hbox{office\\showlists}",
        )
        .unwrap();
        assert!(lines(&document).iter().any(|line| line == "ABC"));
        let messages: Vec<&str> = document
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.level == DiagnosticLevel::Message)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert!(messages.iter().any(|message| {
            message.contains("internal vertical mode") && message.contains("box Horizontal")
        }));
        assert!(messages.iter().any(|message| {
            message.contains("restricted horizontal mode") && message.contains("glyph ")
        }));
    }

    #[test]
    fn showbox_diagnostics_reach_the_typeset_document() {
        let document = crate::typeset(
            &format!("{PLAIN_CATCODES}\\font\\tenrm=cmr10 \\tenrm \\setbox0=\\hbox{{hi\\vrule width 2pt height 3pt depth 1pt}}\\showbox0\\hbox{{ok}}\\bye"),
            &RenderOptions::default(),
        )
        .unwrap();
        assert!(document.diagnostics.iter().any(|diagnostic| {
            diagnostic.message.contains("box 0:")
                && diagnostic.message.contains("rule width=131072sp")
        }));
    }
}
