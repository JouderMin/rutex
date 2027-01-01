use std::borrow::Cow;

#[cfg(test)]
use crate::boxes::Glue;
use crate::boxes::Scaled;

use super::{ExtensibleRecipe, FontError, GlyphMetrics, ShapedGlyph, ShapedItem};

const FIX_WORD_DENOMINATOR: i128 = 1 << 20;

#[derive(Debug, Clone)]
pub(crate) struct TfmFont {
    checksum: u32,
    design_size: Scaled,
    bc: u8,
    ec: u8,
    characters: Vec<Option<CharacterMetric>>,
    lig_kern: Vec<LigKernEntry>,
    kerns: Vec<Scaled>,
    fontdimens: Vec<Scaled>,
    extensible: Vec<ExtensibleRecipe>,
}

#[derive(Debug, Clone, Copy, Default)]
struct CharacterMetric {
    width: Scaled,
    height: Scaled,
    depth: Scaled,
    italic: Scaled,
    tag: u8,
    remainder: u8,
}

#[derive(Debug, Clone, Copy)]
struct LigKernEntry {
    b0: u8,
    next: u8,
    opcode: u8,
    operand: u8,
}

impl TfmFont {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, FontError> {
        if bytes.len() < 24 {
            return Err(FontError::new("file is shorter than the TFM header"));
        }
        let lf = read_u16(bytes, 0)? as usize;
        let lh = read_u16(bytes, 2)? as usize;
        let bc = read_u16(bytes, 4)?;
        let ec = read_u16(bytes, 6)?;
        let nw = read_u16(bytes, 8)? as usize;
        let nh = read_u16(bytes, 10)? as usize;
        let nd = read_u16(bytes, 12)? as usize;
        let ni = read_u16(bytes, 14)? as usize;
        let nl = read_u16(bytes, 16)? as usize;
        let nk = read_u16(bytes, 18)? as usize;
        let ne = read_u16(bytes, 20)? as usize;
        let np = read_u16(bytes, 22)? as usize;

        let declared_length = lf
            .checked_mul(4)
            .ok_or_else(|| FontError::new("TFM length overflows"))?;
        if bytes.len() != declared_length {
            return Err(FontError::new(format!(
                "declared length {declared_length} does not match {} bytes",
                bytes.len()
            )));
        }
        let header_length = lh
            .checked_mul(4)
            .and_then(|length| length.checked_add(24))
            .ok_or_else(|| FontError::new("TFM header length overflows"))?;
        if header_length > bytes.len() {
            return Err(FontError::new("TFM header extends past end of file"));
        }
        if bc > ec || ec > 255 || bc > 255 {
            return Err(FontError::new(format!(
                "invalid TFM character range {bc}..={ec}"
            )));
        }

        let checksum = read_u32(bytes, 24)?;
        let design_fix = read_i32(bytes, 28)?;
        if design_fix <= 0 {
            return Err(FontError::new("TFM design size must be positive"));
        }
        let design_size = scaled_from_absolute_fix(design_fix)?;
        let mut offset = header_length;

        let character_count = ec as usize - bc as usize + 1;
        let character_bytes = checked_bytes(character_count, 4, "character table")?;
        let character_slice = take(bytes, &mut offset, character_bytes, "character table")?;
        let widths = read_fix_array(bytes, &mut offset, nw, design_size, "width table")?;
        let heights = read_fix_array(bytes, &mut offset, nh, design_size, "height table")?;
        let depths = read_fix_array(bytes, &mut offset, nd, design_size, "depth table")?;
        let italics = read_fix_array(bytes, &mut offset, ni, design_size, "italic table")?;

