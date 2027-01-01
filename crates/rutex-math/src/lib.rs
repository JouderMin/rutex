//! Math list data structures and TeX spacing rules.
//!
//! This crate contains no font or layout dependencies, so later script,
//! fraction, delimiter, and display-math layers can share the same model.

#![warn(missing_docs)]

/// Conventional roman math family slot (0).
pub const ROMAN_FAMILY: u8 = 0;
/// Conventional italic math family slot (1).
pub const ITALIC_FAMILY: u8 = 1;
/// Conventional symbol math family slot (2).
pub const SYMBOL_FAMILY: u8 = 2;
/// Conventional extension math family slot (3).
pub const EXTENSION_FAMILY: u8 = 3;

/// One of TeX's eight math styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    /// Centered display formula style.
    Display,
    /// Cramped display style used where raised scripts must stay compact.
    DisplayCramped,
    /// Inline text style.
    Text,
    /// Cramped inline text style, such as a denominator or radical body.
    TextCramped,
    /// First-level script style.
    Script,
    /// Cramped first-level script style.
    ScriptCramped,
    /// Second-level script style.
    ScriptScript,
    /// Cramped second-level script style.
    ScriptScriptCramped,
}

impl Style {
    /// Returns the cramped form of this style.
    pub const fn cramped(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped => Self::DisplayCramped,
            Self::Text | Self::TextCramped => Self::TextCramped,
            Self::Script | Self::ScriptCramped => Self::ScriptCramped,
            Self::ScriptScript | Self::ScriptScriptCramped => Self::ScriptScriptCramped,
        }
    }

    /// Returns whether this is one of the four cramped styles.
    pub const fn is_cramped(self) -> bool {
        matches!(
            self,
            Self::DisplayCramped
                | Self::TextCramped
                | Self::ScriptCramped
                | Self::ScriptScriptCramped
        )
    }

    /// Returns the style used for a superscript in this style.
    pub const fn superscript(self) -> Self {
        match self {
            Self::Display | Self::Text => Self::Script,
            Self::DisplayCramped | Self::TextCramped => Self::ScriptCramped,
            Self::Script => Self::ScriptScript,
            Self::ScriptCramped => Self::ScriptScriptCramped,
            Self::ScriptScript => Self::ScriptScript,
            Self::ScriptScriptCramped => Self::ScriptScriptCramped,
        }
    }

    /// Returns the cramped style used for a subscript in this style.
    pub const fn subscript(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped | Self::Text | Self::TextCramped => {
                Self::ScriptCramped
            }
            Self::Script | Self::ScriptCramped | Self::ScriptScript | Self::ScriptScriptCramped => {
                Self::ScriptScriptCramped
            }
        }
    }

    /// Returns the uncramped style used for a fraction numerator.
    pub const fn fraction_numerator(self) -> Self {
        match self {
            Self::Display | Self::DisplayCramped => Self::Text,
            Self::Text | Self::TextCramped => Self::Script,
            Self::Script | Self::ScriptCramped => Self::ScriptScript,
            Self::ScriptScript | Self::ScriptScriptCramped => Self::ScriptScript,
        }
    }

    /// Returns the cramped style used for a fraction denominator.
    pub const fn fraction_denominator(self) -> Self {
        self.fraction_numerator().cramped()
    }
}

/// Named math spacing parameters used between atom classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MuSkipKind {
    /// Thin spacing (`\thinmuskip`).
    Thin,
    /// Medium spacing (`\medmuskip`).
    Med,
    /// Thick spacing (`\thickmuskip`).
    Thick,
}

/// A dimension measured in math units, stored in 1/65536 mu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mu(i64);

impl Mu {
    /// The zero math dimension.
    pub const ZERO: Self = Self(0);

    /// Creates a math dimension from a raw 1/65536 mu count.
    pub const fn from_raw(raw: i64) -> Self {
        Self(raw)
    }

    /// Creates a math dimension from a whole number of math units.
    pub const fn from_whole(mu: i32) -> Self {
        Self((mu as i64) << 16)
    }

