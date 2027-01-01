//! Font discovery, TFM metrics, Type 1 programs, and glyph shaping.
//!
//! The current backend loads a TFM metrics file and a matching PFB Type 1 font.
//! Font files are located in-process by the workspace `rutex-fontdb` crate.
//! Layout and XDV output use opaque font identifiers so later OpenType loaders
//! can be added without changing paragraph breaking.

mod tfm;
mod type1;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use rutex_fontdb::FontSearcher;

use crate::boxes::{Glue, Scaled};

use self::tfm::TfmFont;
use self::type1::Type1Font;

/// Options controlling how TFM and PFB files are located.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOptions {
    /// Directories searched before `RUTEX_FONT_PATH` and TeX search paths.
    pub font_dirs: Vec<PathBuf>,
    /// Whether to search installed TeX trees using the built-in locator.
    pub use_texmf: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            font_dirs: Vec::new(),
            use_texmf: true,
        }
    }
}

/// An error raised while locating, parsing, or shaping a font.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FontError {
    message: String,
}

impl FontError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Opaque identifier of a loaded font face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontId(u32);

impl FontId {
    pub(crate) const fn new(index: usize) -> Self {
        Self(index as u32)
    }

    pub(crate) const fn from_index(index: u32) -> Self {
        Self(index)
    }

    /// Returns the zero-based catalog index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dimensions of one glyph at its requested size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlyphMetrics {
    /// Horizontal advance width.
    pub width: Scaled,
    /// Extent above the baseline.
    pub height: Scaled,
    /// Extent below the baseline.
    pub depth: Scaled,
    /// Extra spacing recommended after slanted glyphs.
    pub italic_correction: Scaled,
}

/// A shaped glyph encoded in its font's character set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    /// Font encoding code emitted to the XDV glyph stream.
    pub code: u8,
    /// Metrics at the requested size.
    pub metrics: GlyphMetrics,
}

/// One item produced by shaping a text run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapedItem {
    /// A ligature or ordinary glyph selected by the font.
    Glyph(ShapedGlyph),
    /// Rigid horizontal adjustment between neighboring glyphs.
    Kern(Scaled),
}

/// Extensible glyph recipe from a TFM extensible table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensibleRecipe {
    /// Glyph placed at the top of the assembled delimiter.
    pub top: Option<u8>,
    /// Middle glyph, when the recipe defines one.
    pub middle: Option<u8>,
    /// Glyph placed at the bottom.
    pub bottom: Option<u8>,
    /// Repeatable extension glyph.
    pub repeat: Option<u8>,
}

/// A parsed TFM/PFB pair available to layout and XDV output.
#[derive(Debug, Clone)]
pub struct FontFace {
    pub(crate) id: FontId,
    pub(crate) logical_name: String,
    pub(crate) tfm_path: PathBuf,
    pub(crate) type1_path: PathBuf,
    pub(crate) tfm: TfmFont,
    pub(crate) type1: Type1Font,
    pub(crate) fontdimen_overrides: Arc<RwLock<HashMap<(i64, u8), Scaled>>>,
}

impl FontFace {
    /// Returns this face's catalog identifier.
    pub fn id(&self) -> FontId {
        self.id
    }

    /// Returns the logical TFM and PFB name, such as cmr10.
    pub fn logical_name(&self) -> &str {
        &self.logical_name
    }

    /// Returns the TFM file selected for this face.
    pub fn tfm_path(&self) -> &std::path::Path {
        &self.tfm_path
    }

    /// Returns the Type 1 PFB file selected for this face.
    pub fn type1_path(&self) -> &std::path::Path {
        &self.type1_path
    }

    /// Returns the PostScript name stored in the PFB program.
    pub fn postscript_name(&self) -> &str {
        self.type1.font_name()
    }

    /// Returns the design size recorded in the TFM file.
    pub fn design_size(&self) -> Scaled {
        self.tfm.design_size()
    }

    /// Returns the 32-bit checksum recorded in the TFM header.
    pub fn checksum(&self) -> u32 {
        self.tfm.checksum()
    }

    /// Returns scaled glyph metrics when both TFM and Type 1 contain `code`.
    pub fn metrics(&self, code: u8, size: Scaled) -> Option<GlyphMetrics> {
        self.supports_code(code)
            .then(|| self.tfm.metrics(code, size))
            .flatten()
    }

