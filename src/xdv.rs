//! Adapter from laid-out boxes to the independent `rutex-xdv` writer.

use std::mem;

use rustc_hash::FxHashMap;

use crate::boxes::{HBox, HItem, LeaderKind, Scaled, VBox, VItem};
use crate::fonts::{FontCatalog, FontId};
use crate::layout::{Document, MARGIN, Page};
use rutex_xdv::{Item, Rule, Special, TextRun};

pub use rutex_xdv::Error;

/// Serializes a typeset document as XDV bytes.
pub fn write_xdv(document: &Document) -> Result<Vec<u8>, Error> {
    let mut fonts = FontTable::new(&document.fonts);
    let mut pages = Vec::with_capacity(document.pages.len());
    for page in &document.pages {
        pages.push(xdv_page(page, &mut fonts)?);
    }
    rutex_xdv::write_xdv_with_magnification(
        &rutex_xdv::Document {
            pages,
            fonts: fonts.fonts,
        },
        document.mag,
    )
}

struct FontTable<'a> {
    catalog: &'a FontCatalog,
    ids: FxHashMap<(FontId, i64), usize>,
    fonts: Vec<rutex_xdv::Font>,
}

impl<'a> FontTable<'a> {
    fn new(catalog: &'a FontCatalog) -> Self {
        Self {
            catalog,
            ids: FxHashMap::default(),
            fonts: Vec::new(),
        }
    }

    fn index(&mut self, font: FontId, size: Scaled) -> Result<usize, Error> {
        let key = (font, size.raw());
        if let Some(index) = self.ids.get(&key) {
            return Ok(*index);
        }
        let face = self
            .catalog
            .face(font)
            .expect("laid-out glyphs reference a loaded font face");
        let index = self.fonts.len();
        self.fonts.push(rutex_xdv::Font {
            name: face.logical_name().to_owned(),
            checksum: face.checksum(),
            design_size: dimension(face.design_size())?,
            scaled_size: dimension(size)?,
        });
        self.ids.insert(key, index);
        Ok(index)
    }
}

fn xdv_page(page: &Page, fonts: &mut FontTable<'_>) -> Result<rutex_xdv::Page, Error> {
    let mut items = Vec::new();
    let left = MARGIN + page.hoffset;
    let top = page.height - MARGIN - page.voffset;
    let _ = collect_vbox_items(
        &mut items,
        fonts,
        &page.content.items,
        left,
        top,
        page.height,
    )?;
    if let Some(folio) = &page.folio {
        let centered = left + Scaled::from_sp((page.content.width - folio.width).raw() / 2);
        collect_hbox(
            &mut items,
            fonts,
            folio,
            centered,
            page.folio_baseline - page.voffset,
            page.height,
        )?;
    }
    Ok(rutex_xdv::Page {
        width: dimension(page.width)?,
        height: dimension(page.height)?,
        items,
    })
}

struct PendingRun {
    text: Vec<u8>,
    start_x: Scaled,
    font: Option<FontId>,
    size: Scaled,
    shift: Scaled,
    advance: Scaled,
}

impl PendingRun {
    fn new() -> Self {
        Self {
            text: Vec::new(),
            start_x: Scaled::ZERO,
            font: None,
            size: Scaled::ZERO,
            shift: Scaled::ZERO,
            advance: Scaled::ZERO,
        }
    }

    fn flush(
        &mut self,
        items: &mut Vec<Item>,
        fonts: &mut FontTable<'_>,
        baseline: Scaled,
        page_height: Scaled,
    ) -> Result<(), Error> {
        if self.text.is_empty() {
            return Ok(());
        }
        let font = fonts.index(self.font.expect("pending text has a font"), self.size)?;
        let y = page_height - (baseline + self.shift);
        items.push(Item::Text(TextRun {
            x: dimension(self.start_x)?,
            y: dimension(y)?,
            font,
            text: mem::take(&mut self.text),
            advance: dimension(self.advance)?,
        }));
        self.advance = Scaled::ZERO;
        Ok(())
    }
}

