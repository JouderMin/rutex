//! Macro expansion, built-in control words, and group-scoped definitions.
//!
//! This stage turns lexer tokens into layout events while enforcing expansion
//! and pending-token limits that protect against recursive inputs.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rutex_core::{
    BoxKind, BoxNode, DiagnosticSink, LeaderKind, Mode, ModeStack, Node, NodeList, Whatsit,
};

use crate::error::{Error, Position, Result};
use crate::hyphenation::normalize_exception;
use crate::lexer::{Token, TokenInput, TokenKind, active_key, undefined_binding_message};
use crate::values::{Glue, GlueOrder, LayoutSettings, OrderedGlue, SP_PER_POINT, Scaled};
use rutex_math::{LimitsMode, MathSpacing, Mu, MuGlue, MuSkipKind};

const MAX_EXPANSIONS: usize = 100_000;
const MAX_PENDING_TOKENS: usize = 1_000_000;
const CONTROL_SYMBOL_KEY_PREFIX: &str = "\0symbol:";

fn control_symbol_key(symbol: char) -> String {
    format!("{CONTROL_SYMBOL_KEY_PREFIX}{symbol}")
}

const EXTRA_INTEGER_NAMES: &[(&str, i32)] = &[
    ("hbadness", 0),
    ("vbadness", 0),
    ("badness", 0),
    ("deadcycles", 0),
    ("insertpenalties", 0),
    ("prevgraf", 0),
    ("day", 0),
    ("month", 0),
    ("year", 0),
    ("time", 0),
    ("inputlineno", 0),
    ("endlinechar", 13),
    ("binoppenalty", 0),
    ("relpenalty", 0),
    ("clubpenalty", 0),
    ("widowpenalty", 0),
    ("brokenpenalty", 0),
    ("interlinepenalty", 0),
    ("floatingpenalty", 0),
    ("outputpenalty", 0),
    ("tracinglostchars", 0),
    ("uchyph", 0),
    ("defaulthyphenchar", 0),
    ("defaultskewchar", 0),
    ("newlinechar", 0),
    ("delimiterfactor", 0),
    ("showboxbreadth", 0),
    ("showboxdepth", 0),
    ("errorcontextlines", 0),
    ("escapechar", 92),
    ("mag", 1000),
    ("globaldefs", 0),
    ("maxdeadcycles", 25),
    ("tracingonline", 0),
    ("tracingmacros", 0),
    ("tracingstats", 0),
    ("tracingparagraphs", 0),
    ("tracingpages", 0),
    ("tracingoutput", 0),
    ("tracingcommands", 0),
    ("tracingrestores", 0),
    ("pausing", 0),
    ("holdinginserts", 0),
    ("spacefactor", 1000),
    ("hangafter", 1),
    ("interactionmode", 0),
];

const EXTRA_DIMEN_NAMES: &[&str] = &[
    "hfuzz",
    "vfuzz",
    "overfullrule",
    "maxdepth",
    "splitmaxdepth",
    "boxmaxdepth",
    "delimitershortfall",
    "nulldelimiterspace",
    "scriptspace",
    "lineskiplimit",
    "hoffset",
    "voffset",
    "hangindent",
    "mathsurround",
    "predisplaysize",
    "prevdepth",
    "pagegoal",
    "pagetotal",
    "pagedepth",
    "pageshrink",
    "pagestretch",
    "pagefilstretch",
    "pagefillstretch",
    "pagefilllstretch",
];

const EXTRA_GLUE_NAMES: &[&str] = &[
    "lineskip",
    "leftskip",
    "rightskip",
    "spaceskip",
    "xspaceskip",
    "tabskip",
    "parfillskip",
    "topskip",
    "splittopskip",
];

fn extra_integer_index(name: &str) -> Option<usize> {
    EXTRA_INTEGER_NAMES
        .iter()
        .position(|(candidate, _)| *candidate == name)
}

fn extra_dimen_index(name: &str) -> Option<usize> {
    EXTRA_DIMEN_NAMES
        .iter()
        .position(|candidate| *candidate == name)
}

fn extra_glue_index(name: &str) -> Option<usize> {
    EXTRA_GLUE_NAMES
        .iter()
        .position(|candidate| *candidate == name)
}

fn is_extra_parameter(name: &str) -> bool {
    extra_integer_index(name).is_some()
        || extra_dimen_index(name).is_some()
        || extra_glue_index(name).is_some()
}

fn extra_parameter_from_name(name: &str) -> Option<ExtraParameter> {
    extra_integer_index(name)
        .map(ExtraParameter::Integer)
        .or_else(|| extra_dimen_index(name).map(ExtraParameter::Dimen))
        .or_else(|| extra_glue_index(name).map(ExtraParameter::Glue))
}

struct HostClock {
    day: i32,
    month: i32,
    year: i32,
    time: i32,
}

fn host_clock() -> HostClock {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    #[cfg(unix)]
    {
        let timestamp = seconds as libc::time_t;
        // SAFETY: `tm` is zeroed writable storage and `localtime_r` returns null on failure.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are valid for the duration of the call.
        let result = unsafe { libc::localtime_r(&timestamp, &mut tm) };
        if !result.is_null() {
            return HostClock {
                day: tm.tm_mday,
                month: tm.tm_mon + 1,
                year: tm.tm_year + 1900,
                time: tm.tm_hour * 60 + tm.tm_min,
            };
        }
    }
    clock_from_unix_seconds(seconds)
}

fn clock_from_unix_seconds(seconds: u64) -> HostClock {
    let days = (seconds / 86_400) as i64;
    let minute_of_day = ((seconds % 86_400) / 60) as i32;
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    HostClock {
        day: day as i32,
        month: month as i32,
        year: year as i32,
        time: minute_of_day,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtraParameter {
    Integer(usize),
    Dimen(usize),
    Glue(usize),
}

#[derive(Debug, Clone, Default)]
struct ExtraParameterScope {
    integers: Vec<(usize, i32)>,
    dimens: Vec<(usize, Scaled)>,
    glues: Vec<(usize, OrderedGlue)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharacterCodeTable {
    Uppercase,
    Lowercase,
    SpaceFactor,
    Delimiter,
}

#[derive(Debug, Clone, Default)]
struct CharacterCodeScope {
    entries: Vec<(CharacterCodeTable, u8, u32)>,
}

fn default_uppercase_codes() -> [u8; 256] {
    let mut values = [0_u8; 256];
    for byte in b'a'..=b'z' {
        values[usize::from(byte)] = byte.to_ascii_uppercase();
    }
    for byte in b'A'..=b'Z' {
        values[usize::from(byte)] = byte;
    }
    values
}

fn default_lowercase_codes() -> [u8; 256] {
    let mut values = [0_u8; 256];
    for byte in b'A'..=b'Z' {
        values[usize::from(byte)] = byte.to_ascii_lowercase();
    }
    for byte in b'a'..=b'z' {
        values[usize::from(byte)] = byte;
    }
    values
}

fn default_space_factor_codes() -> [u32; 256] {
    let mut values = [1000_u32; 256];
    for byte in b'A'..=b'Z' {
        values[usize::from(byte)] = 999;
    }
    values
}

fn default_delimiter_codes() -> [u32; 256] {
    let mut values = [u32::MAX; 256];
    values[usize::from(b'.')] = 0;
    values
}

fn read_character_code(state: &ExpansionState, table: CharacterCodeTable, index: u8) -> u32 {
    match table {
        CharacterCodeTable::Uppercase => u32::from(state.uppercase_codes[usize::from(index)]),
        CharacterCodeTable::Lowercase => u32::from(state.lowercase_codes[usize::from(index)]),
        CharacterCodeTable::SpaceFactor => state.space_factor_codes[usize::from(index)],
        CharacterCodeTable::Delimiter => state.delimiter_codes[usize::from(index)],
    }
}

fn write_character_code(
    state: &mut ExpansionState,
    table: CharacterCodeTable,
    index: u8,
    value: u32,
    global: bool,
) {
    let previous = read_character_code(state, table, index);
    if global {
        for frame in &mut state.groups {
            frame
                .character_codes
                .entries
                .retain(|(saved_table, saved_index, _)| {
                    *saved_table != table || *saved_index != index
                });
        }
    } else if let Some(frame) = state.groups.last_mut()
        && !frame
            .character_codes
            .entries
            .iter()
            .any(|(saved_table, saved_index, _)| *saved_table == table && *saved_index == index)
    {
        frame.character_codes.entries.push((table, index, previous));
    }
    match table {
        CharacterCodeTable::Uppercase => {
            state.uppercase_codes[usize::from(index)] = value as u8;
        }
        CharacterCodeTable::Lowercase => {
            state.lowercase_codes[usize::from(index)] = value as u8;
        }
        CharacterCodeTable::SpaceFactor => {
            state.space_factor_codes[usize::from(index)] = value;
        }
        CharacterCodeTable::Delimiter => {
            state.delimiter_codes[usize::from(index)] = value;
        }
    }
}

fn write_extra_integer(state: &mut ExpansionState, index: usize, value: i32, global: bool) {
    if global {
        for frame in &mut state.groups {
            frame
                .extra_parameters
                .integers
                .retain(|(saved, _)| *saved != index);
        }
    } else if let Some(frame) = state.groups.last_mut()
        && !frame
            .extra_parameters
            .integers
            .iter()
            .any(|(saved, _)| *saved == index)
    {
        frame
            .extra_parameters
            .integers
            .push((index, state.extra_integers[index]));
    }
    state.extra_integers[index] = value;
    if global {
        for frame in &mut state.groups {
            if let Some((_, saved)) = frame
                .extra_parameters
                .integers
                .iter_mut()
                .find(|(saved, _)| *saved == index)
            {
                *saved = value;
            }
        }
    }
}

fn validate_mag(value: i32, position: Position) -> Result<()> {
    if (1..=32_768).contains(&value) {
        Ok(())
    } else {
        Err(Error::at("\\mag must be between 1 and 32768", position))
    }
}

fn write_extra_dimen(state: &mut ExpansionState, index: usize, value: Scaled, global: bool) {
    if global {
        for frame in &mut state.groups {
            frame
                .extra_parameters
                .dimens
                .retain(|(saved, _)| *saved != index);
        }
    } else if let Some(frame) = state.groups.last_mut()
        && !frame
            .extra_parameters
            .dimens
            .iter()
            .any(|(saved, _)| *saved == index)
    {
        frame
            .extra_parameters
            .dimens
            .push((index, state.extra_dimens[index]));
    }
    state.extra_dimens[index] = value;
    if global {
        for frame in &mut state.groups {
            if let Some((_, saved)) = frame
                .extra_parameters
                .dimens
                .iter_mut()
                .find(|(saved, _)| *saved == index)
            {
                *saved = value;
            }
        }
    }
}

fn write_extra_glue(state: &mut ExpansionState, index: usize, value: OrderedGlue, global: bool) {
    if global {
        for frame in &mut state.groups {
            frame
                .extra_parameters
                .glues
                .retain(|(saved, _)| *saved != index);
        }
    } else if let Some(frame) = state.groups.last_mut()
        && !frame
            .extra_parameters
            .glues
            .iter()
            .any(|(saved, _)| *saved == index)
    {
        frame
            .extra_parameters
            .glues
            .push((index, state.extra_glues[index]));
    }
    state.extra_glues[index] = value;
    if global {
        for frame in &mut state.groups {
            if let Some((_, saved)) = frame
                .extra_parameters
                .glues
                .iter_mut()
                .find(|(saved, _)| *saved == index)
            {
                *saved = value;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum TokenParameter {
    Output,
    EveryPar,
    EveryHBox,
    EveryVBox,
    EveryMath,
    EveryDisplay,
    EveryCr,
    ErrHelp,
}

impl TokenParameter {
    const COUNT: usize = 8;

    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "output" => Self::Output,
            "everypar" => Self::EveryPar,
            "everyhbox" => Self::EveryHBox,
            "everyvbox" => Self::EveryVBox,
            "everymath" => Self::EveryMath,
            "everydisplay" => Self::EveryDisplay,
            "everycr" => Self::EveryCr,
            "errhelp" => Self::ErrHelp,
            _ => return None,
        })
    }
}

fn write_token_parameter(
    state: &mut ExpansionState,
    parameter: TokenParameter,
    value: Vec<Token>,
    global: bool,
) {
    let slot = parameter as usize;
    if global {
        for frame in &mut state.groups {
            frame.token_parameters[slot] = None;
        }
    } else if let Some(frame) = state.groups.last_mut()
        && frame.token_parameters[slot].is_none()
    {
        frame.token_parameters[slot] = Some(state.token_parameters[slot].clone());
    }
    state.token_parameters[slot] = Some(value);
}

/// A requested TFM/PFB font and optional explicit size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontSpec {
    /// Logical TFM and PFB name, such as cmr10.
    pub name: String,
    /// Requested size in scaled points, or None for the TFM design size.
    pub at: Option<Scaled>,
    /// Scale factor in thousandths of the TFM design size, when declared with `scaled`.
    pub scale: Option<i32>,
}

/// Supplies TFM font parameters while the macro scanner resolves `em` and `ex`.
///
/// The macro crate stays independent of font loading. A host such as `rutex`
/// implements this trait over its font catalog; standalone expansion without a
/// provider reports that relative units require a selected font metric source.
pub trait FontMetricProvider {
    /// Returns one-based TFM `fontdimen` metadata scaled to the font's size.
    fn fontdimen(&self, font: &FontSpec, index: u8) -> std::result::Result<Option<Scaled>, String>;
}

/// Returns live layout quantities when expansion reads `\prevgraf`, `\badness`,
/// `\prevdepth`, or page-builder parameters.
pub trait LayoutQueryProvider {
    /// Reads a dynamic integer parameter by its TeX name.
    fn integer(&self, name: &str) -> std::result::Result<Option<i32>, String>;

    /// Reads a dynamic dimension parameter by its TeX name.
    fn dimension(&self, name: &str) -> std::result::Result<Option<Scaled>, String>;

    /// Removes the next completed page together with its output penalty.
    fn take_ready_page(&self) -> std::result::Result<Option<(BoxNode, i32)>, String> {
        Ok(None)
    }

    /// Removes insert-class boxes associated with the page just taken.
    fn take_ready_inserts(&self) -> std::result::Result<Vec<(u8, BoxNode)>, String> {
        Ok(Vec::new())
    }

    /// Returns insert penalties associated with the page just taken.
    fn ready_insert_penalties(&self) -> std::result::Result<i32, String> {
        Ok(0)
    }

    /// Returns a page or split mark token list by its TeX name.
    fn tokens(&self, name: &str) -> std::result::Result<Option<Vec<Token>>, String> {
        let _ = name;
        Ok(None)
    }

    /// Returns the job name exposed by `\jobname`.
    fn jobname(&self) -> String {
        "texput".to_owned()
    }

    /// Removes file whatsit requests emitted by completed shipouts.
    fn take_whatsits(&self) -> std::result::Result<Vec<Whatsit>, String> {
        Ok(Vec::new())
    }
}

/// Math font size class selected by `\textfont`, `\scriptfont`, or `\scriptscriptfont`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathFontStyle {
    /// Fonts for display and text math styles.
    Text,
    /// Fonts for first-level scripts and script-style formulas.
    Script,
    /// Fonts for second-level scripts.
    ScriptScript,
}

impl MathFontStyle {
    const fn index(self) -> usize {
        match self {
            Self::Text => 0,
            Self::Script => 1,
            Self::ScriptScript => 2,
        }
    }
}

/// Explicit math family-to-font assignments active for a formula.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathFontTable {
    entries: [[Option<FontSpec>; 16]; 3],
}

impl MathFontTable {
    /// Returns the assigned font for a style and family, if any.
    pub fn get(&self, style: MathFontStyle, family: u8) -> Option<&FontSpec> {
        self.entries[style.index()]
            .get(usize::from(family))?
            .as_ref()
    }

    fn set(&mut self, style: MathFontStyle, family: u8, spec: Option<FontSpec>) {
        self.entries[style.index()][usize::from(family)] = spec;
    }
}

/// Side of a displayed formula occupied by its equation number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquationSide {
    /// Number aligned with the left margin (`\leqno`).
    Left,
    /// Number aligned with the right margin (`\eqno`).
    Right,
}

/// Equation number attached to a display formula.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EquationNumber {
    /// Margin where the number is aligned.
    pub side: EquationSide,
    /// Math list typeset in text style for the number.
    pub list: rutex_math::MathList,
}

/// A font switch emitted by a font declaration or binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontEvent {
    /// Requested logical font and optional explicit size.
    pub spec: FontSpec,
    /// Where the binding was declared, for diagnostics.
    pub position: Position,
}

/// Captured material and page-builder parameters for one `\insert` class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertSpec {
    /// Insert class number.
    pub class: u8,
    /// Count-register magnification factor for reserving page height.
    pub count: i32,
    /// Dimen-register maximum height allowed on one page.
    pub height: Scaled,
    /// Skip-register separation associated with the class.
    pub skip: OrderedGlue,
    /// Current baseline-skip glue used when stacking inserts of one class.
    pub baseline_skip: OrderedGlue,
    /// Floating penalty applied when an insert is carried over.
    pub floating_penalty: i32,
    /// Whether inserts should be held pending instead of being placed immediately.
    pub holding_inserts: bool,
}

/// A math list and snapshot of the math settings active at its opening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathEvent {
    /// Whether the formula used double-dollar display delimiters.
    pub display: bool,
    /// Atoms and their spacing classes.
    pub list: rutex_math::MathList,
    /// Math family font assignments in effect for this formula.
    pub fonts: Box<MathFontTable>,
    /// Named math spacing values at the opening of the formula.
    pub spacing: MathSpacing,
    /// Horizontal kern inserted on each side of an inline formula.
    pub surround: Scaled,
    /// Optional equation number following `\eqno` or `\leqno`.
    pub equation_number: Option<EquationNumber>,
}

/// An assignment to a logical font's skew character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkewCharEvent {
    /// Logical font name such as cmmi10.
    pub font: String,
    /// Skew character code, or `None` for -1.
    pub value: Option<u8>,
}

/// An assignment to a logical font's hyphenation character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyphenCharEvent {
    /// Logical font name such as cmr10.
    pub font: String,
    /// Hyphenation code, or `None` for -1.
    pub value: Option<u8>,
}

/// An exception added to the active hyphenation dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyphenationExceptionEvent {
    /// Language dictionary receiving the exception.
    pub language: i32,
    /// Lower-case letters of the exception word.
    pub word: String,
    /// Letter counts after which a break is permitted.
    pub points: Vec<usize>,
}

/// Hyphenation patterns added by a `\patterns` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyphenationPatternsEvent {
    /// Language dictionary receiving the patterns.
    pub language: i32,
    /// Lower-case Knuth-Liang patterns, including digit weights.
    pub patterns: Vec<String>,
}

/// Size constraint attached to an `\hbox`, `\vbox`, or `\vtop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSize {
    /// Force the box to the given width or height.
    To(Scaled),
    /// Add the given amount to the natural width or height.
    Spread(Scaled),
}

/// Opening event for a horizontal or vertical box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxEvent {
    /// Box kind selected by the primitive.
    pub kind: BoxKind,
    /// Optional target width for horizontal boxes or height for vertical boxes.
    pub size: Option<BoxSize>,
    /// Whether the box began while a horizontal list was already active.
    pub inline: bool,
    /// Source position of the box primitive.
    pub position: Position,
}

/// A filled rule emitted by `\vrule` or `\hrule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleEvent {
    /// Rule width.
    pub width: Scaled,
    /// Extent above the baseline.
    pub height: Scaled,
    /// Extent below the baseline.
    pub depth: Scaled,
    /// Source position of the rule primitive.
    pub position: Position,
}

/// Shared slot used to return a materialized box from layout to expansion.
///
/// The macro pass creates a capture and places it in a box-building event.
/// Layout fills it with the finished box before the sink call returns, so
/// subsequent register dimension reads and node extraction observe the actual
/// box rather than a source-token approximation.
#[derive(Debug, Clone)]
pub struct BoxCapture {
    inner: Arc<Mutex<Option<BoxNode>>>,
}

impl BoxCapture {
    /// Creates an empty capture slot.
    pub fn empty() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
        }
    }

    /// Creates a capture initialized with an existing materialized box.
    pub fn filled(node: BoxNode) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(node))),
        }
    }

    /// Returns a copy of the captured box, if layout has filled the slot.
    pub fn node(&self) -> Option<BoxNode> {
        self.inner
            .lock()
            .expect("box capture lock is not poisoned")
            .clone()
    }

    /// Stores the materialized box returned by layout.
    #[doc(hidden)]
    pub fn store(&self, node: BoxNode) {
        *self.inner.lock().expect("box capture lock is not poisoned") = Some(node);
    }
}

impl PartialEq for BoxCapture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for BoxCapture {}

/// Field of a box register modified by `\wd`, `\ht`, or `\dp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxDimensionField {
    /// Box width.
    Width,
    /// Box height above the baseline.
    Height,
    /// Box depth below the baseline.
    Depth,
}

/// Direction of an explicit horizontal or vertical kern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernAxis {
    /// Horizontal spacing.
    Horizontal,
    /// Vertical spacing.
    Vertical,
}

/// Node kind removed by `\unskip`, `\unkern`, or `\unpenalty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovedNodeKind {
    /// Adjustable glue, including leaders.
    Glue,
    /// Rigid kern.
    Kern,
    /// Break penalty.
    Penalty,
}

/// Explicit horizontal or vertical glue emitted by a spacing primitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlueEvent {
    /// Natural width, stretch, shrink, and their infinite orders.
    pub glue: OrderedGlue,
    /// Whether the glue belongs to a vertical list.
    pub vertical: bool,
}

/// Axis of an alignment built by `\halign` or `\valign`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignmentAxis {
    /// Horizontal alignment; entries are packed into rows.
    Horizontal,
    /// Vertical alignment; entries are packed into columns.
    Vertical,
}

/// One logical alignment entry, possibly spanning several columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignmentCell {
    /// Zero-based first column or row occupied by the entry.
    pub column: usize,
    /// Number of preamble columns consumed by the entry.
    pub span: usize,
    /// Materialized per-column pieces joined without intervening tabskip glue.
    pub segments: Vec<BoxNode>,
}

/// One row or column of a completed alignment, or inter-row material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignmentEntry {
    /// A row of materialized cells.
    Row {
        /// Cells in column order.
        cells: Vec<AlignmentCell>,
    },
    /// Material supplied by `\noalign` between consecutive rows.
    NoAlign(BoxNode),
}

/// A completed alignment ready for column or row fitting in the layout stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignmentEvent {
    /// Horizontal or vertical alignment direction.
    pub axis: AlignmentAxis,
    /// Tabskip glue boundaries, including leading and trailing glue.
    pub tabskips: Vec<OrderedGlue>,
    /// Rows, columns, and interspersed `\noalign` material.
    pub entries: Vec<AlignmentEntry>,
    /// Optional outer size constraint written as `to` or `spread`.
    pub size: Option<BoxSize>,
}

/// A semantic item emitted for paragraph layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A printable character to append to the current word.
    Character(char),
    /// A collapsible interword space with the normal space factor.
    Space,
    /// A collapsible interword space carrying an explicit TeX space factor.
    SpaceFactor(i32),
    /// Italic correction following the previous glyph.
    ItalicCorrection,
    /// A paragraph boundary, normally added by a blank line or the par command.
    Paragraph,
    /// An empty horizontal box of the paragraph indentation width.
    Indent(Scaled),
    /// A forced line break that does not add paragraph spacing.
    LineBreak,
    /// A discretionary hyphen that only appears if the line breaks here.
    Hyphenation,
    /// A font switch that remains active until changed or its group ends.
    ///
    /// The position records where the font binding was declared for diagnostics.
    Font(Box<FontEvent>),
    /// An accented character built from one accent code and base code.
    Accent {
        /// Accent glyph code in the current font.
        accent: u8,
        /// Base character code in the current font.
        character: u8,
        /// Source position of the accent primitive.
        position: Position,
    },
    /// An inline or display math list collected between dollar signs.
    Math(Box<MathEvent>),
    /// Starts a horizontal or vertical box list.
    BeginBox(Box<BoxEvent>),
    /// Finishes the innermost box and appends it to its parent list.
    EndBox,
    /// Binds a capture slot and optional register target to the current box.
    CaptureCurrentBox {
        /// Shared slot filled when layout closes the box.
        capture: BoxCapture,
        /// Optional box register receiving the completed box instead of the list.
        register: Option<u8>,
        /// Whether a register assignment bypasses group restoration.
        global: bool,
        /// Whether to append to the existing register contents instead of replacing them.
        append: bool,
        /// Insert metadata when this capture came from `\insert`.
        insert: Option<Box<InsertSpec>>,
        /// Whether to return the captured box without appending it to a list.
        detached: bool,
    },
    /// A filled rule in the current list.
    Rule(Box<RuleEvent>),
    /// A filled rule placed in a vertical list.
    VerticalRule(Box<RuleEvent>),
    /// Rigid horizontal or vertical spacing.
    Kern {
        /// Kern amount.
        value: Scaled,
        /// List orientation receiving the kern.
        axis: KernAxis,
    },
    /// Explicit horizontal or vertical glue.
    Glue(Box<GlueEvent>),
    /// Completed alignment material whose entries need dimension fitting.
    Alignment(Box<AlignmentEvent>),
    /// A non-printing output instruction inserted into the current list.
    Whatsit(Box<Whatsit>),
    /// Break cost in the current horizontal or vertical list.
    Penalty {
        /// Penalty value; values at or below -10000 force a break.
        value: i32,
        /// Whether the penalty belongs to a vertical list.
        vertical: bool,
    },
    /// A complete box moved from a box register into the current list.
    MaterializedBox(Box<BoxNode>),
    /// Inserts, copies, or clears a materialized box register.
    UseBoxRegister {
        /// Box register being used.
        index: u8,
        /// Whether the source register becomes void.
        clear: bool,
        /// Whether to insert the register's children instead of the box itself.
        unbox: bool,
        /// Whether clearing bypasses group restoration.
        global: bool,
        /// Whether the box is being inserted into a horizontal list.
        inline: bool,
    },
    /// Copies one materialized box register into another.
    CopyBoxRegister {
        /// Destination register.
        target: u8,
        /// Source register.
        source: u8,
        /// Whether the source remains intact.
        copy: bool,
        /// Whether the assignments bypass group restoration.
        global: bool,
    },
    /// Splits a vertical box register at a target height.
    SplitBoxRegister {
        /// Register supplying the vertical box and receiving its remainder.
        source: u8,
        /// Register receiving the split-off top part.
        target: u8,
        /// Requested height of the top part.
        height: Scaled,
        /// Slot filled with the materialized top part.
        top: BoxCapture,
        /// Slot filled with the materialized remainder, when nonempty.
        bottom: BoxCapture,
        /// Whether assignments bypass group restoration.
        global: bool,
    },
    /// Removes the last box from the current list and captures it.
    TakeLastBox(Box<BoxCapture>),
    /// Stores a previously captured box into a box register.
    AssignCapturedBox {
        /// Destination box register.
        index: u8,
        /// Captured materialized box.
        capture: BoxCapture,
        /// Whether the assignment bypasses group restoration.
        global: bool,
    },
    /// Removes the last node of the requested kind from the current list.
    RemoveLastNode(RemovedNodeKind),
    /// Removes the last box, glue, kern, or penalty as a group assignment?
    SetBoxDimension {
        /// Box register being changed.
        index: u8,
        /// Dimension field being assigned.
        field: BoxDimensionField,
        /// New value.
        value: Scaled,
        /// Whether the assignment bypasses group restoration.
        global: bool,
    },
    /// Applies a horizontal or vertical displacement to the next box.
    SetNextBoxMotion {
        /// Horizontal displacement, positive to the right.
        x_offset: Scaled,
        /// Vertical displacement, positive upward.
        shift: Scaled,
    },
    /// Captures the next box or rule as a leaders pattern.
    BeginLeader(LeaderKind),
    /// Completes a leaders pattern with its adjustable glue.
    EndLeader(Box<OrderedGlue>),
    /// Attaches a materialized vertical adjustment box to the current line.
    Adjustment(Box<BoxNode>),
    /// Child nodes inserted directly when a box register is unboxed.
    MaterializedNodes {
        /// Nodes copied from the unboxed register.
        nodes: Box<NodeList>,
        /// Whether the nodes belong to a horizontal list.
        horizontal: bool,
    },
    /// Installs a materialized box directly into a register.
    SetBoxRegister {
        /// Register index.
        index: u8,
        /// Materialized box value.
        node: Box<BoxNode>,
    },
    /// Records a page mark with its class and expansion-time tokens.
    Mark {
        /// Mark class.
        class: u16,
        /// Tokens carried by the mark.
        tokens: Vec<Token>,
    },
    /// Starts capturing the next box as a shipped page.
    BeginShipout,
    /// Finishes a shipped page.
    EndShipout,
    /// Requests a diagnostic dump of the current execution lists.
    ShowLists {
        /// Source position of `\showlists`.
        position: Position,
        /// Mode active when `\showlists` executed.
        mode: Mode,
    },
    /// The start of a scope for font switches and local macro definitions.
    BeginGroup,
    /// The end of the innermost scope, restoring its previous state.
    EndGroup,
    /// Sets the target width of subsequent paragraphs.
    SetHSize(Scaled),
    /// Sets the DVI/XDV output magnification.
    SetMag {
        /// Requested magnification factor (normally 1000).
        value: u32,
        /// Whether the assignment bypasses group restoration.
        global: bool,
    },
    /// Sets the first-line indentation of subsequent paragraphs.
    SetParIndent(Scaled),
    /// Reports whether a nonempty `\output` token list is installed.
    SetOutputRoutine(bool),
    /// Sets the baseline distance between lines of subsequent paragraphs.
    SetBaselineSkip(Scaled),
    /// Sets baseline glue with explicit infinite orders.
    SetOrderedBaselineSkip(Box<OrderedGlue>),
    /// Sets the extra vertical space after subsequent paragraphs.
    SetParSkip(Box<Glue>),
    /// Sets paragraph glue with explicit infinite orders.
    SetOrderedParSkip(Box<OrderedGlue>),
    /// Sets the vertical height available on subsequent pages.
    SetVSize(Scaled),
    /// Sets the glue above the first box on a page.
    SetTopSkip(Scaled),
    /// Sets top-of-page glue with explicit infinite orders.
    SetOrderedTopSkip(Box<OrderedGlue>),
    /// Sets the top glue used after a split first box.
    SetSplitTopSkip(Box<OrderedGlue>),
    /// Sets the interline glue used when baselines are too close.
    SetLineSkip(Box<OrderedGlue>),
    /// Sets extra glue preceding every paragraph line.
    SetLeftSkip(Box<OrderedGlue>),
    /// Sets extra glue following every paragraph line.
    SetRightSkip(Box<OrderedGlue>),
    /// Sets explicit interword glue.
    SetSpaceSkip(Box<OrderedGlue>),
    /// Sets interword glue after punctuation with space factor at least 2000.
    SetXSpaceSkip(Box<OrderedGlue>),
    /// Sets glue appended to the final line of a paragraph.
    SetParFillSkip(Box<OrderedGlue>),
    /// Sets the minimum natural baseline gap before lineskip is used.
    SetLineSkipLimit(Scaled),
    /// Sets the hanging indentation applied to selected paragraph lines.
    SetHangIndent(Scaled),
    /// Sets the line number controlling hanging indentation.
    SetHangAfter(i32),
    /// Replaces the explicit per-line indentation and width list.
    SetParshape(Box<Vec<(Scaled, Scaled)>>),
    /// Sets the extra horizontal space appended to scripts.
    SetScriptSpace(Scaled),
    /// Sets the maximum depth retained by constructed boxes.
    SetBoxMaxDepth(Scaled),
    /// Sets the maximum depth retained by a split-off first box.
    SetSplitMaxDepth(Scaled),
    /// Sets the maximum depth retained by a page box.
    SetMaxDepth(Scaled),
    /// Sets the tolerance for reporting underfull horizontal boxes.
    SetHBadness(i32),
    /// Sets the tolerance for reporting underfull vertical boxes.
    SetVBadness(i32),
    /// Sets the horizontal overfull tolerance.
    SetHFuzz(Scaled),
    /// Sets the vertical overfull tolerance.
    SetVFuzz(Scaled),
    /// Sets the rule width used to mark overfull boxes.
    SetOverfullRule(Scaled),
    /// Sets the horizontal page offset used when shipping.
    SetHOffset(Scaled),
    /// Sets the vertical page offset used when shipping.
    SetVOffset(Scaled),
    /// Sets the baseline depth observed by the next vertical list item.
    SetPrevdepth(Scaled),
    /// Sets the space used for null math delimiters and fractions.
    SetNullDelimiterSpace(Scaled),
    /// Sets the shortfall allowed when sizing delimiters.
    SetDelimiterShortfall(Scaled),
    /// Sets the delimiter sizing factor in thousandths.
    SetDelimiterFactor(i32),
    /// Sets an optional explicit width for subsequent displayed formulas.
    SetDisplayWidth(Scaled),
    /// Sets the left indentation applied to subsequent displayed formulas.
    SetDisplayIndent(Scaled),
    /// Replaces the glue above long displayed formulas.
    SetAboveDisplaySkip(Box<Glue>),
    /// Replaces long-display glue with explicit infinite orders.
    SetOrderedAboveDisplaySkip(Box<OrderedGlue>),
    /// Replaces the glue above short displayed formulas.
    SetAboveDisplayShortSkip(Box<Glue>),
    /// Replaces short-display glue with explicit infinite orders.
    SetOrderedAboveDisplayShortSkip(Box<OrderedGlue>),
    /// Replaces the glue below long displayed formulas.
    SetBelowDisplaySkip(Box<Glue>),
    /// Replaces below-display glue with explicit infinite orders.
    SetOrderedBelowDisplaySkip(Box<OrderedGlue>),
    /// Replaces the glue below short displayed formulas.
    SetBelowDisplayShortSkip(Box<Glue>),
    /// Replaces below-short-display glue with explicit infinite orders.
    SetOrderedBelowDisplayShortSkip(Box<OrderedGlue>),
    /// Sets the penalty before a displayed formula.
    SetPreDisplayPenalty(i32),
    /// Sets the penalty after a displayed formula.
    SetPostDisplayPenalty(i32),
    /// Sets the display-widow penalty parameter.
    SetDisplayWidowPenalty(i32),
    /// Assigns or clears the skew character of a logical font.
    SetSkewChar(Box<SkewCharEvent>),
    /// Assigns or clears the hyphenation character of a logical font.
    SetHyphenChar(Box<HyphenCharEvent>),
    /// Sets the default hyphenation character used by newly used fonts.
    SetDefaultHyphenChar(Option<u8>),
    /// Sets the default skew character used by fonts without an override.
    SetDefaultSkewChar(Option<u8>),
    /// Sets the break penalty after binary operators in math formulas.
    SetBinOpPenalty(i32),
    /// Sets the break penalty after relations in math formulas.
    SetRelPenalty(i32),
    /// Overrides one fontdimen value for a specific font instance.
    SetFontDimen {
        /// Font instance whose parameter changes.
        spec: Box<FontSpec>,
        /// One-based fontdimen index.
        index: u8,
        /// Replacement dimension in scaled points.
        value: Scaled,
    },
    /// Sets the line penalty used by subsequent line-breaking decisions.
    SetLinePenalty(i64),
    /// Sets the penalty for breaking at a discretionary node.
    SetHyphenPenalty(i32),
    /// Sets the penalty for an explicit discretionary hyphen.
    SetExHyphenPenalty(i32),
    /// Sets the badness threshold for the first, non-hyphenating pass.
    SetPretolerance(i64),
    /// Sets the badness threshold for the second line-breaking pass.
    SetTolerance(i64),
    /// Sets extra stretch available during the emergency line-breaking pass.
    SetEmergencyStretch(Scaled),
    /// Sets the penalty for transitions between distant fitness classes.
    SetAdjDemerits(i64),
    /// Sets the extra penalty after consecutive hyphenated lines.
    SetDoubleHyphenDemerits(i64),
    /// Sets the extra penalty when a hyphenated penultimate line precedes the last line.
    SetFinalHyphenDemerits(i64),
    /// Selects a hyphenation dictionary; only language 0 (US English) is available.
    SetLanguage(i32),
    /// Sets the minimum number of letters required before an automatic hyphen.
    SetLeftHyphenMin(i32),
    /// Sets the minimum number of letters required after an automatic hyphen.
    SetRightHyphenMin(i32),
    /// Requests a change in paragraph line count relative to the optimum.
    SetLooseness(i32),
    /// Updates one of the named math-unit spacing parameters.
    SetMuSkip {
        /// Spacing parameter to update.
        kind: MuSkipKind,
        /// New math glue value.
        value: MuGlue,
    },
    /// Adds or replaces one word in the exception dictionary.
    HyphenationException(Box<HyphenationExceptionEvent>),
    /// Adds patterns to the active hyphenation dictionary.
    HyphenationPatterns(Box<HyphenationPatternsEvent>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Macro {
    leading: Vec<Token>,
    parameters: Vec<Vec<Token>>,
    body: Vec<Token>,
    long: bool,
    outer: bool,
    protected: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct MacroPrefixes {
    long: bool,
    outer: bool,
    protected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    Macro(Macro),
    Font { spec: FontSpec, position: Position },
    Count(u8),
    Dimen(u8),
    Skip(u8),
    Muskip(u8),
    Toks(u8),
    MathChar(u16),
    Builtin(String),
    Character { character: char, catcode: u8 },
    ControlSymbol(char),
    Token(TokenKind),
    Undefined,
}

#[derive(Debug, Clone, Copy)]
struct BranchState {
    else_seen: bool,
    is_case: bool,
    position: Position,
}

struct MathState {
    display: bool,
    position: Position,
    group_depth: usize,
    frames: Vec<MathFrame>,
    formula: Option<rutex_math::MathList>,
    equation_side: Option<EquationSide>,
    initial_spacing: MathSpacing,
    surround: Scaled,
    global_mu_updates: Vec<(MuSkipKind, MuGlue)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WrapperKind {
    Overline,
    Underline,
    Radical(rutex_math::Delimiter),
    Accent(rutex_math::MathAtom),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MathFrameKind {
    Root,
    Group,
    Script(rutex_math::ScriptKind),
    Wrapper(WrapperKind),
    Class(rutex_math::AtomClass),
    Fence { left: Option<rutex_math::Delimiter> },
}

struct MathFrame {
    kind: MathFrameKind,
    fam: Option<u8>,
    list: rutex_math::MathList,
    pending_script: Option<rutex_math::ScriptKind>,
    pending_wrapper: Option<WrapperKind>,
    pending_class: Option<rutex_math::AtomClass>,
    fraction: Option<FractionState>,
    undo_mathcodes: Vec<(u8, u16)>,
    undo_math_fonts: Vec<(MathFontStyle, u8, Option<FontSpec>)>,
    undo_mu_skips: Vec<(MuSkipKind, MuGlue)>,
}

impl MathFrame {
    fn new(kind: MathFrameKind, fam: Option<u8>) -> Self {
        Self {
            kind,
            fam,
            list: rutex_math::MathList::new(),
            pending_script: None,
            pending_wrapper: None,
            pending_class: None,
            fraction: None,
            undo_mathcodes: Vec::new(),
            undo_math_fonts: Vec::new(),
            undo_mu_skips: Vec::new(),
        }
    }
}

struct FractionState {
    numerator: rutex_math::MathList,
    bar: bool,
    thickness_sp: Option<i64>,
    left_delimiter: Option<rutex_math::Delimiter>,
    right_delimiter: Option<rutex_math::Delimiter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parameter {
    HSize,
    ParIndent,
    BaselineSkip,
    ParSkip,
    VSize,
    DisplayWidth,
    DisplayIndent,
    AboveDisplaySkip,
    BelowDisplaySkip,
    AboveDisplayShortSkip,
    BelowDisplayShortSkip,
    LinePenalty,
    HyphenPenalty,
    ExHyphenPenalty,
    PreDisplayPenalty,
    PostDisplayPenalty,
    DisplayWidowPenalty,
    Pretolerance,
    Tolerance,
    EmergencyStretch,
    AdjDemerits,
    DoubleHyphenDemerits,
    FinalHyphenDemerits,
    Language,
    LeftHyphenMin,
    RightHyphenMin,
    Looseness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterSlot {
    Count(u8),
    Dimen(u8),
    Skip(u8),
    Muskip(u8),
    Toks(u8),
    Box(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterKind {
    Count,
    Dimen,
    Skip,
    Muskip,
    Toks,
}

#[derive(Debug, Clone)]
enum RegisterValue {
    Count(i32),
    Dimen(Scaled),
    Skip(OrderedGlue),
    Muskip(MuGlue),
    Toks(Vec<Token>),
    Box(Option<StoredBox>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredBox {
    kind: BoxKind,
    width: Scaled,
    height: Scaled,
    depth: Scaled,
    nodes: NodeList,
}

impl StoredBox {
    fn from_node(node: BoxNode) -> Self {
        Self {
            kind: node.kind,
            width: node.width,
            height: node.height,
            depth: node.depth,
            nodes: node.list,
        }
    }

    fn to_node(&self) -> BoxNode {
        BoxNode {
            kind: self.kind,
            width: self.width,
            height: self.height,
            depth: self.depth,
            shift: Scaled::ZERO,
            x_offset: Scaled::ZERO,
            advance: if self.kind.is_horizontal() {
                self.width
            } else {
                Scaled::ZERO
            },
            list: self.nodes.clone(),
        }
    }
}

fn append_vertical_box_nodes(existing: Option<BoxNode>, appended: BoxNode) -> BoxNode {
    let Some(mut existing) = existing else {
        return appended;
    };
    if !existing.kind.is_vertical() || !appended.kind.is_vertical() {
        return appended;
    }
    let mut nodes = existing.list.into_vec();
    nodes.extend(appended.list);
    existing.list = NodeList::from_nodes(nodes);
    existing.width = existing.width.max(appended.width);
    existing.height += appended.height;
    existing.depth = appended.depth;
    existing
}

#[derive(Debug, Clone)]
enum LastNode {
    Glyph,
    Glue(OrderedGlue),
    Kern(Scaled),
    Penalty(i32),
    Rule,
    Box(BoxNode),
    Other(i32),
}

impl LastNode {
    fn from_node(node: &Node) -> Self {
        match node {
            Node::Glyph(_) | Node::Character(_) | Node::Space | Node::SpaceFactor(_) => Self::Glyph,
            Node::Glue(glue) => Self::Glue(OrderedGlue::from_glue(*glue)),
            Node::OrderedGlue(glue) => Self::Glue(*glue),
            Node::Kern(width) => Self::Kern(*width),
            Node::Penalty(value) => Self::Penalty(*value),
            Node::Rule { .. } => Self::Rule,
            Node::Box(boxed) => Self::Box((**boxed).clone()),
            Node::Leader(leader) => Self::Glue(leader.glue),
            Node::Discretionary { .. } => Self::Other(7),
            Node::Mark { .. } => Self::Other(4),
            Node::Insert { .. } => Self::Other(3),
            Node::Adjustment(_) => Self::Other(5),
            Node::Special(_) | Node::Whatsit(_) => Self::Other(8),
        }
    }

    fn node_type(&self) -> i32 {
        match self {
            Self::Box(boxed) if boxed.kind.is_horizontal() => 0,
            Self::Box(_) => 1,
            Self::Rule => 2,
            Self::Glyph => 6,
            Self::Glue(_) => 9,
            Self::Kern(_) => 10,
            Self::Penalty(_) => 11,
            Self::Other(value) => *value,
        }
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

struct GroupFrame {
    bindings: Vec<(String, Option<Binding>)>,
    registers: Vec<(RegisterSlot, RegisterValue)>,
    mathcodes: Vec<(u8, u16)>,
    character_codes: CharacterCodeScope,
    extra_parameters: ExtraParameterScope,
    token_parameters: [Option<Option<Vec<Token>>>; TokenParameter::COUNT],
    math_fonts: Vec<(MathFontStyle, u8, Option<FontSpec>)>,
    fam: Vec<Option<u8>>,
    current_font: Option<FontSpec>,
    settings: LayoutSettings,
    baseline_skip_glue: OrderedGlue,
    par_skip_glue: OrderedGlue,
    display_glues: [OrderedGlue; 4],
    parshape: Option<Vec<(Scaled, Scaled)>>,
    language: i32,
    aftergroup: Vec<Token>,
}

impl GroupFrame {
    fn new(
        settings: LayoutSettings,
        baseline_skip_glue: OrderedGlue,
        par_skip_glue: OrderedGlue,
        display_glues: [OrderedGlue; 4],
        current_font: Option<FontSpec>,
        parshape: Vec<(Scaled, Scaled)>,
        language: i32,
    ) -> Self {
        Self {
            bindings: Vec::new(),
            registers: Vec::new(),
            mathcodes: Vec::new(),
            character_codes: CharacterCodeScope::default(),
            extra_parameters: ExtraParameterScope::default(),
            token_parameters: Default::default(),
            math_fonts: Vec::new(),
            fam: Vec::new(),
            current_font,
            settings,
            baseline_skip_glue,
            par_skip_glue,
            display_glues,
            parshape: Some(parshape),
            language,
            aftergroup: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AssignmentTarget {
    Count(u8),
    Dimen(u8),
    Skip(u8),
    Muskip(u8),
    MuSkip(MuSkipKind),
    Parameter(Parameter),
    Extra(ExtraParameter),
    BoxDimension { index: u8, field: BoxDimensionField },
    FontDimen { spec: FontSpec, index: u8 },
}

#[derive(Debug, Clone, Copy)]
enum ArithmeticOp {
    Advance,
    Multiply,
    Divide,
}

struct ExpansionState {
    bindings: HashMap<String, Binding>,
    groups: Vec<GroupFrame>,
    counts: [i32; 256],
    dimens: [Scaled; 256],
    skips: [OrderedGlue; 256],
    muskip: [MuGlue; 256],
    toks: [Vec<Token>; 256],
    boxes: [Option<StoredBox>; 256],
    mathcodes: [u16; 256],
    uppercase_codes: [u8; 256],
    lowercase_codes: [u8; 256],
    space_factor_codes: [u32; 256],
    delimiter_codes: [u32; 256],
    extra_integers: Vec<i32>,
    space_factor_slot: usize,
    extra_dimens: Vec<Scaled>,
    extra_glues: Vec<OrderedGlue>,
    token_parameters: [Option<Vec<Token>>; TokenParameter::COUNT],
    math_fonts: MathFontTable,
    fam: Option<u8>,
    settings: LayoutSettings,
    baseline_skip_glue: OrderedGlue,
    par_skip_glue: OrderedGlue,
    display_glues: [OrderedGlue; 4],
    parshape: Vec<(Scaled, Scaled)>,
    skew_chars: HashMap<String, Option<u8>>,
    hyphen_chars: HashMap<String, Option<u8>>,
    font_dimens: HashMap<String, HashMap<u8, Scaled>>,
    language: i32,
    condition_stack: Vec<BranchState>,
    definition_depth: usize,
    current_mode: Mode,
    node_lists: Vec<Vec<LastNode>>,
    current_font: Option<FontSpec>,
    font_metrics: Option<Box<dyn FontMetricProvider>>,
    layout_queries: Option<Box<dyn LayoutQueryProvider>>,
    in_output_routine: bool,
    input_streams: [Option<BufReader<File>>; 16],
    input_eof: [bool; 16],
    output_streams: [Option<BufWriter<File>>; 16],
}

impl ExpansionState {
    fn new(
        font_metrics: Option<Box<dyn FontMetricProvider>>,
        layout_queries: Option<Box<dyn LayoutQueryProvider>>,
    ) -> Self {
        let mut extra_integers: Vec<i32> = EXTRA_INTEGER_NAMES
            .iter()
            .map(|(_, default)| *default)
            .collect();
        let clock = host_clock();
        for (name, value) in [
            ("day", clock.day),
            ("month", clock.month),
            ("year", clock.year),
            ("time", clock.time),
        ] {
            if let Some(index) = extra_integer_index(name) {
                extra_integers[index] = value;
            }
        }
        Self {
            bindings: default_bindings(),
            groups: Vec::new(),
            counts: [0; 256],
            dimens: [Scaled::ZERO; 256],
            skips: std::array::from_fn(|_| OrderedGlue::fixed(Scaled::ZERO)),
            muskip: [MuGlue::ZERO; 256],
            toks: std::array::from_fn(|_| Vec::new()),
            boxes: std::array::from_fn(|_| None),
            mathcodes: default_math_codes(),
            uppercase_codes: default_uppercase_codes(),
            lowercase_codes: default_lowercase_codes(),
            space_factor_codes: default_space_factor_codes(),
            delimiter_codes: default_delimiter_codes(),
            extra_integers,
            space_factor_slot: extra_integer_index("spacefactor")
                .expect("spacefactor internal integer exists"),
            extra_dimens: vec![Scaled::ZERO; EXTRA_DIMEN_NAMES.len()],
            extra_glues: EXTRA_GLUE_NAMES
                .iter()
                .map(|name| {
                    if *name == "parfillskip" {
                        OrderedGlue::with_orders(
                            Scaled::ZERO,
                            Scaled::from_sp(65_536),
                            GlueOrder::Fil,
                            Scaled::ZERO,
                            GlueOrder::Normal,
                        )
                    } else {
                        OrderedGlue::fixed(Scaled::ZERO)
                    }
                })
                .collect(),
            token_parameters: Default::default(),
            math_fonts: MathFontTable::default(),
            fam: None,
            settings: LayoutSettings::default(),
            baseline_skip_glue: OrderedGlue::fixed(LayoutSettings::default().baseline_skip),
            par_skip_glue: OrderedGlue::new(
                LayoutSettings::default().par_skip,
                LayoutSettings::default().par_skip_stretch,
                LayoutSettings::default().par_skip_shrink,
            ),
            display_glues: [
                OrderedGlue::from_glue(LayoutSettings::default().above_display_skip),
                OrderedGlue::from_glue(LayoutSettings::default().above_display_short_skip),
                OrderedGlue::from_glue(LayoutSettings::default().below_display_skip),
                OrderedGlue::from_glue(LayoutSettings::default().below_display_short_skip),
            ],
            parshape: Vec::new(),
            skew_chars: HashMap::new(),
            hyphen_chars: HashMap::new(),
            font_dimens: HashMap::new(),
            language: 0,
            condition_stack: Vec::new(),
            definition_depth: 0,
            current_mode: Mode::Vertical,
            node_lists: vec![Vec::new()],
            current_font: None,
            font_metrics,
            layout_queries,
            in_output_routine: false,
            input_streams: std::array::from_fn(|_| None),
            input_eof: [true; 16],
            output_streams: std::array::from_fn(|_| None),
        }
    }

    fn relative_unit(&self, unit: &str, position: Position) -> Result<Scaled> {
        let index = match unit {
            "em" => 6,
            "ex" => 5,
            _ => unreachable!("only em and ex are font-relative units"),
        };
        let font = self.current_font.as_ref().ok_or_else(|| {
            Error::at(format!("unit '{unit}' requires a selected font"), position)
        })?;
        let provider = self.font_metrics.as_ref().ok_or_else(|| {
            Error::at(
                format!("unit '{unit}' requires font metric access"),
                position,
            )
        })?;
        provider
            .fontdimen(font, index)
            .map_err(|message| Error::at(message, position))?
            .ok_or_else(|| {
                Error::at(
                    format!("font '{}' has no fontdimen {index} for {unit}", font.name),
                    position,
                )
            })
    }

    fn jobname(&self) -> String {
        self.layout_queries
            .as_ref()
            .map_or_else(|| "texput".to_owned(), |provider| provider.jobname())
    }

    fn open_input_stream(
        &mut self,
        index: usize,
        name: &str,
        base_dir: Option<PathBuf>,
        diagnostics: &mut DiagnosticSink,
        position: Position,
    ) {
        let path = resolve_io_path(name, base_dir);
        match File::open(&path) {
            Ok(file) => {
                self.input_streams[index] = Some(BufReader::new(file));
                self.input_eof[index] = false;
            }
            Err(error) => {
                self.input_streams[index] = None;
                self.input_eof[index] = true;
                diagnostics.warning(
                    position,
                    format!("cannot open input file {}: {error}", path.display()),
                );
            }
        }
    }

    fn open_output_stream(&mut self, index: usize, path: &str, position: Position) -> Result<()> {
        if self.output_streams[index].is_some() {
            return Err(Error::at(
                format!("output stream {} is already open", index),
                position,
            ));
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .map_err(|error| {
                Error::at(format!("cannot open output file {path}: {error}"), position)
            })?;
        self.output_streams[index] = Some(BufWriter::new(file));
        Ok(())
    }

    fn write_output_stream(
        &mut self,
        stream: i8,
        bytes: &[u8],
        diagnostics: &mut DiagnosticSink,
        position: Position,
    ) -> Result<()> {
        let text = String::from_utf8_lossy(bytes);
        match stream {
            -1 | 17 => {
                diagnostics.log(position, text.into_owned());
                Ok(())
            }
            16 => {
                diagnostics.message(position, text.into_owned());
                Ok(())
            }
            0..=15 => {
                let writer = self.output_streams[usize::from(stream as u8)]
                    .as_mut()
                    .ok_or_else(|| {
                        Error::at(format!("output stream {stream} is not open"), position)
                    })?;
                writer.write_all(bytes).map_err(|error| {
                    Error::at(
                        format!("cannot write output stream {stream}: {error}"),
                        position,
                    )
                })?;
                writer.write_all(b"\n").map_err(|error| {
                    Error::at(
                        format!("cannot write output stream {stream}: {error}"),
                        position,
                    )
                })?;
                writer.flush().map_err(|error| {
                    Error::at(
                        format!("cannot flush output stream {stream}: {error}"),
                        position,
                    )
                })?;
                Ok(())
            }
            _ => Err(Error::at(
                format!("invalid write stream {stream}"),
                position,
            )),
        }
    }

    fn close_output_stream(&mut self, stream: i8, position: Position) -> Result<()> {
        let index = usize::try_from(stream)
            .ok()
            .filter(|index| *index < self.output_streams.len())
            .ok_or_else(|| Error::at(format!("invalid output stream {stream}"), position))?;
        let mut writer = self.output_streams[index]
            .take()
            .ok_or_else(|| Error::at(format!("output stream {stream} is not open"), position))?;
        writer.flush().map_err(|error| {
            Error::at(
                format!("cannot flush output stream {stream}: {error}"),
                position,
            )
        })
    }

    fn apply_whatsit(
        &mut self,
        whatsit: &Whatsit,
        diagnostics: &mut DiagnosticSink,
        position: Position,
    ) -> Result<()> {
        match whatsit {
            Whatsit::Special(_) => Ok(()),
            Whatsit::OpenOut { stream, path } => {
                if !(0..=15).contains(stream) {
                    return Err(Error::at(
                        format!("invalid output stream {stream}"),
                        position,
                    ));
                }
                self.open_output_stream(usize::from(*stream as u8), path, position)
            }
            Whatsit::Write { stream, bytes } => {
                self.write_output_stream(*stream, bytes, diagnostics, position)
            }
            Whatsit::CloseOut { stream } => self.close_output_stream(*stream, position),
        }
    }

    fn drain_shipped_whatsits(&mut self, diagnostics: &mut DiagnosticSink) -> Result<()> {
        let whatsits = self
            .layout_queries
            .as_ref()
            .map_or_else(|| Ok(Vec::new()), |provider| provider.take_whatsits())
            .map_err(|message| Error::at(message, Position::default()))?;
        for whatsit in whatsits {
            self.apply_whatsit(&whatsit, diagnostics, Position::default())?;
        }
        Ok(())
    }

    fn query_integer(&mut self, name: &str, position: Position) -> Result<Option<i32>> {
        let Some(provider) = self.layout_queries.as_ref() else {
            return Ok(None);
        };
        let value = provider
            .integer(name)
            .map_err(|message| Error::at(message, position))?;
        if let Some(value) = value
            && let Some(index) = extra_integer_index(name)
        {
            self.extra_integers[index] = value;
        }
        Ok(value)
    }

    fn query_dimension(&mut self, name: &str, position: Position) -> Result<Option<Scaled>> {
        let Some(provider) = self.layout_queries.as_ref() else {
            return Ok(None);
        };
        let value = provider
            .dimension(name)
            .map_err(|message| Error::at(message, position))?;
        if let Some(value) = value
            && let Some(index) = extra_dimen_index(name)
        {
            self.extra_dimens[index] = value;
        }
        Ok(value)
    }

    fn query_tokens(&self, name: &str, position: Position) -> Result<Option<Vec<Token>>> {
        let Some(provider) = self.layout_queries.as_ref() else {
            return Ok(None);
        };
        provider
            .tokens(name)
            .map_err(|message| Error::at(message, position))
    }

    fn flush_ready_pages(
        &mut self,
        sink: &mut dyn FnMut(Event) -> Result<()>,
        diagnostics: &mut DiagnosticSink,
    ) -> Result<()> {
        if self.in_output_routine {
            return Ok(());
        }
        while let Some(provider) = self.layout_queries.as_ref() {
            let Some((node, penalty)) = provider
                .take_ready_page()
                .map_err(|message| Error::at(message, Position::default()))?
            else {
                break;
            };
            let inserts = provider
                .take_ready_inserts()
                .map_err(|message| Error::at(message, Position::default()))?;
            let insert_penalties = provider
                .ready_insert_penalties()
                .map_err(|message| Error::at(message, Position::default()))?;
            let tokens = self.token_parameters[TokenParameter::Output as usize]
                .clone()
                .unwrap_or_default();
            if tokens.is_empty() {
                continue;
            }
            self.boxes[255] = Some(StoredBox::from_node(node.clone()));
            for (class, insert) in &inserts {
                self.boxes[usize::from(*class)] = Some(StoredBox::from_node(insert.clone()));
            }
            if let Some(index) = extra_integer_index("outputpenalty") {
                self.extra_integers[index] = penalty;
            }
            if let Some(index) = extra_integer_index("insertpenalties") {
                self.extra_integers[index] = insert_penalties;
            }
            let dead_index = extra_integer_index("deadcycles");
            let max_dead_index = extra_integer_index("maxdeadcycles");
            let dead_cycles = dead_index.map_or(0, |index| self.extra_integers[index]);
            let max_dead_cycles = max_dead_index
                .map_or(25, |index| self.extra_integers[index])
                .max(0);
            let exceeded = dead_cycles >= max_dead_cycles;
            self.in_output_routine = true;
            let result = (|| -> Result<()> {
                if exceeded {
                    if let Some(index) = dead_index {
                        self.extra_integers[index] = 0;
                    }
                    sink(Event::SetBoxRegister {
                        index: 255,
                        node: Box::new(node),
                    })?;
                    sink(Event::BeginShipout)?;
                    sink(Event::UseBoxRegister {
                        index: 255,
                        clear: true,
                        unbox: false,
                        global: false,
                        inline: false,
                    })?;
                    sink(Event::EndShipout)?;
                    self.boxes[255] = None;
                    return Ok(());
                }
                if let Some(index) = dead_index {
                    self.extra_integers[index] = dead_cycles.saturating_add(1);
                }
                sink(Event::BeginGroup)?;
                self.enter_group();
                sink(Event::SetBoxRegister {
                    index: 255,
                    node: Box::new(node),
                })?;
                for (class, insert) in &inserts {
                    sink(Event::SetBoxRegister {
                        index: *class,
                        node: Box::new(insert.clone()),
                    })?;
                }
                let mut expansions = 0;
                expand_tokens(
                    false,
                    TokenInput::from_tokens(tokens),
                    self,
                    &mut expansions,
                    sink,
                    diagnostics,
                )?;
                sink(Event::EndGroup)?;
                let _ = self.leave_group();
                Ok(())
            })();
            self.in_output_routine = false;
            for (class, _) in &inserts {
                self.boxes[usize::from(*class)] = None;
            }
            result?;
        }
        Ok(())
    }

    fn current_nodes_mut(&mut self) -> &mut Vec<LastNode> {
        self.node_lists
            .last_mut()
            .expect("the execution list stack is never empty")
    }

    fn push_node(&mut self, node: LastNode) {
        self.current_nodes_mut().push(node);
    }

    fn last_node(&self) -> Option<&LastNode> {
        self.node_lists.last().and_then(|nodes| nodes.last())
    }

    fn begin_node_list(&mut self) {
        self.node_lists.push(Vec::new());
    }

    fn end_node_list(&mut self, boxed: Option<BoxNode>) {
        if self.node_lists.len() > 1 {
            self.node_lists.pop();
        }
        self.push_node(LastNode::Box(boxed.unwrap_or_else(empty_box_node)));
    }

    fn reset_current_nodes(&mut self) {
        self.current_nodes_mut().clear();
    }

    fn replace_current_nodes_from_box(&mut self, boxed: &BoxNode) {
        *self.current_nodes_mut() = boxed
            .list
            .as_slice()
            .iter()
            .map(LastNode::from_node)
            .collect();
    }

    fn enter_group(&mut self) {
        self.groups.push(GroupFrame::new(
            self.settings,
            self.baseline_skip_glue,
            self.par_skip_glue,
            self.display_glues,
            self.current_font.clone(),
            self.parshape.clone(),
            self.language,
        ));
    }

    fn effective_global(&self, explicit: bool) -> bool {
        let globaldefs =
            extra_integer_index("globaldefs").map_or(0, |index| self.extra_integers[index]);
        if globaldefs > 0 {
            true
        } else if globaldefs < 0 {
            false
        } else {
            explicit
        }
    }

    fn leave_group(&mut self) -> Vec<Token> {
        let mut frame = self.groups.pop().expect("group scopes stay in sync");
        restore_scope(&mut self.bindings, std::mem::take(&mut frame.bindings));
        for (slot, previous) in frame.registers.into_iter().rev() {
            match (slot, previous) {
                (RegisterSlot::Count(index), RegisterValue::Count(value)) => {
                    self.counts[index as usize] = value;
                }
                (RegisterSlot::Dimen(index), RegisterValue::Dimen(value)) => {
                    self.dimens[index as usize] = value;
                }
                (RegisterSlot::Skip(index), RegisterValue::Skip(value)) => {
                    self.skips[index as usize] = value;
                }
                (RegisterSlot::Muskip(index), RegisterValue::Muskip(value)) => {
                    self.muskip[index as usize] = value;
                }
                (RegisterSlot::Toks(index), RegisterValue::Toks(value)) => {
                    self.toks[index as usize] = value;
                }
                (RegisterSlot::Box(index), RegisterValue::Box(value)) => {
                    self.boxes[index as usize] = value;
                }
                _ => unreachable!("register scope records matching value kinds"),
            }
        }
        for (index, previous) in frame.mathcodes.into_iter().rev() {
            self.mathcodes[usize::from(index)] = previous;
        }
        for (table, index, previous) in frame.character_codes.entries.into_iter().rev() {
            match table {
                CharacterCodeTable::Uppercase => {
                    self.uppercase_codes[usize::from(index)] = previous as u8;
                }
                CharacterCodeTable::Lowercase => {
                    self.lowercase_codes[usize::from(index)] = previous as u8;
                }
                CharacterCodeTable::SpaceFactor => {
                    self.space_factor_codes[usize::from(index)] = previous;
                }
                CharacterCodeTable::Delimiter => {
                    self.delimiter_codes[usize::from(index)] = previous;
                }
            }
        }
        let extra = frame.extra_parameters;
        for (index, previous) in extra.integers.into_iter().rev() {
            self.extra_integers[index] = previous;
        }
        for (index, previous) in extra.dimens.into_iter().rev() {
            self.extra_dimens[index] = previous;
        }
        for (index, previous) in extra.glues.into_iter().rev() {
            self.extra_glues[index] = previous;
        }
        for (current, saved) in self.token_parameters.iter_mut().zip(frame.token_parameters) {
            if let Some(saved) = saved {
                *current = saved;
            }
        }
        for (style, family, previous) in frame.math_fonts.into_iter().rev() {
            self.math_fonts.set(style, family, previous);
        }
        for previous in frame.fam.into_iter().rev() {
            self.fam = previous;
        }
        self.current_font = frame.current_font;
        self.settings = frame.settings;
        self.baseline_skip_glue = frame.baseline_skip_glue;
        self.par_skip_glue = frame.par_skip_glue;
        self.display_glues = frame.display_glues;
        if let Some(parshape) = frame.parshape {
            self.parshape = parshape;
        }
        self.language = frame.language;
        frame.aftergroup
    }
}

struct ExpandedToken {
    token: Token,
    protected: bool,
}

struct OpenBox {
    group_depth: usize,
    position: Position,
    shipout: bool,
    capture: BoxCapture,
    setbox: Option<PendingSetBox>,
    leader: Option<LeaderKind>,
    return_to_math: bool,
    return_adjustment: bool,
}

struct SuspendedMath {
    state: MathState,
    kind: BoxKind,
}

struct PendingSetBox {
    index: u8,
    placeholder: StoredBox,
    capture: BoxCapture,
    global: bool,
    append: bool,
    insert: Option<Box<InsertSpec>>,
    after_assignment: Option<Token>,
}

struct Expansion {
    tokens: Vec<ExpandedToken>,
}

impl Expansion {
    fn unprotected(tokens: Vec<Token>) -> Self {
        Self {
            tokens: tokens
                .into_iter()
                .map(|token| ExpandedToken {
                    token,
                    protected: false,
                })
                .collect(),
        }
    }

    fn protected(tokens: Vec<Token>) -> Self {
        Self {
            tokens: tokens
                .into_iter()
                .map(|token| ExpandedToken {
                    token,
                    protected: true,
                })
                .collect(),
        }
    }
}

/// Expands macros and built-ins from a token stream into layout events.
///
/// Definitions are local to the innermost group, except at top level. The bye
/// command stops processing further tokens. Undefined commands, unbalanced
/// groups, malformed definitions, and exceeded expansion limits return an
/// error with a source position.
pub fn expand(tokens: Vec<Token>) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    let mut diagnostics = DiagnosticSink::new();
    expand_into(
        tokens,
        &mut |event| {
            events.push(event);
            Ok(())
        },
        &mut diagnostics,
    )?;
    Ok(events)
}

/// Expands tokenized input incrementally, passing each semantic event to a sink.
pub fn expand_into(
    tokens: Vec<Token>,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
) -> Result<()> {
    let mut state = ExpansionState::new(None, None);
    let mut expansions = 0;
    expand_tokens(
        false,
        TokenInput::from_tokens(tokens),
        &mut state,
        &mut expansions,
        sink,
        diagnostics,
    )
}

/// Tokenizes and expands source while applying `\catcode` assignments as soon
/// as they execute, so later characters are read with the updated table.
pub fn expand_source(source: &str) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    let mut diagnostics = DiagnosticSink::new();
    expand_source_into(
        source,
        &mut |event| {
            events.push(event);
            Ok(())
        },
        &mut diagnostics,
    )?;
    Ok(events)
}

/// Tokenizes and expands source incrementally into a semantic event sink.
pub fn expand_source_into(
    source: &str,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
) -> Result<()> {
    let mut state = ExpansionState::new(None, None);
    let mut expansions = 0;
    expand_tokens(
        false,
        TokenInput::from_source(source),
        &mut state,
        &mut expansions,
        sink,
        diagnostics,
    )
}

/// Expands source while resolving `\input` relative to `base_dir` first.
pub fn expand_source_in_dir(source: &str, base_dir: Option<&Path>) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    let mut diagnostics = DiagnosticSink::new();
    expand_source_in_dir_into(
        source,
        base_dir,
        &mut |event| {
            events.push(event);
            Ok(())
        },
        &mut diagnostics,
    )?;
    Ok(events)
}

/// Expands source with base-directory `\input` resolution into a sink.
pub fn expand_source_in_dir_into(
    source: &str,
    base_dir: Option<&Path>,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
) -> Result<()> {
    let mut state = ExpansionState::new(None, None);
    let mut expansions = 0;
    expand_tokens(
        false,
        TokenInput::from_source_with_base(source, base_dir.map(Path::to_path_buf)),
        &mut state,
        &mut expansions,
        sink,
        diagnostics,
    )
}

/// Persistent macro state retained after expanding the main document.
///
/// The layout pipeline uses this handle to seed box 255 from each page and
/// execute the format's stored output routine with the same definitions and
/// registers that were active at the end of the document.
pub struct ExpansionSession {
    state: ExpansionState,
}

impl ExpansionSession {
    /// Reports whether the document installed an `\output` token list.
    pub fn has_output_routine(&self) -> bool {
        self.state.token_parameters[TokenParameter::Output as usize].is_some()
    }

    /// Runs the stored output routine for every page already made ready.
    pub fn flush_ready_pages(
        &mut self,
        sink: &mut dyn FnMut(Event) -> Result<()>,
        diagnostics: &mut DiagnosticSink,
    ) -> Result<()> {
        self.state.flush_ready_pages(sink, diagnostics)
    }

    /// Installs a materialized box into a box register before output execution.
    pub fn set_box_register(&mut self, index: u8, node: BoxNode) {
        self.state.boxes[usize::from(index)] = Some(StoredBox::from_node(node));
    }

    /// Expands the stored `\output` token list into layout events.
    pub fn run_output_routine(
        &mut self,
        sink: &mut dyn FnMut(Event) -> Result<()>,
        diagnostics: &mut DiagnosticSink,
    ) -> Result<()> {
        let tokens = self.state.token_parameters[TokenParameter::Output as usize]
            .clone()
            .unwrap_or_default();
        if tokens.is_empty() {
            return Ok(());
        }
        let mut expansions = 0;
        expand_tokens(
            false,
            TokenInput::from_tokens(tokens),
            &mut self.state,
            &mut expansions,
            sink,
            diagnostics,
        )
    }

    /// Executes output-time file operations retained in shipped pages.
    #[doc(hidden)]
    pub fn apply_whatsits(
        &mut self,
        whatsits: &[Whatsit],
        diagnostics: &mut DiagnosticSink,
    ) -> Result<()> {
        for whatsit in whatsits {
            self.state
                .apply_whatsit(whatsit, diagnostics, Position::default())?;
        }
        Ok(())
    }
}

/// Expands source while retaining macro state for a later `\output` pass.
pub fn expand_source_in_dir_with_session(
    source: &str,
    base_dir: Option<&Path>,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
) -> Result<ExpansionSession> {
    expand_source_in_dir_with_session_and_metrics(source, base_dir, sink, diagnostics, None)
}

/// Expands source with retained macro state and a provider for `em` and `ex`.
pub fn expand_source_in_dir_with_session_and_metrics(
    source: &str,
    base_dir: Option<&Path>,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    font_metrics: Option<Box<dyn FontMetricProvider>>,
) -> Result<ExpansionSession> {
    expand_source_in_dir_with_session_and_providers(
        source,
        base_dir,
        sink,
        diagnostics,
        font_metrics,
        None,
    )
}

/// Expands source with retained macro state plus font and layout query providers.
pub fn expand_source_in_dir_with_session_and_providers(
    source: &str,
    base_dir: Option<&Path>,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    font_metrics: Option<Box<dyn FontMetricProvider>>,
    layout_queries: Option<Box<dyn LayoutQueryProvider>>,
) -> Result<ExpansionSession> {
    let mut state = ExpansionState::new(font_metrics, layout_queries);
    let mut expansions = 0;
    expand_tokens(
        false,
        TokenInput::from_source_with_base(source, base_dir.map(Path::to_path_buf)),
        &mut state,
        &mut expansions,
        sink,
        diagnostics,
    )?;
    Ok(ExpansionSession { state })
}

fn expand_tokens(
    math_field: bool,
    mut input: TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
) -> Result<()> {
    expand_tokens_inner(
        math_field,
        &mut input,
        state,
        expansions,
        sink,
        diagnostics,
        None,
        false,
        None,
    )
    .map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AlignmentBoundary {
    Tab(Position),
    Span { position: Position, omitted: bool },
    Row { position: Position, final_row: bool },
    NoAlign(Position),
    Close(Token),
    Stop,
}

const ALIGNMENT_SUFFIX_SENTINEL: &str = "\0rutex:alignment-suffix";
const ALIGNMENT_HOOK_SENTINEL: &str = "\0rutex:alignment-hook";

#[allow(clippy::too_many_arguments, clippy::needless_borrow)]
fn expand_tokens_inner(
    mut math_field: bool,
    mut input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    initial_mode: Option<Mode>,
    stop_at_alignment_boundary: bool,
    mut cell_suffix: Option<Vec<Token>>,
) -> Result<Option<AlignmentBoundary>> {
    let mut group_positions = Vec::new();
    let mut global_prefix = false;
    let mut long_prefix = false;
    let mut outer_prefix = false;
    let mut protected_prefix = false;
    let mut immediate_prefix = false;
    let mut ended_by_bye = false;
    let mut ignoring_spaces = false;
    let mut shipout_pending = false;
    let mut pending_setbox: Option<PendingSetBox> = None;
    let mut pending_motion: Option<(Scaled, Scaled)> = None;
    let mut pending_leader: Option<LeaderKind> = None;
    let mut suspended_math: Vec<SuspendedMath> = Vec::new();
    let mut modes = ModeStack::new();
    if let Some(mode) = initial_mode {
        modes.push(mode);
    } else if math_field {
        modes.push(Mode::RestrictedHorizontal);
    }
    let mut open_boxes: Vec<OpenBox> = Vec::new();
    let mut after_assignment: Option<Token> = None;
    let mut math: Option<MathState> = None;
    let mut pending_boundary: Option<AlignmentBoundary> = None;
    let mut cell_omitted = false;

    while let Some(mut token) = input.pop_front() {
        state.flush_ready_pages(sink, diagnostics)?;
        state.drain_shipped_whatsits(diagnostics)?;
        let protected = std::mem::take(&mut token.protected);
        if stop_at_alignment_boundary
            && matches!(&token.kind, TokenKind::ControlWord(name) if name == ALIGNMENT_HOOK_SENTINEL)
        {
            finish_horizontal_mode(&mut modes, state, sink)?;
            return Ok(Some(AlignmentBoundary::Stop));
        }
        if stop_at_alignment_boundary
            && matches!(&token.kind, TokenKind::ControlWord(name) if name == ALIGNMENT_SUFFIX_SENTINEL)
            && let Some(boundary) = pending_boundary.take()
        {
            finish_horizontal_mode(&mut modes, state, sink)?;
            return Ok(Some(boundary));
        }
        if let TokenKind::ControlWord(name) = &token.kind
            && let Some(Binding::Token(kind)) = state.bindings.get(name)
        {
            let kind = kind.clone();
            token.catcode = token_kind_catcode(&kind);
            token.kind = kind;
        }
        if let TokenKind::Character(character) = token.kind
            && token.catcode == 13
        {
            token.kind = TokenKind::ControlWord(active_key(character));
        }
        if let TokenKind::ControlSymbol(symbol) = &token.kind {
            let key = control_symbol_key(*symbol);
            if state.bindings.contains_key(&key) {
                token.kind = TokenKind::ControlWord(key);
            }
        }
        if ignoring_spaces {
            if token.kind == TokenKind::Space {
                continue;
            }
            ignoring_spaces = !protected
                && match &token.kind {
                    TokenKind::ControlWord(name) => {
                        match effective_binding(name, &state.bindings) {
                            Binding::Macro(_) => true,
                            Binding::Builtin(name) => {
                                is_expandable_builtin(&name)
                                    || is_conditional_start(&name)
                                    || matches!(
                                        name.as_str(),
                                        "unless" | "else" | "or" | "fi" | "input"
                                    )
                            }
                            _ => false,
                        }
                    }
                    _ => false,
                };
        }
        if !matches!(token.kind, TokenKind::ControlWord(_)) {
            global_prefix = false;
            long_prefix = false;
            outer_prefix = false;
            protected_prefix = false;
            immediate_prefix = false;
        }
        if stop_at_alignment_boundary {
            let boundary = match &token.kind {
                TokenKind::Character('&') if token.catcode == 4 => {
                    Some(AlignmentBoundary::Tab(token.position))
                }
                TokenKind::Character('#') if token.catcode == 6 => {
                    return Err(Error::at(
                        "alignment template parameter '#' cannot be used as cell content",
                        token.position,
                    ));
                }
                TokenKind::EndGroup if group_positions.is_empty() => {
                    Some(AlignmentBoundary::Close(token.clone()))
                }
                TokenKind::ControlWord(name) => match effective_binding(name, &state.bindings) {
                    Binding::Builtin(target) if target == "omit" => {
                        cell_omitted = true;
                        None
                    }
                    Binding::Builtin(target) if target == "span" => Some(AlignmentBoundary::Span {
                        position: token.position,
                        omitted: cell_omitted,
                    }),
                    Binding::Builtin(target) if target == "cr" || target == "crcr" => {
                        Some(AlignmentBoundary::Row {
                            position: token.position,
                            final_row: target == "crcr",
                        })
                    }
                    Binding::Builtin(target) if target == "noalign" => {
                        Some(AlignmentBoundary::NoAlign(token.position))
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(boundary) = boundary {
                if let Some(suffix) = cell_suffix.take() {
                    let position = token.position;
                    pending_boundary = Some(boundary);
                    input.push_front(Token {
                        kind: TokenKind::ControlWord(ALIGNMENT_SUFFIX_SENTINEL.to_owned()),
                        position,
                        catcode: 16,
                        protected: false,
                    });
                    push_tokens_front(&mut input, suffix, position)?;
                    continue;
                }
                finish_horizontal_mode(&mut modes, state, sink)?;
                return Ok(Some(boundary));
            }
        }
        if let TokenKind::Character(character) = token.kind {
            if token.catcode == 4 {
                return Err(Error::at(
                    format!("misplaced alignment tab '{character}'"),
                    token.position,
                ));
            }
            if token.catcode == 6 {
                return Err(Error::at(
                    format!("unescaped macro parameter character '{character}'"),
                    token.position,
                ));
            }
            if token.catcode == 15 {
                return Err(Error::at(
                    format!("invalid character code U+{:02X}", character as u32),
                    token.position,
                ));
            }
        }
        state.current_mode = modes.top();
        if modes.top().is_vertical() && starts_implicit_paragraph(&token, state) {
            let display = token.kind == TokenKind::MathShift
                && input
                    .front()
                    .is_some_and(|next| next.kind == TokenKind::MathShift);
            start_paragraph(&mut modes, state);
            if !display {
                append_indent(state, sink)?;
            }
            let position = token.position;
            input.push_front(token);
            insert_token_hook(
                TokenParameter::EveryPar,
                &mut input,
                state,
                expansions,
                position,
            )?;
            continue;
        }
        if token.kind == TokenKind::MathShift {
            if let Some(mut math_state) = math.take() {
                if math_state.display
                    && !matches!(input.front(), Some(next) if next.kind == TokenKind::MathShift)
                {
                    return Err(Error::at("display math must end with $$", token.position));
                }
                if math_state.display {
                    input.pop_front();
                }
                if group_positions.len() > math_state.group_depth
                    && group_positions
                        .last()
                        .is_some_and(|&(_, explicit)| explicit)
                {
                    return Err(Error::at(
                        "missing \\endgroup before closing math mode",
                        token.position,
                    ));
                }
                if math_state.frames.len() != 1 {
                    let nested = math_state.frames.last().expect("nested math frame exists");
                    let message = if nested.kind == MathFrameKind::Group {
                        "unclosed group inside math mode"
                    } else if matches!(nested.kind, MathFrameKind::Fence { .. }) {
                        "\\left is missing matching \\right"
                    } else {
                        "math construct is missing its argument"
                    };
                    return Err(Error::at(message, token.position));
                }
                let trailing = finish_math_frame(
                    math_state
                        .frames
                        .last_mut()
                        .expect("root math frame exists"),
                    token.position,
                )?;
                let (list, equation_number) = if let Some(side) = math_state.equation_side {
                    (
                        math_state
                            .formula
                            .take()
                            .expect("an equation marker saved the formula list"),
                        Some(EquationNumber {
                            side,
                            list: trailing,
                        }),
                    )
                } else {
                    (trailing, None)
                };
                let fonts = state.math_fonts.clone();
                revert_math_assignments(&mut math_state, state);
                let aftergroup = state.leave_group();
                input.leave_group();
                modes.pop();
                state.current_mode = modes.top();
                sink(Event::Math(Box::new(MathEvent {
                    display: math_state.display,
                    list,
                    fonts: Box::new(fonts),
                    spacing: math_state.initial_spacing,
                    surround: math_state.surround,
                    equation_number,
                })))?;
                for &(kind, value) in &math_state.global_mu_updates {
                    sink(Event::SetMuSkip { kind, value })?;
                }
                reset_space_factor(state);
                push_tokens_front(&mut input, aftergroup, token.position)?;
            } else {
                let display =
                    matches!(input.front(), Some(next) if next.kind == TokenKind::MathShift);
                if display {
                    input.pop_front();
                }
                math = Some(MathState {
                    display,
                    position: token.position,
                    group_depth: group_positions.len(),
                    frames: vec![MathFrame::new(MathFrameKind::Root, None)],
                    formula: None,
                    equation_side: None,
                    initial_spacing: state.settings.math_spacing,
                    surround: extra_dimen_index("mathsurround")
                        .map_or(Scaled::ZERO, |index| state.extra_dimens[index]),
                    global_mu_updates: Vec::new(),
                });
                state.enter_group();
                input.enter_group();
                modes.push(Mode::Math { display });
                state.current_mode = modes.top();
                reset_space_factor(state);
                let hook = if display {
                    TokenParameter::EveryDisplay
                } else {
                    TokenParameter::EveryMath
                };
                if !std::mem::take(&mut math_field) {
                    insert_token_hook(hook, &mut input, state, expansions, token.position)?;
                }
            }
            continue;
        }
        if let Some(math_state) = &mut math {
            match &token.kind {
                TokenKind::Character('#') if token.catcode == 6 => {
                    return Err(Error::at(
                        "unescaped macro parameter character '#' inside math mode",
                        token.position,
                    ));
                }
                TokenKind::Character(character) => {
                    push_math_character(math_state, &state.mathcodes, *character, token.position)?;
                    continue;
                }
                TokenKind::Space => continue,
                TokenKind::Superscript | TokenKind::Subscript => {
                    let frame = math_state.frames.last_mut().expect("math frame exists");
                    if frame.pending_script.is_some() {
                        return Err(Error::at(
                            "script marker is missing its argument",
                            token.position,
                        ));
                    }
                    if frame.pending_wrapper.is_some() || frame.pending_class.is_some() {
                        return Err(Error::at(
                            "math command is missing its argument before the script marker",
                            token.position,
                        ));
                    }
                    if frame.list.is_empty() {
                        return Err(Error::at("script marker has no base atom", token.position));
                    }
                    frame.pending_script = Some(if matches!(&token.kind, TokenKind::Superscript) {
                        rutex_math::ScriptKind::Superscript
                    } else {
                        rutex_math::ScriptKind::Subscript
                    });
                    continue;
                }
                TokenKind::Paragraph => {
                    return Err(Error::at(
                        "paragraph ended inside math mode",
                        token.position,
                    ));
                }
                TokenKind::BeginGroup => {
                    group_positions.push((token.position, false));
                    state.enter_group();
                    input.enter_group();
                    begin_math_frame(math_state);
                    continue;
                }
                TokenKind::EndGroup => {
                    if group_positions.len() > math_state.group_depth
                        && group_positions
                            .last()
                            .is_some_and(|&(_, explicit)| explicit)
                    {
                        return Err(Error::at(
                            "expected \\endgroup before closing brace",
                            token.position,
                        ));
                    }
                    end_math_frame(math_state, state, token.position)?;
                    group_positions.pop();
                    let aftergroup = state.leave_group();
                    input.leave_group();
                    push_tokens_front(&mut input, aftergroup, token.position)?;
                    continue;
                }
                TokenKind::ControlSymbol(symbol)
                    if matches!(symbol, '%' | '$' | '&' | '#' | '_' | '{' | '}') =>
                {
                    push_math_character(math_state, &state.mathcodes, *symbol, token.position)?;
                    continue;
                }
                _ => {}
            }
        }
        match token.kind {
            TokenKind::Character('#') if token.catcode == 6 => {
                return Err(Error::at(
                    "unescaped macro parameter character '#' (use \\# for a literal)",
                    token.position,
                ));
            }
            TokenKind::Character('_') => {
                return Err(Error::at(
                    "unescaped special character '_' is not supported yet",
                    token.position,
                ));
            }
            TokenKind::Character(character) => {
                note_character_space_factor(state, character);
                state.push_node(LastNode::Glyph);
                sink(Event::Character(character))?;
            }
            TokenKind::Space => {
                if !modes.top().is_vertical() {
                    state.push_node(LastNode::Glue(OrderedGlue::fixed(Scaled::ZERO)));
                    sink(Event::SpaceFactor(current_space_factor(state)))?;
                    reset_space_factor(state);
                }
            }
            TokenKind::Paragraph => {
                let entered_paragraph = modes.top() == Mode::Horizontal;
                finish_horizontal_mode(&mut modes, state, sink)?;
                if entered_paragraph {
                    state.reset_current_nodes();
                    state.push_node(LastNode::Box(empty_box_node()));
                }
            }
            TokenKind::BeginGroup => {
                group_positions.push((token.position, false));
                state.enter_group();
                input.enter_group();
                sink(Event::BeginGroup)?;
            }
            TokenKind::EndGroup => {
                let group_depth = group_positions.len();
                match group_positions.pop() {
                    Some((_, false)) => {}
                    Some((_, true)) => {
                        return Err(Error::at(
                            "expected \\endgroup before closing brace",
                            token.position,
                        ));
                    }
                    None => return Err(Error::at("unexpected closing brace", token.position)),
                }
                let closes_box = open_boxes
                    .last()
                    .is_some_and(|open| open.group_depth == group_depth);
                let mut closed_box = None;
                if closes_box {
                    finish_horizontal_mode(&mut modes, state, sink)?;
                    modes.pop();
                    sink(Event::EndBox)?;
                    closed_box = open_boxes.pop();
                }
                let aftergroup = state.leave_group();
                input.leave_group();
                sink(Event::EndGroup)?;
                let mut trailing = aftergroup;
                if let Some(open) = closed_box {
                    let materialized = open.capture.node();
                    if open.return_adjustment {
                        let node = materialized.unwrap_or_else(empty_box_node);
                        sink(Event::Adjustment(Box::new(node)))?;
                        state.push_node(LastNode::Other(5));
                    } else if open.return_to_math {
                        let suspended = suspended_math
                            .pop()
                            .expect("a math box has matching suspended math state");
                        let mut outer = suspended.state;
                        let node = materialized.unwrap_or_else(empty_box_node);
                        outer
                            .frames
                            .last_mut()
                            .expect("suspended math frame exists")
                            .list
                            .nodes
                            .push(rutex_math::MathNode::Box {
                                boxed: node,
                                class: rutex_math::AtomClass::Ord,
                                vertical_center: suspended.kind == BoxKind::VerticalCenter,
                            });
                        math = Some(outer);
                        state.current_mode = modes.top();
                    } else {
                        state.end_node_list(materialized.clone());
                        if open.leader.is_some() {
                            state.current_nodes_mut().pop();
                            let glue =
                                scan_leader_glue(&mut input, state, expansions, token.position)?;
                            sink(Event::EndLeader(Box::new(glue)))?;
                            state.push_node(LastNode::Glue(glue));
                        }
                        if open.shipout {
                            sink(Event::EndShipout)?;
                        }
                        if let Some(pending) = open.setbox {
                            if pending.insert.is_none() {
                                let stored = if pending.append {
                                    let appended = materialized
                                        .unwrap_or_else(|| pending.placeholder.to_node());
                                    let merged = append_vertical_box_nodes(
                                        state.boxes[usize::from(pending.index)]
                                            .as_ref()
                                            .map(StoredBox::to_node),
                                        appended,
                                    );
                                    StoredBox::from_node(merged)
                                } else {
                                    materialized
                                        .map(StoredBox::from_node)
                                        .unwrap_or(pending.placeholder)
                                };
                                write_box_register(
                                    state,
                                    pending.index,
                                    Some(stored),
                                    pending.global,
                                );
                            }
                            if let Some(after) = pending.after_assignment {
                                trailing.push(after);
                            }
                        }
                    }
                    reset_space_factor(state);
                }
                push_tokens_front(&mut input, trailing, token.position)?;
            }
            TokenKind::ControlSymbol(symbol) => {
                let event = symbol_event(symbol, token.position, current_space_factor(state))?;
                match &event {
                    Event::Character(character) => {
                        note_character_space_factor(state, *character);
                    }
                    Event::Space | Event::SpaceFactor(_) => reset_space_factor(state),
                    _ => {}
                }
                note_event_node(state, &event);
                sink(event)?;
            }
            TokenKind::Superscript | TokenKind::Subscript => {
                return Err(Error::at(
                    "super/subscripts are only allowed inside math mode",
                    token.position,
                ));
            }
            TokenKind::MathShift => unreachable!("math shifts are handled before token dispatch"),
            TokenKind::ControlWord(name) => {
                if protected
                    && matches!(effective_binding(&name, &state.bindings), Binding::Macro(_))
                {
                    continue;
                }
                if protected
                    && matches!(
                        effective_binding(&name, &state.bindings),
                        Binding::Builtin(target) if is_expandable_builtin(&target)
                    )
                {
                    continue;
                }
                let bound_character = match state.bindings.get(&name) {
                    Some(Binding::Character { character, catcode }) => Some((*character, *catcode)),
                    _ => None,
                };
                if let Some((character, _catcode)) = bound_character {
                    if let Some(math_state) = &mut math {
                        push_math_character(
                            math_state,
                            &state.mathcodes,
                            character,
                            token.position,
                        )?;
                    } else {
                        note_character_space_factor(state, character);
                        state.push_node(LastNode::Glyph);
                        sink(Event::Character(character))?;
                    }
                    continue;
                }
                let bound_symbol = match state.bindings.get(&name) {
                    Some(Binding::ControlSymbol(symbol)) => Some(*symbol),
                    _ => None,
                };
                if let Some(symbol) = bound_symbol {
                    if let Some(math_state) = &mut math {
                        match symbol_event(symbol, token.position, 1_000)? {
                            Event::Character(character) => {
                                push_math_character(
                                    math_state,
                                    &state.mathcodes,
                                    character,
                                    token.position,
                                )?;
                            }
                            Event::Space | Event::SpaceFactor(_) => {}
                            _ => {
                                return Err(Error::at(
                                    "control symbol is not supported inside math mode yet",
                                    token.position,
                                ));
                            }
                        }
                    } else {
                        let event =
                            symbol_event(symbol, token.position, current_space_factor(state))?;
                        match &event {
                            Event::Character(character) => {
                                note_character_space_factor(state, *character);
                            }
                            Event::Space | Event::SpaceFactor(_) => reset_space_factor(state),
                            _ => {}
                        }
                        note_event_node(state, &event);
                        sink(event)?;
                    }
                    continue;
                }
                if let Some(Binding::Macro(definition)) = state.bindings.get(&name) {
                    if extra_integer_index("tracingmacros")
                        .is_some_and(|index| state.extra_integers[index] > 0)
                    {
                        diagnostics.message(
                            token.position,
                            format!(
                                "\\{name}->{}",
                                detokenize_tokens(
                                    &definition.body,
                                    current_escape_character(state)
                                )
                            ),
                        );
                    }
                    expand_macro(
                        definition,
                        &mut input,
                        token.position,
                        expansions,
                        &state.bindings,
                    )?;
                    continue;
                }
                let expandable = match state.bindings.get(&name) {
                    Some(Binding::Builtin(target)) if is_expandable_builtin(target) => {
                        Some(target.clone())
                    }
                    None if is_expandable_builtin(&name) => Some(name.clone()),
                    _ => None,
                };
                if let Some(target) = expandable {
                    count_expansion(expansions, token.position)?;
                    let expansion =
                        expand_builtin(&target, token.position, &mut input, state, expansions)?;
                    let expanded: Vec<Token> = expansion
                        .tokens
                        .into_iter()
                        .map(|expanded| {
                            let mut token = expanded.token;
                            token.protected = expanded.protected;
                            token
                        })
                        .collect();
                    push_tokens_front(&mut input, expanded, token.position)?;
                    continue;
                }
                let is_relax = match state.bindings.get(&name) {
                    Some(Binding::Builtin(target)) => target == "relax",
                    None => name == "relax",
                    _ => false,
                };
                if is_relax {
                    continue;
                }
                let global = std::mem::take(&mut global_prefix);
                let global = state.effective_global(global);
                let immediate = std::mem::take(&mut immediate_prefix);
                let primitive_name = match state.bindings.get(&name) {
                    Some(Binding::Macro(_)) => {
                        unreachable!("macros are expanded before assignment dispatch")
                    }
                    Some(Binding::Font { spec, position }) => {
                        state.current_font = Some(spec.clone());
                        if math.is_none() {
                            sink(Event::Font(Box::new(FontEvent {
                                spec: spec.clone(),
                                position: *position,
                            })))?;
                        }
                        continue;
                    }
                    Some(Binding::Character { .. }) | Some(Binding::ControlSymbol(_)) => {
                        unreachable!("character aliases are dispatched before assignment")
                    }
                    Some(Binding::Undefined) => {
                        return Err(Error::at(
                            format!("undefined {}", undefined_binding_message(&name)),
                            token.position,
                        ));
                    }
                    Some(Binding::Token(_)) => {
                        unreachable!("token aliases are normalized before dispatch")
                    }
                    Some(Binding::Count(index)) => {
                        let index = *index;
                        assign_count_at(
                            index,
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                        continue;
                    }
                    Some(Binding::Dimen(index)) => {
                        let index = *index;
                        assign_dimen_at(
                            index,
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                        continue;
                    }
                    Some(Binding::Skip(index)) => {
                        let index = *index;
                        assign_skip_at(
                            index,
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                        continue;
                    }
                    Some(Binding::Muskip(index)) => {
                        let index = *index;
                        assign_muskip_at(
                            index,
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                        continue;
                    }
                    Some(Binding::Toks(index)) => {
                        let index = *index;
                        assign_toks_at(
                            index,
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                        continue;
                    }
                    Some(Binding::MathChar(value)) => {
                        let Some(math_state) = math.as_mut() else {
                            return Err(Error::at(
                                "mathchar is only allowed inside math mode",
                                token.position,
                            ));
                        };
                        push_math_mathchar(math_state, *value, token.position)?;
                        continue;
                    }
                    Some(Binding::Builtin(target)) => target.clone(),
                    None => name,
                };

                if primitive_name == "immediate" {
                    immediate_prefix = true;
                    continue;
                }

                if extra_integer_index("tracingcommands")
                    .is_some_and(|index| state.extra_integers[index] > 0)
                {
                    diagnostics.message(
                        token.position,
                        format!(
                            "{{{}: \\{primitive_name}}}",
                            format!("{:?}", modes.top()).to_lowercase()
                        ),
                    );
                }

                if primitive_name == "ifcase" {
                    let value =
                        scan_integer(&mut input, state, expansions, "ifcase", token.position)?;
                    if value == 0 {
                        state.condition_stack.push(BranchState {
                            else_seen: false,
                            is_case: true,
                            position: token.position,
                        });
                    } else if let Some(else_seen) =
                        select_case_branch(&mut input, value, token.position)?
                    {
                        state.condition_stack.push(BranchState {
                            else_seen,
                            is_case: true,
                            position: token.position,
                        });
                    }
                    continue;
                }

                if let Some(condition) = evaluate_condition(
                    &primitive_name,
                    &mut input,
                    state,
                    expansions,
                    modes.top(),
                    token.position,
                )? {
                    if condition {
                        state.condition_stack.push(BranchState {
                            else_seen: false,
                            is_case: false,
                            position: token.position,
                        });
                    } else {
                        match skip_false_branch(&mut input, token.position)? {
                            BranchOutcome::Else => {
                                state.condition_stack.push(BranchState {
                                    else_seen: true,
                                    is_case: false,
                                    position: token.position,
                                });
                            }
                            BranchOutcome::Fi => {}
                        }
                    }
                    continue;
                }

                if primitive_name == "mathchar" {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            "\\mathchar is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    let value =
                        scan_mathchar(&mut input, state, expansions, "mathchar", token.position)?;
                    push_math_mathchar(math_state, value, token.position)?;
                    continue;
                }

                if primitive_name == "mathaccent" {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            "\\mathaccent is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    let value =
                        scan_mathchar(&mut input, state, expansions, "mathaccent", token.position)?;
                    push_math_accent(math_state, value, token.position)?;
                    continue;
                }

                if primitive_name == "delimiter" {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            "\\delimiter is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    let value =
                        scan_integer(&mut input, state, expansions, "delimiter", token.position)?;
                    let delimiter = decode_delimiter_code(value, token.position)?;
                    let frame = math_state.frames.last_mut().expect("math frame exists");
                    if frame.pending_class.is_none() {
                        frame.pending_class = Some(delimiter_atom_class(value));
                    }
                    push_math_delimiter_atom(math_state, delimiter, token.position)?;
                    continue;
                }

                if primitive_name == "fam" {
                    skip_assignment_prefix(&mut input);
                    let value = scan_integer(&mut input, state, expansions, "fam", token.position)?;
                    let family = match value {
                        -1 => None,
                        0..=15 => Some(value as u8),
                        _ => {
                            return Err(Error::at(
                                "fam value must be between -1 and 15",
                                token.position,
                            ));
                        }
                    };
                    assign_fam(state, &mut math, family, global);
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if primitive_name == "skewchar" {
                    let (font, value) =
                        parse_skewchar_assignment(&mut input, state, expansions, token.position)?;
                    state.skew_chars.insert(font.clone(), value);
                    sink(Event::SetSkewChar(Box::new(SkewCharEvent { font, value })))?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if primitive_name == "hyphenchar" {
                    let spec = parse_font_operand(
                        &mut input,
                        state,
                        expansions,
                        "hyphenchar",
                        token.position,
                    )?;
                    skip_assignment_prefix(&mut input);
                    let value =
                        scan_integer(&mut input, state, expansions, "hyphenchar", token.position)?;
                    if !(-1..=255).contains(&value) {
                        return Err(Error::at(
                            "hyphenchar must be between -1 and 255",
                            token.position,
                        ));
                    }
                    let value = (value >= 0).then_some(value as u8);
                    state.hyphen_chars.insert(spec.name.clone(), value);
                    sink(Event::SetHyphenChar(Box::new(HyphenCharEvent {
                        font: spec.name,
                        value,
                    })))?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if primitive_name == "fontdimen" {
                    let index =
                        scan_integer(&mut input, state, expansions, "fontdimen", token.position)?;
                    let index = u8::try_from(index)
                        .ok()
                        .filter(|index| *index >= 1)
                        .ok_or_else(|| {
                            Error::at("fontdimen index must be between 1 and 255", token.position)
                        })?;
                    let spec = parse_font_operand(
                        &mut input,
                        state,
                        expansions,
                        "fontdimen",
                        token.position,
                    )?;
                    skip_assignment_prefix(&mut input);
                    let value =
                        scan_dimension(&mut input, state, expansions, "fontdimen", token.position)?;
                    write_fontdimen(state, spec, index, value, token.position, sink)?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if let Some(kind) = mu_skip_kind_from_name(&primitive_name) {
                    skip_assignment_prefix(&mut input);
                    let value = scan_muglue(
                        &mut input,
                        state,
                        expansions,
                        &primitive_name,
                        token.position,
                    )?;
                    assign_mu_skip_parameter(state, &mut math, kind, value, global, sink)?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if matches!(primitive_name.as_str(), "eqno" | "leqno") {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed in top-level display math"),
                            token.position,
                        ));
                    };
                    if !math_state.display || math_state.frames.len() != 1 {
                        return Err(Error::at(
                            format!(
                                "\\{primitive_name} is only allowed at top level in display math"
                            ),
                            token.position,
                        ));
                    }
                    if math_state.equation_side.is_some() {
                        return Err(Error::at(
                            "display formula already has an equation number",
                            token.position,
                        ));
                    }
                    let formula = finish_math_frame(
                        math_state
                            .frames
                            .last_mut()
                            .expect("root math frame exists"),
                        token.position,
                    )?;
                    math_state.formula = Some(formula);
                    math_state.equation_side = Some(if primitive_name == "eqno" {
                        EquationSide::Right
                    } else {
                        EquationSide::Left
                    });
                    continue;
                }

                if matches!(
                    primitive_name.as_str(),
                    "limits" | "nolimits" | "displaylimits"
                ) {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed inside math mode"),
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last().expect("math frame exists");
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "math command is missing its argument before a limit modifier",
                            token.position,
                        ));
                    }
                    let mode = match primitive_name.as_str() {
                        "limits" => LimitsMode::Limits,
                        "nolimits" => LimitsMode::NoLimits,
                        "displaylimits" => LimitsMode::DisplayLimits,
                        _ => unreachable!(),
                    };
                    set_math_limits(math_state, mode, token.position)?;
                    continue;
                }

                if matches!(primitive_name.as_str(), "mskip" | "mkern" | "nonscript") {
                    let Some(math_state) = math.as_ref() else {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed inside math mode"),
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last().expect("math frame exists");
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "math command is missing its argument",
                            token.position,
                        ));
                    }
                    let node = match primitive_name.as_str() {
                        "mskip" => rutex_math::MathNode::MathGlue(scan_muglue(
                            &mut input,
                            state,
                            expansions,
                            "mskip",
                            token.position,
                        )?),
                        "mkern" => rutex_math::MathNode::MathKern(scan_mu_dimension(
                            &mut input,
                            state,
                            expansions,
                            "mkern",
                            token.position,
                        )?),
                        "nonscript" => rutex_math::MathNode::NoScript,
                        _ => unreachable!(),
                    };
                    math.as_mut()
                        .expect("math state exists")
                        .frames
                        .last_mut()
                        .expect("math frame exists")
                        .list
                        .nodes
                        .push(node);
                    continue;
                }

                if matches!(
                    primitive_name.as_str(),
                    "hskip" | "hfil" | "hfill" | "hfilneg" | "hss"
                ) && let Some(math_state) = math.as_mut()
                {
                    let frame = math_state.frames.last().expect("math frame exists");
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "math command is missing its argument",
                            token.position,
                        ));
                    }
                    let glue = scan_horizontal_glue(
                        &primitive_name,
                        &mut input,
                        state,
                        expansions,
                        token.position,
                    )?;
                    math_state
                        .frames
                        .last_mut()
                        .expect("math frame exists")
                        .list
                        .nodes
                        .push(rutex_math::MathNode::HorizontalGlue(glue));
                    continue;
                }

                if primitive_name == "mathchoice" {
                    let Some(math_state) = math.as_ref() else {
                        return Err(Error::at(
                            "\\mathchoice is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last().expect("math frame exists");
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "nested unbraced math arguments require braces",
                            token.position,
                        ));
                    }
                    let fields = [
                        read_math_field(&mut input, token.position)?,
                        read_math_field(&mut input, token.position)?,
                        read_math_field(&mut input, token.position)?,
                        read_math_field(&mut input, token.position)?,
                    ];
                    let [display, text, script, script_script] = fields;
                    let display =
                        expand_math_field(display, state, expansions, diagnostics, token.position)?;
                    let text =
                        expand_math_field(text, state, expansions, diagnostics, token.position)?;
                    let script =
                        expand_math_field(script, state, expansions, diagnostics, token.position)?;
                    let script_script = expand_math_field(
                        script_script,
                        state,
                        expansions,
                        diagnostics,
                        token.position,
                    )?;
                    math.as_mut()
                        .expect("math state exists")
                        .frames
                        .last_mut()
                        .expect("math frame exists")
                        .list
                        .nodes
                        .push(rutex_math::MathNode::Choice {
                            display: Box::new(display),
                            text: Box::new(text),
                            script: Box::new(script),
                            script_script: Box::new(script_script),
                        });
                    continue;
                }

                if primitive_name == "left" {
                    let Some(math_state) = math.as_ref() else {
                        return Err(Error::at(
                            "\\left is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last().expect("math frame exists");
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "nested unbraced math arguments require braces",
                            token.position,
                        ));
                    }
                    let delimiter =
                        scan_math_delimiter(&mut input, state, expansions, token.position)?;
                    begin_math_fence(math.as_mut().expect("math state exists"), delimiter);
                    continue;
                }

                if primitive_name == "right" {
                    let Some(math_state) = math.as_ref() else {
                        return Err(Error::at(
                            "\\right is only allowed inside math mode",
                            token.position,
                        ));
                    };
                    if !matches!(
                        math_state.frames.last().expect("math frame exists").kind,
                        MathFrameKind::Fence { .. }
                    ) {
                        return Err(Error::at("\\right has no matching \\left", token.position));
                    }
                    let right = scan_math_delimiter(&mut input, state, expansions, token.position)?;
                    close_math_fence(
                        math.as_mut().expect("math state exists"),
                        state,
                        right,
                        token.position,
                    )?;
                    continue;
                }

                if primitive_name == "middle" {
                    let Some(math_state) = math.as_ref() else {
                        return Err(Error::at(
                            "\\middle is only allowed inside \\left...\\right",
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last().expect("math frame exists");
                    if !matches!(frame.kind, MathFrameKind::Fence { .. }) {
                        return Err(Error::at(
                            "\\middle is only allowed directly inside \\left...\\right",
                            token.position,
                        ));
                    }
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "math construct is missing its argument before \\middle",
                            token.position,
                        ));
                    }
                    let delimiter =
                        scan_math_delimiter(&mut input, state, expansions, token.position)?;
                    math.as_mut()
                        .expect("math state exists")
                        .frames
                        .last_mut()
                        .expect("math frame exists")
                        .list
                        .nodes
                        .push(rutex_math::MathNode::Middle(delimiter));
                    continue;
                }

                if primitive_name == "noboundary" {
                    if math.is_none() {
                        return Err(Error::at(
                            "\\noboundary is only allowed inside math mode",
                            token.position,
                        ));
                    }
                    continue;
                }

                if let Some(style) = math_style_from_name(&primitive_name) {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed inside math mode"),
                            token.position,
                        ));
                    };
                    active_math_list_mut(math_state)
                        .nodes
                        .push(rutex_math::MathNode::Style(style));
                    continue;
                }

                if let Some(class) = math_class_from_name(&primitive_name) {
                    let Some(math_state) = math.as_mut() else {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed inside math mode"),
                            token.position,
                        ));
                    };
                    let frame = math_state.frames.last_mut().expect("math frame exists");
                    if frame.pending_class.is_some()
                        || frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                    {
                        return Err(Error::at(
                            "nested unbraced math arguments require braces",
                            token.position,
                        ));
                    }
                    frame.pending_class = Some(class);
                    continue;
                }

                if matches!(
                    primitive_name.as_str(),
                    "overline" | "underline" | "radical"
                ) && let Some(math_state) = math.as_mut()
                {
                    let frame = math_state.frames.last_mut().expect("math frame exists");
                    if frame.pending_wrapper.is_some()
                        || frame.pending_script.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "nested unbraced math arguments require braces",
                            token.position,
                        ));
                    }
                    let wrapper = if primitive_name == "radical" {
                        skip_spaces(&mut input);
                        let value =
                            scan_integer(&mut input, state, expansions, "radical", token.position)?;
                        WrapperKind::Radical(decode_delimiter_code(value, token.position)?)
                    } else if primitive_name == "overline" {
                        WrapperKind::Overline
                    } else {
                        WrapperKind::Underline
                    };
                    frame.pending_wrapper = Some(wrapper);
                    continue;
                }

                if matches!(
                    primitive_name.as_str(),
                    "over"
                        | "atop"
                        | "above"
                        | "overwithdelims"
                        | "atopwithdelims"
                        | "abovewithdelims"
                ) && let Some(math_state) = math.as_mut()
                {
                    let frame = math_state.frames.last_mut().expect("math frame exists");
                    if frame.fraction.is_some() {
                        return Err(Error::at(
                            "duplicate fraction command in the same math list",
                            token.position,
                        ));
                    }
                    if frame.list.is_empty() {
                        return Err(Error::at(
                            "fraction command is missing its numerator",
                            token.position,
                        ));
                    }
                    if frame.pending_script.is_some()
                        || frame.pending_wrapper.is_some()
                        || frame.pending_class.is_some()
                    {
                        return Err(Error::at(
                            "math command is missing its argument before the fraction",
                            token.position,
                        ));
                    }
                    let with_delimiters = primitive_name.ends_with("withdelims");
                    let (left_delimiter, right_delimiter) = if with_delimiters {
                        (
                            scan_math_delimiter(&mut input, state, expansions, token.position)?,
                            scan_math_delimiter(&mut input, state, expansions, token.position)?,
                        )
                    } else {
                        (None, None)
                    };
                    let thickness_sp =
                        if matches!(primitive_name.as_str(), "above" | "abovewithdelims") {
                            skip_spaces(&mut input);
                            Some(
                                scan_dimension(
                                    &mut input,
                                    state,
                                    expansions,
                                    "above",
                                    token.position,
                                )?
                                .raw(),
                            )
                        } else {
                            None
                        };
                    let numerator = std::mem::take(&mut frame.list);
                    frame.fraction = Some(FractionState {
                        numerator,
                        bar: !primitive_name.starts_with("atop"),
                        thickness_sp,
                        left_delimiter,
                        right_delimiter,
                    });
                    continue;
                }

                if math.is_some()
                    && matches!(
                        primitive_name.as_str(),
                        "hbox" | "vbox" | "vtop" | "vcenter"
                    )
                {
                    let kind = match primitive_name.as_str() {
                        "hbox" => BoxKind::Horizontal,
                        "vbox" => BoxKind::Vertical,
                        "vtop" => BoxKind::VerticalTop,
                        "vcenter" => BoxKind::VerticalCenter,
                        _ => unreachable!(),
                    };
                    let size = parse_box_size(
                        &mut input,
                        state,
                        expansions,
                        &primitive_name,
                        token.position,
                    )?;
                    skip_scanned_spaces(&mut input, state, expansions, token.position)?;
                    expand_front(&mut input, state, expansions, token.position)?;
                    let opening = input.pop_front().ok_or_else(|| {
                        Error::at(
                            format!("\\{primitive_name} requires a braced box body"),
                            token.position,
                        )
                    })?;
                    if opening.kind != TokenKind::BeginGroup {
                        return Err(Error::at(
                            format!("\\{primitive_name} requires a braced box body"),
                            opening.position,
                        ));
                    }
                    let outer = math.take().expect("math mode is active");
                    let capture = BoxCapture::empty();
                    group_positions.push((opening.position, false));
                    state.enter_group();
                    reset_space_factor(state);
                    input.enter_group();
                    sink(Event::BeginGroup)?;
                    sink(Event::BeginBox(Box::new(BoxEvent {
                        kind,
                        size,
                        inline: false,
                        position: token.position,
                    })))?;
                    sink(Event::CaptureCurrentBox {
                        capture: capture.clone(),
                        register: None,
                        global: false,
                        append: false,
                        insert: None,
                        detached: true,
                    })?;
                    modes.push(match kind {
                        BoxKind::Horizontal => Mode::RestrictedHorizontal,
                        BoxKind::Vertical | BoxKind::VerticalTop | BoxKind::VerticalCenter => {
                            Mode::InternalVertical
                        }
                    });
                    open_boxes.push(OpenBox {
                        group_depth: group_positions.len(),
                        position: token.position,
                        shipout: false,
                        capture: capture.clone(),
                        setbox: None,
                        leader: None,
                        return_to_math: true,
                        return_adjustment: false,
                    });
                    let hook = if kind.is_horizontal() {
                        TokenParameter::EveryHBox
                    } else {
                        TokenParameter::EveryVBox
                    };
                    insert_token_hook(hook, &mut input, state, expansions, token.position)?;
                    suspended_math.push(SuspendedMath { state: outer, kind });
                    continue;
                }

                if math.is_some() && matches!(primitive_name.as_str(), "halign" | "valign") {
                    let mut outer = math.take().expect("math mode is active");
                    let boxed = expand_math_alignment(
                        primitive_name == "halign",
                        &mut input,
                        state,
                        expansions,
                        sink,
                        diagnostics,
                        token.position,
                    )?;
                    outer
                        .frames
                        .last_mut()
                        .expect("root math frame exists")
                        .list
                        .nodes
                        .push(rutex_math::MathNode::Box {
                            boxed,
                            class: rutex_math::AtomClass::Ord,
                            vertical_center: false,
                        });
                    math = Some(outer);
                    continue;
                }

                if math.is_some()
                    && TokenParameter::from_name(&primitive_name).is_none()
                    && !matches!(
                        primitive_name.as_str(),
                        "relax"
                            | "def"
                            | "gdef"
                            | "edef"
                            | "xdef"
                            | "mathchardef"
                            | "mathcode"
                            | "catcode"
                            | "let"
                            | "textfont"
                            | "scriptfont"
                            | "scriptscriptfont"
                            | "muskip"
                            | "muskipdef"
                            | "mathsurround"
                            | "binoppenalty"
                            | "relpenalty"
                            | "afterassignment"
                            | "advance"
                            | "multiply"
                            | "divide"
                            | "dimen"
                            | "skip"
                            | "count"
                            | "toks"
                            | "tabskip"
                            | "countdef"
                            | "dimendef"
                            | "skipdef"
                            | "toksdef"
                            | "wd"
                            | "ht"
                            | "dp"
                            | "begingroup"
                            | "endgroup"
                            | "ignorespaces"
                            | "indent"
                            | "noindent"
                            | "aftergroup"
                            | "message"
                            | "errmessage"
                            | "global"
                            | "long"
                            | "outer"
                            | "protected"
                            | "else"
                            | "or"
                            | "fi"
                    )
                {
                    return Err(Error::at(
                        format!("\\{primitive_name} is not supported inside math mode yet"),
                        token.position,
                    ));
                }

                if let Some(parameter) = TokenParameter::from_name(&primitive_name) {
                    let tokens = scan_token_list(
                        &mut input,
                        state,
                        expansions,
                        &primitive_name,
                        token.position,
                    )?;
                    let output_set =
                        matches!(parameter, TokenParameter::Output) && !tokens.is_empty();
                    write_token_parameter(state, parameter, tokens, global);
                    if matches!(parameter, TokenParameter::Output) {
                        sink(Event::SetOutputRoutine(output_set))?;
                    }
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if primitive_name == "parshape" {
                    assign_parshape(&mut input, state, expansions, global, sink, token.position)?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if let Some(extra) = extra_parameter_from_name(&primitive_name) {
                    assign_extra_parameter_command(
                        extra,
                        &mut input,
                        state,
                        expansions,
                        global,
                        sink,
                        token.position,
                    )?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                if let Some(parameter) = parameter_from_name(&primitive_name) {
                    assign_parameter_command(
                        parameter,
                        token.position,
                        &mut input,
                        state,
                        expansions,
                        global,
                        sink,
                    )?;
                    complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    continue;
                }

                match primitive_name.as_str() {
                    "count" => {
                        assign_count_register(
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "dimen" => {
                        assign_dimen_register(
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "skip" => {
                        assign_skip_register(
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "muskip" => {
                        assign_muskip_register(
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "toks" => {
                        assign_toks_register(
                            &mut input,
                            state,
                            expansions,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "countdef" | "dimendef" | "skipdef" | "muskipdef" | "toksdef" => {
                        let kind = match primitive_name.as_str() {
                            "countdef" => RegisterKind::Count,
                            "dimendef" => RegisterKind::Dimen,
                            "skipdef" => RegisterKind::Skip,
                            "muskipdef" => RegisterKind::Muskip,
                            "toksdef" => RegisterKind::Toks,
                            _ => unreachable!(),
                        };
                        define_register(
                            &mut input,
                            state,
                            expansions,
                            kind,
                            global,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "advance" | "multiply" | "divide" => {
                        let operation = match primitive_name.as_str() {
                            "advance" => ArithmeticOp::Advance,
                            "multiply" => ArithmeticOp::Multiply,
                            "divide" => ArithmeticOp::Divide,
                            _ => unreachable!(),
                        };
                        apply_arithmetic(
                            operation,
                            &mut input,
                            state,
                            expansions,
                            &mut math,
                            global,
                            sink,
                            token.position,
                        )?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "afterassignment" => {
                        let next = input.pop_front().ok_or_else(|| {
                            Error::at(
                                "\\afterassignment requires a following token",
                                token.position,
                            )
                        })?;
                        after_assignment = Some(next);
                    }
                    "aftergroup" => {
                        let next = input.pop_front().ok_or_else(|| {
                            Error::at("\\aftergroup requires a following token", token.position)
                        })?;
                        let Some(frame) = state.groups.last_mut() else {
                            return Err(Error::at(
                                "\\aftergroup requires an open group",
                                token.position,
                            ));
                        };
                        frame.aftergroup.push(next);
                    }
                    "futurelet" => {
                        handle_futurelet(&mut input, state, global, token.position)?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "uppercase" | "lowercase" => {
                        let tokens =
                            read_balanced_tokens(&mut input, token.position, &primitive_name)?;
                        let codes = if primitive_name == "uppercase" {
                            &state.uppercase_codes
                        } else {
                            &state.lowercase_codes
                        };
                        let converted = convert_token_case(tokens, codes);
                        push_tokens_front(&mut input, converted, token.position)?;
                    }
                    "or" => {
                        let Some(branch) = state.condition_stack.last_mut() else {
                            return Err(Error::at(
                                "unexpected \\or without matching \\ifcase",
                                token.position,
                            ));
                        };
                        if !branch.is_case || branch.else_seen {
                            return Err(Error::at(
                                "unexpected \\or in this conditional",
                                token.position,
                            ));
                        }
                        skip_to_fi(&mut input, token.position)?;
                        state.condition_stack.pop();
                    }
                    "else" => {
                        let Some(branch) = state.condition_stack.last_mut() else {
                            return Err(Error::at(
                                "unexpected \\else without matching conditional",
                                token.position,
                            ));
                        };
                        if branch.else_seen {
                            return Err(Error::at(
                                "duplicate \\else in conditional",
                                token.position,
                            ));
                        }
                        branch.else_seen = true;
                        skip_to_fi(&mut input, token.position)?;
                        state.condition_stack.pop();
                    }
                    "fi" => {
                        if state.condition_stack.pop().is_none() {
                            return Err(Error::at(
                                "unexpected \\fi without matching conditional",
                                token.position,
                            ));
                        }
                    }
                    "global" => {
                        skip_spaces(&mut input);
                        let next = input.pop_front().ok_or_else(|| {
                            Error::at(
                                "\\global must be followed by a control word",
                                token.position,
                            )
                        })?;
                        if !matches!(next.kind, TokenKind::ControlWord(_)) {
                            return Err(Error::at(
                                "\\global must be followed by a control word",
                                next.position,
                            ));
                        }
                        input.push_front(next);
                        global_prefix = true;
                    }
                    "long" => {
                        long_prefix = true;
                        if global {
                            global_prefix = true;
                        }
                    }
                    "outer" => {
                        outer_prefix = true;
                        if global {
                            global_prefix = true;
                        }
                    }
                    "protected" => {
                        protected_prefix = true;
                        if global {
                            global_prefix = true;
                        }
                    }
                    "def" | "gdef" | "xdef" | "edef" => {
                        let expanded = matches!(primitive_name.as_str(), "xdef" | "edef");
                        let prefixes = MacroPrefixes {
                            long: std::mem::take(&mut long_prefix),
                            outer: std::mem::take(&mut outer_prefix),
                            protected: std::mem::take(&mut protected_prefix),
                        };
                        let (macro_name, mut definition) = parse_definition(
                            &mut input,
                            token.position,
                            &primitive_name,
                            prefixes,
                        )?;
                        if expanded {
                            definition.body = expand_definition_body(
                                definition.body,
                                state,
                                expansions,
                                modes.top(),
                                token.position,
                            )?;
                        }
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            macro_name,
                            Binding::Macro(definition),
                            global || matches!(primitive_name.as_str(), "gdef" | "xdef"),
                        );
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "font" => {
                        let (font_name, spec) =
                            parse_font_declaration(&mut input, state, expansions, token.position)?;
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            font_name,
                            Binding::Font {
                                spec,
                                position: token.position,
                            },
                            global,
                        );
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "mathchardef" => {
                        let (name, value) =
                            parse_mathchardef(&mut input, state, expansions, token.position)?;
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            name,
                            Binding::MathChar(value),
                            global,
                        );
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "chardef" => {
                        let (name, value) =
                            parse_chardef(&mut input, state, expansions, token.position)?;
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            name,
                            Binding::Character {
                                character: char::from(value),
                                catcode: 12,
                            },
                            global,
                        );
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "sfcode" | "delcode" | "uccode" | "lccode" => {
                        let table = match primitive_name.as_str() {
                            "sfcode" => CharacterCodeTable::SpaceFactor,
                            "delcode" => CharacterCodeTable::Delimiter,
                            "uccode" => CharacterCodeTable::Uppercase,
                            "lccode" => CharacterCodeTable::Lowercase,
                            _ => unreachable!(),
                        };
                        let (index, value) = scan_character_code_assignment(
                            &mut input,
                            state,
                            expansions,
                            table,
                            &primitive_name,
                            token.position,
                        )?;
                        write_character_code(state, table, index, value, global);
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "mathcode" => {
                        let (index, value) = scan_mathcode_assignment(
                            &mut input,
                            state,
                            expansions,
                            token.position,
                        )?;
                        assign_mathcode(state, &mut math, index, value, global);
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "catcode" => {
                        let (index, value) =
                            scan_catcode_assignment(&mut input, state, expansions, token.position)?;
                        input.set_catcode(index, value, global);
                        skip_spaces(&mut input);
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "textfont" | "scriptfont" | "scriptscriptfont" => {
                        let style = match primitive_name.as_str() {
                            "textfont" => MathFontStyle::Text,
                            "scriptfont" => MathFontStyle::Script,
                            "scriptscriptfont" => MathFontStyle::ScriptScript,
                            _ => unreachable!(),
                        };
                        let (family, spec) = parse_math_font_assignment(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        assign_math_font(state, &mut math, style, family, spec, global);
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "let" => {
                        let (target, binding) =
                            parse_let(&mut input, token.position, &state.bindings)?;
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            target,
                            binding,
                            global,
                        );
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "setbox" => {
                        let index = scan_register_index(
                            &mut input,
                            state,
                            expansions,
                            "setbox",
                            token.position,
                        )?;
                        skip_assignment_prefix(&mut input);
                        reset_space_factor(state);
                        expand_front(&mut input, state, expansions, token.position)?;
                        let binding = match input.front() {
                            Some(Token {
                                kind: TokenKind::ControlWord(name),
                                ..
                            }) => effective_binding(name, &state.bindings),
                            _ => Binding::Undefined,
                        };
                        match binding {
                            Binding::Builtin(target)
                                if matches!(target.as_str(), "hbox" | "vbox" | "vtop") =>
                            {
                                let mut probe = input.clone();
                                let mut probe_expansions = 0;
                                let placeholder = parse_box_spec(
                                    &mut probe,
                                    state,
                                    &mut probe_expansions,
                                    token.position,
                                )?;
                                pending_setbox = Some(PendingSetBox {
                                    index,
                                    placeholder,
                                    capture: BoxCapture::empty(),
                                    global,
                                    append: false,
                                    insert: None,
                                    after_assignment: after_assignment.take(),
                                });
                            }
                            Binding::Builtin(target)
                                if matches!(target.as_str(), "box" | "copy") =>
                            {
                                let _ = input.pop_front();
                                let source = scan_register_index(
                                    &mut input,
                                    state,
                                    expansions,
                                    &target,
                                    token.position,
                                )?;
                                let copy = target == "copy";
                                let stored = state.boxes[usize::from(source)].clone();
                                if !copy {
                                    write_box_register(state, source, None, global);
                                }
                                write_box_register(state, index, stored, global);
                                sink(Event::CopyBoxRegister {
                                    target: index,
                                    source,
                                    copy,
                                    global,
                                })?;
                                complete_assignment(
                                    &mut input,
                                    &mut after_assignment,
                                    token.position,
                                )?;
                            }
                            Binding::Builtin(target) if target == "lastbox" => {
                                let _ = input.pop_front();
                                let capture = BoxCapture::empty();
                                sink(Event::TakeLastBox(Box::new(capture.clone())))?;
                                sink(Event::AssignCapturedBox {
                                    index,
                                    capture: capture.clone(),
                                    global,
                                })?;
                                let fallback = match state.last_node().cloned() {
                                    Some(LastNode::Box(boxed)) => {
                                        state.current_nodes_mut().pop();
                                        Some(boxed)
                                    }
                                    _ => None,
                                };
                                let node = capture.node().or(fallback);
                                write_box_register(
                                    state,
                                    index,
                                    node.map(StoredBox::from_node),
                                    global,
                                );
                                complete_assignment(
                                    &mut input,
                                    &mut after_assignment,
                                    token.position,
                                )?;
                            }
                            Binding::Builtin(target) if target == "vsplit" => {
                                let _ = input.pop_front();
                                let source = scan_register_index(
                                    &mut input,
                                    state,
                                    expansions,
                                    "vsplit",
                                    token.position,
                                )?;
                                if !consume_keyword_if_present(
                                    &mut input,
                                    state,
                                    expansions,
                                    "to",
                                    token.position,
                                )? {
                                    return Err(Error::at(
                                        "expected 'to' after the \\vsplit box register",
                                        token.position,
                                    ));
                                }
                                let height = scan_dimension(
                                    &mut input,
                                    state,
                                    expansions,
                                    "vsplit",
                                    token.position,
                                )?;
                                if height < Scaled::ZERO {
                                    return Err(Error::at(
                                        "\\vsplit height must not be negative",
                                        token.position,
                                    ));
                                }
                                let top = BoxCapture::empty();
                                let bottom = BoxCapture::empty();
                                sink(Event::SplitBoxRegister {
                                    source,
                                    target: index,
                                    height,
                                    top: top.clone(),
                                    bottom: bottom.clone(),
                                    global,
                                })?;
                                write_box_register(
                                    state,
                                    index,
                                    top.node().map(StoredBox::from_node),
                                    global,
                                );
                                write_box_register(
                                    state,
                                    source,
                                    bottom.node().map(StoredBox::from_node),
                                    global,
                                );
                                complete_assignment(
                                    &mut input,
                                    &mut after_assignment,
                                    token.position,
                                )?;
                            }
                            _ => {
                                let boxed =
                                    parse_box_spec(&mut input, state, expansions, token.position)?;
                                write_box_register(state, index, Some(boxed), global);
                                complete_assignment(
                                    &mut input,
                                    &mut after_assignment,
                                    token.position,
                                )?;
                            }
                        }
                        reset_space_factor(state);
                    }
                    "wd" | "ht" | "dp" => {
                        let field = match primitive_name.as_str() {
                            "wd" => BoxDimensionField::Width,
                            "ht" => BoxDimensionField::Height,
                            "dp" => BoxDimensionField::Depth,
                            _ => unreachable!(),
                        };
                        let index = scan_register_index(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        skip_assignment_prefix(&mut input);
                        let value = scan_dimension(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        write_box_dimension(state, index, field, value, global);
                        sink(Event::SetBoxDimension {
                            index,
                            field,
                            value,
                            global,
                        })?;
                        complete_assignment(&mut input, &mut after_assignment, token.position)?;
                    }
                    "message" => {
                        let tokens =
                            scan_message(&mut input, state, expansions, "message", token.position)?;
                        diagnostics.message(token.position, render_message(&tokens, state));
                    }
                    "showthe" => {
                        let expansion = expand_the(&mut input, state, expansions, token.position)?;
                        let tokens: Vec<Token> = expansion
                            .tokens
                            .into_iter()
                            .map(|token| token.token)
                            .collect();
                        diagnostics.message(token.position, render_message(&tokens, state));
                    }
                    "errmessage" => {
                        let tokens = scan_message(
                            &mut input,
                            state,
                            expansions,
                            "errmessage",
                            token.position,
                        )?;
                        let message = render_message(&tokens, state);
                        let help = state.token_parameters[TokenParameter::ErrHelp as usize]
                            .as_ref()
                            .filter(|tokens| !tokens.is_empty())
                            .map(|tokens| {
                                detokenize_tokens(tokens, current_escape_character(state))
                            });
                        diagnostics.error(
                            token.position,
                            help.as_ref().map_or_else(
                                || message.clone(),
                                |help| format!("{message}\nhelp: {help}"),
                            ),
                        );
                        let error = Error::at(message, token.position);
                        return Err(match help {
                            Some(help) => error.with_help(help),
                            None => error,
                        });
                    }
                    "patterns" => {
                        let patterns = parse_patterns(&mut input, token.position)?;
                        sink(Event::HyphenationPatterns(Box::new(
                            HyphenationPatternsEvent {
                                language: state.language,
                                patterns,
                            },
                        )))?;
                    }
                    "input" => {
                        if input.source_depth() >= 64 {
                            return Err(Error::at(
                                "\\input nesting limit exceeded",
                                token.position,
                            ));
                        }
                        let name =
                            read_input_filename(&mut input, state, expansions, token.position)?;
                        let path =
                            resolve_input_file(&name, input.current_base_dir(), token.position)?;
                        let source = fs::read_to_string(&path).map_err(|error| {
                            Error::at(
                                format!("cannot read input file {}: {error}", path.display()),
                                token.position,
                            )
                        })?;
                        input.push_source(source, path.parent().map(Path::to_path_buf));
                    }
                    "endinput" => {
                        input.end_current_source();
                    }
                    "openin" => {
                        let stream =
                            scan_integer(&mut input, state, expansions, "openin", token.position)?;
                        let index = usize::try_from(stream)
                            .ok()
                            .filter(|index| *index < 16)
                            .ok_or_else(|| {
                                Error::at(
                                    "\\openin file number must be between 0 and 15",
                                    token.position,
                                )
                            })?;
                        let name = read_io_filename(
                            &mut input,
                            state,
                            expansions,
                            "openin",
                            token.position,
                        )?;
                        let base_dir = input.current_base_dir();
                        state.open_input_stream(
                            index,
                            &name,
                            base_dir,
                            diagnostics,
                            token.position,
                        );
                    }
                    "closein" => {
                        let stream =
                            scan_integer(&mut input, state, expansions, "closein", token.position)?;
                        let index = usize::try_from(stream)
                            .ok()
                            .filter(|index| *index < 16)
                            .ok_or_else(|| {
                                Error::at(
                                    "\\closein file number must be between 0 and 15",
                                    token.position,
                                )
                            })?;
                        state.input_streams[index] = None;
                        state.input_eof[index] = true;
                    }
                    "read" => {
                        let stream =
                            scan_integer(&mut input, state, expansions, "read", token.position)?;
                        let index = usize::try_from(stream)
                            .ok()
                            .filter(|index| *index < 16)
                            .ok_or_else(|| {
                                Error::at(
                                    "\\read file number must be between 0 and 15",
                                    token.position,
                                )
                            })?;
                        let target =
                            read_stream_target(&mut input, state, expansions, token.position)?;
                        let line = if let Some(reader) = state.input_streams[index].as_mut() {
                            let mut line = String::new();
                            let count = reader.read_line(&mut line).map_err(|error| {
                                Error::at(
                                    format!("cannot read input stream {stream}: {error}"),
                                    token.position,
                                )
                            })?;
                            if count == 0 {
                                state.input_eof[index] = true;
                                None
                            } else {
                                while line.ends_with(['\n', '\r']) {
                                    line.pop();
                                }
                                Some(line)
                            }
                        } else {
                            None
                        };
                        let tokens = match line {
                            Some(line) => input.tokenize_line(&line)?,
                            None => input.tokenize_line("")?,
                        };
                        let definition = Macro {
                            leading: Vec::new(),
                            parameters: Vec::new(),
                            body: tokens,
                            long: false,
                            outer: false,
                            protected: false,
                        };
                        bind_control_sequence(
                            &mut state.bindings,
                            &mut state.groups,
                            target,
                            Binding::Macro(definition),
                            global,
                        );
                    }
                    "openout" => {
                        let stream =
                            scan_integer(&mut input, state, expansions, "openout", token.position)?;
                        let index = usize::try_from(stream)
                            .ok()
                            .filter(|index| *index < 16)
                            .ok_or_else(|| {
                                Error::at(
                                    "\\openout file number must be between 0 and 15",
                                    token.position,
                                )
                            })?;
                        let name = read_io_filename(
                            &mut input,
                            state,
                            expansions,
                            "openout",
                            token.position,
                        )?;
                        let path = resolve_io_path(&name, input.current_base_dir())
                            .to_string_lossy()
                            .into_owned();
                        if immediate {
                            state.open_output_stream(index, &path, token.position)?;
                        } else {
                            sink(Event::Whatsit(Box::new(Whatsit::OpenOut {
                                stream: i8::try_from(index).expect("validated stream"),
                                path,
                            })))?;
                        }
                    }
                    "closeout" => {
                        let stream = scan_integer(
                            &mut input,
                            state,
                            expansions,
                            "closeout",
                            token.position,
                        )?;
                        let stream = i8::try_from(stream)
                            .ok()
                            .filter(|stream| (0..=15).contains(stream))
                            .ok_or_else(|| {
                                Error::at(
                                    "\\closeout file number must be between 0 and 15",
                                    token.position,
                                )
                            })?;
                        if immediate {
                            state.close_output_stream(stream, token.position)?;
                        } else {
                            sink(Event::Whatsit(Box::new(Whatsit::CloseOut { stream })))?;
                        }
                    }
                    "write" => {
                        let stream =
                            scan_integer(&mut input, state, expansions, "write", token.position)?;
                        let stream = i8::try_from(stream)
                            .ok()
                            .filter(|stream| *stream == -1 || (0..=17).contains(stream))
                            .ok_or_else(|| {
                                Error::at("\\write stream must be -1, 0 through 17", token.position)
                            })?;
                        let tokens =
                            scan_message(&mut input, state, expansions, "write", token.position)?;
                        let bytes = render_message(&tokens, state).into_bytes();
                        if immediate {
                            state.write_output_stream(
                                stream,
                                &bytes,
                                diagnostics,
                                token.position,
                            )?;
                        } else {
                            sink(Event::Whatsit(Box::new(Whatsit::Write { stream, bytes })))?;
                        }
                    }
                    "special" => {
                        let tokens =
                            scan_message(&mut input, state, expansions, "special", token.position)?;
                        let bytes = render_message(&tokens, state).into_bytes();
                        sink(Event::Whatsit(Box::new(Whatsit::Special(bytes))))?;
                    }
                    "show" => {
                        skip_spaces(&mut input);
                        let shown = input.pop_front().ok_or_else(|| {
                            Error::at("\\show requires a following token", token.position)
                        })?;
                        let escape = current_escape_character(state);
                        let name = stringify_token(&shown, escape);
                        let meaning = meaning_of_token(&shown, &state.bindings, escape);
                        diagnostics.message(token.position, format!("> {name}={meaning}"));
                    }
                    "endcsname" => {
                        return Err(Error::at(
                            "unexpected \\endcsname without matching \\csname",
                            token.position,
                        ));
                    }
                    "eqno" | "leqno" => {
                        return Err(Error::at(
                            format!("\\{primitive_name} is only allowed in top-level display math"),
                            token.position,
                        ));
                    }
                    "bye" | "end" => {
                        ended_by_bye = true;
                        break;
                    }
                    "shipout" => {
                        if shipout_pending {
                            return Err(Error::at("\\shipout is missing its box", token.position));
                        }
                        if let Some(index) = extra_integer_index("deadcycles") {
                            state.extra_integers[index] = 0;
                        }
                        shipout_pending = true;
                    }
                    "box" | "copy" | "unvbox" | "unhbox" | "unvcopy" | "unhcopy" => {
                        let index = scan_register_index(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        let unbox = matches!(
                            primitive_name.as_str(),
                            "unvbox" | "unhbox" | "unvcopy" | "unhcopy"
                        );
                        let horizontal_unbox =
                            matches!(primitive_name.as_str(), "unhbox" | "unhcopy");
                        let stored = state.boxes[usize::from(index)].clone();
                        let Some(stored) = stored else {
                            if shipout_pending {
                                return Err(Error::at(
                                    "\\shipout cannot ship a void box register",
                                    token.position,
                                ));
                            }
                            if pending_leader.is_some() {
                                return Err(Error::at(
                                    "leaders cannot use a void box register",
                                    token.position,
                                ));
                            }
                            continue;
                        };
                        if unbox && shipout_pending {
                            return Err(Error::at(
                                "\\shipout requires a box, not an unboxing command",
                                token.position,
                            ));
                        }
                        let copy = primitive_name.ends_with("copy") || primitive_name == "copy";
                        if !copy {
                            write_box_register(state, index, None, global);
                        }
                        let node = stored.to_node();
                        if unbox {
                            if node.kind.is_horizontal() != horizontal_unbox {
                                return Err(Error::at(
                                    format!(
                                        "\\{primitive_name} cannot unbox a {} box",
                                        if node.kind.is_horizontal() {
                                            "horizontal"
                                        } else {
                                            "vertical"
                                        }
                                    ),
                                    token.position,
                                ));
                            }
                            if let Some((x_offset, shift)) = pending_motion.take() {
                                sink(Event::SetNextBoxMotion { x_offset, shift })?;
                            }
                            sink(Event::UseBoxRegister {
                                index,
                                clear: !copy,
                                unbox: true,
                                global,
                                inline: horizontal_unbox,
                            })?;
                            state.replace_current_nodes_from_box(&node);
                        } else {
                            let shipout = std::mem::take(&mut shipout_pending);
                            if shipout {
                                sink(Event::BeginShipout)?;
                            }
                            if let Some((x_offset, shift)) = pending_motion.take() {
                                sink(Event::SetNextBoxMotion { x_offset, shift })?;
                            }
                            sink(Event::UseBoxRegister {
                                index,
                                clear: !copy,
                                unbox: false,
                                global,
                                inline: modes.top().is_horizontal(),
                            })?;
                            state.push_node(LastNode::Box(node.clone()));
                            if shipout {
                                sink(Event::EndShipout)?;
                            }
                            if let Some(_kind) = pending_leader.take() {
                                let glue = scan_leader_glue(
                                    &mut input,
                                    state,
                                    expansions,
                                    token.position,
                                )?;
                                sink(Event::EndLeader(Box::new(glue)))?;
                                state.push_node(LastNode::Glue(glue));
                            }
                        }
                    }
                    "begingroup" => {
                        group_positions.push((token.position, true));
                        state.enter_group();
                        input.enter_group();
                        sink(Event::BeginGroup)?;
                    }
                    "endgroup" => {
                        let outside_math = math
                            .as_ref()
                            .is_none_or(|math| group_positions.len() > math.group_depth);
                        if !outside_math || !matches!(group_positions.last(), Some((_, true))) {
                            return Err(Error::at(
                                "unexpected \\endgroup without matching \\begingroup",
                                token.position,
                            ));
                        }
                        group_positions.pop();
                        let aftergroup = state.leave_group();
                        input.leave_group();
                        sink(Event::EndGroup)?;
                        push_tokens_front(&mut input, aftergroup, token.position)?;
                    }
                    "ignorespaces" => ignoring_spaces = true,
                    "indent" | "noindent" => {
                        let indent = primitive_name == "indent";
                        let starts = modes.top().is_vertical();
                        if starts {
                            start_paragraph(&mut modes, state);
                        }
                        if indent {
                            if let Some(math) = math.as_mut() {
                                push_math_node(
                                    math,
                                    rutex_math::MathNode::Box {
                                        boxed: indentation_box(state.settings.par_indent),
                                        class: rutex_math::AtomClass::Ord,
                                        vertical_center: false,
                                    },
                                    token.position,
                                )?;
                            } else {
                                append_indent(state, sink)?;
                                reset_space_factor(state);
                            }
                        }
                        if starts {
                            insert_token_hook(
                                TokenParameter::EveryPar,
                                &mut input,
                                state,
                                expansions,
                                token.position,
                            )?;
                        }
                    }
                    "par" => {
                        finish_horizontal_mode(&mut modes, state, sink)?;
                    }
                    "setlanguage" => {
                        let value = scan_integer(
                            &mut input,
                            state,
                            expansions,
                            "setlanguage",
                            token.position,
                        )?;
                        set_integer_parameter(
                            state,
                            Parameter::Language,
                            value,
                            global,
                            sink,
                            token.position,
                        )?;
                    }
                    "halign" | "valign" => {
                        let horizontal = primitive_name == "halign";
                        let size = parse_box_size(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        skip_scanned_spaces(&mut input, state, expansions, token.position)?;
                        expand_front(&mut input, state, expansions, token.position)?;
                        let opening = input.pop_front().ok_or_else(|| {
                            Error::at(
                                format!("\\{primitive_name} requires an alignment preamble"),
                                token.position,
                            )
                        })?;
                        if opening.kind != TokenKind::BeginGroup {
                            return Err(Error::at(
                                format!("\\{primitive_name} requires a braced preamble"),
                                opening.position,
                            ));
                        }
                        group_positions.push((opening.position, false));
                        state.enter_group();
                        input.enter_group();
                        sink(Event::BeginGroup)?;
                        let trailing_group_brace = expand_alignment_body(
                            horizontal,
                            size,
                            &mut input,
                            state,
                            expansions,
                            sink,
                            diagnostics,
                            token.position,
                        )?;
                        if let Some(closing) = trailing_group_brace {
                            input.push_front(closing);
                        }
                    }
                    "cr" | "crcr" | "omit" | "span" | "noalign" => {
                        return Err(Error::at(
                            format!("misplaced \\{primitive_name}"),
                            token.position,
                        ));
                    }
                    "hbox" | "vbox" | "vtop" => {
                        let kind = match primitive_name.as_str() {
                            "hbox" => BoxKind::Horizontal,
                            "vbox" => BoxKind::Vertical,
                            "vtop" => BoxKind::VerticalTop,
                            _ => unreachable!(),
                        };
                        let size = parse_box_size(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        skip_scanned_spaces(&mut input, state, expansions, token.position)?;
                        expand_front(&mut input, state, expansions, token.position)?;
                        let opening = input.pop_front().ok_or_else(|| {
                            Error::at(
                                format!("\\{primitive_name} requires a braced box body"),
                                token.position,
                            )
                        })?;
                        if opening.kind != TokenKind::BeginGroup {
                            return Err(Error::at(
                                format!("\\{primitive_name} requires a braced box body"),
                                opening.position,
                            ));
                        }
                        let inline = modes.top().is_horizontal();
                        let shipout = std::mem::take(&mut shipout_pending);
                        if shipout {
                            sink(Event::BeginShipout)?;
                        }
                        if let Some((x_offset, shift)) = pending_motion.take() {
                            sink(Event::SetNextBoxMotion { x_offset, shift })?;
                        }
                        let setbox = pending_setbox.take();
                        let capture = setbox
                            .as_ref()
                            .map_or_else(BoxCapture::empty, |pending| pending.capture.clone());
                        let leader = pending_leader.take();
                        let register = setbox.as_ref().map(|pending| pending.index);
                        let register_global = setbox.as_ref().is_some_and(|pending| pending.global);
                        let register_append = setbox.as_ref().is_some_and(|pending| pending.append);
                        let register_insert =
                            setbox.as_ref().and_then(|pending| pending.insert.clone());
                        group_positions.push((opening.position, false));
                        state.enter_group();
                        state.begin_node_list();
                        reset_space_factor(state);
                        input.enter_group();
                        sink(Event::BeginGroup)?;
                        sink(Event::BeginBox(Box::new(BoxEvent {
                            kind,
                            size,
                            inline,
                            position: token.position,
                        })))?;
                        sink(Event::CaptureCurrentBox {
                            capture: capture.clone(),
                            register,
                            global: register_global,
                            append: register_append,
                            insert: register_insert,
                            detached: false,
                        })?;
                        modes.push(match kind {
                            BoxKind::Horizontal => Mode::RestrictedHorizontal,
                            BoxKind::Vertical | BoxKind::VerticalTop | BoxKind::VerticalCenter => {
                                Mode::InternalVertical
                            }
                        });
                        open_boxes.push(OpenBox {
                            group_depth: group_positions.len(),
                            position: token.position,
                            shipout,
                            capture,
                            setbox,
                            leader,
                            return_to_math: false,
                            return_adjustment: false,
                        });
                        let hook = if kind.is_horizontal() {
                            TokenParameter::EveryHBox
                        } else {
                            TokenParameter::EveryVBox
                        };
                        insert_token_hook(hook, &mut input, state, expansions, token.position)?;
                    }
                    "vrule" | "hrule" => {
                        let (mut width, height, depth) = parse_rule_spec(
                            &mut input,
                            state,
                            expansions,
                            primitive_name == "hrule",
                            token.position,
                        )?;
                        if pending_leader.is_some() && primitive_name == "hrule" {
                            width = Scaled::ZERO;
                        }
                        let vertical = modes.top().is_vertical() && primitive_name == "hrule";
                        let event = RuleEvent {
                            width,
                            height,
                            depth,
                            position: token.position,
                        };
                        if vertical {
                            sink(Event::VerticalRule(Box::new(event)))?;
                        } else {
                            sink(Event::Rule(Box::new(event)))?;
                        }
                        if pending_leader.take().is_some() {
                            let glue =
                                scan_leader_glue(&mut input, state, expansions, token.position)?;
                            sink(Event::EndLeader(Box::new(glue)))?;
                            state.push_node(LastNode::Glue(glue));
                        } else {
                            state.push_node(LastNode::Rule);
                        }
                    }
                    "kern" => {
                        let value =
                            scan_dimension(&mut input, state, expansions, "kern", token.position)?;
                        let axis = if modes.top().is_vertical() {
                            KernAxis::Vertical
                        } else {
                            KernAxis::Horizontal
                        };
                        state.push_node(LastNode::Kern(value));
                        sink(Event::Kern { value, axis })?;
                    }
                    "char" => {
                        let value =
                            scan_integer(&mut input, state, expansions, "char", token.position)?;
                        let code = u8::try_from(value).map_err(|_| {
                            Error::at("char code must be between 0 and 255", token.position)
                        })?;
                        let character = char::from(code);
                        if let Some(math_state) = math.as_mut() {
                            push_math_character(
                                math_state,
                                &state.mathcodes,
                                character,
                                token.position,
                            )?;
                        } else {
                            note_character_space_factor(state, character);
                            state.push_node(LastNode::Glyph);
                            sink(Event::Character(character))?;
                        }
                    }
                    "accent" => {
                        if math.is_some() {
                            return Err(Error::at(
                                "\\accent is only available in text mode",
                                token.position,
                            ));
                        }
                        let accent =
                            scan_integer(&mut input, state, expansions, "accent", token.position)?;
                        let accent = u8::try_from(accent).map_err(|_| {
                            Error::at("accent code must be between 0 and 255", token.position)
                        })?;
                        skip_scanned_spaces(&mut input, state, expansions, token.position)?;
                        expand_front(&mut input, state, expansions, token.position)?;
                        let base = input.pop_front().ok_or_else(|| {
                            Error::at("\\accent requires a following character", token.position)
                        })?;
                        let character = match base.kind {
                            TokenKind::Character(character) => u8::try_from(character as u32).ok(),
                            TokenKind::ControlSymbol(symbol) => u8::try_from(symbol as u32).ok(),
                            _ => None,
                        }
                        .ok_or_else(|| {
                            Error::at(
                                "\\accent requires an 8-bit character after its accent code",
                                base.position,
                            )
                        })?;
                        note_character_space_factor(state, char::from(character));
                        state.push_node(LastNode::Glyph);
                        sink(Event::Accent {
                            accent,
                            character,
                            position: token.position,
                        })?;
                    }
                    "mark" => {
                        let tokens =
                            scan_token_list(&mut input, state, expansions, "mark", token.position)?;
                        state.push_node(LastNode::Other(4));
                        sink(Event::Mark { class: 0, tokens })?;
                    }
                    "insert" => {
                        let index = scan_register_index(
                            &mut input,
                            state,
                            expansions,
                            "insert",
                            token.position,
                        )?;
                        pending_setbox = Some(PendingSetBox {
                            index,
                            placeholder: StoredBox {
                                kind: BoxKind::Vertical,
                                width: Scaled::ZERO,
                                height: Scaled::ZERO,
                                depth: Scaled::ZERO,
                                nodes: NodeList::new(),
                            },
                            capture: BoxCapture::empty(),
                            global: false,
                            append: false,
                            insert: Some(Box::new(InsertSpec {
                                class: index,
                                count: state.counts[usize::from(index)],
                                height: state.dimens[usize::from(index)],
                                skip: state.skips[usize::from(index)],
                                baseline_skip: state.baseline_skip_glue,
                                floating_penalty: extra_integer_index("floatingpenalty")
                                    .map_or(0, |slot| state.extra_integers[slot]),
                                holding_inserts: extra_integer_index("holdinginserts")
                                    .is_some_and(|slot| state.extra_integers[slot] != 0),
                            })),
                            after_assignment: None,
                        });
                        input.push_front(Token {
                            kind: TokenKind::ControlWord("vbox".to_owned()),
                            position: token.position,
                            catcode: 0,
                            protected: false,
                        });
                    }
                    "topmark" | "firstmark" | "botmark" | "splitfirstmark" | "splitbotmark" => {
                        if let Some(tokens) = state.query_tokens(&primitive_name, token.position)? {
                            push_tokens_front(&mut input, tokens, token.position)?;
                        }
                    }
                    "vadjust" => {
                        skip_scanned_spaces(&mut input, state, expansions, token.position)?;
                        expand_front(&mut input, state, expansions, token.position)?;
                        let opening = input.pop_front().ok_or_else(|| {
                            Error::at(
                                "\\vadjust requires a braced adjustment list",
                                token.position,
                            )
                        })?;
                        if opening.kind != TokenKind::BeginGroup {
                            return Err(Error::at(
                                "\\vadjust requires a braced adjustment list",
                                opening.position,
                            ));
                        }
                        let capture = BoxCapture::empty();
                        group_positions.push((opening.position, false));
                        state.enter_group();
                        reset_space_factor(state);
                        input.enter_group();
                        sink(Event::BeginGroup)?;
                        sink(Event::BeginBox(Box::new(BoxEvent {
                            kind: BoxKind::Vertical,
                            size: None,
                            inline: false,
                            position: token.position,
                        })))?;
                        sink(Event::CaptureCurrentBox {
                            capture: capture.clone(),
                            register: None,
                            global: false,
                            append: false,
                            insert: None,
                            detached: true,
                        })?;
                        modes.push(Mode::InternalVertical);
                        open_boxes.push(OpenBox {
                            group_depth: group_positions.len(),
                            position: token.position,
                            shipout: false,
                            capture,
                            setbox: None,
                            leader: None,
                            return_to_math: false,
                            return_adjustment: true,
                        });
                    }
                    "raise" | "lower" | "moveleft" | "moveright" => {
                        let amount = scan_dimension(
                            &mut input,
                            state,
                            expansions,
                            &primitive_name,
                            token.position,
                        )?;
                        let (x_offset, shift) = match primitive_name.as_str() {
                            "raise" => (Scaled::ZERO, amount),
                            "lower" => (Scaled::ZERO, -amount),
                            "moveleft" => {
                                if modes.top().is_horizontal() {
                                    return Err(Error::at(
                                        "\\moveleft is only allowed in vertical mode",
                                        token.position,
                                    ));
                                }
                                (-amount, Scaled::ZERO)
                            }
                            "moveright" => {
                                if modes.top().is_horizontal() {
                                    return Err(Error::at(
                                        "\\moveright is only allowed in vertical mode",
                                        token.position,
                                    ));
                                }
                                (amount, Scaled::ZERO)
                            }
                            _ => unreachable!(),
                        };
                        pending_motion = Some((x_offset, shift));
                    }
                    "leaders" | "cleaders" | "xleaders" => {
                        let kind = match primitive_name.as_str() {
                            "leaders" => LeaderKind::Leaders,
                            "cleaders" => LeaderKind::Cleaders,
                            "xleaders" => LeaderKind::Xleaders,
                            _ => unreachable!(),
                        };
                        sink(Event::BeginLeader(kind))?;
                        pending_leader = Some(kind);
                    }
                    "unskip" | "unkern" | "unpenalty" => {
                        let remove = match (&primitive_name[2..], state.last_node()) {
                            ("skip", Some(LastNode::Glue(_))) => Some((RemovedNodeKind::Glue, 9)),
                            ("kern", Some(LastNode::Kern(_))) => Some((RemovedNodeKind::Kern, 10)),
                            ("penalty", Some(LastNode::Penalty(_))) => {
                                Some((RemovedNodeKind::Penalty, 11))
                            }
                            _ => None,
                        };
                        if let Some((kind, _)) = remove {
                            state.current_nodes_mut().pop();
                            sink(Event::RemoveLastNode(kind))?;
                        }
                    }
                    "lastbox" => {
                        return Err(Error::at(
                            "\\lastbox can only be used as the source of \\setbox",
                            token.position,
                        ));
                    }
                    "vsplit" => {
                        return Err(Error::at(
                            "\\vsplit can only be used as the source of \\setbox",
                            token.position,
                        ));
                    }
                    "hskip" | "hfil" | "hfill" | "hfilneg" | "hss" => {
                        let glue = scan_horizontal_glue(
                            &primitive_name,
                            &mut input,
                            state,
                            expansions,
                            token.position,
                        )?;
                        sink(Event::Glue(Box::new(GlueEvent {
                            glue,
                            vertical: false,
                        })))?;
                        state.push_node(LastNode::Glue(glue));
                    }
                    "vskip" | "vfil" | "vfill" | "vfilneg" | "vss" => {
                        let glue = scan_vertical_glue(
                            &primitive_name,
                            &mut input,
                            state,
                            expansions,
                            token.position,
                        )?;
                        enter_vertical_glue_mode(&mut modes, state, sink, token.position)?;
                        sink(Event::Glue(Box::new(GlueEvent {
                            glue,
                            vertical: true,
                        })))?;
                        state.push_node(LastNode::Glue(glue));
                    }
                    "penalty" => {
                        let value =
                            scan_integer(&mut input, state, expansions, "penalty", token.position)?;
                        let value = i32::try_from(value).map_err(|_| {
                            Error::at(
                                "penalty value is outside the supported range",
                                token.position,
                            )
                        })?;
                        sink(Event::Penalty {
                            value,
                            vertical: modes.top().is_vertical(),
                        })?;
                        state.push_node(LastNode::Penalty(value));
                    }
                    "showlists" => {
                        sink(Event::ShowLists {
                            position: token.position,
                            mode: modes.top(),
                        })?;
                    }
                    "showbox" => {
                        let index = scan_register_index(
                            &mut input,
                            state,
                            expansions,
                            "showbox",
                            token.position,
                        )?;
                        let message = match &state.boxes[usize::from(index)] {
                            Some(boxed) => {
                                format!("box {index}:\n{}", boxed.nodes.describe())
                            }
                            None => format!("box {index} is void"),
                        };
                        diagnostics.message(token.position, message);
                    }
                    "newline" => sink(Event::LineBreak)?,
                    "hyphenation" => {
                        for (word, points) in
                            parse_hyphenation_exceptions(&mut input, token.position)?
                        {
                            sink(Event::HyphenationException(Box::new(
                                HyphenationExceptionEvent {
                                    language: state.language,
                                    word,
                                    points,
                                },
                            )))?;
                        }
                    }
                    "relax" => unreachable!("handled before pending prefixes are consumed"),
                    _ => {
                        return Err(Error::at(
                            format!("undefined {}", undefined_binding_message(&primitive_name)),
                            token.position,
                        ));
                    }
                }
            }
        }
    }

    if let Some(error) = input.take_error() {
        return Err(error);
    }
    if !ended_by_bye && let Some(math_state) = &math {
        return Err(Error::at(
            "math mode is missing a closing $",
            math_state.position,
        ));
    }
    if let Some(open) = open_boxes.last() {
        return Err(Error::at(
            "box body is missing its closing brace",
            open.position,
        ));
    }
    if shipout_pending {
        return Err(Error::at(
            "\\shipout is missing its box",
            Position::default(),
        ));
    }
    if let Some(&(position, _)) = group_positions
        .iter()
        .rev()
        .find(|&&(_, explicit)| explicit)
    {
        return Err(Error::at("missing closing \\endgroup", position));
    }
    if !ended_by_bye && let Some(&(position, _)) = group_positions.last() {
        return Err(Error::at("unclosed grouping brace", position));
    }
    if !ended_by_bye && let Some(branch) = state.condition_stack.last() {
        return Err(Error::at(
            "conditional is missing matching \\fi",
            branch.position,
        ));
    }

    Ok(None)
}

#[derive(Debug, Clone)]
struct AlignmentTemplate {
    prefix: Vec<Token>,
    suffix: Vec<Token>,
}

#[derive(Debug)]
struct CapturedAlignmentCell {
    column: usize,
    span: usize,
    segments: Vec<BoxNode>,
}

fn trim_template_spaces(mut tokens: Vec<Token>) -> Vec<Token> {
    let start = tokens
        .iter()
        .position(|token| token.kind != TokenKind::Space)
        .unwrap_or(tokens.len());
    let end = tokens
        .iter()
        .rposition(|token| token.kind != TokenKind::Space)
        .map_or(start, |index| index + 1);
    tokens.truncate(end);
    tokens.drain(..start);
    tokens
}

fn split_alignment_template(tokens: Vec<Token>, _position: Position) -> Result<AlignmentTemplate> {
    let tokens = trim_template_spaces(tokens);
    let mut marker = None;
    for (index, token) in tokens.iter().enumerate() {
        if matches!(token.kind, TokenKind::Character('#') if token.catcode == 6) {
            if marker.is_some() {
                return Err(Error::at(
                    "alignment template contains more than one '#' parameter",
                    token.position,
                ));
            }
            marker = Some(index);
        }
    }
    match marker {
        Some(index) => {
            let prefix = tokens[..index].to_vec();
            let suffix = tokens[index + 1..].to_vec();
            Ok(AlignmentTemplate { prefix, suffix })
        }
        None => Ok(AlignmentTemplate {
            prefix: tokens,
            suffix: Vec::new(),
        }),
    }
}

fn scan_alignment_preamble(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(Vec<AlignmentTemplate>, Vec<OrderedGlue>)> {
    let tabskip_index = extra_glue_index("tabskip").expect("tabskip parameter exists");
    let mut tabskips = vec![state.extra_glues[tabskip_index]];
    let mut templates = Vec::new();
    let mut current = Vec::new();
    let mut depth = 0_usize;
    let mut expand_next = false;
    loop {
        if input.front().is_none() {
            return Err(Error::at(
                "alignment preamble is missing its terminating \\cr",
                position,
            ));
        }
        if expand_next {
            expand_front(input, state, expansions, position)?;
            expand_next = false;
        }
        let is_tabskip = matches!(input.front(), Some(Token {
            kind: TokenKind::ControlWord(name),
            ..
        }) if matches!(effective_binding(name, &state.bindings), Binding::Builtin(ref target) if target == "tabskip"));
        if is_tabskip {
            input.pop_front();
            skip_assignment_prefix(input);
            let glue = scan_glue(input, state, expansions, "tabskip", position)?;
            write_extra_glue(state, tabskip_index, glue, false);
            continue;
        }
        let is_span = matches!(input.front(), Some(Token {
            kind: TokenKind::ControlWord(name),
            ..
        }) if matches!(effective_binding(name, &state.bindings), Binding::Builtin(ref target) if target == "span"));
        if is_span && depth == 0 {
            input.pop_front();
            expand_next = true;
            continue;
        }
        let token = input.pop_front().expect("alignment preamble token exists");
        match &token.kind {
            TokenKind::BeginGroup => {
                depth += 1;
                current.push(token);
            }
            TokenKind::EndGroup => {
                if depth == 0 {
                    return Err(Error::at(
                        "unexpected closing brace in alignment preamble",
                        token.position,
                    ));
                }
                depth -= 1;
                current.push(token);
            }
            TokenKind::Character('&') if token.catcode == 4 && depth == 0 => {
                templates.push(split_alignment_template(
                    std::mem::take(&mut current),
                    token.position,
                )?);
                tabskips.push(state.extra_glues[tabskip_index]);
            }
            TokenKind::ControlWord(name) if depth == 0 => {
                match effective_binding(name, &state.bindings) {
                    Binding::Builtin(target) if target == "cr" || target == "crcr" => {
                        templates.push(split_alignment_template(current, token.position)?);
                        tabskips.push(state.extra_glues[tabskip_index]);
                        break;
                    }
                    _ => current.push(token),
                }
            }
            _ => current.push(token),
        }
    }
    if depth != 0 {
        return Err(Error::at("unclosed group in alignment preamble", position));
    }
    if templates.is_empty() {
        return Err(Error::at("alignment preamble has no columns", position));
    }
    Ok((templates, tabskips))
}

#[allow(clippy::too_many_arguments)]
fn capture_alignment_box(
    horizontal: bool,
    prefix: Vec<Token>,
    suffix: Option<Vec<Token>>,
    stop_at_boundary: bool,
    isolate_state: bool,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<(BoxNode, Option<AlignmentBoundary>)> {
    if isolate_state {
        state.enter_group();
        input.enter_group();
    }
    sink(Event::BeginGroup)?;
    let captured = capture_alignment_segment_box(
        horizontal,
        prefix,
        suffix,
        stop_at_boundary,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        position,
    );
    let aftergroup = if isolate_state {
        let tokens = state.leave_group();
        input.leave_group();
        tokens
    } else {
        Vec::new()
    };
    sink(Event::EndGroup)?;
    push_tokens_front(input, aftergroup, position)?;
    captured
}

#[allow(clippy::too_many_arguments)]
fn capture_alignment_segment_box(
    horizontal: bool,
    prefix: Vec<Token>,
    suffix: Option<Vec<Token>>,
    stop_at_boundary: bool,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<(BoxNode, Option<AlignmentBoundary>)> {
    let capture = BoxCapture::empty();
    sink(Event::BeginBox(Box::new(BoxEvent {
        kind: if horizontal {
            BoxKind::Horizontal
        } else {
            BoxKind::Vertical
        },
        size: None,
        inline: false,
        position,
    })))?;
    sink(Event::CaptureCurrentBox {
        capture: capture.clone(),
        register: None,
        global: false,
        append: false,
        insert: None,
        detached: true,
    })?;
    push_tokens_front(input, prefix, position)?;
    let initial_mode = if horizontal {
        Mode::RestrictedHorizontal
    } else {
        Mode::InternalVertical
    };
    let boundary = expand_tokens_inner(
        false,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        Some(initial_mode),
        stop_at_boundary,
        suffix,
    )?;
    sink(Event::EndBox)?;
    let node = capture
        .node()
        .ok_or_else(|| Error::at("alignment cell did not materialize a box", position))?;
    Ok((node, boundary))
}

#[allow(clippy::too_many_arguments)]
fn capture_noalign_material(
    horizontal_alignment: bool,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<BoxNode> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let tokens = read_balanced_tokens(input, position, "noalign")?;
    input.push_front(Token {
        kind: TokenKind::ControlWord(ALIGNMENT_HOOK_SENTINEL.to_owned()),
        position,
        catcode: 16,
        protected: false,
    });
    let (node, boundary) = capture_alignment_box(
        !horizontal_alignment,
        tokens,
        None,
        true,
        true,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        position,
    )?;
    if !matches!(boundary, Some(AlignmentBoundary::Stop)) {
        return Err(Error::at(
            "\\noalign material contains an alignment delimiter",
            position,
        ));
    }
    Ok(node)
}

#[allow(clippy::too_many_arguments)]
fn capture_empty_alignment_cell(
    horizontal: bool,
    omit: bool,
    template: &AlignmentTemplate,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<BoxNode> {
    input.push_front(Token {
        kind: TokenKind::ControlWord(ALIGNMENT_HOOK_SENTINEL.to_owned()),
        position,
        catcode: 16,
        protected: false,
    });
    let mut tokens = Vec::new();
    if !omit {
        tokens.extend(template.prefix.iter().cloned());
        tokens.extend(template.suffix.iter().cloned());
    }
    let (node, boundary) = capture_alignment_box(
        horizontal,
        tokens,
        None,
        true,
        true,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        position,
    )?;
    if !matches!(boundary, Some(AlignmentBoundary::Stop)) {
        return Err(Error::at(
            "empty alignment entry did not terminate cleanly",
            position,
        ));
    }
    Ok(node)
}

#[allow(clippy::too_many_arguments)]
fn parse_alignment_cell(
    horizontal: bool,
    initial_column: usize,
    templates: &[AlignmentTemplate],
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<(CapturedAlignmentCell, AlignmentBoundary)> {
    state.enter_group();
    input.enter_group();
    sink(Event::BeginGroup)?;
    let result = parse_alignment_cell_segments(
        horizontal,
        initial_column,
        templates,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        position,
    );
    let aftergroup = state.leave_group();
    input.leave_group();
    sink(Event::EndGroup)?;
    if result.is_ok() {
        push_tokens_front(input, aftergroup, position)?;
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn parse_alignment_cell_segments(
    horizontal: bool,
    initial_column: usize,
    templates: &[AlignmentTemplate],
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<(CapturedAlignmentCell, AlignmentBoundary)> {
    let mut segments = Vec::new();
    let mut extra_spans = 0_usize;
    loop {
        let column = initial_column + extra_spans;
        let Some(template) = templates.get(column) else {
            return Err(Error::at(
                "extra alignment tab in row",
                input.front().map_or(position, |token| token.position),
            ));
        };
        let mut omit = false;
        loop {
            expand_front(input, state, expansions, position)?;
            match input.front() {
                Some(token) if token.kind == TokenKind::Space => {
                    input.pop_front();
                }
                Some(Token {
                    kind: TokenKind::ControlWord(name),
                    ..
                }) if matches!(effective_binding(name, &state.bindings), Binding::Builtin(ref target) if target == "omit") =>
                {
                    input.pop_front();
                    omit = true;
                }
                _ => break,
            }
        }
        let (prefix, suffix) = if omit {
            (Vec::new(), Vec::new())
        } else {
            (template.prefix.clone(), template.suffix.clone())
        };
        let (node, boundary) = capture_alignment_segment_box(
            horizontal,
            prefix,
            Some(suffix),
            true,
            input,
            state,
            expansions,
            sink,
            diagnostics,
            position,
        )?;
        segments.push(node);
        let Some(boundary) = boundary else {
            return Err(Error::at(
                "alignment cell is missing \\cr or closing brace",
                position,
            ));
        };
        match boundary {
            AlignmentBoundary::Span { .. } => {
                extra_spans += 1;
                if initial_column + extra_spans >= templates.len() {
                    return Err(Error::at("\\span exceeds the alignment preamble", position));
                }
            }
            other => {
                return Ok((
                    CapturedAlignmentCell {
                        column: initial_column,
                        span: extra_spans + 1,
                        segments,
                    },
                    other,
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_alignment_everycr(
    horizontal: bool,
    entries: &mut Vec<AlignmentEntry>,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<()> {
    let tokens = state.token_parameters[TokenParameter::EveryCr as usize]
        .clone()
        .unwrap_or_default();
    if tokens.is_empty() {
        return Ok(());
    }
    input.push_front(Token {
        kind: TokenKind::ControlWord(ALIGNMENT_HOOK_SENTINEL.to_owned()),
        position,
        catcode: 16,
        protected: false,
    });
    push_tokens_front(input, tokens, position)?;
    loop {
        let (_, boundary) = capture_alignment_box(
            !horizontal,
            Vec::new(),
            None,
            true,
            false,
            input,
            state,
            expansions,
            sink,
            diagnostics,
            position,
        )?;
        match boundary {
            Some(AlignmentBoundary::Stop) => return Ok(()),
            Some(AlignmentBoundary::NoAlign(noalign_position)) => {
                let material = capture_noalign_material(
                    horizontal,
                    input,
                    state,
                    expansions,
                    sink,
                    diagnostics,
                    noalign_position,
                )?;
                entries.push(AlignmentEntry::NoAlign(material));
            }
            Some(_) => {
                return Err(Error::at(
                    "unexpected alignment delimiter in \\everycr",
                    position,
                ));
            }
            None => {
                return Err(Error::at("\\everycr tokens ended unexpectedly", position));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_alignment_body(
    horizontal: bool,
    size: Option<BoxSize>,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<Option<Token>> {
    let (templates, tabskips) = scan_alignment_preamble(input, state, expansions, position)?;
    let mut entries = Vec::new();
    let mut trailing_group_brace = None;
    let mut finished = false;
    while !finished {
        // Leading `\noalign`, spaces, and empty rows before the next row.
        loop {
            expand_front(input, state, expansions, position)?;
            let Some(front) = input.front() else {
                finished = true;
                break;
            };
            if front.kind == TokenKind::Space {
                input.pop_front();
                continue;
            }
            let binding = match &front.kind {
                TokenKind::ControlWord(name) => effective_binding(name, &state.bindings),
                TokenKind::EndGroup => {
                    trailing_group_brace = input.pop_front();
                    finished = true;
                    break;
                }
                _ => Binding::Undefined,
            };
            match binding {
                Binding::Builtin(target) if target == "noalign" => {
                    let noalign_position = input.pop_front().expect("front was checked").position;
                    let material = capture_noalign_material(
                        horizontal,
                        input,
                        state,
                        expansions,
                        sink,
                        diagnostics,
                        noalign_position,
                    )?;
                    entries.push(AlignmentEntry::NoAlign(material));
                }
                Binding::Builtin(target) if target == "cr" || target == "crcr" => {
                    let token = input.pop_front().expect("front was checked");
                    run_alignment_everycr(
                        horizontal,
                        &mut entries,
                        input,
                        state,
                        expansions,
                        sink,
                        diagnostics,
                        token.position,
                    )?;
                    if matches!(target.as_str(), "crcr") {
                        finished = true;
                        break;
                    }
                }
                _ => break,
            }
        }
        if finished {
            break;
        }
        let mut cells = Vec::new();
        let mut column = 0_usize;
        loop {
            if column >= templates.len() {
                return Err(Error::at(
                    "extra alignment tab in row",
                    input.front().map_or(position, |token| token.position),
                ));
            }
            let (cell, boundary) = parse_alignment_cell(
                horizontal,
                column,
                &templates,
                input,
                state,
                expansions,
                sink,
                diagnostics,
                position,
            )?;
            column += cell.span;
            cells.push(AlignmentCell {
                column: cell.column,
                span: cell.span,
                segments: cell.segments,
            });
            match boundary {
                AlignmentBoundary::Tab(_) => {
                    if column >= templates.len() {
                        return Err(Error::at("extra alignment tab in row", position));
                    }
                }
                AlignmentBoundary::Row {
                    position: row_position,
                    final_row,
                } => {
                    while column < templates.len() {
                        let node = capture_empty_alignment_cell(
                            horizontal,
                            false,
                            &templates[column],
                            input,
                            state,
                            expansions,
                            sink,
                            diagnostics,
                            row_position,
                        )?;
                        cells.push(AlignmentCell {
                            column,
                            span: 1,
                            segments: vec![node],
                        });
                        column += 1;
                    }
                    entries.push(AlignmentEntry::Row { cells });
                    run_alignment_everycr(
                        horizontal,
                        &mut entries,
                        input,
                        state,
                        expansions,
                        sink,
                        diagnostics,
                        row_position,
                    )?;
                    if final_row {
                        finished = true;
                    }
                    break;
                }
                AlignmentBoundary::Close(closing) => {
                    while column < templates.len() {
                        let node = capture_empty_alignment_cell(
                            horizontal,
                            false,
                            &templates[column],
                            input,
                            state,
                            expansions,
                            sink,
                            diagnostics,
                            closing.position,
                        )?;
                        cells.push(AlignmentCell {
                            column,
                            span: 1,
                            segments: vec![node],
                        });
                        column += 1;
                    }
                    entries.push(AlignmentEntry::Row { cells });
                    run_alignment_everycr(
                        horizontal,
                        &mut entries,
                        input,
                        state,
                        expansions,
                        sink,
                        diagnostics,
                        closing.position,
                    )?;
                    trailing_group_brace = Some(closing);
                    finished = true;
                    break;
                }
                AlignmentBoundary::NoAlign(noalign_position) => {
                    return Err(Error::at(
                        "\\noalign is only allowed between alignment rows",
                        noalign_position,
                    ));
                }
                AlignmentBoundary::Span { .. } | AlignmentBoundary::Stop => {
                    unreachable!("span is handled while parsing one logical cell")
                }
            }
        }
    }
    sink(Event::Alignment(Box::new(AlignmentEvent {
        axis: if horizontal {
            AlignmentAxis::Horizontal
        } else {
            AlignmentAxis::Vertical
        },
        tabskips,
        entries,
        size,
    })))?;
    Ok(trailing_group_brace)
}

#[allow(clippy::too_many_arguments)]
fn expand_math_alignment(
    horizontal: bool,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<BoxNode> {
    let command = if horizontal { "halign" } else { "valign" };
    let size = parse_box_size(input, state, expansions, command, position)?;
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let opening = input.pop_front().ok_or_else(|| {
        Error::at(
            format!("\\{command} requires an alignment preamble"),
            position,
        )
    })?;
    if opening.kind != TokenKind::BeginGroup {
        return Err(Error::at(
            format!("\\{command} requires a braced preamble"),
            opening.position,
        ));
    }

    let capture = BoxCapture::empty();
    state.enter_group();
    input.enter_group();
    sink(Event::BeginGroup)?;
    sink(Event::BeginBox(Box::new(BoxEvent {
        kind: if horizontal {
            BoxKind::Vertical
        } else {
            BoxKind::Horizontal
        },
        size: None,
        inline: false,
        position,
    })))?;
    sink(Event::CaptureCurrentBox {
        capture: capture.clone(),
        register: None,
        global: false,
        append: false,
        insert: None,
        detached: true,
    })?;

    state.enter_group();
    input.enter_group();
    sink(Event::BeginGroup)?;
    let trailing = expand_alignment_body(
        horizontal,
        size,
        input,
        state,
        expansions,
        sink,
        diagnostics,
        position,
    )?;
    if trailing.is_none() {
        let closing = input.pop_front().ok_or_else(|| {
            Error::at(
                format!("\\{command} inside math mode requires a closing brace"),
                position,
            )
        })?;
        if closing.kind != TokenKind::EndGroup {
            return Err(Error::at(
                format!("\\{command} inside math mode requires a closing brace"),
                closing.position,
            ));
        }
    }
    let after_alignment = state.leave_group();
    input.leave_group();
    sink(Event::EndGroup)?;

    sink(Event::EndBox)?;
    let after_box = state.leave_group();
    input.leave_group();
    sink(Event::EndGroup)?;
    let mut trailing = after_alignment;
    trailing.extend(after_box);
    push_tokens_front(input, trailing, position)?;
    capture
        .node()
        .ok_or_else(|| Error::at("math alignment did not materialize a box", position))
}

fn starts_implicit_paragraph(token: &Token, state: &ExpansionState) -> bool {
    fn horizontal_symbol(symbol: char) -> bool {
        matches!(
            symbol,
            '%' | '$' | '&' | '#' | '_' | '{' | '}' | '^' | ' ' | '\t' | '-'
        )
    }
    fn horizontal_primitive(name: &str) -> bool {
        matches!(
            name,
            "unhbox"
                | "unhcopy"
                | "vrule"
                | "vadjust"
                | "raise"
                | "lower"
                | "hskip"
                | "hfil"
                | "hfill"
                | "hfilneg"
                | "hss"
        )
    }
    match &token.kind {
        TokenKind::Character(_) | TokenKind::MathShift => true,
        TokenKind::ControlSymbol(symbol) => horizontal_symbol(*symbol),
        TokenKind::ControlWord(name) => match state.bindings.get(name) {
            Some(Binding::Character { .. }) => true,
            Some(Binding::ControlSymbol(symbol)) => horizontal_symbol(*symbol),
            Some(Binding::Builtin(name)) => horizontal_primitive(name),
            None => horizontal_primitive(name),
            _ => false,
        },
        _ => false,
    }
}

fn start_paragraph(modes: &mut ModeStack, state: &mut ExpansionState) {
    modes.push(Mode::Horizontal);
    reset_space_factor(state);
}

fn indentation_box(width: Scaled) -> BoxNode {
    BoxNode {
        width,
        advance: width,
        ..empty_box_node()
    }
}

fn append_indent(
    state: &mut ExpansionState,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    let width = state.settings.par_indent;
    state.push_node(LastNode::Box(indentation_box(width)));
    sink(Event::Indent(width))
}

fn insert_token_hook(
    parameter: TokenParameter,
    input: &mut TokenInput<'_>,
    state: &ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<()> {
    if let Some(tokens) = &state.token_parameters[parameter as usize]
        && !tokens.is_empty()
    {
        count_expansion(expansions, position)?;
        push_tokens_front(input, tokens.clone(), position)?;
    }
    Ok(())
}

fn finish_horizontal_mode(
    modes: &mut ModeStack,
    state: &mut ExpansionState,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    if modes.top() == Mode::Horizontal {
        sink(Event::Paragraph)?;
        state.settings.looseness = 0;
        state.parshape.clear();
        if let Some(index) = extra_dimen_index("hangindent") {
            state.extra_dimens[index] = Scaled::ZERO;
        }
        if let Some(index) = extra_integer_index("hangafter") {
            state.extra_integers[index] = 1;
        }
        modes.pop();
        reset_space_factor(state);
    }
    Ok(())
}

fn enter_vertical_glue_mode(
    modes: &mut ModeStack,
    state: &mut ExpansionState,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    if modes.top() == Mode::RestrictedHorizontal {
        return Err(Error::at(
            "vertical spacing is not allowed in restricted horizontal mode",
            position,
        ));
    }
    finish_horizontal_mode(modes, state, sink)
}

fn scan_horizontal_glue(
    name: &str,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<OrderedGlue> {
    match name {
        "hskip" => scan_glue(input, state, expansions, name, position),
        "hfil" => Ok(infinite_glue(
            GlueOrder::Fil,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "hfill" => Ok(infinite_glue(
            GlueOrder::Fill,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "hfilneg" => Ok(infinite_glue(
            GlueOrder::Fil,
            -Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "hss" => Ok(OrderedGlue::with_orders(
            Scaled::ZERO,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Fil,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Fil,
        )),
        _ => unreachable!("horizontal fill primitive"),
    }
}

fn scan_vertical_glue(
    name: &str,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<OrderedGlue> {
    match name {
        "vskip" => scan_glue(input, state, expansions, name, position),
        "vfil" => Ok(infinite_glue(
            GlueOrder::Fil,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "vfill" => Ok(infinite_glue(
            GlueOrder::Fill,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "vfilneg" => Ok(infinite_glue(
            GlueOrder::Fil,
            -Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Normal,
        )),
        "vss" => Ok(OrderedGlue::with_orders(
            Scaled::ZERO,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Fil,
            Scaled::from_sp(SP_PER_POINT),
            GlueOrder::Fil,
        )),
        _ => unreachable!("vertical fill primitive"),
    }
}

fn scan_leader_glue(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<OrderedGlue> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    if let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
        && let Binding::Builtin(target) = effective_binding(name, &state.bindings)
    {
        let glue = match target.as_str() {
            "hfil" | "vfil" => Some(infinite_glue(
                GlueOrder::Fil,
                Scaled::from_sp(SP_PER_POINT),
                GlueOrder::Normal,
            )),
            "hfill" | "vfill" => Some(infinite_glue(
                GlueOrder::Fill,
                Scaled::from_sp(SP_PER_POINT),
                GlueOrder::Normal,
            )),
            "hfilneg" | "vfilneg" => Some(infinite_glue(
                GlueOrder::Fil,
                -Scaled::from_sp(SP_PER_POINT),
                GlueOrder::Normal,
            )),
            "hss" | "vss" => Some(OrderedGlue::with_orders(
                Scaled::ZERO,
                Scaled::from_sp(SP_PER_POINT),
                GlueOrder::Fil,
                Scaled::from_sp(SP_PER_POINT),
                GlueOrder::Fil,
            )),
            _ => None,
        };
        if let Some(glue) = glue {
            input.pop_front();
            return Ok(glue);
        }
    }
    scan_glue(input, state, expansions, "leaders", position)
}

fn infinite_glue(
    stretch_order: GlueOrder,
    stretch: Scaled,
    shrink_order: GlueOrder,
) -> OrderedGlue {
    OrderedGlue::with_orders(
        Scaled::ZERO,
        stretch,
        stretch_order,
        Scaled::ZERO,
        shrink_order,
    )
}

fn current_space_factor(state: &ExpansionState) -> i32 {
    state.extra_integers[state.space_factor_slot].clamp(1, 32_767)
}

fn note_event_node(state: &mut ExpansionState, event: &Event) {
    match event {
        Event::Character(_) | Event::Hyphenation => state.push_node(LastNode::Glyph),
        Event::Space | Event::SpaceFactor(_) => {
            state.push_node(LastNode::Glue(OrderedGlue::fixed(Scaled::ZERO)));
        }
        Event::Rule(_) | Event::VerticalRule(_) => state.push_node(LastNode::Rule),
        Event::Kern { value, .. } => state.push_node(LastNode::Kern(*value)),
        Event::Glue(glue) => state.push_node(LastNode::Glue(glue.glue)),
        Event::Penalty { value, .. } => state.push_node(LastNode::Penalty(*value)),
        Event::MaterializedBox(node) => state.push_node(LastNode::Box((**node).clone())),
        _ => {}
    }
}

fn reset_space_factor(state: &mut ExpansionState) {
    state.extra_integers[state.space_factor_slot] = 1000;
}

fn note_character_space_factor(state: &mut ExpansionState, character: char) {
    let code = character as u32;
    if let Ok(code) = usize::try_from(code)
        && let Some(&factor) = state.space_factor_codes.get(code)
    {
        state.extra_integers[state.space_factor_slot] = if factor == 0 {
            1000
        } else {
            i32::try_from(factor).unwrap_or(32_767).clamp(1, 32_767)
        };
    }
}

fn parse_box_size(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<Option<BoxSize>> {
    if consume_keyword_if_present(input, state, expansions, "to", position)? {
        return Ok(Some(BoxSize::To(scan_dimension(
            input, state, expansions, command, position,
        )?)));
    }
    if consume_keyword_if_present(input, state, expansions, "spread", position)? {
        return Ok(Some(BoxSize::Spread(scan_dimension(
            input, state, expansions, command, position,
        )?)));
    }
    Ok(None)
}

fn parse_rule_spec(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    horizontal_rule: bool,
    position: Position,
) -> Result<(Scaled, Scaled, Scaled)> {
    let mut width = if horizontal_rule {
        state.settings.hsize
    } else {
        Scaled::from_sp(26_214)
    };
    let mut height = Scaled::from_sp(26_214);
    let mut depth = Scaled::ZERO;
    loop {
        let field = if consume_keyword_if_present(input, state, expansions, "width", position)? {
            "width"
        } else if consume_keyword_if_present(input, state, expansions, "height", position)? {
            "height"
        } else if consume_keyword_if_present(input, state, expansions, "depth", position)? {
            "depth"
        } else {
            break;
        };
        let value = scan_dimension(input, state, expansions, field, position)?;
        match field {
            "width" => width = value,
            "height" => height = value,
            "depth" => depth = value,
            _ => unreachable!(),
        }
    }
    Ok((width, height, depth))
}

fn push_math_character(
    math: &mut MathState,
    mathcodes: &[u16; 256],
    character: char,
    position: Position,
) -> Result<()> {
    let index = u8::try_from(character as u32)
        .map_err(|_| Error::at("only ASCII math character codes are supported", position))?;
    let value = mathcodes[usize::from(index)];
    if value == 0x8000 {
        return Ok(());
    }
    let (family, pending_class) = {
        let frame = math.frames.last_mut().expect("math frame exists");
        (frame.fam, frame.pending_class.take())
    };
    let mut atom = rutex_math::MathAtom::from_math_code_with_family(value, family)
        .ok_or_else(|| Error::at("invalid mathcode table entry", position))?;
    if let Some(class) = pending_class {
        atom.class = class;
    }
    push_math_atom(math, atom, position)
}

fn push_math_mathchar(math: &mut MathState, value: u16, position: Position) -> Result<()> {
    push_math_mathchar_with_limits(math, value, None, position)
}

fn push_math_accent(math: &mut MathState, value: u16, position: Position) -> Result<()> {
    let frame = math.frames.last_mut().expect("math frame exists");
    if frame.pending_script.is_some()
        || frame.pending_wrapper.is_some()
        || frame.pending_class.is_some()
    {
        return Err(Error::at(
            "math command is missing its argument before the accent",
            position,
        ));
    }
    let accent = rutex_math::MathAtom::from_math_code_with_family(value, frame.fam)
        .ok_or_else(|| Error::at("invalid math accent code", position))?;
    frame.pending_wrapper = Some(WrapperKind::Accent(accent));
    Ok(())
}

fn push_math_mathchar_with_limits(
    math: &mut MathState,
    value: u16,
    default_limits: Option<LimitsMode>,
    position: Position,
) -> Result<()> {
    let (family, pending_class) = {
        let frame = math.frames.last_mut().expect("math frame exists");
        (frame.fam, frame.pending_class.take())
    };
    let mut atom = rutex_math::MathAtom::from_math_code_with_family(value, family)
        .ok_or_else(|| Error::at("mathchar value must be between 0 and 32767", position))?;
    if let Some(class) = pending_class {
        atom.class = class;
    }
    if let Some(limits) = default_limits
        && atom.class == rutex_math::AtomClass::Op
    {
        push_math_node(
            math,
            rutex_math::MathNode::Operator {
                base: Box::new(rutex_math::MathNode::Atom(atom)),
                limits,
                superscript: None,
                subscript: None,
            },
            position,
        )
    } else {
        push_math_atom(math, atom, position)
    }
}

fn push_math_delimiter_atom(
    math: &mut MathState,
    delimiter: rutex_math::Delimiter,
    position: Position,
) -> Result<()> {
    let mut atom = rutex_math::MathAtom {
        class: rutex_math::AtomClass::Ord,
        family: delimiter.small_family,
        code: delimiter.small_code,
    };
    if let Some(class) = math
        .frames
        .last_mut()
        .expect("math frame exists")
        .pending_class
        .take()
    {
        atom.class = class;
    }
    push_math_atom(math, atom, position)
}

fn push_math_atom(
    math: &mut MathState,
    atom: rutex_math::MathAtom,
    position: Position,
) -> Result<()> {
    push_math_node(math, rutex_math::MathNode::Atom(atom), position)
}

fn push_math_node(
    math: &mut MathState,
    node: rutex_math::MathNode,
    position: Position,
) -> Result<()> {
    let frame = math.frames.last_mut().expect("math frame exists");
    if let Some(kind) = frame.pending_script.take() {
        let mut script = rutex_math::MathList::new();
        script.nodes.push(node);
        if !frame.list.attach_script(kind, script) {
            return Err(Error::at("duplicate script on the same atom", position));
        }
    } else if let Some(kind) = frame.pending_wrapper.take() {
        let mut body = rutex_math::MathList::new();
        body.nodes.push(node);
        frame.list.nodes.push(math_wrapper_node(kind, body));
    } else {
        frame.list.nodes.push(node);
    }
    Ok(())
}

fn is_operator_math_node(node: &rutex_math::MathNode) -> bool {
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

fn set_math_limits(math: &mut MathState, mode: LimitsMode, position: Position) -> Result<()> {
    let frame = math.frames.last_mut().expect("math frame exists");
    let Some(node) = frame.list.nodes.pop() else {
        return Err(Error::at(
            "limit control has no preceding math operator",
            position,
        ));
    };
    let replacement = match node {
        rutex_math::MathNode::Operator {
            base,
            superscript,
            subscript,
            ..
        } => rutex_math::MathNode::Operator {
            base,
            limits: mode,
            superscript,
            subscript,
        },
        rutex_math::MathNode::Script {
            base,
            superscript,
            subscript,
        } if is_operator_math_node(&base) => rutex_math::MathNode::Operator {
            base,
            limits: mode,
            superscript,
            subscript,
        },
        node @ (rutex_math::MathNode::Atom(_) | rutex_math::MathNode::Class { .. })
            if is_operator_math_node(&node) =>
        {
            rutex_math::MathNode::Operator {
                base: Box::new(node),
                limits: mode,
                superscript: None,
                subscript: None,
            }
        }
        node => {
            frame.list.nodes.push(node);
            return Err(Error::at(
                "limit controls must follow a math operator",
                position,
            ));
        }
    };
    frame.list.nodes.push(replacement);
    Ok(())
}

fn scan_mathchar(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<u16> {
    let value = scan_integer(input, state, expansions, command, position)?;
    u16::try_from(value)
        .ok()
        .filter(|value| *value <= 0x7fff)
        .ok_or_else(|| Error::at("mathchar value must be between 0 and 32767", position))
}

fn scan_mathcode_assignment(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(u8, u16)> {
    let index = scan_integer(input, state, expansions, "mathcode", position)?;
    let index = u8::try_from(index)
        .ok()
        .ok_or_else(|| Error::at("mathcode character must be between 0 and 255", position))?;
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, "mathcode", position)?;
    let value = u16::try_from(value)
        .ok()
        .filter(|value| *value <= 0x8000)
        .ok_or_else(|| Error::at("mathcode value must be between 0 and 32768", position))?;
    Ok((index, value))
}

fn scan_catcode_assignment(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(u8, u8)> {
    let index = scan_integer(input, state, expansions, "catcode", position)?;
    let index = u8::try_from(index)
        .ok()
        .ok_or_else(|| Error::at("catcode character must be between 0 and 255", position))?;
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, "catcode", position)?;
    let value = u8::try_from(value)
        .ok()
        .filter(|value| *value <= 15)
        .ok_or_else(|| Error::at("catcode value must be between 0 and 15", position))?;
    Ok((index, value))
}

fn parse_math_font_assignment(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<(u8, FontSpec)> {
    let family = scan_integer(input, state, expansions, command, position)?;
    let family = u8::try_from(family)
        .ok()
        .filter(|family| *family <= 15)
        .ok_or_else(|| Error::at("math family index must be between 0 and 15", position))?;
    skip_assignment_prefix(input);
    let spec = parse_math_font_value(input, state, expansions, command, position)?;
    Ok((family, spec))
}

fn parse_math_font_value(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<FontSpec> {
    if let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
        && let Binding::Font { spec, .. } = effective_binding(name, &state.bindings)
    {
        input.pop_front();
        let (at, scale) = parse_optional_font_size(input, state, expansions, position)?;
        let has_at = at.is_some();
        return Ok(FontSpec {
            name: spec.name,
            at: at.or(spec.at),
            scale: if has_at { None } else { scale.or(spec.scale) },
        });
    }
    parse_font_spec_literal(input, state, expansions, command, position)
}

fn parse_mathchardef(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(String, u16)> {
    skip_spaces(input);
    let target = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a control word after \\mathchardef", position))?;
    let Some(name) = control_target_name(&target) else {
        return Err(Error::at(
            "expected a control sequence after \\mathchardef",
            target.position,
        ));
    };
    skip_assignment_prefix(input);
    let value = scan_mathchar(input, state, expansions, "mathchardef", position)?;
    Ok((name, value))
}

fn parse_chardef(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(String, u8)> {
    skip_spaces(input);
    let target = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a control word after \\chardef", position))?;
    let Some(name) = control_target_name(&target) else {
        return Err(Error::at(
            "expected a control sequence after \\chardef",
            target.position,
        ));
    };
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, "chardef", position)?;
    let value = u8::try_from(value)
        .ok()
        .ok_or_else(|| Error::at("chardef value must be between 0 and 255", position))?;
    Ok((name, value))
}

fn scan_character_code_assignment(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    table: CharacterCodeTable,
    command: &str,
    position: Position,
) -> Result<(u8, u32)> {
    let index = scan_integer(input, state, expansions, command, position)?;
    let index = u8::try_from(index).ok().ok_or_else(|| {
        Error::at(
            format!("{command} character must be between 0 and 255"),
            position,
        )
    })?;
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, command, position)?;
    let value = match table {
        CharacterCodeTable::Uppercase | CharacterCodeTable::Lowercase => u32::try_from(value)
            .ok()
            .filter(|value| *value <= 255)
            .ok_or_else(|| {
                Error::at(
                    format!("{command} value must be between 0 and 255"),
                    position,
                )
            })?,
        CharacterCodeTable::SpaceFactor => u32::try_from(value)
            .ok()
            .filter(|value| *value <= 65_535)
            .ok_or_else(|| {
                Error::at(
                    format!("{command} value must be between 0 and 65535"),
                    position,
                )
            })?,
        CharacterCodeTable::Delimiter => {
            if value == -1 {
                u32::MAX
            } else {
                u32::try_from(value)
                    .ok()
                    .filter(|value| *value <= 0x00ff_ffff)
                    .ok_or_else(|| {
                        Error::at("delcode value must be between -1 and 16777215", position)
                    })?
            }
        }
    };
    Ok((index, value))
}

fn assign_extra_parameter_command(
    parameter: ExtraParameter,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    match parameter {
        ExtraParameter::Integer(index) => {
            let command = EXTRA_INTEGER_NAMES[index].0;
            if matches!(command, "badness" | "inputlineno") {
                return Err(Error::at(format!("\\{command} is read-only"), position));
            }
            let value = scan_integer(input, state, expansions, command, position)?;
            let value = i32::try_from(value).map_err(|_| {
                Error::at(
                    format!("value for \\{command} is outside the supported range"),
                    position,
                )
            })?;
            validate_extra_integer(command, value, position)?;
            write_extra_integer(state, index, value, global);
            if command == "endlinechar" {
                input.set_endlinechar(value, global);
            }
            if command == "delimiterfactor" {
                sink(Event::SetDelimiterFactor(value))?;
            }
            if command == "mag" {
                validate_mag(value, position)?;
                sink(Event::SetMag {
                    value: u32::try_from(value).expect("validated magnification fits in u32"),
                    global,
                })?;
            }
            if command == "hangafter" {
                sink(Event::SetHangAfter(value))?;
            }
            if command == "hbadness" {
                sink(Event::SetHBadness(value))?;
            }
            if command == "vbadness" {
                sink(Event::SetVBadness(value))?;
            }
            if command == "defaulthyphenchar" {
                sink(Event::SetDefaultHyphenChar(
                    (value >= 0).then_some(value as u8),
                ))?;
            }
            if command == "defaultskewchar" {
                sink(Event::SetDefaultSkewChar(
                    (value >= 0).then_some(value as u8),
                ))?;
            }
            if command == "binoppenalty" {
                sink(Event::SetBinOpPenalty(value))?;
            }
            if command == "relpenalty" {
                sink(Event::SetRelPenalty(value))?;
            }
        }
        ExtraParameter::Dimen(index) => {
            let command = EXTRA_DIMEN_NAMES[index];
            let value = scan_dimension(input, state, expansions, command, position)?;
            write_extra_dimen(state, index, value, global);
            emit_extra_dimen_event(command, value, sink)?;
        }
        ExtraParameter::Glue(index) => {
            let command = EXTRA_GLUE_NAMES[index];
            let value = scan_glue(input, state, expansions, command, position)?;
            write_extra_glue(state, index, value, global);
            emit_extra_glue_event(command, value, sink)?;
        }
    }
    Ok(())
}

fn validate_extra_integer(command: &str, value: i32, position: Position) -> Result<()> {
    if command == "interactionmode" && !(0..=3).contains(&value) {
        return Err(Error::at(
            "interactionmode must be between 0 and 3",
            position,
        ));
    }
    if matches!(
        command,
        "newlinechar" | "defaulthyphenchar" | "defaultskewchar"
    ) && !(-1..=255).contains(&value)
    {
        return Err(Error::at(
            format!("{command} must be between -1 and 255"),
            position,
        ));
    }
    Ok(())
}

fn assign_parshape(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    let count = scan_integer(input, state, expansions, "parshape", position)?;
    let count = usize::try_from(count)
        .ok()
        .filter(|count| *count <= 10_000)
        .ok_or_else(|| Error::at("parshape must be between 0 and 10000", position))?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let indent = scan_dimension(input, state, expansions, "parshape", position)?;
        let width = scan_dimension(input, state, expansions, "parshape", position)?;
        if width < Scaled::ZERO {
            return Err(Error::at(
                "parshape line width cannot be negative",
                position,
            ));
        }
        entries.push((indent, width));
    }
    if global {
        for frame in &mut state.groups {
            frame.parshape = None;
        }
    }
    state.parshape = entries.clone();
    sink(Event::SetParshape(Box::new(entries)))
}

fn emit_extra_dimen_event(
    name: &str,
    value: Scaled,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    let event = match name {
        "lineskiplimit" => Event::SetLineSkipLimit(value),
        "hangindent" => Event::SetHangIndent(value),
        "scriptspace" => Event::SetScriptSpace(value),
        "boxmaxdepth" => Event::SetBoxMaxDepth(value),
        "splitmaxdepth" => Event::SetSplitMaxDepth(value),
        "maxdepth" => Event::SetMaxDepth(value),
        "hfuzz" => Event::SetHFuzz(value),
        "vfuzz" => Event::SetVFuzz(value),
        "overfullrule" => Event::SetOverfullRule(value),
        "hoffset" => Event::SetHOffset(value),
        "voffset" => Event::SetVOffset(value),
        "prevdepth" => Event::SetPrevdepth(value),
        "nulldelimiterspace" => Event::SetNullDelimiterSpace(value),
        "delimitershortfall" => Event::SetDelimiterShortfall(value),
        _ => return Ok(()),
    };
    sink(event)
}

fn emit_extra_glue_event(
    name: &str,
    value: OrderedGlue,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    let normal =
        value.stretch_order == GlueOrder::Normal && value.shrink_order == GlueOrder::Normal;
    let event = match name {
        "lineskip" => Event::SetLineSkip(Box::new(value)),
        "topskip" if normal => Event::SetTopSkip(value.width),
        "topskip" => Event::SetOrderedTopSkip(Box::new(value)),
        "splittopskip" => Event::SetSplitTopSkip(Box::new(value)),
        "leftskip" => Event::SetLeftSkip(Box::new(value)),
        "rightskip" => Event::SetRightSkip(Box::new(value)),
        "spaceskip" => Event::SetSpaceSkip(Box::new(value)),
        "xspaceskip" => Event::SetXSpaceSkip(Box::new(value)),
        "parfillskip" => Event::SetParFillSkip(Box::new(value)),
        _ => return Ok(()),
    };
    sink(event)
}

fn scan_math_delimiter(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Option<rutex_math::Delimiter>> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    if let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
        && matches!(
            effective_binding(name, &state.bindings),
            Binding::Builtin(target) if target == "delimiter"
        )
    {
        input.pop_front();
        let value = scan_integer(input, state, expansions, "delimiter", position)?;
        return Ok(Some(decode_delimiter_code(value, position)?));
    }
    let token = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a delimiter after \\left or \\right", position))?;
    match &token.kind {
        TokenKind::Character('.') => Ok(None),
        TokenKind::Character(character) => delimiter_for_character(state, *character)
            .map(Some)
            .ok_or_else(|| {
                Error::at(
                    format!("unsupported math delimiter '{character}'"),
                    token.position,
                )
            }),
        TokenKind::ControlSymbol(symbol) => delimiter_for_control_symbol(state, *symbol)
            .map(Some)
            .ok_or_else(|| {
                Error::at(
                    format!("unsupported math delimiter control symbol \\{symbol}"),
                    token.position,
                )
            }),
        TokenKind::ControlWord(name) => match effective_binding(name, &state.bindings) {
            Binding::Character { character, .. } => delimiter_for_character(state, character)
                .map(Some)
                .ok_or_else(|| {
                    Error::at(
                        format!("unsupported math delimiter '{character}'"),
                        token.position,
                    )
                }),
            Binding::ControlSymbol(symbol) => delimiter_for_control_symbol(state, symbol)
                .map(Some)
                .ok_or_else(|| {
                    Error::at(
                        format!("unsupported math delimiter control symbol \\{symbol}"),
                        token.position,
                    )
                }),
            _ => Err(Error::at(
                format!("\\{name} is not a math delimiter"),
                token.position,
            )),
        },
        _ => Err(Error::at(
            "expected a delimiter after \\left or \\right",
            token.position,
        )),
    }
}

fn delimiter_for_control_symbol(
    state: &ExpansionState,
    symbol: char,
) -> Option<rutex_math::Delimiter> {
    match symbol {
        '{' => Some(rutex_math::Delimiter::new(2, 102, 3, 8)),
        '}' => Some(rutex_math::Delimiter::new(2, 103, 3, 9)),
        '|' | '[' | ']' | '/' | '<' | '>' | '\\' => delimiter_for_character(state, symbol),
        _ => None,
    }
}

fn delimiter_for_character(
    state: &ExpansionState,
    character: char,
) -> Option<rutex_math::Delimiter> {
    let index = usize::try_from(u32::from(character)).ok()?;
    let raw = *state.delimiter_codes.get(index)?;
    if raw == 0 || raw == u32::MAX {
        return None;
    }
    Some(rutex_math::Delimiter::new(
        ((raw >> 20) & 0x0f) as u8,
        ((raw >> 12) & 0xff) as u8,
        ((raw >> 8) & 0x0f) as u8,
        (raw & 0xff) as u8,
    ))
}

fn math_style_from_name(name: &str) -> Option<rutex_math::Style> {
    Some(match name {
        "displaystyle" => rutex_math::Style::Display,
        "textstyle" => rutex_math::Style::Text,
        "scriptstyle" => rutex_math::Style::Script,
        "scriptscriptstyle" => rutex_math::Style::ScriptScript,
        _ => return None,
    })
}

fn math_class_from_name(name: &str) -> Option<rutex_math::AtomClass> {
    Some(match name {
        "mathord" => rutex_math::AtomClass::Ord,
        "mathop" => rutex_math::AtomClass::Op,
        "mathbin" => rutex_math::AtomClass::Bin,
        "mathrel" => rutex_math::AtomClass::Rel,
        "mathopen" => rutex_math::AtomClass::Open,
        "mathclose" => rutex_math::AtomClass::Close,
        "mathpunct" => rutex_math::AtomClass::Punct,
        "mathinner" => rutex_math::AtomClass::Inner,
        _ => return None,
    })
}

fn active_math_list_mut(math: &mut MathState) -> &mut rutex_math::MathList {
    &mut math.frames.last_mut().expect("math frame exists").list
}

fn begin_math_frame(math: &mut MathState) {
    let (kind, fam) = {
        let parent = math.frames.last_mut().expect("math frame exists");
        let kind = if let Some(kind) = parent.pending_script.take() {
            MathFrameKind::Script(kind)
        } else if let Some(kind) = parent.pending_wrapper.take() {
            MathFrameKind::Wrapper(kind)
        } else if let Some(class) = parent.pending_class.take() {
            MathFrameKind::Class(class)
        } else {
            MathFrameKind::Group
        };
        let fam = parent.fam;
        (kind, fam)
    };
    math.frames.push(MathFrame::new(kind, fam));
}

fn begin_math_fence(math: &mut MathState, left: Option<rutex_math::Delimiter>) {
    let fam = math.frames.last().expect("math frame exists").fam;
    math.frames
        .push(MathFrame::new(MathFrameKind::Fence { left }, fam));
}

fn end_math_frame(
    math: &mut MathState,
    state: &mut ExpansionState,
    position: Position,
) -> Result<()> {
    if math.frames.len() == 1 {
        return Err(Error::at(
            "unexpected closing brace inside math mode",
            position,
        ));
    }
    if matches!(
        math.frames.last().expect("nested math frame exists").kind,
        MathFrameKind::Fence { .. }
    ) {
        return Err(Error::at("\\left is missing matching \\right", position));
    }
    let mut frame = math.frames.pop().expect("nested math frame exists");
    revert_math_frame_assignments(state, &mut frame);
    let list = finish_math_frame(&mut frame, position)?;
    let parent = math.frames.last_mut().expect("parent math frame exists");
    match frame.kind {
        MathFrameKind::Root => unreachable!("root frame is not nested"),
        MathFrameKind::Group => parent
            .list
            .nodes
            .push(rutex_math::MathNode::Group(Box::new(list))),
        MathFrameKind::Wrapper(kind) => parent.list.nodes.push(math_wrapper_node(kind, list)),
        MathFrameKind::Class(class) => parent.list.nodes.push(rutex_math::MathNode::Class {
            class,
            body: Box::new(list),
        }),
        MathFrameKind::Script(kind) => {
            if !parent.list.attach_script(kind, list) {
                let message = if parent.list.is_empty() {
                    "script marker has no base atom"
                } else {
                    "duplicate script on the same atom"
                };
                return Err(Error::at(message, position));
            }
        }
        MathFrameKind::Fence { .. } => unreachable!("fence is closed by \\right"),
    }
    Ok(())
}

fn close_math_fence(
    math: &mut MathState,
    state: &mut ExpansionState,
    right: Option<rutex_math::Delimiter>,
    position: Position,
) -> Result<()> {
    let Some(MathFrameKind::Fence { left }) = math.frames.last().map(|frame| &frame.kind) else {
        return Err(Error::at("\\right has no matching \\left", position));
    };
    let left = *left;
    let mut frame = math.frames.pop().expect("fence frame exists");
    revert_math_frame_assignments(state, &mut frame);
    let body = finish_math_frame(&mut frame, position)?;
    let parent = math.frames.last_mut().expect("parent math frame exists");
    parent.list.nodes.push(rutex_math::MathNode::Fenced {
        left,
        right,
        body: Box::new(body),
    });
    Ok(())
}

fn finish_math_frame(frame: &mut MathFrame, position: Position) -> Result<rutex_math::MathList> {
    if frame.pending_class.is_some() {
        return Err(Error::at(
            "math class command is missing its argument",
            position,
        ));
    }
    if frame.pending_script.is_some() || frame.pending_wrapper.is_some() {
        return Err(Error::at(
            "math construct is missing its argument",
            position,
        ));
    }
    if frame.fraction.is_some() && frame.list.is_empty() {
        return Err(Error::at("fraction is missing its denominator", position));
    }
    if let Some(fraction) = frame.fraction.take() {
        let denominator = std::mem::take(&mut frame.list);
        let mut list = rutex_math::MathList::new();
        let mut numerator = fraction.numerator;
        let leading_styles = numerator
            .nodes
            .iter()
            .take_while(|node| matches!(node, rutex_math::MathNode::Style(_)))
            .count();
        list.nodes.extend(numerator.nodes.drain(..leading_styles));
        list.nodes.push(rutex_math::MathNode::Fraction {
            numerator: Box::new(numerator),
            denominator: Box::new(denominator),
            bar: fraction.bar,
            thickness_sp: fraction.thickness_sp,
            left_delimiter: fraction.left_delimiter,
            right_delimiter: fraction.right_delimiter,
        });
        Ok(list)
    } else {
        Ok(std::mem::take(&mut frame.list))
    }
}

fn revert_math_frame_assignments(state: &mut ExpansionState, frame: &mut MathFrame) {
    for (index, previous) in frame.undo_mathcodes.drain(..).rev() {
        state.mathcodes[usize::from(index)] = previous;
    }
    for (style, family, previous) in frame.undo_math_fonts.drain(..).rev() {
        state.math_fonts.set(style, family, previous);
    }
    for (kind, previous) in frame.undo_mu_skips.drain(..).rev() {
        state.settings.math_spacing.set(kind, previous);
    }
}

fn revert_math_assignments(math: &mut MathState, state: &mut ExpansionState) {
    for frame in math.frames.iter_mut().rev() {
        revert_math_frame_assignments(state, frame);
    }
}

fn assign_mathcode(
    state: &mut ExpansionState,
    math: &mut Option<MathState>,
    index: u8,
    value: u16,
    global: bool,
) {
    let previous = state.mathcodes[usize::from(index)];
    if global {
        for frame in &mut state.groups {
            frame.mathcodes.retain(|(saved, _)| *saved != index);
        }
        if let Some(math) = math.as_mut() {
            for frame in &mut math.frames {
                frame.undo_mathcodes.retain(|(saved, _)| *saved != index);
            }
        }
    } else if let Some(math) = math.as_mut() {
        math.frames
            .last_mut()
            .expect("math frame exists")
            .undo_mathcodes
            .push((index, previous));
    } else if let Some(frame) = state.groups.last_mut() {
        frame.mathcodes.push((index, previous));
    }
    state.mathcodes[usize::from(index)] = value;
}

fn assign_math_font(
    state: &mut ExpansionState,
    math: &mut Option<MathState>,
    style: MathFontStyle,
    family: u8,
    spec: FontSpec,
    global: bool,
) {
    let previous = state.math_fonts.get(style, family).cloned();
    if global {
        for frame in &mut state.groups {
            frame.math_fonts.retain(|(saved_style, saved_family, _)| {
                *saved_style != style || *saved_family != family
            });
        }
        if let Some(math) = math.as_mut() {
            for frame in &mut math.frames {
                frame
                    .undo_math_fonts
                    .retain(|(saved_style, saved_family, _)| {
                        *saved_style != style || *saved_family != family
                    });
            }
        }
    } else if let Some(math) = math.as_mut() {
        math.frames
            .last_mut()
            .expect("math frame exists")
            .undo_math_fonts
            .push((style, family, previous));
    } else if let Some(frame) = state.groups.last_mut() {
        frame.math_fonts.push((style, family, previous));
    }
    state.math_fonts.set(style, family, Some(spec));
}

fn assign_fam(
    state: &mut ExpansionState,
    math: &mut Option<MathState>,
    family: Option<u8>,
    global: bool,
) {
    if let Some(math) = math.as_mut() {
        math.frames.last_mut().expect("math frame exists").fam = family;
        if !global {
            return;
        }
    }
    if global {
        for frame in &mut state.groups {
            frame.fam.clear();
        }
    } else if let Some(frame) = state.groups.last_mut() {
        frame.fam.push(state.fam);
    }
    state.fam = family;
}

fn mu_skip_kind_from_name(name: &str) -> Option<MuSkipKind> {
    Some(match name {
        "thinmuskip" => MuSkipKind::Thin,
        "medmuskip" => MuSkipKind::Med,
        "thickmuskip" => MuSkipKind::Thick,
        _ => return None,
    })
}

fn assign_mu_skip_parameter(
    state: &mut ExpansionState,
    math: &mut Option<MathState>,
    kind: MuSkipKind,
    value: MuGlue,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    let previous = state.settings.math_spacing.get(kind);
    if global {
        for frame in &mut state.groups {
            frame.settings.math_spacing.set(kind, value);
        }
        if let Some(math) = math.as_mut() {
            for frame in &mut math.frames {
                frame.undo_mu_skips.retain(|(saved, _)| *saved != kind);
            }
            math.global_mu_updates.retain(|(saved, _)| *saved != kind);
            math.global_mu_updates.push((kind, value));
        }
    } else if let Some(math) = math.as_mut() {
        math.frames
            .last_mut()
            .expect("math frame exists")
            .undo_mu_skips
            .push((kind, previous));
    }
    state.settings.math_spacing.set(kind, value);
    if let Some(math) = math.as_mut() {
        math.frames
            .last_mut()
            .expect("math frame exists")
            .list
            .nodes
            .push(rutex_math::MathNode::SetMuSkip { kind, value });
    } else {
        sink(Event::SetMuSkip { kind, value })?;
    }
    Ok(())
}

fn math_wrapper_node(kind: WrapperKind, body: rutex_math::MathList) -> rutex_math::MathNode {
    match kind {
        WrapperKind::Overline => rutex_math::MathNode::Overline(Box::new(body)),
        WrapperKind::Underline => rutex_math::MathNode::Underline(Box::new(body)),
        WrapperKind::Radical(sign) => rutex_math::MathNode::Radical {
            body: Box::new(body),
            degree: None,
            sign,
        },
        WrapperKind::Accent(accent) => rutex_math::MathNode::Accent {
            accent,
            body: Box::new(body),
        },
    }
}

fn decode_delimiter_code(value: i64, position: Position) -> Result<rutex_math::Delimiter> {
    let raw = u32::try_from(value)
        .ok()
        .filter(|raw| *raw <= 0x07ff_ffff)
        .ok_or_else(|| Error::at("delimiter code must be between 0 and 134217727", position))?;
    let raw = raw & 0x00ff_ffff;
    Ok(rutex_math::Delimiter::new(
        ((raw >> 20) & 0x0f) as u8,
        ((raw >> 12) & 0xff) as u8,
        ((raw >> 8) & 0x0f) as u8,
        (raw & 0xff) as u8,
    ))
}

fn delimiter_atom_class(value: i64) -> rutex_math::AtomClass {
    match (value as u32 >> 24) & 7 {
        0 => rutex_math::AtomClass::Ord,
        1 => rutex_math::AtomClass::Op,
        2 => rutex_math::AtomClass::Bin,
        3 => rutex_math::AtomClass::Rel,
        4 => rutex_math::AtomClass::Open,
        5 => rutex_math::AtomClass::Close,
        6 => rutex_math::AtomClass::Punct,
        _ => rutex_math::AtomClass::Inner,
    }
}

fn default_math_codes() -> [u16; 256] {
    let mut codes = std::array::from_fn(|index| index as u16);
    for code in b'0'..=b'9' {
        codes[usize::from(code)] = u16::from(code) + 0x7000;
    }
    for code in b'A'..=b'Z' {
        codes[usize::from(code)] = u16::from(code) + 0x7100;
    }
    for code in b'a'..=b'z' {
        codes[usize::from(code)] = u16::from(code) + 0x7100;
    }
    codes
}

fn default_bindings() -> HashMap<String, Binding> {
    HashMap::from([(
        "nullfont".to_owned(),
        Binding::Font {
            spec: FontSpec {
                name: "nullfont".to_owned(),
                at: None,
                scale: None,
            },
            position: Position::default(),
        },
    )])
}

fn is_builtin_name(name: &str) -> bool {
    matches!(
        name,
        "def"
            | "gdef"
            | "xdef"
            | "edef"
            | "font"
            | "fontname"
            | "fontdimen"
            | "hyphenchar"
            | "accent"
            | "char"
            | "skewchar"
            | "fam"
            | "mathchar"
            | "mathaccent"
            | "mathchardef"
            | "chardef"
            | "mathchoice"
            | "mathcode"
            | "sfcode"
            | "delcode"
            | "uccode"
            | "lccode"
            | "catcode"
            | "textfont"
            | "scriptfont"
            | "scriptscriptfont"
            | "left"
            | "right"
            | "middle"
            | "let"
            | "global"
            | "long"
            | "outer"
            | "protected"
            | "noexpand"
            | "expandafter"
            | "expanded"
            | "futurelet"
            | "uppercase"
            | "lowercase"
            | "csname"
            | "endcsname"
            | "string"
            | "meaning"
            | "number"
            | "romannumeral"
            | "the"
            | "topmark"
            | "firstmark"
            | "botmark"
            | "splitfirstmark"
            | "splitbotmark"
            | "unexpanded"
            | "detokenize"
            | "count"
            | "dimen"
            | "skip"
            | "muskip"
            | "toks"
            | "countdef"
            | "dimendef"
            | "skipdef"
            | "muskipdef"
            | "toksdef"
            | "advance"
            | "multiply"
            | "divide"
            | "over"
            | "atop"
            | "above"
            | "overwithdelims"
            | "atopwithdelims"
            | "abovewithdelims"
            | "noboundary"
            | "overline"
            | "underline"
            | "radical"
            | "delimiter"
            | "displaystyle"
            | "textstyle"
            | "scriptstyle"
            | "scriptscriptstyle"
            | "mathord"
            | "mathop"
            | "mathbin"
            | "mathrel"
            | "mathopen"
            | "mathclose"
            | "mathpunct"
            | "mathinner"
            | "limits"
            | "nolimits"
            | "displaylimits"
            | "eqno"
            | "leqno"
            | "afterassignment"
            | "aftergroup"
            | "iftrue"
            | "iffalse"
            | "ifdefined"
            | "ifcsname"
            | "ifx"
            | "if"
            | "ifcat"
            | "ifnum"
            | "ifdim"
            | "ifodd"
            | "ifcase"
            | "ifeof"
            | "ifhbox"
            | "ifvbox"
            | "ifvoid"
            | "ifhmode"
            | "ifvmode"
            | "ifmmode"
            | "ifinner"
            | "or"
            | "unless"
            | "else"
            | "fi"
            | "bye"
            | "end"
            | "par"
            | "newline"
            | "hsize"
            | "parindent"
            | "parshape"
            | "mark"
            | "insert"
            | "baselineskip"
            | "parskip"
            | "vsize"
            | "displaywidth"
            | "displayindent"
            | "abovedisplayskip"
            | "belowdisplayskip"
            | "abovedisplayshortskip"
            | "belowdisplayshortskip"
            | "linepenalty"
            | "hyphenpenalty"
            | "exhyphenpenalty"
            | "predisplaypenalty"
            | "postdisplaypenalty"
            | "displaywidowpenalty"
            | "pretolerance"
            | "tolerance"
            | "emergencystretch"
            | "adjdemerits"
            | "doublehyphendemerits"
            | "finalhyphendemerits"
            | "language"
            | "setlanguage"
            | "lefthyphenmin"
            | "righthyphenmin"
            | "looseness"
            | "thinmuskip"
            | "medmuskip"
            | "thickmuskip"
            | "mskip"
            | "mkern"
            | "nonscript"
            | "hyphenation"
            | "patterns"
            | "message"
            | "errmessage"
            | "showthe"
            | "immediate"
            | "write"
            | "input"
            | "endinput"
            | "jobname"
            | "openin"
            | "closein"
            | "read"
            | "openout"
            | "closeout"
            | "special"
            | "show"
            | "begingroup"
            | "endgroup"
            | "ignorespaces"
            | "indent"
            | "noindent"
            | "setbox"
            | "shipout"
            | "box"
            | "copy"
            | "unvbox"
            | "unhbox"
            | "unvcopy"
            | "unhcopy"
            | "hbox"
            | "vbox"
            | "vtop"
            | "vcenter"
            | "vrule"
            | "hrule"
            | "hskip"
            | "hfil"
            | "hfill"
            | "hfilneg"
            | "hss"
            | "vskip"
            | "vfil"
            | "vfill"
            | "vfilneg"
            | "vss"
            | "penalty"
            | "kern"
            | "vadjust"
            | "raise"
            | "lower"
            | "moveleft"
            | "moveright"
            | "leaders"
            | "cleaders"
            | "xleaders"
            | "unskip"
            | "unkern"
            | "unpenalty"
            | "lastbox"
            | "lastskip"
            | "lastkern"
            | "lastpenalty"
            | "lastnodetype"
            | "vsplit"
            | "showlists"
            | "showbox"
            | "halign"
            | "valign"
            | "cr"
            | "crcr"
            | "omit"
            | "span"
            | "noalign"
            | "wd"
            | "ht"
            | "dp"
            | "relax"
    ) || is_extra_parameter(name)
        || TokenParameter::from_name(name).is_some()
}

fn builtin_binding(name: &str) -> Option<Binding> {
    is_builtin_name(name).then(|| Binding::Builtin(name.to_owned()))
}

fn effective_binding(name: &str, bindings: &HashMap<String, Binding>) -> Binding {
    bindings
        .get(name)
        .cloned()
        .or_else(|| builtin_binding(name))
        .unwrap_or(Binding::Undefined)
}

fn expand_macro(
    definition: &Macro,
    input: &mut TokenInput<'_>,
    position: Position,
    expansions: &mut usize,
    bindings: &HashMap<String, Binding>,
) -> Result<()> {
    *expansions += 1;
    if *expansions > MAX_EXPANSIONS {
        return Err(Error::at(
            "macro expansion limit exceeded (possible infinite recursion)",
            position,
        ));
    }
    let replacement = instantiate(definition, input, position, bindings)?;
    if input.len().saturating_add(replacement.len()) > MAX_PENDING_TOKENS {
        return Err(Error::at(
            "macro expansion produced too many pending tokens",
            position,
        ));
    }
    for token in replacement.into_iter().rev() {
        input.push_front(token);
    }
    Ok(())
}

fn is_expandable_builtin(name: &str) -> bool {
    matches!(
        name,
        "noexpand"
            | "expandafter"
            | "expanded"
            | "csname"
            | "string"
            | "meaning"
            | "number"
            | "romannumeral"
            | "the"
            | "topmark"
            | "firstmark"
            | "botmark"
            | "splitfirstmark"
            | "splitbotmark"
            | "fontname"
            | "jobname"
            | "unexpanded"
            | "detokenize"
    )
}

fn is_expandable_token(token: &Token, state: &ExpansionState) -> bool {
    let name = match &token.kind {
        TokenKind::ControlWord(name) => name.clone(),
        TokenKind::Character(character) if token.catcode == 13 => active_key(*character),
        TokenKind::ControlSymbol(symbol) => control_symbol_key(*symbol),
        _ => return false,
    };
    let name = name.as_str();
    match effective_binding(name, &state.bindings) {
        Binding::Macro(_) => true,
        Binding::Builtin(target) => is_expandable_builtin(&target),
        _ => false,
    }
}

fn count_expansion(expansions: &mut usize, position: Position) -> Result<()> {
    *expansions += 1;
    if *expansions > MAX_EXPANSIONS {
        return Err(Error::at(
            "macro expansion limit exceeded (possible infinite recursion)",
            position,
        ));
    }
    Ok(())
}

fn push_tokens_front(
    input: &mut TokenInput<'_>,
    tokens: Vec<Token>,
    position: Position,
) -> Result<()> {
    if input.len().saturating_add(tokens.len()) > MAX_PENDING_TOKENS {
        return Err(Error::at(
            "macro expansion produced too many pending tokens",
            position,
        ));
    }
    for token in tokens.into_iter().rev() {
        input.push_front(token);
    }
    Ok(())
}

fn expand_one_step(
    token: Token,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
) -> Result<Expansion> {
    let name = match &token.kind {
        TokenKind::ControlWord(name) => name.clone(),
        TokenKind::Character(character) if token.catcode == 13 => active_key(*character),
        TokenKind::ControlSymbol(symbol) => control_symbol_key(*symbol),
        _ => return Ok(Expansion::unprotected(vec![token])),
    };
    let name = name.as_str();
    let binding = effective_binding(name, &state.bindings);
    match binding {
        Binding::Macro(definition) => {
            if definition.protected && state.definition_depth > 0 {
                return Ok(Expansion::protected(vec![token]));
            }
            count_expansion(expansions, token.position)?;
            Ok(Expansion::unprotected(instantiate(
                &definition,
                input,
                token.position,
                &state.bindings,
            )?))
        }
        Binding::Builtin(target) if is_expandable_builtin(&target) => {
            count_expansion(expansions, token.position)?;
            expand_builtin(&target, token.position, input, state, expansions)
        }
        _ => Ok(Expansion::unprotected(vec![token])),
    }
}

fn expand_builtin(
    name: &str,
    position: Position,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
) -> Result<Expansion> {
    match name {
        "noexpand" => {
            let next = input
                .pop_front()
                .ok_or_else(|| Error::at("\\noexpand requires a following token", position))?;
            Ok(Expansion::protected(vec![next]))
        }
        "the" => expand_the(input, state, expansions, position),
        "topmark" | "firstmark" | "botmark" | "splitfirstmark" | "splitbotmark" => Ok(
            Expansion::unprotected(state.query_tokens(name, position)?.unwrap_or_default()),
        ),
        "fontname" => {
            let spec = parse_font_operand(input, state, expansions, "fontname", position)?;
            Ok(Expansion::unprotected(literal_tokens(&spec.name, position)))
        }
        "jobname" => Ok(Expansion::unprotected(literal_tokens(
            &state.jobname(),
            position,
        ))),
        "unexpanded" => {
            let tokens = read_balanced_tokens(input, position, "unexpanded")?;
            Ok(Expansion::protected(tokens))
        }
        "expandafter" => {
            let first = input.pop_front().ok_or_else(|| {
                Error::at("\\expandafter requires two following tokens", position)
            })?;
            let second = input.pop_front().ok_or_else(|| {
                Error::at("\\expandafter requires two following tokens", position)
            })?;
            let expansion = expand_one_step(second, input, state, expansions)?;
            let mut tokens = vec![ExpandedToken {
                token: first,
                protected: false,
            }];
            tokens.extend(expansion.tokens);
            Ok(Expansion { tokens })
        }
        "expanded" => {
            let tokens = read_balanced_tokens(input, position, "expanded")?;
            let expanded =
                expand_definition_body(tokens, state, expansions, state.current_mode, position)?;
            if state.definition_depth > 0 {
                Ok(Expansion::protected(expanded))
            } else {
                Ok(Expansion::unprotected(expanded))
            }
        }
        "csname" => {
            let name = scan_csname_name(input, state, expansions, position)?;
            let token = control_sequence_token(&name, position);
            if !name.is_empty()
                && matches!(token.kind, TokenKind::ControlWord(_))
                && !is_defined(&name, &state.bindings)
            {
                bind_control_sequence(
                    &mut state.bindings,
                    &mut state.groups,
                    name,
                    Binding::Builtin("relax".to_owned()),
                    false,
                );
            }
            Ok(Expansion::unprotected(vec![token]))
        }
        "string" => {
            let next = input
                .pop_front()
                .ok_or_else(|| Error::at("\\string requires a following token", position))?;
            let escape = current_escape_character(state);
            Ok(Expansion::unprotected(literal_tokens(
                &stringify_token(&next, escape),
                position,
            )))
        }
        "meaning" => {
            let next = input
                .pop_front()
                .ok_or_else(|| Error::at("\\meaning requires a following token", position))?;
            let text = meaning_of_token(&next, &state.bindings, current_escape_character(state));
            Ok(Expansion::unprotected(literal_tokens(&text, position)))
        }
        "detokenize" => {
            let tokens = read_balanced_tokens(input, position, "detokenize")?;
            let text = detokenize_tokens(&tokens, current_escape_character(state));
            Ok(Expansion::unprotected(literal_tokens(&text, position)))
        }
        "number" => {
            let value = scan_integer(input, state, expansions, "number", position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &value.to_string(),
                position,
            )))
        }
        "romannumeral" => {
            let value = scan_integer(input, state, expansions, "romannumeral", position)?;
            if value > 0 && value / 1_000 + 32 > MAX_PENDING_TOKENS as i64 {
                return Err(Error::at(
                    "\\romannumeral result exceeds the pending-token limit",
                    position,
                ));
            }
            Ok(Expansion::unprotected(literal_tokens(
                &to_roman(value),
                position,
            )))
        }
        _ => unreachable!("only expandable builtins reach expand_builtin"),
    }
}

fn expand_definition_body(
    body: Vec<Token>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    mode: Mode,
    position: Position,
) -> Result<Vec<Token>> {
    state.definition_depth += 1;
    let result = expand_definition_body_inner(body, state, expansions, mode, position);
    state.definition_depth -= 1;
    result
}

fn expand_definition_body_inner(
    body: Vec<Token>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    mode: Mode,
    position: Position,
) -> Result<Vec<Token>> {
    let mut input = TokenInput::from_tokens(body);
    let mut output = Vec::new();
    let condition_depth = state.condition_stack.len();
    while let Some(mut token) = input.pop_front() {
        if token.protected {
            token.protected = false;
            output.push(token);
            continue;
        }
        if let TokenKind::ControlWord(name) = &token.kind
            && let Binding::Builtin(target) = effective_binding(name, &state.bindings)
        {
            match target.as_str() {
                "ifcase" => {
                    let value =
                        scan_integer(&mut input, state, expansions, "ifcase", token.position)?;
                    if value == 0 {
                        state.condition_stack.push(BranchState {
                            else_seen: false,
                            is_case: true,
                            position: token.position,
                        });
                    } else if let Some(else_seen) =
                        select_case_branch(&mut input, value, token.position)?
                    {
                        state.condition_stack.push(BranchState {
                            else_seen,
                            is_case: true,
                            position: token.position,
                        });
                    }
                    continue;
                }
                "or" => {
                    let Some(branch) = state.condition_stack.last_mut() else {
                        return Err(Error::at(
                            "unexpected \\or without matching \\ifcase",
                            token.position,
                        ));
                    };
                    if !branch.is_case || branch.else_seen {
                        return Err(Error::at(
                            "unexpected \\or in this conditional",
                            token.position,
                        ));
                    }
                    skip_to_fi(&mut input, token.position)?;
                    state.condition_stack.pop();
                    continue;
                }
                "else" => {
                    let Some(branch) = state.condition_stack.last_mut() else {
                        return Err(Error::at(
                            "unexpected \\else without matching conditional",
                            token.position,
                        ));
                    };
                    if branch.else_seen {
                        return Err(Error::at("duplicate \\else in conditional", token.position));
                    }
                    branch.else_seen = true;
                    skip_to_fi(&mut input, token.position)?;
                    state.condition_stack.pop();
                    continue;
                }
                "fi" => {
                    if state.condition_stack.pop().is_none() {
                        return Err(Error::at(
                            "unexpected \\fi without matching conditional",
                            token.position,
                        ));
                    }
                    continue;
                }
                _ if target == "unless" || is_conditional_start(&target) => {
                    if let Some(condition) = evaluate_condition(
                        &target,
                        &mut input,
                        state,
                        expansions,
                        mode,
                        token.position,
                    )? {
                        if condition {
                            state.condition_stack.push(BranchState {
                                else_seen: false,
                                is_case: false,
                                position: token.position,
                            });
                        } else {
                            match skip_false_branch(&mut input, token.position)? {
                                BranchOutcome::Else => state.condition_stack.push(BranchState {
                                    else_seen: true,
                                    is_case: false,
                                    position: token.position,
                                }),
                                BranchOutcome::Fi => {}
                            }
                        }
                        continue;
                    }
                }
                _ => {}
            }
        }
        if !is_expandable_token(&token, state) {
            let mut token = token;
            token.protected = false;
            output.push(token);
            continue;
        }
        let expansion = expand_one_step(token, &mut input, state, expansions)?;
        let mut pending = Vec::new();
        for expanded in expansion.tokens {
            if expanded.protected && pending.is_empty() {
                let mut token = expanded.token;
                token.protected = false;
                output.push(token);
            } else {
                let mut token = expanded.token;
                token.protected = expanded.protected;
                pending.push(token);
            }
        }
        push_tokens_front(&mut input, pending, position)?;
        if input.len().saturating_add(output.len()) > MAX_PENDING_TOKENS {
            return Err(Error::at(
                "macro expansion produced too many pending tokens",
                position,
            ));
        }
    }
    if state.condition_stack.len() > condition_depth {
        let branch = state
            .condition_stack
            .last()
            .expect("unclosed conditional remains on the stack");
        return Err(Error::at(
            "conditional is missing matching \\fi",
            branch.position,
        ));
    }
    Ok(output)
}

fn read_balanced_tokens(
    input: &mut TokenInput<'_>,
    position: Position,
    command: &str,
) -> Result<Vec<Token>> {
    let first = input.pop_front().ok_or_else(|| {
        Error::at(
            format!("\\{command} requires a following token or group"),
            position,
        )
    })?;
    if first.kind != TokenKind::BeginGroup {
        if matches!(first.kind, TokenKind::EndGroup | TokenKind::Paragraph) {
            return Err(Error::at(
                format!("\\{command} requires a following token or group"),
                first.position,
            ));
        }
        return Ok(vec![first]);
    }

    let mut tokens = Vec::new();
    let mut depth = 1_usize;
    while let Some(token) = input.pop_front() {
        match token.kind {
            TokenKind::BeginGroup => {
                depth += 1;
                tokens.push(token);
            }
            TokenKind::EndGroup => {
                depth -= 1;
                if depth == 0 {
                    return Ok(tokens);
                }
                tokens.push(token);
            }
            _ => tokens.push(token),
        }
        if tokens.len() > MAX_PENDING_TOKENS {
            return Err(Error::at(
                "macro expansion produced too many pending tokens",
                position,
            ));
        }
    }
    Err(Error::at(
        format!("unclosed group after \\{command}"),
        position,
    ))
}

fn read_input_filename(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<String> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    if matches!(input.front(), Some(token) if token.kind == TokenKind::BeginGroup) {
        let tokens = read_balanced_tokens(input, position, "input")?;
        let expanded =
            expand_definition_body(tokens, state, expansions, state.current_mode, position)?;
        let mut name = String::new();
        for token in expanded {
            match token.kind {
                TokenKind::Character(character) => name.push(character),
                TokenKind::Space => name.push(' '),
                _ => {
                    return Err(Error::at(
                        "input filename must expand to characters",
                        token.position,
                    ));
                }
            }
        }
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(Error::at("\\input requires a filename", position));
        }
        return Ok(name);
    }

    let mut name = String::new();
    loop {
        expand_front(input, state, expansions, position)?;
        let Some(front) = input.front() else {
            break;
        };
        match &front.kind {
            TokenKind::Character(character) => {
                name.push(*character);
                input.pop_front();
            }
            TokenKind::Space | TokenKind::Paragraph => {
                input.pop_front();
                break;
            }
            _ => break,
        }
    }
    if name.is_empty() {
        return Err(Error::at("\\input requires a filename", position));
    }
    Ok(name)
}

fn read_io_filename(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<String> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    if matches!(input.front(), Some(token) if token.kind == TokenKind::Character('=')) {
        input.pop_front();
        skip_scanned_spaces(input, state, expansions, position)?;
        expand_front(input, state, expansions, position)?;
    }
    let tokens = if matches!(input.front(), Some(token) if token.kind == TokenKind::BeginGroup) {
        let raw = read_balanced_tokens(input, position, command)?;
        expand_definition_body(raw, state, expansions, state.current_mode, position)?
    } else {
        let mut tokens = Vec::new();
        loop {
            expand_front(input, state, expansions, position)?;
            let Some(front) = input.front() else {
                break;
            };
            match &front.kind {
                TokenKind::Character(_) => {
                    tokens.push(input.pop_front().expect("front was checked"));
                }
                TokenKind::ControlSymbol(_) => {
                    tokens.push(input.pop_front().expect("front was checked"));
                }
                TokenKind::Space | TokenKind::Paragraph => {
                    input.pop_front();
                    break;
                }
                _ => break,
            }
        }
        tokens
    };
    let mut name = String::new();
    for token in tokens {
        match token.kind {
            TokenKind::Character(character) => name.push(character),
            TokenKind::ControlSymbol(character) => name.push(character),
            TokenKind::Space => name.push(' '),
            _ => {
                return Err(Error::at(
                    format!("\\{command} filename must expand to characters"),
                    token.position,
                ));
            }
        }
    }
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Error::at(
            format!("\\{command} requires a filename"),
            position,
        ));
    }
    Ok(name)
}

fn read_stream_target(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<String> {
    skip_scanned_spaces(input, state, expansions, position)?;
    if consume_keyword_if_present(input, state, expansions, "to", position)? {
        skip_scanned_spaces(input, state, expansions, position)?;
        expand_front(input, state, expansions, position)?;
    }
    let target = input
        .pop_front()
        .ok_or_else(|| Error::at("\\read requires a target control sequence", position))?;
    control_target_name(&target)
        .ok_or_else(|| Error::at("\\read target must be a control sequence", target.position))
}

fn resolve_input_file(
    name: &str,
    base_dir: Option<PathBuf>,
    position: Position,
) -> Result<PathBuf> {
    let candidates = if Path::new(name).extension().is_some() {
        vec![name.to_owned()]
    } else {
        vec![format!("{name}.tex"), name.to_owned()]
    };
    let mut directories = Vec::new();
    if let Some(base) = base_dir {
        directories.push(base);
    }
    if let Ok(current) = std::env::current_dir() {
        directories.push(current);
    }
    for variable in ["RUTEX_INPUT_PATH", "TEXINPUTS"] {
        if let Some(paths) = std::env::var_os(variable) {
            for path in std::env::split_paths(&paths) {
                let normalized = path.to_string_lossy();
                let trimmed = normalized.trim_end_matches([':', ';']);
                let trimmed = trimmed.trim_end_matches("//");
                if !trimmed.is_empty() {
                    directories.push(PathBuf::from(trimmed));
                }
            }
        }
    }
    directories.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));

    let mut searched = Vec::new();
    for directory in &directories {
        for candidate in &candidates {
            let path = directory.join(candidate);
            searched.push(path.display().to_string());
            if path.is_file() {
                return Ok(path);
            }
        }
    }

    for root in texmf_roots() {
        let tex_root = if root.join("texmf-dist/tex").is_dir() {
            root.join("texmf-dist/tex")
        } else if root.join("tex").is_dir() {
            root.join("tex")
        } else {
            continue;
        };
        for relative in ["generic/hyphen", "plain/base", "latex/base"] {
            for candidate in &candidates {
                let path = tex_root.join(relative).join(candidate);
                searched.push(path.display().to_string());
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
        for candidate in &candidates {
            if let Some(path) = find_file_recursive(&tex_root, candidate, 0) {
                return Ok(path);
            }
        }
        searched.push(tex_root.display().to_string());
    }
    Err(Error::at(
        format!(
            "cannot find input file '{name}'; searched: {}",
            searched.join(", ")
        ),
        position,
    ))
}

fn resolve_io_path(name: &str, base_dir: Option<PathBuf>) -> PathBuf {
    let path = Path::new(name);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    base_dir
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
        .join(path)
}

fn texmf_roots() -> &'static [PathBuf] {
    static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let mut roots = Vec::new();
        for variable in ["TEXMFDIST", "TEXMFROOT"] {
            if let Some(paths) = std::env::var_os(variable) {
                roots.extend(std::env::split_paths(&paths));
            }
        }
        if let Some(paths) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&paths) {
                for executable in ["pdftex", "tex", "kpsewhich"] {
                    let tool = directory.join(executable);
                    if !tool.is_file() {
                        continue;
                    }
                    let Ok(tool) = tool.canonicalize() else {
                        continue;
                    };
                    for ancestor in tool.ancestors().skip(1).take(6) {
                        let texmf = ancestor.join("texmf-dist");
                        if texmf.is_dir() && !roots.contains(&texmf) {
                            roots.push(texmf);
                        }
                    }
                }
            }
        }
        roots
    })
}

fn find_file_recursive(root: &Path, filename: &str, depth: usize) -> Option<PathBuf> {
    if depth > 16 {
        return None;
    }
    let entries = fs::read_dir(root).ok()?;
    let mut children = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_file() && entry.file_name() == filename {
            return Some(entry.path());
        }
        if file_type.is_dir() {
            children.push(entry.path());
        }
    }
    for child in children {
        if let Some(path) = find_file_recursive(&child, filename, depth + 1) {
            return Some(path);
        }
    }
    None
}

fn literal_token(character: char, position: Position) -> Token {
    let (kind, catcode) = match character {
        ' ' => (TokenKind::Space, 10),
        '#' | '_' => (TokenKind::ControlSymbol(character), 16),
        _ => (TokenKind::Character(character), 12),
    };
    Token {
        kind,
        position,
        catcode,
        protected: false,
    }
}

fn literal_tokens(text: &str, position: Position) -> Vec<Token> {
    text.chars()
        .map(|character| literal_token(character, position))
        .collect()
}

fn stringify_token(token: &Token, escape: Option<char>) -> String {
    let escape = escape.map_or_else(String::new, |character| character.to_string());
    match &token.kind {
        TokenKind::ControlWord(name) => format!("{escape}{name}"),
        TokenKind::ControlSymbol(symbol) => format!("{escape}{symbol}"),
        TokenKind::Character(character) => character.to_string(),
        TokenKind::Space => " ".to_owned(),
        TokenKind::Paragraph => "\\par".to_owned(),
        TokenKind::MathShift => "$".to_owned(),
        TokenKind::Superscript => "^".to_owned(),
        TokenKind::Subscript => "_".to_owned(),
        TokenKind::BeginGroup => "{".to_owned(),
        TokenKind::EndGroup => "}".to_owned(),
    }
}

fn detokenize_tokens(tokens: &[Token], escape: Option<char>) -> String {
    let prefix = escape_prefix(escape);
    let mut text = String::new();
    for token in tokens {
        match &token.kind {
            TokenKind::ControlWord(name) => {
                text.push_str(&prefix);
                text.push_str(name);
                text.push(' ');
            }
            TokenKind::ControlSymbol(symbol) => {
                text.push_str(&prefix);
                text.push(*symbol);
            }
            TokenKind::Character(character) => text.push(*character),
            TokenKind::Space => text.push(' '),
            TokenKind::Paragraph => {
                text.push_str(&prefix);
                text.push_str("par ");
            }
            TokenKind::MathShift => text.push('$'),
            TokenKind::Superscript => text.push('^'),
            TokenKind::Subscript => text.push('_'),
            TokenKind::BeginGroup => text.push('{'),
            TokenKind::EndGroup => text.push('}'),
        }
    }
    text
}

fn character_meaning(character: char) -> String {
    if character.is_ascii_alphabetic() {
        format!("the letter {character}")
    } else {
        format!("the character {character}")
    }
}

fn current_escape_character(state: &ExpansionState) -> Option<char> {
    extra_integer_index("escapechar")
        .and_then(|index| u8::try_from(state.extra_integers[index]).ok())
        .map(char::from)
}

fn scan_message(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<Vec<Token>> {
    skip_scanned_spaces(input, state, expansions, position)?;
    let tokens = read_balanced_tokens(input, position, command)?;
    expand_definition_body(tokens, state, expansions, state.current_mode, position)
}

fn render_message(tokens: &[Token], state: &ExpansionState) -> String {
    let mut text = detokenize_tokens(tokens, current_escape_character(state));
    if let Some(index) = extra_integer_index("newlinechar") {
        let value = state.extra_integers[index];
        if let Ok(byte) = u8::try_from(value)
            && byte != 13
        {
            let character = char::from(byte);
            if text.contains(character) {
                text = text.replace(character, "\n");
            }
        }
    }
    text
}

fn escape_prefix(escape: Option<char>) -> String {
    escape.map_or_else(String::new, |character| character.to_string())
}

fn meaning_of_binding(binding: &Binding, escape: Option<char>) -> String {
    let prefix = escape_prefix(escape);
    match binding {
        Binding::Macro(definition) => {
            let mut meaning = String::new();
            if definition.long {
                meaning.push_str(&format!("{prefix}long "));
            }
            if definition.outer {
                meaning.push_str(&format!("{prefix}outer "));
            }
            if definition.protected {
                meaning.push_str(&format!("{prefix}protected "));
            }
            meaning.push_str("macro:");
            meaning.push_str(&detokenize_tokens(&definition.leading, escape));
            for (index, delimiter) in definition.parameters.iter().enumerate() {
                meaning.push('#');
                meaning
                    .push(char::from_digit(index as u32 + 1, 10).expect("parameters fit a digit"));
                meaning.push_str(&detokenize_tokens(delimiter, escape));
            }
            meaning.push_str("->");
            meaning.push_str(&detokenize_tokens(&definition.body, escape));
            meaning
        }
        Binding::Font { spec, .. } => {
            let mut meaning = format!("select font {}", spec.name);
            if let Some(at) = spec.at {
                meaning.push_str(&format!(" at {:.1}pt", at.raw() as f64 / 65_536.0));
            }
            meaning
        }
        Binding::Count(index) => format!("{prefix}count{index}"),
        Binding::Dimen(index) => format!("{prefix}dimen{index}"),
        Binding::Skip(index) => format!("{prefix}skip{index}"),
        Binding::Muskip(index) => format!("{prefix}muskip{index}"),
        Binding::Toks(index) => format!("{prefix}toks{index}"),
        Binding::MathChar(value) => format!("{prefix}mathchar\"{value:04X}"),
        Binding::Builtin(name) => format!("{prefix}{name}"),
        Binding::Character { character, .. } => character_meaning(*character),
        Binding::ControlSymbol(symbol) => format!("{prefix}char\"{:X}", *symbol as u32),
        Binding::Token(kind) => meaning_of_token(
            &Token {
                kind: kind.clone(),
                position: Position::default(),
                catcode: token_kind_catcode(kind),
                protected: false,
            },
            &HashMap::new(),
            escape,
        ),
        Binding::Undefined => "undefined".to_owned(),
    }
}

fn meaning_of_token(
    token: &Token,
    bindings: &HashMap<String, Binding>,
    escape: Option<char>,
) -> String {
    let prefix = escape_prefix(escape);
    match &token.kind {
        TokenKind::ControlWord(name) => {
            meaning_of_binding(&effective_binding(name, bindings), escape)
        }
        TokenKind::ControlSymbol(symbol) => format!("{prefix}char\"{:X}", *symbol as u32),
        TokenKind::Character(character) if token.catcode == 13 => meaning_of_binding(
            &effective_binding(&active_key(*character), bindings),
            escape,
        ),
        TokenKind::Character(character) => character_meaning(*character),
        TokenKind::Space => "blank space".to_owned(),
        TokenKind::Paragraph => format!("{prefix}par"),
        TokenKind::MathShift => "math shift character $".to_owned(),
        TokenKind::Superscript => "superscript character ^".to_owned(),
        TokenKind::Subscript => "subscript character _".to_owned(),
        TokenKind::BeginGroup => "begin-group character {".to_owned(),
        TokenKind::EndGroup => "end-group character }".to_owned(),
    }
}

fn control_sequence_token(name: &str, position: Position) -> Token {
    let mut characters = name.chars();
    let kind = match (characters.next(), characters.next()) {
        (Some(character), None) if !character.is_ascii_alphabetic() => {
            TokenKind::ControlSymbol(character)
        }
        _ => TokenKind::ControlWord(name.to_owned()),
    };
    Token {
        kind,
        position,
        catcode: 16,
        protected: false,
    }
}

fn is_endcsname(token: &Token, state: &ExpansionState) -> bool {
    let TokenKind::ControlWord(name) = &token.kind else {
        return false;
    };
    name == "endcsname"
        && matches!(
            effective_binding(name, &state.bindings),
            Binding::Builtin(target) if target == "endcsname"
        )
}

fn scan_csname_name(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<String> {
    let mut name = String::new();
    loop {
        let token = input
            .pop_front()
            .ok_or_else(|| Error::at("\\csname is missing matching \\endcsname", position))?;
        if is_endcsname(&token, state) {
            return Ok(name);
        }
        if is_expandable_token(&token, state) {
            let expansion = expand_one_step(token.clone(), input, state, expansions)?;
            if expansion.tokens.iter().any(|expanded| expanded.protected) {
                return Err(Error::at(
                    "non-expandable protected token inside \\csname",
                    token.position,
                ));
            }
            let tokens = expansion
                .tokens
                .into_iter()
                .map(|expanded| expanded.token)
                .collect();
            push_tokens_front(input, tokens, token.position)?;
            continue;
        }
        match &token.kind {
            TokenKind::Character(character) => name.push(*character),
            TokenKind::Space => name.push(' '),
            TokenKind::ControlWord(other) => {
                return Err(Error::at(
                    format!("non-expandable control sequence \\{other} inside \\csname"),
                    token.position,
                ));
            }
            TokenKind::ControlSymbol(symbol) => {
                return Err(Error::at(
                    format!("non-expandable control symbol \\{symbol} inside \\csname"),
                    token.position,
                ));
            }
            TokenKind::Paragraph
            | TokenKind::MathShift
            | TokenKind::Superscript
            | TokenKind::Subscript
            | TokenKind::BeginGroup
            | TokenKind::EndGroup => {
                return Err(Error::at("invalid token inside \\csname", token.position));
            }
        }
    }
}

fn expand_front(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<()> {
    loop {
        let Some(front) = input.front() else {
            return Ok(());
        };
        if let TokenKind::ControlWord(name) = &front.kind
            && let Some(Binding::Token(kind)) = state.bindings.get(name)
        {
            let kind = kind.clone();
            let mut token = input.pop_front().expect("front was checked");
            token.catcode = token_kind_catcode(&kind);
            token.kind = kind;
            input.push_front(token);
            continue;
        }
        let conditional = match &front.kind {
            TokenKind::ControlWord(name) => match effective_binding(name, &state.bindings) {
                Binding::Builtin(target)
                    if target == "ifcase"
                        || target == "unless"
                        || is_conditional_start(&target) =>
                {
                    Some((target, front.position))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some((target, position)) = conditional {
            input.pop_front();
            let mode = state.current_mode;
            process_conditional_command(&target, input, state, expansions, mode, position)?;
            continue;
        }
        if !is_expandable_token(front, state) {
            return Ok(());
        }
        let token = input.pop_front().expect("front was checked");
        let expansion = expand_one_step(token.clone(), input, state, expansions)?;
        if expansion.tokens.iter().any(|expanded| expanded.protected) {
            return Err(Error::at(
                "protected token cannot be expanded while scanning a value",
                token.position,
            ));
        }
        let tokens = expansion
            .tokens
            .into_iter()
            .map(|expanded| expanded.token)
            .collect();
        push_tokens_front(input, tokens, position)?;
    }
}

fn process_conditional_command(
    command: &str,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    mode: Mode,
    position: Position,
) -> Result<()> {
    if command == "ifcase" {
        let value = scan_integer(input, state, expansions, "ifcase", position)?;
        if value == 0 {
            state.condition_stack.push(BranchState {
                else_seen: false,
                is_case: true,
                position,
            });
        } else if let Some(else_seen) = select_case_branch(input, value, position)? {
            state.condition_stack.push(BranchState {
                else_seen,
                is_case: true,
                position,
            });
        }
        return Ok(());
    }
    if let Some(condition) = evaluate_condition(command, input, state, expansions, mode, position)?
    {
        if condition {
            state.condition_stack.push(BranchState {
                else_seen: false,
                is_case: false,
                position,
            });
        } else {
            match skip_false_branch(input, position)? {
                BranchOutcome::Else => state.condition_stack.push(BranchState {
                    else_seen: true,
                    is_case: false,
                    position,
                }),
                BranchOutcome::Fi => {}
            }
        }
    }
    Ok(())
}

fn skip_scanned_spaces(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<()> {
    loop {
        expand_front(input, state, expansions, position)?;
        if matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
            input.pop_front();
        } else {
            return Ok(());
        }
    }
}

fn scan_internal_integer(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Option<i64>> {
    let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
    else {
        return Ok(None);
    };
    let binding = effective_binding(name, &state.bindings);
    match binding {
        Binding::Count(index) => {
            input.pop_front();
            Ok(Some(i64::from(state.counts[index as usize])))
        }
        Binding::Dimen(index) => {
            input.pop_front();
            Ok(Some(state.dimens[index as usize].raw()))
        }
        Binding::Character { character, .. } => {
            input.pop_front();
            Ok(Some(character as u32 as i64))
        }
        Binding::ControlSymbol(symbol) => {
            input.pop_front();
            Ok(Some(symbol as u32 as i64))
        }
        Binding::MathChar(value) => {
            input.pop_front();
            Ok(Some(i64::from(value)))
        }
        Binding::Builtin(target) if target == "count" => {
            input.pop_front();
            let index = scan_register_index(input, state, expansions, "count", position)?;
            Ok(Some(i64::from(state.counts[index as usize])))
        }
        Binding::Builtin(target) if target == "catcode" => {
            input.pop_front();
            let index = scan_integer(input, state, expansions, "catcode", position)?;
            let index = u8::try_from(index).ok().ok_or_else(|| {
                Error::at("catcode character must be between 0 and 255", position)
            })?;
            Ok(Some(i64::from(input.catcode(index))))
        }
        Binding::Builtin(target) => {
            if target == "lastpenalty" {
                input.pop_front();
                return Ok(Some(match state.last_node() {
                    Some(LastNode::Penalty(value)) => i64::from(*value),
                    _ => 0,
                }));
            }
            if target == "lastnodetype" {
                input.pop_front();
                return Ok(Some(
                    state.last_node().map_or(-1, LastNode::node_type) as i64
                ));
            }
            if target == "inputlineno" {
                input.pop_front();
                return Ok(Some(input.current_line() as i64));
            }
            if let Some(index) = extra_integer_index(&target) {
                input.pop_front();
                state.query_integer(&target, position)?;
                return Ok(Some(i64::from(state.extra_integers[index])));
            }
            if let Some(index) = extra_dimen_index(&target) {
                input.pop_front();
                state.query_dimension(&target, position)?;
                return Ok(Some(state.extra_dimens[index].raw()));
            }
            let Some(parameter) = parameter_from_name(&target) else {
                return Ok(None);
            };
            if parameter_is_dimension(parameter) || parameter_is_glue(parameter) {
                return Ok(None);
            }
            input.pop_front();
            if parameter == Parameter::Language {
                return Ok(Some(i64::from(state.language)));
            }
            Ok(Some(read_integer_parameter(&state.settings, parameter)))
        }
        _ => Ok(None),
    }
}

fn scan_integer(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<i64> {
    skip_scanned_spaces(input, state, expansions, position)?;

    let mut negative = false;
    loop {
        expand_front(input, state, expansions, position)?;
        let Some(Token {
            kind: TokenKind::Character(sign @ ('+' | '-')),
            ..
        }) = input.front()
        else {
            break;
        };
        if *sign == '-' {
            negative = !negative;
        }
        input.pop_front();
        skip_scanned_spaces(input, state, expansions, position)?;
    }

    expand_front(input, state, expansions, position)?;
    if let Some(value) = scan_internal_integer(input, state, expansions, position)? {
        return signed_integer(value, negative, command, position);
    }
    if matches!(
        input.front(),
        Some(Token {
            kind: TokenKind::Character('`'),
            ..
        })
    ) {
        input.pop_front();
        let token = input.pop_front().ok_or_else(|| {
            Error::at(
                format!("expected a character after ` in \\{command}"),
                position,
            )
        })?;
        let value = match token.kind {
            TokenKind::Character(character) | TokenKind::ControlSymbol(character) => {
                character as u32 as i64
            }
            TokenKind::ControlWord(name) if name.len() == 1 => name.as_bytes()[0] as i64,
            _ => {
                return Err(Error::at(
                    format!("improper character constant in \\{command}"),
                    token.position,
                ));
            }
        };
        return signed_integer(value, negative, command, position);
    }

    let radix = match input.front().map(|token| &token.kind) {
        Some(TokenKind::Character('\'')) => {
            input.pop_front();
            8
        }
        Some(TokenKind::Character('"')) => {
            input.pop_front();
            16
        }
        _ => 10,
    };

    let mut value = 0_i64;
    let mut saw_digit = false;
    loop {
        expand_front(input, state, expansions, position)?;
        let Some(Token {
            kind: TokenKind::Character(character),
            ..
        }) = input.front()
        else {
            break;
        };
        let Some(digit) = character.to_digit(radix) else {
            break;
        };
        input.pop_front();
        value = value
            .checked_mul(i64::from(radix))
            .and_then(|current| current.checked_add(i64::from(digit)))
            .ok_or_else(|| {
                Error::at(
                    format!("integer for \\{command} is outside the supported range"),
                    position,
                )
            })?;
        saw_digit = true;
    }
    if !saw_digit {
        return Err(Error::at(
            format!("expected an integer after \\{command}"),
            position,
        ));
    }
    signed_integer(value, negative, command, position)
}

fn signed_integer(value: i64, negative: bool, command: &str, position: Position) -> Result<i64> {
    let signed = if negative {
        value.checked_neg().ok_or_else(|| {
            Error::at(
                format!("integer for \\{command} is outside the supported range"),
                position,
            )
        })?
    } else {
        value
    };
    if !(i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&signed) {
        return Err(Error::at(
            format!("integer for \\{command} is outside the supported range"),
            position,
        ));
    }
    Ok(signed)
}

fn to_roman(value: i64) -> String {
    if value <= 0 {
        return String::new();
    }
    const VALUES: [(&str, i64); 13] = [
        ("m", 1000),
        ("cm", 900),
        ("d", 500),
        ("cd", 400),
        ("c", 100),
        ("xc", 90),
        ("l", 50),
        ("xl", 40),
        ("x", 10),
        ("ix", 9),
        ("v", 5),
        ("iv", 4),
        ("i", 1),
    ];
    let mut remaining = value;
    let mut roman = String::new();
    for (symbol, amount) in VALUES {
        while remaining >= amount {
            roman.push_str(symbol);
            remaining -= amount;
        }
    }
    roman
}

fn parameter_from_name(name: &str) -> Option<Parameter> {
    Some(match name {
        "hsize" => Parameter::HSize,
        "parindent" => Parameter::ParIndent,
        "baselineskip" => Parameter::BaselineSkip,
        "parskip" => Parameter::ParSkip,
        "vsize" => Parameter::VSize,
        "displaywidth" => Parameter::DisplayWidth,
        "displayindent" => Parameter::DisplayIndent,
        "abovedisplayskip" => Parameter::AboveDisplaySkip,
        "belowdisplayskip" => Parameter::BelowDisplaySkip,
        "abovedisplayshortskip" => Parameter::AboveDisplayShortSkip,
        "belowdisplayshortskip" => Parameter::BelowDisplayShortSkip,
        "linepenalty" => Parameter::LinePenalty,
        "hyphenpenalty" => Parameter::HyphenPenalty,
        "exhyphenpenalty" => Parameter::ExHyphenPenalty,
        "predisplaypenalty" => Parameter::PreDisplayPenalty,
        "postdisplaypenalty" => Parameter::PostDisplayPenalty,
        "displaywidowpenalty" => Parameter::DisplayWidowPenalty,
        "pretolerance" => Parameter::Pretolerance,
        "tolerance" => Parameter::Tolerance,
        "emergencystretch" => Parameter::EmergencyStretch,
        "adjdemerits" => Parameter::AdjDemerits,
        "doublehyphendemerits" => Parameter::DoubleHyphenDemerits,
        "finalhyphendemerits" => Parameter::FinalHyphenDemerits,
        "language" => Parameter::Language,
        "lefthyphenmin" => Parameter::LeftHyphenMin,
        "righthyphenmin" => Parameter::RightHyphenMin,
        "looseness" => Parameter::Looseness,
        _ => return None,
    })
}

fn parameter_is_dimension(parameter: Parameter) -> bool {
    matches!(
        parameter,
        Parameter::HSize
            | Parameter::ParIndent
            | Parameter::VSize
            | Parameter::DisplayWidth
            | Parameter::DisplayIndent
            | Parameter::EmergencyStretch
    )
}

fn parameter_is_glue(parameter: Parameter) -> bool {
    matches!(
        parameter,
        Parameter::AboveDisplaySkip
            | Parameter::BelowDisplaySkip
            | Parameter::AboveDisplayShortSkip
            | Parameter::BelowDisplayShortSkip
            | Parameter::ParSkip
            | Parameter::BaselineSkip
    )
}

fn read_integer_parameter(settings: &LayoutSettings, parameter: Parameter) -> i64 {
    match parameter {
        Parameter::LinePenalty => settings.line_penalty,
        Parameter::HyphenPenalty => i64::from(settings.hyphen_penalty),
        Parameter::ExHyphenPenalty => i64::from(settings.ex_hyphen_penalty),
        Parameter::PreDisplayPenalty => i64::from(settings.pre_display_penalty),
        Parameter::PostDisplayPenalty => i64::from(settings.post_display_penalty),
        Parameter::DisplayWidowPenalty => i64::from(settings.display_widow_penalty),
        Parameter::Pretolerance => settings.pretolerance,
        Parameter::Tolerance => settings.tolerance,
        Parameter::AdjDemerits => settings.adjacent_demerits,
        Parameter::DoubleHyphenDemerits => settings.double_hyphen_demerits,
        Parameter::FinalHyphenDemerits => settings.final_hyphen_demerits,
        Parameter::Language => 0,
        Parameter::LeftHyphenMin => i64::from(settings.left_hyphen_min),
        Parameter::RightHyphenMin => i64::from(settings.right_hyphen_min),
        Parameter::Looseness => i64::from(settings.looseness),
        _ => unreachable!("non-integer parameters use another accessor"),
    }
}

fn read_dimension_parameter(settings: &LayoutSettings, parameter: Parameter) -> Scaled {
    match parameter {
        Parameter::HSize => settings.hsize,
        Parameter::ParIndent => settings.par_indent,
        Parameter::BaselineSkip => settings.baseline_skip,
        Parameter::VSize => settings.vsize,
        Parameter::DisplayWidth => settings.display_width.unwrap_or(settings.hsize),
        Parameter::DisplayIndent => settings.display_indent.unwrap_or(Scaled::ZERO),
        Parameter::EmergencyStretch => settings.emergency_stretch,
        _ => unreachable!("non-dimension parameters use another accessor"),
    }
}

fn display_glue_index(parameter: Parameter) -> Option<usize> {
    match parameter {
        Parameter::AboveDisplaySkip => Some(0),
        Parameter::AboveDisplayShortSkip => Some(1),
        Parameter::BelowDisplaySkip => Some(2),
        Parameter::BelowDisplayShortSkip => Some(3),
        _ => None,
    }
}

fn read_glue_parameter(state: &ExpansionState, parameter: Parameter) -> OrderedGlue {
    if let Some(index) = display_glue_index(parameter) {
        state.display_glues[index]
    } else if parameter == Parameter::BaselineSkip {
        state.baseline_skip_glue
    } else if parameter == Parameter::ParSkip {
        state.par_skip_glue
    } else {
        unreachable!("non-glue parameters use another accessor")
    }
}

fn store_dimension_parameter(settings: &mut LayoutSettings, parameter: Parameter, value: Scaled) {
    match parameter {
        Parameter::HSize => settings.hsize = value,
        Parameter::ParIndent => settings.par_indent = value,
        Parameter::BaselineSkip => settings.baseline_skip = value,
        Parameter::VSize => settings.vsize = value,
        Parameter::DisplayWidth => settings.display_width = Some(value),
        Parameter::DisplayIndent => settings.display_indent = Some(value),
        Parameter::EmergencyStretch => settings.emergency_stretch = value,
        _ => unreachable!("non-dimension parameters use another store"),
    }
}

fn store_glue_parameter(
    settings: &mut LayoutSettings,
    baseline_skip_glue: &mut OrderedGlue,
    par_skip_glue: &mut OrderedGlue,
    display_glues: &mut [OrderedGlue; 4],
    parameter: Parameter,
    value: OrderedGlue,
) {
    if let Some(index) = display_glue_index(parameter) {
        display_glues[index] = value;
    } else if parameter == Parameter::BaselineSkip {
        *baseline_skip_glue = value;
    } else if parameter == Parameter::ParSkip {
        *par_skip_glue = value;
    } else {
        unreachable!("non-glue parameters use another store");
    }
    let finite = value.to_glue();
    match parameter {
        Parameter::AboveDisplaySkip => settings.above_display_skip = finite,
        Parameter::BelowDisplaySkip => settings.below_display_skip = finite,
        Parameter::AboveDisplayShortSkip => settings.above_display_short_skip = finite,
        Parameter::BelowDisplayShortSkip => settings.below_display_short_skip = finite,
        Parameter::BaselineSkip => settings.baseline_skip = finite.width,
        Parameter::ParSkip => {
            settings.par_skip = finite.width;
            settings.par_skip_stretch = finite.stretch;
            settings.par_skip_shrink = finite.shrink;
        }
        _ => unreachable!("non-glue parameters use another store"),
    }
}

fn store_integer_parameter(settings: &mut LayoutSettings, parameter: Parameter, value: i32) {
    match parameter {
        Parameter::LinePenalty => settings.line_penalty = i64::from(value),
        Parameter::HyphenPenalty => settings.hyphen_penalty = value,
        Parameter::ExHyphenPenalty => settings.ex_hyphen_penalty = value,
        Parameter::PreDisplayPenalty => settings.pre_display_penalty = value,
        Parameter::PostDisplayPenalty => settings.post_display_penalty = value,
        Parameter::DisplayWidowPenalty => settings.display_widow_penalty = value,
        Parameter::Pretolerance => settings.pretolerance = i64::from(value),
        Parameter::Tolerance => settings.tolerance = i64::from(value),
        Parameter::AdjDemerits => settings.adjacent_demerits = i64::from(value),
        Parameter::DoubleHyphenDemerits => settings.double_hyphen_demerits = i64::from(value),
        Parameter::FinalHyphenDemerits => settings.final_hyphen_demerits = i64::from(value),
        Parameter::Language => {}
        Parameter::LeftHyphenMin => settings.left_hyphen_min = value,
        Parameter::RightHyphenMin => settings.right_hyphen_min = value,
        Parameter::Looseness => settings.looseness = value,
        _ => unreachable!("non-integer parameters use another store"),
    }
}

fn set_dimension_parameter(
    state: &mut ExpansionState,
    parameter: Parameter,
    value: Scaled,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    match parameter {
        Parameter::EmergencyStretch if value < Scaled::ZERO => {
            return Err(Error::at("emergencystretch cannot be negative", position));
        }
        Parameter::DisplayWidth if value <= Scaled::ZERO => {
            return Err(Error::at(
                "\\displaywidth must be greater than zero",
                position,
            ));
        }
        _ => {}
    }
    store_dimension_parameter(&mut state.settings, parameter, value);
    if global {
        for frame in &mut state.groups {
            store_dimension_parameter(&mut frame.settings, parameter, value);
        }
    }
    sink(match parameter {
        Parameter::HSize => Event::SetHSize(value),
        Parameter::ParIndent => Event::SetParIndent(value),
        Parameter::VSize => Event::SetVSize(value),
        Parameter::DisplayWidth => Event::SetDisplayWidth(value),
        Parameter::DisplayIndent => Event::SetDisplayIndent(value),
        Parameter::EmergencyStretch => Event::SetEmergencyStretch(value),
        _ => unreachable!(),
    })?;
    Ok(())
}

fn set_glue_parameter(
    state: &mut ExpansionState,
    parameter: Parameter,
    value: OrderedGlue,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    store_glue_parameter(
        &mut state.settings,
        &mut state.baseline_skip_glue,
        &mut state.par_skip_glue,
        &mut state.display_glues,
        parameter,
        value,
    );
    if global {
        for frame in &mut state.groups {
            store_glue_parameter(
                &mut frame.settings,
                &mut frame.baseline_skip_glue,
                &mut frame.par_skip_glue,
                &mut frame.display_glues,
                parameter,
                value,
            );
        }
    }
    let normal =
        value.stretch_order == GlueOrder::Normal && value.shrink_order == GlueOrder::Normal;
    sink(if normal {
        let finite = value.to_glue();
        match parameter {
            Parameter::AboveDisplaySkip => Event::SetAboveDisplaySkip(Box::new(finite)),
            Parameter::BelowDisplaySkip => Event::SetBelowDisplaySkip(Box::new(finite)),
            Parameter::AboveDisplayShortSkip => Event::SetAboveDisplayShortSkip(Box::new(finite)),
            Parameter::BelowDisplayShortSkip => Event::SetBelowDisplayShortSkip(Box::new(finite)),
            Parameter::ParSkip => Event::SetParSkip(Box::new(finite)),
            Parameter::BaselineSkip => Event::SetBaselineSkip(value.width),
            _ => unreachable!(),
        }
    } else {
        match parameter {
            Parameter::AboveDisplaySkip => Event::SetOrderedAboveDisplaySkip(Box::new(value)),
            Parameter::BelowDisplaySkip => Event::SetOrderedBelowDisplaySkip(Box::new(value)),
            Parameter::AboveDisplayShortSkip => {
                Event::SetOrderedAboveDisplayShortSkip(Box::new(value))
            }
            Parameter::BelowDisplayShortSkip => {
                Event::SetOrderedBelowDisplayShortSkip(Box::new(value))
            }
            Parameter::ParSkip => Event::SetOrderedParSkip(Box::new(value)),
            Parameter::BaselineSkip => Event::SetOrderedBaselineSkip(Box::new(value)),
            _ => unreachable!(),
        }
    })?;
    Ok(())
}

fn set_integer_parameter(
    state: &mut ExpansionState,
    parameter: Parameter,
    value: i64,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    let valid = match parameter {
        Parameter::LinePenalty => (0..=1_000_000).contains(&value),
        Parameter::HyphenPenalty | Parameter::ExHyphenPenalty => (-9_999..=10_000).contains(&value),
        Parameter::PreDisplayPenalty
        | Parameter::PostDisplayPenalty
        | Parameter::DisplayWidowPenalty => (-10_000..=10_000).contains(&value),
        Parameter::Pretolerance => (-1..=10_000).contains(&value),
        Parameter::Tolerance => (0..=10_000).contains(&value),
        Parameter::AdjDemerits
        | Parameter::DoubleHyphenDemerits
        | Parameter::FinalHyphenDemerits => (0..=1_000_000_000).contains(&value),
        Parameter::Language => (0..=255).contains(&value),
        Parameter::LeftHyphenMin | Parameter::RightHyphenMin => (0..=63).contains(&value),
        Parameter::Looseness => (-1_000_000..=1_000_000).contains(&value),
        _ => unreachable!(),
    };
    if !valid {
        let message = match parameter {
            Parameter::LinePenalty => "linepenalty must be between 0 and 1000000".to_owned(),
            Parameter::HyphenPenalty => "hyphenpenalty must be between -9999 and 10000".to_owned(),
            Parameter::ExHyphenPenalty => {
                "exhyphenpenalty must be between -9999 and 10000".to_owned()
            }
            Parameter::PreDisplayPenalty
            | Parameter::PostDisplayPenalty
            | Parameter::DisplayWidowPenalty => {
                format!(
                    "{} must be between -10000 and 10000",
                    parameter_name(parameter)
                )
            }
            Parameter::Pretolerance => "pretolerance must be between -1 and 10000".to_owned(),
            Parameter::Tolerance => "tolerance must be between 0 and 10000".to_owned(),
            Parameter::AdjDemerits => "adjdemerits must be between 0 and 1000000000".to_owned(),
            Parameter::DoubleHyphenDemerits => {
                "doublehyphendemerits must be between 0 and 1000000000".to_owned()
            }
            Parameter::FinalHyphenDemerits => {
                "finalhyphendemerits must be between 0 and 1000000000".to_owned()
            }
            Parameter::Language => "language must be between 0 and 255".to_owned(),
            Parameter::LeftHyphenMin | Parameter::RightHyphenMin => {
                format!("{} must be between 0 and 63", parameter_name(parameter))
            }
            Parameter::Looseness => "looseness must be between -1000000 and 1000000".to_owned(),
            _ => unreachable!(),
        };
        return Err(Error::at(message, position));
    }
    let stored = i32::try_from(value).map_err(|_| {
        Error::at(
            format!(
                "value for \\{} is outside the supported integer range",
                parameter_name(parameter)
            ),
            position,
        )
    })?;
    if parameter == Parameter::Language {
        state.language = stored;
        if global {
            for frame in &mut state.groups {
                frame.language = stored;
            }
        }
        return sink(Event::SetLanguage(stored));
    }
    store_integer_parameter(&mut state.settings, parameter, stored);
    if global {
        for frame in &mut state.groups {
            store_integer_parameter(&mut frame.settings, parameter, stored);
        }
    }
    sink(match parameter {
        Parameter::LinePenalty => Event::SetLinePenalty(i64::from(stored)),
        Parameter::HyphenPenalty => Event::SetHyphenPenalty(stored),
        Parameter::ExHyphenPenalty => Event::SetExHyphenPenalty(stored),
        Parameter::PreDisplayPenalty => Event::SetPreDisplayPenalty(stored),
        Parameter::PostDisplayPenalty => Event::SetPostDisplayPenalty(stored),
        Parameter::DisplayWidowPenalty => Event::SetDisplayWidowPenalty(stored),
        Parameter::Pretolerance => Event::SetPretolerance(i64::from(stored)),
        Parameter::Tolerance => Event::SetTolerance(i64::from(stored)),
        Parameter::AdjDemerits => Event::SetAdjDemerits(i64::from(stored)),
        Parameter::DoubleHyphenDemerits => Event::SetDoubleHyphenDemerits(i64::from(stored)),
        Parameter::FinalHyphenDemerits => Event::SetFinalHyphenDemerits(i64::from(stored)),
        Parameter::Language => unreachable!("language is stored on expansion state"),
        Parameter::LeftHyphenMin => Event::SetLeftHyphenMin(stored),
        Parameter::RightHyphenMin => Event::SetRightHyphenMin(stored),
        Parameter::Looseness => Event::SetLooseness(stored),
        _ => unreachable!(),
    })?;
    Ok(())
}

fn parameter_name(parameter: Parameter) -> &'static str {
    match parameter {
        Parameter::HSize => "hsize",
        Parameter::ParIndent => "parindent",
        Parameter::BaselineSkip => "baselineskip",
        Parameter::ParSkip => "parskip",
        Parameter::VSize => "vsize",
        Parameter::DisplayWidth => "displaywidth",
        Parameter::DisplayIndent => "displayindent",
        Parameter::AboveDisplaySkip => "abovedisplayskip",
        Parameter::BelowDisplaySkip => "belowdisplayskip",
        Parameter::AboveDisplayShortSkip => "abovedisplayshortskip",
        Parameter::BelowDisplayShortSkip => "belowdisplayshortskip",
        Parameter::LinePenalty => "linepenalty",
        Parameter::HyphenPenalty => "hyphenpenalty",
        Parameter::ExHyphenPenalty => "exhyphenpenalty",
        Parameter::PreDisplayPenalty => "predisplaypenalty",
        Parameter::PostDisplayPenalty => "postdisplaypenalty",
        Parameter::DisplayWidowPenalty => "displaywidowpenalty",
        Parameter::Pretolerance => "pretolerance",
        Parameter::Tolerance => "tolerance",
        Parameter::EmergencyStretch => "emergencystretch",
        Parameter::AdjDemerits => "adjdemerits",
        Parameter::DoubleHyphenDemerits => "doublehyphendemerits",
        Parameter::FinalHyphenDemerits => "finalhyphendemerits",
        Parameter::Language => "language",
        Parameter::LeftHyphenMin => "lefthyphenmin",
        Parameter::RightHyphenMin => "righthyphenmin",
        Parameter::Looseness => "looseness",
    }
}

fn save_register(state: &mut ExpansionState, slot: RegisterSlot, global: bool) {
    if global {
        for frame in &mut state.groups {
            frame.registers.retain(|(saved, _)| *saved != slot);
        }
        return;
    }
    let Some(frame) = state.groups.last_mut() else {
        return;
    };
    if frame.registers.iter().any(|(saved, _)| *saved == slot) {
        return;
    }
    let previous = match slot {
        RegisterSlot::Count(index) => RegisterValue::Count(state.counts[index as usize]),
        RegisterSlot::Dimen(index) => RegisterValue::Dimen(state.dimens[index as usize]),
        RegisterSlot::Skip(index) => RegisterValue::Skip(state.skips[index as usize]),
        RegisterSlot::Muskip(index) => RegisterValue::Muskip(state.muskip[index as usize]),
        RegisterSlot::Toks(index) => RegisterValue::Toks(state.toks[index as usize].clone()),
        RegisterSlot::Box(index) => RegisterValue::Box(state.boxes[index as usize].clone()),
    };
    frame.registers.push((slot, previous));
}

fn write_count_register(state: &mut ExpansionState, index: u8, value: i32, global: bool) {
    save_register(state, RegisterSlot::Count(index), global);
    state.counts[index as usize] = value;
}

fn write_dimen_register(state: &mut ExpansionState, index: u8, value: Scaled, global: bool) {
    save_register(state, RegisterSlot::Dimen(index), global);
    state.dimens[index as usize] = value;
}

fn write_skip_register(state: &mut ExpansionState, index: u8, value: OrderedGlue, global: bool) {
    save_register(state, RegisterSlot::Skip(index), global);
    state.skips[index as usize] = value;
}

fn write_muskip_register(state: &mut ExpansionState, index: u8, value: MuGlue, global: bool) {
    save_register(state, RegisterSlot::Muskip(index), global);
    state.muskip[index as usize] = value;
}

fn write_toks_register(state: &mut ExpansionState, index: u8, value: Vec<Token>, global: bool) {
    save_register(state, RegisterSlot::Toks(index), global);
    state.toks[index as usize] = value;
}

fn parse_box_spec(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<StoredBox> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let opening = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a box after \\setbox", position))?;
    let TokenKind::ControlWord(name) = opening.kind else {
        return Err(Error::at("expected a box after \\setbox", opening.position));
    };
    let kind = match effective_binding(&name, &state.bindings) {
        Binding::Builtin(target) if target == "hbox" => BoxKind::Horizontal,
        Binding::Builtin(target) if target == "vbox" => BoxKind::Vertical,
        Binding::Builtin(target) if target == "vtop" => BoxKind::VerticalTop,
        _ => {
            return Err(Error::at(
                "only \\hbox, \\vbox, and \\vtop are supported in \\setbox",
                opening.position,
            ));
        }
    };
    let vertical = kind.is_vertical();
    let explicit_width = if consume_keyword_if_present(input, state, expansions, "to", position)? {
        Some(scan_dimension(input, state, expansions, "box", position)?)
    } else {
        None
    };
    let body = read_balanced_tokens(input, position, "box")?;
    let mut content = TokenInput::from_tokens(body);
    let mut width = Scaled::ZERO;
    let mut height = Scaled::ZERO;
    let mut depth = Scaled::ZERO;
    let mut nodes = NodeList::new();
    while let Some(token) = content.pop_front() {
        match &token.kind {
            TokenKind::Character(character) => nodes.push(Node::Character(*character)),
            TokenKind::Space => nodes.push(Node::Space),
            TokenKind::ControlWord(name) => {
                let target = match effective_binding(name, &state.bindings) {
                    Binding::Builtin(target) => target,
                    _ => continue,
                };
                if target != "vrule" && target != "hrule" {
                    continue;
                }
                let (rule_width, rule_height, rule_depth) = parse_rule_spec(
                    &mut content,
                    state,
                    expansions,
                    target == "hrule",
                    token.position,
                )?;
                nodes.push(Node::Rule {
                    width: rule_width,
                    height: rule_height,
                    depth: rule_depth,
                });
                if vertical {
                    height = height.max(rule_height);
                    depth = depth.max(rule_depth);
                    width = width.max(rule_width);
                } else {
                    width += rule_width;
                    height = height.max(rule_height);
                    depth = depth.max(rule_depth);
                }
            }
            _ => {}
        }
    }
    Ok(StoredBox {
        kind,
        width: explicit_width.unwrap_or(width),
        height,
        depth,
        nodes,
    })
}

fn write_box_register(
    state: &mut ExpansionState,
    index: u8,
    value: Option<StoredBox>,
    global: bool,
) {
    save_register(state, RegisterSlot::Box(index), global);
    state.boxes[index as usize] = value;
}

fn read_box_dimension(state: &ExpansionState, index: u8, field: BoxDimensionField) -> Scaled {
    state.boxes[usize::from(index)]
        .as_ref()
        .map_or(Scaled::ZERO, |boxed| match field {
            BoxDimensionField::Width => boxed.width,
            BoxDimensionField::Height => boxed.height,
            BoxDimensionField::Depth => boxed.depth,
        })
}

fn write_box_dimension(
    state: &mut ExpansionState,
    index: u8,
    field: BoxDimensionField,
    value: Scaled,
    global: bool,
) {
    save_register(state, RegisterSlot::Box(index), global);
    let boxed = state.boxes[usize::from(index)].get_or_insert_with(|| StoredBox {
        kind: BoxKind::Horizontal,
        width: Scaled::ZERO,
        height: Scaled::ZERO,
        depth: Scaled::ZERO,
        nodes: NodeList::new(),
    });
    match field {
        BoxDimensionField::Width => boxed.width = value,
        BoxDimensionField::Height => boxed.height = value,
        BoxDimensionField::Depth => boxed.depth = value,
    }
}

fn scan_register_index(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<u8> {
    let value = scan_integer(input, state, expansions, command, position)?;
    if !(0..=255).contains(&value) {
        return Err(Error::at(
            format!("register number for \\{command} must be between 0 and 255"),
            position,
        ));
    }
    Ok(value as u8)
}

fn assign_count_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let index = scan_register_index(input, state, expansions, "count", position)?;
    assign_count_at(index, input, state, expansions, global, position)
}

fn assign_count_at(
    index: u8,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, "count", position)?;
    let value = i32::try_from(value).map_err(|_| {
        Error::at(
            "count register value is outside the supported range",
            position,
        )
    })?;
    write_count_register(state, index, value, global);
    Ok(())
}

fn assign_dimen_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let index = scan_register_index(input, state, expansions, "dimen", position)?;
    assign_dimen_at(index, input, state, expansions, global, position)
}

fn assign_dimen_at(
    index: u8,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    let value = scan_dimension(input, state, expansions, "dimen", position)?;
    write_dimen_register(state, index, value, global);
    Ok(())
}

fn consume_keyword_if_present(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    keyword: &str,
    position: Position,
) -> Result<bool> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let matches = keyword.chars().enumerate().all(|(offset, expected)| {
        matches!(
            input.get(offset).map(|token| &token.kind),
            Some(TokenKind::Character(actual)) if *actual == expected
        )
    });
    if !matches {
        return Ok(false);
    }
    for _ in keyword.chars() {
        input.pop_front();
    }
    Ok(true)
}

fn scan_internal_glue(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Option<OrderedGlue>> {
    let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
    else {
        return Ok(None);
    };
    let binding = effective_binding(name, &state.bindings);
    match binding {
        Binding::Skip(index) => {
            input.pop_front();
            Ok(Some(state.skips[index as usize]))
        }
        Binding::Builtin(target) if target == "skip" => {
            input.pop_front();
            let index = scan_register_index(input, state, expansions, "skip", position)?;
            Ok(Some(state.skips[index as usize]))
        }
        Binding::Builtin(target) if target == "lastskip" => {
            input.pop_front();
            Ok(Some(match state.last_node() {
                Some(LastNode::Glue(glue)) => *glue,
                _ => OrderedGlue::fixed(Scaled::ZERO),
            }))
        }
        Binding::Builtin(target) => {
            let Some(index) = extra_glue_index(&target) else {
                return Ok(None);
            };
            input.pop_front();
            Ok(Some(state.extra_glues[index]))
        }
        _ => Ok(None),
    }
}

fn scan_glue(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<OrderedGlue> {
    skip_scanned_spaces(input, state, expansions, position)?;
    if let Some(glue) = scan_internal_glue(input, state, expansions, position)? {
        return Ok(glue);
    }
    let width = scan_dimension(input, state, expansions, command, position)?;
    let (stretch, stretch_order) =
        if consume_keyword_if_present(input, state, expansions, "plus", position)? {
            scan_glue_component(input, state, expansions, command, position)?
        } else {
            (Scaled::ZERO, GlueOrder::Normal)
        };
    let (shrink, shrink_order) =
        if consume_keyword_if_present(input, state, expansions, "minus", position)? {
            scan_glue_component(input, state, expansions, command, position)?
        } else {
            (Scaled::ZERO, GlueOrder::Normal)
        };
    Ok(OrderedGlue::with_orders(
        width,
        stretch,
        normalize_glue_order(stretch, stretch_order),
        shrink,
        normalize_glue_order(shrink, shrink_order),
    ))
}

fn scan_glue_component(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<(Scaled, GlueOrder)> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let mut negative = false;
    if let Some(Token {
        kind: TokenKind::Character(sign),
        ..
    }) = input.front()
    {
        match sign {
            '+' => {
                input.pop_front();
            }
            '-' => {
                negative = true;
                input.pop_front();
            }
            _ => {}
        }
    }
    let (whole, fraction, unit) = scan_decimal_unit(input, state, expansions, command, position)?;
    let (numerator, denominator, order) = match &unit {
        ScannedUnit::Internal(dimension) => (dimension.raw() as i128, 1_i128, GlueOrder::Normal),
        ScannedUnit::Named(unit) if matches!(unit.as_str(), "em" | "ex") => (
            state.relative_unit(unit, position)?.raw() as i128,
            1_i128,
            GlueOrder::Normal,
        ),
        ScannedUnit::Named(unit) => match unit.as_str() {
            "fil" => (65_536_i128, 1_i128, GlueOrder::Fil),
            "fill" => (65_536, 1, GlueOrder::Fill),
            "filll" => (65_536, 1, GlueOrder::Filll),
            "sp" | "truesp" => (1, 1, GlueOrder::Normal),
            "pt" | "truept" => (65_536, 1, GlueOrder::Normal),
            "pc" | "truepc" => (786_432, 1, GlueOrder::Normal),
            "in" | "truein" => (65_536 * 7_227, 100, GlueOrder::Normal),
            "bp" | "truebp" => (65_536 * 7_227, 7_200, GlueOrder::Normal),
            "cm" | "truecm" => (65_536 * 7_227, 254, GlueOrder::Normal),
            "mm" | "truemm" => (65_536 * 7_227, 2_540, GlueOrder::Normal),
            "" => {
                return Err(Error::at(
                    format!(
                        "expected a unit after \\{command} (sp, pt, pc, in, bp, cm, mm, or fil)"
                    ),
                    position,
                ));
            }
            _ => {
                return Err(Error::at(
                    format!("unknown unit '{unit}' for \\{command}"),
                    position,
                ));
            }
        },
    };
    let raw = build_fixed(
        &whole,
        &fraction,
        numerator,
        denominator,
        negative,
        command,
        position,
    )?;
    let value = Scaled::from_sp(raw);
    skip_optional_dimension_space(input);
    Ok((value, normalize_glue_order(value, order)))
}

fn normalize_glue_order(value: Scaled, order: GlueOrder) -> GlueOrder {
    if value == Scaled::ZERO {
        GlueOrder::Normal
    } else {
        order
    }
}

fn scan_internal_muglue(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Option<MuGlue>> {
    let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
    else {
        return Ok(None);
    };
    match effective_binding(name, &state.bindings) {
        Binding::Muskip(index) => {
            input.pop_front();
            Ok(Some(state.muskip[index as usize]))
        }
        Binding::Builtin(target) if target == "muskip" => {
            input.pop_front();
            let index = scan_register_index(input, state, expansions, "muskip", position)?;
            Ok(Some(state.muskip[index as usize]))
        }
        Binding::Builtin(target) => {
            let Some(kind) = mu_skip_kind_from_name(&target) else {
                return Ok(None);
            };
            input.pop_front();
            Ok(Some(state.settings.math_spacing.get(kind)))
        }
        _ => Ok(None),
    }
}

fn scan_muglue(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<MuGlue> {
    skip_scanned_spaces(input, state, expansions, position)?;
    if let Some(glue) = scan_internal_muglue(input, state, expansions, position)? {
        return Ok(glue);
    }
    let width = scan_mu_dimension(input, state, expansions, command, position)?;
    let stretch = if consume_keyword_if_present(input, state, expansions, "plus", position)? {
        scan_mu_dimension(input, state, expansions, command, position)?
    } else {
        Mu::ZERO
    };
    let shrink = if consume_keyword_if_present(input, state, expansions, "minus", position)? {
        scan_mu_dimension(input, state, expansions, command, position)?
    } else {
        Mu::ZERO
    };
    Ok(MuGlue::new(width, stretch, shrink))
}

fn assign_skip_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let index = scan_register_index(input, state, expansions, "skip", position)?;
    assign_skip_at(index, input, state, expansions, global, position)
}

fn assign_skip_at(
    index: u8,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    let value = scan_glue(input, state, expansions, "skip", position)?;
    write_skip_register(state, index, value, global);
    Ok(())
}

fn assign_muskip_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let index = scan_register_index(input, state, expansions, "muskip", position)?;
    assign_muskip_at(index, input, state, expansions, global, position)
}

fn assign_muskip_at(
    index: u8,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_assignment_prefix(input);
    let value = scan_muglue(input, state, expansions, "muskip", position)?;
    write_muskip_register(state, index, value, global);
    Ok(())
}

fn assign_toks_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let index = scan_register_index(input, state, expansions, "toks", position)?;
    assign_toks_at(index, input, state, expansions, global, position)
}

fn assign_toks_at(
    index: u8,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    position: Position,
) -> Result<()> {
    let value = scan_token_list(input, state, expansions, "toks", position)?;
    write_toks_register(state, index, value, global);
    Ok(())
}

fn scan_token_list(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<Vec<Token>> {
    skip_assignment_prefix(input);
    skip_scanned_spaces(input, state, expansions, position)?;
    let binding = match input.front() {
        Some(Token {
            kind: TokenKind::ControlWord(name),
            ..
        }) => effective_binding(name, &state.bindings),
        _ => Binding::Undefined,
    };
    let tokens = match binding {
        Binding::Toks(source) => {
            input.pop_front();
            state.toks[usize::from(source)].clone()
        }
        Binding::Builtin(ref target) if target == "toks" => {
            input.pop_front();
            let source = scan_register_index(input, state, expansions, "toks", position)?;
            state.toks[usize::from(source)].clone()
        }
        Binding::Builtin(ref target) if TokenParameter::from_name(target).is_some() => {
            input.pop_front();
            let parameter = TokenParameter::from_name(target).expect("checked token parameter");
            state.token_parameters[parameter as usize]
                .clone()
                .unwrap_or_default()
        }
        Binding::Token(TokenKind::BeginGroup) => {
            let mut opening = input.pop_front().expect("checked token alias");
            opening.kind = TokenKind::BeginGroup;
            input.push_front(opening);
            read_balanced_tokens(input, position, command)?
        }
        _ => {
            if !matches!(input.front(), Some(token) if token.kind == TokenKind::BeginGroup) {
                return Err(Error::at(
                    format!("expected '{0}' or a token list after \\{command}", '{'),
                    position,
                ));
            }
            read_balanced_tokens(input, position, command)?
        }
    };
    Ok(tokens)
}

fn complete_assignment(
    input: &mut TokenInput<'_>,
    pending: &mut Option<Token>,
    position: Position,
) -> Result<()> {
    if let Some(token) = pending.take() {
        push_tokens_front(input, vec![token], position)?;
    }
    Ok(())
}

fn define_register(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    kind: RegisterKind,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_spaces(input);
    let target = input.pop_front().ok_or_else(|| {
        Error::at(
            format!(
                "expected a control word after \\{}def",
                register_kind_name(kind)
            ),
            position,
        )
    })?;
    let TokenKind::ControlWord(name) = target.kind else {
        return Err(Error::at(
            format!(
                "expected a control word after \\{}def",
                register_kind_name(kind)
            ),
            target.position,
        ));
    };
    skip_assignment_prefix(input);
    let command = format!("{}def", register_kind_name(kind));
    let index = scan_register_index(input, state, expansions, &command, position)?;
    let binding = match kind {
        RegisterKind::Count => Binding::Count(index),
        RegisterKind::Dimen => Binding::Dimen(index),
        RegisterKind::Skip => Binding::Skip(index),
        RegisterKind::Muskip => Binding::Muskip(index),
        RegisterKind::Toks => Binding::Toks(index),
    };
    bind_control_sequence(
        &mut state.bindings,
        &mut state.groups,
        name,
        binding,
        global,
    );
    Ok(())
}

fn register_kind_name(kind: RegisterKind) -> &'static str {
    match kind {
        RegisterKind::Count => "count",
        RegisterKind::Dimen => "dimen",
        RegisterKind::Skip => "skip",
        RegisterKind::Muskip => "muskip",
        RegisterKind::Toks => "toks",
    }
}

fn assign_parameter_command(
    parameter: Parameter,
    position: Position,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    skip_assignment_prefix(input);
    let name = parameter_name(parameter);
    if parameter_is_dimension(parameter) {
        let value = scan_dimension(input, state, expansions, name, position)?;
        set_dimension_parameter(state, parameter, value, global, sink, position)
    } else if parameter_is_glue(parameter) {
        let value = scan_glue(input, state, expansions, name, position)?;
        set_glue_parameter(state, parameter, value, global, sink)
    } else {
        let value = scan_integer(input, state, expansions, name, position)?;
        set_integer_parameter(state, parameter, value, global, sink, position)
    }
}

fn parse_skewchar_assignment(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<(String, Option<u8>)> {
    skip_spaces(input);
    expand_front(input, state, expansions, position)?;
    let token = input
        .pop_front()
        .ok_or_else(|| Error::at("\\skewchar requires a declared font", position))?;
    let TokenKind::ControlWord(alias) = token.kind else {
        return Err(Error::at(
            "\\skewchar requires a font control sequence",
            token.position,
        ));
    };
    let font = match effective_binding(&alias, &state.bindings) {
        Binding::Font { spec, .. } => spec.name,
        _ => {
            return Err(Error::at(
                format!("\\{alias} is not a declared font for \\skewchar"),
                token.position,
            ));
        }
    };
    skip_assignment_prefix(input);
    let value = scan_integer(input, state, expansions, "skewchar", position)?;
    if !(-1..=255).contains(&value) {
        return Err(Error::at("skewchar must be between -1 and 255", position));
    }
    Ok((font, (value >= 0).then_some(value as u8)))
}

fn parse_font_operand(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<FontSpec> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let token = input
        .pop_front()
        .ok_or_else(|| Error::at(format!("\\{command} requires a font"), position))?;
    let TokenKind::ControlWord(alias) = token.kind else {
        return Err(Error::at(
            format!("\\{command} requires a font control sequence"),
            token.position,
        ));
    };
    match effective_binding(&alias, &state.bindings) {
        Binding::Font { spec, .. } => Ok(spec),
        Binding::Builtin(target) if target == "font" && alias == "font" => {
            state.current_font.clone().ok_or_else(|| {
                Error::at(
                    format!("\\{command}\\font requires a selected font"),
                    token.position,
                )
            })
        }
        _ => Err(Error::at(
            format!("\\{alias} is not a declared font for \\{command}"),
            token.position,
        )),
    }
}

fn font_instance_key(spec: &FontSpec) -> String {
    format!(
        "{}|{}|{}",
        spec.name,
        spec.at.map_or(i64::MIN, Scaled::raw),
        spec.scale.map_or(i64::MIN, i64::from)
    )
}

fn fontdimen_value(
    state: &ExpansionState,
    spec: &FontSpec,
    index: u8,
    position: Position,
) -> Result<Scaled> {
    let key = font_instance_key(spec);
    if let Some(value) = state
        .font_dimens
        .get(&key)
        .and_then(|values| values.get(&index))
    {
        return Ok(*value);
    }
    let provider = state
        .font_metrics
        .as_ref()
        .ok_or_else(|| Error::at("\\fontdimen requires access to font metric data", position))?;
    provider
        .fontdimen(spec, index)
        .map_err(|message| Error::at(message, position))?
        .ok_or_else(|| {
            Error::at(
                format!("font '{}' has no fontdimen {index}", spec.name),
                position,
            )
        })
}

fn write_fontdimen(
    state: &mut ExpansionState,
    spec: FontSpec,
    index: u8,
    value: Scaled,
    _position: Position,
    sink: &mut dyn FnMut(Event) -> Result<()>,
) -> Result<()> {
    let key = font_instance_key(&spec);
    state
        .font_dimens
        .entry(key)
        .or_default()
        .insert(index, value);
    sink(Event::SetFontDimen {
        spec: Box::new(spec),
        index,
        value,
    })
}

fn parse_assignment_target(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<AssignmentTarget> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let token = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a register or parameter to modify", position))?;
    let TokenKind::ControlWord(name) = token.kind else {
        return Err(Error::at(
            "expected a register or parameter to modify",
            token.position,
        ));
    };
    match effective_binding(&name, &state.bindings) {
        Binding::Count(index) => Ok(AssignmentTarget::Count(index)),
        Binding::Dimen(index) => Ok(AssignmentTarget::Dimen(index)),
        Binding::Skip(index) => Ok(AssignmentTarget::Skip(index)),
        Binding::Muskip(index) => Ok(AssignmentTarget::Muskip(index)),
        Binding::Builtin(target) if target == "count" => Ok(AssignmentTarget::Count(
            scan_register_index(input, state, expansions, "count", position)?,
        )),
        Binding::Builtin(target) if target == "dimen" => Ok(AssignmentTarget::Dimen(
            scan_register_index(input, state, expansions, "dimen", position)?,
        )),
        Binding::Builtin(target) if target == "skip" => Ok(AssignmentTarget::Skip(
            scan_register_index(input, state, expansions, "skip", position)?,
        )),
        Binding::Builtin(target) if target == "muskip" => Ok(AssignmentTarget::Muskip(
            scan_register_index(input, state, expansions, "muskip", position)?,
        )),
        Binding::Builtin(target) if target == "fontdimen" => {
            let index = scan_integer(input, state, expansions, "fontdimen", position)?;
            let index = u8::try_from(index)
                .ok()
                .filter(|index| *index >= 1)
                .ok_or_else(|| Error::at("fontdimen index must be between 1 and 255", position))?;
            let spec = parse_font_operand(input, state, expansions, "fontdimen", position)?;
            Ok(AssignmentTarget::FontDimen { spec, index })
        }
        Binding::Builtin(target) if matches!(target.as_str(), "wd" | "ht" | "dp") => {
            let field = match target.as_str() {
                "wd" => BoxDimensionField::Width,
                "ht" => BoxDimensionField::Height,
                "dp" => BoxDimensionField::Depth,
                _ => unreachable!(),
            };
            let index = scan_register_index(input, state, expansions, &target, position)?;
            Ok(AssignmentTarget::BoxDimension { index, field })
        }
        Binding::Builtin(target) if mu_skip_kind_from_name(&target).is_some() => {
            Ok(AssignmentTarget::MuSkip(
                mu_skip_kind_from_name(&target).expect("mu-skip name was checked"),
            ))
        }
        Binding::Builtin(target) => {
            if let Some(extra) = extra_parameter_from_name(&target) {
                Ok(AssignmentTarget::Extra(extra))
            } else {
                parameter_from_name(&target)
                    .map(AssignmentTarget::Parameter)
                    .ok_or_else(|| {
                        Error::at(
                            format!(
                                "\\{target} is not a register or parameter that can be modified"
                            ),
                            token.position,
                        )
                    })
            }
        }
        _ => Err(Error::at(
            format!("\\{name} is not a register or parameter that can be modified"),
            token.position,
        )),
    }
}

fn compute_arithmetic(op: ArithmeticOp, left: i64, right: i64, position: Position) -> Result<i64> {
    let result = match op {
        ArithmeticOp::Advance => left.checked_add(right),
        ArithmeticOp::Multiply => left.checked_mul(right),
        ArithmeticOp::Divide if right == 0 => {
            return Err(Error::at("arithmetic division by zero", position));
        }
        ArithmeticOp::Divide => left.checked_div(right),
    };
    result.ok_or_else(|| Error::at("arithmetic result is outside the supported range", position))
}

fn scale_glue(
    op: ArithmeticOp,
    current: OrderedGlue,
    operand: i64,
    position: Position,
) -> Result<OrderedGlue> {
    let stretch = Scaled::from_sp(compute_arithmetic(
        op,
        current.stretch.raw(),
        operand,
        position,
    )?);
    let shrink = Scaled::from_sp(compute_arithmetic(
        op,
        current.shrink.raw(),
        operand,
        position,
    )?);
    Ok(OrderedGlue::with_orders(
        Scaled::from_sp(compute_arithmetic(
            op,
            current.width.raw(),
            operand,
            position,
        )?),
        stretch,
        normalize_glue_order(stretch, current.stretch_order),
        shrink,
        normalize_glue_order(shrink, current.shrink_order),
    ))
}

#[allow(clippy::too_many_arguments)]
fn apply_arithmetic(
    op: ArithmeticOp,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    math: &mut Option<MathState>,
    global: bool,
    sink: &mut dyn FnMut(Event) -> Result<()>,
    position: Position,
) -> Result<()> {
    let target = parse_assignment_target(input, state, expansions, position)?;
    let _ = consume_keyword_if_present(input, state, expansions, "by", position)?;
    let command = match op {
        ArithmeticOp::Advance => "advance",
        ArithmeticOp::Multiply => "multiply",
        ArithmeticOp::Divide => "divide",
    };
    match target {
        AssignmentTarget::Count(index) => {
            let operand = scan_integer(input, state, expansions, command, position)?;
            let result = compute_arithmetic(
                op,
                i64::from(state.counts[index as usize]),
                operand,
                position,
            )?;
            let value = i32::try_from(result).map_err(|_| {
                Error::at(
                    "count register result is outside the supported range",
                    position,
                )
            })?;
            write_count_register(state, index, value, global);
        }
        AssignmentTarget::Dimen(index) => {
            let current = state.dimens[index as usize].raw();
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_dimension(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand.raw(), position)?
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand, position)?
                }
            };
            write_dimen_register(state, index, Scaled::from_sp(result), global);
        }
        AssignmentTarget::BoxDimension { index, field } => {
            let current = read_box_dimension(state, index, field).raw();
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_dimension(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand.raw(), position)?
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand, position)?
                }
            };
            write_box_dimension(state, index, field, Scaled::from_sp(result), global);
        }
        AssignmentTarget::FontDimen { spec, index } => {
            let current = fontdimen_value(state, &spec, index, position)?.raw();
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_dimension(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand.raw(), position)?
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand, position)?
                }
            };
            write_fontdimen(state, spec, index, Scaled::from_sp(result), position, sink)?;
        }
        AssignmentTarget::Skip(index) => {
            let current = state.skips[index as usize];
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_glue(input, state, expansions, command, position)?;
                    current.adding(operand)
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    scale_glue(op, current, operand, position)?
                }
            };
            write_skip_register(state, index, result, global);
        }
        AssignmentTarget::Muskip(index) => {
            let current = state.muskip[index as usize];
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_muglue(input, state, expansions, command, position)?;
                    MuGlue::new(
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.width.raw(),
                            operand.width.raw(),
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.stretch.raw(),
                            operand.stretch.raw(),
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.shrink.raw(),
                            operand.shrink.raw(),
                            position,
                        )?),
                    )
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    MuGlue::new(
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.width.raw(),
                            operand,
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.stretch.raw(),
                            operand,
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.shrink.raw(),
                            operand,
                            position,
                        )?),
                    )
                }
            };
            write_muskip_register(state, index, result, global);
        }
        AssignmentTarget::MuSkip(kind) => {
            let current = state.settings.math_spacing.get(kind);
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_muglue(input, state, expansions, command, position)?;
                    MuGlue::new(
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.width.raw(),
                            operand.width.raw(),
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.stretch.raw(),
                            operand.stretch.raw(),
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.shrink.raw(),
                            operand.shrink.raw(),
                            position,
                        )?),
                    )
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    MuGlue::new(
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.width.raw(),
                            operand,
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.stretch.raw(),
                            operand,
                            position,
                        )?),
                        Mu::from_raw(compute_arithmetic(
                            op,
                            current.shrink.raw(),
                            operand,
                            position,
                        )?),
                    )
                }
            };
            assign_mu_skip_parameter(state, math, kind, result, global, sink)?;
        }
        AssignmentTarget::Parameter(parameter) if parameter_is_dimension(parameter) => {
            let current = read_dimension_parameter(&state.settings, parameter).raw();
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_dimension(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand.raw(), position)?
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand, position)?
                }
            };
            set_dimension_parameter(
                state,
                parameter,
                Scaled::from_sp(result),
                global,
                sink,
                position,
            )?;
        }
        AssignmentTarget::Parameter(parameter) if parameter_is_glue(parameter) => {
            let current = read_glue_parameter(state, parameter);
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_glue(input, state, expansions, command, position)?;
                    current.adding(operand)
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    scale_glue(op, current, operand, position)?
                }
            };
            set_glue_parameter(state, parameter, result, global, sink)?;
        }
        AssignmentTarget::Parameter(parameter) => {
            let operand = scan_integer(input, state, expansions, command, position)?;
            let current = if parameter == Parameter::Language {
                i64::from(state.language)
            } else {
                read_integer_parameter(&state.settings, parameter)
            };
            let result = compute_arithmetic(op, current, operand, position)?;
            set_integer_parameter(state, parameter, result, global, sink, position)?;
        }
        AssignmentTarget::Extra(ExtraParameter::Integer(index)) => {
            let command = EXTRA_INTEGER_NAMES[index].0;
            if matches!(command, "badness" | "inputlineno") {
                return Err(Error::at(format!("\\{command} is read-only"), position));
            }
            let operand = scan_integer(input, state, expansions, command, position)?;
            let result = compute_arithmetic(
                op,
                i64::from(state.extra_integers[index]),
                operand,
                position,
            )?;
            let value = i32::try_from(result).map_err(|_| {
                Error::at(
                    "extra integer parameter is outside the supported range",
                    position,
                )
            })?;
            validate_extra_integer(command, value, position)?;
            write_extra_integer(state, index, value, global);
            if command == "endlinechar" {
                input.set_endlinechar(value, global);
            }
            if command == "delimiterfactor" {
                sink(Event::SetDelimiterFactor(value))?;
            }
            if command == "mag" {
                validate_mag(value, position)?;
                sink(Event::SetMag {
                    value: u32::try_from(value).expect("validated magnification fits in u32"),
                    global,
                })?;
            }
            if command == "hangafter" {
                sink(Event::SetHangAfter(value))?;
            }
            if command == "hbadness" {
                sink(Event::SetHBadness(value))?;
            }
            if command == "vbadness" {
                sink(Event::SetVBadness(value))?;
            }
            if command == "defaulthyphenchar" {
                sink(Event::SetDefaultHyphenChar(
                    (value >= 0).then_some(value as u8),
                ))?;
            }
            if command == "defaultskewchar" {
                sink(Event::SetDefaultSkewChar(
                    (value >= 0).then_some(value as u8),
                ))?;
            }
        }
        AssignmentTarget::Extra(ExtraParameter::Dimen(index)) => {
            let current = state.extra_dimens[index].raw();
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_dimension(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand.raw(), position)?
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    compute_arithmetic(op, current, operand, position)?
                }
            };
            let value = Scaled::from_sp(result);
            write_extra_dimen(state, index, value, global);
            emit_extra_dimen_event(EXTRA_DIMEN_NAMES[index], value, sink)?;
        }
        AssignmentTarget::Extra(ExtraParameter::Glue(index)) => {
            let current = state.extra_glues[index];
            let result = match op {
                ArithmeticOp::Advance => {
                    let operand = scan_glue(input, state, expansions, command, position)?;
                    current.adding(operand)
                }
                ArithmeticOp::Multiply | ArithmeticOp::Divide => {
                    let operand = scan_integer(input, state, expansions, command, position)?;
                    scale_glue(op, current, operand, position)?
                }
            };
            write_extra_glue(state, index, result, global);
            emit_extra_glue_event(EXTRA_GLUE_NAMES[index], result, sink)?;
        }
    }
    Ok(())
}

fn expand_the(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Expansion> {
    expand_front(input, state, expansions, position)?;
    let token = input
        .pop_front()
        .ok_or_else(|| Error::at("\\the requires an internal quantity", position))?;
    let TokenKind::ControlWord(name) = token.kind else {
        return Err(Error::at(
            "\\the requires an internal quantity",
            token.position,
        ));
    };
    match effective_binding(&name, &state.bindings) {
        Binding::Count(index) => Ok(Expansion::unprotected(literal_tokens(
            &state.counts[index as usize].to_string(),
            position,
        ))),
        Binding::Dimen(index) => Ok(Expansion::unprotected(literal_tokens(
            &format_scaled(state.dimens[index as usize]),
            position,
        ))),
        Binding::Skip(index) => Ok(Expansion::unprotected(literal_tokens(
            &format_glue(state.skips[index as usize]),
            position,
        ))),
        Binding::Muskip(index) => Ok(Expansion::unprotected(literal_tokens(
            &format_muglue(state.muskip[index as usize]),
            position,
        ))),
        Binding::Toks(index) => {
            let tokens = state.toks[index as usize].clone();
            if state.definition_depth > 0 {
                Ok(Expansion::protected(tokens))
            } else {
                Ok(Expansion::unprotected(tokens))
            }
        }
        Binding::Builtin(target) if target == "count" => {
            let index = scan_register_index(input, state, expansions, "count", position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &state.counts[index as usize].to_string(),
                position,
            )))
        }
        Binding::Builtin(target) if target == "dimen" => {
            let index = scan_register_index(input, state, expansions, "dimen", position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &format_scaled(state.dimens[index as usize]),
                position,
            )))
        }
        Binding::Builtin(target) if target == "skip" => {
            let index = scan_register_index(input, state, expansions, "skip", position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &format_glue(state.skips[index as usize]),
                position,
            )))
        }
        Binding::Builtin(target) if target == "muskip" => {
            let index = scan_register_index(input, state, expansions, "muskip", position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &format_muglue(state.muskip[index as usize]),
                position,
            )))
        }
        Binding::Builtin(target) if target == "toks" => {
            let index = scan_register_index(input, state, expansions, "toks", position)?;
            let tokens = state.toks[index as usize].clone();
            if state.definition_depth > 0 {
                Ok(Expansion::protected(tokens))
            } else {
                Ok(Expansion::unprotected(tokens))
            }
        }
        Binding::Builtin(target) if target == "fontdimen" => {
            let index = scan_integer(input, state, expansions, "fontdimen", position)?;
            let index = u8::try_from(index)
                .ok()
                .filter(|index| *index >= 1)
                .ok_or_else(|| Error::at("fontdimen index must be between 1 and 255", position))?;
            let spec = parse_font_operand(input, state, expansions, "fontdimen", position)?;
            let value = fontdimen_value(state, &spec, index, position)?;
            Ok(Expansion::unprotected(literal_tokens(
                &format_scaled(value),
                position,
            )))
        }
        Binding::Builtin(target) if target == "hyphenchar" => {
            let spec = parse_font_operand(input, state, expansions, "hyphenchar", position)?;
            let value = match state.hyphen_chars.get(&spec.name) {
                Some(Some(value)) => i64::from(*value),
                Some(None) => -1,
                None => extra_integer_index("defaulthyphenchar")
                    .map_or(45, |index| i64::from(state.extra_integers[index]))
                    .clamp(-1, 255),
            };
            Ok(Expansion::unprotected(literal_tokens(
                &value.to_string(),
                position,
            )))
        }
        Binding::Builtin(target) => {
            if target == "lastskip" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_glue(match state.last_node() {
                        Some(LastNode::Glue(glue)) => *glue,
                        _ => OrderedGlue::fixed(Scaled::ZERO),
                    }),
                    position,
                )));
            }
            if target == "lastkern" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_scaled(match state.last_node() {
                        Some(LastNode::Kern(value)) => *value,
                        _ => Scaled::ZERO,
                    }),
                    position,
                )));
            }
            if target == "lastpenalty" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &match state.last_node() {
                        Some(LastNode::Penalty(value)) => *value,
                        _ => 0,
                    }
                    .to_string(),
                    position,
                )));
            }
            if target == "lastnodetype" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &state
                        .last_node()
                        .map_or(-1, LastNode::node_type)
                        .to_string(),
                    position,
                )));
            }
            if matches!(
                target.as_str(),
                "catcode" | "mathcode" | "sfcode" | "delcode" | "uccode" | "lccode"
            ) {
                let index = scan_integer(input, state, expansions, &target, position)?;
                let index = u8::try_from(index).ok().ok_or_else(|| {
                    Error::at(
                        format!("{target} character must be between 0 and 255"),
                        position,
                    )
                })?;
                let value = match target.as_str() {
                    "catcode" => i64::from(input.catcode(index)),
                    "mathcode" => i64::from(state.mathcodes[usize::from(index)]),
                    "sfcode" => i64::from(read_character_code(
                        state,
                        CharacterCodeTable::SpaceFactor,
                        index,
                    )),
                    "delcode" => {
                        let value =
                            read_character_code(state, CharacterCodeTable::Delimiter, index);
                        if value == u32::MAX {
                            -1
                        } else {
                            i64::from(value)
                        }
                    }
                    "uccode" => i64::from(read_character_code(
                        state,
                        CharacterCodeTable::Uppercase,
                        index,
                    )),
                    "lccode" => i64::from(read_character_code(
                        state,
                        CharacterCodeTable::Lowercase,
                        index,
                    )),
                    _ => unreachable!(),
                };
                return Ok(Expansion::unprotected(literal_tokens(
                    &value.to_string(),
                    position,
                )));
            }
            if target == "skewchar" {
                skip_spaces(input);
                expand_front(input, state, expansions, position)?;
                let font_token = input.pop_front().ok_or_else(|| {
                    Error::at("\\the\\skewchar requires a declared font", position)
                })?;
                let TokenKind::ControlWord(alias) = font_token.kind else {
                    return Err(Error::at(
                        "\\the\\skewchar requires a font control sequence",
                        font_token.position,
                    ));
                };
                let Binding::Font { spec, .. } = effective_binding(&alias, &state.bindings) else {
                    return Err(Error::at(
                        format!("\\{alias} is not a declared font for \\skewchar"),
                        font_token.position,
                    ));
                };
                let value = match state.skew_chars.get(&spec.name) {
                    None => 0,
                    Some(None) => -1,
                    Some(Some(value)) => i64::from(*value),
                };
                return Ok(Expansion::unprotected(literal_tokens(
                    &value.to_string(),
                    position,
                )));
            }
            if target == "inputlineno" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &input.current_line().to_string(),
                    position,
                )));
            }
            if target == "jobname" {
                return Ok(Expansion::unprotected(literal_tokens(
                    &state.jobname(),
                    position,
                )));
            }
            if matches!(target.as_str(), "wd" | "ht" | "dp") {
                let index = scan_register_index(input, state, expansions, &target, position)?;
                let value =
                    state.boxes[usize::from(index)]
                        .as_ref()
                        .map_or(Scaled::ZERO, |boxed| match target.as_str() {
                            "wd" => boxed.width,
                            "ht" => boxed.height,
                            "dp" => boxed.depth,
                            _ => unreachable!(),
                        });
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_scaled(value),
                    position,
                )));
            }
            if let Some(kind) = mu_skip_kind_from_name(&target) {
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_muglue(state.settings.math_spacing.get(kind)),
                    position,
                )));
            }
            if let Some(index) = extra_integer_index(&target) {
                state.query_integer(&target, position)?;
                return Ok(Expansion::unprotected(literal_tokens(
                    &state.extra_integers[index].to_string(),
                    position,
                )));
            }
            if let Some(index) = extra_dimen_index(&target) {
                state.query_dimension(&target, position)?;
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_scaled(state.extra_dimens[index]),
                    position,
                )));
            }
            if let Some(index) = extra_glue_index(&target) {
                return Ok(Expansion::unprotected(literal_tokens(
                    &format_glue(state.extra_glues[index]),
                    position,
                )));
            }
            if let Some(parameter) = TokenParameter::from_name(&target) {
                let tokens = state.token_parameters[parameter as usize]
                    .clone()
                    .unwrap_or_default();
                return Ok(if state.definition_depth > 0 {
                    Expansion::protected(tokens)
                } else {
                    Expansion::unprotected(tokens)
                });
            }
            let Some(parameter) = parameter_from_name(&target) else {
                return Err(Error::at(
                    format!(
                        "\\the currently supports only count, dimen, skip, muskip, and toks registers, not \\{target}"
                    ),
                    token.position,
                ));
            };
            if parameter_is_dimension(parameter) {
                Ok(Expansion::unprotected(literal_tokens(
                    &format_scaled(read_dimension_parameter(&state.settings, parameter)),
                    position,
                )))
            } else if parameter_is_glue(parameter) {
                Ok(Expansion::unprotected(literal_tokens(
                    &format_glue(read_glue_parameter(state, parameter)),
                    position,
                )))
            } else {
                let value = if parameter == Parameter::Language {
                    i64::from(state.language)
                } else {
                    read_integer_parameter(&state.settings, parameter)
                };
                Ok(Expansion::unprotected(literal_tokens(
                    &value.to_string(),
                    position,
                )))
            }
        }
        _ => Err(Error::at(
            format!("\\{name} is not an internal count, dimen, skip, muskip, or toks quantity"),
            token.position,
        )),
    }
}

fn format_glue(glue: OrderedGlue) -> String {
    let mut text = format_scaled(glue.width);
    if glue.stretch != Scaled::ZERO || glue.stretch_order != GlueOrder::Normal {
        text.push_str(" plus ");
        text.push_str(&format_glue_component(glue.stretch, glue.stretch_order));
    }
    if glue.shrink != Scaled::ZERO || glue.shrink_order != GlueOrder::Normal {
        text.push_str(" minus ");
        text.push_str(&format_glue_component(glue.shrink, glue.shrink_order));
    }
    text
}

fn format_glue_component(value: Scaled, order: GlueOrder) -> String {
    match order.unit() {
        Some(unit) => format_fixed(value.raw(), unit),
        None => format_scaled(value),
    }
}

fn format_muglue(glue: MuGlue) -> String {
    let mut text = format_mu(glue.width);
    if glue.stretch != Mu::ZERO {
        text.push_str(" plus ");
        text.push_str(&format_mu(glue.stretch));
    }
    if glue.shrink != Mu::ZERO {
        text.push_str(" minus ");
        text.push_str(&format_mu(glue.shrink));
    }
    text
}

fn format_mu(value: Mu) -> String {
    format_fixed(value.raw(), "mu")
}

fn format_scaled(value: Scaled) -> String {
    format_fixed(value.raw(), "pt")
}

fn format_fixed(raw: i64, unit: &str) -> String {
    let sp = raw;
    let magnitude = i128::from(sp.unsigned_abs());
    let hundred_thousandths = (magnitude * 100_000 + 32_768) / 65_536;
    let whole = hundred_thousandths / 100_000;
    let fraction = hundred_thousandths % 100_000;
    let mut fraction = format!("{fraction:05}");
    while fraction.ends_with('0') {
        fraction.pop();
    }
    if fraction.is_empty() {
        fraction.push('0');
    }
    let sign = if sp < 0 { "-" } else { "" };
    format!("{sign}{whole}.{fraction}{unit}")
}

fn binding_for_token(
    source: &Token,
    bindings: &HashMap<String, Binding>,
    _command: &str,
) -> Result<Binding> {
    Ok(match &source.kind {
        TokenKind::ControlWord(name) => effective_binding(name, bindings),
        TokenKind::Character(character) if source.catcode == 13 => {
            effective_binding(&active_key(*character), bindings)
        }
        TokenKind::Character(character) => Binding::Character {
            character: *character,
            catcode: source.catcode,
        },
        TokenKind::ControlSymbol(symbol) => bindings
            .get(&control_symbol_key(*symbol))
            .cloned()
            .unwrap_or(Binding::ControlSymbol(*symbol)),
        _ => Binding::Token(source.kind.clone()),
    })
}

fn token_kind_catcode(kind: &TokenKind) -> u8 {
    match kind {
        TokenKind::ControlWord(_) | TokenKind::ControlSymbol(_) => 16,
        TokenKind::Character(_) => 12,
        TokenKind::Space => 10,
        TokenKind::Paragraph => 5,
        TokenKind::MathShift => 3,
        TokenKind::Superscript => 7,
        TokenKind::Subscript => 8,
        TokenKind::BeginGroup => 1,
        TokenKind::EndGroup => 2,
    }
}

fn control_target_name(token: &Token) -> Option<String> {
    match &token.kind {
        TokenKind::ControlWord(name) => Some(name.clone()),
        TokenKind::Character(character) if token.catcode == 13 => Some(active_key(*character)),
        TokenKind::ControlSymbol(symbol) => Some(control_symbol_key(*symbol)),
        _ => None,
    }
}

fn handle_futurelet(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    global: bool,
    position: Position,
) -> Result<()> {
    skip_spaces(input);
    let target = input
        .pop_front()
        .ok_or_else(|| Error::at("\\futurelet requires a target control word", position))?;
    let TokenKind::ControlWord(target_name) = target.kind else {
        return Err(Error::at(
            "\\futurelet requires a target control word",
            target.position,
        ));
    };
    let first = input
        .pop_front()
        .ok_or_else(|| Error::at("\\futurelet requires a token and its lookahead", position))?;
    let lookahead = input
        .pop_front()
        .ok_or_else(|| Error::at("\\futurelet requires a token and its lookahead", position))?;
    let binding = binding_for_token(&lookahead, &state.bindings, "futurelet")?;
    bind_control_sequence(
        &mut state.bindings,
        &mut state.groups,
        target_name,
        binding,
        global,
    );
    push_tokens_front(input, vec![first, lookahead], position)
}

fn convert_token_case(tokens: Vec<Token>, codes: &[u8; 256]) -> Vec<Token> {
    tokens
        .into_iter()
        .map(|mut token| {
            token.protected = false;
            if let TokenKind::Character(character) = &mut token.kind {
                let converted = codes[*character as usize];
                if converted != 0 {
                    *character = char::from(converted);
                }
            }
            token
        })
        .collect()
}

fn parse_let(
    input: &mut TokenInput<'_>,
    command_position: Position,
    bindings: &HashMap<String, Binding>,
) -> Result<(String, Binding)> {
    skip_spaces(input);
    let target = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a control sequence after \\let", command_position))?;
    let Some(target_name) = control_target_name(&target) else {
        return Err(Error::at(
            "expected a control sequence after \\let",
            target.position,
        ));
    };
    skip_assignment_prefix(input);
    let source = input
        .pop_front()
        .ok_or_else(|| Error::at("missing control sequence after \\let", command_position))?;
    let binding = binding_for_token(&source, bindings, "let")?;
    Ok((target_name, binding))
}

enum BranchOutcome {
    Else,
    Fi,
}

fn is_conditional_start(name: &str) -> bool {
    matches!(
        name,
        "if" | "ifcase"
            | "ifcat"
            | "ifcsname"
            | "ifdefined"
            | "ifdim"
            | "ifeof"
            | "iffalse"
            | "iffontchar"
            | "ifhbox"
            | "ifhmode"
            | "ifincsname"
            | "ifinner"
            | "ifmmode"
            | "ifnum"
            | "ifodd"
            | "ifpdfabsdim"
            | "ifpdfabsnum"
            | "ifpdfprimitive"
            | "iftrue"
            | "ifvbox"
            | "ifvmode"
            | "ifvoid"
            | "ifx"
    )
}

fn evaluate_condition(
    command: &str,
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    mode: Mode,
    position: Position,
) -> Result<Option<bool>> {
    let value = match command {
        "iftrue" => true,
        "iffalse" => false,
        "ifdefined" => {
            skip_spaces(input);
            let token = input
                .pop_front()
                .ok_or_else(|| Error::at("\\ifdefined requires a control sequence", position))?;
            let TokenKind::ControlWord(name) = token.kind else {
                return Err(Error::at(
                    "\\ifdefined requires a control sequence",
                    token.position,
                ));
            };
            is_defined(&name, &state.bindings)
        }
        "ifcsname" => {
            let name = scan_csname_name(input, state, expansions, position)?;
            is_defined(&name, &state.bindings)
        }
        "ifx" => {
            let first = input
                .pop_front()
                .ok_or_else(|| Error::at("\\ifx requires two tokens", position))?;
            let second = input
                .pop_front()
                .ok_or_else(|| Error::at("\\ifx requires two tokens", position))?;
            tokens_have_equal_meaning(&first, &second, &state.bindings)
        }
        "if" => {
            let first = read_condition_operand(input, state, expansions, position)?;
            let second = read_condition_operand(input, state, expansions, position)?;
            meaning_tokens_equal(&first, &second)
        }
        "ifcat" => {
            let first = read_condition_operand(input, state, expansions, position)?;
            let second = read_condition_operand(input, state, expansions, position)?;
            meaning_category(&first) == meaning_category(&second)
        }
        "ifnum" => {
            let left = scan_integer(input, state, expansions, "ifnum", position)?;
            let relation = scan_relation(input, state, expansions, "ifnum", position)?;
            let right = scan_integer(input, state, expansions, "ifnum", position)?;
            compare_integers(left, right, relation)
        }
        "ifdim" => {
            let left = scan_dimension(input, state, expansions, "ifdim", position)?;
            let relation = scan_relation(input, state, expansions, "ifdim", position)?;
            let right = scan_dimension(input, state, expansions, "ifdim", position)?;
            compare_ordered(left.raw(), right.raw(), relation)
        }
        "ifodd" => {
            let value = scan_integer(input, state, expansions, "ifodd", position)?;
            value & 1 != 0
        }
        "ifvoid" | "ifhbox" | "ifvbox" => {
            let index = scan_register_index(input, state, expansions, command, position)?;
            match (command, &state.boxes[usize::from(index)]) {
                ("ifvoid", None) => true,
                ("ifvoid", Some(_)) => false,
                ("ifhbox", Some(boxed)) => boxed.kind.is_horizontal(),
                ("ifvbox", Some(boxed)) => boxed.kind.is_vertical(),
                ("ifhbox" | "ifvbox", None) => false,
                _ => unreachable!(),
            }
        }
        "ifeof" => {
            let file = scan_integer(input, state, expansions, "ifeof", position)?;
            if !(0..=15).contains(&file) {
                return Err(Error::at(
                    "\\ifeof file number must be between 0 and 15",
                    position,
                ));
            }
            state.input_eof[usize::try_from(file).expect("validated stream number")]
        }
        "ifhmode" => mode.is_horizontal(),
        "ifvmode" => mode.is_vertical(),
        "ifmmode" => mode.is_math(),
        "ifinner" => mode.is_inner(),
        "unless" => {
            skip_spaces(input);
            let token = input
                .pop_front()
                .ok_or_else(|| Error::at("\\unless requires a conditional", position))?;
            let TokenKind::ControlWord(name) = token.kind else {
                return Err(Error::at("\\unless requires a conditional", token.position));
            };
            let Some(value) =
                evaluate_condition(&name, input, state, expansions, mode, token.position)?
            else {
                return Err(Error::at(
                    format!("\\unless cannot negate \\{name} yet"),
                    token.position,
                ));
            };
            !value
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn scan_relation(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<std::cmp::Ordering> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let token = input.pop_front().ok_or_else(|| {
        Error::at(
            format!("expected <, =, or > after \\{command} operand"),
            position,
        )
    })?;
    match token.kind {
        TokenKind::Character('<') => Ok(std::cmp::Ordering::Less),
        TokenKind::Character('=') => Ok(std::cmp::Ordering::Equal),
        TokenKind::Character('>') => Ok(std::cmp::Ordering::Greater),
        _ => Err(Error::at(
            format!("expected <, =, or > after \\{command} operand"),
            token.position,
        )),
    }
}

fn compare_integers(left: i64, right: i64, relation: std::cmp::Ordering) -> bool {
    compare_ordered(left, right, relation)
}

fn compare_ordered<T: Ord>(left: T, right: T, relation: std::cmp::Ordering) -> bool {
    left.cmp(&right) == relation
}

enum MeaningToken {
    Binding(Binding),
    Character { character: char, catcode: u8 },
    ControlSymbol(char),
    Token(TokenKind),
}

fn token_meaning(token: &Token, bindings: &HashMap<String, Binding>) -> MeaningToken {
    match &token.kind {
        TokenKind::ControlWord(name) => meaning_from_binding(effective_binding(name, bindings)),
        TokenKind::Character(character) if token.catcode == 13 => {
            meaning_from_binding(effective_binding(&active_key(*character), bindings))
        }
        TokenKind::Character(character) => MeaningToken::Character {
            character: *character,
            catcode: token.catcode,
        },
        TokenKind::ControlSymbol(symbol) => bindings
            .get(&control_symbol_key(*symbol))
            .cloned()
            .map_or(MeaningToken::ControlSymbol(*symbol), meaning_from_binding),
        TokenKind::Space => MeaningToken::Character {
            character: ' ',
            catcode: 10,
        },
        TokenKind::Paragraph => meaning_from_binding(effective_binding("par", bindings)),
        other => MeaningToken::Token(other.clone()),
    }
}

fn meaning_from_binding(binding: Binding) -> MeaningToken {
    match binding {
        Binding::Character { character, catcode } => MeaningToken::Character { character, catcode },
        Binding::ControlSymbol(symbol) => MeaningToken::ControlSymbol(symbol),
        Binding::Token(kind) => MeaningToken::Token(kind),
        other => MeaningToken::Binding(other),
    }
}

fn meaning_category(meaning: &MeaningToken) -> u8 {
    match meaning {
        MeaningToken::Binding(_) | MeaningToken::ControlSymbol(_) => 16,
        MeaningToken::Character { catcode, .. } => *catcode,
        MeaningToken::Token(kind) => token_kind_catcode(kind),
    }
}

fn meaning_tokens_equal(first: &MeaningToken, second: &MeaningToken) -> bool {
    match (first, second) {
        (
            MeaningToken::Character {
                character: left,
                catcode: left_catcode,
            },
            MeaningToken::Character {
                character: right,
                catcode: right_catcode,
            },
        ) => left == right && left_catcode == right_catcode,
        (MeaningToken::ControlSymbol(left), MeaningToken::ControlSymbol(right)) => left == right,
        (MeaningToken::Token(left), MeaningToken::Token(right)) => left == right,
        (MeaningToken::Binding(left), MeaningToken::Binding(right)) => {
            binding_meanings_equal(left, right)
        }
        _ => false,
    }
}

fn binding_meanings_equal(left: &Binding, right: &Binding) -> bool {
    match (left, right) {
        (Binding::Macro(left), Binding::Macro(right)) => {
            left.long == right.long
                && left.outer == right.outer
                && left.protected == right.protected
                && token_lists_equal(&left.leading, &right.leading)
                && left.parameters.len() == right.parameters.len()
                && left
                    .parameters
                    .iter()
                    .zip(&right.parameters)
                    .all(|(left, right)| token_lists_equal(left, right))
                && token_lists_equal(&left.body, &right.body)
        }
        (Binding::Font { spec: left, .. }, Binding::Font { spec: right, .. }) => left == right,
        _ => left == right,
    }
}

fn token_lists_equal(left: &[Token], right: &[Token]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| left.kind == right.kind && left.catcode == right.catcode)
}

/// Reads one `\if`/`\ifcat` operand, expanding tokens until an unexpandable
/// one is reached. Any unconsumed expansion tokens stay in the input stream.
fn read_condition_operand(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<MeaningToken> {
    loop {
        let mut token = input
            .pop_front()
            .ok_or_else(|| Error::at("conditional requires two following tokens", position))?;
        if let TokenKind::ControlWord(name) = &token.kind
            && let Some(Binding::Token(kind)) = state.bindings.get(name)
        {
            token.catcode = token_kind_catcode(kind);
            token.kind = kind.clone();
        }
        if token.protected || !is_expandable_token(&token, state) {
            return Ok(token_meaning(&token, &state.bindings));
        }
        let expansion = expand_one_step(token, input, state, expansions)?;
        let tokens = expansion
            .tokens
            .into_iter()
            .map(|expanded| {
                let mut token = expanded.token;
                token.protected = expanded.protected;
                token
            })
            .collect();
        push_tokens_front(input, tokens, position)?;
    }
}

fn select_case_branch(
    input: &mut TokenInput<'_>,
    value: i64,
    position: Position,
) -> Result<Option<bool>> {
    let mut remaining = (value > 0).then_some(value);
    let mut depth = 0_usize;
    while let Some(token) = input.pop_front() {
        let TokenKind::ControlWord(name) = &token.kind else {
            continue;
        };
        if is_conditional_start(name) {
            depth += 1;
            continue;
        }
        if depth > 0 {
            if name == "fi" {
                depth -= 1;
            }
            continue;
        }
        match name.as_str() {
            "or" => {
                if let Some(remaining) = &mut remaining {
                    *remaining -= 1;
                    if *remaining == 0 {
                        return Ok(Some(false));
                    }
                }
            }
            "else" => return Ok(Some(true)),
            "fi" => return Ok(None),
            _ => {}
        }
    }
    Err(Error::at("conditional is missing matching \\fi", position))
}

fn is_defined(name: &str, bindings: &HashMap<String, Binding>) -> bool {
    match bindings.get(name) {
        Some(Binding::Undefined) => false,
        Some(_) => true,
        None => is_builtin_name(name),
    }
}

fn tokens_have_equal_meaning(
    first: &Token,
    second: &Token,
    bindings: &HashMap<String, Binding>,
) -> bool {
    meaning_tokens_equal(
        &token_meaning(first, bindings),
        &token_meaning(second, bindings),
    )
}

fn skip_false_branch(input: &mut TokenInput<'_>, position: Position) -> Result<BranchOutcome> {
    let mut depth = 0usize;
    while let Some(token) = input.pop_front() {
        if let TokenKind::ControlWord(name) = &token.kind {
            if is_conditional_start(name) {
                depth += 1;
            } else if name == "fi" {
                if depth == 0 {
                    return Ok(BranchOutcome::Fi);
                }
                depth -= 1;
            } else if name == "else" && depth == 0 {
                return Ok(BranchOutcome::Else);
            }
        }
    }
    Err(Error::at("conditional is missing matching \\fi", position))
}

fn skip_to_fi(input: &mut TokenInput<'_>, position: Position) -> Result<()> {
    let mut depth = 0usize;
    while let Some(token) = input.pop_front() {
        if let TokenKind::ControlWord(name) = &token.kind {
            if is_conditional_start(name) {
                depth += 1;
            } else if name == "fi" {
                if depth == 0 {
                    return Ok(());
                }
                depth -= 1;
            }
        }
    }
    Err(Error::at("conditional is missing matching \\fi", position))
}

fn bind_control_sequence(
    bindings: &mut HashMap<String, Binding>,
    frames: &mut [GroupFrame],
    name: String,
    binding: Binding,
    global: bool,
) {
    if global {
        for frame in frames {
            frame
                .bindings
                .retain(|(existing_name, _)| existing_name != &name);
        }
    } else if let Some(frame) = frames.last_mut()
        && !frame
            .bindings
            .iter()
            .any(|(existing_name, _)| existing_name == &name)
    {
        let previous = bindings
            .get(&name)
            .cloned()
            .or_else(|| builtin_binding(&name));
        frame.bindings.push((name.clone(), previous));
    }
    bindings.insert(name, binding);
}

/// Restores control-sequence bindings saved by the scope that is now closing.
fn restore_scope(bindings: &mut HashMap<String, Binding>, changes: Vec<(String, Option<Binding>)>) {
    for (name, previous) in changes.into_iter().rev() {
        match previous {
            Some(definition) => {
                bindings.insert(name, definition);
            }
            None => {
                bindings.remove(&name);
            }
        }
    }
}

/// Maps a control symbol to the event it emits.
fn symbol_event(symbol: char, position: Position, space_factor: i32) -> Result<Event> {
    match symbol {
        '%' | '$' | '&' | '#' | '_' | '{' | '}' | '^' => Ok(Event::Character(symbol)),
        ' ' | '\t' => Ok(Event::SpaceFactor(space_factor)),
        '-' => Ok(Event::Hyphenation),
        '/' => Ok(Event::ItalicCorrection),
        _ => Err(Error::at(
            format!("undefined control symbol \\{symbol}"),
            position,
        )),
    }
}

fn skip_spaces(input: &mut TokenInput<'_>) {
    while matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
        input.pop_front();
    }
}

fn skip_assignment_prefix(input: &mut TokenInput<'_>) {
    skip_spaces(input);
    if matches!(input.front(), Some(token) if token.kind == TokenKind::Character('=')) {
        input.pop_front();
    }
    skip_spaces(input);
}

/// Parses the control word, logical font name, and optional size of a font declaration.
fn parse_font_declaration(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command_position: Position,
) -> Result<(String, FontSpec)> {
    skip_spaces(input);
    let alias = input
        .pop_front()
        .ok_or_else(|| Error::at("expected a control word after \\font", command_position))?;
    let TokenKind::ControlWord(alias_name) = alias.kind else {
        return Err(Error::at(
            "expected a control word after \\font",
            alias.position,
        ));
    };

    skip_assignment_prefix(input);
    let spec = parse_font_spec_literal(input, state, expansions, "font", command_position)?;
    Ok((alias_name, spec))
}

fn parse_font_spec_literal(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    command_position: Position,
) -> Result<FontSpec> {
    let mut logical_name = String::new();
    while let Some(token) = input.front() {
        let character = match &token.kind {
            TokenKind::Character(character) => *character,
            TokenKind::Subscript => '_',
            _ => break,
        };
        if !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')) {
            break;
        }
        logical_name.push(character);
        input.pop_front();
    }
    if logical_name.is_empty() {
        return Err(Error::at(
            format!("expected a TFM/PFB font name after \\{command}"),
            command_position,
        ));
    }
    if matches!(
        input.front(),
        Some(Token {
            kind: TokenKind::Character('/'),
            ..
        })
    ) {
        return Err(Error::at(
            "font names cannot contain path separators",
            command_position,
        ));
    }
    let (at, scale) = parse_optional_font_size(input, state, expansions, command_position)?;
    Ok(FontSpec {
        name: logical_name,
        at,
        scale,
    })
}

fn parse_optional_font_size(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command_position: Position,
) -> Result<(Option<Scaled>, Option<i32>)> {
    while matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
        input.pop_front();
    }
    let first_is_a = matches!(
        input.front(),
        Some(Token {
            kind: TokenKind::Character('a'),
            ..
        })
    );
    let is_at = first_is_a
        && matches!(
            input.get(1),
            Some(Token {
                kind: TokenKind::Character('t'),
                ..
            })
        );
    if is_at {
        input.pop_front();
        input.pop_front();
        skip_scanned_spaces(input, state, expansions, command_position)?;
        let size = scan_dimension(input, state, expansions, "font size", command_position)?;
        if size <= Scaled::ZERO {
            return Err(Error::at(
                "\\font size must be greater than zero",
                command_position,
            ));
        }
        return Ok((Some(size), None));
    }
    let is_scaled =
        ['s', 'c', 'a', 'l', 'e', 'd']
            .into_iter()
            .enumerate()
            .all(|(offset, expected)| {
                matches!(
                    input.get(offset).map(|token| &token.kind),
                    Some(TokenKind::Character(actual)) if *actual == expected
                )
            });
    if is_scaled {
        for _ in 0..6 {
            input.pop_front();
        }
        skip_scanned_spaces(input, state, expansions, command_position)?;
        let scale = scan_integer(input, state, expansions, "font scale", command_position)?;
        let scale = i32::try_from(scale)
            .ok()
            .filter(|scale| (1..=32_768).contains(scale))
            .ok_or_else(|| {
                Error::at("\\font scale must be between 1 and 32768", command_position)
            })?;
        return Ok((None, Some(scale)));
    }
    Ok((None, None))
}

fn scan_internal_dimension(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    position: Position,
) -> Result<Option<Scaled>> {
    let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
    else {
        return Ok(None);
    };
    let binding = effective_binding(name, &state.bindings);
    match binding {
        Binding::Dimen(index) => {
            input.pop_front();
            Ok(Some(state.dimens[index as usize]))
        }
        Binding::Skip(index) => {
            input.pop_front();
            Ok(Some(state.skips[index as usize].width))
        }
        Binding::Builtin(target) if target == "dimen" => {
            input.pop_front();
            let index = scan_register_index(input, state, expansions, "dimen", position)?;
            Ok(Some(state.dimens[index as usize]))
        }
        Binding::Builtin(target) => {
            if target == "fontdimen" {
                input.pop_front();
                let index = scan_integer(input, state, expansions, "fontdimen", position)?;
                let index = u8::try_from(index)
                    .ok()
                    .filter(|index| *index >= 1)
                    .ok_or_else(|| {
                        Error::at("fontdimen index must be between 1 and 255", position)
                    })?;
                let spec = parse_font_operand(input, state, expansions, "fontdimen", position)?;
                return Ok(Some(fontdimen_value(state, &spec, index, position)?));
            }
            if target == "lastkern" {
                input.pop_front();
                return Ok(Some(match state.last_node() {
                    Some(LastNode::Kern(value)) => *value,
                    _ => Scaled::ZERO,
                }));
            }
            if target == "lastskip" {
                input.pop_front();
                return Ok(Some(match state.last_node() {
                    Some(LastNode::Glue(glue)) => glue.width,
                    _ => Scaled::ZERO,
                }));
            }
            if matches!(target.as_str(), "wd" | "ht" | "dp") {
                input.pop_front();
                let index = scan_register_index(input, state, expansions, &target, position)?;
                let value =
                    state.boxes[usize::from(index)]
                        .as_ref()
                        .map_or(Scaled::ZERO, |boxed| match target.as_str() {
                            "wd" => boxed.width,
                            "ht" => boxed.height,
                            "dp" => boxed.depth,
                            _ => unreachable!(),
                        });
                return Ok(Some(value));
            }
            if let Some(index) = extra_dimen_index(&target) {
                input.pop_front();
                state.query_dimension(&target, position)?;
                return Ok(Some(state.extra_dimens[index]));
            }
            if let Some(index) = extra_glue_index(&target) {
                input.pop_front();
                return Ok(Some(state.extra_glues[index].width));
            }
            let Some(parameter) = parameter_from_name(&target) else {
                return Ok(None);
            };
            if !parameter_is_dimension(parameter) {
                return Ok(None);
            }
            input.pop_front();
            Ok(Some(read_dimension_parameter(&state.settings, parameter)))
        }
        _ => Ok(None),
    }
}

fn scan_dimension(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<Scaled> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let mut negative = false;
    if let Some(Token {
        kind: TokenKind::Character(sign),
        ..
    }) = input.front()
    {
        match sign {
            '+' => {
                input.pop_front();
            }
            '-' => {
                negative = true;
                input.pop_front();
            }
            _ => {}
        }
    }

    expand_front(input, state, expansions, position)?;
    if let Some(value) = scan_internal_dimension(input, state, expansions, position)? {
        let raw = if negative {
            value.raw().checked_neg().ok_or_else(|| {
                Error::at(
                    format!("dimension for \\{command} is outside the supported range"),
                    position,
                )
            })?
        } else {
            value.raw()
        };
        skip_optional_dimension_space(input);
        return Ok(Scaled::from_sp(raw));
    }

    let (whole, fraction, unit) = scan_decimal_unit(input, state, expansions, command, position)?;
    let result = match unit {
        ScannedUnit::Named(unit) if matches!(unit.as_str(), "em" | "ex") => {
            let relative = state.relative_unit(&unit, position)?;
            Ok(Scaled::from_sp(build_fixed(
                &whole,
                &fraction,
                relative.raw() as i128,
                1,
                negative,
                command,
                position,
            )?))
        }
        ScannedUnit::Named(unit) => {
            build_scaled(&whole, &fraction, &unit, negative, command, position)
        }
        ScannedUnit::Internal(dimension) => Ok(Scaled::from_sp(build_fixed(
            &whole,
            &fraction,
            dimension.raw() as i128,
            1,
            negative,
            command,
            position,
        )?)),
    }?;
    skip_optional_dimension_space(input);
    Ok(result)
}

fn skip_optional_dimension_space(input: &mut TokenInput<'_>) {
    if matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
        input.pop_front();
    }
}

fn scan_mu_dimension(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<Mu> {
    skip_scanned_spaces(input, state, expansions, position)?;
    expand_front(input, state, expansions, position)?;
    let mut negative = false;
    if let Some(Token {
        kind: TokenKind::Character(sign),
        ..
    }) = input.front()
    {
        match sign {
            '+' => {
                input.pop_front();
            }
            '-' => {
                negative = true;
                input.pop_front();
            }
            _ => {}
        }
    }
    let (whole, fraction, unit) = scan_decimal_unit(input, state, expansions, command, position)?;
    let result = match unit {
        ScannedUnit::Named(unit) => build_mu(&whole, &fraction, &unit, negative, command, position),
        ScannedUnit::Internal(_) => Err(Error::at(
            format!("expected 'mu' after \\{command}"),
            position,
        )),
    }?;
    skip_optional_dimension_space(input);
    Ok(result)
}

enum ScannedUnit {
    Named(String),
    Internal(Scaled),
}

fn scan_decimal_unit(
    input: &mut TokenInput<'_>,
    state: &mut ExpansionState,
    expansions: &mut usize,
    command: &str,
    position: Position,
) -> Result<(String, String, ScannedUnit)> {
    let mut whole = String::new();
    loop {
        expand_front(input, state, expansions, position)?;
        let Some(Token {
            kind: TokenKind::Character(character),
            ..
        }) = input.front()
        else {
            break;
        };
        if !character.is_ascii_digit() {
            break;
        }
        whole.push(*character);
        input.pop_front();
    }

    let mut fraction = String::new();
    expand_front(input, state, expansions, position)?;
    if matches!(input.front(), Some(token) if token.kind == TokenKind::Character('.')) {
        input.pop_front();
        loop {
            expand_front(input, state, expansions, position)?;
            let Some(Token {
                kind: TokenKind::Character(character),
                ..
            }) = input.front()
            else {
                break;
            };
            if !character.is_ascii_digit() {
                break;
            }
            fraction.push(*character);
            input.pop_front();
        }
        if fraction.is_empty() {
            return Err(Error::at(
                format!("expected digits after the decimal point in \\{command}"),
                position,
            ));
        }
    }
    if whole.is_empty() && fraction.is_empty() {
        return Err(Error::at(
            format!("expected a dimension after \\{command}"),
            position,
        ));
    }

    skip_scanned_spaces(input, state, expansions, position)?;
    let mut unit = String::new();
    while unit.len() < 6 {
        if unit.is_empty() {
            expand_front(input, state, expansions, position)?;
        }
        let Some(Token {
            kind: TokenKind::Character(character),
            ..
        }) = input.front()
        else {
            break;
        };
        if !character.is_ascii_alphabetic() {
            break;
        }
        unit.push(*character);
        input.pop_front();
    }
    if !unit.is_empty() {
        return Ok((whole, fraction, ScannedUnit::Named(unit)));
    }
    if let Some(Token {
        kind: TokenKind::ControlWord(name),
        ..
    }) = input.front()
    {
        let binding = effective_binding(name, &state.bindings);
        let internal = match binding {
            Binding::Dimen(index) => {
                input.pop_front();
                Some(state.dimens[usize::from(index)])
            }
            Binding::Builtin(target) if target == "dimen" => {
                input.pop_front();
                let index = scan_register_index(input, state, expansions, "dimen", position)?;
                Some(state.dimens[usize::from(index)])
            }
            Binding::Builtin(target) if extra_dimen_index(&target).is_some() => {
                let index = extra_dimen_index(&target).expect("guard checked the index");
                input.pop_front();
                Some(state.extra_dimens[index])
            }
            Binding::Builtin(target) if parameter_from_name(&target).is_some() => {
                let parameter = parameter_from_name(&target).expect("guard checked the name");
                if parameter_is_dimension(parameter) {
                    input.pop_front();
                    Some(read_dimension_parameter(&state.settings, parameter))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(internal) = internal {
            return Ok((whole, fraction, ScannedUnit::Internal(internal)));
        }
    }
    Ok((whole, fraction, ScannedUnit::Named(unit)))
}

#[cfg(test)]
fn parse_dimension_value(
    input: &mut TokenInput<'_>,
    command_position: Position,
    command: &str,
    must_be_positive: bool,
) -> Result<Scaled> {
    let mut negative = false;
    if let Some(Token {
        kind: TokenKind::Character(sign),
        ..
    }) = input.front()
    {
        match sign {
            '+' => {
                input.pop_front();
            }
            '-' => {
                negative = true;
                input.pop_front();
            }
            _ => {}
        }
    }

    let mut whole = String::new();
    while let Some(Token {
        kind: TokenKind::Character(character),
        ..
    }) = input.front()
        && character.is_ascii_digit()
    {
        whole.push(*character);
        input.pop_front();
    }

    let mut fraction = String::new();
    if matches!(input.front(), Some(token) if token.kind == TokenKind::Character('.')) {
        input.pop_front();
        while let Some(Token {
            kind: TokenKind::Character(character),
            ..
        }) = input.front()
            && character.is_ascii_digit()
        {
            fraction.push(*character);
            input.pop_front();
        }
        if fraction.is_empty() {
            return Err(Error::at(
                format!("expected digits after the decimal point in \\{command}"),
                command_position,
            ));
        }
    }
    if whole.is_empty() && fraction.is_empty() {
        return Err(Error::at(
            format!("expected a dimension after \\{command}"),
            command_position,
        ));
    }
    if whole.len() + fraction.len() > 18 {
        return Err(Error::at(
            format!("dimension for \\{command} is too large"),
            command_position,
        ));
    }

    skip_spaces(input);
    let mut unit = String::new();
    while let Some(Token {
        kind: TokenKind::Character(character),
        ..
    }) = input.front()
        && character.is_ascii_alphabetic()
    {
        unit.push(*character);
        input.pop_front();
    }
    let value = build_scaled(
        &whole,
        &fraction,
        &unit,
        negative,
        command,
        command_position,
    )?;
    if must_be_positive && value <= Scaled::ZERO {
        return Err(Error::at(
            format!("\\{command} must be greater than zero"),
            command_position,
        ));
    }
    Ok(value)
}

fn build_scaled(
    whole: &str,
    fraction: &str,
    unit: &str,
    negative: bool,
    command: &str,
    command_position: Position,
) -> Result<Scaled> {
    let (unit_numerator, unit_denominator): (i128, i128) = match unit {
        "sp" | "truesp" => (1, 1),
        "pt" | "truept" => (65_536, 1),
        "pc" | "truepc" => (786_432, 1),
        "in" | "truein" => (65_536 * 7_227, 100),
        "bp" | "truebp" => (65_536 * 7_227, 7_200),
        "cm" | "truecm" => (65_536 * 7_227, 254),
        "mm" | "truemm" => (65_536 * 7_227, 2_540),
        "" => {
            return Err(Error::at(
                format!("expected a unit after \\{command} (sp, pt, pc, in, bp, cm, or mm)"),
                command_position,
            ));
        }
        _ => {
            return Err(Error::at(
                format!("unknown unit '{unit}' for \\{command}"),
                command_position,
            ));
        }
    };
    Ok(Scaled::from_sp(build_fixed(
        whole,
        fraction,
        unit_numerator,
        unit_denominator,
        negative,
        command,
        command_position,
    )?))
}

fn build_mu(
    whole: &str,
    fraction: &str,
    unit: &str,
    negative: bool,
    command: &str,
    command_position: Position,
) -> Result<Mu> {
    if unit != "mu" {
        return Err(Error::at(
            format!("expected 'mu' after \\{command}"),
            command_position,
        ));
    }
    Ok(Mu::from_raw(build_fixed(
        whole,
        fraction,
        65_536,
        1,
        negative,
        command,
        command_position,
    )?))
}

fn build_fixed(
    whole: &str,
    fraction: &str,
    unit_numerator: i128,
    unit_denominator: i128,
    negative: bool,
    command: &str,
    command_position: Position,
) -> Result<i64> {
    if whole.len() + fraction.len() > 18 {
        return Err(Error::at(
            format!("dimension for \\{command} is too large"),
            command_position,
        ));
    }
    let combined = format!("{whole}{fraction}");
    let magnitude = combined.parse::<i128>().map_err(|_| {
        Error::at(
            format!("dimension for \\{command} is too large"),
            command_position,
        )
    })?;
    let decimal_scale = 10_i128.pow(fraction.len() as u32);
    let denominator = decimal_scale * unit_denominator;
    let numerator = magnitude * unit_numerator;
    let rounded = (numerator + denominator / 2) / denominator;
    let signed = if negative { -rounded } else { rounded };
    i64::try_from(signed).map_err(|_| {
        Error::at(
            format!("dimension for \\{command} is outside the supported range"),
            command_position,
        )
    })
}

/// Reads the braced word list of `\hyphenation`, normalizing each entry.
fn parse_patterns(input: &mut TokenInput<'_>, command_position: Position) -> Result<Vec<String>> {
    skip_spaces(input);
    let opening = input.pop_front().ok_or_else(|| {
        Error::at(
            "expected a braced pattern list after \\patterns",
            command_position,
        )
    })?;
    if opening.kind != TokenKind::BeginGroup {
        return Err(Error::at("expected '{' after \\patterns", opening.position));
    }

    let mut patterns = Vec::new();
    let mut current = String::new();
    loop {
        let token = input.pop_front().ok_or_else(|| {
            Error::at(
                "unclosed braced pattern list after \\patterns",
                command_position,
            )
        })?;
        match token.kind {
            TokenKind::EndGroup | TokenKind::Space => {
                if !current.is_empty() {
                    patterns.push(std::mem::take(&mut current));
                }
                if token.kind == TokenKind::EndGroup {
                    return Ok(patterns);
                }
            }
            TokenKind::Character(character)
                if character.is_ascii_alphanumeric() || matches!(character, '.' | '-') =>
            {
                current.push(character.to_ascii_lowercase());
            }
            _ => {
                return Err(Error::at(
                    "\\patterns accepts only ASCII letters, digits, dots, hyphens, and spaces",
                    token.position,
                ));
            }
        }
    }
}

/// Reads the braced word list of `\hyphenation`, normalizing each entry.
fn parse_hyphenation_exceptions(
    input: &mut TokenInput<'_>,
    command_position: Position,
) -> Result<Vec<(String, Vec<usize>)>> {
    skip_spaces(input);
    let opening = input.pop_front().ok_or_else(|| {
        Error::at(
            "expected a braced word list after \\hyphenation",
            command_position,
        )
    })?;
    if opening.kind != TokenKind::BeginGroup {
        return Err(Error::at(
            "expected '{' after \\hyphenation",
            opening.position,
        ));
    }

    let mut entries = Vec::new();
    let mut spelling = String::new();
    let mut spelling_position = opening.position;
    loop {
        let token = input.pop_front().ok_or_else(|| {
            Error::at(
                "unclosed braced word list after \\hyphenation",
                command_position,
            )
        })?;
        match token.kind {
            TokenKind::EndGroup | TokenKind::Space => {
                if !spelling.is_empty() {
                    let (word, points) = normalize_exception(&spelling)
                        .map_err(|message| Error::at(message, spelling_position))?;
                    entries.push((word, points));
                    spelling.clear();
                }
                if token.kind == TokenKind::EndGroup {
                    return Ok(entries);
                }
            }
            TokenKind::Character(character)
                if character.is_ascii_alphabetic() || character == '-' =>
            {
                if spelling.is_empty() {
                    spelling_position = token.position;
                }
                spelling.push(character);
            }
            _ => {
                return Err(Error::at(
                    "\\hyphenation accepts only ASCII letters, hyphens, and spaces",
                    token.position,
                ));
            }
        }
    }
}

/// Parses the name, numbered parameters, and braced body of a def command.
fn parse_definition(
    input: &mut TokenInput<'_>,
    definition_position: Position,
    command: &str,
    prefixes: MacroPrefixes,
) -> Result<(String, Macro)> {
    let name_token = input.pop_front().ok_or_else(|| {
        Error::at(
            format!("expected a control word after \\{command}"),
            definition_position,
        )
    })?;
    let Some(name) = control_target_name(&name_token) else {
        return Err(Error::at(
            format!("expected a control sequence after \\{command}"),
            name_token.position,
        ));
    };

    let mut leading: Vec<Token> = Vec::new();
    let mut parameters: Vec<Vec<Token>> = Vec::new();
    let mut current_delimiter: Option<Vec<Token>> = None;
    loop {
        let Some(token) = input.pop_front() else {
            return Err(Error::at(
                format!("missing braced replacement text for \\{command}"),
                definition_position,
            ));
        };
        match token.kind {
            TokenKind::BeginGroup => {
                if let Some(delimiter) = current_delimiter.take() {
                    parameters.push(delimiter);
                }
                break;
            }
            TokenKind::Character(_) if token.catcode == 6 => {
                let next_number = if current_delimiter.is_some() {
                    parameters.len() + 2
                } else {
                    parameters.len() + 1
                };
                if next_number > 9 {
                    return Err(Error::at(
                        "a macro can have at most nine parameters",
                        token.position,
                    ));
                }
                let expected = char::from_digit(next_number as u32, 10).unwrap();
                let actual = input.pop_front().ok_or_else(|| {
                    Error::at(
                        format!("expected parameter number {expected}"),
                        token.position,
                    )
                })?;
                if actual.kind != TokenKind::Character(expected) {
                    return Err(Error::at(
                        format!(
                            "expected parameter #{expected}; numbered parameters must be consecutive"
                        ),
                        actual.position,
                    ));
                }
                if let Some(delimiter) = current_delimiter.take() {
                    parameters.push(delimiter);
                }
                current_delimiter = Some(Vec::new());
            }
            TokenKind::Space if current_delimiter.is_none() && parameters.is_empty() => {}
            _ => {
                if let Some(delimiter) = &mut current_delimiter {
                    delimiter.push(token);
                } else {
                    leading.push(token);
                }
            }
        }
    }

    let mut body = Vec::new();
    let mut depth = 1_usize;
    while let Some(mut token) = input.pop_front() {
        token.protected = false;
        match &token.kind {
            TokenKind::BeginGroup => {
                depth += 1;
                body.push(token);
            }
            TokenKind::EndGroup => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                body.push(token);
            }
            TokenKind::Character(_) if token.catcode == 6 => {
                if input
                    .front()
                    .is_some_and(|next| next.catcode == 6 && next.kind == TokenKind::Character('#'))
                {
                    body.push(token);
                    body.push(
                        input
                            .pop_front()
                            .expect("second macro parameter marker exists"),
                    );
                    continue;
                }
                let valid_parameter = matches!(
                    input.front().map(|next| &next.kind),
                    Some(TokenKind::Character(character)) if character.is_ascii_digit() && *character != '0'
                );
                let next_position = input.front().map_or(token.position, |next| next.position);
                if !valid_parameter {
                    return Err(Error::at(
                        "expected #1 through #9 in macro replacement text",
                        next_position,
                    ));
                }
                body.push(token);
            }
            _ => body.push(token),
        }
    }

    if depth != 0 {
        return Err(Error::at(
            "unclosed brace in macro replacement text",
            definition_position,
        ));
    }

    let mut index = 0;
    while index + 1 < body.len() {
        if body[index].catcode == 6 {
            if body[index + 1].catcode == 6 {
                index += 2;
                continue;
            }
            if let TokenKind::Character(character) = body[index + 1].kind {
                let parameter = character.to_digit(10).unwrap_or(0) as usize;
                if parameter == 0 || parameter > parameters.len() {
                    return Err(Error::at(
                        format!("macro parameter #{character} was not declared"),
                        body[index + 1].position,
                    ));
                }
            }
        }
        index += 1;
    }

    Ok((
        name,
        Macro {
            leading,
            parameters,
            body,
            long: prefixes.long,
            outer: prefixes.outer,
            protected: prefixes.protected,
        },
    ))
}

/// Substitutes arguments into a macro body and returns the replacement tokens.
fn instantiate(
    definition: &Macro,
    input: &mut TokenInput<'_>,
    call_position: Position,
    bindings: &HashMap<String, Binding>,
) -> Result<Vec<Token>> {
    if !definition.leading.is_empty() {
        let _ =
            read_delimited_argument(input, &definition.leading, definition.long, call_position)?;
    }
    let mut arguments = Vec::with_capacity(definition.parameters.len());
    for delimiter in &definition.parameters {
        arguments.push(read_parameter(
            input,
            delimiter,
            definition.long,
            call_position,
        )?);
    }
    for argument in &arguments {
        for token in argument {
            if !definition.long && is_paragraph_token(token) {
                return Err(Error::at(
                    "paragraph ended before macro argument was complete",
                    token.position,
                ));
            }
            if is_outer_token(token, bindings) {
                return Err(Error::at(
                    "outer macro cannot appear in a macro argument",
                    token.position,
                ));
            }
        }
    }

    let mut replacement = Vec::new();
    let mut index = 0;
    while index < definition.body.len() {
        if definition.body[index].catcode == 6 {
            if definition.body[index + 1].catcode == 6 {
                replacement.push(definition.body[index].clone());
                index += 2;
                continue;
            }
            let number = match definition.body.get(index + 1).map(|token| &token.kind) {
                Some(TokenKind::Character(character)) => character.to_digit(10).expect("validated"),
                _ => unreachable!("replacement markers were validated during definition"),
            };
            replacement.extend(arguments[number as usize - 1].iter().cloned());
            index += 2;
        } else {
            replacement.push(definition.body[index].clone());
            index += 1;
        }
    }

    Ok(replacement)
}

fn is_paragraph_token(token: &Token) -> bool {
    token.kind == TokenKind::Paragraph
        || matches!(&token.kind, TokenKind::ControlWord(name) if name == "par")
}

fn is_outer_token(token: &Token, bindings: &HashMap<String, Binding>) -> bool {
    match &token.kind {
        TokenKind::ControlWord(name) => matches!(
            effective_binding(name, bindings),
            Binding::Macro(definition) if definition.outer
        ),
        TokenKind::Character(character) if token.catcode == 13 => matches!(
            effective_binding(&active_key(*character), bindings),
            Binding::Macro(definition) if definition.outer
        ),
        _ => false,
    }
}

fn read_parameter(
    input: &mut TokenInput<'_>,
    delimiter: &[Token],
    allow_paragraphs: bool,
    call_position: Position,
) -> Result<Vec<Token>> {
    if delimiter.is_empty() {
        read_undelimited_argument(input, allow_paragraphs, call_position)
    } else {
        read_delimited_argument(input, delimiter, allow_paragraphs, call_position)
    }
}

/// Reads one undelimited macro argument, either a group or a single token.
fn read_undelimited_argument(
    input: &mut TokenInput<'_>,
    allow_paragraphs: bool,
    call_position: Position,
) -> Result<Vec<Token>> {
    while matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
        input.pop_front();
    }

    let first = input
        .pop_front()
        .ok_or_else(|| Error::at("missing macro argument at end of input", call_position))?;

    if first.kind == TokenKind::Paragraph {
        if allow_paragraphs {
            return Ok(vec![first]);
        }
        return Err(Error::at(
            "paragraph ended before macro argument was complete",
            first.position,
        ));
    }

    match first.kind {
        TokenKind::BeginGroup => {
            let mut argument = Vec::new();
            let mut depth = 1_usize;
            while let Some(mut token) = input.pop_front() {
                token.protected = false;
                match token.kind {
                    TokenKind::BeginGroup => {
                        depth += 1;
                        argument.push(token);
                    }
                    TokenKind::EndGroup => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(argument);
                        }
                        argument.push(token);
                    }
                    TokenKind::Paragraph if !allow_paragraphs => {
                        return Err(Error::at(
                            "paragraph ended before macro argument was complete",
                            token.position,
                        ));
                    }
                    _ => argument.push(token),
                }
            }
            Err(Error::at("unclosed macro argument", call_position))
        }
        TokenKind::EndGroup => Err(Error::at("missing macro argument", first.position)),
        _ => Ok(vec![first]),
    }
}

fn read_math_field(input: &mut TokenInput<'_>, position: Position) -> Result<(Vec<Token>, bool)> {
    while matches!(input.front(), Some(token) if token.kind == TokenKind::Space) {
        input.pop_front();
    }
    let grouped = matches!(input.front(), Some(token) if token.kind == TokenKind::BeginGroup);
    let tokens = read_undelimited_argument(input, false, position)?;
    Ok((tokens, grouped))
}

fn expand_math_field(
    (tokens, grouped): (Vec<Token>, bool),
    state: &mut ExpansionState,
    expansions: &mut usize,
    diagnostics: &mut DiagnosticSink,
    position: Position,
) -> Result<rutex_math::MathList> {
    let mut wrapped = Vec::with_capacity(tokens.len() + 4);
    wrapped.push(Token {
        kind: TokenKind::MathShift,
        position,
        catcode: 3,
        protected: false,
    });
    if grouped {
        wrapped.push(Token {
            kind: TokenKind::BeginGroup,
            position,
            catcode: 1,
            protected: false,
        });
    }
    wrapped.extend(tokens);
    if grouped {
        wrapped.push(Token {
            kind: TokenKind::EndGroup,
            position,
            catcode: 2,
            protected: false,
        });
    }
    wrapped.push(Token {
        kind: TokenKind::MathShift,
        position,
        catcode: 3,
        protected: false,
    });

    let mut events = Vec::new();
    expand_tokens(
        true,
        TokenInput::from_tokens(wrapped),
        state,
        expansions,
        &mut |event| {
            events.push(event);
            Ok(())
        },
        diagnostics,
    )?;
    events.retain(|event| !matches!(event, Event::BeginGroup | Event::EndGroup));
    if events.len() == 1
        && let Event::Math(math) = events.remove(0)
    {
        let mut list = math.list;
        // Field delimiters establish grouping while scanning, but TeX does not
        // leave an extra inner atom around the selected branch.
        if grouped && list.nodes.len() == 1 {
            if let Some(rutex_math::MathNode::Group(body)) = list.nodes.pop() {
                return Ok(*body);
            }
            return Ok(list);
        }
        return Ok(list);
    }
    Err(Error::at(
        "mathchoice arguments must form math lists",
        position,
    ))
}

fn starts_with_delimiter(input: &mut TokenInput<'_>, delimiter: &[Token]) -> bool {
    delimiter.iter().enumerate().all(|(offset, expected)| {
        input
            .get(offset)
            .is_some_and(|actual| token_matches_delimiter(actual, expected))
    })
}

fn token_matches_delimiter(actual: &Token, expected: &Token) -> bool {
    actual.kind == expected.kind && actual.catcode == expected.catcode
        || matches!(
            (&actual.kind, &expected.kind),
            (TokenKind::Paragraph, TokenKind::ControlWord(name))
                | (TokenKind::ControlWord(name), TokenKind::Paragraph)
                if name == "par"
        )
}

fn read_delimited_argument(
    input: &mut TokenInput<'_>,
    delimiter: &[Token],
    allow_paragraphs: bool,
    call_position: Position,
) -> Result<Vec<Token>> {
    let mut argument = Vec::new();
    let mut depth = 0_usize;
    loop {
        if depth == 0 && starts_with_delimiter(input, delimiter) {
            for _ in delimiter {
                input.pop_front();
            }
            return Ok(argument);
        }
        let mut token = input
            .pop_front()
            .ok_or_else(|| Error::at("missing delimiter in macro argument", call_position))?;
        token.protected = false;
        match token.kind {
            TokenKind::BeginGroup => {
                depth += 1;
                argument.push(token);
            }
            TokenKind::EndGroup if depth == 0 => {
                return Err(Error::at(
                    "macro argument has an extra closing brace",
                    token.position,
                ));
            }
            TokenKind::EndGroup => {
                depth -= 1;
                argument.push(token);
            }
            TokenKind::Paragraph if !allow_paragraphs => {
                return Err(Error::at(
                    "paragraph ended before macro argument was complete",
                    token.position,
                ));
            }
            _ => argument.push(token),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestFontMetrics;

    impl FontMetricProvider for TestFontMetrics {
        fn fontdimen(
            &self,
            font: &FontSpec,
            index: u8,
        ) -> std::result::Result<Option<Scaled>, String> {
            let size = font.at.unwrap_or(Scaled::whole_points(10));
            Ok(match index {
                6 => Some(size),
                5 => Some(Scaled::from_sp(size.raw() / 2)),
                _ => None,
            })
        }
    }

    #[test]
    fn font_relative_units_use_selected_scaled_font_and_restore_with_group() {
        let source = r"\catcode123=1 \catcode125=2
\font\a=cmr10 \font\b=cmr10 at 20pt
\a \dimen0=1em \dimen1=.5ex \skip0=1em plus .5ex minus 2em
{\b \dimen0=1em \skip1=1em \message{group:\the\dimen0/\the\skip1}}
\message{outer:\the\dimen0/\the\dimen1/\the\skip0}";
        let mut events = Vec::new();
        let mut diagnostics = DiagnosticSink::new();
        expand_source_in_dir_with_session_and_metrics(
            source,
            None,
            &mut |event| {
                events.push(event);
                Ok(())
            },
            &mut diagnostics,
            Some(Box::new(TestFontMetrics)),
        )
        .unwrap();
        let messages: Vec<_> = diagnostics
            .into_entries()
            .into_iter()
            .map(|entry| entry.message)
            .collect();
        assert_eq!(
            messages,
            [
                "group:20.0pt/20.0pt".to_owned(),
                "outer:10.0pt/2.5pt/10.0pt plus 2.5pt minus 20.0pt".to_owned(),
            ]
        );
    }
    use crate::lexer::tokenize;
    use rutex_core::DiagnosticLevel;

    const PLAIN_TEST_FORMAT: &str = include_str!("../../../tests/fixtures/plain-test-format.tex");
    const PLAIN_CATCODES: &str = concat!(
        "\\catcode`\\{=1 \\catcode`\\}=2 \\catcode`\\$=3 \\catcode`\\&=4 ",
        "\\catcode`\\#=6 \\catcode`\\^=7 \\catcode`\\_=8 ",
        "\\catcode`\\~=13 \\catcode`\\@=11 ",
    );

    fn expand_source(source: &str) -> Result<Vec<Event>> {
        static PREFIX_EVENTS: OnceLock<usize> = OnceLock::new();
        let prefix_events = *PREFIX_EVENTS.get_or_init(|| {
            super::expand_source(PLAIN_TEST_FORMAT)
                .expect("Plain test fixture expands")
                .len()
        });
        let mut events = super::expand_source(&format!("{PLAIN_TEST_FORMAT}{source}"))?;
        let remove = prefix_events.min(events.len());
        events.drain(..remove);
        Ok(events)
    }

    fn expand_source_initial(source: &str) -> Result<Vec<Event>> {
        super::expand_source(source)
    }

    fn expand_source_catcodes(source: &str) -> Result<Vec<Event>> {
        super::expand_source(&format!("{PLAIN_CATCODES}{source}"))
    }

    fn expand_source_into_catcodes(
        source: &str,
        sink: &mut dyn FnMut(Event) -> Result<()>,
        diagnostics: &mut DiagnosticSink,
    ) -> Result<()> {
        super::expand_source_into(&format!("{PLAIN_CATCODES}{source}"), sink, diagnostics)
    }

    #[test]
    fn layout_events_stay_compact() {
        assert!(std::mem::size_of::<Event>() <= 32);
    }

    #[test]
    fn initial_engine_state_matches_tex82_initex() {
        let events = expand_source_initial(
            "\\the\\pretolerance/\\the\\tolerance/\\the\\newlinechar/\\the\\defaultskewchar/\\the\\catcode`\\{/\\the\\delcode`\\(/\\the\\delcode`\\./\\the\\mathcode`A/\\the\\mathcode`+/\\the\\mathcode`0",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "0/10000/0/0/12/-1/0/28993/43/28720");
    }

    fn text(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Character(character) => Some(*character),
                Event::Space | Event::SpaceFactor(_) => Some(' '),
                Event::ItalicCorrection => None,
                Event::Paragraph => Some('\n'),
                Event::LineBreak => Some('|'),
                Event::Hyphenation
                | Event::Indent(_)
                | Event::Font(_)
                | Event::Accent { .. }
                | Event::Math(_)
                | Event::BeginBox(_)
                | Event::EndBox
                | Event::CaptureCurrentBox { .. }
                | Event::Rule(_)
                | Event::VerticalRule(_)
                | Event::Kern { .. }
                | Event::Glue(_)
                | Event::Alignment(_)
                | Event::Whatsit(_)
                | Event::Penalty { .. }
                | Event::MaterializedBox(_)
                | Event::UseBoxRegister { .. }
                | Event::CopyBoxRegister { .. }
                | Event::SplitBoxRegister { .. }
                | Event::TakeLastBox(_)
                | Event::AssignCapturedBox { .. }
                | Event::RemoveLastNode(_)
                | Event::SetBoxDimension { .. }
                | Event::SetNextBoxMotion { .. }
                | Event::BeginLeader(_)
                | Event::EndLeader(_)
                | Event::Adjustment(_)
                | Event::MaterializedNodes { .. }
                | Event::SetBoxRegister { .. }
                | Event::Mark { .. }
                | Event::BeginShipout
                | Event::EndShipout
                | Event::ShowLists { .. }
                | Event::BeginGroup
                | Event::EndGroup
                | Event::SetHSize(_)
                | Event::SetMag { .. }
                | Event::SetParIndent(_)
                | Event::SetOutputRoutine(_)
                | Event::SetBaselineSkip(_)
                | Event::SetOrderedBaselineSkip(_)
                | Event::SetParSkip(_)
                | Event::SetOrderedParSkip(_)
                | Event::SetVSize(_)
                | Event::SetTopSkip(_)
                | Event::SetOrderedTopSkip(_)
                | Event::SetSplitTopSkip(_)
                | Event::SetLineSkip(_)
                | Event::SetHangIndent(_)
                | Event::SetHangAfter(_)
                | Event::SetParshape(_)
                | Event::SetLeftSkip(_)
                | Event::SetRightSkip(_)
                | Event::SetSpaceSkip(_)
                | Event::SetXSpaceSkip(_)
                | Event::SetParFillSkip(_)
                | Event::SetLineSkipLimit(_)
                | Event::SetScriptSpace(_)
                | Event::SetBoxMaxDepth(_)
                | Event::SetSplitMaxDepth(_)
                | Event::SetMaxDepth(_)
                | Event::SetHBadness(_)
                | Event::SetVBadness(_)
                | Event::SetHFuzz(_)
                | Event::SetVFuzz(_)
                | Event::SetOverfullRule(_)
                | Event::SetHOffset(_)
                | Event::SetVOffset(_)
                | Event::SetPrevdepth(_)
                | Event::SetNullDelimiterSpace(_)
                | Event::SetDelimiterShortfall(_)
                | Event::SetDelimiterFactor(_)
                | Event::SetDisplayWidth(_)
                | Event::SetDisplayIndent(_)
                | Event::SetAboveDisplaySkip(_)
                | Event::SetOrderedAboveDisplaySkip(_)
                | Event::SetAboveDisplayShortSkip(_)
                | Event::SetOrderedAboveDisplayShortSkip(_)
                | Event::SetBelowDisplaySkip(_)
                | Event::SetOrderedBelowDisplaySkip(_)
                | Event::SetBelowDisplayShortSkip(_)
                | Event::SetOrderedBelowDisplayShortSkip(_)
                | Event::SetLinePenalty(_)
                | Event::SetHyphenPenalty(_)
                | Event::SetExHyphenPenalty(_)
                | Event::SetPreDisplayPenalty(_)
                | Event::SetPostDisplayPenalty(_)
                | Event::SetDisplayWidowPenalty(_)
                | Event::SetSkewChar(_)
                | Event::SetHyphenChar(_)
                | Event::SetDefaultHyphenChar(_)
                | Event::SetDefaultSkewChar(_)
                | Event::SetBinOpPenalty(_)
                | Event::SetRelPenalty(_)
                | Event::SetFontDimen { .. }
                | Event::SetPretolerance(_)
                | Event::SetTolerance(_)
                | Event::SetEmergencyStretch(_)
                | Event::SetAdjDemerits(_)
                | Event::SetDoubleHyphenDemerits(_)
                | Event::SetFinalHyphenDemerits(_)
                | Event::SetLanguage(_)
                | Event::SetLeftHyphenMin(_)
                | Event::SetRightHyphenMin(_)
                | Event::SetLooseness(_)
                | Event::SetMuSkip { .. }
                | Event::HyphenationException(_)
                | Event::HyphenationPatterns(_) => None,
            })
            .collect()
    }

    #[test]
    fn expands_parameterless_macros_and_redefinitions() {
        let events = expand_source("\\def\\name{rutex}\\name\\ \\def\\name{tex}\\name").unwrap();

        assert_eq!(text(&events), "rutex tex");
    }

    #[test]
    fn substitutes_braced_and_single_token_arguments() {
        let events =
            expand_source("\\def\\pair#1#2{[#2:#1]}\\pair{one} two \\pair x{y z}").unwrap();

        assert_eq!(text(&events), "[t:one]wo [y z:x] ");
    }

    #[test]
    fn delimited_macros_match_parameter_text() {
        for (source, expected) in [
            ("\\def\\pair#1,#2!{[#1|#2]}\\pair a,b!", "[a|b]"),
            ("\\def\\tag#1:#2{#1/#2}\\tag A:B", "A/B"),
            ("\\def\\until#1END{<#1>}\\until abcEND", "<abc>"),
            ("\\def\\grouped#1,{[#1]}\\grouped{a,b},", "[a,b]"),
            ("\\def\\to#1 \\to#2;{[#1][#2]}\\to a b \\to c;", "[a b][c]"),
            ("\\long\\def\\stop#1\\par{[#1]}\\stop{abc}\\par", "[abc]"),
            ("\\def\\pair#1,#2!{x}\\meaning\\pair", "macro:#1,#2!->x"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }

        let missing = expand_source("\\def\\pair#1,{[#1]}\\pair abc").unwrap_err();
        assert!(missing.message().contains("missing delimiter"));
    }

    #[test]
    fn macro_prefixes_control_paragraphs_protection_and_meaning() {
        let long = expand_source("\\long\\def\\wrap#1{[#1]}\\wrap{a\n\nb}").unwrap();
        assert_eq!(text(&long).trim(), "[a\nb]");

        let rejected = expand_source("\\def\\wrap#1{[#1]}\\wrap{a\n\nb}").unwrap_err();
        assert!(rejected.message().contains("paragraph ended"));

        let outer = expand_source("\\outer\\def\\once{ok}\\meaning\\once").unwrap();
        assert_eq!(text(&outer).trim(), "\\outer macro:->ok");

        let protected =
            expand_source("\\protected\\def\\keep{ok}\\keep \\edef\\saved{\\keep}\\meaning\\saved")
                .unwrap();
        assert_eq!(text(&protected).trim(), "okmacro:->\\keep");

        let global = expand_source("{\\global\\long\\def\\saved#1{[#1]}}\\saved{ok}").unwrap();
        assert_eq!(text(&global).trim(), "[ok]");
    }

    #[test]
    fn nested_groups_survive_argument_collection() {
        let events = expand_source("\\def\\id#1{#1}\\id{a {nested} b}").unwrap();

        assert_eq!(text(&events), "a nested b ");
    }

    #[test]
    fn bye_stops_expansion() {
        let events = expand_source("before \\bye after").unwrap();

        assert_eq!(text(&events), "before ");
    }

    #[test]
    fn builtins_produce_layout_events() {
        let events =
            expand_source("\\font\\tenbf=cmbx10\\def\\bf{\\tenbf}\\bf a\\newline b\\par c\\%");

        assert_eq!(text(&events.unwrap()), "a|b\nc% ");

        let hyphenated = expand_source("extra\\-ordinary").unwrap();
        assert!(hyphenated.contains(&Event::Hyphenation));
    }

    #[test]
    fn expands_dimension_and_penalty_assignments() {
        let events = expand_source(
            "\\hsize=200.5pt\\parindent=-1pc\\baselineskip=1.5in\\parskip=6mm\\vsize=1in\\linepenalty=25\\hyphenpenalty=1200\\bye",
        )
        .unwrap();

        assert_eq!(
            events,
            [
                Event::SetHSize(Scaled::from_sp(13_139_968)),
                Event::SetParIndent(Scaled::from_sp(-786_432)),
                Event::SetBaselineSkip(Scaled::from_sp(7_104_430)),
                Event::SetParSkip(Box::new(Glue::fixed(Scaled::from_sp(1_118_808)))),
                Event::SetVSize(Scaled::from_sp(4_736_287)),
                Event::SetLinePenalty(25),
                Event::SetHyphenPenalty(1200),
            ]
        );
    }

    #[test]
    fn expands_knuth_plass_pass_and_demerit_parameters() {
        let events = expand_source(
            "\\pretolerance=50\\tolerance=300\\emergencystretch=2.5pt\\exhyphenpenalty=75\\adjdemerits=123\\doublehyphendemerits=456\\finalhyphendemerits=789\\bye",
        )
        .unwrap();

        assert_eq!(
            events,
            [
                Event::SetPretolerance(50),
                Event::SetTolerance(300),
                Event::SetEmergencyStretch(Scaled::from_sp(163_840)),
                Event::SetExHyphenPenalty(75),
                Event::SetAdjDemerits(123),
                Event::SetDoubleHyphenDemerits(456),
                Event::SetFinalHyphenDemerits(789),
            ]
        );
    }

    #[test]
    fn expands_hyphenation_settings_and_exception_lists() {
        let events = expand_source(
            "\\language=0\\lefthyphenmin=3\\righthyphenmin=4\\looseness=-2\\hyphenation{As-so-ciate present}\\bye",
        )
        .unwrap();

        assert_eq!(
            events,
            [
                Event::SetLanguage(0),
                Event::SetLeftHyphenMin(3),
                Event::SetRightHyphenMin(4),
                Event::SetLooseness(-2),
                Event::HyphenationException(Box::new(HyphenationExceptionEvent {
                    language: 0,
                    word: "associate".to_owned(),
                    points: vec![2, 4],
                })),
                Event::HyphenationException(Box::new(HyphenationExceptionEvent {
                    language: 0,
                    word: "present".to_owned(),
                    points: Vec::new(),
                })),
            ]
        );
    }

    #[test]
    fn parses_additional_absolute_dimension_units() {
        for (source, expected_sp) in [("10sp", 10), ("1bp", 65_782), ("1cm", 1_864_680)] {
            let mut input = TokenInput::from_tokens(tokenize(source).unwrap());
            let value =
                parse_dimension_value(&mut input, Position { line: 1, column: 1 }, "test", false)
                    .unwrap();
            assert_eq!(value, Scaled::from_sp(expected_sp), "{source}");
        }
    }

    #[test]
    fn rejects_invalid_layout_assignments() {
        for (source, expected_message) in [
            ("\\hsize=12", "expected a unit"),
            ("\\hsize=2wat", "unknown unit"),
            ("\\hsize=1.pt", "digits after the decimal point"),
            ("\\hyphenpenalty=abc", "expected an integer"),
            ("\\linepenalty=1000001", "between 0 and 1000000"),
            ("\\hyphenpenalty=10001", "between -9999 and 10000"),
            ("\\pretolerance=-2", "between -1 and 10000"),
            ("\\tolerance=10001", "between 0 and 10000"),
            ("\\emergencystretch=-1pt", "cannot be negative"),
            ("\\adjdemerits=-1", "between 0 and 1000000000"),
            (
                "\\finalhyphendemerits=1000000001",
                "between 0 and 1000000000",
            ),
            ("\\language=256", "between 0 and 255"),
            ("\\lefthyphenmin=64", "between 0 and 63"),
            ("\\righthyphenmin=-1", "between 0 and 63"),
            ("\\looseness=1000001", "between -1000000 and 1000000"),
            ("\\hyphenation{-word}", "must start and end with a letter"),
            ("\\hyphenation{word-}", "must start and end with a letter"),
            (
                "\\hyphenation{word,}",
                "only ASCII letters, hyphens, and spaces",
            ),
            ("\\hyphenation{word", "unclosed braced word list"),
            ("\\hyphenation word", "expected '{'"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(
                error.message().contains(expected_message),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn groups_scope_font_and_macro_changes() {
        let events = expand_source(
            "\\font\\tenbf=cmbx10\\def\\bf{\\tenbf}\\def\\name{outer}{\\bf\\def\\name{inner}\\name} \\name",
        )
        .unwrap();

        assert!(events.contains(&Event::BeginGroup));
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Font(event)
                if matches!(&event.spec, FontSpec { name, at: None, .. } if name == "cmbx10")
        )));
        assert!(events.contains(&Event::EndGroup));
        assert_eq!(text(&events), "inner outer");

        let missing = expand_source("{\\def\\local{inside}}\\local").unwrap_err();
        assert!(
            missing
                .message()
                .contains("undefined control sequence \\local")
        );
    }

    #[test]
    fn rejects_unknown_commands_and_malformed_definitions() {
        let unknown = expand_source("\\missing").unwrap_err();
        assert!(unknown.message().contains("undefined control sequence"));

        let parameter = expand_source("\\def\\bad#1{#2}").unwrap_err();
        assert!(parameter.message().contains("not declared"));

        let too_many = expand_source("\\def\\many#1#2#3#4#5#6#7#8#9#10{}").unwrap_err();
        assert!(too_many.message().contains("at most nine parameters"));

        let argument = expand_source("\\def\\one#1{#1}\\one").unwrap_err();
        assert!(argument.message().contains("missing macro argument"));

        let closing = expand_source("}").unwrap_err();
        assert!(closing.message().contains("unexpected closing brace"));

        let opening = expand_source("{open").unwrap_err();
        assert!(opening.message().contains("unclosed grouping brace"));
    }

    #[test]
    fn font_shortcuts_require_format_setup_and_declarations_emit_font_events() {
        let missing = expand_source_catcodes("\\rm\\bf\\it").unwrap_err();
        assert!(missing.message().contains("undefined control sequence"));

        let format = "\\font\\tenrm=cmr10 \\font\\tenbf=cmbx10 \\font\\tenit=cmti10 \\def\\rm{\\tenrm}\\def\\bf{\\tenbf}\\def\\it{\\tenit}";
        let shortcuts = expand_source_catcodes(&format!("{format}\\rm\\bf\\it")).unwrap();
        let names: Vec<String> = shortcuts
            .into_iter()
            .filter_map(|event| match event {
                Event::Font(event) => Some(event.spec.name),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["cmr10", "cmbx10", "cmti10"]);

        let declared = expand_source_catcodes("\\font\\tenrm=cmr10 at 11pt\\tenrm Text").unwrap();
        assert!(declared.iter().any(|event| matches!(
            event,
            Event::Font(event)
                if matches!(
                    &event.spec,
                    FontSpec {
                        name,
                        at: Some(size),
                        ..
                    } if name == "cmr10" && *size == Scaled::whole_points(11)
                )
        )));
    }

    #[test]
    fn font_bindings_are_scoped_and_share_the_macro_namespace() {
        let events = expand_source(
            "\\font\\alias=cmr10\\alias{\\font\\alias=cmbx10\\alias}\\alias\\def\\alias{macro}\\alias",
        )
        .unwrap();
        let fonts: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                Event::Font(event) => Some(event.spec.name.clone()),
                _ => None,
            })
            .collect();

        assert_eq!(fonts, ["cmr10", "cmbx10", "cmr10"]);
        assert!(text(&events).contains("macro"));
    }

    #[test]
    fn rejects_malformed_or_unsafe_font_declarations() {
        for (source, expected_message) in [
            ("\\font", "expected a control word"),
            ("\\font\\bad", "font name"),
            ("\\font\\bad=../cmr10", "path separators"),
            ("\\font\\bad=cmr10 scaled 0", "between 1 and 32768"),
            ("\\font\\bad=cmr10 at 0pt", "greater than zero"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(
                error.message().contains(expected_message),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn stops_recursive_expansion() {
        let error = expand_source("\\def\\loop{\\loop}\\loop").unwrap_err();

        assert!(error.message().contains("expansion limit"));
    }

    #[test]
    fn global_definitions_survive_group_exit() {
        let events = expand_source(
            "{\\gdef\\outside{global}\\global\\def\\also{persisted}}\\outside\\ \\also",
        )
        .unwrap();

        assert_eq!(text(&events), "global persisted");
    }

    #[test]
    fn edef_and_xdef_expand_macro_bodies_before_storing_them() {
        let events = expand_source(
            "\\def\\seed{x}\\def\\a{\\seed}\\edef\\b{\\a\\noexpand\\a}\\def\\seed{y}\\b",
        )
        .unwrap();
        assert_eq!(text(&events), "xy");

        let global = expand_source(
            "{\\def\\seed{expanded}\\xdef\\saved{\\seed}}\\def\\seed{changed}\\saved",
        )
        .unwrap();
        assert_eq!(text(&global), "expanded");
    }

    #[test]
    fn let_copies_local_meanings_and_can_restore_them_after_a_group() {
        let events = expand_source(
            "\\def\\old{macro}\\let\\alias=\\old{\\let\\alias=\\relax\\alias}\\alias\\ \\alias",
        )
        .unwrap();

        assert_eq!(text(&events), "macro macro");

        let restored = expand_source("A\\par B\\let\\par=\\relax\\par C").unwrap();
        assert_eq!(text(&restored).trim(), "A\nBC");
    }

    #[test]
    fn expandafter_expands_its_second_token_before_reinserting_the_first() {
        let events =
            expand_source("\\def\\a{\\b}\\def\\b{old}\\expandafter\\def\\a{new}\\b").unwrap();

        assert_eq!(text(&events), "new");
    }

    #[test]
    fn csname_expands_names_and_defines_undefined_words_as_relax() {
        let invoked = expand_source("\\def\\foo{ok}\\csname foo\\endcsname").unwrap();
        assert_eq!(text(&invoked).trim(), "ok");

        let defined =
            expand_source("\\expandafter\\def\\csname made\\endcsname{yes}\\made").unwrap();
        assert_eq!(text(&defined).trim(), "yes");

        let scoped =
            expand_source("{\\csname localx\\endcsname}\\ifdefined\\localx F\\else T\\fi").unwrap();
        assert_eq!(text(&scoped).trim(), "T");

        let checked = expand_source(
            "\\ifcsname par\\endcsname T\\else F\\fi\n\\ifcsname missingx\\endcsname T\\else F\\fi",
        )
        .unwrap();
        assert_eq!(text(&checked).trim(), "TF");
    }

    #[test]
    fn string_meaning_and_detokenize_produce_literal_character_tokens() {
        for (source, expected) in [
            ("\\string\\foo", "\\foo"),
            ("\\string\\&", "\\&"),
            ("\\meaning\\relax", "\\relax"),
            ("\\meaning\\missing", "undefined"),
            ("\\detokenize{\\foo  a \\& {b}}", "\\foo a \\& {b}"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }

        let meaning =
            expand_source("\\def\\foo#1#2{ab#1c#2}\\edef\\shown{\\meaning\\foo}\\shown").unwrap();
        assert_eq!(text(&meaning).trim(), "macro:#1#2->ab#1c#2");

        let font =
            expand_source("\\font\\eleven=cmr10 at 11pt\\edef\\shown{\\meaning\\eleven}\\shown")
                .unwrap();
        assert_eq!(text(&font).trim(), "select font cmr10 at 11.0pt");
    }

    #[test]
    fn number_and_romannumeral_expand_their_operands() {
        for (source, expected) in [
            ("\\number -12", "-12"),
            ("\\number \"1F", "31"),
            ("\\number '17", "15"),
            ("\\number `A", "65"),
            ("\\def\\n{42}\\edef\\saved{\\number\\n}\\saved", "42"),
            ("\\romannumeral 2024", "mmxxiv"),
            ("\\romannumeral 0", ""),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn unexpanded_preserves_literal_tokens_in_edef_and_xdef() {
        let events =
            expand_source("\\def\\a{x}\\edef\\saved{\\unexpanded{\\a}}\\def\\a{y}\\saved").unwrap();
        assert_eq!(text(&events).trim(), "y");

        let expanded = expand_source("\\def\\a{x}\\edef\\saved{\\a}\\def\\a{y}\\saved").unwrap();
        assert_eq!(text(&expanded).trim(), "x");

        let meaning =
            expand_source("\\def\\a{x}\\edef\\saved{\\unexpanded{\\a}}\\meaning\\saved").unwrap();
        assert_eq!(text(&meaning).trim(), "macro:->\\a");
    }

    #[test]
    fn edef_evaluates_conditionals_while_expanding_its_body() {
        for (source, expected) in [
            (
                "\\def\\a{yes}\\edef\\saved{\\iftrue\\a\\else no\\fi}\\def\\a{no}\\saved",
                "yes",
            ),
            ("\\edef\\saved{\\ifnum 1<2 yes\\else no\\fi}\\saved", "yes"),
            (
                "\\edef\\saved{\\ifcase 1 zero\\or one\\else other\\fi}\\saved",
                "one",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn evaluates_numeric_character_and_case_conditions() {
        for (source, expected) in [
            ("\\ifnum 2<10 T\\else F\\fi", "T"),
            ("\\ifnum 2=3 T\\else F\\fi", "F"),
            ("\\ifnum -2=-2 T\\else F\\fi", "T"),
            ("\\ifdim 1in>2cm T\\else F\\fi", "T"),
            ("\\ifdim -1pt<0pt T\\else F\\fi", "T"),
            ("\\ifodd 7 T\\else F\\fi", "T"),
            ("\\ifodd -2 T\\else F\\fi", "F"),
            ("\\if 11 T\\else F\\fi", "T"),
            ("\\if 12 T\\else F\\fi", "F"),
            ("\\ifcat ab T\\else F\\fi", "T"),
            ("\\ifcat a1 T\\else F\\fi", "F"),
            ("\\def\\n{3}\\ifnum\\n=3 T\\else F\\fi", "T"),
            ("\\def\\one{1in}\\ifdim\\one>2cm T\\else F\\fi", "T"),
            ("\\unless\\ifnum 2>3 T\\else F\\fi", "T"),
            ("\\ifcase 0 zero\\or one\\else other\\fi", "zero"),
            ("\\ifcase 1 zero\\or one\\else other\\fi", "one"),
            ("\\ifcase 2 zero\\or one\\or two\\else other\\fi", "two"),
            ("\\ifcase 5 zero\\or one\\else other\\fi", "other"),
            ("\\ifcase 5 zero\\or one\\fi", ""),
            (
                "\\ifcase 1 skip\\iftrue x\\else y\\fi\\or one\\else other\\fi",
                "one",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn reports_the_supported_vertical_and_horizontal_modes() {
        for (source, expected) in [
            ("\\ifvmode V\\else H\\fi", "V"),
            (" \\ifvmode V\\else H\\fi", "V"),
            ("x\\ifhmode H\\else V\\fi", "xH"),
            ("x\\par\\ifvmode V\\else H\\fi", "x\nV"),
            ("\\unless\\ifvmode V\\else H\\fi", "H"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn distinguishes_inner_math_from_display_math() {
        let inline = expand_source("$\\ifinner T\\else F\\fi$").unwrap();
        assert_eq!(single_math_character(&inline), 'T');

        let display = expand_source("$$\\ifinner T\\else F\\fi$$").unwrap();
        assert_eq!(single_math_character(&display), 'F');

        let outside = expand_source("\\ifinner T\\else F\\fi").unwrap();
        assert_eq!(text(&outside).trim(), "F");
    }

    fn single_math_character(events: &[Event]) -> char {
        events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => match math.list.nodes.as_slice() {
                    [rutex_math::MathNode::Atom(atom)] => Some(char::from(atom.code)),
                    _ => None,
                },
                _ => None,
            })
            .expect("formula contains one math atom")
    }

    #[test]
    fn stops_streaming_expansion_when_the_sink_rejects_an_event() {
        let mut seen = Vec::new();
        let mut diagnostics = DiagnosticSink::new();
        let result = super::expand_source_into(
            "abc",
            &mut |event| {
                seen.push(event);
                Err(Error::at("stop", Position::default()))
            },
            &mut diagnostics,
        );

        assert!(result.unwrap_err().message().contains("stop"));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0], Event::Indent(Scaled::ZERO));
    }

    #[test]
    fn captures_message_and_error_diagnostics() {
        let mut events = Vec::new();
        let mut diagnostics = DiagnosticSink::new();
        expand_source_into_catcodes(
            "\\message{hello}ok",
            &mut |event| {
                events.push(event);
                Ok(())
            },
            &mut diagnostics,
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "ok");
        assert_eq!(diagnostics.entries()[0].level, DiagnosticLevel::Message);
        assert_eq!(diagnostics.entries()[0].message, "hello");

        let mut diagnostics = DiagnosticSink::new();
        expand_source_into_catcodes(
            "\\count0=7 \\showthe\\count0",
            &mut |_| Ok(()),
            &mut diagnostics,
        )
        .unwrap();
        assert_eq!(diagnostics.entries()[0].message, "7");

        let mut diagnostics = DiagnosticSink::new();
        let error =
            expand_source_into_catcodes("\\errmessage{gone}", &mut |_| Ok(()), &mut diagnostics)
                .unwrap_err();
        assert!(error.message().contains("gone"));
        assert_eq!(diagnostics.entries()[0].level, DiagnosticLevel::Error);
        assert_eq!(diagnostics.entries()[0].message, "gone");
    }

    #[test]
    fn collects_inline_and_display_math_atoms_and_spacing_classes() {
        let events = expand_source("before $x+y$ after").unwrap();
        let math = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some((math.display, &math.list)),
                _ => None,
            })
            .expect("math event was emitted");
        assert!(!math.0);
        let atoms: Vec<_> = math
            .1
            .nodes
            .iter()
            .map(|node| match node {
                rutex_math::MathNode::Atom(atom) => (atom.class, char::from(atom.code)),
                _ => panic!("plain atom expected"),
            })
            .collect();
        assert_eq!(
            atoms,
            [
                (rutex_math::AtomClass::Ord, 'x'),
                (rutex_math::AtomClass::Bin, '+'),
                (rutex_math::AtomClass::Ord, 'y'),
            ]
        );

        let display = expand_source("$$a=b$$").unwrap();
        assert!(display.iter().any(
            |event| matches!(event, Event::Math(math) if math.display && math.list.nodes.len() == 3)
        ));
    }

    #[test]
    fn records_equation_numbers_for_display_math_only() {
        let right = expand_source("$$a=b \\eqno (1)$$").unwrap();
        let (display, formula, number) = right
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => {
                    Some((math.display, &math.list, math.equation_number.as_ref()))
                }
                _ => None,
            })
            .expect("display math event was emitted");
        assert!(display);
        assert_eq!(formula.nodes.len(), 3);
        let number = number.expect("right equation number was recorded");
        assert_eq!(number.side, EquationSide::Right);
        assert_eq!(number.list.nodes.len(), 3);

        let left = expand_source("$$x\\leqno{12}$$").unwrap();
        let number = left
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => math.equation_number.as_ref(),
                _ => None,
            })
            .expect("left equation number was recorded");
        assert_eq!(number.side, EquationSide::Left);
        assert!(matches!(
            number.list.nodes.as_slice(),
            [rutex_math::MathNode::Group(_)]
        ));

        for (source, message) in [
            ("$x\\eqno y$", "display math"),
            ("\\eqno", "display math"),
            ("$${x\\eqno y}$$", "display math"),
            ("$$x\\eqno1\\leqno2$$", "already has an equation number"),
        ] {
            let error = expand_source(source).expect_err(source);
            assert!(
                error.to_string().contains(message),
                "unexpected error for {source}: {error}"
            );
        }
    }

    #[test]
    fn display_parameters_parse_glue_arithmetic_and_group_scope() {
        let events = expand_source(
            "\\abovedisplayskip=10pt plus 2pt minus 3pt \\belowdisplayshortskip=4pt \\predisplaypenalty=123 \\displaywidth=120pt {\\displayindent=5pt \\advance\\abovedisplayskip by 1pt}\\the\\displaywidth/\\the\\abovedisplayskip/\\the\\belowdisplayshortskip/\\the\\predisplaypenalty",
        )
        .unwrap();
        assert!(
            events.contains(&Event::SetAboveDisplaySkip(Box::new(Glue::new(
                Scaled::whole_points(10),
                Scaled::whole_points(2),
                Scaled::whole_points(3),
            ))))
        );
        assert!(
            events.contains(&Event::SetBelowDisplayShortSkip(Box::new(Glue::fixed(
                Scaled::whole_points(4)
            ))))
        );
        assert!(events.contains(&Event::SetPreDisplayPenalty(123)));
        assert!(events.contains(&Event::SetDisplayWidth(Scaled::whole_points(120))));
        let rendered = text(&events);
        assert!(rendered.contains("120.0pt/10.0pt plus 2.0pt minus 3.0pt/4.0pt/123"));
        assert!(
            expand_source("\\displaywidth=0pt")
                .unwrap_err()
                .to_string()
                .contains("greater than zero")
        );
    }

    #[test]
    fn math_mode_expands_macros_and_honors_ifmmode() {
        let events = expand_source("\\def\\var{x}$\\var + \\ifmmode1\\else0\\fi$").unwrap();
        let characters: Vec<_> = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(
                    math.list
                        .nodes
                        .iter()
                        .map(|node| match node {
                            rutex_math::MathNode::Atom(atom) => char::from(atom.code),
                            _ => panic!("plain atom expected"),
                        })
                        .collect(),
                ),
                _ => None,
            })
            .unwrap();
        assert_eq!(characters, ['x', '+', '1']);

        let outside = expand_source("\\ifmmode T\\else F\\fi").unwrap();
        assert_eq!(text(&outside).trim(), "F");
    }

    #[test]
    fn collects_superscripts_and_subscripts_on_math_atoms() {
        let events = expand_source("$x_i^2 + y^{10}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let rutex_math::MathNode::Script {
            base,
            superscript,
            subscript,
        } = &list.nodes[0]
        else {
            panic!("scripted atom expected");
        };
        assert!(matches!(**base, rutex_math::MathNode::Atom(atom) if atom.code == b'x'));
        assert!(matches!(
            superscript.as_deref().unwrap().nodes.as_slice(),
            [rutex_math::MathNode::Atom(atom)] if atom.code == b'2'
        ));
        assert!(matches!(
            subscript.as_deref().unwrap().nodes.as_slice(),
            [rutex_math::MathNode::Atom(atom)] if atom.code == b'i'
        ));

        let rutex_math::MathNode::Script {
            superscript: Some(sup),
            ..
        } = &list.nodes[2]
        else {
            panic!("y should carry a superscript");
        };
        let digits: Vec<_> = sup
            .nodes
            .iter()
            .map(|node| match node {
                rutex_math::MathNode::Atom(atom) => char::from(atom.code),
                _ => panic!("plain script atom expected"),
            })
            .collect();
        assert_eq!(digits, ['1', '0']);
    }

    #[test]
    fn parses_over_atop_and_above_math_fractions() {
        for (source, bar, thickness) in [
            ("$a\\over b$", true, None),
            ("$a\\atop b$", false, None),
            ("$a\\above 2pt b$", true, Some(131_072)),
        ] {
            let events = expand_source(source).unwrap();
            let list = events
                .iter()
                .find_map(|event| match event {
                    Event::Math(math) => Some(&math.list),
                    _ => None,
                })
                .unwrap();
            let rutex_math::MathNode::Fraction {
                numerator,
                denominator,
                bar: actual_bar,
                thickness_sp,
                ..
            } = &list.nodes[0]
            else {
                panic!("fraction node expected for {source}");
            };
            assert_eq!(numerator.nodes.len(), 1);
            assert_eq!(denominator.nodes.len(), 1);
            assert_eq!(*actual_bar, bar);
            assert_eq!(*thickness_sp, thickness);
        }
    }

    #[test]
    fn parses_overline_and_underline_math_wrappers() {
        for (source, overline) in [("$\\overline{abc}$", true), ("$\\underline x$", false)] {
            let events = expand_source(source).unwrap();
            let list = events
                .iter()
                .find_map(|event| match event {
                    Event::Math(math) => Some(&math.list),
                    _ => None,
                })
                .unwrap();
            match (&list.nodes[0], overline) {
                (rutex_math::MathNode::Overline(body), true)
                | (rutex_math::MathNode::Underline(body), false) => {
                    assert!(!body.nodes.is_empty());
                }
                _ => panic!("expected matching overline/underline node for {source}"),
            }
        }
    }

    #[test]
    fn parses_sqrt_radical_and_braced_math_groups() {
        for source in ["$\\sqrt{x+1}$", "$\\radical\"270370{x}$"] {
            let events = expand_source(source).unwrap();
            let list = events
                .iter()
                .find_map(|event| match event {
                    Event::Math(math) => Some(&math.list),
                    _ => None,
                })
                .unwrap();
            assert!(matches!(
                &list.nodes[0],
                rutex_math::MathNode::Radical { .. }
            ));
        }

        let events = expand_source("${x+y}^2$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Script {
                base,
                superscript: Some(_),
                ..
            } if matches!(&**base, rutex_math::MathNode::Group(_))
        ));
    }

    #[test]
    fn skewchar_assignments_are_global_readable_and_validated() {
        let events = expand_source(
            "\\font\\teni=cmmi10\\the\\skewchar\\teni/\\skewchar\\teni=-1\\relax\\the\\skewchar\\teni/\\skewchar\\teni='176{\\skewchar\\teni='175}\\the\\skewchar\\teni",
        )
        .unwrap();
        assert_eq!(text(&events), "0/-1/125");
        assert!(events.contains(&Event::SetSkewChar(Box::new(SkewCharEvent {
            font: "cmmi10".to_owned(),
            value: None,
        }))));
        assert!(events.contains(&Event::SetSkewChar(Box::new(SkewCharEvent {
            font: "cmmi10".to_owned(),
            value: Some(126),
        }))));
        assert!(events.contains(&Event::SetSkewChar(Box::new(SkewCharEvent {
            font: "cmmi10".to_owned(),
            value: Some(125),
        }))));

        for (source, message) in [
            (
                "\\font\\teni=cmmi10 \\skewchar\\teni=256",
                "between -1 and 255",
            ),
            ("\\skewchar\\undefined=1", "not a declared font"),
            ("\\skewchar x=1", "font control sequence"),
        ] {
            let error = expand_source(source).expect_err(source);
            assert!(
                error.to_string().contains(message),
                "unexpected error for {source}: {error}"
            );
        }
    }

    #[test]
    fn parses_math_accents_and_radicals() {
        let events =
            expand_source("$\\hat{x}+\\mathaccent\"707E{y}+\\radical\"270370{w}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let mut accents = Vec::new();
        let mut radicals = Vec::new();
        for node in &list.nodes {
            match node {
                rutex_math::MathNode::Accent { accent, body } => {
                    accents.push((accent.family, accent.code, body.nodes.len()));
                }
                rutex_math::MathNode::Radical { body, sign, .. } => {
                    radicals.push((*sign, body.nodes.len(), false));
                }
                _ => {}
            }
        }
        assert_eq!(accents, [(0, 0x5e, 1), (0, 0x7e, 1)]);
        let default_sign = rutex_math::Delimiter::new(2, 112, 3, 112);
        assert_eq!(radicals, [(default_sign, 1, false)]);

        for (source, message) in [
            ("\\hat", "inside math mode"),
            ("\\root", "undefined control sequence"),
            ("$\\mathaccent\"705E$", "missing its argument"),
        ] {
            let error = expand_source(source).expect_err(source);
            assert!(
                error.to_string().contains(message),
                "unexpected error for {source}: {error}"
            );
        }
    }

    #[test]
    fn parses_math_styles_and_explicit_atom_classes() {
        let events = expand_source("$\\displaystyle a\\mathbin{+}b\\scriptstyle x$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes[0],
            rutex_math::MathNode::Style(rutex_math::Style::Display)
        ));
        assert!(matches!(
            &list.nodes[2],
            rutex_math::MathNode::Class {
                class: rutex_math::AtomClass::Bin,
                ..
            }
        ));
        assert!(matches!(
            list.nodes[4],
            rutex_math::MathNode::Style(rutex_math::Style::Script)
        ));
    }

    #[test]
    fn parses_operator_limits_modifiers_and_integral_defaults() {
        let events = expand_source(
            "$\\sum\\limits_{i=1}^n \\sum\\nolimits_{i=1}^n \\sum\\displaylimits_{i=1}^n \\sum_{i=1}^n\\limits \\mathop{A}_1^2\\displaylimits \\int_0^1$",
        )
        .unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let operators: Vec<_> = list
            .nodes
            .iter()
            .filter_map(|node| match node {
                rutex_math::MathNode::Operator {
                    limits,
                    superscript,
                    subscript,
                    ..
                } => Some((*limits, superscript.is_some(), subscript.is_some())),
                _ => None,
            })
            .collect();

        assert_eq!(
            operators,
            [
                (LimitsMode::Limits, true, true),
                (LimitsMode::NoLimits, true, true),
                (LimitsMode::DisplayLimits, true, true),
                (LimitsMode::Limits, true, true),
                (LimitsMode::DisplayLimits, true, true),
                (LimitsMode::NoLimits, true, true),
            ]
        );
        assert_eq!(list.nodes.len(), 6);

        let aliased = expand_source("$\\let\\myint=\\int \\myint_0^1$").unwrap();
        let aliased_list = aliased
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            aliased_list.nodes.as_slice(),
            [rutex_math::MathNode::Operator {
                limits: LimitsMode::NoLimits,
                ..
            }]
        ));
    }

    #[test]
    fn rejects_limit_controls_without_a_preceding_operator() {
        for source in ["\\limits", "$\\limits$", "$x\\limits$", "$x^2\\nolimits$"] {
            assert!(expand_source(source).is_err(), "{source}");
        }
    }

    #[test]
    fn parses_mathchoice_branches_with_macros_in_every_style() {
        let events =
            expand_source("\\def\\a{A}$\\mathchoice{\\a}{\\a\\a}{\\a^2}{\\sqrt{\\a}}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let rutex_math::MathNode::Choice {
            display,
            text,
            script,
            script_script,
        } = &list.nodes[0]
        else {
            panic!("mathchoice node expected");
        };

        assert!(matches!(
            display.nodes.as_slice(),
            [rutex_math::MathNode::Atom(atom)] if atom.code == b'A'
        ));
        assert_eq!(text.nodes.len(), 2);
        assert!(matches!(
            script.nodes.as_slice(),
            [rutex_math::MathNode::Script {
                superscript: Some(_),
                ..
            }]
        ));
        assert!(matches!(
            script_script.nodes.as_slice(),
            [rutex_math::MathNode::Radical { .. }]
        ));
    }

    #[test]
    fn mathchoice_braces_scope_definitions_without_adding_a_group_atom() {
        let events = expand_source("$\\mathchoice{\\def\\pick{P}\\pick}{T}{S}{SS}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [rutex_math::MathNode::Choice { display, .. }]
                if matches!(display.nodes.as_slice(), [rutex_math::MathNode::Atom(atom)] if atom.code == b'P')
        ));
        assert!(expand_source("$\\mathchoice{\\def\\pick{P}}{}{}{}\\pick$").is_err());
    }

    #[test]
    fn rejects_mathchoice_outside_math_or_with_missing_fields() {
        assert!(expand_source("\\mathchoice{a}{b}{c}{d}").is_err());
        assert!(expand_source("$\\mathchoice{a}{b}{c}$").is_err());
    }

    #[test]
    fn parses_nested_scripts_wrappers_groups_and_group_fractions() {
        let events = expand_source("$x^{y^2}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let rutex_math::MathNode::Script {
            superscript: Some(outer),
            ..
        } = &list.nodes[0]
        else {
            panic!("outer script expected");
        };
        assert!(matches!(
            outer.nodes.as_slice(),
            [rutex_math::MathNode::Script {
                superscript: Some(inner),
                ..
            }] if matches!(
                inner.nodes.as_slice(),
                [rutex_math::MathNode::Atom(atom)] if atom.code == b'2'
            )
        ));

        let events = expand_source("$a+{b\\over c}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [
                rutex_math::MathNode::Atom(_),
                rutex_math::MathNode::Atom(_),
                rutex_math::MathNode::Group(body)
            ] if matches!(body.nodes.as_slice(), [rutex_math::MathNode::Fraction { .. }])
        ));

        let events = expand_source("$\\overline{\\sqrt{x_1}}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Overline(body)
                if matches!(body.nodes.as_slice(), [rutex_math::MathNode::Radical { body: inner, .. }]
                    if matches!(inner.nodes.as_slice(), [rutex_math::MathNode::Script { .. }]))
        ));

        let events = expand_source("$\\mathbin{\\mathrel{x}}$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Class {
                class: rutex_math::AtomClass::Bin,
                body,
            } if matches!(body.nodes.as_slice(), [rutex_math::MathNode::Class {
                class: rutex_math::AtomClass::Rel,
                ..
            }])
        ));
    }

    #[test]
    fn parses_left_right_delimiters_controls_and_null_sides() {
        let events = expand_source("$\\left(x+y\\right)$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Fenced {
                left: Some(left),
                right: Some(right),
                body,
            } if left.small_code == b'('
                && left.large_code == 0
                && right.small_code == b')'
                && right.large_code == 1
                && body.nodes.len() == 3
        ));

        for (source, left_family, left_code, right_family, right_code) in [
            ("$\\left\\{x\\right\\}$", 2, 102, 2, 103),
            ("$\\left\\langle x\\right\\rangle$", 2, 104, 2, 105),
            ("$\\left\\lfloor x\\right\\rfloor$", 2, 98, 2, 99),
        ] {
            let events = expand_source(source).unwrap();
            let list = events
                .iter()
                .find_map(|event| match event {
                    Event::Math(math) => Some(&math.list),
                    _ => None,
                })
                .unwrap();
            assert!(
                matches!(
                    &list.nodes[0],
                    rutex_math::MathNode::Fenced {
                        left: Some(left),
                        right: Some(right),
                        ..
                    } if left.small_family == left_family
                        && left.small_code == left_code
                        && right.small_family == right_family
                        && right.small_code == right_code
                ),
                "{source}"
            );
        }

        let null_left = expand_source("$\\left.x\\right|$").unwrap();
        let list = null_left
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Fenced {
                left: None,
                right: Some(right),
                ..
            } if right.small_code == 106 && right.large_code == 12
        ));

        let middle = expand_source("$\\left\\{x\\middle|y\\right\\}$").unwrap();
        let list = middle
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Fenced { body, .. }
                if matches!(
                    body.nodes.as_slice(),
                    [
                        rutex_math::MathNode::Atom(_),
                        rutex_math::MathNode::Middle(Some(middle)),
                        rutex_math::MathNode::Atom(_),
                    ] if middle.small_code == 106 && middle.large_code == 12
                )
        ));

        let expanded = expand_source("\\def\\lp{(} $\\left\\lp x\\right)$").unwrap();
        assert!(expanded.iter().any(|event| matches!(
            event,
            Event::Math(math)
                if matches!(&math.list.nodes[0], rutex_math::MathNode::Fenced { left: Some(_), .. })
        )));
    }

    #[test]
    fn rejects_malformed_or_unmatched_math_fences() {
        for (source, expected) in [
            ("\\left(x\\right)", "only allowed inside math mode"),
            ("$\\left(x$", "missing matching \\right"),
            ("$\\left(x}\\right)$", "missing matching \\right"),
            ("$x\\right)$", "no matching \\left"),
            ("$\\left x\\right)$", "unsupported math delimiter"),
            ("$\\left\\sqrt{x}\\right)$", "is not a math delimiter"),
            (
                "$\\middle|$",
                "only allowed directly inside \\left...\\right",
            ),
            (
                "$\\left({x\\middle|y}\\right)$",
                "only allowed directly inside \\left...\\right",
            ),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(error.message().contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn mathchar_mathchardef_and_plain_symbols_build_family_atoms() {
        let events = expand_source("\\mathchardef\\foo=\"4301$\\foo\\mathchar\"1234$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let atoms: Vec<_> = list
            .nodes
            .iter()
            .map(|node| match node {
                rutex_math::MathNode::Atom(atom) => (atom.class, atom.family, atom.code),
                _ => panic!("mathchar atom expected"),
            })
            .collect();
        assert_eq!(
            atoms,
            [
                (rutex_math::AtomClass::Open, 3, 1),
                (rutex_math::AtomClass::Op, 2, 0x34),
            ]
        );

        let events = expand_source("$\\alpha\\sum\\le\\infty$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        let atoms: Vec<_> = list
            .nodes
            .iter()
            .map(|node| match node {
                rutex_math::MathNode::Atom(atom) => (atom.class, atom.family, atom.code),
                _ => panic!("plain symbol atom expected"),
            })
            .collect();
        assert_eq!(
            atoms,
            [
                (rutex_math::AtomClass::Ord, 1, 0x0b),
                (rutex_math::AtomClass::Op, 3, 0x50),
                (rutex_math::AtomClass::Rel, 2, 0x14),
                (rutex_math::AtomClass::Ord, 2, 0x31),
            ]
        );
    }

    #[test]
    fn mathchardef_is_scoped_copyable_and_reports_its_mathchar_meaning() {
        let restored =
            expand_source("\\mathchardef\\foo=\"010B{\\mathchardef\\foo=\"010C}\\meaning\\foo")
                .unwrap();
        assert_eq!(text(&restored).trim(), "\\mathchar\"010B");

        let global = expand_source("{\\global\\mathchardef\\foo=\"2201}\\meaning\\foo").unwrap();
        assert_eq!(text(&global).trim(), "\\mathchar\"2201");

        let copied = expand_source("\\mathchardef\\foo=\"010B\\let\\bar=\\foo$\\bar$").unwrap();
        let list = copied
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [rutex_math::MathNode::Atom(atom)] if atom.family == 1 && atom.code == 0x0b
        ));

        let undefined = expand_source("{\\mathchardef\\foo=\"010B}\\meaning\\foo").unwrap();
        assert_eq!(text(&undefined).trim(), "undefined");
    }

    #[test]
    fn rejects_invalid_mathchar_definitions_and_use_outside_math() {
        for (source, expected) in [
            ("\\mathchar\"0231", "only allowed inside math mode"),
            ("\\alpha", "only allowed inside math mode"),
            (
                "$\\mathchar\"8000$",
                "mathchar value must be between 0 and 32767",
            ),
            (
                "\\mathchardef\\foo=\"8000",
                "mathchar value must be between 0 and 32767",
            ),
            (
                "\\mathchardef 1=2",
                "expected a control sequence after \\mathchardef",
            ),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(error.message().contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn mathcode_customizes_characters_with_group_and_formula_scopes() {
        let events = expand_source("\\mathcode`\\A=\"7142 $A$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [rutex_math::MathNode::Atom(atom)]
                if atom.class == rutex_math::AtomClass::Ord
                    && atom.family == 1
                    && atom.code == 0x42
        ));

        let scoped = expand_source("{\\mathcode`\\A=\"7142 $A$}$A$").unwrap();
        let codes: Vec<_> = scoped
            .iter()
            .filter_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .map(|list| match &list.nodes[0] {
                rutex_math::MathNode::Atom(atom) => atom.code,
                _ => panic!("atom expected"),
            })
            .collect();
        assert_eq!(codes, [0x42, 0x41]);

        let local = expand_source("$A{\\mathcode`\\A=\"7142 A}A$").unwrap();
        let list = local
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [
                rutex_math::MathNode::Atom(first),
                rutex_math::MathNode::Group(body),
                rutex_math::MathNode::Atom(last),
            ] if first.code == 0x41
                && matches!(body.nodes.as_slice(), [rutex_math::MathNode::Atom(inner)] if inner.code == 0x42)
                && last.code == 0x41
        ));

        let relation = expand_source("\\mathcode`\\+=\"303D $+$").unwrap();
        let list = relation
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Atom(atom)
                if atom.class == rutex_math::AtomClass::Rel
                    && atom.family == 0
                    && atom.code == b'='
        ));

        let ignored = expand_source("$a\\mathcode`b=\"8000 b$").unwrap();
        let list = ignored
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert_eq!(list.nodes.len(), 1);
    }

    #[test]
    fn fam_overrides_class_seven_characters_and_restores_by_scope() {
        let events = expand_source("$A{\\fam=2 A}{\\fam=0 A}A$").unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [
                rutex_math::MathNode::Atom(first),
                rutex_math::MathNode::Group(second),
                rutex_math::MathNode::Group(third),
                rutex_math::MathNode::Atom(last),
            ] if first.family == 1
                && matches!(second.nodes.as_slice(), [rutex_math::MathNode::Atom(atom)] if atom.family == 2)
                && matches!(third.nodes.as_slice(), [rutex_math::MathNode::Atom(atom)] if atom.family == 0)
                && last.family == 1
        ));

        let packed = expand_source("$\\fam=2\\mathchar\"7000$").unwrap();
        let list = packed
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            &list.nodes[0],
            rutex_math::MathNode::Atom(atom) if atom.family == 2 && atom.code == 0
        ));

        let external = expand_source("\\fam=3 $A$\\fam=-1 $A$").unwrap();
        let families: Vec<_> = external
            .iter()
            .filter_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .map(|list| match &list.nodes[0] {
                rutex_math::MathNode::Atom(atom) => atom.family,
                _ => panic!("atom expected"),
            })
            .collect();
        assert_eq!(families, [1, 1]);
    }

    #[test]
    fn mathfont_assignments_resolve_aliases_and_restore_after_groups() {
        let events = expand_source_catcodes(
            "\\font\\body=cmmi10 at 12pt \\textfont1=\\body $x$ {\\scriptfont1=cmmi10 at 6pt $x^y$} $x^y$",
        )
        .unwrap();
        let fonts: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Math(math) => Some(&math.fonts),
                _ => None,
            })
            .collect();
        assert_eq!(fonts.len(), 3);
        assert_eq!(
            fonts[0]
                .get(MathFontStyle::Text, 1)
                .and_then(|spec| spec.at),
            Some(Scaled::whole_points(12))
        );
        assert!(fonts[0].get(MathFontStyle::Script, 1).is_none());
        assert_eq!(
            fonts[1]
                .get(MathFontStyle::Script, 1)
                .and_then(|spec| spec.at),
            Some(Scaled::whole_points(6))
        );
        assert!(fonts[2].get(MathFontStyle::Script, 1).is_none());
    }

    #[test]
    fn rejects_invalid_mathcode_fam_and_mathfont_assignments() {
        for (source, expected) in [
            (
                "\\mathcode256=0",
                "mathcode character must be between 0 and 255",
            ),
            (
                "\\mathcode`A=\"8001",
                "mathcode value must be between 0 and 32768",
            ),
            ("\\fam=16", "fam value must be between -1 and 15"),
            ("\\fam=-2", "fam value must be between -1 and 15"),
            (
                "\\textfont16=cmr10",
                "math family index must be between 0 and 15",
            ),
            (
                "\\textfont0=bad/name",
                "font names cannot contain path separators",
            ),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(error.message().contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn rejects_unclosed_or_unsupported_math_input() {
        for (source, expected) in [
            ("$x", "missing a closing $"),
            ("$^2$", "script marker has no base atom"),
            ("$x^$", "math construct is missing its argument"),
            ("$x^2^3$", "duplicate script on the same atom"),
            ("$x^{y^}$", "math construct is missing its argument"),
            ("$x^{y$", "math construct is missing its argument"),
            ("$\\over b$", "fraction command is missing its numerator"),
            ("$a\\over$", "fraction is missing its denominator"),
            ("$a\\over b\\over c$", "duplicate fraction command"),
            ("$x^{a\\over}$", "fraction is missing its denominator"),
            (
                "$x^\\sqrt{y}$",
                "nested unbraced math arguments require braces",
            ),
            ("$\\underline{x$", "math construct is missing its argument"),
            ("\\mathbin{+}", "only allowed inside math mode"),
            ("$a\\mathbin$", "math class command is missing its argument"),
            ("x^2", "only allowed inside math mode"),
            ("$a\n\nb$", "paragraph ended inside math mode"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(error.message().contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn rejects_malformed_expansion_primitives() {
        for (source, expected_message) in [
            ("\\csname foo", "missing matching \\endcsname"),
            ("\\endcsname", "unexpected \\endcsname"),
            ("\\string", "\\string requires a following token"),
            ("\\detokenize{x", "unclosed group"),
            ("\\or", "unexpected \\or"),
            ("\\ifnum 1=", "expected an integer"),
            ("\\ifdim 1in>", "expected a dimension"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(
                error.message().contains(expected_message),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn count_registers_support_definitions_arithmetic_and_the() {
        for (source, expected) in [
            ("\\count0=5\\relax\\the\\count0", "5"),
            (
                "\\count0=5\\count1=-2\\advance\\count0 by \\count1\\relax\\number\\count0",
                "3",
            ),
            (
                "\\countdef\\foo=2\\relax\\foo=7\\multiply\\foo by 3\\divide\\foo by 2\\relax\\the\\foo",
                "10",
            ),
            ("\\countdef\\foo=2\\relax\\meaning\\foo", "\\count2"),
            (
                "\\count0=12\\relax\\edef\\saved{\\the\\count0}\\saved",
                "12",
            ),
            ("\\count0=3\\relax\\ifodd\\count0 T\\else F\\fi", "T"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn dimen_registers_integrate_with_parameters_and_dimension_scanners() {
        for (source, expected) in [
            (
                "\\dimen0=1.5pt\\dimen1=0.5pt\\advance\\dimen0 by \\dimen1\\relax\\the\\dimen0",
                "2.0pt",
            ),
            (
                "\\dimen0=1pt\\multiply\\dimen0 by 3\\divide\\dimen0 by 2\\relax\\the\\dimen0",
                "1.5pt",
            ),
            (
                "\\dimendef\\gap=3\\relax\\gap=1pt\\relax\\ifdim\\gap<2pt T\\else F\\fi",
                "T",
            ),
            ("\\dimendef\\gap=3\\relax\\meaning\\gap", "\\dimen3"),
            ("\\dimen0=3pt\\hsize=\\dimen0\\relax\\the\\hsize", "3.0pt"),
            (
                "\\hsize=10pt\\advance\\hsize by 1in\\relax\\the\\hsize",
                "82.27pt",
            ),
            (
                "\\parindent=12pt\\multiply\\parindent by 2\\relax\\the\\parindent",
                "24.0pt",
            ),
            (
                "\\tolerance=100\\advance\\tolerance by 50\\relax\\number\\tolerance",
                "150",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn register_and_parameter_assignments_restore_at_group_exit() {
        let scoped = expand_source(
            "\\count0=1\\dimen0=1pt\\hsize=10pt{\\count0=2\\dimen0=2pt\\hsize=20pt\\the\\count0/\\the\\dimen0/\\the\\hsize}\\the\\count0/\\the\\dimen0/\\the\\hsize",
        )
        .unwrap();
        assert_eq!(text(&scoped).trim(), "2/2.0pt/20.0pt1/1.0pt/10.0pt");

        let global = expand_source(
            "\\count0=1\\hsize=10pt{\\global\\count0=9\\global\\hsize=20pt}\\the\\count0/\\the\\hsize",
        )
        .unwrap();
        assert_eq!(text(&global).trim(), "9/20.0pt");
    }

    #[test]
    fn skip_registers_parse_glue_and_arithmetic() {
        for (source, expected) in [
            (
                "\\skip0=1pt plus 2pt minus 3pt\\relax\\the\\skip0",
                "1.0pt plus 2.0pt minus 3.0pt",
            ),
            (
                "\\skip0=2pt\\advance\\skip0 by 1pt plus 1pt\\relax\\the\\skip0",
                "3.0pt plus 1.0pt",
            ),
            (
                "\\skip0=2pt plus 4pt minus 6pt\\multiply\\skip0 by 2\\relax\\the\\skip0",
                "4.0pt plus 8.0pt minus 12.0pt",
            ),
            (
                "\\skip0=1pt plus 2pt\\divide\\skip0 by 2\\relax\\the\\skip0",
                "0.5pt plus 1.0pt",
            ),
            (
                "\\skipdef\\gap=4\\relax\\gap=3pt\\relax\\meaning\\gap",
                "\\skip4",
            ),
            ("\\skip0=1pt{\\skip0=2pt}\\relax\\the\\skip0", "1.0pt"),
            (
                "\\skip1=1pt plus 2pt\\skip0=\\skip1\\relax\\the\\skip0",
                "1.0pt plus 2.0pt",
            ),
            (
                "\\skip1=2pt\\skip0=1pt\\advance\\skip0 by \\skip1\\relax\\the\\skip0",
                "3.0pt",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn muskip_registers_and_named_parameters_parse_mu_glue() {
        for (source, expected) in [
            (
                "\\muskip0=4mu plus 2mu minus 4mu\\relax\\the\\muskip0",
                "4.0mu plus 2.0mu minus 4.0mu",
            ),
            (
                "\\medmuskip=4mu plus 2mu minus 4mu\\advance\\medmuskip by 1mu minus 1mu\\relax\\the\\medmuskip",
                "5.0mu plus 2.0mu minus 5.0mu",
            ),
            (
                "\\muskip0=4mu plus 2mu minus 4mu\\multiply\\muskip0 by 2\\relax\\the\\muskip0",
                "8.0mu plus 4.0mu minus 8.0mu",
            ),
            (
                "\\muskip0=5mu\\divide\\muskip0 by 2\\relax\\the\\muskip0",
                "2.5mu",
            ),
            (
                "\\muskipdef\\gap=7\\relax\\gap=1.5mu plus 0.5mu\\relax\\meaning\\gap",
                "\\muskip7",
            ),
            ("\\muskip0=1mu{\\muskip0=2mu}\\relax\\the\\muskip0", "1.0mu"),
            (
                "\\thinmuskip=5mu plus 2mu\\muskip1=\\thinmuskip\\relax\\the\\muskip1",
                "5.0mu plus 2.0mu",
            ),
            (
                "\\thinmuskip=7mu{\\thinmuskip=2mu}\\relax\\the\\thinmuskip",
                "7.0mu",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn parses_mskip_mkern_and_nonscript_nodes() {
        let events =
            expand_source("$a\\mskip 18mu plus 2mu minus 3mu\\mkern-4mu\\nonscript\\mskip2mu b$")
                .unwrap();
        let list = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(&math.list),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            list.nodes.as_slice(),
            [
                rutex_math::MathNode::Atom(_),
                rutex_math::MathNode::MathGlue(glue),
                rutex_math::MathNode::MathKern(kern),
                rutex_math::MathNode::NoScript,
                rutex_math::MathNode::MathGlue(_),
                rutex_math::MathNode::Atom(_),
            ] if *glue
                == MuGlue::new(
                    Mu::from_whole(18),
                    Mu::from_whole(2),
                    Mu::from_whole(3)
                )
                && *kern == Mu::from_whole(-4)
        ));
    }

    #[test]
    fn math_spacing_assignments_carry_formula_snapshots_and_inline_nodes() {
        let events = expand_source(
            "\\medmuskip=6mu plus 2mu minus 3mu $x\\thinmuskip=7mu+y$\\par\\the\\thinmuskip",
        )
        .unwrap();
        let (kind, value) = events
            .iter()
            .find_map(|event| match event {
                Event::Math(math) => math.list.nodes.iter().find_map(|node| match node {
                    rutex_math::MathNode::SetMuSkip { kind, value } => Some((*kind, *value)),
                    _ => None,
                }),
                _ => None,
            })
            .unwrap();
        assert_eq!(kind, MuSkipKind::Thin);
        assert_eq!(value, MuGlue::fixed(Mu::from_whole(7)));
        assert!(matches!(
            events.iter().find(|event| matches!(event, Event::SetMuSkip { .. })),
            Some(Event::SetMuSkip {
                kind: MuSkipKind::Med,
                value,
            }) if *value == MuGlue::new(Mu::from_whole(6), Mu::from_whole(2), Mu::from_whole(3))
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Math(math)
                if math.spacing.med_mu_skip
                    == MuGlue::new(Mu::from_whole(6), Mu::from_whole(2), Mu::from_whole(3))
                    && math.spacing.thin_mu_skip == MuGlue::fixed(Mu::from_whole(3))
        )));
        assert_eq!(text(&events).trim(), "3.0mu");
    }

    #[test]
    fn rejects_invalid_math_spacing_units_and_contexts() {
        for source in [
            "\\mskip 1mu",
            "\\mkern 1mu",
            "\\nonscript",
            "$\\mskip 1pt$",
            "$\\mkern 1pt$",
            "\\thinmuskip=1pt",
        ] {
            assert!(expand_source(source).is_err(), "{source}");
        }
    }

    #[test]
    fn token_registers_store_lists_and_the_preserves_them_in_edef() {
        for (source, expected) in [
            ("\\def\\a{value}\\toks0={\\a}\\the\\toks0", "value"),
            ("\\toks1={world}\\toks0=\\toks1\\relax\\the\\toks0", "world"),
            (
                "\\def\\a{value}\\toks0={\\a}\\edef\\saved{\\the\\toks0}\\meaning\\saved",
                "macro:->\\a",
            ),
            (
                "\\toksdef\\bucket=3\\relax\\bucket={hi}\\relax\\the\\bucket",
                "hi",
            ),
            ("{\\toks0={inside}}\\the\\toks0", ""),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn afterassignment_and_aftergroup_queue_following_tokens() {
        let assigned =
            expand_source("\\def\\after{A}\\afterassignment\\after\\count0=5\\relax\\the\\count0")
                .unwrap();
        assert_eq!(text(&assigned).trim(), "A5");

        let grouped = expand_source("\\def\\after{A}{\\aftergroup\\after X}Y").unwrap();
        assert_eq!(text(&grouped).trim(), "XAY");
    }

    #[test]
    fn noexpand_and_unexpanded_protect_tokens_in_the_main_stream() {
        for (source, expected) in [
            ("\\def\\a{X}\\noexpand\\a Y", "Y"),
            ("\\def\\a{X}\\unexpanded{\\a}", ""),
            ("\\unexpanded{hello}", "hello"),
            ("\\unexpanded{\\def\\a{ok}}\\a", "ok"),
            ("\\def\\a{X}\\expandafter\\def\\noexpand\\b{ok}\\b", "ok"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn expanded_fully_expands_a_group_before_continuing() {
        for (source, expected) in [
            ("\\def\\a{x}\\expanded{\\a}", "x"),
            (
                "\\def\\a{\\b}\\def\\b{x}\\edef\\saved{\\expanded{\\a}}\\meaning\\saved",
                "macro:->x",
            ),
            ("\\def\\a{x}\\expanded{\\number 12\\relax\\a}", "12x"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn futurelet_copies_the_next_meaning_and_preserves_both_tokens() {
        let events = expand_source("\\def\\see{S}\\futurelet\\next\\see x\\meaning\\next").unwrap();
        assert_eq!(text(&events).trim(), "Sxthe letter x");

        let macro_events =
            expand_source("\\def\\see{S}\\def\\look{L}\\futurelet\\next\\see\\look\\meaning\\next")
                .unwrap();
        assert_eq!(text(&macro_events).trim(), "SLmacro:->L");

        let missing = expand_source("\\futurelet\\next\\see").unwrap_err();
        assert!(missing.message().contains("lookahead"));
    }

    #[test]
    fn uppercase_and_lowercase_transform_character_tokens_only() {
        for (source, expected) in [
            ("\\uppercase{abc 123}", "ABC 123"),
            ("\\lowercase{ABC-X}", "abc-x"),
            ("\\def\\foo{ok}\\uppercase{a\\foo Z}", "AokZ"),
            (
                "\\def\\a{hello}\\edef\\saved{\\uppercase{\\a}}\\saved",
                "HELLO",
            ),
            (
                "\\def\\a{hello}\\edef\\saved{\\uppercase{\\a}}\\meaning\\saved",
                "macro:->\\uppercase {hello}",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn rejects_invalid_register_operations() {
        for (source, expected_message) in [
            ("\\count256=1", "between 0 and 255"),
            ("\\countdef\\bad=256", "between 0 and 255"),
            ("\\divide\\count0 by 0", "division by zero"),
            (
                "\\the\\relax",
                "only count, dimen, skip, muskip, and toks registers",
            ),
            ("\\advance\\count0", "expected an integer"),
            ("\\aftergroup\\relax", "requires an open group"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(
                error.message().contains(expected_message),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn evaluates_boolean_conditions_and_skips_nested_false_branches() {
        for (source, expected) in [
            ("\\iftrue T\\else F\\fi", "T"),
            ("\\iffalse T\\else F\\fi", "F"),
            ("\\ifdefined\\missing T\\else F\\fi", "F"),
            ("\\ifdefined\\par T\\else F\\fi", "T"),
            ("\\unless\\iffalse T\\else F\\fi", "T"),
            (
                "\\def\\same{s}\\let\\alias=\\same\\ifx\\same\\alias T\\else F\\fi",
                "T",
            ),
            ("\\iffalse A\\iftrue B\\else C\\fi D\\else E\\fi", "E"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }

        let unclosed = expand_source("\\iftrue text").unwrap_err();
        assert!(unclosed.message().contains("missing matching \\fi"));
    }

    #[test]
    fn catcode_changes_apply_to_later_source_in_the_same_stream() {
        assert_eq!(
            text(&expand_source("\\catcode`\\@=11\n\\def\\foo@bar{OK}\\foo@bar\\bye").unwrap())
                .trim(),
            "OK"
        );
        assert_eq!(
            text(
                &expand_source(
                    "\\def\\enableat{\\catcode`\\@=11 }\\enableat\\def\\foo@{OK}\\foo@\\bye"
                )
                .unwrap()
            )
            .trim(),
            "OK"
        );
    }

    #[test]
    fn catcode_assignments_are_group_scoped_unless_global() {
        assert_eq!(
            text(
                &expand_source(
                    "\\catcode`\\@=11\n\\def\\foo@bar{A}{\\catcode`\\@=12 \\def\\foo{B}\\foo}\\foo@bar\\bye"
                )
                .unwrap()
            )
            .trim(),
            "BA"
        );
        assert_eq!(
            text(&expand_source("{\\global\\catcode`\\@=11}\\def\\x@{X}\\x@\\bye").unwrap()).trim(),
            "X"
        );
    }

    #[test]
    fn catcode_supports_active_parameter_other_and_ignored_characters() {
        assert_eq!(
            text(&expand_source("\\catcode`\\~=13 \\def~{T}~{\\catcode`\\~=12 ~}~\\bye").unwrap())
                .trim(),
            "T~T"
        );
        assert_eq!(
            text(
                &expand_source("\\catcode`\\@=6 \\def\\pair@1@2{[@2:@1]}\\pair{one}{two}\\bye")
                    .unwrap()
            )
            .trim(),
            "[two:one]"
        );
        assert_eq!(
            text(&expand_source("\\catcode`\\%=12\n100% ready\\bye").unwrap()).trim(),
            "100% ready"
        );
        assert_eq!(
            text(&expand_source("\\catcode`\\#=12\nvalue #1\\bye").unwrap()).trim(),
            "value #1"
        );
        assert_eq!(
            text(&expand_source("\\catcode`\\@=9 a@b\\bye").unwrap()).trim(),
            "ab"
        );
        assert_eq!(
            text(&expand_source("\\catcode`\\@=11 \\the\\catcode`\\@\\bye").unwrap()).trim(),
            "11"
        );
    }

    #[test]
    fn catcode_recognizes_caret_notation_and_reports_invalid_or_unsupported_use() {
        let events = expand_source("\\catcode`\\^^K=7 $x^^K2$\\bye").unwrap();
        let list = events
            .into_iter()
            .find_map(|event| match event {
                Event::Math(math) => Some(math.list),
                _ => None,
            })
            .expect("scripted math list");
        assert!(matches!(
            list.nodes.as_slice(),
            [rutex_math::MathNode::Script {
                superscript: Some(sup),
                ..
            }] if matches!(sup.nodes.as_slice(), [rutex_math::MathNode::Atom(atom)] if atom.code == b'2')
        ));

        for (source, expected) in [
            ("\\catcode`\\@=16", "between 0 and 15"),
            ("a & b", "alignment tab"),
            ("~", "undefined active character '~'"),
        ] {
            let error = expand_source(source).unwrap_err();
            assert!(error.message().contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn catcode_can_make_physical_endlines_active() {
        let events = expand_source("\\catcode`\\^^M=13\n\\let^^M\\par\nA\nB\\bye").unwrap();
        assert_eq!(text(&events).trim(), "A\nB");
    }

    #[test]
    fn chardef_and_let_aliases_support_numbers_symbols_and_groups() {
        let events = expand_source(
            "\\chardef\\active=13 \\chardef\\foo=65 \\foo\\count0=\\foo \\the\\count0\n\\let\\bgroup={ \\let\\egroup=} \\bgroup\\def\\local{x}\\egroup\\ifdefined\\local F\\else T\\fi",
        )
        .unwrap();
        let normalized = text(&events)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(normalized, "A65 T");
    }

    #[test]
    fn character_code_tables_are_scoped_and_readable() {
        let events = expand_source(
            "\\uccode`q=`Z \\lccode`Q=`z \\sfcode`A=999 \\delcode`\\(=42 \\uppercase{q}\\lowercase{Q}\\the\\sfcode`A/\\the\\delcode`\\( {\\uccode`q=0 \\uppercase{q}}\\uppercase{q}",
        )
        .unwrap();
        let compact: String = text(&events)
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        assert_eq!(compact, "Zz999/42qZ");
    }

    #[test]
    fn message_write_patterns_and_output_are_consumed_without_body_events() {
        let events = expand_source(
            "\\message{hidden}\\immediate\\write-1{log}\\patterns{ab1c}\\output{\\plainoutput}",
        )
        .unwrap();
        assert_eq!(
            events,
            [
                Event::HyphenationPatterns(Box::new(HyphenationPatternsEvent {
                    language: 0,
                    patterns: vec!["ab1c".to_owned()],
                })),
                Event::SetOutputRoutine(true),
            ]
        );

        let error = expand_source("\\errmessage{stop here}").unwrap_err();
        assert!(error.message().contains("stop here"));
    }

    #[test]
    fn font_scaled_and_parskip_glue_are_recorded() {
        let events =
            expand_source("\\font\\body=cmr10 scaled 1200\\body\\parskip=0pt plus 1pt").unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            Event::Font(font) if font.spec.name == "cmr10" && font.spec.scale == Some(1200)
        )));
        assert!(events.contains(&Event::SetParSkip(Box::new(Glue::new(
            Scaled::ZERO,
            Scaled::whole_points(1),
            Scaled::ZERO,
        )))));
    }

    #[test]
    fn arithmetic_accepts_implicit_by_and_dimen_register_units() {
        let events = expand_source(
            "\\dimen0=2pt\\dimen1=1.5\\dimen0\\advance\\count0 4\\relax\\the\\dimen1/\\the\\count0",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "3.0pt/4");
    }

    #[test]
    fn fill_glue_skips_penalties_and_end_emit_ordered_events() {
        let events = expand_source(
            "a\\hfil b\\hfill c\\hfilneg d\\hss e\\vfil f\\vfill g\\vfilneg h\\vss i\\hskip 2pt plus 3pt j\\vskip 4pt minus 1pt\\penalty-20000\\end ignored",
        )
        .unwrap();

        let glues: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Glue(glue) => Some(glue.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(glues.len(), 10);
        assert!(!glues[0].vertical);
        assert_eq!(glues[0].glue.stretch_order, GlueOrder::Fil);
        assert_eq!(glues[1].glue.stretch_order, GlueOrder::Fill);
        assert!(glues[2].glue.stretch < Scaled::ZERO);
        assert_eq!(glues[3].glue.shrink_order, GlueOrder::Fil);
        assert!(glues[4].vertical);
        assert_eq!(glues[5].glue.stretch_order, GlueOrder::Fill);
        assert!(glues[6].glue.stretch < Scaled::ZERO);
        assert_eq!(glues[7].glue.shrink_order, GlueOrder::Fil);
        assert_eq!(glues[8].glue.width, Scaled::whole_points(2));
        assert_eq!(glues[8].glue.stretch, Scaled::whole_points(3));
        assert_eq!(glues[9].glue.width, Scaled::whole_points(4));
        assert_eq!(glues[9].glue.shrink, Scaled::whole_points(1));
        assert!(events.contains(&Event::Penalty {
            value: -20_000,
            vertical: true,
        }));
        assert_eq!(text(&events).trim_end(), "abcde\nf\ng\nh\nij");
    }

    #[test]
    fn mathchardef_constants_are_scannable_as_integers() {
        let events = expand_source("\\mathchardef\\@MM=20000 \\penalty-\\@MM \\bye").unwrap();
        assert!(events.contains(&Event::Penalty {
            value: -20_000,
            vertical: true,
        }));
    }

    #[test]
    fn last_node_queries_and_removals_track_kerns_glue_and_penalties() {
        let queried = expand_source(
            "\\kern 2pt\\relax\\the\\lastkern/\\penalty 7\\relax\\the\\lastpenalty/\\hskip 3pt\\relax\\the\\lastskip",
        )
        .unwrap();
        assert_eq!(text(&queried).trim(), "2.0pt/7/3.0pt");

        let removed =
            expand_source("A\\kern 2pt\\unkern B\\hskip 3pt\\unskip C\\penalty 4\\unpenalty D")
                .unwrap();
        assert_eq!(text(&removed).trim(), "ABCD");
        for kind in [
            RemovedNodeKind::Kern,
            RemovedNodeKind::Glue,
            RemovedNodeKind::Penalty,
        ] {
            assert!(removed.contains(&Event::RemoveLastNode(kind)));
        }
    }

    #[test]
    fn motion_leaders_adjustment_and_vsplit_emit_structural_events() {
        let events = expand_source(
            "\\setbox0=\\vsplit1 to 20pt\\raise 3pt\\hbox{A}\\leaders\\hbox{+}\\hfil A\\vadjust{\\kern 2pt\\hbox{Adj}}B",
        )
        .unwrap();
        assert!(events.contains(&Event::SetNextBoxMotion {
            x_offset: Scaled::ZERO,
            shift: Scaled::whole_points(3),
        }));
        assert!(events.contains(&Event::BeginLeader(LeaderKind::Leaders)));
        assert!(events.iter().any(|event| matches!(
            event,
            Event::EndLeader(glue) if glue.stretch_order == GlueOrder::Fil
        )));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Adjustment(_)))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            Event::SplitBoxRegister { source: 1, target: 0, height, .. }
                if *height == Scaled::whole_points(20)
        )));
    }

    #[test]
    fn hbox_and_vcenter_materialize_as_math_box_nodes() {
        let events =
            expand_source("$a+\\hbox{text}+b$ $$\\vcenter{\\vbox{\\hbox{Top}\\hbox{Bottom}}}+x$$")
                .unwrap();
        let math_lists: Vec<&rutex_math::MathList> = events
            .iter()
            .filter_map(|event| match event {
                Event::Math(event) => Some(&event.list),
                _ => None,
            })
            .collect();
        assert_eq!(math_lists.len(), 2);
        assert!(math_lists[0].nodes.iter().any(|node| matches!(
            node,
            rutex_math::MathNode::Box {
                vertical_center: false,
                ..
            }
        )));
        assert!(math_lists[1].nodes.iter().any(|node| matches!(
            node,
            rutex_math::MathNode::Box {
                vertical_center: true,
                ..
            }
        )));
    }

    #[test]
    fn vertical_fill_glue_is_rejected_inside_a_horizontal_box() {
        let error = expand_source("\\hbox{A\\vfill B}").unwrap_err();
        assert!(
            error.message().contains("restricted horizontal mode"),
            "{error}"
        );
    }

    #[test]
    fn setbox_records_rule_metrics_for_box_dimension_reads() {
        let events = expand_source(
            "\\setbox10=\\hbox{\\vrule height8.5pt depth3.5pt width2pt}\\dimen0=\\wd10 \\ifdim\\ht10=8.5pt \\the\\dimen0\\else F\\fi",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "2.0pt");
    }

    #[test]
    fn global_prefixes_survive_expansion_and_globaldefs_controls_scope() {
        for (source, expected) in [
            ("{\\global\\def\\x{yes}}\\ifdefined\\x T\\else F\\fi", "T"),
            (
                "\\def\\a{\\def\\x{yes}}{\\global\\a}\\ifdefined\\x T\\else F\\fi",
                "T",
            ),
            (
                "{\\globaldefs=1 \\def\\y{yes}}\\ifdefined\\y T\\else F\\fi",
                "T",
            ),
            (
                "{\\globaldefs=-1 \\global\\def\\z{no}}\\ifdefined\\z T\\else F\\fi",
                "F",
            ),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }

        let events =
            expand_source("{\\global\\relax\\def\\local{no}}\\ifdefined\\local T\\else F\\fi");
        assert_eq!(text(&events.unwrap()).trim(), "T");
    }

    #[test]
    fn if_expands_operands_and_reprocesses_remaining_expansion_tokens() {
        let yes = expand_source("\\def\\u{a}\\def\\v{ab}\\if\\u\\v YES\\else NO\\fi\\bye").unwrap();
        assert_eq!(text(&yes).trim(), "bYES");

        let no = expand_source("\\def\\u{ab}\\def\\v{a}\\if\\u\\v YES\\else NO\\fi\\bye").unwrap();
        assert_eq!(text(&no).trim(), "NO");

        let cat = expand_source("\\def\\u{a}\\def\\v{b}\\ifcat\\u\\v T\\else F\\fi\\bye").unwrap();
        assert_eq!(text(&cat).trim(), "T");
    }

    #[test]
    fn long_rejects_the_par_token_even_after_par_is_rebound() {
        let error = expand_source("\\let\\par=\\relax\\def\\a#1{OK}\\a\\par").unwrap_err();
        assert!(error.message().contains("paragraph ended"));

        let accepted = expand_source("\\let\\foo=\\par\\def\\a#1{OK}\\a\\foo").unwrap();
        assert_eq!(text(&accepted).trim(), "OK");
    }

    #[test]
    fn glue_keywords_are_expanded_during_scanning() {
        let events = expand_source(
            "\\def\\p{plus}\\def\\m{minus}\\skip0=1pt \\p 2pt \\m 3pt \\relax\\the\\skip0",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "1.0pt plus 2.0pt minus 3.0pt");
    }

    #[test]
    fn space_factor_resets_after_math_and_boxes() {
        let after_math = expand_source("\\sfcode`A=2000 A$x$\\the\\spacefactor").unwrap();
        assert!(text(&after_math).trim().ends_with("1000"));

        let after_box = expand_source("\\sfcode`A=2000 \\hbox{A}\\the\\spacefactor").unwrap();
        assert!(text(&after_box).trim().ends_with("1000"));
    }

    #[test]
    fn input_line_number_tracks_the_active_input_not_macro_definition() {
        let events =
            expand_source_catcodes("\\def\\show{\\the\\inputlineno}\n\\show\\bye").unwrap();
        assert_eq!(text(&events).trim(), "2");
    }

    #[test]
    fn let_and_futurelet_copy_brace_meanings() {
        let events =
            expand_source("\\let\\bgroup={\\let\\egroup=}\\bgroup grouped\\egroup").unwrap();
        assert_eq!(text(&events).trim(), "grouped");

        let events =
            expand_source("\\let\\bg={\\futurelet\\next\\relax{\\ifx\\next\\bg T\\else F\\fi}")
                .unwrap();
        assert_eq!(text(&events).trim(), "T");

        let events = expand_source("\\let\\amp=\\&\\meaning\\amp").unwrap();
        assert!(text(&events).contains("\\char\"26"));
    }

    #[test]
    fn outer_macros_are_rejected_in_arguments_and_long_allows_par() {
        let error =
            expand_source("\\outer\\def\\blocked{x}\\def\\arg#1{}\\arg\\blocked").unwrap_err();
        assert!(error.message().contains("outer macro"));

        let error = expand_source("\\def\\arg#1{#1}\\arg\\par").unwrap_err();
        assert!(error.message().contains("paragraph ended"));

        let events = expand_source("A\\long\\def\\arg#1{#1}\\arg\\par").unwrap();
        assert!(events.contains(&Event::Paragraph));
    }

    #[test]
    fn ifx_if_and_ifcat_compare_aliases_and_equivalent_macros() {
        for (source, expected) in [
            ("\\let\\a=b\\ifx\\a b T\\else F\\fi", "T"),
            ("\\def\\m{x}\\def\\n{x}\\ifx\\m\\n T\\else F\\fi", "T"),
            ("\\let\\c=\\%\\ifx\\c\\% T\\else F\\fi", "T"),
            ("\\let\\a=b\\if\\a b T\\else F\\fi", "T"),
            ("\\def\\m{x}\\def\\n{x}\\if\\m\\n T\\else F\\fi", "T"),
            ("\\let\\a=b\\ifcat\\a b T\\else F\\fi", "T"),
            ("\\def\\m{x}\\def\\n{y}\\ifcat\\m\\n T\\else F\\fi", "T"),
        ] {
            assert_eq!(
                text(&expand_source(source).unwrap()).trim(),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn box_register_conditionals_and_dimension_readback_cover_all_box_kinds() {
        let events = expand_source(
            "\\setbox0=\\hbox{\\vrule width2pt height3pt depth1pt}\\setbox1=\\vbox{Z}\\setbox2=\\vtop{Y}\\ifhbox0 H\\else F\\fi\\ifvbox1 V\\else F\\fi\\ifvbox2 T\\else F\\fi\\ifvoid3 O\\else F\\fi\\ifvoid0 N\\else V\\fi\\the\\wd0/\\the\\ht0/\\the\\dp0",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "Z\nY\nH V T OV2.0pt/3.0pt/1.0pt");

        assert_eq!(
            text(&expand_source("\\ifeof0 T\\else F\\fi").unwrap()).trim(),
            "T"
        );
    }

    #[test]
    fn host_clock_line_number_and_internal_integers_are_readable_and_assignable() {
        let mut diagnostics = DiagnosticSink::new();
        expand_source_into_catcodes(
            "\\showthe\\day\\message{/}\\showthe\\month\\message{/}\\showthe\\year\\message{/}\\showthe\\time\\message{/}\\showthe\\inputlineno",
            &mut |_| Ok(()),
            &mut diagnostics,
        )
        .unwrap();
        let values: Vec<i32> = diagnostics
            .entries()
            .iter()
            .filter(|entry| entry.message != "/")
            .map(|entry| entry.message.parse().unwrap())
            .collect();
        assert_eq!(values.len(), 5);
        assert!((1..=31).contains(&values[0]));
        assert!((1..=12).contains(&values[1]));
        assert!(values[2] >= 2025);
        assert!((0..=1439).contains(&values[3]));
        assert_eq!(values[4], 1);

        let events = expand_source(
            "\\day=7 \\month=8 \\year=2025 \\time=123 \\deadcycles=4 \\insertpenalties=5 \\prevgraf=6 \\the\\day/\\the\\month/\\the\\year/\\the\\time/\\the\\deadcycles/\\the\\insertpenalties/\\the\\prevgraf",
        )
        .unwrap();
        assert_eq!(text(&events).trim(), "7/8/2025/123/4/5/6");

        let line_two = expand_source_catcodes("A\n\\the\\inputlineno").unwrap();
        assert!(text(&line_two).ends_with('2'));
        assert!(
            expand_source("\\inputlineno=3")
                .unwrap_err()
                .message()
                .contains("read-only")
        );
        assert!(
            expand_source("\\badness=3")
                .unwrap_err()
                .message()
                .contains("read-only")
        );

        let mag = expand_source("\\mag=2000\\bye").unwrap();
        assert!(mag.contains(&Event::SetMag {
            value: 2000,
            global: false,
        }));
        assert!(
            expand_source("\\mag=32768\\bye")
                .unwrap()
                .contains(&Event::SetMag {
                    value: 32768,
                    global: false,
                })
        );
        assert!(
            expand_source("\\mag=0")
                .unwrap_err()
                .message()
                .contains("between 1 and 32768")
        );
        assert!(
            expand_source("\\mag=32769")
                .unwrap_err()
                .message()
                .contains("between 1 and 32768")
        );
    }

    #[test]
    fn infinite_glue_orders_survive_scanning_arithmetic_and_the() {
        let rendered = |source: &str| {
            let events = expand_source(source).unwrap();
            text(&events).trim().to_owned()
        };
        assert_eq!(
            rendered("\\skip0=0pt plus 2fil \\relax\\the\\skip0"),
            "0.0pt plus 2.0fil"
        );
        assert_eq!(
            rendered(
                "\\skip0=1pt plus 2pt minus 3pt \\advance\\skip0 by 0pt plus 1fil \\relax\\the\\skip0"
            ),
            "1.0pt plus 1.0fil minus 3.0pt"
        );
        assert_eq!(
            rendered(
                "\\skip0=0pt plus 1fil \\advance\\skip0 by 0pt plus 1fill \\relax\\the\\skip0"
            ),
            "0.0pt plus 1.0fill"
        );
        assert_eq!(
            rendered("\\skip0=0pt plus 2fil \\multiply\\skip0 by 2 \\relax\\the\\skip0"),
            "0.0pt plus 4.0fil"
        );
        assert_eq!(
            rendered("\\skip0=0pt plus 2fil \\divide\\skip0 by 2 \\relax\\the\\skip0"),
            "0.0pt plus 1.0fil"
        );
        assert_eq!(
            rendered(
                "\\skip0=0pt plus 1fill \\advance\\skip0 by 0pt plus 1fil \\relax\\the\\skip0"
            ),
            "0.0pt plus 1.0fill"
        );
        assert!(
            expand_source("\\skip0=1fil")
                .unwrap_err()
                .message()
                .contains("unit")
        );
    }

    #[test]
    fn endlinechar_changes_future_line_endings_and_restores_after_groups() {
        assert_eq!(text(&expand_source("A\nB\\bye").unwrap()).trim(), "A B");
        assert_eq!(
            text(&expand_source("\\endlinechar=-1 A\nB\\bye").unwrap()).trim(),
            "AB"
        );
        assert_eq!(
            text(&expand_source("\\endlinechar=65 A\nB\\bye ").unwrap()).trim(),
            "AAB"
        );
        assert_eq!(
            text(&expand_source("{\\endlinechar=-1 A\nB}C\\bye").unwrap()).trim(),
            "ABC"
        );
    }

    #[test]
    fn sfcode_and_manual_spacefactor_control_space_events() {
        let spaces = |source: &str| {
            expand_source(source)
                .unwrap()
                .into_iter()
                .filter_map(|event| match event {
                    Event::Space => Some(1000),
                    Event::SpaceFactor(factor) => Some(factor),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(spaces("A B\\bye"), vec![999]);
        assert_eq!(spaces("\\sfcode`A=2000 A B\\bye"), vec![2000]);
        assert_eq!(spaces("{\\sfcode`A=2000}A B\\bye"), vec![999]);
        assert_eq!(
            spaces("A B\\spacefactor=1500 C D\\bye"),
            vec![999, 1500, 999]
        );
    }

    #[test]
    fn delcode_drives_character_delimiter_lookup() {
        assert!(expand_source("$\\left A x \\right .$").is_err());
        let events = expand_source("\\delcode`A=\"028300 $\\left A x \\right .$").unwrap();
        assert!(events.iter().any(|event| matches!(event, Event::Math(_))));
    }

    #[test]
    fn escapechar_and_newlinechar_affect_output_formatting() {
        let events = expand_source("\\escapechar=33 \\string\\foo\\bye").unwrap();
        assert_eq!(text(&events), "!foo");
        let events = expand_source("\\escapechar=-1 \\string\\foo\\bye").unwrap();
        assert_eq!(text(&events), "foo");
        let events = expand_source("\\escapechar=33 \\meaning\\&\\bye").unwrap();
        assert_eq!(text(&events), "!char\"26");
        let events = expand_source("\\escapechar=33 \\detokenize{\\b}\\bye").unwrap();
        assert_eq!(text(&events), "!b ");

        let mut diagnostics = DiagnosticSink::new();
        expand_source_into_catcodes(
            "\\newlinechar=65 \\message{abAcd}",
            &mut |_| Ok(()),
            &mut diagnostics,
        )
        .unwrap();
        assert_eq!(diagnostics.entries()[0].message, "ab\ncd");
    }

    #[test]
    fn boxes_enter_inner_modes_and_restore_the_enclosing_mode() {
        for (source, expected) in [
            ("\\hbox{\\ifinner I\\else O\\fi}", "I"),
            ("\\hbox{\\ifhmode H\\else V\\fi}", "H"),
            ("\\vbox{\\ifvmode V\\else H\\fi}", "V"),
            ("\\vbox{\\ifinner I\\else O\\fi}", "I"),
            ("\\vbox{x\\par\\ifhmode H\\else V\\fi}", "xV"),
            ("\\hbox{x}\\ifhmode H\\else V\\fi", "xV"),
        ] {
            let events = expand_source(source).unwrap();
            let compact: String = text(&events)
                .chars()
                .filter(|character| !character.is_whitespace())
                .collect();
            assert_eq!(compact, expected, "{source}");
        }

        let nested = expand_source(
            "\\hbox{outer \\vbox{\\ifvmode VM\\else HM\\fi\\par\\ifhmode H\\else V\\fi}\\ifhmode HM\\else VM\\fi}",
        )
        .unwrap();
        let compact: String = text(&nested)
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        assert_eq!(compact, "outerVMVHM");
    }

    #[test]
    fn box_events_cover_nesting_vtop_and_rules() {
        let events =
            expand_source("\\hbox{\\vrule width 2pt height 3pt depth 1pt nested \\vtop{inner}}")
                .unwrap();
        assert!(matches!(events.as_slice(), [
            Event::BeginGroup,
            Event::BeginBox(first),
            Event::CaptureCurrentBox { .. },
            Event::Rule(rule),
            ..
        ] if first.kind == BoxKind::Horizontal
            && rule.width == Scaled::whole_points(2)
            && rule.height == Scaled::whole_points(3)
            && rule.depth == Scaled::whole_points(1)));
        assert!(events.iter().any(|event| matches!(
            event,
            Event::BeginBox(boxed) if boxed.kind == BoxKind::VerticalTop
        )));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::BeginBox(_)))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::EndBox))
                .count(),
            2
        );
    }

    #[test]
    fn rejects_unclosed_boxes_before_bye_and_at_end_of_input() {
        for source in ["\\hbox{open\\bye", "\\vbox{open"] {
            let error = expand_source(source).unwrap_err();
            assert!(
                error.message().contains("closing brace"),
                "{source}: {error}"
            );
        }
    }

    #[test]
    fn showlists_preserves_the_active_mode_and_showbox_dumps_register_nodes() {
        let events = expand_source("\\hbox{office\\showlists}").unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            Event::ShowLists {
                mode: Mode::RestrictedHorizontal,
                ..
            }
        )));

        let mut diagnostics = DiagnosticSink::new();
        expand_source_into_catcodes(
            "\\setbox0=\\hbox{hi\\vrule width 2pt height 3pt depth 1pt}\\showbox0\\showbox1",
            &mut |_| Ok(()),
            &mut diagnostics,
        )
        .unwrap();
        assert!(diagnostics.entries()[0].message.contains("box 0:"));
        assert!(diagnostics.entries()[0].message.contains("char 'h'"));
        assert!(
            diagnostics.entries()[0]
                .message
                .contains("rule width=131072sp")
        );
        assert_eq!(diagnostics.entries()[1].message, "box 1 is void");
    }

    #[test]
    fn input_loads_relative_files_and_reports_missing_paths() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("rutex-input-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("child.tex"), "child body").unwrap();
        let events = super::expand_source_in_dir("\\input child", Some(&directory)).unwrap();
        assert_eq!(text(&events).trim(), "child body");
        std::fs::remove_dir_all(&directory).unwrap();

        let error =
            super::expand_source_in_dir("\\input missing-rutex-file", Some(Path::new("/tmp")))
                .unwrap_err();
        assert!(error.message().contains("searched:"));
        assert_eq!(error.line(), 1);
    }

    #[test]
    fn installed_plain_format_loads_when_available() {
        match super::expand_source_in_dir("\\input plain", None) {
            Ok(events) => {
                assert!(events.iter().any(|event| matches!(
                    event,
                    Event::Font(font) if font.spec.name == "cmr10"
                )));
            }
            Err(error) if error.message().contains("cannot find input file 'plain'") => {}
            Err(error) => panic!("plain.tex failed to load: {error}"),
        }
    }
}