    /// Returns the raw 1/65536 mu count.
    pub const fn raw(self) -> i64 {
        self.0
    }
}

/// Natural width, stretch, and shrink expressed in math units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MuGlue {
    /// Natural width in math units.
    pub width: Mu,
    /// Stretchability in math units.
    pub stretch: Mu,
    /// Shrinkability in math units.
    pub shrink: Mu,
}

impl MuGlue {
    /// Rigid zero math glue.
    pub const ZERO: Self = Self::new(Mu::ZERO, Mu::ZERO, Mu::ZERO);

    /// Creates math glue from its natural, stretchable, and shrinkable parts.
    pub const fn new(width: Mu, stretch: Mu, shrink: Mu) -> Self {
        Self {
            width,
            stretch,
            shrink,
        }
    }

    /// Creates rigid math glue with only a natural width.
    pub const fn fixed(width: Mu) -> Self {
        Self::new(width, Mu::ZERO, Mu::ZERO)
    }
}

/// Source-controlled math spacing used by automatic atom spacing and `\mskip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MathSpacing {
    /// Thin math spacing (`\thinmuskip`).
    pub thin_mu_skip: MuGlue,
    /// Medium math spacing (`\medmuskip`).
    pub med_mu_skip: MuGlue,
    /// Thick math spacing (`\thickmuskip`).
    pub thick_mu_skip: MuGlue,
}

impl MathSpacing {
    /// Returns one of the three named math spacing parameters.
    pub fn get(&self, kind: MuSkipKind) -> MuGlue {
        match kind {
            MuSkipKind::Thin => self.thin_mu_skip,
            MuSkipKind::Med => self.med_mu_skip,
            MuSkipKind::Thick => self.thick_mu_skip,
        }
    }

    /// Replaces one of the three named math spacing parameters.
    pub fn set(&mut self, kind: MuSkipKind, value: MuGlue) {
        match kind {
            MuSkipKind::Thin => self.thin_mu_skip = value,
            MuSkipKind::Med => self.med_mu_skip = value,
            MuSkipKind::Thick => self.thick_mu_skip = value,
        }
    }
}

impl Default for MathSpacing {
    fn default() -> Self {
        Self {
            thin_mu_skip: MuGlue::ZERO,
            med_mu_skip: MuGlue::ZERO,
            thick_mu_skip: MuGlue::ZERO,
        }
    }
}

/// TeX's eight math atom classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtomClass {
    /// Ordinary symbol or variable.
    Ord,
    /// Large operator such as a sum or integral.
    Op,
    /// Binary operator or relation-like operator.
    Bin,
    /// Relation symbol such as `=` or `<`.
    Rel,
    /// Opening delimiter or fence.
    Open,
    /// Closing delimiter or fence.
    Close,
    /// Punctuation.
    Punct,
    /// Inner subformula.
    Inner,
}

impl AtomClass {
    /// Classifies a supported ASCII math character.
    pub const fn for_ascii(character: char) -> Self {
        match character {
            '+' | '-' | '*' => Self::Bin,
            '=' | '<' | '>' | ':' => Self::Rel,
            '(' | '[' => Self::Open,
            ')' | ']' => Self::Close,
            ',' | ';' => Self::Punct,
            _ => Self::Ord,
        }
    }
}

/// One atom in a math list, encoded like TeX's packed mathchar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MathAtom {
    /// TeX atom class that controls spacing.
    pub class: AtomClass,
    /// Math family selecting the assigned font.
    pub family: u8,
    /// Character code within the selected math font.
    pub code: u8,
}

impl MathAtom {
    /// Creates an atom directly from a character using INITEX mathcode families.
    ///
    /// ASCII letters use family 1 and other characters use family 0. Formats
    /// must assign actual fonts to those families before layout.
    pub const fn new(class: AtomClass, character: char) -> Self {
        Self {
            class,
            family: if character.is_ascii_alphabetic() {
                ITALIC_FAMILY
            } else {
                ROMAN_FAMILY
            },
            code: character as u32 as u8,
        }
    }