fn collect_hbox(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    boxed: &HBox,
    start_x: Scaled,
    baseline: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    let mut x = start_x;
    let mut run = PendingRun::new();
    for item in &boxed.items {
        match item {
            HItem::Glyph(glyph) => {
                if !run.text.is_empty()
                    && (run.font != Some(glyph.font)
                        || run.size != glyph.size
                        || run.shift != glyph.shift)
                {
                    run.flush(items, fonts, baseline, page_height)?;
                }
                if run.text.is_empty() {
                    run.start_x = x;
                    run.font = Some(glyph.font);
                    run.size = glyph.size;
                    run.shift = glyph.shift;
                    run.advance = Scaled::ZERO;
                }
                run.text.push(glyph.code);
                x += glyph.width;
                run.advance += glyph.width;
            }
            HItem::Glue(glue) => {
                run.flush(items, fonts, baseline, page_height)?;
                x += glue.width;
            }
            HItem::OrderedGlue(glue) => {
                run.flush(items, fonts, baseline, page_height)?;
                x += glue.width;
            }
            HItem::Kern(width) => {
                run.flush(items, fonts, baseline, page_height)?;
                x += *width;
            }
            HItem::Rule {
                width,
                height,
                depth,
            } => {
                run.flush(items, fonts, baseline, page_height)?;
                let total_height = *height + *depth;
                if width.raw() > 0 && total_height.raw() > 0 {
                    items.push(Item::Rule(Rule {
                        x: dimension(x)?,
                        y: dimension(page_height - (baseline + *height))?,
                        width: dimension(*width)?,
                        height: dimension(total_height)?,
                    }));
                }
                x += *width;
            }
            HItem::Box {
                boxed,
                x_offset,
                shift,
                advance,
            } => {
                run.flush(items, fonts, baseline, page_height)?;
                collect_hbox(
                    items,
                    fonts,
                    boxed,
                    x + *x_offset,
                    baseline + *shift,
                    page_height,
                )?;
                x += *advance;
            }
            HItem::VBox {
                boxed,
                x_offset,
                shift,
                advance,
            } => {
                run.flush(items, fonts, baseline, page_height)?;
                collect_vbox_top(
                    items,
                    fonts,
                    boxed,
                    x + *x_offset,
                    baseline + *shift + boxed.height,
                    page_height,
                )?;
                x += *advance;
            }
            HItem::Leader { glue, kind, boxed } => {
                run.flush(items, fonts, baseline, page_height)?;
                collect_hleader(items, fonts, boxed, *glue, *kind, x, baseline, page_height)?;
                x += glue.width;
            }
            HItem::Adjustment(_) => {}
            HItem::Penalty(_) => {}
            HItem::Whatsit(whatsit) => {
                if let crate::boxes::Whatsit::Special(bytes) = whatsit.as_ref() {
                    run.flush(items, fonts, baseline, page_height)?;
                    items.push(Item::Special(Special {
                        x: dimension(x)?,
                        y: dimension(page_height - baseline)?,
                        bytes: bytes.clone(),
                    }));
                }
            }
            HItem::Discretionary(_) => {
                debug_assert!(false, "line breaking must materialize discretionary nodes");
            }
        }
    }
    run.flush(items, fonts, baseline, page_height)
}

fn collect_vbox_top(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    boxed: &VBox,
    x: Scaled,
    top: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    let _ = collect_vbox_items(items, fonts, &boxed.items, x, top, page_height)?;
    Ok(())
}

fn collect_vbox_items(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    source: &[VItem],
    x: Scaled,
    mut top: Scaled,
    page_height: Scaled,
) -> Result<Scaled, Error> {
    for item in source {
        match item {
            VItem::Glue(glue) => top = top - glue.width,
            VItem::OrderedGlue(glue) => top = top - glue.width,
            VItem::Kern(width) => top = top - *width,
            VItem::HBox(line) => {
                let baseline = top - line.height;
                collect_hbox(items, fonts, line, x, baseline, page_height)?;
                top = baseline - line.depth;
            }
            VItem::VBox(inner) => {
                collect_vbox_top(items, fonts, inner, x, top, page_height)?;
                top = top - inner.height - inner.depth;
            }
            VItem::Rule {
                width,
                height,
                depth,
            } => {
                draw_rule(items, x, top, *width, *height, *depth, page_height)?;
                top = top - *height - *depth;
            }
            VItem::Positioned {
                boxed,
                x_offset,
                shift,
            } => match boxed.as_ref() {
                VItem::HBox(line) => {
                    let baseline = top - line.height + *shift;
                    collect_hbox(items, fonts, line, x + *x_offset, baseline, page_height)?;
                    top = top - line.height - line.depth;
                }
                VItem::VBox(inner) => {
                    collect_vbox_top(
                        items,
                        fonts,
                        inner,
                        x + *x_offset,
                        top + *shift,
                        page_height,
                    )?;
                    top = top - inner.height - inner.depth;
                }
                VItem::Rule {
                    width,
                    height,
                    depth,
                } => {
                    draw_rule(
                        items,
                        x + *x_offset,
                        top + *shift,
                        *width,
                        *height,
                        *depth,
                        page_height,
                    )?;
                    top = top - *height - *depth;
                }
                _ => {
                    let new_top = collect_vbox_items(
                        items,
                        fonts,
                        std::slice::from_ref(boxed.as_ref()),
                        x + *x_offset,
                        top + *shift,
                        page_height,
                    )?;
                    top = new_top - *shift;
                }
            },
            VItem::Leader { glue, kind, boxed } => {
                collect_vleader(items, fonts, boxed, *glue, *kind, x, top, page_height)?;
                top = top - glue.width;
            }
            VItem::Penalty(_) | VItem::Mark { .. } => {}
            VItem::Whatsit(whatsit) => {
                if let crate::boxes::Whatsit::Special(bytes) = whatsit.as_ref() {
                    items.push(Item::Special(Special {
                        x: dimension(x)?,
                        y: dimension(page_height - top)?,
                        bytes: bytes.clone(),
                    }));
                }
            }
        }
    }
    Ok(top)
}

