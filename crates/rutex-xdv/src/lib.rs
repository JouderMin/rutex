//! Deterministic XDV serialization for positioned TFM/Type 1 pages.
//!
//! The writer emits the classic DVI instructions used by TFM fonts together
//! with the XDV preamble identifier and explicit page-size specials consumed
//! by `xdvipdfmx`. Movement values are cached in the DVI `w/x/y/z` registers,
//! and font definitions are written on first use.

#![warn(missing_docs)]

const PREAMBLE: u8 = 247;
const BOP: u8 = 139;
const EOP: u8 = 140;
const SET_RULE: u8 = 132;
const W_0: u8 = 147;
const W_1: u8 = 148;
const X_0: u8 = 152;
const X_1: u8 = 153;
const Y_0: u8 = 161;
const Y_1: u8 = 162;
const Z_0: u8 = 166;
const Z_1: u8 = 167;
const FONT_NUMBER_BASE: u8 = 171;
const FNT_1: u8 = 235;
const XXX_1: u8 = 239;
const XXX_2: u8 = 240;
const XXX_3: u8 = 241;
const FONT_DEF_1: u8 = 243;
const POST: u8 = 248;
const POST_POST: u8 = 249;
const XDV_ID: u8 = 7;
const DVI_NUMERATOR: u32 = 25_400_000;
const DVI_DENOMINATOR: u32 = 473_628_672;
// DVI drivers, including xdvipdfmx, add a one-inch page origin by default.
const DVI_ORIGIN_OFFSET: i32 = 4_736_287;
const COMMENT: &[u8] = b"rutex output";

/// A complete XDV input: pages in reading order and their font instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Pages in reading order.
    pub pages: Vec<Page>,
    /// Font instances referenced by [`TextRun::font`].
    pub fonts: Vec<Font>,
}

/// One page in scaled points with a top-left origin and downward y axis.
///
/// The writer applies the conventional one-inch DVI origin offset, so
/// `xdvipdfmx` with its default offsets places these coordinates on the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Page width in scaled points.
    pub width: i32,
    /// Page height in scaled points.
    pub height: i32,
    /// Positioned text and rules in drawing order.
    pub items: Vec<Item>,
}

/// One positioned item on an XDV page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A sequence of glyph codes in one loaded font instance.
    Text(TextRun),
    /// A filled rectangle.
    Rule(Rule),
    /// A positioned driver special instruction.
    Special(Special),
}

/// A driver-specific special instruction emitted at a page position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Special {
    /// Left edge in scaled points from the page's left edge.
    pub x: i32,
    /// Reference position in scaled points below the page's top edge.
    pub y: i32,
    /// Raw special payload bytes.
    pub bytes: Vec<u8>,
}

/// A same-font glyph sequence starting at one baseline origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRun {
    /// Left edge in scaled points from the page's left edge.
    pub x: i32,
    /// Baseline in scaled points below the page's top edge.
    pub y: i32,
    /// Zero-based index into [`Document::fonts`].
    pub font: usize,
    /// Font-encoding codes, not UTF-8 text.
    pub text: Vec<u8>,
    /// Total horizontal advance of the run in scaled points.
    pub advance: i32,
}

/// A filled rectangle measured from the page's top-left corner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Left edge in scaled points.
    pub x: i32,
    /// Top edge in scaled points below the page's top edge.
    pub y: i32,
    /// Rule width in scaled points.
    pub width: i32,
    /// Rule height in scaled points.
    pub height: i32,
}

/// One TFM font loaded at a specific scaled size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Font {
    /// TFM/file name, such as `cmr10`.
    pub name: String,
    /// TFM checksum copied into the DVI font definition.
    pub checksum: u32,
    /// TFM design size in scaled points.
    pub design_size: i32,
    /// Requested font size in scaled points.
    pub scaled_size: i32,
}

