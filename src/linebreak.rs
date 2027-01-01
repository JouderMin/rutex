//! TeX82-style Knuth-Plass paragraph breaking.
//!
//! The implementation evaluates TeX badness, adjustment ratios, four fitness
//! classes, penalties, adjacent-line demerits, hyphen penalties, and the
//! standard pretolerance, tolerance, and emergency passes. Overfull active
//! lines are deactivated, and an artificial break keeps a paragraph complete
//! when TeX's normal feasibility conditions cannot. Breaks can occur at
//! interword glue, eligible penalties, and discretionary nodes.

use std::array;

use crate::boxes::{
    FORCED_BREAK_PENALTY, GlueOrder, HBox, HItem, INFINITE_PENALTY, OrderedGlue, Scaled,
    accumulate_item_metrics,
};

const INF_BAD: i64 = 10_000;
// TeX treats overfull lines as worse than the largest permitted tolerance.
const AWFUL_BAD: i64 = INF_BAD + 1;

/// Parameters and costs used while choosing paragraph breakpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBreakOptions {
    /// Badness threshold for the first pass, which ignores discretionary breaks.
    /// A negative value skips this pass.
    pub pretolerance: i64,
    /// Badness threshold for the second, hyphenating pass.
    pub tolerance: i64,
    /// Extra stretch added to each line during the emergency pass.
    pub emergency_stretch: Scaled,
    /// Base term added to badness when calculating line demerits.
    pub line_penalty: i64,
    /// Additional squared cost for a hyphenation discretionary break.
    pub hyphen_penalty: i32,
    /// Additional squared cost for a break after an explicit hyphen character.
    pub ex_hyphen_penalty: i32,
    /// Penalty when consecutive lines have non-adjacent fitness classes.
    pub adjacent_demerits: i64,
    /// Penalty for two consecutive hyphenated lines.
    pub double_hyphen_demerits: i64,
    /// Penalty when a hyphenated penultimate line precedes the last line.
    pub final_hyphen_demerits: i64,
    /// Requested difference from the optimal line count; cleared after each paragraph.
    pub looseness: i32,
}