        let lig_bytes = checked_bytes(nl, 4, "lig/kern table")?;
        let lig_slice = take(bytes, &mut offset, lig_bytes, "lig/kern table")?;
        let mut lig_kern = Vec::with_capacity(nl);
        for chunk in lig_slice.as_chunks::<4>().0 {
            let entry = LigKernEntry {
                b0: chunk[0],
                next: chunk[1],
                opcode: chunk[2],
                operand: chunk[3],
            };
            if !matches!(entry.opcode, 0 | 128) {
                return Err(FontError::new(format!(
                    "unsupported TFM lig/kern opcode {}",
                    entry.opcode
                )));
            }
            lig_kern.push(entry);
        }
        let kerns = read_fix_array(bytes, &mut offset, nk, design_size, "kern table")?;
        let extensible_bytes = checked_bytes(ne, 4, "extensible table")?;
        let extensible_slice = take(bytes, &mut offset, extensible_bytes, "extensible table")?;
        let fontdimens = read_fix_array(bytes, &mut offset, np, design_size, "fontdimen table")?;
        if offset != bytes.len() {
            return Err(FontError::new(format!(
                "TFM has {} unparsed trailing bytes",
                bytes.len() - offset
            )));
        }
        if fontdimens.len() < 4 {
            return Err(FontError::new(
                "TFM must define at least four fontdimens for interword spacing",
            ));
        }

        let mut characters = Vec::with_capacity(character_count);
        for chunk in character_slice.as_chunks::<4>().0 {
            let word = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let width_index = ((word >> 24) & 0xff) as usize;
            let height_index = ((word >> 20) & 0x0f) as usize;
            let depth_index = ((word >> 16) & 0x0f) as usize;
            let italic_index = ((word >> 10) & 0x3f) as usize;
            let tag = ((word >> 8) & 0x03) as u8;
            let remainder = (word & 0xff) as u8;
            if width_index >= widths.len()
                || height_index >= heights.len()
                || depth_index >= depths.len()
                || italic_index >= italics.len()
            {
                return Err(FontError::new("TFM character metric index is out of range"));
            }
            if tag == 1 && usize::from(remainder) >= lig_kern.len() {
                return Err(FontError::new("TFM lig/kern program index is out of range"));
            }
            if tag == 2 && !(bc..=ec).contains(&u16::from(remainder)) {
                return Err(FontError::new(
                    "TFM next-larger character index is out of range",
                ));
            }
            if tag == 3 && usize::from(remainder) >= ne {
                return Err(FontError::new(
                    "TFM extensible recipe index is out of range",
                ));
            }
            characters.push(Some(CharacterMetric {
                width: widths[width_index],
                height: heights[height_index],
                depth: depths[depth_index],
                italic: italics[italic_index],
                tag,
                remainder,
            }));
        }

        for entry in &lig_kern {
            if entry.opcode == 128 && usize::from(entry.operand) >= kerns.len() {
                return Err(FontError::new("TFM kern index is out of range"));
            }
        }

        let mut extensible = Vec::with_capacity(ne);
        for chunk in extensible_slice.as_chunks::<4>().0 {
            let piece = |code: u8| (code != 0).then_some(code);
            let recipe = ExtensibleRecipe {
                top: piece(chunk[0]),
                middle: piece(chunk[1]),
                bottom: piece(chunk[2]),
                repeat: piece(chunk[3]),
            };
            for code in [recipe.top, recipe.middle, recipe.bottom, recipe.repeat]
                .into_iter()
                .flatten()
            {
                if !(bc as u8..=ec as u8).contains(&code)
                    || !characters
                        .get(usize::from(code - bc as u8))
                        .is_some_and(Option::is_some)
                {
                    return Err(FontError::new("TFM extensible glyph index is out of range"));
                }
            }
            extensible.push(recipe);
        }

        for code in bc as u8..=ec as u8 {
            let mut current = code;
            let mut steps = 0_usize;
            while let Some(next) = characters
                .get(usize::from(current - bc as u8))
                .and_then(Option::as_ref)
                .filter(|character| character.tag == 2)
                .map(|character| character.remainder)
            {
                current = next;
                steps += 1;
                if current == code || steps > character_count {
                    return Err(FontError::new("TFM next-larger chain contains a cycle"));
                }
            }
        }