/// Errors raised while validating or serializing an XDV document.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// An XDV postamble stores the total page count in 16 bits.
    #[error("too many XDV pages: {0} (maximum is 65535)")]
    TooManyPages(usize),
    /// DVI font numbers are limited to the two-byte form implemented here.
    #[error("too many XDV fonts: {0} (maximum is 65535)")]
    TooManyFonts(usize),
    /// A page must have positive dimensions that fit in 32 bits.
    #[error("invalid XDV page dimensions {width} x {height} sp")]
    InvalidPageDimensions {
        /// Page width.
        width: i32,
        /// Page height.
        height: i32,
    },
    /// A rule cannot have a negative width or height.
    #[error("invalid XDV rule dimensions {width} x {height} sp")]
    InvalidRule {
        /// Rule width.
        width: i32,
        /// Rule height.
        height: i32,
    },
    /// A text run refers to a font that is not in the document.
    #[error("XDV text run references missing font {0}")]
    MissingFont(usize),
    /// A font definition needs a non-empty ASCII name of at most 255 bytes.
    #[error("invalid XDV font {index}: {reason}")]
    InvalidFont {
        /// Zero-based font index.
        index: usize,
        /// Reason the definition is invalid.
        reason: &'static str,
    },
    /// A layout dimension cannot be represented by the 32-bit XDV format.
    #[error("dimension {0} sp is out of range for XDV")]
    DimensionOutOfRange(i64),
    /// XDV magnification must be between 1 and 32768.
    #[error("invalid XDV magnification {0}")]
    InvalidMagnification(u32),
}

/// Serializes a positioned document to deterministic XDV bytes at magnification 1000.
pub fn write_xdv(document: &Document) -> Result<Vec<u8>, Error> {
    write_xdv_with_magnification(document, 1000)
}

/// Serializes a positioned document with an explicit DVI/XDV magnification factor.
pub fn write_xdv_with_magnification(
    document: &Document,
    magnification: u32,
) -> Result<Vec<u8>, Error> {
    if document.pages.is_empty() {
        return Err(Error::InvalidPageDimensions {
            width: 0,
            height: 0,
        });
    }
    if document.pages.len() > usize::from(u16::MAX) {
        return Err(Error::TooManyPages(document.pages.len()));
    }
    if document.fonts.len() > usize::from(u16::MAX) {
        return Err(Error::TooManyFonts(document.fonts.len()));
    }
    if !(1..=32768).contains(&magnification) {
        return Err(Error::InvalidMagnification(magnification));
    }
    validate_fonts(&document.fonts)?;

    let mut output = Vec::new();
    write_preamble(&mut output, magnification);
    let mut last_bop = -1_i32;
    let mut max_h = 0_i32;
    let mut max_v = 0_i32;
    let mut defined = vec![false; document.fonts.len()];
    for (page_index, page) in document.pages.iter().enumerate() {
        if page.width <= 0 || page.height <= 0 {
            return Err(Error::InvalidPageDimensions {
                width: page.width,
                height: page.height,
            });
        }
        let bop_offset = to_i32(output.len() as i64)?;
        let previous_bop = last_bop;
        last_bop = bop_offset;
        output.push(BOP);
        write_u32(&mut output, (page_index + 1) as u32);
        for _ in 1..10 {
            write_u32(&mut output, 0);
        }
        write_i32(&mut output, previous_bop);
        write_page_size(&mut output, page.width, page.height);
        let mut movement = Movement::new();
        for item in &page.items {
            match item {
                Item::Text(run) => {
                    if run.text.is_empty() {
                        continue;
                    }
                    if run.font >= document.fonts.len() {
                        return Err(Error::MissingFont(run.font));
                    }
                    if !defined[run.font] {
                        write_font_definition(&mut output, run.font, &document.fonts[run.font]);
                        defined[run.font] = true;
                    }
                    movement.move_to(
                        &mut output,
                        run.x.saturating_sub(DVI_ORIGIN_OFFSET),
                        run.y.saturating_sub(DVI_ORIGIN_OFFSET),
                    )?;
                    movement.select_font(&mut output, run.font);
                    for &code in &run.text {
                        if code < 128 {
                            output.push(code);
                        } else {
                            output.push(128);
                            output.push(code);
                        }
                    }
                    movement.advance_h(run.advance)?;
                    max_h = max_h.max(
                        run.x
                            .saturating_sub(DVI_ORIGIN_OFFSET)
                            .saturating_add(run.advance),
                    );
                    max_v = max_v.max(run.y.saturating_sub(DVI_ORIGIN_OFFSET));
                }
                Item::Rule(rule) => {
                    write_rule(&mut output, &mut movement, rule)?;
                    max_h = max_h.max(
                        rule.x
                            .saturating_sub(DVI_ORIGIN_OFFSET)
                            .saturating_add(rule.width),
                    );
                    max_v = max_v.max(
                        rule.y
                            .saturating_sub(DVI_ORIGIN_OFFSET)
                            .saturating_add(rule.height),
                    );
                }
                Item::Special(special) => {
                    movement.move_to(
                        &mut output,
                        special.x.saturating_sub(DVI_ORIGIN_OFFSET),
                        special.y.saturating_sub(DVI_ORIGIN_OFFSET),
                    )?;
                    write_special(&mut output, &special.bytes);
                    max_h = max_h.max(special.x.saturating_sub(DVI_ORIGIN_OFFSET));
                    max_v = max_v.max(special.y.saturating_sub(DVI_ORIGIN_OFFSET));
                }
            }
        }
        output.push(EOP);
    }

    let post_offset = to_i32(output.len() as i64)?;
    output.push(POST);
    write_i32(&mut output, last_bop);
    write_u32(&mut output, DVI_NUMERATOR);
    write_u32(&mut output, DVI_DENOMINATOR);
    write_u32(&mut output, magnification);
    write_i32(&mut output, max_v);
    write_i32(&mut output, max_h);
    write_u16(&mut output, 0);
    write_u16(&mut output, document.pages.len() as u16);
    for (index, font) in document.fonts.iter().enumerate() {
        if defined[index] {
            write_font_definition(&mut output, index, font);
        }
    }
    output.push(POST_POST);
    write_i32(&mut output, post_offset);
    output.push(XDV_ID);
    let minimum = output.len() + 4;
    while output.len() < minimum || !output.len().is_multiple_of(4) {
        output.push(0xdf);
    }
    Ok(output)
}