impl Default for LineBreakOptions {
    fn default() -> Self {
        Self {
            pretolerance: 0,
            tolerance: 10_000,
            emergency_stretch: Scaled::ZERO,
            line_penalty: 0,
            hyphen_penalty: 0,
            ex_hyphen_penalty: 0,
            adjacent_demerits: 0,
            double_hyphen_demerits: 0,
            final_hyphen_demerits: 0,
            looseness: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineGlue {
    pub left: OrderedGlue,
    pub right: OrderedGlue,
    pub parfill: OrderedGlue,
}

impl Default for LineGlue {
    fn default() -> Self {
        Self {
            left: OrderedGlue::fixed(Scaled::ZERO),
            right: OrderedGlue::fixed(Scaled::ZERO),
            parfill: OrderedGlue::fixed(Scaled::ZERO),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LineShape<'a> {
    pub hsize: Scaled,
    pub hang_indent: Scaled,
    pub hang_after: i32,
    pub parshape: &'a [(Scaled, Scaled)],
}

impl<'a> LineShape<'a> {
    pub fn uniform(hsize: Scaled) -> Self {
        Self {
            hsize,
            hang_indent: Scaled::ZERO,
            hang_after: 1,
            parshape: &[],
        }
    }

    fn is_uniform(&self) -> bool {
        self.parshape.is_empty() && self.hang_indent == Scaled::ZERO
    }

    fn spec(&self, line_index: usize) -> (Scaled, Scaled) {
        if let Some(last) = self.parshape.last() {
            let entry = self.parshape.get(line_index).unwrap_or(last);
            return *entry;
        }
        let line_number = line_index as i32 + 1;
        let indented = if self.hang_after >= 0 {
            line_number > self.hang_after
        } else {
            line_number <= -self.hang_after
        };
        (
            if indented {
                self.hang_indent
            } else {
                Scaled::ZERO
            },
            self.hsize,
        )
    }

    fn indent(&self, line_index: usize) -> Scaled {
        self.spec(line_index).0
    }

    fn width(&self, line_index: usize, fallback: Scaled) -> Scaled {
        if self.parshape.is_empty() {
            fallback
        } else {
            self.spec(line_index).1
        }
    }
}

fn glue_is_zero(glue: OrderedGlue) -> bool {
    glue.width == Scaled::ZERO && glue.stretch == Scaled::ZERO && glue.shrink == Scaled::ZERO
}

#[derive(Debug, Clone, Copy)]
struct Breakpoint {
    index: usize,
    penalty: i32,
    hyphenated: bool,
}

#[derive(Debug, Clone, Copy)]
struct Path {
    demerits: i64,
    previous: Option<(u32, u32, u32)>,
    ratio: f64,
    order: u8,
}

#[derive(Debug, Clone, Copy)]
struct LineScore {
    ratio: f64,
    badness: i64,
    fitness: usize,
    order: u8,
}

#[derive(Debug, Clone, Copy, Default)]
struct Metrics {
    width: i64,
    stretch: i64,
    stretch_order: u8,
    shrink: i64,
    shrink_order: u8,
}

#[derive(Debug, Clone, Copy)]
struct Pass {
    threshold: i64,
    allow_discretionaries: bool,
    emergency_stretch: i64,
    allow_artificial: bool,
}

#[derive(Debug, Clone)]
struct PassResult {
    lines: Vec<HBox>,
    artificial: bool,
    actual_looseness: i32,
}

struct ArtificialChoice {
    demerits: i64,
    previous: Option<(u32, u32, u32)>,
    score: LineScore,
}

/// Breaks a paragraph using TeX's default line-breaking parameters.
pub fn break_paragraph(items: &[HItem], target_width: Scaled) -> Vec<HBox> {
    break_paragraph_with_options(items, target_width, LineBreakOptions::default())
}

/// Breaks a paragraph into horizontal boxes using TeX82-style Knuth-Plass optimization.
///
/// Pass one uses pretolerance and ignores discretionary nodes. If it fails,
/// pass two uses tolerance and enables discretionary breaks. If that also
/// needs artificial overfull breaks and emergency stretch is positive, a third
/// pass keeps the same tolerance and adds emergency stretch to every line.
/// Overfull predecessor states are deactivated at their first overfull
/// breakpoint. Each pass minimizes total demerits across fitness classes and
/// retains TeX's forced final line with infinite parfillskip stretch.
/// Discretionary nodes supply explicit and dictionary-generated hyphenation
/// opportunities. A nonzero looseness retries later passes until the requested
/// line-count change is possible or the final pass is reached.
pub fn break_paragraph_with_options(
    items: &[HItem],
    target_width: Scaled,
    options: LineBreakOptions,
) -> Vec<HBox> {
    let mut workspace = LineBreakWorkspace::default();
    break_paragraph_with_hyphenation(
        items,
        None,
        target_width,
        options,
        true,
        LineGlue::default(),
        LineShape::uniform(target_width),
        &mut workspace,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn break_paragraph_with_hyphenation(
    items: &[HItem],
    hyphenated_items: Option<&[HItem]>,
    target_width: Scaled,
    options: LineBreakOptions,
    ragged_last: bool,
    line_glue: LineGlue,
    line_shape: LineShape<'_>,
    workspace: &mut LineBreakWorkspace,
) -> Vec<HBox> {
    let has_internal_forced_break = items
        .iter()
        .take(items.len().saturating_sub(1))
        .any(is_forced_break);
    if !items.is_empty() && !has_internal_forced_break {
        return break_block(
            items,
            hyphenated_items.unwrap_or(items),
            target_width,
            ragged_last,
            options,
            line_glue,
            line_shape,
            workspace,
        );
    }
    let blocks: Vec<&[HItem]> = items.split_inclusive(is_forced_break).collect();
    let hyphenated_blocks: Option<Vec<&[HItem]>> =
        hyphenated_items.map(|items| items.split_inclusive(is_forced_break).collect());
    let matching_hyphenated_blocks = hyphenated_blocks
        .as_ref()
        .filter(|alternate| alternate.len() == blocks.len());
    let block_count = blocks.len();
    let mut lines = Vec::new();

    for (index, block) in blocks.into_iter().enumerate() {
        let alternate = matching_hyphenated_blocks.map_or(block, |alternate| alternate[index]);
        lines.extend(break_block(
            block,
            alternate,
            target_width,
            ragged_last && index + 1 == block_count,
            options,
            line_glue,
            line_shape,
            workspace,
        ));
    }

    lines
}

fn is_forced_break(item: &HItem) -> bool {
    matches!(
        item,
        HItem::Penalty(penalty) if *penalty <= FORCED_BREAK_PENALTY
    )
}

#[allow(clippy::too_many_arguments)]
fn break_block(
    unhyphenated: &[HItem],
    hyphenated: &[HItem],
    target_width: Scaled,
    ragged_last: bool,
    options: LineBreakOptions,
    line_glue: LineGlue,
    line_shape: LineShape<'_>,
    workspace: &mut LineBreakWorkspace,
) -> Vec<HBox> {
    if let Some(lines) = try_first_pass_with(
        unhyphenated,
        target_width,
        ragged_last,
        options,
        line_glue,
        line_shape,
        workspace,
    ) {
        return lines;
    }

    let second = Pass {
        threshold: options.tolerance.clamp(0, INF_BAD),
        allow_discretionaries: true,
        emergency_stretch: 0,
        allow_artificial: true,
    };
    let fallback = break_block_once(
        hyphenated,
        target_width,
        ragged_last,
        options,
        second,
        line_glue,
        line_shape,
        workspace,
    )
    .expect("the tolerance pass can always create an artificial break");
    let looseness_satisfied =
        options.looseness == 0 || fallback.actual_looseness == options.looseness;
    if looseness_satisfied && (options.looseness != 0 || !fallback.artificial)
        || options.emergency_stretch <= Scaled::ZERO
    {
        return fallback.lines;
    }

    let emergency = Pass {
        threshold: options.tolerance.clamp(0, INF_BAD),
        allow_discretionaries: true,
        emergency_stretch: options.emergency_stretch.raw().max(0),
        allow_artificial: true,
    };
    if let Some(result) = break_block_once(
        hyphenated,
        target_width,
        ragged_last,
        options,
        emergency,
        line_glue,
        line_shape,
        workspace,
    ) {
        result.lines
    } else {
        fallback.lines
    }
}

pub(crate) fn try_first_pass_with(
    items: &[HItem],
    target_width: Scaled,
    ragged_last: bool,
    options: LineBreakOptions,
    line_glue: LineGlue,
    line_shape: LineShape<'_>,
    scratch: &mut LineBreakWorkspace,
) -> Option<Vec<HBox>> {
    if options.pretolerance < 0 {
        return None;
    }
    let first = Pass {
        threshold: options.pretolerance.clamp(0, INF_BAD),
        allow_discretionaries: false,
        emergency_stretch: 0,
        allow_artificial: false,
    };
    let result = break_block_once(
        items,
        target_width,
        ragged_last,
        options,
        first,
        line_glue,
        line_shape,
        scratch,
    )?;
    (options.looseness == 0 || result.actual_looseness == options.looseness).then_some(result.lines)
}

#[derive(Debug, Clone, Copy)]
struct PathRow {
    start: usize,
    slots: usize,
}

#[derive(Default)]
pub(crate) struct LineBreakWorkspace {
    breakpoints: Vec<Breakpoint>,
    widths: Vec<i64>,
    stretches: [Vec<i64>; 4],
    shrinks: [Vec<i64>; 4],
    first_overfull: Vec<usize>,
    paths: Vec<[Option<Path>; 4]>,
    rows: Vec<PathRow>,
    line_steps: Vec<(Option<usize>, usize, f64, u8)>,
    line_metrics: Vec<Metrics>,
    line_metric_rows: Vec<usize>,
    start_metrics: Vec<Metrics>,
}

#[allow(clippy::too_many_arguments)]
fn break_block_once(
    block: &[HItem],
    target_width: Scaled,
    ragged_last: bool,
    options: LineBreakOptions,
    pass: Pass,
    line_glue: LineGlue,
    line_shape: LineShape<'_>,
    scratch: &mut LineBreakWorkspace,
) -> Option<PassResult> {
    let LineBreakWorkspace {
        breakpoints,
        widths,
        stretches,
        shrinks,
        first_overfull,
        paths,
        rows,
        line_steps,
        line_metrics,
        line_metric_rows,
        start_metrics,
    } = scratch;
    breakpoints.clear();
    for (index, item) in block.iter().enumerate() {
        match item {
            HItem::Glue(_) | HItem::OrderedGlue(_) | HItem::Leader { .. } => {
                breakpoints.push(Breakpoint {
                    index,
                    penalty: 0,
                    hyphenated: false,
                });
            }
            HItem::Penalty(penalty) if *penalty < INFINITE_PENALTY => {
                breakpoints.push(Breakpoint {
                    index,
                    penalty: *penalty,
                    hyphenated: index > 0
                        && matches!(&block[index - 1], HItem::Glyph(glyph) if glyph.code == b'-'),
                });
            }
            HItem::Discretionary(_) if pass.allow_discretionaries => {
                breakpoints.push(Breakpoint {
                    index,
                    penalty: options.hyphen_penalty,
                    hyphenated: true,
                });
            }
            HItem::Glyph(_)
            | HItem::Kern(_)
            | HItem::Rule { .. }
            | HItem::Box { .. }
            | HItem::VBox { .. }
            | HItem::Penalty(_)
            | HItem::Adjustment(_)
            | HItem::Whatsit(_)
            | HItem::Discretionary(_) => {}
        }
    }

    let ends_with_forced_break = breakpoints.last().is_some_and(|breakpoint| {
        breakpoint.index + 1 == block.len() && breakpoint.penalty <= FORCED_BREAK_PENALTY
    });
    if !ends_with_forced_break {
        breakpoints.push(Breakpoint {
            index: block.len(),
            penalty: FORCED_BREAK_PENALTY,
            hyphenated: false,
        });
    }

    prefix_sums(block, widths, stretches, shrinks);
    let start_overfull = first_overfull_breakpoints(
        block,
        breakpoints,
        widths,
        stretches,
        shrinks,
        target_width,
        pass.allow_discretionaries,
        line_glue,
        line_shape,
        first_overfull,
        line_metrics,
        line_metric_rows,
        start_metrics,
    );
    let uniform_shape = line_shape.is_uniform();
    let track_line_counts = options.looseness != 0 || !uniform_shape;
    paths.clear();
    rows.clear();
    let mut max_slots = 0usize;
    let mut used_artificial = false;
    for break_index in 0..breakpoints.len() {
        let is_ragged_final = ragged_last && break_index + 1 == breakpoints.len();
        let slot_count = if track_line_counts {
            max_slots.saturating_add(1)
        } else {
            1
        };
        let row_start = paths.len();
        paths.resize(row_start + slot_count, array::from_fn(|_| None));

        if break_index <= start_overfull
            && let Some((score, demerits)) = score_transition(
                add_line_indent(start_metrics[break_index], line_shape.indent(0)),
                breakpoints[break_index],
                false,
                line_shape.width(0, target_width),
                is_ragged_final,
                options,
                pass,
            )
        {
            paths[row_start][score.fitness] = Some(Path {
                demerits,
                previous: None,
                ratio: score.ratio,
                order: score.order,
            });
        }

        let (completed, current_rows) = paths.split_at_mut(row_start);
        for previous_break in 0..break_index {
            if break_index > first_overfull[previous_break] {
                continue;
            }
            let previous_row = rows[previous_break];
            if completed[previous_row.start..previous_row.start + previous_row.slots]
                .iter()
                .all(|states| states.iter().all(Option::is_none))
            {
                continue;
            }
            for previous_slot in 0..previous_row.slots {
                let previous_states = &completed[previous_row.start + previous_slot];
                let destination_slot = if track_line_counts {
                    previous_slot + 1
                } else {
                    0
                };
                let line_number = if track_line_counts {
                    previous_slot + 1
                } else {
                    0
                };
                let metrics = add_line_indent(
                    line_metrics
                        [line_metric_rows[previous_break] + break_index - previous_break - 1],
                    line_shape.indent(line_number),
                );
                let line_target = line_shape.width(line_number, target_width);
                let Some((score, line_demerits)) = score_transition(
                    metrics,
                    breakpoints[break_index],
                    breakpoints[previous_break].hyphenated,
                    line_target,
                    is_ragged_final,
                    options,
                    pass,
                ) else {
                    continue;
                };
                let destination = &mut current_rows[destination_slot];
                for (previous_fitness, previous_path) in previous_states.iter().enumerate() {
                    let Some(previous_path) = *previous_path else {
                        continue;
                    };
                    let mut demerits = previous_path.demerits.saturating_add(line_demerits);
                    if previous_fitness.abs_diff(score.fitness) > 1 {
                        demerits = demerits.saturating_add(options.adjacent_demerits);
                    }
                    let replace = destination[score.fitness]
                        .is_none_or(|existing| demerits < existing.demerits);
                    if replace {
                        destination[score.fitness] = Some(Path {
                            demerits,
                            previous: Some((
                                previous_break as u32,
                                previous_fitness as u32,
                                previous_slot as u32,
                            )),
                            ratio: score.ratio,
                            order: score.order,
                        });
                    }
                }
            }
        }
        let row = PathRow {
            start: row_start,
            slots: slot_count,
        };
        rows.push(row);
        max_slots = max_slots.max(slot_count);
        if pass.allow_artificial {
            for destination_slot in 0..slot_count {
                if paths[row_start + destination_slot]
                    .iter()
                    .all(Option::is_none)
                {
                    used_artificial |= insert_artificial_break(
                        paths,
                        rows,
                        break_index,
                        destination_slot,
                        breakpoints,
                        target_width,
                        ragged_last,
                        start_overfull,
                        first_overfull,
                        track_line_counts,
                        line_metrics,
                        line_metric_rows,
                        start_metrics,
                        line_shape,
                        options,
                    );
                }
            }
        }
    }

    let last_index = breakpoints.len() - 1;
    let last_row = rows[last_index];
    let last_states = &paths[last_row.start..last_row.start + last_row.slots];
    let best = last_states
        .iter()
        .enumerate()
        .flat_map(|(slot, states)| {
            states
                .iter()
                .enumerate()
                .filter_map(move |(fitness, path)| path.map(|path| (slot, fitness, path.demerits)))
        })
        .min_by_key(|(_, _, demerits)| *demerits)?;
    let mut selected = best;
    let mut actual_looseness = 0i64;
    if track_line_counts {
        let best_line_count = best.0 as i64 + 1;
        let requested = i64::from(options.looseness);
        for (slot, states) in last_states.iter().enumerate() {
            let difference = slot as i64 + 1 - best_line_count;
            for (fitness, path) in states.iter().enumerate() {
                let Some(path) = path else {
                    continue;
                };
                let closer = if requested > 0 {
                    difference > actual_looseness && difference <= requested
                } else {
                    difference < actual_looseness && difference >= requested
                };
                if closer || (difference == actual_looseness && path.demerits < selected.2) {
                    selected = (slot, fitness, path.demerits);
                    actual_looseness = difference;
                }
            }
        }
    }

    line_steps.clear();
    let mut current = (last_index, selected.1, selected.0);
    loop {
        let row = rows[current.0];
        let path = paths[row.start + current.2][current.1].expect("path chain is valid");
        let previous = path
            .previous
            .map(|(index, fitness, slot)| (index as usize, fitness as usize, slot as usize));
        line_steps.push((
            previous.map(|(index, _, _)| index),
            current.0,
            path.ratio,
            path.order,
        ));
        match previous {
            Some(previous) => current = previous,
            None => break,
        }
    }
    line_steps.reverse();

    let line_count = line_steps.len();
    Some(PassResult {
        artificial: used_artificial,
        actual_looseness: actual_looseness as i32,
        lines: line_steps
            .iter()
            .enumerate()
            .map(
                |(line_index, &(previous_break, break_index, ratio, order))| {
                    let (mut boxed, first_glue) = materialize_line(
                        block,
                        breakpoints,
                        previous_break,
                        break_index,
                        ratio,
                        order,
                        line_glue,
                        line_index + 1 == line_count,
                        line_shape,
                        line_index,
                    );
                    let is_ragged_final = ragged_last && line_index + 1 == line_count;
                    let line_target = line_shape.width(line_index, target_width);
                    if !is_ragged_final
                        && ratio.is_finite()
                        && ratio >= -1.0
                        && boxed.width != line_target
                        && let Some(glue_index) = first_glue
                    {
                        let residual = line_target - boxed.width;
                        let adjusted = match &mut boxed.items[glue_index] {
                            HItem::Glue(glue) => {
                                glue.width += residual;
                                true
                            }
                            HItem::OrderedGlue(glue) => {
                                glue.width += residual;
                                true
                            }
                            _ => false,
                        };
                        if adjusted {
                            boxed.width += residual;
                        }
                    }
                    boxed
                },
            )
            .collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn materialize_line(
    block: &[HItem],
    breakpoints: &[Breakpoint],
    previous_break: Option<usize>,
    break_index: usize,
    ratio: f64,
    order: u8,
    line_glue: LineGlue,
    final_line: bool,
    line_shape: LineShape<'_>,
    line_index: usize,
) -> (HBox, Option<usize>) {
    let start = previous_break.map_or(0, |index| breakpoints[index].index + 1);
    let end = breakpoints[break_index].index;
    let mut items = Vec::with_capacity(end.saturating_sub(start) + 2);
    let setting_ratio = if ratio.is_finite() {
        ratio.max(-1.0)
    } else {
        0.0
    };
    let mut width = Scaled::ZERO;
    let mut height = Scaled::ZERO;
    let mut depth = Scaled::ZERO;
    let mut first_glue = None;
    let push_item = |items: &mut Vec<HItem>,
                     item: &HItem,
                     width: &mut Scaled,
                     height: &mut Scaled,
                     depth: &mut Scaled,
                     first_glue: &mut Option<usize>| {
        let materialized = if let Some(glue) = item.glue() {
            let matching = if setting_ratio >= 0.0 {
                glue.stretch != Scaled::ZERO && glue.stretch_order.rank() == order
            } else {
                glue.shrink != Scaled::ZERO && glue.shrink_order.rank() == order
            };
            if matching {
                first_glue.get_or_insert(items.len());
            }
            HItem::from_ordered_glue(glue.adjusted_at(setting_ratio, GlueOrder::from_rank(order)))
        } else {
            item.clone()
        };
        accumulate_item_metrics(&materialized, width, height, depth);
        items.push(materialized);
    };
    if !glue_is_zero(line_glue.left) {
        push_item(
            &mut items,
            &HItem::OrderedGlue(line_glue.left),
            &mut width,
            &mut height,
            &mut depth,
            &mut first_glue,
        );
    }
    let indent = line_shape.indent(line_index);
    if indent != Scaled::ZERO {
        push_item(
            &mut items,
            &HItem::Kern(indent),
            &mut width,
            &mut height,
            &mut depth,
            &mut first_glue,
        );
    }
    if let Some(previous) = previous_break
        && let Some(HItem::Discretionary(discretionary)) = block.get(breakpoints[previous].index)
    {
        for item in &discretionary.post_break {
            push_item(
                &mut items,
                item,
                &mut width,
                &mut height,
                &mut depth,
                &mut first_glue,
            );
        }
    }

    for item in &block[start..end] {
        match item {
            HItem::Discretionary(discretionary) => {
                for item in &discretionary.no_break {
                    push_item(
                        &mut items,
                        item,
                        &mut width,
                        &mut height,
                        &mut depth,
                        &mut first_glue,
                    );
                }
            }
            other => push_item(
                &mut items,
                other,
                &mut width,
                &mut height,
                &mut depth,
                &mut first_glue,
            ),
        }
    }

    if let Some(HItem::Discretionary(discretionary)) = block.get(end) {
        for item in &discretionary.pre_break {
            push_item(
                &mut items,
                item,
                &mut width,
                &mut height,
                &mut depth,
                &mut first_glue,
            );
        }
    }
    if !glue_is_zero(line_glue.right) {
        push_item(
            &mut items,
            &HItem::OrderedGlue(line_glue.right),
            &mut width,
            &mut height,
            &mut depth,
            &mut first_glue,
        );
    }
    if final_line && !glue_is_zero(line_glue.parfill) {
        push_item(
            &mut items,
            &HItem::OrderedGlue(line_glue.parfill),
            &mut width,
            &mut height,
            &mut depth,
            &mut first_glue,
        );
    }
    (
        HBox {
            width,
            height,
            depth,
            items,
        },
        first_glue,
    )
}

fn score_transition(
    metrics: Metrics,
    breakpoint: Breakpoint,
    previous_hyphenated: bool,
    target_width: Scaled,
    ragged_final: bool,
    options: LineBreakOptions,
    pass: Pass,
) -> Option<(LineScore, i64)> {
    let natural = Scaled::from_sp(metrics.width);
    let stretch = if metrics.stretch_order == 0 {
        metrics.stretch.saturating_add(pass.emergency_stretch)
    } else {
        metrics.stretch
    };
    let score = score_line(
        natural,
        stretch,
        metrics.stretch_order,
        metrics.shrink,
        metrics.shrink_order,
        target_width,
        ragged_final,
    )?;
    if score.badness > pass.threshold {
        return None;
    }

    let penalty = i64::from(breakpoint.penalty);
    let base = options.line_penalty.saturating_add(score.badness);
    let mut demerits = if base > 0 {
        base.saturating_mul(base)
    } else {
        0
    };
    if penalty >= 0 {
        demerits = demerits.saturating_add(penalty.pow(2));
    } else if penalty > i64::from(FORCED_BREAK_PENALTY) {
        demerits = demerits.saturating_sub(penalty.pow(2));
    }
    if breakpoint.hyphenated && previous_hyphenated {
        demerits = demerits.saturating_add(options.double_hyphen_demerits);
    }
    if ragged_final && previous_hyphenated {
        demerits = demerits.saturating_add(options.final_hyphen_demerits);
    }

    Some((score, demerits))
}

#[allow(clippy::too_many_arguments)]
fn first_overfull_breakpoints(
    block: &[HItem],
    breakpoints: &[Breakpoint],
    widths: &[i64],
    stretches: &[Vec<i64>; 4],
    shrinks: &[Vec<i64>; 4],
    target_width: Scaled,
    allow_discretionaries: bool,
    line_glue: LineGlue,
    line_shape: LineShape<'_>,
    first_overfull: &mut Vec<usize>,
    line_metrics: &mut Vec<Metrics>,
    line_metric_rows: &mut Vec<usize>,
    start_metrics: &mut Vec<Metrics>,
) -> usize {
    first_overfull.clear();
    line_metrics.clear();
    line_metric_rows.clear();
    line_metric_rows.reserve(breakpoints.len() + 1);
    let target = if line_shape.parshape.is_empty() {
        target_width.raw()
    } else {
        (0..breakpoints.len())
            .map(|line| line_shape.width(line, target_width).raw())
            .max()
            .unwrap_or(target_width.raw())
    };
    for previous in 0..breakpoints.len() {
        line_metric_rows.push(line_metrics.len());
        let mut first = breakpoints.len();
        for candidate in previous + 1..breakpoints.len() {
            let mut metrics = if allow_discretionaries {
                transition_metrics(
                    block,
                    breakpoints,
                    widths,
                    stretches,
                    shrinks,
                    Some(previous),
                    candidate,
                    line_glue,
                )
            } else {
                prefix_metrics(
                    widths,
                    stretches,
                    shrinks,
                    breakpoints[previous].index + 1,
                    breakpoints[candidate].index,
                )
            };
            if !allow_discretionaries {
                metrics = add_line_glue(metrics, line_glue, candidate + 1 == breakpoints.len());
            }
            let overfull =
                metrics.width > target && metrics.width.saturating_sub(metrics.shrink) > target;
            line_metrics.push(metrics);
            if overfull {
                first = candidate;
                break;
            }
        }
        first_overfull.push(first);
    }
    line_metric_rows.push(line_metrics.len());

    start_metrics.clear();
    let mut start_overfull = breakpoints.len();
    for candidate in 0..breakpoints.len() {
        let mut metrics = if allow_discretionaries {
            transition_metrics(
                block,
                breakpoints,
                widths,
                stretches,
                shrinks,
                None,
                candidate,
                line_glue,
            )
        } else {
            prefix_metrics(widths, stretches, shrinks, 0, breakpoints[candidate].index)
        };
        if !allow_discretionaries {
            metrics = add_line_glue(metrics, line_glue, candidate + 1 == breakpoints.len());
        }
        let overfull =
            metrics.width > target && metrics.width.saturating_sub(metrics.shrink) > target;
        start_metrics.push(metrics);
        if overfull {
            start_overfull = candidate;
            break;
        }
    }
    start_overfull
}

#[allow(clippy::too_many_arguments)]
fn insert_artificial_break(
    paths: &mut [[Option<Path>; 4]],
    rows: &[PathRow],
    break_index: usize,
    destination_slot: usize,
    breakpoints: &[Breakpoint],
    target_width: Scaled,
    ragged_last: bool,
    start_overfull: usize,
    first_overfull: &[usize],
    track_line_counts: bool,
    line_metrics: &[Metrics],
    line_metric_rows: &[usize],
    start_metrics: &[Metrics],
    line_shape: LineShape<'_>,
    options: LineBreakOptions,
) -> bool {
    if destination_slot == 0 && break_index < start_overfull {
        return false;
    }
    for (index, row) in rows.iter().take(break_index).enumerate() {
        if paths[row.start..row.start + row.slots]
            .iter()
            .flatten()
            .any(Option::is_some)
            && break_index < first_overfull[index]
            && line_shape.is_uniform()
        {
            return false;
        }
    }

    let ragged_final = ragged_last && break_index + 1 == breakpoints.len();
    let mut best: Option<ArtificialChoice> = None;
    let line_demerits = |score: &LineScore| {
        let base = options.line_penalty.saturating_add(score.badness);
        if base > 0 {
            base.saturating_mul(base)
        } else {
            0
        }
    };
    let mut consider = |total: i64, previous: Option<(u32, u32, u32)>, score: LineScore| {
        if best.as_ref().is_none_or(|best| total < best.demerits) {
            best = Some(ArtificialChoice {
                demerits: total,
                previous,
                score,
            });
        }
    };

    if destination_slot == 0 && break_index == start_overfull {
        let metrics = add_line_indent(start_metrics[break_index], line_shape.indent(0));
        let score = score_line(
            Scaled::from_sp(metrics.width),
            metrics.stretch,
            metrics.stretch_order,
            metrics.shrink,
            metrics.shrink_order,
            line_shape.width(0, target_width),
            ragged_final,
        )
        .expect("line scoring is total");
        let artificial_cost = if line_shape.is_uniform() {
            0
        } else {
            line_demerits(&score)
        };
        consider(artificial_cost, None, score);
    }

    for (index, row) in rows.iter().take(break_index).enumerate() {
        if line_shape.is_uniform() && first_overfull[index] != break_index {
            continue;
        }
        let line_number = if track_line_counts {
            destination_slot
        } else {
            0
        };
        let metric_index = line_metric_rows[index] + break_index - index - 1;
        if metric_index >= line_metric_rows[index + 1] {
            continue;
        }
        let metrics = add_line_indent(line_metrics[metric_index], line_shape.indent(line_number));
        let score = score_line(
            Scaled::from_sp(metrics.width),
            metrics.stretch,
            metrics.stretch_order,
            metrics.shrink,
            metrics.shrink_order,
            line_shape.width(line_number, target_width),
            ragged_final,
        )
        .expect("line scoring is total");
        for previous_slot in 0..row.slots {
            let target_slot = if track_line_counts {
                previous_slot + 1
            } else {
                0
            };
            if target_slot != destination_slot {
                continue;
            }
            for (fitness, state) in paths[row.start + previous_slot].iter().enumerate() {
                if let Some(state) = state {
                    consider(
                        state.demerits.saturating_add(if line_shape.is_uniform() {
                            0
                        } else {
                            line_demerits(&score)
                        }),
                        Some((index as u32, fitness as u32, previous_slot as u32)),
                        score,
                    );
                }
            }
        }
    }

    let Some(choice) = best else {
        return false;
    };
    let row = rows[break_index];
    paths[row.start + destination_slot][choice.score.fitness] = Some(Path {
        demerits: choice.demerits,
        previous: choice.previous,
        ratio: choice.score.ratio,
        order: choice.score.order,
    });
    true
}

#[allow(clippy::too_many_arguments)]
fn transition_metrics(
    block: &[HItem],
    breakpoints: &[Breakpoint],
    widths: &[i64],
    stretches: &[Vec<i64>; 4],
    shrinks: &[Vec<i64>; 4],
    previous: Option<usize>,
    current: usize,
    line_glue: LineGlue,
) -> Metrics {
    let start = previous.map_or(0, |index| breakpoints[index].index + 1);
    let end = breakpoints[current].index;
    let mut metrics = prefix_metrics(widths, stretches, shrinks, start, end);
    if let Some(previous) = previous
        && let Some(HItem::Discretionary(discretionary)) = block.get(breakpoints[previous].index)
    {
        add_metrics(&mut metrics, sequence_metrics(&discretionary.post_break));
    }
    if let Some(HItem::Discretionary(discretionary)) = block.get(end) {
        add_metrics(&mut metrics, sequence_metrics(&discretionary.pre_break));
    }
    add_line_glue(metrics, line_glue, current + 1 == breakpoints.len())
}

fn add_line_glue(mut metrics: Metrics, line_glue: LineGlue, final_line: bool) -> Metrics {
    if !glue_is_zero(line_glue.left) {
        add_metrics(
            &mut metrics,
            item_metrics(&HItem::OrderedGlue(line_glue.left)),
        );
    }
    if !glue_is_zero(line_glue.right) {
        add_metrics(
            &mut metrics,
            item_metrics(&HItem::OrderedGlue(line_glue.right)),
        );
    }
    if final_line && !glue_is_zero(line_glue.parfill) {
        add_metrics(
            &mut metrics,
            item_metrics(&HItem::OrderedGlue(line_glue.parfill)),
        );
    }
    metrics
}

fn add_line_indent(mut metrics: Metrics, indent: Scaled) -> Metrics {
    if indent != Scaled::ZERO {
        add_metrics(&mut metrics, item_metrics(&HItem::Kern(indent)));
    }
    metrics
}

#[inline]
fn prefix_metrics(
    widths: &[i64],
    stretches: &[Vec<i64>; 4],
    shrinks: &[Vec<i64>; 4],
    start: usize,
    end: usize,
) -> Metrics {
    let range = start..end;
    let (stretch, stretch_order) = if stretches[1].is_empty() {
        (sum_prefix(&stretches[0], range.clone()), 0)
    } else {
        select_order(stretches, range.clone())
    };
    let (shrink, shrink_order) = if shrinks[1].is_empty() {
        (sum_prefix(&shrinks[0], range.clone()), 0)
    } else {
        select_order(shrinks, range.clone())
    };
    Metrics {
        width: sum_prefix(widths, range),
        stretch,
        stretch_order,
        shrink,
        shrink_order,
    }
}

fn select_order(prefixes: &[Vec<i64>; 4], range: std::ops::Range<usize>) -> (i64, u8) {
    for order in (0..4).rev() {
        let amount = sum_prefix(&prefixes[order], range.clone());
        if amount != 0 {
            return (amount, order as u8);
        }
    }
    (0, 0)
}

fn score_line(
    natural: Scaled,
    stretch: i64,
    stretch_order: u8,
    shrink: i64,
    shrink_order: u8,
    target: Scaled,
    ragged_final: bool,
) -> Option<LineScore> {
    let difference = target.raw().saturating_sub(natural.raw());
    if difference == 0 || (ragged_final && difference > 0) {
        return Some(LineScore {
            ratio: 0.0,
            badness: 0,
            fitness: 1,
            order: 0,
        });
    }

    let (ratio, order) = if difference > 0 {
        if stretch <= 0 {
            (f64::INFINITY, stretch_order)
        } else {
            (difference as f64 / stretch as f64, stretch_order)
        }
    } else if shrink <= 0 {
        (f64::NEG_INFINITY, shrink_order)
    } else {
        (difference as f64 / shrink as f64, shrink_order)
    };
    let badness = if difference > 0 && stretch_order > 0 {
        0
    } else if ratio == f64::NEG_INFINITY || ratio < -1.0 {
        AWFUL_BAD
    } else if ratio == f64::INFINITY {
        INF_BAD
    } else {
        ((100.0 * ratio.abs().powi(3)).round() as i64).min(INF_BAD)
    };
    let fitness = if ratio < -0.5 {
        0
    } else if ratio <= 0.5 {
        1
    } else if ratio <= 1.0 {
        2
    } else {
        3
    };
    Some(LineScore {
        ratio,
        badness,
        fitness,
        order,
    })
}

fn item_metrics(item: &HItem) -> Metrics {
    match item {
        HItem::Glyph(glyph) => Metrics {
            width: glyph.width.raw(),
            ..Metrics::default()
        },
        HItem::Glue(_) | HItem::OrderedGlue(_) | HItem::Leader { .. } => {
            let glue = item.glue().expect("glue item has a value");
            Metrics {
                width: glue.width.raw(),
                stretch: glue.stretch.raw(),
                stretch_order: if glue.stretch == Scaled::ZERO {
                    0
                } else {
                    glue.stretch_order.rank()
                },
                shrink: glue.shrink.raw(),
                shrink_order: if glue.shrink == Scaled::ZERO {
                    0
                } else {
                    glue.shrink_order.rank()
                },
            }
        }
        HItem::Penalty(_) => Metrics::default(),
        HItem::Kern(width) => Metrics {
            width: width.raw(),
            ..Metrics::default()
        },
        HItem::Rule { width, .. } => Metrics {
            width: width.raw(),
            ..Metrics::default()
        },
        HItem::Box { advance, .. } => Metrics {
            width: advance.raw(),
            ..Metrics::default()
        },
        HItem::VBox { advance, .. } => Metrics {
            width: advance.raw(),
            ..Metrics::default()
        },
        HItem::Adjustment(_) => Metrics::default(),
        HItem::Whatsit(_) => Metrics::default(),
        HItem::Discretionary(discretionary) => sequence_metrics(&discretionary.no_break),
    }
}

fn sequence_metrics(items: &[HItem]) -> Metrics {
    let mut total = Metrics::default();
    for item in items {
        add_metrics(&mut total, item_metrics(item));
    }
    total
}

fn add_metrics(total: &mut Metrics, added: Metrics) {
    total.width = total.width.saturating_add(added.width);
    let (stretch, stretch_order) = add_component(
        total.stretch,
        total.stretch_order,
        added.stretch,
        added.stretch_order,
    );
    let (shrink, shrink_order) = add_component(
        total.shrink,
        total.shrink_order,
        added.shrink,
        added.shrink_order,
    );
    total.stretch = stretch;
    total.stretch_order = stretch_order;
    total.shrink = shrink;
    total.shrink_order = shrink_order;
}

fn add_component(left: i64, left_order: u8, right: i64, right_order: u8) -> (i64, u8) {
    match left_order.cmp(&right_order) {
        std::cmp::Ordering::Greater => (left, left_order),
        std::cmp::Ordering::Less => (right, right_order),
        std::cmp::Ordering::Equal => (left.saturating_add(right), left_order),
    }
}

fn prefix_sums(
    items: &[HItem],
    widths: &mut Vec<i64>,
    stretches: &mut [Vec<i64>; 4],
    shrinks: &mut [Vec<i64>; 4],
) {
    widths.clear();
    widths.push(0);
    for prefix in stretches.iter_mut().chain(shrinks.iter_mut()) {
        prefix.clear();
    }
    stretches[0].push(0);
    shrinks[0].push(0);
    let mut width = 0_i64;
    let mut stretch = [0_i64; 4];
    let mut shrink = [0_i64; 4];
    for item in items {
        let metrics = item_metrics(item);
        if metrics.stretch_order > 0 && stretches[1].is_empty() {
            let existing = widths.len();
            for prefix in &mut stretches[1..] {
                prefix.resize(existing, 0);
            }
        }
        if metrics.shrink_order > 0 && shrinks[1].is_empty() {
            let existing = widths.len();
            for prefix in &mut shrinks[1..] {
                prefix.resize(existing, 0);
            }
        }
        width = width.saturating_add(metrics.width);
        let stretch_order = usize::from(metrics.stretch_order);
        let shrink_order = usize::from(metrics.shrink_order);
        stretch[stretch_order] = stretch[stretch_order].saturating_add(metrics.stretch);
        shrink[shrink_order] = shrink[shrink_order].saturating_add(metrics.shrink);
        widths.push(width);
        stretches[0].push(stretch[0]);
        shrinks[0].push(shrink[0]);
        if !stretches[1].is_empty() {
            for order in 1..4 {
                stretches[order].push(stretch[order]);
            }
        }
        if !shrinks[1].is_empty() {
            for order in 1..4 {
                shrinks[order].push(shrink[order]);
            }
        }
    }
}

fn sum_prefix(prefix: &[i64], range: std::ops::Range<usize>) -> i64 {
    prefix[range.end].saturating_sub(prefix[range.start])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_options() -> LineBreakOptions {
        LineBreakOptions {
            pretolerance: 100,
            tolerance: 200,
            line_penalty: 10,
            hyphen_penalty: 50,
            ex_hyphen_penalty: 50,
            adjacent_demerits: 10_000,
            double_hyphen_demerits: 10_000,
            final_hyphen_demerits: 5_000,
            ..LineBreakOptions::default()
        }
    }

    fn plain_break(items: &[HItem], width: Scaled) -> Vec<HBox> {
        break_paragraph_with_options(items, width, plain_options())
    }
    use crate::boxes::{Discretionary, Glue, Glyph, OrderedGlue};
    use crate::fonts::FontId;

    fn word(character: char, width_points: i64) -> HItem {
        HItem::Glyph(Glyph {
            code: character as u8,
            font: FontId::new(0),
            size: Scaled::whole_points(10),
            width: Scaled::whole_points(width_points),
            height: Scaled::ZERO,
            depth: Scaled::ZERO,
            italic_correction: Scaled::ZERO,
            shift: Scaled::ZERO,
        })
    }

    fn glue() -> HItem {
        HItem::Glue(Glue::new(
            Scaled::whole_points(2),
            Scaled::whole_points(2),
            Scaled::whole_points(1),
        ))
    }

    fn wide_glue() -> HItem {
        HItem::Glue(Glue::new(
            Scaled::whole_points(2),
            Scaled::whole_points(12),
            Scaled::whole_points(2),
        ))
    }

    fn hyphen(width_points: i64) -> HItem {
        HItem::Discretionary(Box::new(Discretionary {
            pre_break: vec![word('-', width_points)],
            post_break: Vec::new(),
            no_break: Vec::new(),
        }))
    }

    fn text(boxed: &HBox) -> String {
        boxed
            .items
            .iter()
            .filter_map(|item| match item {
                HItem::Glyph(glyph) => Some(char::from(glyph.code)),
                HItem::Glue(_)
                | HItem::OrderedGlue(_)
                | HItem::Penalty(_)
                | HItem::Kern(_)
                | HItem::Rule { .. }
                | HItem::Box { .. }
                | HItem::VBox { .. }
                | HItem::Leader { .. }
                | HItem::Adjustment(_)
                | HItem::Whatsit(_)
                | HItem::Discretionary(_) => None,
            })
            .collect()
    }

    #[test]
    fn minimizes_total_demerits_instead_of_choosing_the_longest_first_line() {
        let items = vec![
            word('A', 5),
            glue(),
            word('B', 6),
            glue(),
            word('C', 16),
            glue(),
            word('D', 5),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];

        let lines = plain_break(&items, Scaled::whole_points(30));

        assert_eq!(lines.len(), 2);
        assert_eq!(text(&lines[0]), "ABC");
        assert_eq!(text(&lines[1]), "D");
        assert_eq!(lines[0].width, Scaled::whole_points(30));
        assert!(lines[1].width <= Scaled::whole_points(30));
    }

    #[test]
    fn first_pass_ignores_discretionaries_and_later_pass_enables_them() {
        let items = vec![
            word('A', 8),
            wide_glue(),
            word('B', 8),
            wide_glue(),
            word('C', 8),
            hyphen(3),
            word('D', 8),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let normal =
            break_paragraph_with_options(&items, Scaled::whole_points(30), plain_options());
        assert_eq!(normal.iter().map(text).collect::<Vec<_>>(), ["AB", "CD"]);

        let shortcut = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions {
                pretolerance: -1,
                hyphen_penalty: 50,
                ..plain_options()
            },
        );
        assert_eq!(shortcut.iter().map(text).collect::<Vec<_>>(), ["ABC-", "D"]);
    }

    #[test]
    fn keeps_glue_natural_on_the_ragged_last_line() {
        let items = vec![
            word('A', 5),
            glue(),
            word('B', 5),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];

        let lines = plain_break(&items, Scaled::whole_points(30));

        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].width, Scaled::whole_points(12));
        assert!(matches!(
            lines[0].items[1],
            HItem::Glue(Glue { width, .. }) if width == Scaled::whole_points(2)
        ));
    }

    #[test]
    fn materializes_discretionary_hyphen_only_when_it_breaks() {
        let breaking = vec![
            word('A', 20),
            hyphen(5),
            word('B', 20),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let broken_lines = break_paragraph_with_options(
            &breaking,
            Scaled::whole_points(30),
            LineBreakOptions {
                pretolerance: -1,
                tolerance: 200,
                emergency_stretch: Scaled::whole_points(10),
                ..plain_options()
            },
        );
        assert_eq!(
            broken_lines.iter().map(text).collect::<Vec<_>>(),
            ["A-", "B"]
        );

        let fitting = vec![
            word('A', 10),
            hyphen(3),
            word('B', 10),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let fitting_lines = plain_break(&fitting, Scaled::whole_points(30));
        assert_eq!(fitting_lines.len(), 1);
        assert_eq!(text(&fitting_lines[0]), "AB");
        assert_eq!(fitting_lines[0].width, Scaled::whole_points(20));
    }

    #[test]
    fn emergency_pass_admits_badness_above_normal_tolerance() {
        let items = vec![word('A', 40), HItem::Penalty(FORCED_BREAK_PENALTY)];
        let lines = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions {
                pretolerance: 100,
                tolerance: 200,
                ..plain_options()
            },
        );

        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].width, Scaled::whole_points(40));
    }

    #[test]
    fn positive_penalties_contribute_squared_demerits() {
        let items = vec![
            word('A', 8),
            wide_glue(),
            word('B', 8),
            wide_glue(),
            word('C', 8),
            HItem::Penalty(0),
            word('D', 8),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let free = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions { ..plain_options() },
        );
        let mut expensive_items = items.clone();
        if let Some(HItem::Penalty(penalty)) = expensive_items.get_mut(5) {
            *penalty = 1_000;
        }
        let expensive = break_paragraph_with_options(
            &expensive_items,
            Scaled::whole_points(30),
            plain_options(),
        );

        assert_eq!(free.iter().map(text).collect::<Vec<_>>(), ["ABC", "D"]);
        assert_eq!(expensive.iter().map(text).collect::<Vec<_>>(), ["AB", "CD"]);
    }

    fn spaced_words(count: usize, width: i64, stretch: i64, shrink: i64) -> Vec<HItem> {
        let mut items = Vec::new();
        for index in 0..count {
            if index > 0 {
                items.push(HItem::Glue(Glue::new(
                    Scaled::whole_points(2),
                    Scaled::whole_points(stretch),
                    Scaled::whole_points(shrink),
                )));
            }
            let letter = char::from(b'A' + index as u8);
            items.push(word(letter, width));
        }
        items.push(HItem::Penalty(FORCED_BREAK_PENALTY));
        items
    }

    #[test]
    fn looseness_adds_and_removes_lines_from_the_optimum() {
        let items = spaced_words(6, 8, 12, 2);
        let normal = plain_break(&items, Scaled::whole_points(30));
        let longer = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions {
                looseness: 1,
                ..plain_options()
            },
        );
        assert_eq!(normal.len(), 2);
        assert_eq!(longer.len(), 3);

        let short_items = spaced_words(3, 8, 20, 2);
        let normal = plain_break(&short_items, Scaled::whole_points(24));
        let shorter = break_paragraph_with_options(
            &short_items,
            Scaled::whole_points(24),
            LineBreakOptions {
                looseness: -1,
                ..plain_options()
            },
        );
        assert_eq!(normal.len(), 2);
        assert_eq!(shorter.len(), 1);
    }

    #[test]
    fn looseness_retries_later_passes_and_never_overshoots() {
        let items = spaced_words(6, 8, 12, 2);
        let longer = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions {
                pretolerance: 0,
                tolerance: 200,
                looseness: 1,
                ..plain_options()
            },
        );
        assert_eq!(longer.len(), 3);

        let closest = break_paragraph_with_options(
            &items,
            Scaled::whole_points(30),
            LineBreakOptions {
                pretolerance: 0,
                tolerance: 200,
                looseness: 2,
                ..plain_options()
            },
        );
        assert_eq!(closest.len(), 3);
    }

    #[test]
    fn infinite_glue_orders_choose_only_the_highest_order_component() {
        let finite = HItem::Glue(Glue::new(
            Scaled::ZERO,
            Scaled::whole_points(10),
            Scaled::ZERO,
        ));
        let fil = HItem::OrderedGlue(OrderedGlue::with_orders(
            Scaled::ZERO,
            Scaled::whole_points(100),
            GlueOrder::Fil,
            Scaled::ZERO,
            GlueOrder::Normal,
        ));
        let fill = HItem::OrderedGlue(OrderedGlue::with_orders(
            Scaled::ZERO,
            Scaled::whole_points(100),
            GlueOrder::Fill,
            Scaled::ZERO,
            GlueOrder::Normal,
        ));
        let separator = HItem::Glue(Glue::fixed(Scaled::ZERO));
        let items = vec![
            word('A', 100),
            finite.clone(),
            word('B', 100),
            fil.clone(),
            word('C', 100),
            separator.clone(),
            word('D', 100),
            word('E', 100),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let lines = plain_break(&items, Scaled::whole_points(400));
        assert_eq!(lines.len(), 2);
        assert!(matches!(&lines[0].items[1], HItem::Glue(glue) if glue.width == Scaled::ZERO));
        assert!(
            matches!(&lines[0].items[3], HItem::OrderedGlue(glue) if glue.width == Scaled::whole_points(100))
        );

        let higher = vec![
            word('A', 100),
            finite.clone(),
            word('B', 100),
            fil,
            word('C', 100),
            fill,
            word('D', 100),
            separator.clone(),
            word('E', 100),
            word('F', 100),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let lines = plain_break(&higher, Scaled::whole_points(500));
        assert_eq!(lines.len(), 2);
        assert!(
            matches!(&lines[0].items[3], HItem::OrderedGlue(glue) if glue.width == Scaled::ZERO)
        );
        assert!(
            matches!(&lines[0].items[5], HItem::OrderedGlue(glue) if glue.width == Scaled::whole_points(100))
        );

        let infinite_shrink = HItem::OrderedGlue(OrderedGlue::with_orders(
            Scaled::ZERO,
            Scaled::ZERO,
            GlueOrder::Normal,
            Scaled::whole_points(100),
            GlueOrder::Fil,
        ));
        let shrunk = vec![
            word('A', 100),
            finite,
            word('B', 100),
            infinite_shrink,
            word('C', 100),
            separator,
            word('D', 100),
            word('E', 100),
            HItem::Penalty(FORCED_BREAK_PENALTY),
        ];
        let lines = plain_break(&shrunk, Scaled::whole_points(250));
        assert_eq!(lines.len(), 2);
        assert!(
            matches!(&lines[0].items[3], HItem::OrderedGlue(glue) if glue.width == Scaled::whole_points(-50))
        );
    }
}