    /// Decodes a TeX mathchar value (`class`, `family`, `code` packed in 15 bits).
    ///
    /// Values above `0x7FFF` are rejected. Family numbers `0..=15` are valid
    /// packed values; whether a family is assigned to a font is resolved by layout.
    pub const fn from_math_code(value: u16) -> Option<Self> {
        Self::from_math_code_with_family(value, None)
    }

    /// Decodes a mathchar, overriding class-7 variable symbols with `family`.
    ///
    /// A class-7 mathchar keeps its packed family when `family` is `None`;
    /// otherwise the current `\fam` value replaces that family.
    pub const fn from_math_code_with_family(value: u16, family: Option<u8>) -> Option<Self> {
        if value > 0x7fff {
            return None;
        }
        let encoded_class = (value >> 12) & 7;
        let class = match encoded_class {
            0 | 7 => AtomClass::Ord,
            1 => AtomClass::Op,
            2 => AtomClass::Bin,
            3 => AtomClass::Rel,
            4 => AtomClass::Open,
            5 => AtomClass::Close,
            6 => AtomClass::Punct,
            _ => return None,
        };
        Some(Self {
            class,
            family: match (encoded_class, family) {
                (7, Some(family)) => family,
                _ => ((value >> 8) & 0x0f) as u8,
            },
            code: (value & 0xff) as u8,
        })
    }
}

/// Superscript or subscript marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptKind {
    /// Superscript marker (`^`).
    Superscript,
    /// Subscript marker (`_`).
    Subscript,
}

/// Controls whether an operator's scripts are placed above/below or at the side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LimitsMode {
    /// Use above/below limits only in display styles.
    #[default]
    DisplayLimits,
    /// Always place scripts above and below the operator.
    Limits,
    /// Never place scripts above and below the operator.
    NoLimits,
}

impl LimitsMode {
    /// Returns whether scripts become limits in `style`.
    pub const fn applies_in(self, style: Style) -> bool {
        match self {
            Self::Limits => true,
            Self::NoLimits => false,
            Self::DisplayLimits => matches!(style, Style::Display | Style::DisplayCramped),
        }
    }
}

/// A delimiter with small and large font entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Delimiter {
    /// Family used for the normal-size glyph.
    pub small_family: u8,
    /// Character code used for the normal-size glyph.
    pub small_code: u8,
    /// Family used for the growable glyph chain.
    pub large_family: u8,
    /// Character code used at the start of the growable glyph chain.
    pub large_code: u8,
}

impl Delimiter {
    /// Creates a delimiter from its small and large family/code pairs.
    pub const fn new(small_family: u8, small_code: u8, large_family: u8, large_code: u8) -> Self {
        Self {
            small_family,
            small_code,
            large_family,
            large_code,
        }
    }
}