        Ok(Self {
            checksum,
            design_size,
            bc: bc as u8,
            ec: ec as u8,
            characters,
            lig_kern,
            kerns,
            fontdimens,
            extensible,
        })
    }

    pub(crate) fn design_size(&self) -> Scaled {
        self.design_size
    }

    pub(crate) fn checksum(&self) -> u32 {
        self.checksum
    }

    pub(crate) fn contains(&self, code: u8) -> bool {
        self.character(code).is_some()
    }

    pub(crate) fn next_larger(&self, code: u8) -> Option<u8> {
        let character = self.character(code)?;
        (character.tag == 2).then_some(character.remainder)
    }

    pub(crate) fn extensible(&self, code: u8) -> Option<ExtensibleRecipe> {
        let character = self.character(code)?;
        if character.tag != 3 {
            return None;
        }
        self.extensible
            .get(usize::from(character.remainder))
            .copied()
    }

    pub(crate) fn metrics(&self, code: u8, size: Scaled) -> Option<GlyphMetrics> {
        let character = self.character(code)?;
        if size == self.design_size {
            return Some(GlyphMetrics {
                width: character.width,
                height: character.height,
                depth: character.depth,
                italic_correction: character.italic,
            });
        }
        Some(GlyphMetrics {
            width: scale_metric(character.width, self.design_size, size),
            height: scale_metric(character.height, self.design_size, size),
            depth: scale_metric(character.depth, self.design_size, size),
            italic_correction: scale_metric(character.italic, self.design_size, size),
        })
    }

    pub(crate) fn kern(
        &self,
        current: u8,
        next: u8,
        size: Scaled,
    ) -> Result<Option<Scaled>, FontError> {
        let Some((128, kern_index)) = self.lookup(current, next)? else {
            return Ok(None);
        };
        let kern = self.kerns[usize::from(kern_index)];
        Ok(Some(if size == self.design_size {
            kern
        } else {
            scale_metric(kern, self.design_size, size)
        }))
    }

    #[cfg(test)]
    pub(crate) fn interword_glue(&self, size: Scaled) -> Glue {
        self.space_glue(size, 1000)
    }

    pub(crate) fn fontdimen(&self, index: u8, size: Scaled) -> Option<Scaled> {
        let value = *self.fontdimens.get(usize::from(index.checked_sub(1)?))?;
        if size == self.design_size {
            Some(value)
        } else {
            Some(scale_metric(value, self.design_size, size))
        }
    }

    #[cfg(test)]
    pub(crate) fn space_glue(&self, size: Scaled, space_factor: i32) -> Glue {
        let factor = i64::from(space_factor.max(1));
        let scale = |value| {
            if size == self.design_size {
                value
            } else {
                scale_metric(value, self.design_size, size)
            }
        };
        let space = scale(self.fontdimens[1]);
        let stretch = scale(self.fontdimens[2]);
        let shrink = scale(self.fontdimens[3]);
        let extra_space = if space_factor >= 2000 && self.fontdimens.len() >= 7 {
            scale(self.fontdimens[6])
        } else {
            Scaled::ZERO
        };
        Glue::new(
            space + extra_space,
            scale_rational(stretch, factor, 1000),
            scale_rational(shrink, 1000, factor),
        )
    }

    pub(crate) fn shape(&self, input: &[u8], size: Scaled) -> Result<Vec<ShapedItem>, FontError> {
        let mut codes = Cow::Borrowed(input);
        for &code in input {
            if !self.contains(code) {
                return Err(FontError::new(format!(
                    "TFM has no metrics for code {code}"
                )));
            }
        }

        let mut shaped = Vec::with_capacity(input.len() + 1);
        let mut index = 0;
        while index < codes.len() {
            while index + 1 < codes.len() {
                let Some(command) = self.lookup(codes[index], codes[index + 1])? else {
                    break;
                };
                if command.0 == 128 {
                    break;
                }
                let codes = codes.to_mut();
                codes[index] = command.1;
                codes.remove(index + 1);
            }

            let code = codes[index];
            let metrics = self
                .metrics(code, size)
                .ok_or_else(|| FontError::new(format!("TFM has no metrics for code {code}")))?;
            shaped.push(ShapedItem::Glyph(ShapedGlyph { code, metrics }));

            if index + 1 < codes.len()
                && let Some((128, kern_index)) = self.lookup(code, codes[index + 1])?
            {
                let kern = self.kerns[usize::from(kern_index)];
                let kern = if size == self.design_size {
                    kern
                } else {
                    scale_metric(kern, self.design_size, size)
                };
                if kern != Scaled::ZERO {
                    shaped.push(ShapedItem::Kern(kern));
                }
            }
            index += 1;
        }
        Ok(shaped)
    }