    /// Returns the next larger glyph code from a TFM `NEXTLARGER` chain.
    pub fn next_larger(&self, code: u8) -> Option<u8> {
        self.tfm.next_larger(code)
    }

    /// Returns the extensible recipe attached to `code`, if present.
    pub fn extensible_recipe(&self, code: u8) -> Option<ExtensibleRecipe> {
        self.tfm.extensible(code)
    }

    /// Returns one-based TFM `fontdimen` metadata scaled to `size`.
    pub fn fontdimen(&self, index: u8, size: Scaled) -> Option<Scaled> {
        if let Some(value) = self
            .fontdimen_overrides
            .read()
            .expect("fontdimen override lock is not poisoned")
            .get(&(size.raw(), index))
            .copied()
        {
            return Some(value);
        }
        self.tfm.fontdimen(index, size)
    }

    /// Overrides one fontdimen value for this face at a requested size.
    pub fn set_fontdimen(&self, index: u8, size: Scaled, value: Scaled) {
        self.fontdimen_overrides
            .write()
            .expect("fontdimen override lock is not poisoned")
            .insert((size.raw(), index), value);
    }

    /// Returns the TFM kerning value between two character codes at `size`.
    ///
    /// Ligature instructions are ignored; this is used for the TeX skewchar
    /// lookahead pair without requiring the skew character to have an outline.
    pub fn kern_between(&self, current: u8, next: u8, size: Scaled) -> Option<Scaled> {
        self.tfm.kern(current, next, size).ok().flatten()
    }

    /// Reports whether the TFM metrics and Type 1 encoding contain a code.
    pub fn supports_code(&self, code: u8) -> bool {
        self.tfm.contains(code) && self.type1.has_glyph(code)
    }

    /// Shapes font codes into glyphs and kerns at the requested size.
    ///
    /// Apply TeX ligature and kern instructions until the run is stable. The
    /// returned glyph codes use the Type 1 font encoding; an unsupported code
    /// or TFM command returns an error.
    pub fn shape(&self, codes: &[u8], size: Scaled) -> Result<Vec<ShapedItem>, FontError> {
        let shaped = self.tfm.shape(codes, size)?;
        for item in &shaped {
            if let ShapedItem::Glyph(glyph) = item
                && !self.type1.has_glyph(glyph.code)
            {
                return Err(FontError::new(format!(
                    "font {} has no Type 1 glyph for code {}",
                    self.logical_name, glyph.code
                )));
            }
        }
        Ok(shaped)
    }

    /// Returns interword glue at the requested size from TFM fontdimens 2-4.
    pub fn interword_glue(&self, size: Scaled) -> Glue {
        self.space_glue(size, 1000)
    }

    /// Returns interword glue adjusted for a TeX space factor.
    pub fn space_glue(&self, size: Scaled, space_factor: i32) -> Glue {
        let factor = i64::from(space_factor.max(1));
        let space = self.fontdimen(2, size).unwrap_or(Scaled::ZERO);
        let stretch = self.fontdimen(3, size).unwrap_or(Scaled::ZERO);
        let shrink = self.fontdimen(4, size).unwrap_or(Scaled::ZERO);
        let extra = if space_factor >= 2000 {
            self.fontdimen(7, size).unwrap_or(Scaled::ZERO)
        } else {
            Scaled::ZERO
        };
        Glue::new(
            space + extra,
            scale_rational(stretch, factor, 1000),
            scale_rational(shrink, 1000, factor),
        )
    }
}

/// Loaded font faces and the resolver used to add more faces lazily.
#[derive(Debug, Clone)]
pub struct FontCatalog {
    searcher: FontSearcher,
    faces: Vec<Arc<FontFace>>,
    by_name: HashMap<String, FontId>,
    skew_chars: HashMap<String, Option<u8>>,
    default_skew_char: Option<u8>,
    hyphen_chars: HashMap<String, Option<u8>>,
    default_hyphen_char: Option<u8>,
}

impl FontCatalog {
    /// Creates an empty catalog using the supplied lookup options.
    pub fn new(options: RenderOptions) -> Self {
        Self {
            searcher: FontSearcher::new(options.font_dirs, options.use_texmf),
            faces: Vec::new(),
            by_name: HashMap::new(),
            skew_chars: HashMap::new(),
            default_skew_char: Some(0),
            hyphen_chars: HashMap::new(),
            default_hyphen_char: Some(b'-'),
        }
    }