/// An element in a math list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MathNode {
    /// A single math atom.
    Atom(MathAtom),
    /// An atom carrying a superscript, subscript, or both.
    Script {
        /// Atom receiving the scripts.
        base: Box<MathNode>,
        /// Raised script list.
        superscript: Option<Box<MathList>>,
        /// Lowered script list.
        subscript: Option<Box<MathList>>,
    },
    /// A large operator or `\mathop` with explicit limits behavior.
    Operator {
        /// Operator nucleus, normally an `Op` atom or class wrapper.
        base: Box<MathNode>,
        /// Placement policy for superscript and subscript.
        limits: LimitsMode,
        /// Optional upper limit or side superscript.
        superscript: Option<Box<MathList>>,
        /// Optional lower limit or side subscript.
        subscript: Option<Box<MathList>>,
    },
    /// A stacked fraction, atop expression, or generalized fraction.
    Fraction {
        /// Numerator math list.
        numerator: Box<MathList>,
        /// Denominator math list.
        denominator: Box<MathList>,
        /// Whether a horizontal fraction bar is drawn.
        bar: bool,
        /// Explicit bar thickness in scaled points, or `None` for the default.
        thickness_sp: Option<i64>,
        /// Optional left delimiter from `\overwithdelims` and friends.
        left_delimiter: Option<Delimiter>,
        /// Optional right delimiter from `\atopwithdelims` and friends.
        right_delimiter: Option<Delimiter>,
    },
    /// A math list with a rule above it.
    Overline(Box<MathList>),
    /// A math list with a rule below it.
    Underline(Box<MathList>),
    /// A braced math subformula.
    Group(Box<MathList>),
    /// A math accent drawn above its body, such as `\hat` or `\widetilde`.
    Accent {
        /// Accent character supplying family, code, and spacing class.
        accent: MathAtom,
        /// Expression receiving the accent.
        body: Box<MathList>,
    },
    /// A radical with a vinculum, growable sign, and optional degree.
    Radical {
        /// Radicand rendered in cramped style.
        body: Box<MathList>,
        /// Optional radical degree supplied by a format macro or API client.
        degree: Option<Box<MathList>>,
        /// Small and large font entry points for the radical sign.
        sign: Delimiter,
    },
    /// Changes the math style for following nodes in this list.
    Style(Style),
    /// A math list with an explicitly selected atom class.
    Class {
        /// Spacing class applied to the wrapped list.
        class: AtomClass,
        /// Wrapped math content.
        body: Box<MathList>,
    },
    /// Explicit math glue produced by `\mskip`.
    MathGlue(MuGlue),
    /// Non-math horizontal glue allowed inside a math list, such as `\hfil`.
    HorizontalGlue(rutex_core::OrderedGlue),
    /// Explicit rigid math spacing produced by `\mkern`.
    MathKern(Mu),
    /// Suppresses the following math glue or kern in script styles.
    NoScript,
    /// Changes a named math spacing parameter for following nodes.
    SetMuSkip {
        /// Spacing parameter being assigned.
        kind: MuSkipKind,
        /// New value in math units.
        value: MuGlue,
    },
    /// Four math lists selected by the current TeX math style.
    Choice {
        /// Branch used in display style.
        display: Box<MathList>,
        /// Branch used in text style.
        text: Box<MathList>,
        /// Branch used in first-level script style.
        script: Box<MathList>,
        /// Branch used in second-level script style.
        script_script: Box<MathList>,
    },
    /// A `\left...\right` formula with independently sized delimiters.
    Fenced {
        /// Opening delimiter, or `None` for `\left.`.
        left: Option<Delimiter>,
        /// Closing delimiter, or `None` for `\right.`.
        right: Option<Delimiter>,
        /// Formula enclosed by the delimiters.
        body: Box<MathList>,
    },
    /// A `\middle` delimiter inside a [`MathNode::Fenced`] body.
    Middle(Option<Delimiter>),
    /// A typeset horizontal or vertical box embedded in a math list.
    Box {
        /// Materialized box content and dimensions.
        boxed: rutex_core::BoxNode,
        /// Spacing class assigned to the box in the surrounding math list.
        class: AtomClass,
        /// Whether a vertical box is centered on the math axis.
        vertical_center: bool,
    },
}

impl MathNode {
    /// Returns the spacing class contributed by this node.
    pub fn class(&self) -> AtomClass {
        match self {
            Self::Atom(atom) => atom.class,
            Self::Script { base, .. } => base.class(),
            Self::Operator { .. } => AtomClass::Op,
            Self::Fraction { .. } => AtomClass::Inner,
            Self::Overline(_)
            | Self::Underline(_)
            | Self::Group(_)
            | Self::Accent { .. }
            | Self::Radical { .. } => AtomClass::Ord,
            Self::Style(_) => AtomClass::Ord,
            Self::Class { class, .. } => *class,
            Self::MathGlue(_)
            | Self::HorizontalGlue(_)
            | Self::MathKern(_)
            | Self::NoScript
            | Self::SetMuSkip { .. } => AtomClass::Ord,
            Self::Choice { .. } => AtomClass::Ord,
            Self::Fenced { .. } => AtomClass::Inner,
            Self::Middle(_) => AtomClass::Ord,
            Self::Box { class, .. } => *class,
        }
    }
}