    fn character(&self, code: u8) -> Option<&CharacterMetric> {
        if code < self.bc || code > self.ec {
            return None;
        }
        self.characters
            .get(usize::from(code - self.bc))
            .and_then(Option::as_ref)
    }

    fn lookup(&self, current: u8, next: u8) -> Result<Option<(u8, u8)>, FontError> {
        let Some(character) = self.character(current) else {
            return Ok(None);
        };
        if character.tag != 1 {
            return Ok(None);
        }
        let mut index = usize::from(character.remainder);
        while let Some(entry) = self.lig_kern.get(index) {
            if entry.next == next {
                return Ok(Some((entry.opcode, entry.operand)));
            }
            if entry.b0 & 0x80 != 0 {
                break;
            }
            index += 1;
        }
        if index >= self.lig_kern.len() {
            return Err(FontError::new("lig/kern program does not terminate"));
        }
        Ok(None)
    }
}

fn scaled_from_absolute_fix(value: i32) -> Result<Scaled, FontError> {
    let result = i128::from(value) * i128::from(crate::boxes::SP_PER_POINT);
    let rounded = round_divide(result, FIX_WORD_DENOMINATOR);
    i64::try_from(rounded)
        .map(Scaled::from_sp)
        .map_err(|_| FontError::new("TFM design size is out of range"))
}

fn scaled_from_relative_fix(value: i32, design_size: Scaled) -> Scaled {
    let numerator = i128::from(value) * i128::from(design_size.raw());
    Scaled::from_sp(round_divide(numerator, FIX_WORD_DENOMINATOR) as i64)
}

fn scale_metric(value: Scaled, design_size: Scaled, requested_size: Scaled) -> Scaled {
    let numerator = i128::from(value.raw()) * i128::from(requested_size.raw());
    Scaled::from_sp(round_divide(numerator, i128::from(design_size.raw())) as i64)
}

#[cfg(test)]
fn scale_rational(value: Scaled, numerator: i64, denominator: i64) -> Scaled {
    let result = i128::from(value.raw()) * i128::from(numerator);
    Scaled::from_sp(round_divide(result, i128::from(denominator)) as i64)
}

fn round_divide(numerator: i128, denominator: i128) -> i128 {
    let negative = numerator < 0;
    let magnitude = numerator.unsigned_abs();
    let denominator = denominator.unsigned_abs();
    let rounded = (magnitude + denominator / 2) / denominator;
    let signed = rounded as i128;
    if negative { -signed } else { signed }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, FontError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| FontError::new("unexpected end of TFM file"))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, FontError> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| FontError::new("TFM input is truncated"))?;
    Ok(u32::from_be_bytes([value[0], value[1], value[2], value[3]]))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, FontError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| FontError::new("unexpected end of TFM file"))?;
    Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn checked_bytes(count: usize, width: usize, name: &str) -> Result<usize, FontError> {
    count
        .checked_mul(width)
        .ok_or_else(|| FontError::new(format!("{name} size overflows")))
}

fn take<'a>(
    bytes: &'a [u8],
    offset: &mut usize,
    length: usize,
    name: &str,
) -> Result<&'a [u8], FontError> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| FontError::new(format!("{name} extends past end of TFM")))?;
    let slice = bytes
        .get(*offset..end)
        .ok_or_else(|| FontError::new(format!("{name} extends past end of TFM")))?;
    *offset = end;
    Ok(slice)
}