    /// Loads a logical font name, or returns the already loaded face.
    pub fn load(&mut self, logical_name: &str) -> Result<(FontId, Arc<FontFace>), FontError> {
        validate_logical_name(logical_name)?;
        if let Some(id) = self.by_name.get(logical_name).copied() {
            return Ok((id, Arc::clone(&self.faces[id.index()])));
        }

        let tfm_path = self
            .searcher
            .locate_font(logical_name, "tfm")
            .ok_or_else(|| missing_font(&self.searcher, &format!("{logical_name}.tfm")))?;
        let pfb_path = self
            .searcher
            .locate_font(logical_name, "pfb")
            .ok_or_else(|| missing_font(&self.searcher, &format!("{logical_name}.pfb")))?;
        let tfm_bytes = fs::read(&tfm_path).map_err(|error| {
            FontError::new(format!("cannot read {}: {error}", tfm_path.display()))
        })?;
        let pfb_bytes = fs::read(&pfb_path).map_err(|error| {
            FontError::new(format!("cannot read {}: {error}", pfb_path.display()))
        })?;
        let tfm = TfmFont::parse(&tfm_bytes).map_err(|error| {
            FontError::new(format!("invalid TFM {}: {error}", tfm_path.display()))
        })?;
        let type1 = Type1Font::parse(&pfb_bytes).map_err(|error| {
            FontError::new(format!("invalid PFB {}: {error}", pfb_path.display()))
        })?;
        let id = FontId::new(self.faces.len());
        let face = Arc::new(FontFace {
            id,
            logical_name: logical_name.to_owned(),
            tfm_path,
            type1_path: pfb_path,
            tfm,
            type1,
            fontdimen_overrides: Arc::new(RwLock::new(HashMap::new())),
        });
        self.faces.push(Arc::clone(&face));
        self.by_name.insert(logical_name.to_owned(), id);
        Ok((id, face))
    }

    /// Returns a loaded face by identifier.
    pub fn face(&self, id: FontId) -> Option<&FontFace> {
        self.faces.get(id.index()).map(Arc::as_ref)
    }

    /// Iterates over loaded faces in identifier order.
    pub fn faces(&self) -> impl Iterator<Item = (FontId, &FontFace)> {
        self.faces
            .iter()
            .enumerate()
            .map(|(index, face)| (FontId::new(index), face.as_ref()))
    }

    /// Returns the number of loaded faces.
    pub fn len(&self) -> usize {
        self.faces.len()
    }

    /// Reports whether no fonts have been loaded yet.
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// Returns the skew character code for a logical font name.
    ///
    /// Unassigned fonts use TeX's initial value `0`; an explicit `-1` disables
    /// skew correction and is represented by `None`.
    pub fn skew_char(&self, logical_name: &str) -> Option<u8> {
        match self.skew_chars.get(logical_name) {
            None => self.default_skew_char,
            Some(value) => *value,
        }
    }

    /// Assigns a skew character code for a logical font; `None` disables skew.
    pub fn set_skew_char(&mut self, logical_name: &str, value: Option<u8>) {
        self.skew_chars.insert(logical_name.to_owned(), value);
    }

    /// Sets the default skew character for fonts without an override.
    pub fn set_default_skew_char(&mut self, value: Option<u8>) {
        self.default_skew_char = value;
    }

    /// Returns the hyphenation character for a logical font.
    pub fn hyphen_char(&self, logical_name: &str) -> Option<u8> {
        match self.hyphen_chars.get(logical_name) {
            None => self.default_hyphen_char,
            Some(value) => *value,
        }
    }

    /// Sets the default hyphenation character for fonts without an override.
    pub fn set_default_hyphen_char(&mut self, value: Option<u8>) {
        self.default_hyphen_char = value;
    }

    /// Assigns a hyphenation character for a logical font; `None` disables it.
    pub fn set_hyphen_char(&mut self, logical_name: &str, value: Option<u8>) {
        self.hyphen_chars.insert(logical_name.to_owned(), value);
    }
}

fn scale_rational(value: Scaled, numerator: i64, denominator: i64) -> Scaled {
    let numerator = i128::from(value.raw()) * i128::from(numerator);
    let denominator = i128::from(denominator);
    let negative = numerator < 0;
    let rounded =
        (numerator.unsigned_abs() + denominator.unsigned_abs() / 2) / denominator.unsigned_abs();
    Scaled::from_sp(if negative {
        -(rounded as i64)
    } else {
        rounded as i64
    })
}