/// Math list containing atoms and scripted atoms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MathList {
    /// Math nodes in source order.
    pub nodes: Vec<MathNode>,
}

impl MathList {
    /// Creates an empty math list.
    pub const fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Appends a character, classifying it with TeX's default ASCII class.
    pub fn push_character(&mut self, character: char) {
        self.push_atom(MathAtom::new(AtomClass::for_ascii(character), character));
    }

    /// Appends an atom with an explicit spacing class.
    pub fn push_atom(&mut self, atom: MathAtom) {
        self.nodes.push(MathNode::Atom(atom));
    }

    /// Attaches a superscript or subscript to the last node.
    pub fn attach_script(&mut self, kind: ScriptKind, script: MathList) -> bool {
        let Some(node) = self.nodes.last_mut() else {
            return false;
        };
        match node {
            MathNode::Atom(atom) => {
                let base = Box::new(MathNode::Atom(*atom));
                let (superscript, subscript) = match kind {
                    ScriptKind::Superscript => (Some(Box::new(script)), None),
                    ScriptKind::Subscript => (None, Some(Box::new(script))),
                };
                *node = MathNode::Script {
                    base,
                    superscript,
                    subscript,
                };
                true
            }
            MathNode::Script {
                superscript,
                subscript,
                ..
            } => match kind {
                ScriptKind::Superscript if superscript.is_none() => {
                    *superscript = Some(Box::new(script));
                    true
                }
                ScriptKind::Subscript if subscript.is_none() => {
                    *subscript = Some(Box::new(script));
                    true
                }
                _ => false,
            },
            MathNode::Operator {
                superscript,
                subscript,
                ..
            } => match kind {
                ScriptKind::Superscript if superscript.is_none() => {
                    *superscript = Some(Box::new(script));
                    true
                }
                ScriptKind::Subscript if subscript.is_none() => {
                    *subscript = Some(Box::new(script));
                    true
                }
                _ => false,
            },
            MathNode::Style(_) => false,
            _ => {
                let base = Box::new(node.clone());
                let (superscript, subscript) = match kind {
                    ScriptKind::Superscript => (Some(Box::new(script)), None),
                    ScriptKind::Subscript => (None, Some(Box::new(script))),
                };
                *node = MathNode::Script {
                    base,
                    superscript,
                    subscript,
                };
                true
            }
        }
    }