fn draw_rule(
    items: &mut Vec<Item>,
    x: Scaled,
    top: Scaled,
    width: Scaled,
    height: Scaled,
    depth: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    let total_height = height + depth;
    if width.raw() > 0 && total_height.raw() > 0 {
        items.push(Item::Rule(Rule {
            x: dimension(x)?,
            y: dimension(page_height - top)?,
            width: dimension(width)?,
            height: dimension(total_height)?,
        }));
    }
    Ok(())
}

fn draw_hpattern(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    pattern: &HItem,
    x: Scaled,
    baseline: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    match pattern {
        HItem::Rule {
            width,
            height,
            depth,
        } => {
            let total_height = *height + *depth;
            if width.raw() > 0 && total_height.raw() > 0 {
                items.push(Item::Rule(Rule {
                    x: dimension(x)?,
                    y: dimension(page_height - (baseline + *height))?,
                    width: dimension(*width)?,
                    height: dimension(total_height)?,
                }));
            }
        }
        HItem::Box {
            boxed,
            x_offset,
            shift,
            ..
        } => collect_hbox(
            items,
            fonts,
            boxed,
            x + *x_offset,
            baseline + *shift,
            page_height,
        )?,
        HItem::VBox {
            boxed,
            x_offset,
            shift,
            ..
        } => collect_vbox_top(
            items,
            fonts,
            boxed,
            x + *x_offset,
            baseline + *shift + boxed.height,
            page_height,
        )?,
        _ => {}
    }
    Ok(())
}