fn read_fix_array(
    bytes: &[u8],
    offset: &mut usize,
    count: usize,
    design_size: Scaled,
    name: &str,
) -> Result<Vec<Scaled>, FontError> {
    let length = checked_bytes(count, 4, name)?;
    let slice = take(bytes, offset, length, name)?;
    let mut values = Vec::with_capacity(count);
    for chunk in slice.as_chunks::<4>().0 {
        let fix = i32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        values.push(scaled_from_relative_fix(fix, design_size));
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_tfm() -> Vec<u8> {
        let mut bytes = vec![0_u8; 144];
        put_u16(&mut bytes, 0, 44);
        put_u16(&mut bytes, 2, 18);
        put_u16(&mut bytes, 4, 65);
        put_u16(&mut bytes, 6, 67);
        put_u16(&mut bytes, 8, 4);
        put_u16(&mut bytes, 10, 2);
        put_u16(&mut bytes, 12, 2);
        put_u16(&mut bytes, 14, 1);
        put_u16(&mut bytes, 16, 2);
        put_u16(&mut bytes, 18, 1);
        put_u16(&mut bytes, 20, 0);
        put_u16(&mut bytes, 22, 5);
        put_i32(&mut bytes, 28, 10 << 20);

        put_i32(&mut bytes, 96, 0x0111_0100);
        put_i32(&mut bytes, 100, 0x0211_0000);
        put_i32(&mut bytes, 104, 0x0311_0000);
        for (offset, fix) in [
            (108, 0),
            (112, 0x0008_0000),
            (116, 0x0009_999a),
            (120, 0x000b_3333),
            (124, 0),
            (128, 0x000b_3333),
            (132, 0),
            (136, 0x0001_999a),
            (140, 0),
        ] {
            put_i32(&mut bytes, offset, fix);
        }
        bytes.extend_from_slice(&[0x00, 66, 0x00, 66]);
        bytes.extend_from_slice(&[0x80, 67, 0x80, 0]);
        put_fix(&mut bytes, -0.1);
        for fix in [0.0, 0.333_334, 0.166_667, 0.111_112, 0.43] {
            put_fix(&mut bytes, fix);
        }
        assert_eq!(bytes.len(), 176);
        bytes
    }

    fn extensible_tfm() -> Vec<u8> {
        let mut bytes = synthetic_tfm();
        put_u16(&mut bytes, 0, 45);
        put_u16(&mut bytes, 20, 1);
        let first = u32::from_be_bytes(bytes[96..100].try_into().unwrap());
        put_i32(&mut bytes, 96, ((first & !0x03ff) | (2 << 8) | 66) as i32);
        let second = u32::from_be_bytes(bytes[100..104].try_into().unwrap());
        put_i32(&mut bytes, 100, ((second & !0x03ff) | (3 << 8)) as i32);
        let mut expanded = bytes[..156].to_vec();
        expanded.extend_from_slice(&[65, 66, 67, 65]);
        expanded.extend_from_slice(&bytes[156..]);
        expanded
    }

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
    }

    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn put_fix(bytes: &mut Vec<u8>, value: f32) {
        let fix = (value * FIX_WORD_DENOMINATOR as f32).round() as i32;
        bytes.extend_from_slice(&fix.to_be_bytes());
    }

    #[test]
    fn parses_design_size_metrics_glue_ligatures_and_kerning() {
        let font = TfmFont::parse(&synthetic_tfm()).unwrap();
        let size = font.design_size();

        assert_eq!(size, Scaled::whole_points(10));
        let a = font.metrics(b'A', size).unwrap();
        assert_eq!(a.width, Scaled::whole_points(5));
        assert_eq!(a.height, Scaled::whole_points(7));
        assert_eq!(a.depth, Scaled::whole_points(1));
        assert_eq!(font.fontdimen(1, size), Some(Scaled::ZERO));
        assert_eq!(font.fontdimen(0, size), None);
        let scaled_dimension = font.fontdimen(2, Scaled::whole_points(20)).unwrap();
        assert!((scaled_dimension.raw() - 2 * font.fontdimen(2, size).unwrap().raw()).abs() <= 1);
        let expected_glue = Scaled::from_sp(Scaled::whole_points(10).raw() / 3);
        assert!((font.interword_glue(size).width.raw() - expected_glue.raw()).abs() <= 2);

        let ligature = font.shape(b"AB", size).unwrap();
        assert_eq!(ligature.len(), 1);
        assert!(matches!(
            ligature[0],
            ShapedItem::Glyph(ShapedGlyph { code: 66, metrics })
                if metrics.width == Scaled::whole_points(6)
        ));

        let kerned = font.shape(b"AC", size).unwrap();
        assert_eq!(kerned.len(), 3);
        assert!(matches!(kerned[1], ShapedItem::Kern(kern) if kern < Scaled::ZERO));
    }

    #[test]
    fn rejects_invalid_metric_and_kern_indices() {
        let mut invalid_metric = synthetic_tfm();
        put_i32(&mut invalid_metric, 96, 0xff11_0100_u32 as i32);
        assert!(
            TfmFont::parse(&invalid_metric)
                .unwrap_err()
                .to_string()
                .contains("metric index")
        );

        let mut invalid_kern = synthetic_tfm();
        let kern_instruction = 96 + 12 + 16 + 8 + 8 + 4 + 4;
        invalid_kern[kern_instruction + 3] = 99;
        assert!(
            TfmFont::parse(&invalid_kern)
                .unwrap_err()
                .to_string()
                .contains("kern index")
        );
    }

    #[test]
    fn parses_next_larger_chains_and_extensible_recipes() {
        let font = TfmFont::parse(&extensible_tfm()).unwrap();

        assert_eq!(font.next_larger(65), Some(66));
        assert_eq!(font.next_larger(66), None);
        assert_eq!(
            font.extensible(66),
            Some(ExtensibleRecipe {
                top: Some(65),
                middle: Some(66),
                bottom: Some(67),
                repeat: Some(65),
            })
        );
    }

    #[test]
    fn rejects_invalid_growth_and_extensible_indices() {
        let mut invalid_next = extensible_tfm();
        let first = u32::from_be_bytes(invalid_next[96..100].try_into().unwrap());
        put_i32(&mut invalid_next, 96, ((first & !0xff) | 200) as i32);
        assert!(
            TfmFont::parse(&invalid_next)
                .unwrap_err()
                .to_string()
                .contains("next-larger")
        );

        let mut invalid_recipe = extensible_tfm();
        invalid_recipe[156] = 10;
        assert!(
            TfmFont::parse(&invalid_recipe)
                .unwrap_err()
                .to_string()
                .contains("extensible glyph index")
        );

        let mut invalid_recipe_index = extensible_tfm();
        let second = u32::from_be_bytes(invalid_recipe_index[100..104].try_into().unwrap());
        put_i32(
            &mut invalid_recipe_index,
            100,
            ((second & !0xff) | 1) as i32,
        );
        assert!(
            TfmFont::parse(&invalid_recipe_index)
                .unwrap_err()
                .to_string()
                .contains("extensible recipe index")
        );

        let mut cycle = extensible_tfm();
        let second = u32::from_be_bytes(cycle[100..104].try_into().unwrap());
        put_i32(&mut cycle, 100, ((second & !0x03ff) | (2 << 8) | 65) as i32);
        assert!(
            TfmFont::parse(&cycle)
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
    }

    #[test]
    fn rejects_truncated_tfm() {
        let error = TfmFont::parse(&[0; 20]).unwrap_err();
        assert!(error.to_string().contains("shorter than the TFM header"));
    }

    #[test]
    fn rounds_signed_fixed_point_values_symmetrically() {
        assert_eq!(round_divide(3, 2), 2);
        assert_eq!(round_divide(-3, 2), -2);
    }
}