    /// Returns true when no nodes have been collected.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Selects the named math spacing between two adjacent atom classes.
///
/// Script styles suppress inter-atom spacing, matching TeX. Binary operators
/// adjacent to incompatible classes are treated as ordinary atoms.
pub const fn spacing_kind(left: AtomClass, right: AtomClass, style: Style) -> Option<MuSkipKind> {
    if matches!(
        style,
        Style::Script | Style::ScriptCramped | Style::ScriptScript | Style::ScriptScriptCramped
    ) {
        return None;
    }
    let kind = match (normalize_bin(left, right), normalize_bin(right, left)) {
        (AtomClass::Ord, AtomClass::Op) | (AtomClass::Op, AtomClass::Ord) => MuSkipKind::Thin,
        (AtomClass::Ord, AtomClass::Bin) | (AtomClass::Bin, AtomClass::Ord) => MuSkipKind::Med,
        (AtomClass::Ord, AtomClass::Rel)
        | (AtomClass::Op, AtomClass::Rel)
        | (AtomClass::Close, AtomClass::Rel)
        | (AtomClass::Inner, AtomClass::Rel)
        | (AtomClass::Rel, AtomClass::Ord)
        | (AtomClass::Rel, AtomClass::Op)
        | (AtomClass::Rel, AtomClass::Open)
        | (AtomClass::Rel, AtomClass::Inner) => MuSkipKind::Thick,
        (AtomClass::Ord, AtomClass::Inner)
        | (AtomClass::Op, AtomClass::Inner)
        | (AtomClass::Close, AtomClass::Op)
        | (AtomClass::Close, AtomClass::Inner)
        | (AtomClass::Punct, AtomClass::Ord)
        | (AtomClass::Punct, AtomClass::Op)
        | (AtomClass::Punct, AtomClass::Rel)
        | (AtomClass::Punct, AtomClass::Open)
        | (AtomClass::Punct, AtomClass::Close)
        | (AtomClass::Punct, AtomClass::Inner)
        | (AtomClass::Inner, AtomClass::Ord)
        | (AtomClass::Inner, AtomClass::Op)
        | (AtomClass::Inner, AtomClass::Open)
        | (AtomClass::Inner, AtomClass::Punct) => MuSkipKind::Thin,
        (AtomClass::Close, AtomClass::Bin) | (AtomClass::Inner, AtomClass::Bin) => MuSkipKind::Med,
        _ => return None,
    };
    Some(kind)
}

/// Nominal math-unit widths from the TeXbook spacing table.
///
/// These values describe the spacing classes; the layout engine reads actual
/// widths from the current `MathSpacing` parameters instead of using this
/// helper as a default.
pub const fn spacing_mu(left: AtomClass, right: AtomClass, style: Style) -> i32 {
    match spacing_kind(left, right, style) {
        Some(MuSkipKind::Thin) => 3,
        Some(MuSkipKind::Med) => 4,
        Some(MuSkipKind::Thick) => 5,
        None => 0,
    }
}

const fn normalize_bin(class: AtomClass, neighbor: AtomClass) -> AtomClass {
    if matches!(class, AtomClass::Bin)
        && !matches!(
            neighbor,
            AtomClass::Ord | AtomClass::Op | AtomClass::Close | AtomClass::Inner
        )
    {
        AtomClass::Ord
    } else {
        class
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_math_symbols() {
        assert_eq!(AtomClass::for_ascii('x'), AtomClass::Ord);
        assert_eq!(AtomClass::for_ascii('+'), AtomClass::Bin);
        assert_eq!(AtomClass::for_ascii('='), AtomClass::Rel);
        assert_eq!(AtomClass::for_ascii('('), AtomClass::Open);
        assert_eq!(AtomClass::for_ascii(')'), AtomClass::Close);
        assert_eq!(AtomClass::for_ascii(','), AtomClass::Punct);
    }

    #[test]
    fn packs_and_unpacks_mathchar_class_family_and_code() {
        let alpha = MathAtom::from_math_code(0x010b).unwrap();
        assert_eq!(alpha.class, AtomClass::Ord);
        assert_eq!(alpha.family, ITALIC_FAMILY);
        assert_eq!(alpha.code, 0x0b);

        let relation = MathAtom::from_math_code(0x3233).unwrap();
        assert_eq!(relation.class, AtomClass::Rel);
        assert_eq!(relation.family, SYMBOL_FAMILY);
        assert_eq!(relation.code, 0x33);

        let variable = MathAtom::from_math_code(0x7000).unwrap();
        assert_eq!(variable.class, AtomClass::Ord);
        assert_eq!(variable.family, ROMAN_FAMILY);
        assert_eq!(variable.code, 0);
        let overridden = MathAtom::from_math_code_with_family(0x7141, Some(2)).unwrap();
        assert_eq!(overridden.family, 2);
        assert_eq!(overridden.code, b'A');
        assert!(MathAtom::from_math_code(0x8000).is_none());

        let direct = MathAtom::new(AtomClass::Ord, 'x');
        assert_eq!(direct.family, ITALIC_FAMILY);
        assert_eq!(direct.code, b'x');
    }

    #[test]
    fn applies_tex_atom_spacing_in_text_style() {
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Bin, Style::Text),
            Some(MuSkipKind::Med)
        );
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Rel, Style::Text),
            Some(MuSkipKind::Thick)
        );
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Op, Style::Text),
            Some(MuSkipKind::Thin)
        );
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Rel, Style::Script),
            None
        );
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Rel, Style::TextCramped),
            Some(MuSkipKind::Thick)
        );
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Rel, Style::ScriptCramped),
            None
        );
    }

    #[test]
    fn default_math_spacing_matches_initex() {
        let spacing = MathSpacing::default();
        assert_eq!(spacing.thin_mu_skip, MuGlue::ZERO);
        assert_eq!(spacing.med_mu_skip, MuGlue::ZERO);
        assert_eq!(spacing.thick_mu_skip, MuGlue::ZERO);
        assert_eq!(
            spacing_kind(AtomClass::Ord, AtomClass::Rel, Style::Text),
            Some(MuSkipKind::Thick)
        );
    }

    #[test]
    fn derives_cramped_script_and_fraction_styles() {
        assert_eq!(Style::Display.cramped(), Style::DisplayCramped);
        assert!(Style::ScriptCramped.is_cramped());
        assert_eq!(Style::DisplayCramped.superscript(), Style::ScriptCramped);
        assert_eq!(Style::Text.superscript(), Style::Script);
        assert_eq!(Style::Text.subscript(), Style::ScriptCramped);
        assert_eq!(Style::Script.subscript(), Style::ScriptScriptCramped);
        assert_eq!(Style::Display.fraction_numerator(), Style::Text);
        assert_eq!(Style::Display.fraction_denominator(), Style::TextCramped);
        assert_eq!(Style::Text.fraction_denominator(), Style::ScriptCramped);
    }

    #[test]
    fn attaches_superscripts_and_subscripts_to_an_atom() {
        let mut list = MathList::new();
        list.push_character('x');
        let mut superscript = MathList::new();
        superscript.push_character('2');
        let mut subscript = MathList::new();
        subscript.push_character('i');
        assert!(list.attach_script(ScriptKind::Superscript, superscript));
        assert!(list.attach_script(ScriptKind::Subscript, subscript));
        assert!(matches!(
            &list.nodes[0],
            MathNode::Script {
                superscript: Some(_),
                subscript: Some(_),
                ..
            }
        ));
        assert_eq!(list.nodes[0].class(), AtomClass::Ord);
        assert!(!list.attach_script(ScriptKind::Superscript, MathList::new()));
    }

    #[test]
    fn fenced_and_middle_nodes_expose_tex_spacing_classes() {
        let delimiter = Delimiter::new(0, b'(', 3, 0);
        let fenced = MathNode::Fenced {
            left: Some(delimiter),
            right: Some(delimiter),
            body: Box::new(MathList::new()),
        };
        assert_eq!(fenced.class(), AtomClass::Inner);
        assert_eq!(MathNode::Middle(Some(delimiter)).class(), AtomClass::Ord);
    }

    #[test]
    fn limits_modes_follow_style_and_operator_scripts_attach_directly() {
        assert!(LimitsMode::DisplayLimits.applies_in(Style::Display));
        assert!(LimitsMode::DisplayLimits.applies_in(Style::DisplayCramped));
        assert!(!LimitsMode::DisplayLimits.applies_in(Style::Text));
        assert!(LimitsMode::Limits.applies_in(Style::Script));
        assert!(!LimitsMode::NoLimits.applies_in(Style::Display));

        let mut list = MathList::new();
        list.nodes.push(MathNode::Operator {
            base: Box::new(MathNode::Atom(MathAtom {
                class: AtomClass::Op,
                family: EXTENSION_FAMILY,
                code: 0x50,
            })),
            limits: LimitsMode::DisplayLimits,
            superscript: None,
            subscript: None,
        });
        let mut script = MathList::new();
        script.push_character('n');
        assert!(list.attach_script(ScriptKind::Superscript, script));
        assert!(matches!(
            &list.nodes[0],
            MathNode::Operator {
                superscript: Some(_),
                subscript: None,
                ..
            }
        ));
        assert_eq!(list.nodes[0].class(), AtomClass::Op);
    }
}