fn write_preamble(output: &mut Vec<u8>, magnification: u32) {
    output.push(PREAMBLE);
    output.push(XDV_ID);
    write_u32(output, DVI_NUMERATOR);
    write_u32(output, DVI_DENOMINATOR);
    write_u32(output, magnification);
    output.push(COMMENT.len() as u8);
    output.extend_from_slice(COMMENT);
}

fn write_special(output: &mut Vec<u8>, bytes: &[u8]) {
    match bytes.len() {
        length if length <= usize::from(u8::MAX) => {
            output.push(XXX_1);
            output.push(length as u8);
        }
        length if length <= usize::from(u16::MAX) => {
            output.push(XXX_2);
            output.extend_from_slice(&(length as u16).to_be_bytes());
        }
        length if length <= 0x00ff_ffff => {
            output.push(XXX_3);
            output.push((length >> 16) as u8);
            output.push((length >> 8) as u8);
            output.push(length as u8);
        }
        _ => return,
    }
    output.extend_from_slice(bytes);
}

fn write_page_size(output: &mut Vec<u8>, width: i32, height: i32) {
    let special = format!("pdf:pagesize width {width}sp height {height}sp");
    output.push(XXX_1);
    output.push(special.len() as u8);
    output.extend_from_slice(special.as_bytes());
}

fn validate_fonts(fonts: &[Font]) -> Result<(), Error> {
    for (index, font) in fonts.iter().enumerate() {
        if font.name.is_empty() || font.name.len() > 255 || !font.name.is_ascii() {
            return Err(Error::InvalidFont {
                index,
                reason: "name must be non-empty ASCII of at most 255 bytes",
            });
        }
        if font.scaled_size <= 0 || font.design_size <= 0 {
            return Err(Error::InvalidFont {
                index,
                reason: "font sizes must be positive",
            });
        }
    }
    Ok(())
}