fn validate_logical_name(name: &str) -> Result<(), FontError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(FontError::new(format!(
            "invalid font name '{name}': only letters, digits, '.', '_', and '-' are allowed"
        )));
    }
    Ok(())
}

fn missing_font(searcher: &FontSearcher, filename: &str) -> FontError {
    let searched = searcher.searched_locations();
    let locations = if searched.is_empty() {
        "no font directories or TeX search paths were configured".to_owned()
    } else {
        format!("searched {}", searched.join(", "))
    };
    FontError::new(format!(
        "cannot find {filename}; {locations}. Pass --font-dir, set RUTEX_FONT_PATH, or install TeX Live"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boxes::SP_PER_POINT;

    #[test]
    fn rejects_paths_and_shell_metacharacters_in_font_names() {
        for name in ["../cmr10", "dir/cmr10", "cmr10;echo", ""] {
            assert!(validate_logical_name(name).is_err(), "{name}");
        }
        assert!(validate_logical_name("cmr10").is_ok());
        assert!(validate_logical_name("cmr10-bold_v2.0").is_ok());
    }

    fn cmr10() -> FontFace {
        let mut catalog = FontCatalog::new(RenderOptions::default());
        let (_, face) = catalog.load("cmr10").unwrap();
        (*face).clone()
    }

    #[test]
    fn applied_tfm_ligatures_and_kerning_to_text_runs() {
        let face = cmr10();
        let size = face.design_size();

        let office: Vec<u8> = face
            .shape(b"office", size)
            .unwrap()
            .into_iter()
            .filter_map(|item| match item {
                ShapedItem::Glyph(glyph) => Some(glyph.code),
                ShapedItem::Kern(_) => None,
            })
            .collect();
        assert_eq!(office, [111, 14, 99, 101]);

        let flow: Vec<u8> = face
            .shape(b"flow", size)
            .unwrap()
            .into_iter()
            .filter_map(|item| match item {
                ShapedItem::Glyph(glyph) => Some(glyph.code),
                ShapedItem::Kern(_) => None,
            })
            .collect();
        assert_eq!(flow, [13, 111, 119]);

        let wave = face.shape(b"WA", size).unwrap();
        assert_eq!(wave.len(), 3);
        assert!(matches!(wave[1], ShapedItem::Kern(kern) if kern < Scaled::ZERO));
    }

    #[test]
    fn scales_tfm_metrics_and_fontdimens_to_requested_size() {
        let face = cmr10();
        let ten = face.design_size();
        let eleven = Scaled::whole_points(11);
        let a_ten = face.tfm.metrics(b'a', ten).unwrap();
        let a_eleven = face.tfm.metrics(b'a', eleven).unwrap();

        assert!((a_ten.width.raw() - Scaled::whole_points(5).raw()).abs() <= 1);
        let expected_eleven = Scaled::from_sp(Scaled::whole_points(11).raw() / 2);
        assert!((a_eleven.width.raw() - expected_eleven.raw()).abs() <= 2);
        let glue = face.interword_glue(ten);
        let expected_space = Scaled::from_sp((SP_PER_POINT * 10) / 3);
        assert!((glue.width.raw() - expected_space.raw()).abs() <= 2);
        assert!(glue.stretch > Scaled::ZERO);
        assert!(glue.shrink > Scaled::ZERO);
    }

    #[test]
    fn adjusts_space_glue_for_tex_space_factors() {
        let face = cmr10();
        let size = face.design_size();
        let normal = face.space_glue(size, 1000);
        let sentence_end = face.space_glue(size, 3000);
        let comma = face.space_glue(size, 1250);

        assert!(sentence_end.width > normal.width);
        assert!((sentence_end.stretch.raw() - normal.stretch.raw() * 3).abs() <= 3);
        assert!((sentence_end.shrink.raw() - normal.shrink.raw() / 3).abs() <= 2);
        assert_eq!(comma.width, normal.width);
        assert!((comma.stretch.raw() - normal.stretch.raw() * 5 / 4).abs() <= 2);
        assert!((comma.shrink.raw() - normal.shrink.raw() * 4 / 5).abs() <= 2);
    }
}