fn leader_starts(total: Scaled, pattern: Scaled, kind: LeaderKind) -> Vec<Scaled> {
    if total <= Scaled::ZERO || pattern <= Scaled::ZERO {
        return Vec::new();
    }
    let count = total.raw() / pattern.raw();
    if count <= 0 {
        return Vec::new();
    }
    let excess = total.raw() - count * pattern.raw();
    match kind {
        LeaderKind::Leaders => (0..count)
            .map(|index| Scaled::from_sp(index * pattern.raw()))
            .collect(),
        LeaderKind::Cleaders => {
            let pad = excess / 2;
            (0..count)
                .map(|index| Scaled::from_sp(pad + index * pattern.raw()))
                .collect()
        }
        LeaderKind::Xleaders => {
            let gap = excess / (count + 1);
            (0..count)
                .map(|index| Scaled::from_sp(gap + index * (pattern.raw() + gap)))
                .collect()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_hleader(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    pattern: &HItem,
    glue: crate::boxes::OrderedGlue,
    kind: LeaderKind,
    x: Scaled,
    baseline: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    let pattern_width = pattern.width();
    if let HItem::Rule {
        width,
        height,
        depth,
    } = pattern
        && width.raw() == 0
    {
        return draw_rule(
            items,
            x,
            baseline + *height,
            glue.width,
            *height,
            *depth,
            page_height,
        );
    }
    for offset in leader_starts(glue.width, pattern_width, kind) {
        draw_hpattern(items, fonts, pattern, x + offset, baseline, page_height)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_vleader(
    items: &mut Vec<Item>,
    fonts: &mut FontTable<'_>,
    pattern: &VItem,
    glue: crate::boxes::OrderedGlue,
    kind: LeaderKind,
    x: Scaled,
    top: Scaled,
    page_height: Scaled,
) -> Result<(), Error> {
    let pattern_height = match pattern {
        VItem::HBox(line) => line.height + line.depth,
        VItem::VBox(inner) => inner.height + inner.depth,
        VItem::Rule { height, depth, .. } => *height + *depth,
        VItem::Kern(width) => *width,
        _ => Scaled::ZERO,
    };
    for offset in leader_starts(glue.width, pattern_height, kind) {
        let start = top - offset;
        match pattern {
            VItem::HBox(line) => {
                collect_hbox(items, fonts, line, x, start - line.height, page_height)?;
            }
            VItem::VBox(inner) => {
                collect_vbox_top(items, fonts, inner, x, start, page_height)?;
            }
            VItem::Rule {
                width,
                height,
                depth,
            } => draw_rule(items, x, start, *width, *height, *depth, page_height)?,
            VItem::Kern(width) => {
                let _ = width;
            }
            _ => {}
        }
    }
    Ok(())
}

fn dimension(value: Scaled) -> Result<i32, Error> {
    i32::try_from(value.raw()).map_err(|_| Error::DimensionOutOfRange(value.raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typeset;

    const TEXT_PRELUDE: &str = concat!(
        include_str!("../tests/fixtures/plain-test-format.tex"),
        "\\tenrm "
    );
    const MATH_PRELUDE: &str = concat!(
        include_str!("../tests/fixtures/plain-test-format.tex"),
        "\\tenrm "
    );

    #[test]
    fn writes_xdv_with_font_definitions_and_page_sizes() {
        let document = typeset(
            &format!("{TEXT_PRELUDE}\\bf Bold\\rm office WA"),
            &Default::default(),
        )
        .unwrap();
        let xdv = write_xdv(&document).unwrap();

        assert_eq!(&xdv[..2], &[247, 7]);
        assert!(xdv.windows(5).any(|bytes| bytes == b"cmr10"));
        assert!(xdv.windows(6).any(|bytes| bytes == b"cmbx10"));
        assert!(!xdv.windows(9).any(|bytes| bytes == b"Helvetica"));
        assert!(xdv.windows(8).any(|bytes| bytes == b"39158276"));
        assert!(xdv.windows(8).any(|bytes| bytes == b"55380990"));
    }

    #[test]
    fn writes_magnification_into_the_xdv_preamble_and_postamble() {
        let document = typeset(
            &format!("{TEXT_PRELUDE}\\mag=1800 scaled text\\bye"),
            &Default::default(),
        )
        .unwrap();
        assert_eq!(document.mag, 1800);
        let xdv = write_xdv(&document).unwrap();
        let preamble_mag = u32::from_be_bytes(xdv[10..14].try_into().unwrap());
        assert_eq!(preamble_mag, 1800);
    }

    #[test]
    fn nested_vertical_box_aligns_its_first_line_with_the_box_top() {
        let document = typeset(
            &format!("{TEXT_PRELUDE}\\parindent=0pt \\vbox{{\\hbox{{A}}\\hbox{{B}}}}\\bye"),
            &Default::default(),
        )
        .unwrap();
        let outer = document.pages[0]
            .content
            .items
            .iter()
            .find_map(|item| match item {
                VItem::HBox(line) => Some(line),
                _ => None,
            })
            .unwrap();
        let boxed = outer
            .items
            .iter()
            .find_map(|item| match item {
                HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
                _ => None,
            })
            .unwrap();
        let VItem::HBox(first) = &boxed.items[0] else {
            panic!("first child is a horizontal line");
        };
        let mut fonts = FontTable::new(&document.fonts);
        let page = xdv_page(&document.pages[0], &mut fonts).unwrap();
        let y = page
            .items
            .iter()
            .find_map(|item| match item {
                Item::Text(run) if run.text.first() == Some(&b'A') => Some(run.y),
                _ => None,
            })
            .unwrap();

        assert_eq!(y, (MARGIN + first.height).raw() as i32);
    }

    #[test]
    fn keeps_font_instances_distinct_by_scaled_size() {
        let source =
            format!("{TEXT_PRELUDE}\\font\\eleven=cmr10 at 11pt \\tenrm ten \\eleven eleven");
        let document = typeset(&source, &Default::default()).unwrap();
        let xdv = write_xdv(&document).unwrap();
        let cmr10_defs = xdv.windows(5).filter(|bytes| *bytes == b"cmr10").count();
        assert!(
            cmr10_defs >= 4,
            "two page/postamble definitions per instance"
        );
    }

    #[test]
    fn serializes_math_glyphs_and_rules() {
        let document = typeset(
            &format!("{MATH_PRELUDE}$x^{{y^2}}+{{a\\over b}}+\\sqrt{{z}}+\\sum_{{i=1}}^n i$"),
            &Default::default(),
        )
        .unwrap();
        let xdv = write_xdv(&document).unwrap();

        assert!(xdv.windows(6).any(|bytes| bytes == b"cmmi10"));
        assert!(xdv.windows(6).any(|bytes| bytes == b"cmex10"));
        assert!(
            xdv.contains(&132),
            "fraction bars and radical rules use set_rule"
        );
    }

    #[test]
    fn is_deterministic_across_pages() {
        let mut source = format!("{TEXT_PRELUDE}\\hsize=120pt\\vsize=144pt\\parindent=0pt ");
        for index in 1..=64 {
            source.push_str(&format!(
                "Paragraph {index} exercises office ligatures, flow, first, and kerning.\n\n"
            ));
        }
        source.push_str("\\bye");
        let document = typeset(&source, &Default::default()).unwrap();
        assert!(document.pages.len() >= 8);
        assert_eq!(write_xdv(&document), write_xdv(&document));
    }
}