fn write_font_definition(output: &mut Vec<u8>, index: usize, font: &Font) {
    let number = index as u32;
    let width = encoded_width(number);
    output.push(FONT_DEF_1 + width as u8 - 1);
    write_unsigned(output, number, width);
    write_u32(output, font.checksum);
    write_i32(output, font.scaled_size);
    write_i32(output, font.design_size);
    output.push(0);
    output.push(font.name.len() as u8);
    output.extend_from_slice(font.name.as_bytes());
}

fn write_rule(output: &mut Vec<u8>, movement: &mut Movement, rule: &Rule) -> Result<(), Error> {
    if rule.width < 0 || rule.height < 0 {
        return Err(Error::InvalidRule {
            width: rule.width,
            height: rule.height,
        });
    }
    if rule.width == 0 || rule.height == 0 {
        return Ok(());
    }
    let bottom = rule
        .y
        .saturating_sub(DVI_ORIGIN_OFFSET)
        .checked_add(rule.height)
        .ok_or(Error::DimensionOutOfRange(
            i64::from(rule.y) + i64::from(rule.height),
        ))?;
    movement.move_to(output, rule.x.saturating_sub(DVI_ORIGIN_OFFSET), bottom)?;
    output.push(SET_RULE);
    write_i32(output, rule.height);
    write_i32(output, rule.width);
    movement.advance_h(rule.width)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheSlot {
    First,
    Second,
}

#[derive(Debug)]
struct AxisCache {
    first: i32,
    second: i32,
    first_used: u64,
    second_used: u64,
    clock: u64,
}

impl AxisCache {
    fn new() -> Self {
        Self {
            first: 0,
            second: 0,
            first_used: 0,
            second_used: 0,
            clock: 0,
        }
    }

    fn touch_first(&mut self) {
        self.clock += 1;
        self.first_used = self.clock;
    }

    fn touch_second(&mut self) {
        self.clock += 1;
        self.second_used = self.clock;
    }

    fn assign(&mut self, value: i32) -> CacheSlot {
        if self.first == 0 {
            self.first = value;
            self.touch_first();
            CacheSlot::First
        } else if self.second == 0 {
            self.second = value;
            self.touch_second();
            CacheSlot::Second
        } else if self.first_used <= self.second_used {
            self.first = value;
            self.touch_first();
            CacheSlot::First
        } else {
            self.second = value;
            self.touch_second();
            CacheSlot::Second
        }
    }
}

#[derive(Debug)]
struct Movement {
    h: i32,
    v: i32,
    horizontal: AxisCache,
    vertical: AxisCache,
    current_font: Option<usize>,
}

impl Movement {
    fn new() -> Self {
        Self {
            h: 0,
            v: 0,
            horizontal: AxisCache::new(),
            vertical: AxisCache::new(),
            current_font: None,
        }
    }

    fn move_to(&mut self, output: &mut Vec<u8>, target_h: i32, target_v: i32) -> Result<(), Error> {
        let dh = target_h
            .checked_sub(self.h)
            .ok_or(Error::DimensionOutOfRange(
                i64::from(target_h) - i64::from(self.h),
            ))?;
        self.move_h(output, dh);
        let dv = target_v
            .checked_sub(self.v)
            .ok_or(Error::DimensionOutOfRange(
                i64::from(target_v) - i64::from(self.v),
            ))?;
        self.move_v(output, dv);
        Ok(())
    }

    fn move_h(&mut self, output: &mut Vec<u8>, delta: i32) {
        if delta == 0 {
            return;
        }
        if delta == self.horizontal.first {
            output.push(W_0);
            self.horizontal.touch_first();
        } else if delta == self.horizontal.second {
            output.push(X_0);
            self.horizontal.touch_second();
        } else {
            let width = signed_width(delta);
            let base = match self.horizontal.assign(delta) {
                CacheSlot::First => W_1,
                CacheSlot::Second => X_1,
            };
            output.push(base + width as u8 - 1);
            write_signed(output, delta, width);
        }
        self.h = self.h.saturating_add(delta);
    }

    fn move_v(&mut self, output: &mut Vec<u8>, delta: i32) {
        if delta == 0 {
            return;
        }
        if delta == self.vertical.first {
            output.push(Y_0);
            self.vertical.touch_first();
        } else if delta == self.vertical.second {
            output.push(Z_0);
            self.vertical.touch_second();
        } else {
            let width = signed_width(delta);
            let base = match self.vertical.assign(delta) {
                CacheSlot::First => Y_1,
                CacheSlot::Second => Z_1,
            };
            output.push(base + width as u8 - 1);
            write_signed(output, delta, width);
        }
        self.v = self.v.saturating_add(delta);
    }

    fn select_font(&mut self, output: &mut Vec<u8>, font: usize) {
        if self.current_font == Some(font) {
            return;
        }
        write_font_selection(output, font as u32);
        self.current_font = Some(font);
    }

    fn advance_h(&mut self, delta: i32) -> Result<(), Error> {
        self.h = self.h.checked_add(delta).ok_or(Error::DimensionOutOfRange(
            i64::from(self.h) + i64::from(delta),
        ))?;
        Ok(())
    }
}

fn write_font_selection(output: &mut Vec<u8>, font: u32) {
    if font < 64 {
        output.push(FONT_NUMBER_BASE + font as u8);
        return;
    }
    let width = encoded_width(font);
    output.push(FNT_1 + width as u8 - 1);
    write_unsigned(output, font, width);
}

fn encoded_width(value: u32) -> usize {
    if value <= u32::from(u8::MAX) { 1 } else { 2 }
}

fn signed_width(value: i32) -> usize {
    if i8::try_from(value).is_ok() {
        1
    } else if i16::try_from(value).is_ok() {
        2
    } else if (-0x80_0000..=0x7f_ffff).contains(&value) {
        3
    } else {
        4
    }
}

fn write_unsigned(output: &mut Vec<u8>, value: u32, width: usize) {
    let bytes = value.to_be_bytes();
    output.extend_from_slice(&bytes[4 - width..]);
}

fn write_signed(output: &mut Vec<u8>, value: i32, width: usize) {
    let bytes = value.to_be_bytes();
    output.extend_from_slice(&bytes[4 - width..]);
}

fn write_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_be_bytes());
}

fn write_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_be_bytes());
}

fn write_i32(output: &mut Vec<u8>, value: i32) {
    output.extend_from_slice(&value.to_be_bytes());
}

fn to_i32(value: i64) -> Result<i32, Error> {
    i32::try_from(value).map_err(|_| Error::DimensionOutOfRange(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_document() -> Document {
        Document {
            pages: vec![Page {
                width: 39_158_276,
                height: 55_380_990,
                items: vec![
                    Item::Text(TextRun {
                        x: 4_736_287,
                        y: 4_736_287,
                        font: 0,
                        text: vec![b'A', 200],
                        advance: 655_360,
                    }),
                    Item::Rule(Rule {
                        x: 5_000_000,
                        y: 5_000_000,
                        width: 327_680,
                        height: 65_536,
                    }),
                ],
            }],
            fonts: vec![Font {
                name: "cmr10".to_owned(),
                checksum: 0x4bf1_6079,
                design_size: 655_360,
                scaled_size: 655_360,
            }],
        }
    }

    #[test]
    fn writes_an_xdv_preamble_page_size_font_and_postamble() {
        let xdv = write_xdv(&sample_document()).unwrap();

        assert_eq!(&xdv[..2], &[PREAMBLE, XDV_ID]);
        let expected = b"pdf:pagesize width 39158276sp height 55380990sp";
        assert!(
            xdv.windows(expected.len() + 2)
                .any(|bytes| bytes[0] == XXX_1
                    && usize::from(bytes[1]) == expected.len()
                    && &bytes[2..] == expected)
        );
        assert!(xdv.windows(5).any(|bytes| bytes == b"cmr10"));
        assert!(xdv.windows(4).any(|bytes| bytes == [BOP, 0, 0, 0]));
        assert!(xdv.contains(&SET_RULE));
        assert!(xdv.contains(&POST));
        assert!(xdv.contains(&POST_POST));
        assert_eq!(xdv.len() % 4, 0);
    }

    #[test]
    fn encodes_high_codes_and_negative_vertical_moves() {
        let mut document = sample_document();
        if let Item::Text(run) = &mut document.pages[0].items[0] {
            run.x = 1_000_000;
            run.y = -70_000;
            run.text = vec![b'A', 255];
        }
        let xdv = write_xdv(&document).unwrap();

        assert!(xdv.windows(2).any(|bytes| bytes == [128, 255]));
        assert!(xdv.iter().any(|byte| (Y_1..=Z_1 + 3).contains(byte)));
    }

    #[test]
    fn movement_cache_reuses_w_x_y_z_registers() {
        let mut movement = Movement::new();
        let mut output = Vec::new();

        movement.move_to(&mut output, 100, 10).unwrap();
        assert_eq!(output, vec![W_1, 100, Y_1, 10]);

        output.clear();
        movement.move_to(&mut output, 300, 20).unwrap();
        assert_eq!(output, vec![X_1 + 1, 0, 200, Y_0]);

        output.clear();
        movement.move_to(&mut output, 500, 40).unwrap();
        assert_eq!(output, vec![X_0, Z_1, 20]);

        output.clear();
        movement.move_to(&mut output, 500, 60).unwrap();
        assert_eq!(output, vec![Z_0]);
    }

    #[test]
    fn defines_fonts_on_demand_and_repeats_used_fonts_in_postamble() {
        let font = |name: &str| Font {
            name: name.to_owned(),
            checksum: 0x2222_2222,
            design_size: 655_360,
            scaled_size: 655_360,
        };
        let document = Document {
            pages: vec![Page {
                width: 10_000,
                height: 10_000,
                items: vec![
                    Item::Text(TextRun {
                        x: DVI_ORIGIN_OFFSET,
                        y: DVI_ORIGIN_OFFSET,
                        font: 0,
                        text: vec![b'A'],
                        advance: 100,
                    }),
                    Item::Text(TextRun {
                        x: DVI_ORIGIN_OFFSET + 200,
                        y: DVI_ORIGIN_OFFSET,
                        font: 1,
                        text: vec![b'B'],
                        advance: 100,
                    }),
                ],
            }],
            fonts: vec![font("fontzero"), font("fontone")],
        };
        let xdv = write_xdv(&document).unwrap();
        let find = |needle: &[u8]| {
            xdv.windows(needle.len())
                .position(|window| window == needle)
                .unwrap()
        };
        let font_zero = find(b"fontzero");
        let glyph_a = xdv.iter().position(|&byte| byte == b'A').unwrap();
        let font_one = find(b"fontone");
        let glyph_b = xdv.iter().position(|&byte| byte == b'B').unwrap();

        assert!(font_zero < glyph_a);
        assert!(glyph_a < font_one);
        assert!(font_one < glyph_b);
        assert_eq!(
            xdv.windows(8)
                .filter(|window| *window == b"fontzero")
                .count(),
            2
        );
    }

    #[test]
    fn rejects_missing_fonts_and_negative_rules() {
        let mut missing = sample_document();
        missing.fonts.clear();
        assert_eq!(write_xdv(&missing), Err(Error::MissingFont(0)));

        let mut rule = sample_document();
        rule.pages[0].items = vec![Item::Rule(Rule {
            x: 0,
            y: 0,
            width: -1,
            height: 1,
        })];
        assert_eq!(
            write_xdv(&rule),
            Err(Error::InvalidRule {
                width: -1,
                height: 1
            })
        );
    }

    #[test]
    fn serializes_short_and_long_special_payloads() {
        let mut document = sample_document();
        document.pages[0].items = vec![
            Item::Special(Special {
                x: DVI_ORIGIN_OFFSET,
                y: DVI_ORIGIN_OFFSET,
                bytes: b"short".to_vec(),
            }),
            Item::Special(Special {
                x: DVI_ORIGIN_OFFSET,
                y: DVI_ORIGIN_OFFSET,
                bytes: vec![b'x'; 300],
            }),
        ];
        let xdv = write_xdv(&document).unwrap();
        assert!(xdv.windows(7).any(|window| window == b"\xef\x05short"));
        assert!(
            xdv.windows(5)
                .any(|window| window == [XXX_2, 0x01, 0x2c, b'x', b'x'])
        );
    }
}
